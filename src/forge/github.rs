//! The `gh`-backed forge: queries, envelopes, parsers, and the process cap.
//!
//! Everything here is specific to the hosting service's command line tool and
//! its GraphQL payload shapes — including `CheckRun`'s deserializer, which
//! decodes the `__typename`-tagged rollup contexts. The domain types the
//! parsers produce live in [`crate::forge`]; nothing outside this module
//! builds a query or decodes an envelope.

use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;
use std::sync::{Condvar, Mutex};

use serde::{Deserialize, Deserializer};

use super::{
    Account, CheckRun, ChecksSummary, CommitOids, ConsumerHead, DiffTotals, Forge, ForgeError,
    PullDetails, PullFacts, PullRequest, PullSummary, RepoIdentity, SweepEntry, SweepPage,
    TimelineEvent, TimelineEventKind,
};
use crate::consumer_pins::ConsumerPinSource;
const PR_STATE: &str = "all";
/// How deep every wide pull-request list reaches.
const PR_LIST_LIMIT: usize = 300;
/// One page of the REST pull-request list, the forge's maximum.
const REST_PAGE_SIZE: usize = 100;
/// Pages of the REST list that cover a wide list's window.
const REST_PAGES: usize = PR_LIST_LIMIT.div_ceil(REST_PAGE_SIZE);
// The head owner is what makes a pull request ours or someone else's. Without
// it, ownership was inferred from the head branch name, so an outside contributor
// whose branch is called `main` was tracked as our work. It is not asked of
// GraphQL: see `head_owner_page_path`.

// The wide lists never ask for mergeable/mergeStateStatus: GitHub computes them
// lazily per pull request, which made the 300-row list cost 16s on one fork and
// deterministically 502 on another. Merge-state is live-batch-only (I2).
const PR_SUMMARY_FIELDS: &str = "number,state,reviewDecision,headRefName,headRefOid,updatedAt,\
     isDraft,url,baseRefName,mergeCommit";
/// The base window's `gh pr list` of `repository`, named with `-R` so gh takes
/// no repository from the checkout's remotes.
pub const fn summary_list_args(repository: &str) -> [&str; 10] {
    [
        "pr",
        "list",
        "-R",
        repository,
        "--state",
        PR_STATE,
        "--limit",
        "300",
        "--json",
        PR_SUMMARY_FIELDS,
    ]
}

/// The fields asked for by the cheap pull-request list.
pub const fn summary_fields() -> &'static str {
    PR_SUMMARY_FIELDS
}
#[derive(Debug, Deserialize)]
#[serde(tag = "__typename")]
enum CheckRunPayload {
    CheckRun {
        #[serde(default)]
        name: String,
        #[serde(default)]
        conclusion: Option<String>,
    },
    StatusContext {
        #[serde(default)]
        context: String,
        #[serde(default)]
        state: String,
    },
}

enum NormalizedCheckState {
    Unfinished,
    Finished(String),
}

impl NormalizedCheckState {
    fn from_check_run(conclusion: Option<String>) -> Self {
        conclusion.map_or(Self::Unfinished, Self::Finished)
    }

    fn from_status_context(state: String) -> Self {
        if state.eq_ignore_ascii_case("PENDING") || state.eq_ignore_ascii_case("EXPECTED") {
            Self::Unfinished
        } else {
            Self::Finished(state)
        }
    }

    fn into_conclusion(self) -> Option<String> {
        match self {
            Self::Unfinished => None,
            Self::Finished(conclusion) => Some(conclusion),
        }
    }
}

impl<'de> Deserialize<'de> for CheckRun {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        // An unknown typename rejects the complete rollup, including any earlier known
        // failures. Reporting unavailable checks is preferable to silently calling a
        // known-red pull request clean when the forge adds an unrecognised variant.
        let (name, state) = match CheckRunPayload::deserialize(deserializer)? {
            CheckRunPayload::CheckRun { name, conclusion } => {
                (name, NormalizedCheckState::from_check_run(conclusion))
            }
            CheckRunPayload::StatusContext { context, state } => {
                (context, NormalizedCheckState::from_status_context(state))
            }
        };
        Ok(Self {
            name,
            conclusion: state.into_conclusion(),
        })
    }
}
/// Backed by the hosting service's command line tool.
#[derive(Debug, Default, Clone, Copy)]
pub struct CliForge;
/// Medians from three real ~30-number trials against a busy upstream fork
/// (2026-08-30):
///
/// | Chunk size | Median |
/// | ---: | ---: |
/// | 40 | 4.018s |
/// | 15 | 2.857s |
/// | 10 | 2.010s |
/// | 8 | 1.879s |
///
/// Eight was the fastest configuration.
///
/// Facts-fragment cost probe: three cold-cache runs per fork (2026-08-30).
///
/// | Fork | Installed median | Candidate median | Change |
/// | --- | ---: | ---: | ---: |
/// | Busy fork one | 8.579s | 8.945s | +4.3% |
/// | Busy fork two | 14.830s | 16.353s | +10.3% |
///
/// Outcome A: both candidate medians stayed within the 20% envelope, so the
/// status facts fragment retains the diff-stat fields.
const FACTS_BATCH_CHUNK_SIZE: usize = 8;
/// `status --all` may gather 64 repositories concurrently, and each gather
/// can start several fact-batch workers. The forge sees `gh` child processes,
/// not those gather threads: capping those children at 16 keeps concurrent
/// forge requests well below the documented 100-request budget.
const MAX_CONCURRENT_GH_PROCESSES: usize = 16;

#[derive(Debug)]
struct GhProcessSemaphore {
    available: Mutex<usize>,
    released: Condvar,
}

impl GhProcessSemaphore {
    const fn new(permits: usize) -> Self {
        Self {
            available: Mutex::new(permits),
            released: Condvar::new(),
        }
    }

    fn acquire(&'static self) -> GhProcessPermit {
        let mut available = self
            .available
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        while *available == 0 {
            available = self
                .released
                .wait(available)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
        *available -= 1;
        drop(available);
        GhProcessPermit { semaphore: self }
    }

    fn release(&self) {
        let mut available = self
            .available
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *available += 1;
        self.released.notify_one();
        drop(available);
    }
}

#[derive(Debug)]
struct GhProcessPermit {
    semaphore: &'static GhProcessSemaphore,
}

impl Drop for GhProcessPermit {
    fn drop(&mut self) {
        self.semaphore.release();
    }
}

static GH_PROCESS_SEMAPHORE: GhProcessSemaphore =
    GhProcessSemaphore::new(MAX_CONCURRENT_GH_PROCESSES);

impl CliForge {
    fn run(repo: &Path, args: &[&str]) -> Result<String, ForgeError> {
        let output = Self::output(repo, args)?;
        if output.status.success() {
            // Valid UTF-8, the usual reply, keeps gh's buffer rather than a copy.
            return Ok(String::from_utf8(output.stdout).unwrap_or_else(|invalid| {
                String::from_utf8_lossy(invalid.as_bytes()).into_owned()
            }));
        }
        Err(Self::failure(repo, args, &output, None))
    }

    /// Runs one `gh api graphql` call and reads its reply with `parse`.
    ///
    /// gh exits 1 whenever the reply carries `errors`, and still prints the
    /// reply: a field the token may not read comes back null and named in
    /// `errors`, beside every field it may. So such a reply still goes to
    /// `parse`, which judges each error. After a non-zero exit, any other
    /// output, or a reply `parse` refuses, is the call's own failure, with gh's
    /// stderr and the refusal.
    fn graphql<T>(
        repo: &Path,
        args: &[&str],
        parse: impl FnOnce(&str) -> Result<T, ForgeError>,
    ) -> Result<T, ForgeError> {
        let output = Self::output(repo, args)?;
        let reply = String::from_utf8_lossy(&output.stdout);
        if output.status.success() {
            return parse(&reply);
        }
        if !names_errors(&reply) {
            return Err(Self::failure(repo, args, &output, None));
        }
        parse(&reply).map_err(|refusal| Self::failure(repo, args, &output, Some(&refusal)))
    }

    fn output(repo: &Path, args: &[&str]) -> Result<std::process::Output, ForgeError> {
        let started = std::time::Instant::now();
        // This permit must span `Command::output()`: it is a cap on live `gh` children,
        // so releasing it after spawning would allow running processes to exceed
        // the global limit. Callers acquire it before their scoped threads join.
        let permit = GH_PROCESS_SEMAPHORE.acquire();
        let receipt = crate::commands::gh::ForgeReceipt::start(repo, args);
        let mut gh = Command::new("gh");
        gh.args(args).current_dir(repo);
        let api = matches!(args, ["api", ..]);
        if api {
            gh.arg("--include");
        }
        receipt.prepare(&mut gh);
        // Where the gh shim is on `PATH`, a `gh pr` call re-enters `knives gh`,
        // which reads the checkout's bookmark with `jj`, one at a time. Holding
        // a jj permit for the call counts that `jj` against this process's cap.
        let mut output = if matches!(args, ["pr", ..]) {
            crate::jj::output_under_jj_permit(&mut gh)
        } else {
            gh.output()
        }?;
        receipt.finish(&mut output);
        drop(permit);
        if crate::timing::enabled() {
            eprintln!(
                "{}",
                crate::timing::call_line(started.elapsed(), repo, args)
            );
        }
        Ok(output)
    }

    /// `refusal` is why knives took no answer from the reply gh printed.
    fn failure(
        repo: &Path,
        args: &[&str],
        output: &std::process::Output,
        refusal: Option<&ForgeError>,
    ) -> ForgeError {
        let stderr = String::from_utf8_lossy(&output.stderr);
        // Without the stderr an authentication failure reads only as "exit
        // status 4", which cost real diagnosis time.
        let stderr = match stderr.trim() {
            "" => "no stderr",
            stderr => stderr,
        };
        ForgeError::Command {
            command: format!("gh {}", args.join(" ")),
            dir: repo.display().to_string(),
            code: output.status.code().unwrap_or(-1),
            // gh's stderr names every error in the reply, the tolerated ones
            // too; the refusal names the one that kept it from being an answer.
            stderr: refusal.map_or_else(
                || stderr.to_owned(),
                |refusal| format!("{stderr}\nknives refused the reply: {refusal}"),
            ),
        }
    }
}

/// The `errors` of a GraphQL reply and nothing else.
#[derive(Deserialize)]
struct ReplyErrors {
    #[serde(default)]
    errors: Vec<serde::de::IgnoredAny>,
}

/// Whether `reply` is a GraphQL reply naming at least one error. gh exits 1
/// after printing such a reply, and after printing an HTTP failure's body
/// (`{"message":"Bad credentials"}`), which names none and is no answer.
fn names_errors(reply: &str) -> bool {
    serde_json::from_str::<ReplyErrors>(reply).is_ok_and(|reply| !reply.errors.is_empty())
}

/// The `status` of a REST failure body and nothing else.
#[derive(Deserialize)]
struct RestFailure {
    #[serde(default)]
    status: String,
}

/// Whether `reply` is the forge saying it has no such pull request. gh exits 1
/// after printing that body, and a number the forge does not know is an
/// absence the fact batch already tolerates, not a failed call.
fn names_no_such_pull_request(reply: &str) -> bool {
    serde_json::from_str::<RestFailure>(reply).is_ok_and(|failure| failure.status == "404")
}

fn joined_forge_call<T>(
    result: std::thread::Result<Result<T, ForgeError>>,
) -> Result<T, ForgeError> {
    result.map_err(|_| ForgeError::Query {
        detail: "a forge worker panicked".to_owned(),
    })?
}

/// One pull request's head owner, as the forge answered it.
#[derive(Debug)]
enum HeadOwner {
    /// The forge knows no pull request of that number.
    NoSuchPullRequest,
    /// Its head owner, `None` where the head repository is deleted.
    Answered(Option<Account>),
}

/// Head owners, read over REST.
///
/// GraphQL's `headRepositoryOwner` resolves inside the *head* repository, so a
/// head that lives in an organisation closed to classic personal access tokens
/// is refused: the forge nulls the field and names it in `errors`, and the
/// whole wide list fails. That credential is not an accident — a fork's
/// upstream is by definition a repository we do not own, so no App
/// installation exists there, and what reaches it is a profile's personal
/// token or a read-only App token narrowed to another repository. REST
/// reads the same fact out of the base repository's own pull-request payload
/// (`head.repo.owner.login`), which either token may read.
///
/// A number present with `None` is an answered absence — the head repository
/// was deleted — and is never asked again.
impl CliForge {
    /// Head owners for one page of the repository's pull requests.
    fn head_owner_page(
        repo: &Path,
        slug: &str,
        page: usize,
    ) -> Result<BTreeMap<u64, Option<Account>>, ForgeError> {
        let path = head_owner_page_path(slug, page);
        let payload = Self::run(repo, &["api", &path])?;
        parse_head_owners(&payload)
    }

    /// Head owners for the same window a wide list reaches, pages in parallel.
    fn head_owner_window(
        repo: &Path,
        slug: &str,
    ) -> Result<BTreeMap<u64, Option<Account>>, ForgeError> {
        std::thread::scope(|scope| {
            let pages = (1..=REST_PAGES)
                .map(|page| scope.spawn(move || Self::head_owner_page(repo, slug, page)))
                .collect::<Vec<_>>();
            let mut owners = BTreeMap::new();
            for page in pages {
                owners.extend(joined_forge_call(page.join())?);
            }
            Ok(owners)
        })
    }

    /// What the forge answered about one pull request's head owner.
    ///
    /// `NoSuchPullRequest` is the forge saying it has no such number: the fact
    /// batch tolerates an unknown asked number the same way, so asking for its
    /// owner must not fail the call either.
    fn head_owner_one(repo: &Path, slug: &str, number: u64) -> Result<HeadOwner, ForgeError> {
        let path = head_owner_path(slug, number);
        let args = ["api", path.as_str()];
        let output = Self::output(repo, &args)?;
        let reply = String::from_utf8_lossy(&output.stdout);
        if output.status.success() {
            return parse_head_owner(&reply).map(HeadOwner::Answered);
        }
        if names_no_such_pull_request(&reply) {
            return Ok(HeadOwner::NoSuchPullRequest);
        }
        Err(Self::failure(repo, &args, &output, None))
    }

    /// The head owner of each number, one call apiece.
    ///
    /// Asked in chunks, as the fact batch is: only `MAX_CONCURRENT_GH_PROCESSES`
    /// of these can hold a permit anyway, and a whole wide list's worth of
    /// threads at once is a thread per waiting number, across every repository
    /// `status --all` gathers.
    fn head_owners_each(
        repo: &Path,
        slug: &str,
        numbers: &[u64],
    ) -> Result<BTreeMap<u64, Option<Account>>, ForgeError> {
        let mut owners = BTreeMap::new();
        for chunk in numbers.chunks(MAX_CONCURRENT_GH_PROCESSES) {
            std::thread::scope(|scope| {
                let asked = chunk
                    .iter()
                    .map(|&number| {
                        scope.spawn(move || {
                            Ok::<_, ForgeError>((number, Self::head_owner_one(repo, slug, number)?))
                        })
                    })
                    .collect::<Vec<_>>();
                for one in asked {
                    let (number, answer) = joined_forge_call(one.join())?;
                    if let HeadOwner::Answered(owner) = answer {
                        owners.insert(number, owner);
                    }
                }
                Ok::<_, ForgeError>(())
            })?;
        }
        Ok(owners)
    }

    /// The head owner of each number, asked the cheaper way: one call apiece
    /// while they are fewer than the window's pages, else the window and one
    /// call for each number it did not answer.
    fn head_owners(
        repo: &Path,
        slug: &str,
        numbers: &[u64],
    ) -> Result<BTreeMap<u64, Option<Account>>, ForgeError> {
        if numbers.len() <= REST_PAGES {
            return Self::head_owners_each(repo, slug, numbers);
        }
        let mut owners = Self::head_owner_window(repo, slug)?;
        owners.extend(Self::head_owners_each(
            repo,
            slug,
            &missing_owners(&owners, numbers.iter().copied()),
        )?);
        Ok(owners)
    }
}

/// The asked numbers `owners` holds no answer for, each once.
fn missing_owners(
    owners: &BTreeMap<u64, Option<Account>>,
    numbers: impl Iterator<Item = u64>,
) -> Vec<u64> {
    let mut missing: Vec<u64> = numbers
        .filter(|number| !owners.contains_key(number))
        .collect();
    missing.sort_unstable();
    missing.dedup();
    missing
}

impl Forge for CliForge {
    fn repo_identity(
        &self,
        repo: &Path,
        upstream: &str,
        origin: &str,
    ) -> Result<RepoIdentity, ForgeError> {
        let repository = super::pull_repository(upstream, origin)?;
        let (owner, name) = repository
            .split_once('/')
            .ok_or_else(|| ForgeError::Target {
                named: repository.to_owned(),
            })?;
        let owner = format!("owner={owner}");
        let name = format!("name={name}");
        let payload = Self::run(
            repo,
            &[
                "api",
                "graphql",
                "-f",
                &owner,
                "-f",
                &name,
                "-f",
                "query=query($owner: String!, $name: String!) { repository(owner: $owner, name: $name) { nameWithOwner id } }",
                "--jq",
                ".data.repository",
            ],
        )?;
        parse_identity(&payload)
    }

    fn list_pull_requests(
        &self,
        repo: &Path,
        target: &RepoIdentity,
        authors: &[String],
    ) -> Result<Vec<PullSummary>, ForgeError> {
        let repository = target.name_with_owner.as_str();
        let (mut pull_requests, mut owners) = std::thread::scope(|scope| {
            // The head owner is read beside the lists, not in them: see
            // `head_owner_page_path`.
            let owners = scope.spawn(|| Self::head_owner_window(repo, repository));
            let base = scope.spawn(|| {
                let payload = Self::run(repo, &summary_list_args(repository))?;
                parse_summaries(&payload)
            });
            let author_lists = authors
                .iter()
                .map(|author| {
                    scope.spawn(move || {
                        let search = format!("author:{author}");
                        let args = [
                            "pr",
                            "list",
                            "-R",
                            repository,
                            "--state",
                            PR_STATE,
                            "--limit",
                            "300",
                            "--search",
                            &search,
                            "--json",
                            PR_SUMMARY_FIELDS,
                        ];
                        let payload = Self::run(repo, &args)?;
                        parse_summaries(&payload)
                    })
                })
                .collect::<Vec<_>>();

            let mut pull_requests = joined_forge_call(base.join())?;
            for author_list in author_lists {
                pull_requests.extend(joined_forge_call(author_list.join())?);
            }
            dedupe_by_number(&mut pull_requests);
            let owners = joined_forge_call(owners.join())?;
            Ok::<_, ForgeError>((pull_requests, owners))
        })?;
        // An author-scoped search reaches past the window the pages cover.
        let missing = missing_owners(
            &owners,
            pull_requests.iter().map(|pull_request| pull_request.number),
        );
        owners.extend(Self::head_owners_each(repo, repository, &missing)?);
        for pull_request in &mut pull_requests {
            pull_request.head_repository_owner = owners
                .get(&pull_request.number)
                .cloned()
                .unwrap_or_default();
        }
        Ok(pull_requests)
    }

    fn sweep(&self, repo: &Path, target: &RepoIdentity) -> Result<SweepPage, ForgeError> {
        let (owner, name) = target.split()?;
        let owner = format!("owner={owner}");
        let name = format!("name={name}");
        let query = format!("query={}", sweep_query());
        Self::graphql(
            repo,
            &["api", "graphql", "-f", &owner, "-f", &name, "-f", &query],
            parse_sweep,
        )
    }

    fn pull_facts(
        &self,
        repo: &Path,
        target: &RepoIdentity,
        numbers: &[u64],
    ) -> Result<BTreeMap<u64, PullFacts>, ForgeError> {
        if numbers.is_empty() {
            return Ok(BTreeMap::new());
        }
        let (owner, name) = target.split()?;
        let slug = format!("{owner}/{name}");
        let owner = format!("owner={owner}");
        let name = format!("name={name}");

        std::thread::scope(|scope| {
            // The head owner is read beside the batch, not in it: see the
            // `CliForge` head-owner impl.
            let owners = scope.spawn(|| Self::head_owners(repo, &slug, numbers));
            let chunks = numbers
                .chunks(FACTS_BATCH_CHUNK_SIZE)
                .map(|chunk| {
                    let owner = &owner;
                    let name = &name;
                    scope.spawn(move || {
                        let query = format!("query={}", pull_facts_query(chunk));
                        Self::graphql(
                            repo,
                            &["api", "graphql", "-f", owner, "-f", name, "-f", &query],
                            |reply| parse_pull_facts(reply, chunk),
                        )
                    })
                })
                .collect::<Vec<_>>();

            let mut facts: BTreeMap<u64, PullFacts> = BTreeMap::new();
            for chunk in chunks {
                facts.extend(joined_forge_call(chunk.join())?);
            }
            let owners = joined_forge_call(owners.join())?;
            for (number, fact) in &mut facts {
                fact.pull.head_repository_owner = owners.get(number).cloned().unwrap_or_default();
            }
            Ok(facts)
        })
    }

    fn pull_timeline(
        &self,
        repo: &Path,
        target: &RepoIdentity,
        number: u64,
    ) -> Result<Vec<TimelineEvent>, ForgeError> {
        let (owner, name) = target.split()?;
        let owner = format!("owner={owner}");
        let name = format!("name={name}");
        let query = format!("query={}", pull_timeline_query(number));
        std::thread::scope(|scope| {
            let worker = scope.spawn(|| {
                Self::graphql(
                    repo,
                    &["api", "graphql", "-f", &owner, "-f", &name, "-f", &query],
                    |reply| parse_pull_timeline(reply, number),
                )
            });
            joined_forge_call(worker.join())
        })
    }
}

impl ConsumerPinSource for CliForge {
    fn consumer_head(&self, repo: &Path, slug: &str) -> Result<ConsumerHead, ForgeError> {
        let Some((owner, name)) = slug.split_once('/') else {
            return Err(ForgeError::Target {
                named: slug.to_owned(),
            });
        };
        let owner = format!("owner={owner}");
        let name = format!("name={name}");
        let query = format!("query={}", consumer_head_query());
        Self::graphql(
            repo,
            &["api", "graphql", "-f", &owner, "-f", &name, "-f", &query],
            parse_consumer_head,
        )
    }

    fn file_at(
        &self,
        repo: &Path,
        slug: &str,
        commit: &str,
        path: &str,
    ) -> Result<Option<String>, ForgeError> {
        let endpoint = format!("repos/{slug}/contents/{path}?ref={commit}");
        match Self::run(
            repo,
            &["api", &endpoint, "-H", "Accept: application/vnd.github.raw"],
        ) {
            Ok(text) => Ok(Some(text)),
            Err(ForgeError::Command { stderr, .. }) if stderr.contains("HTTP 404") => Ok(None),
            Err(error) => Err(error),
        }
    }
}

/// One pull request's head-ref history. `last: 100` of only the named item
/// types is bounded by construction and does not add any fields to the wide
/// pull-request sweep.
///
/// Probed on 2026-08-30 with the final shape:
///
/// | Workload | Samples (seconds) | Median |
/// | --- | --- | ---: |
/// | force-push, delete, and restore history | 1.166, 1.160, 1.125 | 1.160s |
/// | quiet pull request | 1.071 | 1.071s |
/// | busy long-lived pull request | 1.246 | 1.246s |
///
/// Every query completed without rejection, so `last: 100` stays below the
/// two-second limit without dropping state events.
pub fn pull_timeline_query(number: u64) -> String {
    format!(
        "query($owner: String!, $name: String!) {{ \
         repository(owner: $owner, name: $name) {{ \
         pullRequest(number: {number}) {{ \
         timelineItems(last: 100, itemTypes: [HEAD_REF_FORCE_PUSHED_EVENT, \
         HEAD_REF_DELETED_EVENT, HEAD_REF_RESTORED_EVENT, CLOSED_EVENT, \
         REOPENED_EVENT, MERGED_EVENT]) {{ \
         pageInfo {{ hasPreviousPage }} nodes {{ __typename \
         ... on HeadRefForcePushedEvent {{ createdAt \
             beforeCommit {{ oid tree {{ oid }} }} afterCommit {{ oid tree {{ oid }} }} }} \
         ... on HeadRefDeletedEvent {{ createdAt }} \
         ... on HeadRefRestoredEvent {{ createdAt }} \
         ... on ClosedEvent {{ createdAt }} \
         ... on ReopenedEvent {{ createdAt }} \
         ... on MergedEvent {{ createdAt commit {{ oid }} }} }} }} }} }} }}"
    )
}

/// One page, newest-updated first.
///
/// No pagination: cursoring over a changing `UPDATED_AT` ordering can skip a
/// concurrently-updated pull request, so a page that does not span the
/// watermark abandons the delta (`snapshot::Opened::complete_with`).
pub const fn sweep_query() -> &'static str {
    "query($owner: String!, $name: String!) { \
     repository(owner: $owner, name: $name) { \
     pullRequests(orderBy: {field: UPDATED_AT, direction: DESC}, first: 100) { \
     pageInfo { hasNextPage } \
     nodes { number updatedAt state } } } }"
}

/// Full I2 fact row per aliased number.
///
/// It has every summary field except the head owner (read over REST, see the
/// `CliForge` head-owner impl), plus merge state, review timeline, check rollup,
/// check suites, and the newest comment (`sync`). Each number is asked under
/// its alias, `p<number>`: the parser keys rows on the repeated `number`, and
/// matches the forge's errors, which name the alias, against the asked ones.
///
/// Check suites are asked for beside the rollup because the rollup omits a
/// workflow the forge never started: a fork pull request awaiting a
/// maintainer's approval has one suite per gated workflow with conclusion
/// `ACTION_REQUIRED` and zero check runs, and nothing in `statusCheckRollup`
/// says so: such a pull request rolls up as its one unconditional check, green.
pub fn pull_facts_query(numbers: &[u64]) -> String {
    let fields: String = numbers
        .iter()
        .map(|&number| {
            let alias = FactsAlias(number);
            format!("{alias}: pullRequest(number: {number}) {{ ...facts }}")
        })
        .collect::<Vec<_>>()
        .join(" ");
    format!(
        "query($owner: String!, $name: String!) {{ \
         repository(owner: $owner, name: $name) {{ {fields} }} }} \
         fragment facts on PullRequest {{ number state reviewDecision headRefName headRefOid \
         updatedAt isDraft url baseRefName mergeable \
         mergeStateStatus mergeCommit {{ oid }} additions deletions changedFiles headRef {{ name }} \
         body reviewThreads(first: 100) {{ pageInfo {{ hasNextPage }} nodes {{ isResolved }} }} \
         reviews(last: 100) {{ nodes {{ submittedAt }} }} \
         commits(last: 100) {{ nodes {{ commit {{ committedDate }} }} }} \
         rollup: commits(last: 1) {{ nodes {{ commit {{ tree {{ oid }} \
         parents(first: 2) {{ pageInfo {{ hasNextPage }} nodes {{ tree {{ oid }} }} }} \
         statusCheckRollup {{ contexts(first: 100) {{ pageInfo {{ hasNextPage }} nodes {{ __typename \
         ... on CheckRun {{ name conclusion }} \
         ... on StatusContext {{ context state }} }} }} }} \
         checkSuites(first: 100) {{ pageInfo {{ hasNextPage }} nodes {{ conclusion \
         checkRuns(first: 1) {{ totalCount }} app {{ name }} \
         workflowRun {{ workflow {{ name }} }} }} }} }} }} }} \
         comments(last: 1) {{ nodes {{ createdAt }} }} }}"
    )
}

/// The response key a number's fact row is asked under, and errors name:
/// written `p<number>`.
struct FactsAlias(u64);

impl FactsAlias {
    /// The asked number whose alias `key` is, read without writing out each
    /// asked alias. Only the spelling `Display` writes counts: `p07` is no
    /// alias of 7.
    fn asked(key: &str, asked: &[u64]) -> Option<u64> {
        let digits = key.strip_prefix('p')?;
        if !digits.bytes().all(|byte| byte.is_ascii_digit())
            || (digits.len() > 1 && digits.starts_with('0'))
        {
            return None;
        }
        let number = digits.parse().ok()?;
        asked.contains(&number).then_some(number)
    }
}

impl std::fmt::Display for FactsAlias {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "p{}", self.0)
    }
}

/// Drop later duplicate summary rows, keeping the forge's freshest-first order.
fn dedupe_by_number(pull_requests: &mut Vec<PullSummary>) {
    let mut seen = std::collections::BTreeSet::new();
    pull_requests.retain(|pull_request| seen.insert(pull_request.number));
}
#[derive(Deserialize)]
struct Dated {
    #[serde(rename = "submittedAt")]
    submitted_at: Option<String>,
}

#[derive(Deserialize)]
struct Committed {
    #[serde(rename = "committedDate")]
    committed_date: String,
}

#[derive(Deserialize)]
#[serde(bound(deserialize = "T: Deserialize<'de>"))]
struct Nodes<T> {
    #[serde(default, rename = "pageInfo")]
    page_info: PageInfo,
    #[serde(default)]
    nodes: Vec<T>,
}

#[derive(Deserialize)]
struct CommitNode {
    commit: Committed,
}

#[derive(Deserialize)]
struct RollupNode {
    commit: RollupHolder,
}

#[derive(Deserialize)]
struct Tree {
    oid: String,
}

#[derive(Deserialize)]
struct ParentNode {
    #[serde(default)]
    tree: Option<Tree>,
}

#[derive(Deserialize)]
struct RollupHolder {
    #[serde(default)]
    tree: Option<Tree>,
    #[serde(default)]
    parents: Option<Nodes<ParentNode>>,
    #[serde(default, rename = "statusCheckRollup")]
    rollup: Option<Contexts>,
    #[serde(default, rename = "checkSuites")]
    check_suites: Option<Nodes<CheckSuiteNode>>,
}

/// One check suite on the tip commit: a workflow the forge started, or refused to.
#[derive(Deserialize)]
struct CheckSuiteNode {
    #[serde(default)]
    conclusion: Option<String>,
    #[serde(default, rename = "checkRuns")]
    check_runs: Option<TotalCount>,
    #[serde(default)]
    app: Option<Named>,
    #[serde(default, rename = "workflowRun")]
    workflow_run: Option<WorkflowRun>,
}

#[derive(Deserialize)]
struct TotalCount {
    #[serde(default, rename = "totalCount")]
    total_count: u64,
}

#[derive(Deserialize)]
struct Named {
    #[serde(default)]
    name: String,
}

#[derive(Deserialize)]
struct WorkflowRun {
    #[serde(default)]
    workflow: Option<Named>,
}

impl CheckSuiteNode {
    /// A workflow the forge is holding for approval: concluded `ACTION_REQUIRED`
    /// with nothing run. A suite that ran and then asked for action has check
    /// runs of its own in the rollup and is not repeated here.
    fn gated_workflow(&self) -> Option<CheckRun> {
        let action_required = self
            .conclusion
            .as_deref()
            .is_some_and(|conclusion| conclusion.eq_ignore_ascii_case("ACTION_REQUIRED"));
        // A missing count is unknown, not zero: a suite the forge hid the runs
        // of must not read as one that never ran.
        let ran_nothing = self
            .check_runs
            .as_ref()
            .is_some_and(|runs| runs.total_count == 0);
        if !action_required || !ran_nothing {
            return None;
        }
        let name = self
            .workflow_run
            .as_ref()
            .and_then(|run| run.workflow.as_ref())
            .or(self.app.as_ref())
            .map_or_else(|| "workflow".to_owned(), |named| named.name.clone());
        Some(CheckRun {
            name,
            conclusion: Some("ACTION_REQUIRED".to_owned()),
        })
    }
}

#[derive(Deserialize, Default)]
struct PageInfo {
    #[serde(default, rename = "hasNextPage")]
    has_next_page: bool,
}

#[derive(Deserialize)]
struct Contexts {
    #[serde(default)]
    contexts: Option<Nodes<CheckRun>>,
}

#[derive(Deserialize)]
struct QueryFailure {
    #[serde(default)]
    message: String,
    #[serde(default, rename = "type")]
    kind: String,
    #[serde(default)]
    path: Vec<serde_json::Value>,
}

impl QueryFailure {
    /// The forge's message, and the field it names when it names one. The
    /// facts batch tolerates some fields' errors and not others, and the same
    /// message (a SAML refusal) can name either.
    fn described(&self) -> String {
        if self.path.is_empty() {
            return self.message.clone();
        }
        let path = self
            .path
            .iter()
            .map(|segment| {
                segment
                    .as_str()
                    .map_or_else(|| segment.to_string(), str::to_owned)
            })
            .collect::<Vec<_>>()
            .join(".");
        format!("{} (at {path})", self.message)
    }
}

#[derive(Deserialize)]
struct IdentityPayload {
    #[serde(rename = "nameWithOwner")]
    name_with_owner: String,
    id: String,
}

#[derive(Deserialize)]
struct ConsumerHeadTarget {
    oid: String,
}

#[derive(Deserialize)]
struct ConsumerHeadReference {
    name: String,
    target: ConsumerHeadTarget,
}

#[derive(Deserialize)]
struct ConsumerHeadRepository {
    #[serde(rename = "defaultBranchRef")]
    default_branch_ref: Option<ConsumerHeadReference>,
}

#[derive(Deserialize)]
struct ConsumerHeadData {
    repository: Option<ConsumerHeadRepository>,
}

#[derive(Deserialize)]
struct ConsumerHeadEnvelope {
    #[serde(default)]
    data: Option<ConsumerHeadData>,
    #[serde(default)]
    errors: Vec<QueryFailure>,
}

#[derive(Deserialize)]
struct SweepEntryPayload {
    number: u64,
    #[serde(rename = "updatedAt")]
    updated_at: String,
    state: String,
}

#[derive(Deserialize)]
struct SweepPullRequests {
    #[serde(default, rename = "pageInfo")]
    page_info: PageInfo,
    #[serde(default)]
    nodes: Vec<SweepEntryPayload>,
}

#[derive(Deserialize)]
struct SweepRepository {
    #[serde(rename = "pullRequests")]
    pull_requests: SweepPullRequests,
}

#[derive(Deserialize)]
struct SweepData {
    #[serde(default)]
    repository: Option<SweepRepository>,
}

#[derive(Deserialize)]
struct SweepEnvelope {
    #[serde(default)]
    data: Option<SweepData>,
    #[serde(default)]
    errors: Vec<QueryFailure>,
}

#[derive(Debug, Deserialize)]
struct HeadRefNode {
    #[serde(default)]
    #[allow(
        dead_code,
        reason = "the object's presence is the fact; the name confirms the shape"
    )]
    name: String,
}

/// Distinguishes an unanswered head ref from an answered null one.
#[derive(Debug, Default, Clone, Copy)]
enum HeadRef {
    /// An old payload omitted the field, or the forge refused it.
    #[default]
    Unanswered,
    Present,
    Deleted,
}

impl<'de> Deserialize<'de> for HeadRef {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        Option::<HeadRefNode>::deserialize(deserializer).map(|head_ref| match head_ref {
            Some(_) => Self::Present,
            None => Self::Deleted,
        })
    }
}

#[derive(Deserialize)]
struct FactsPayload {
    #[serde(flatten)]
    pull: PullRequest,
    #[serde(default)]
    additions: Option<u64>,
    #[serde(default)]
    deletions: Option<u64>,
    #[serde(default, rename = "changedFiles")]
    changed_files: Option<u64>,
    /// Unanswered for an old payload or a refusal (`parse_pull_facts`); null
    /// means a deleted remote head ref.
    #[serde(default, rename = "headRef")]
    head_ref: HeadRef,
    #[serde(default)]
    reviews: Option<Nodes<Dated>>,
    #[serde(default)]
    commits: Option<Nodes<CommitNode>>,
    #[serde(default)]
    rollup: Option<Nodes<RollupNode>>,
    #[serde(default)]
    comments: Option<Nodes<Created>>,
    #[serde(default)]
    body: Option<String>,
    #[serde(default, rename = "reviewThreads")]
    review_threads: Option<Nodes<ReviewThreadNode>>,
}

/// One review thread on the pull request: resolved, or still waiting on us.
#[derive(Deserialize)]
struct ReviewThreadNode {
    #[serde(rename = "isResolved")]
    is_resolved: bool,
}

#[derive(Deserialize)]
struct Created {
    #[serde(rename = "createdAt")]
    created_at: String,
}

#[derive(Deserialize)]
struct FactsData {
    #[serde(default)]
    repository: Option<BTreeMap<String, Option<FactsPayload>>>,
}

#[derive(Deserialize)]
struct FactsEnvelope {
    #[serde(default)]
    data: Option<FactsData>,
    #[serde(default)]
    errors: Vec<QueryFailure>,
}

#[derive(Deserialize)]
struct TimelineEnvelope {
    #[serde(default)]
    data: Option<TimelineData>,
    #[serde(default)]
    errors: Vec<QueryFailure>,
}

#[derive(Deserialize)]
struct TimelineData {
    #[serde(default)]
    repository: Option<TimelineRepository>,
}

#[derive(Deserialize)]
struct TimelineRepository {
    #[serde(default, rename = "pullRequest")]
    pull_request: Option<TimelinePullRequest>,
}

#[derive(Deserialize)]
struct TimelinePullRequest {
    #[serde(rename = "timelineItems")]
    timeline_items: TimelineItems,
}

#[derive(Deserialize)]
struct TimelineItems {
    #[serde(default)]
    nodes: Vec<serde_json::Value>,
}

#[derive(Deserialize)]
struct TimelineCommit {
    oid: String,
    #[serde(default)]
    tree: Option<Tree>,
}

#[derive(Deserialize)]
#[serde(tag = "__typename")]
enum TimelineEventPayload {
    #[serde(rename = "HeadRefForcePushedEvent")]
    ForcePush {
        #[serde(rename = "createdAt")]
        at: String,
        #[serde(rename = "beforeCommit")]
        before: Option<TimelineCommit>,
        #[serde(rename = "afterCommit")]
        after: Option<TimelineCommit>,
    },
    #[serde(rename = "HeadRefDeletedEvent")]
    HeadDeleted {
        #[serde(rename = "createdAt")]
        at: String,
    },
    #[serde(rename = "HeadRefRestoredEvent")]
    HeadRestored {
        #[serde(rename = "createdAt")]
        at: String,
    },
    #[serde(rename = "ClosedEvent")]
    Closed {
        #[serde(rename = "createdAt")]
        at: String,
    },
    #[serde(rename = "ReopenedEvent")]
    Reopened {
        #[serde(rename = "createdAt")]
        at: String,
    },
    #[serde(rename = "MergedEvent")]
    Merged {
        #[serde(rename = "createdAt")]
        at: String,
        commit: Option<TimelineCommit>,
    },
}

pub fn parse_identity(payload: &str) -> Result<RepoIdentity, ForgeError> {
    let identity: IdentityPayload = serde_json::from_str(payload)?;
    Ok(RepoIdentity {
        name_with_owner: identity.name_with_owner,
        id: identity.id,
    })
}

pub const fn consumer_head_query() -> &'static str {
    "query($owner: String!, $name: String!) { repository(owner: $owner, name: $name) { \
     defaultBranchRef { name target { oid } } } }"
}

pub fn parse_consumer_head(payload: &str) -> Result<ConsumerHead, ForgeError> {
    let envelope: ConsumerHeadEnvelope = serde_json::from_str(payload)?;
    if !envelope.errors.is_empty() {
        return Err(ForgeError::Query {
            detail: envelope
                .errors
                .iter()
                .map(|failure| failure.message.clone())
                .collect::<Vec<_>>()
                .join("; "),
        });
    }
    let Some(reference) = envelope
        .data
        .and_then(|data| data.repository)
        .and_then(|repository| repository.default_branch_ref)
    else {
        return Err(ForgeError::Query {
            detail: "the consumer reply carried neither errors nor a default branch".to_owned(),
        });
    };
    Ok(ConsumerHead {
        branch: reference.name,
        commit: reference.target.oid,
    })
}

pub fn parse_sweep(payload: &str) -> Result<SweepPage, ForgeError> {
    let envelope: SweepEnvelope = serde_json::from_str(payload)?;
    if !envelope.errors.is_empty() {
        return Err(ForgeError::Query {
            detail: envelope
                .errors
                .iter()
                .map(|failure| failure.message.clone())
                .collect::<Vec<_>>()
                .join("; "),
        });
    }
    let Some(pulls) = envelope
        .data
        .and_then(|data| data.repository)
        .map(|repository| repository.pull_requests)
    else {
        return Err(ForgeError::Query {
            detail: "the reply carried neither errors nor a repository".to_owned(),
        });
    };
    Ok(SweepPage {
        entries: pulls
            .nodes
            .into_iter()
            .map(|entry| SweepEntry {
                number: entry.number,
                updated_at: entry.updated_at,
                state: entry.state,
            })
            .collect(),
        has_next_page: pulls.page_info.has_next_page,
    })
}

pub fn parse_summaries(payload: &str) -> Result<Vec<PullSummary>, ForgeError> {
    Ok(serde_json::from_str(payload)?)
}

/// One page of the REST pull-request list, newest-created first, every state —
/// the window `summary_list_args` lists, read for its head owners.
pub fn head_owner_page_path(slug: &str, page: usize) -> String {
    format!("repos/{slug}/pulls?state={PR_STATE}&per_page={REST_PAGE_SIZE}&page={page}")
}

/// One pull request over REST, for a head owner the pages did not answer.
pub fn head_owner_path(slug: &str, number: u64) -> String {
    format!("repos/{slug}/pulls/{number}")
}

/// A REST pull request, read for its head owner alone.
#[derive(Deserialize)]
struct RestPull {
    number: u64,
    head: RestHead,
}

#[derive(Deserialize)]
struct RestHead {
    /// Null once the head repository is deleted, as GraphQL nulls the owner.
    #[serde(default)]
    repo: Option<RestRepo>,
}

#[derive(Deserialize)]
struct RestRepo {
    #[serde(default)]
    owner: Option<Account>,
}

impl RestPull {
    fn head_owner(self) -> Option<Account> {
        self.head.repo.and_then(|repo| repo.owner)
    }
}

/// The head owner of every pull request on one REST page.
pub fn parse_head_owners(payload: &str) -> Result<BTreeMap<u64, Option<Account>>, ForgeError> {
    let pulls: Vec<RestPull> = serde_json::from_str(payload)?;
    Ok(pulls
        .into_iter()
        .map(|pull| (pull.number, pull.head_owner()))
        .collect())
}

/// The head owner of one REST pull request.
pub fn parse_head_owner(payload: &str) -> Result<Option<Account>, ForgeError> {
    let pull: RestPull = serde_json::from_str(payload)?;
    Ok(pull.head_owner())
}

fn is_tolerable_not_found(failure: &QueryFailure, asked: &[u64]) -> bool {
    if failure.kind != "NOT_FOUND" {
        return false;
    }
    let [repository, alias] = failure.path.as_slice() else {
        return false;
    };
    let (Some("repository"), Some(alias)) = (repository.as_str(), alias.as_str()) else {
        return false;
    };
    FactsAlias::asked(alias, asked).is_some()
}

/// The asked number whose `headRef`, and nothing else, `failure` refused.
///
/// The head ref is read through the head repository, which can refuse a token
/// the base repository accepts: for a branch in a fork whose organization
/// enforces SAML, the forge nulls `headRef` and names it in `errors`
/// (`FORBIDDEN`, `saml_failure`). Whatever the error's type, an error at that
/// nullable field nulls it alone, so that one field goes unanswered and the
/// rest of the row stands.
fn refused_head_ref(failure: &QueryFailure, asked: &[u64]) -> Option<u64> {
    let [repository, alias, field] = failure.path.as_slice() else {
        return None;
    };
    let (Some("repository"), Some(alias), Some("headRef")) =
        (repository.as_str(), alias.as_str(), field.as_str())
    else {
        return None;
    };
    FactsAlias::asked(alias, asked)
}

fn is_tolerable(failure: &QueryFailure, asked: &[u64]) -> bool {
    is_tolerable_not_found(failure, asked) || refused_head_ref(failure, asked).is_some()
}

/// A tip is empty only when its tree is identical to its sole parent's tree.
///
/// The query caps parents at two. A continuation means an octopus merge, which
/// reads as non-empty rather than being classified from an incomplete parent list.
fn tip_commit_empty(tip: &RollupHolder) -> Option<bool> {
    let (Some(tree), Some(parents)) = (tip.tree.as_ref(), tip.parents.as_ref()) else {
        return None;
    };
    if parents.page_info.has_next_page {
        return Some(false);
    }
    let [parent] = parents.nodes.as_slice() else {
        return Some(false);
    };
    parent.tree.as_ref().map(|parent| tree.oid == parent.oid)
}

/// The check runs on the pull request's head: whatever ran, then whatever the
/// forge refused to start. A gated workflow has no check run to appear in the
/// rollup, so without the suites an approval-gated pull request reads as green
/// on its one unconditional check. A second page of either is refused: a
/// truncated list would read as fewer checks than there are.
fn check_runs(payload: &FactsPayload) -> Result<Vec<CheckRun>, ForgeError> {
    let tip_commits = || {
        payload
            .rollup
            .iter()
            .flat_map(|list| list.nodes.iter())
            .map(|node| &node.commit)
    };
    let has_more_contexts = tip_commits()
        .filter_map(|tip| tip.rollup.as_ref())
        .filter_map(|rollup| rollup.contexts.as_ref())
        .any(|contexts| contexts.page_info.has_next_page);
    if has_more_contexts {
        return Err(ForgeError::Query {
            detail: format!(
                "pull request #{} has more than 100 check contexts; refusing a truncated rollup",
                payload.pull.number
            ),
        });
    }
    let has_more_suites = tip_commits()
        .filter_map(|tip| tip.check_suites.as_ref())
        .any(|suites| suites.page_info.has_next_page);
    if has_more_suites {
        return Err(ForgeError::Query {
            detail: format!(
                "pull request #{} has more than 100 check suites; refusing a truncated list",
                payload.pull.number
            ),
        });
    }
    let mut runs: Vec<CheckRun> = tip_commits()
        .filter_map(|tip| tip.rollup.as_ref())
        .filter_map(|rollup| rollup.contexts.as_ref())
        .flat_map(|contexts| contexts.nodes.iter())
        .cloned()
        .collect();
    runs.extend(
        tip_commits()
            .filter_map(|tip| tip.check_suites.as_ref())
            .flat_map(|suites| suites.nodes.iter())
            .filter_map(CheckSuiteNode::gated_workflow),
    );
    Ok(runs)
}

/// One pull request's facts from its batch payload, which is consumed so the
/// body and the summary move rather than copy.
fn facts_from(payload: FactsPayload) -> Result<PullFacts, ForgeError> {
    let newest_review = payload
        .reviews
        .iter()
        .flat_map(|list| list.nodes.iter())
        .filter_map(|review| review.submitted_at.as_deref())
        .max();
    let newest_commit = payload
        .commits
        .iter()
        .flat_map(|list| list.nodes.iter())
        .map(|node| node.commit.committed_date.as_str())
        .max();
    let review_predates_head = match (newest_review, newest_commit) {
        (Some(review), Some(commit)) => Some(review < commit),
        _ => None,
    };
    let checks = Some(ChecksSummary {
        runs: check_runs(&payload)?,
    });
    let diff = match (payload.additions, payload.deletions, payload.changed_files) {
        (Some(additions), Some(deletions), Some(changed_files)) => Some(DiffTotals {
            additions,
            deletions,
            changed_files,
        }),
        _ => None,
    };
    let head_ref_deleted = match payload.head_ref {
        HeadRef::Unanswered => None,
        HeadRef::Present => Some(false),
        HeadRef::Deleted => Some(true),
    };
    let tip_commit_empty = payload
        .rollup
        .iter()
        .flat_map(|list| list.nodes.iter())
        .last()
        .and_then(|tip| tip_commit_empty(&tip.commit));
    // A second page of threads leaves the count unanswered rather than failing
    // the batch: `facts_from` serves `status` and `sync` too, and a long-lived
    // pull request with more than 100 threads is realistic where 100 check
    // contexts is not. `None` is the field's own meaning, "the batch did not answer".
    let unresolved_review_threads = payload
        .review_threads
        .as_ref()
        .filter(|threads| !threads.page_info.has_next_page)
        .map(|threads| {
            threads
                .nodes
                .iter()
                .filter(|thread| !thread.is_resolved)
                .count()
        });
    let newest_comment = payload
        .reviews
        .iter()
        .flat_map(|list| list.nodes.iter())
        .filter_map(|review| review.submitted_at.as_deref())
        .chain(
            payload
                .comments
                .iter()
                .flat_map(|list| list.nodes.iter())
                .map(|comment| comment.created_at.as_str()),
        )
        .max()
        .map(str::to_owned);
    Ok(PullFacts {
        pull: payload.pull,
        details: PullDetails {
            review_predates_head,
            checks,
            diff,
            head_ref_deleted,
            tip_commit_empty,
            body: payload.body,
            unresolved_review_threads,
        },
        newest_comment,
    })
}

pub fn parse_pull_facts(
    payload: &str,
    asked: &[u64],
) -> Result<BTreeMap<u64, PullFacts>, ForgeError> {
    let FactsEnvelope { data, errors } = serde_json::from_str(payload)?;
    if errors.iter().any(|failure| !is_tolerable(failure, asked)) {
        return Err(ForgeError::Query {
            detail: errors
                .iter()
                .filter(|failure| !is_tolerable(failure, asked))
                .map(QueryFailure::described)
                .collect::<Vec<_>>()
                .join("; "),
        });
    }
    let Some(repository) = data.and_then(|data| data.repository) else {
        return Err(ForgeError::Query {
            detail: "the reply carried neither errors nor a repository".to_owned(),
        });
    };
    let refused_head_refs: Vec<u64> = errors
        .iter()
        .filter_map(|failure| refused_head_ref(failure, asked))
        .collect();
    let mut facts = BTreeMap::new();
    for (alias, payload) in repository {
        let Some(mut payload) = payload else {
            continue;
        };
        if FactsAlias::asked(&alias, &refused_head_refs).is_some() {
            // The null beside the refusal is no answer, never a deleted ref.
            payload.head_ref = HeadRef::Unanswered;
        }
        let number = payload.pull.number;
        let _ = facts.insert(number, facts_from(payload)?);
    }
    Ok(facts)
}

/// Decode the bounded timeline payload for its requested pull request number.
pub fn parse_pull_timeline(payload: &str, number: u64) -> Result<Vec<TimelineEvent>, ForgeError> {
    let envelope: TimelineEnvelope = serde_json::from_str(payload)?;
    if !envelope.errors.is_empty() {
        return Err(ForgeError::Query {
            detail: envelope
                .errors
                .iter()
                .map(|failure| failure.message.clone())
                .collect::<Vec<_>>()
                .join("; "),
        });
    }
    let pull = envelope
        .data
        .and_then(|data| data.repository)
        .and_then(|repository| repository.pull_request);
    let Some(pull) = pull else {
        return Err(ForgeError::Query {
            detail: format!("the reply carried neither errors nor pull request #{number}"),
        });
    };
    pull.timeline_items
        .nodes
        .into_iter()
        .map(timeline_event)
        .collect()
}

fn timeline_event(event: serde_json::Value) -> Result<TimelineEvent, ForgeError> {
    let Some(typename) = event.get("__typename").and_then(serde_json::Value::as_str) else {
        return Err(ForgeError::Query {
            detail: "a pull timeline event had no __typename".to_owned(),
        });
    };
    match typename {
        "HeadRefForcePushedEvent"
        | "HeadRefDeletedEvent"
        | "HeadRefRestoredEvent"
        | "ClosedEvent"
        | "ReopenedEvent"
        | "MergedEvent" => {}
        unknown => {
            return Err(ForgeError::Query {
                detail: format!("the forge returned unknown pull timeline event type `{unknown}`"),
            });
        }
    }
    let event: TimelineEventPayload = serde_json::from_value(event)?;
    Ok(match event {
        TimelineEventPayload::ForcePush { at, before, after } => TimelineEvent {
            at,
            kind: TimelineEventKind::ForcePush {
                before: commit_oids(before),
                after: commit_oids(after),
            },
        },
        TimelineEventPayload::HeadDeleted { at } => TimelineEvent {
            at,
            kind: TimelineEventKind::HeadDeleted,
        },
        TimelineEventPayload::HeadRestored { at } => TimelineEvent {
            at,
            kind: TimelineEventKind::HeadRestored,
        },
        TimelineEventPayload::Closed { at } => TimelineEvent {
            at,
            kind: TimelineEventKind::Closed,
        },
        TimelineEventPayload::Reopened { at } => TimelineEvent {
            at,
            kind: TimelineEventKind::Reopened,
        },
        TimelineEventPayload::Merged { at, commit } => TimelineEvent {
            at,
            kind: TimelineEventKind::Merged {
                commit: commit.map(|commit| commit.oid),
            },
        },
    })
}

fn commit_oids(commit: Option<TimelineCommit>) -> CommitOids {
    let Some(commit) = commit else {
        return CommitOids {
            commit: "unknown".to_owned(),
            tree: "unknown".to_owned(),
        };
    };
    CommitOids {
        commit: commit.oid,
        tree: commit
            .tree
            .map_or_else(|| "unknown".to_owned(), |tree| tree.oid),
    }
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::indexing_slicing,
        reason = "indexing a result in a test is the assertion; a panic is the failure"
    )]

    use super::*;
    use crate::config::test_support::{EnvironmentGuard, environment_lock};
    use std::fs;
    use std::io::{Read as _, Write as _};
    use std::os::unix::fs::PermissionsExt as _;

    /// Writes `script` as an executable `gh` in `directory` and puts that
    /// directory first on `PATH`.
    fn install_fake_gh(environment: &EnvironmentGuard, directory: &Path, script: &str) {
        let gh = directory.join("gh");
        fs::write(&gh, script).expect("write fake gh");
        fs::set_permissions(&gh, fs::Permissions::from_mode(0o755))
            .expect("make fake gh executable");
        environment.set(
            "PATH",
            &format!(
                "{}:{}",
                directory.display(),
                std::env::var("PATH").expect("read PATH")
            ),
        );
    }

    struct FakeGhGate {
        directory: tempfile::TempDir,
        entered: std::path::PathBuf,
        gate: std::path::PathBuf,
        max: std::path::PathBuf,
    }

    impl FakeGhGate {
        fn new(environment: &EnvironmentGuard) -> Self {
            let directory = tempfile::tempdir().expect("temporary fake gh directory");
            let lock = directory.path().join("lock");
            let current = directory.path().join("current");
            let max = directory.path().join("max");
            let entered = directory.path().join("entered");
            let gate = directory.path().join("gate");
            fs::write(&current, "0\n").expect("initialize fake gh counter");
            fs::write(&max, "0\n").expect("initialize fake gh maximum");
            for fifo in [&entered, &gate] {
                let status = Command::new("mkfifo")
                    .arg(fifo)
                    .status()
                    .expect("create fake gh synchronization fifo");
                assert!(status.success(), "create fake gh synchronization fifo");
            }
            install_fake_gh(
                environment,
                directory.path(),
                r#"#!/bin/sh
set -eu
# The lock is a file the shell creates with O_EXCL (noclobber), not a
# directory from mkdir: on the ubuntu-26.04 runners (uutils coreutils) the
# mkdir lock let two processes hold it at once, so one's rmdir found the
# directory gone, and this test failed or hung there while it passed on 24.04.
lock_counter() {
    until (set -C; : > "$FAKE_GH_LOCK") 2>/dev/null; do
        :
    done
}
unlock_counter() {
    rm "$FAKE_GH_LOCK"
}
lock_counter
active=$(cat "$FAKE_GH_CURRENT")
active=$((active + 1))
printf '%s\n' "$active" > "$FAKE_GH_CURRENT"
seen=$(cat "$FAKE_GH_MAX")
if [ "$active" -gt "$seen" ]; then
    printf '%s\n' "$active" > "$FAKE_GH_MAX"
fi
unlock_counter
exec 3>"$FAKE_GH_ENTERED"
printf . >&3
IFS= read -r _ < "$FAKE_GH_GATE"
exec 3>&-
lock_counter
active=$(cat "$FAKE_GH_CURRENT")
printf '%s\n' "$((active - 1))" > "$FAKE_GH_CURRENT"
unlock_counter
printf '{}'
"#,
            );
            environment.set("FAKE_GH_LOCK", lock.to_str().expect("utf-8 lock path"));
            environment.set(
                "FAKE_GH_CURRENT",
                current.to_str().expect("utf-8 current path"),
            );
            environment.set("FAKE_GH_MAX", max.to_str().expect("utf-8 maximum path"));
            environment.set(
                "FAKE_GH_ENTERED",
                entered.to_str().expect("utf-8 entered fifo path"),
            );
            environment.set("FAKE_GH_GATE", gate.to_str().expect("utf-8 gate fifo path"));
            Self {
                directory,
                entered,
                gate,
                max,
            }
        }

        fn repository(&self) -> &Path {
            self.directory.path()
        }

        fn wait_for_permit_holders(&self) -> fs::File {
            let mut entered = fs::File::open(&self.entered).expect("open fake gh entry fifo");
            let mut cohort = [0; MAX_CONCURRENT_GH_PROCESSES];
            entered
                .read_exact(&mut cohort)
                .expect("wait for every permit holder to enter fake gh");
            entered
        }

        fn release(&self, calls: usize) -> fs::File {
            // A read-write endpoint keeps queued release tokens in the FIFO until
            // the second cohort opens its read end; a write-only endpoint can see
            // EPIPE after the first cohort exits.
            let mut release = fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&self.gate)
                .expect("open fake gh release fifo");
            for _ in 0..calls {
                writeln!(release, "release").expect("release fake gh child");
            }
            release
        }

        fn maximum(&self) -> usize {
            fs::read_to_string(&self.max)
                .expect("read maximum fake gh concurrency")
                .trim()
                .parse()
                .expect("parse maximum fake gh concurrency")
        }
    }

    #[test]
    fn cli_forge_limits_concurrent_gh_processes_globally() {
        use std::sync::{
            Arc, Barrier,
            atomic::{AtomicUsize, Ordering},
        };

        const CALLS: usize = MAX_CONCURRENT_GH_PROCESSES * 2;

        let _environment = environment_lock();
        let environment = EnvironmentGuard::capture(&[
            "PATH",
            "FAKE_GH_LOCK",
            "FAKE_GH_CURRENT",
            "FAKE_GH_MAX",
            "FAKE_GH_ENTERED",
            "FAKE_GH_GATE",
        ]);
        let fake = FakeGhGate::new(&environment);
        let start = Arc::new(Barrier::new(CALLS + 1));
        let attempts = Arc::new(AtomicUsize::new(0));
        std::thread::scope(|scope| {
            let workers = (0..CALLS)
                .map(|_| {
                    let start = Arc::clone(&start);
                    let attempts = Arc::clone(&attempts);
                    let repo = fake.repository();
                    scope.spawn(move || {
                        start.wait();
                        attempts.fetch_add(1, Ordering::SeqCst);
                        CliForge::run(repo, &["api", "graphql"]).expect("fake gh succeeds");
                    })
                })
                .collect::<Vec<_>>();
            start.wait();
            while attempts.load(Ordering::SeqCst) != CALLS {
                std::thread::yield_now();
            }

            let _entered = fake.wait_for_permit_holders();
            assert_eq!(
                fake.maximum(),
                MAX_CONCURRENT_GH_PROCESSES,
                "all calls have started, but only the permitted cohort may enter fake gh"
            );
            let _release = fake.release(CALLS);
            for worker in workers {
                worker.join().expect("gh worker does not panic");
            }
        });

        let observed = fake.maximum();
        assert!(
            observed <= MAX_CONCURRENT_GH_PROCESSES,
            "observed {observed} concurrent gh processes; cap is {MAX_CONCURRENT_GH_PROCESSES}"
        );
    }

    /// Where the gh shim is on `PATH`, knives' own `gh pr` calls re-enter
    /// `knives gh`, which reads the checkout's bookmark with `jj`. So each
    /// such call holds one of the jj process permits too: twice the jj cap's
    /// `gh pr` calls at once run exactly the jj cap's worth, though the gh cap
    /// (twice as wide) would let every one of them run.
    #[test]
    fn cli_forge_pr_calls_count_against_the_jj_process_cap() {
        use crate::jj::MAX_CONCURRENT_JJ_PROCESSES;
        use crate::jj::process_limit_test_support::{GatedFake, Watchdog};
        const CALLS: usize = MAX_CONCURRENT_JJ_PROCESSES * 2;

        let _environment = environment_lock();
        let environment = EnvironmentGuard::capture(&["PATH"]);
        let fake = GatedFake::install(&environment, "gh");
        let _watchdog = Watchdog::arm("cli_forge_pr_calls_count_against_the_jj_process_cap");
        let first_wave = std::thread::scope(|scope| {
            let release = fake.release_on_drop(CALLS);
            let callers = (0..CALLS)
                .map(|_| {
                    scope.spawn(|| {
                        CliForge::run(fake.directory(), &["pr", "list"]).expect("fake gh succeeds");
                    })
                })
                .collect::<Vec<_>>();
            let first_wave = fake.most_at_once_after_a_wave(MAX_CONCURRENT_JJ_PROCESSES);
            drop(release);
            for caller in callers {
                caller.join().expect("gh caller does not panic");
            }
            first_wave
        });

        assert_eq!(
            first_wave, MAX_CONCURRENT_JJ_PROCESSES,
            "{CALLS} `gh pr` calls started at once: the jj cap's worth may run, and only that"
        );
        let observed = fake.maximum();
        assert!(
            observed <= MAX_CONCURRENT_JJ_PROCESSES,
            "observed {observed} concurrent `gh pr` calls; the jj process cap is {MAX_CONCURRENT_JJ_PROCESSES}"
        );
    }
    #[test]
    fn a_summary_row_has_no_merge_state_to_read() {
        // The field split is structural: this test documents it by parsing a payload
        // that CARRIES mergeable and asserting the summary type ignores it.
        let parsed = parse_summaries(
            r#"[{"number":7,"state":"OPEN","headRefName":"feat/a",
        "headRefOid":"aa","updatedAt":"2026-08-01T00:00:00Z","mergeable":"CONFLICTING"}]"#,
        )
        .expect("summary row parses");
        assert_eq!(parsed[0].number, 7); // PullSummary has no mergeable field — enforced by the compiler.
    }

    #[test]
    fn a_sweep_page_reports_order_and_continuation() {
        let page = parse_sweep(
            r#"{"data":{"repository":{"pullRequests":{"pageInfo":{"hasNextPage":true},
        "nodes":[{"number":9,"updatedAt":"2026-08-02T00:00:00Z","state":"OPEN"},
                 {"number":7,"updatedAt":"2026-08-01T00:00:00Z","state":"MERGED"}]}}}}"#,
        )
        .expect("sweep page parses");
        assert!(page.has_next_page);
        assert_eq!(page.entries[0].number, 9, "newest-updated first");
        assert_eq!(page.entries[1].state, "MERGED");
    }

    /// The live batch reply's shape, with one fact payload per aliased field.
    fn facts_payload(entries: &str) -> String {
        format!("{{\"data\":{{\"repository\":{{{entries}}}}}}}")
    }
    #[test]
    fn a_null_review_decision_in_the_facts_batch_decodes_as_no_review() {
        // The forge returns explicit null for a pull request nobody reviewed; serde's
        // #[serde(default)] does not cover explicit null, and this exact reply shape
        // downgraded a whole status run to pull-state-unavailable.
        let payload = r#"{"data":{"repository":{"p134":{
        "number":134,"state":"OPEN","reviewDecision":null,
        "headRefName":"feat/x","headRefOid":"0123456789abcdef0123456789abcdef01234567",
        "updatedAt":"2026-08-30T00:00:00Z","isDraft":false,
        "url":"https://forge.example/r/pull/134",
        "headRepositoryOwner":{"login":"someone"},"baseRefName":"main",
        "mergeable":"MERGEABLE","mergeStateStatus":"CLEAN","mergeCommit":null,
        "additions":1,"deletions":0,"changedFiles":1,"headRef":{"name":"feat/x"},
        "reviews":{"nodes":[]},
        "commits":{"nodes":[{"commit":{"committedDate":"2026-08-29T00:00:00Z"}}]}
    }}}}"#;
        let facts = parse_pull_facts(payload, &[134]).expect("null reviewDecision must decode");
        assert_eq!(facts[&134].pull.review_decision, "");
    }

    #[test]
    fn null_merge_facts_remain_explicitly_unknown() {
        // A null merge fact is an incomplete forge answer, not an empty string that
        // downstream status logic could mistake for non-conflicting or on-base.
        let payload = facts_payload(
            r#""p134":{"number":134,"state":"OPEN","headRefName":"feat/x",
        "headRefOid":"0123456789abcdef0123456789abcdef01234567",
        "updatedAt":"2026-08-30T00:00:00Z","baseRefName":null,
        "mergeable":null,"mergeStateStatus":null}"#,
        );

        let facts = parse_pull_facts(&payload, &[134]).expect("null merge facts decode");
        let encoded = serde_json::to_value(&facts[&134].pull).expect("pull serialises");

        assert!(encoded["mergeable"].is_null(), "was: {encoded}");
        assert!(encoded["mergeStateStatus"].is_null(), "was: {encoded}");
        assert!(encoded["baseRefName"].is_null(), "was: {encoded}");
    }

    #[test]
    fn a_null_required_string_in_the_facts_batch_fails_to_decode() {
        let payload = facts_payload(
            r#""p134":{"number":134,"state":null,"headRefName":"feat/x",
        "headRefOid":"0123456789abcdef0123456789abcdef01234567",
        "updatedAt":"2026-08-30T00:00:00Z"}"#,
        );

        let error = parse_pull_facts(&payload, &[134])
            .expect_err("a null required field must make the batch unavailable");

        assert!(matches!(error, ForgeError::Parse { .. }), "was: {error}");
        assert!(
            error
                .to_string()
                .contains("invalid type: null, expected a string"),
            "was: {error}"
        );
    }

    #[test]
    fn facts_carry_the_full_row_the_details_and_the_newest_comment() {
        // One alias carrying every summary field the fragment asks for plus
        // mergeable CONFLICTING, and a review newer than the newest comment.
        let payload = facts_payload(
            r#""p7":{"number":7,"state":"OPEN","reviewDecision":"APPROVED","headRefName":"feat/a",
        "headRefOid":"aa","updatedAt":"2026-08-01T00:00:00Z","isDraft":false,"url":"u",
        "baseRefName":"main","mergeable":"CONFLICTING",
        "mergeStateStatus":"DIRTY","mergeCommit":null,
        "reviews":{"nodes":[{"submittedAt":"2026-08-02T00:00:00Z"}]},
        "commits":{"nodes":[{"commit":{"committedDate":"2026-08-01T12:00:00Z"}}]},
        "rollup":{"nodes":[]},"comments":{"nodes":[{"createdAt":"2026-07-30T00:00:00Z"}]}}"#,
        );
        let facts = parse_pull_facts(&payload, &[7]).expect("facts parse");
        let fact = &facts[&7];
        assert_eq!(fact.pull.mergeable.as_deref(), Some("CONFLICTING"));
        assert_eq!(
            fact.pull.head_repository_owner, None,
            "the batch does not answer the head owner; the REST read does"
        );
        assert_eq!(
            fact.details.review_predates_head,
            Some(false),
            "review is newer than the head"
        );
        assert_eq!(
            fact.newest_comment.as_deref(),
            Some("2026-08-02T00:00:00Z"),
            "the review outranks the older comment"
        );
    }

    #[test]
    fn facts_carry_diff_totals_head_ref_presence_and_tip_emptiness() {
        let payload = facts_payload(
            r#""p7":{"number":7,"state":"OPEN","headRefName":"feat/a","headRefOid":"aa",
        "updatedAt":"2026-08-01T00:00:00Z",
        "additions":0,"deletions":0,"changedFiles":0,"headRef":null,
        "rollup":{"nodes":[{"commit":{"additions":0,"deletions":0,"tree":{"oid":"same"},
        "parents":{"nodes":[{"tree":{"oid":"same"}}]}}}]}}"#,
        );
        let facts = parse_pull_facts(&payload, &[7]).expect("facts parse");
        let details = &facts[&7].details;
        assert_eq!(
            details.diff,
            Some(crate::forge::DiffTotals {
                additions: 0,
                deletions: 0,
                changed_files: 0
            }),
            "an answered zero diff is a fact, not an absence"
        );
        assert_eq!(
            details.head_ref_deleted,
            Some(true),
            "headRef null means the ref is gone"
        );
        assert_eq!(details.tip_commit_empty, Some(true));
    }

    #[test]
    fn facts_do_not_mistake_zero_line_rename_for_an_empty_tip() {
        let payload = facts_payload(
            r#""p7":{"number":7,"state":"OPEN","headRefName":"feat/a","headRefOid":"aa",
        "updatedAt":"2026-08-01T00:00:00Z","rollup":{"nodes":[{"commit":{
        "additions":0,"deletions":0,"tree":{"oid":"renamed"},
        "parents":{"nodes":[{"tree":{"oid":"original"}}]}}}]}}"#,
        );

        let facts = parse_pull_facts(&payload, &[7]).expect("facts parse");

        assert_eq!(facts[&7].details.tip_commit_empty, Some(false));
    }

    #[test]
    fn facts_do_not_mistake_a_merge_tip_for_an_empty_tip() {
        let payload = facts_payload(
            r#""p7":{"number":7,"state":"OPEN","headRefName":"feat/a","headRefOid":"aa",
        "updatedAt":"2026-08-01T00:00:00Z","rollup":{"nodes":[{"commit":{
        "additions":0,"deletions":0,"tree":{"oid":"merged"},
        "parents":{"nodes":[{"tree":{"oid":"left"}},{"tree":{"oid":"right"}}]}}}]}}"#,
        );

        let facts = parse_pull_facts(&payload, &[7]).expect("facts parse");

        assert_eq!(facts[&7].details.tip_commit_empty, Some(false));
    }

    #[test]
    fn facts_do_not_mistake_a_root_tip_for_an_empty_tip() {
        let payload = facts_payload(
            r#""p7":{"number":7,"state":"OPEN","headRefName":"feat/a","headRefOid":"aa",
        "updatedAt":"2026-08-01T00:00:00Z","rollup":{"nodes":[{"commit":{
        "additions":0,"deletions":0,"tree":{"oid":"root"},"parents":{"nodes":[]}}}]}}"#,
        );

        let facts = parse_pull_facts(&payload, &[7]).expect("facts parse");

        assert_eq!(facts[&7].details.tip_commit_empty, Some(false));
    }

    #[test]
    fn facts_do_not_guess_about_an_octopus_tip() {
        let payload = facts_payload(
            r#""p7":{"number":7,"state":"OPEN","headRefName":"feat/a","headRefOid":"aa",
        "updatedAt":"2026-08-01T00:00:00Z","rollup":{"nodes":[{"commit":{
        "additions":0,"deletions":0,"tree":{"oid":"octopus"},
        "parents":{"pageInfo":{"hasNextPage":true},
        "nodes":[{"tree":{"oid":"one"}},{"tree":{"oid":"two"}}]}}}]}}"#,
        );

        let facts = parse_pull_facts(&payload, &[7]).expect("facts parse");

        assert_eq!(facts[&7].details.tip_commit_empty, Some(false));
    }

    #[test]
    fn facts_missing_the_new_fields_answer_none_not_zero() {
        // An old recorded payload (or a forge that refused the fields) must read as
        // "not answered", never as "empty diff" — the not-consulted/nothing-found
        // distinction the whole forge module is built on.
        let payload = facts_payload(
            r#""p7":{"number":7,"state":"OPEN","headRefName":"feat/a","headRefOid":"aa",
        "updatedAt":"2026-08-01T00:00:00Z"}"#,
        );
        let facts = parse_pull_facts(&payload, &[7]).expect("facts parse");
        let details = &facts[&7].details;
        assert_eq!(details.diff, None);
        assert_eq!(details.head_ref_deleted, None);
        assert_eq!(details.tip_commit_empty, None);
    }

    #[test]
    fn a_failing_check_is_distinct_from_an_empty_rollup_in_facts() {
        let payload = facts_payload(
            r#""p11":{"number":11,"state":"OPEN","headRefName":"feat/a","headRefOid":"aa",
            "updatedAt":"2026-08-01T00:00:00Z","rollup":{"nodes":[{"commit":{
            "statusCheckRollup":{"contexts":{"nodes":[
            {"__typename":"CheckRun","conclusion":"FAILURE","name":"build"},
            {"__typename":"CheckRun","conclusion":"SUCCESS","name":"lint"}]}}}}]}}"#,
        );

        let facts = parse_pull_facts(&payload, &[11]).expect("facts parse");

        let checks = facts[&11].details.checks.as_ref().expect("consulted");
        assert!(checks.failing(), "a FAILURE conclusion is failing");
        assert_eq!(checks.hard_failure_names(), vec!["build".to_owned()]);
        assert!(checks.ran());
    }

    #[test]
    fn a_null_check_run_conclusion_is_pending_in_facts() {
        let payload = facts_payload(
            r#""p4908":{"number":4908,"state":"OPEN","headRefName":"feat/running","headRefOid":"aa",
            "updatedAt":"2026-08-01T00:00:00Z","rollup":{"nodes":[{"commit":{
            "statusCheckRollup":{"contexts":{"nodes":[{"__typename":"CheckRun",
            "name":"live-build","conclusion":null}]}}}}]}}"#,
        );

        let facts = parse_pull_facts(&payload, &[4908]).expect("facts parse");

        let checks = facts[&4908].details.checks.as_ref().expect("consulted");
        assert!(checks.ran(), "the returned check has started");
        assert!(checks.pending(), "a null conclusion is still running");
        assert!(!checks.failing(), "a running check is not failing");
    }

    #[test]
    fn pending_legacy_status_contexts_serialize_as_unfinished_check_runs() {
        let payload = facts_payload(
            r#""p4909":{"number":4909,"state":"OPEN","headRefName":"feat/running","headRefOid":"aa",
            "updatedAt":"2026-08-01T00:00:00Z","rollup":{"nodes":[{"commit":{
            "statusCheckRollup":{"contexts":{"nodes":[
            {"__typename":"StatusContext","context":"legacy-pending","state":"PENDING"},
            {"__typename":"StatusContext","context":"legacy-expected","state":"EXPECTED"}
            ]}}}}]}}"#,
        );

        let facts = parse_pull_facts(&payload, &[4909]).expect("facts parse");

        let checks = facts[&4909].details.checks.as_ref().expect("consulted");
        assert!(checks.pending(), "the status contexts are unfinished");
        assert!(!checks.failing(), "the status contexts are not failing");
        assert_eq!(
            serde_json::to_value(checks).expect("checks serialize"),
            serde_json::json!([
                {"name":"legacy-pending","conclusion":null},
                {"name":"legacy-expected","conclusion":null}
            ])
        );
    }

    #[test]
    fn an_error_status_context_is_failing_in_facts() {
        let payload = facts_payload(
            r#""p11":{"number":11,"state":"OPEN","headRefName":"feat/a","headRefOid":"aa",
            "updatedAt":"2026-08-01T00:00:00Z","rollup":{"nodes":[{"commit":{
            "statusCheckRollup":{"contexts":{"nodes":[{"__typename":"StatusContext",
            "context":"legacy-ci","state":"ERROR"}]}}}}]}}"#,
        );

        let facts = parse_pull_facts(&payload, &[11]).expect("facts parse");

        let checks = facts[&11].details.checks.as_ref().expect("consulted");
        assert!(checks.failing(), "an ERROR state is failing");
        assert_eq!(checks.hard_failure_names(), vec!["legacy-ci".to_owned()]);
    }

    #[test]
    fn an_empty_rollup_is_consulted_while_an_absent_facts_alias_is_not() {
        let payload = facts_payload(
            r#""p12":{"number":12,"state":"OPEN","headRefName":"feat/a","headRefOid":"aa",
            "updatedAt":"2026-08-01T00:00:00Z","rollup":{"nodes":[{"commit":{
            "statusCheckRollup":null}}]}},"p13":null"#,
        );

        let facts = parse_pull_facts(&payload, &[12, 13]).expect("facts parse");

        let checks = facts[&12].details.checks.as_ref().expect("consulted");
        assert!(!checks.failing(), "an absent rollup is not a failure");
        assert!(!checks.ran(), "an absent rollup means nothing ran");
        assert!(
            !facts.contains_key(&13),
            "a number the reply did not carry is not consulted, not empty"
        );
    }

    #[test]
    fn a_facts_reply_with_neither_errors_nor_a_repository_answers_nothing_loudly() {
        let error = parse_pull_facts(r#"{"data":{}}"#, &[7])
            .expect_err("a reply about nothing is not an answer");

        assert!(matches!(&error, ForgeError::Query { .. }), "was: {error}");
        assert!(
            error
                .to_string()
                .contains("neither errors nor a repository"),
            "was: {error}"
        );
    }

    #[test]
    fn a_facts_rollup_with_more_than_one_page_of_contexts_is_unavailable() {
        let payload = facts_payload(
            r#""p7":{"number":7,"state":"OPEN","headRefName":"feat/a","headRefOid":"aa",
            "updatedAt":"2026-08-01T00:00:00Z","rollup":{"nodes":[{"commit":{
            "statusCheckRollup":{"contexts":{"pageInfo":{"hasNextPage":true},"nodes":[
            {"__typename":"CheckRun","name":"green","conclusion":"SUCCESS"}]}}}}]}}"#,
        );

        let error = parse_pull_facts(&payload, &[7])
            .expect_err("a paginated check rollup must not render as complete");

        assert!(matches!(&error, ForgeError::Query { .. }), "was: {error}");
        assert!(error.to_string().contains("#7"), "was: {error}");
        assert!(error.to_string().contains("more than 100"), "was: {error}");
    }

    #[test]
    fn gated_check_suites_become_action_required_runs_and_ran_suites_are_not_repeated() {
        // The rollup shows only what ran. A suite the forge refused to start —
        // ACTION_REQUIRED with no check runs — is the approval gate a fork pull
        // request sits behind, and without it the one unconditional check reads
        // as a green pull request. A suite that ran has its runs in the rollup
        // already; a suite still undecided is not a gate.
        let payload = facts_payload(
            r#""p9":{"number":9,"state":"OPEN","headRefName":"feat/a","headRefOid":"aa",
            "updatedAt":"2026-08-01T00:00:00Z","rollup":{"nodes":[{"commit":{
            "statusCheckRollup":{"contexts":{"pageInfo":{"hasNextPage":false},"nodes":[
            {"__typename":"CheckRun","name":"lint","conclusion":"SUCCESS"},
            {"__typename":"CheckRun","name":"manual-gate","conclusion":"ACTION_REQUIRED"}]}},
            "checkSuites":{"pageInfo":{"hasNextPage":false},"nodes":[
            {"conclusion":"ACTION_REQUIRED","checkRuns":{"totalCount":0},
             "app":{"name":"GitHub Actions"},"workflowRun":{"workflow":{"name":"CI"}}},
            {"conclusion":"ACTION_REQUIRED","checkRuns":{"totalCount":0},
             "app":{"name":"Dependabot"},"workflowRun":null},
            {"conclusion":null,"checkRuns":{"totalCount":0},
             "app":{"name":"GitHub Actions"},"workflowRun":{"workflow":{"name":"Docs"}}},
            {"conclusion":"ACTION_REQUIRED","checkRuns":{"totalCount":1},
             "app":{"name":"GitHub Actions"},"workflowRun":{"workflow":{"name":"Gate"}}},
            {"conclusion":"SUCCESS","checkRuns":{"totalCount":3},
             "app":{"name":"GitHub Actions"},"workflowRun":{"workflow":{"name":"Lint"}}}]}}}]}}"#,
        );

        let facts = parse_pull_facts(&payload, &[9]).expect("facts parse");

        let checks = facts[&9].details.checks.as_ref().expect("consulted");
        let names: Vec<&str> = checks.runs.iter().map(|run| run.name.as_str()).collect();
        assert_eq!(
            names,
            ["lint", "manual-gate", "CI", "Dependabot"],
            "the rollup's runs, then one run per gated suite named by workflow or app"
        );
        assert_eq!(
            checks.action_required_names(),
            vec![
                "manual-gate".to_owned(),
                "CI".to_owned(),
                "Dependabot".to_owned()
            ]
        );
        assert_eq!(checks.hard_failure_names(), Vec::<String>::new());
        assert!(checks.failing() && !checks.has_hard_failure());
    }

    #[test]
    fn facts_keep_stale_current_and_incomparable_reviews_distinct_in_any_node_order() {
        let payload = facts_payload(
            r#""p1":{"number":1,"state":"OPEN","headRefName":"feat/stale","headRefOid":"aa",
            "updatedAt":"2026-08-01T00:00:00Z","reviews":{"nodes":[
            {"submittedAt":"2026-07-01T00:00:00Z"}]},"commits":{"nodes":[{"commit":{
            "committedDate":"2026-07-02T00:00:00Z"}}]}},
            "p2":{"number":2,"state":"OPEN","headRefName":"feat/current","headRefOid":"bb",
            "updatedAt":"2026-08-01T00:00:00Z","reviews":{"nodes":[
            {"submittedAt":"2026-07-03T00:00:00Z"}]},"commits":{"nodes":[{"commit":{
            "committedDate":"2026-07-02T00:00:00Z"}}]}},
            "p3":{"number":3,"state":"OPEN","headRefName":"feat/unreviewed","headRefOid":"cc",
            "updatedAt":"2026-08-01T00:00:00Z","reviews":{"nodes":[]},"commits":{"nodes":[{"commit":{
            "committedDate":"2026-07-02T00:00:00Z"}}]}},
            "p4":{"number":4,"state":"OPEN","headRefName":"feat/unordered","headRefOid":"dd",
            "updatedAt":"2026-08-01T00:00:00Z","reviews":{"nodes":[
            {"submittedAt":"2026-07-01T00:00:00Z"},{"submittedAt":"2026-07-05T00:00:00Z"}]},
            "commits":{"nodes":[{"commit":{"committedDate":"2026-07-02T00:00:00Z"}},
            {"commit":{"committedDate":"2026-07-04T00:00:00Z"}}]}}"#,
        );

        let facts = parse_pull_facts(&payload, &[1, 2, 3, 4]).expect("facts parse");

        assert_eq!(facts[&1].details.review_predates_head, Some(true));
        assert_eq!(facts[&2].details.review_predates_head, Some(false));
        assert_eq!(facts[&3].details.review_predates_head, None);
        assert_eq!(
            facts[&4].details.review_predates_head,
            Some(false),
            "the newest review and commit decide it, not the first listed nodes"
        );
    }

    #[test]
    fn a_not_found_alias_is_absent_and_does_not_fail_the_batch() {
        let payload =
            r#"{"data":{"repository":{"p7":{"number":7,"state":"OPEN","headRefName":"feat/a",
            "headRefOid":"aa","updatedAt":"2026-08-01T00:00:00Z"},"p300":null}},
            "errors":[{"type":"NOT_FOUND","path":["repository","p300"],"message":"not found"}]}"#
                .to_owned();
        let facts =
            parse_pull_facts(&payload, &[7, 300]).expect("a missing asked alias is tolerated");
        assert!(facts.contains_key(&7));
        assert!(!facts.contains_key(&300));
    }

    #[test]
    fn any_other_error_fails_the_whole_batch() {
        let payload = r#"{"data":{"repository":{"p7":null}},"errors":[
            {"type":"RATE_LIMITED","path":["repository","p7"],"message":"rate limited"}]}"#;
        let error = parse_pull_facts(payload, &[7])
            .expect_err("only asked NOT_FOUND aliases are tolerated");
        assert!(matches!(error, ForgeError::Query { .. }), "was: {error}");
        assert!(error.to_string().contains("rate limited"), "was: {error}");
    }

    /// The reply a token gets for a pull request whose head branch lives in a
    /// fork owned by an organization that enforces SAML for that token: the base
    /// repository answers every field, the head repository refuses `headRef`,
    /// which comes back null and named in `errors`. Recorded shape, names
    /// scrubbed (rocq-prover/rocq#22608 under a `public_repo` token, 2026-10-23).
    const SAML_REFUSED_HEAD_REF: &str = r#"{"data":{"repository":{
        "p7":{"number":7,"state":"OPEN","headRefName":"feat/sso","headRefOid":"aa",
        "updatedAt":"2026-10-23T00:00:00Z","headRepositoryOwner":{"login":"sso-org"},
        "additions":3,"deletions":1,"changedFiles":2,"headRef":null,"body":"why"},
        "p8":{"number":8,"state":"OPEN","headRefName":"feat/open","headRefOid":"bb",
        "updatedAt":"2026-10-23T00:00:00Z","headRef":{"name":"feat/open"}}}},
        "errors":[{"type":"FORBIDDEN","path":["repository","p7","headRef"],
        "extensions":{"saml_failure":true,"ip_allow_list_failure":false},
        "locations":[{"line":1,"column":240}],
        "message":"Resource protected by organization SAML enforcement. You must grant your Personal Access token access to this organization."}]}"#;

    #[test]
    fn a_head_ref_the_token_may_not_read_is_unanswered_and_the_row_stands() {
        let facts = parse_pull_facts(SAML_REFUSED_HEAD_REF, &[7, 8])
            .expect("a refused head ref is one unanswered field, not a failed batch");

        let refused = &facts[&7];
        assert_eq!(
            refused.details.head_ref_deleted, None,
            "the null beside the refusal is no answer: read as deleted, it raises a false incident"
        );
        assert_eq!(refused.pull.head_ref_name, "feat/sso");
        assert_eq!(
            refused.details.diff,
            Some(crate::forge::DiffTotals {
                additions: 3,
                deletions: 1,
                changed_files: 2
            })
        );
        assert_eq!(refused.details.body.as_deref(), Some("why"));
        assert_eq!(
            facts[&8].details.head_ref_deleted,
            Some(false),
            "the refusal names one alias, not the batch"
        );
    }

    /// One live chunk holds both tolerated errors and two null head refs that
    /// mean different things: the refused one is no answer, the one no error
    /// names is a deleted ref. Recorded shape, names scrubbed (rocq-prover/rocq
    /// #22608, #1 and #999999 asked together, 2026-10-23).
    #[test]
    fn a_refused_head_ref_a_deleted_one_and_an_unknown_number_read_apart_in_one_reply() {
        let payload = r#"{"data":{"repository":{
            "p7":{"number":7,"state":"OPEN","headRefName":"feat/sso","headRefOid":"aa",
            "updatedAt":"2026-10-23T00:00:00Z","headRepositoryOwner":{"login":"sso-org"},
            "headRef":null},
            "p1":{"number":1,"state":"CLOSED","headRefName":"fix/old","headRefOid":"bb",
            "updatedAt":"2011-10-13T12:19:58Z","headRepositoryOwner":{"login":"someone"},
            "headRef":null},
            "p300":null}},
            "errors":[{"type":"NOT_FOUND","path":["repository","p300"],
            "message":"Could not resolve to a PullRequest with the number of 300."},
            {"type":"FORBIDDEN","path":["repository","p7","headRef"],
            "extensions":{"saml_failure":true,"ip_allow_list_failure":false},
            "message":"Resource protected by organization SAML enforcement."}]}"#;

        let facts = parse_pull_facts(payload, &[7, 1, 300])
            .expect("both tolerated errors in one reply leave every other row standing");

        assert_eq!(
            facts[&7].details.head_ref_deleted, None,
            "the null beside the refusal is no answer"
        );
        assert_eq!(
            facts[&1].details.head_ref_deleted,
            Some(true),
            "a null no error names is a deleted ref, whatever else the reply refused"
        );
        assert!(!facts.contains_key(&300), "an unknown number is absent");
    }

    #[test]
    fn a_tolerated_refusal_does_not_excuse_an_error_beside_it() {
        let payload = r#"{"data":{"repository":{
            "p7":{"number":7,"state":"OPEN","headRefName":"feat/sso","headRefOid":"aa",
            "updatedAt":"2026-10-23T00:00:00Z","headRef":null,"body":null}}},
            "errors":[{"type":"FORBIDDEN","path":["repository","p7","headRef"],
            "message":"head ref refused"},
            {"type":"FORBIDDEN","path":["repository","p7","body"],"message":"body refused"}]}"#;

        let error = parse_pull_facts(payload, &[7])
            .expect_err("an error that is not tolerated fails the batch beside one that is");

        assert!(matches!(error, ForgeError::Query { .. }), "was: {error}");
        let detail = error.to_string();
        assert!(detail.contains("body refused"), "was: {detail}");
        assert!(
            !detail.contains("head ref refused"),
            "the tolerated refusal is not why the batch failed: {detail}"
        );
    }

    #[test]
    fn a_refusal_of_anything_but_an_asked_head_ref_fails_the_whole_batch() {
        for path in [
            r#"["repository","p7","body"]"#,
            r#"["repository","p7"]"#,
            r#"["repository","p9","headRef"]"#,
            r#"["repository","p7","headRef","name"]"#,
            r#"["viewer","p7","headRef"]"#,
        ] {
            let payload = format!(
                r#"{{"data":{{"repository":{{"p7":{{"number":7,"state":"OPEN",
                "headRefName":"feat/a","headRefOid":"aa","updatedAt":"2026-08-01T00:00:00Z",
                "headRef":null}}}}}},"errors":[{{"type":"FORBIDDEN","path":{path},
                "message":"forbidden"}}]}}"#
            );

            let error = parse_pull_facts(&payload, &[7])
                .expect_err("only an asked alias's own headRef may go unanswered");

            assert!(
                matches!(error, ForgeError::Query { .. }),
                "{path} was: {error}"
            );
        }
    }

    #[test]
    fn any_error_at_exactly_an_asked_head_ref_leaves_it_unanswered() {
        // Whatever the forge calls the failure, a null head ref it names in
        // `errors` is no answer; only a null no error names is a deleted ref.
        for kind in [r#""type":"INTERNAL","#, ""] {
            let payload = format!(
                r#"{{"data":{{"repository":{{"p7":{{"number":7,"state":"OPEN",
                "headRefName":"feat/a","headRefOid":"aa","updatedAt":"2026-08-01T00:00:00Z",
                "headRef":null}}}}}},"errors":[{{{kind}"path":["repository","p7","headRef"],
                "message":"head ref unavailable"}}]}}"#
            );

            let facts = parse_pull_facts(&payload, &[7])
                .expect("an error at an asked alias's headRef leaves the row standing");

            assert_eq!(facts[&7].details.head_ref_deleted, None, "{kind}");
        }
    }

    #[test]
    fn a_facts_alias_reads_back_as_its_asked_number_and_only_as_written() {
        for number in [0, 7, 300, u64::MAX] {
            let alias = FactsAlias(number).to_string();
            assert_eq!(
                FactsAlias::asked(&alias, &[number]),
                Some(number),
                "{alias}"
            );
            assert_eq!(
                FactsAlias::asked(&alias, &[]),
                None,
                "{alias} was not asked"
            );
        }
        for key in ["p07", "p+7", "p", "7", "q7", "p7 ", "p18446744073709551616"] {
            assert_eq!(
                FactsAlias::asked(key, &[0, 7]),
                None,
                "{key} is no alias the query writes"
            );
        }
    }

    /// A `gh` first on `PATH` that prints `reply` on stdout and `complaint` on
    /// stderr, then exits 1: what `gh api` does when it fails.
    ///
    /// A REST head-owner call (`gh api repos/<slug>/pulls/<number>`) is
    /// answered on its own: with the pull request `rest_pull` wrote, else with
    /// the forge's 404 body, as gh prints it.
    fn replying_gh(
        environment: &EnvironmentGuard,
        reply: &str,
        complaint: &str,
    ) -> tempfile::TempDir {
        let directory = tempfile::tempdir().expect("temporary fake gh directory");
        let reply_path = directory.path().join("reply");
        let complaint_path = directory.path().join("complaint");
        let rest = directory.path().join("rest");
        fs::write(&reply_path, reply).expect("write fake gh reply");
        fs::write(&complaint_path, complaint).expect("write fake gh complaint");
        fs::create_dir_all(&rest).expect("fake gh REST directory");
        install_fake_gh(
            environment,
            directory.path(),
            &format!(
                r#"#!/bin/sh
for argument in "$@"; do
    case "$argument" in
        repos/*/pulls/*)
            number=${{argument##*/}}
            if [ -f '{rest}/'"$number" ]; then
                cat '{rest}/'"$number"
                exit 0
            fi
            printf '%s' '{{"message":"Not Found","status":"404"}}'
            echo 'gh: Not Found (HTTP 404)' >&2
            exit 1
            ;;
    esac
done
cat '{reply}'
cat '{complaint}' >&2
exit 1
"#,
                rest = rest.display(),
                reply = reply_path.display(),
                complaint = complaint_path.display(),
            ),
        );
        directory
    }

    #[test]
    fn a_direct_forge_identity_refusal_writes_one_receipt() {
        let _lock = environment_lock();
        let environment =
            EnvironmentGuard::capture(&["PATH", "OMP_SESSION_ID", "KNIVES_GH_CALL_LOG_DIR"]);
        environment.set("OMP_SESSION_ID", "01234567-89ab-cdef-0123-456789abcdef");
        let errors = r#""errors":[{"type":"RATE_LIMITED","message":"Query refused"}]"#;
        for data in [
            "null".to_owned(),
            format!("{{\"field\":\"{}\"}}", "x".repeat(5000)),
        ] {
            let logs = tempfile::tempdir().expect("receipt directory");
            environment.set(
                "KNIVES_GH_CALL_LOG_DIR",
                logs.path().to_str().expect("fixture path"),
            );
            let body = format!("{{\"data\":{data},{errors}}}");
            let gh = replying_gh(
                &environment,
                &format!("HTTP/2 200 OK\nX-Ratelimit-Resource: graphql\r\n\r\n{body}"),
                "gh: Query refused\n",
            );

            CliForge
                .repo_identity(gh.path(), "https://forge.example/acme/widgets", "")
                .expect_err("GitHub refused the identity lookup");
            let days = fs::read_dir(logs.path()).expect("read receipt directory");
            let rows = days
                .flat_map(|day| fs::read_dir(day.expect("day").path()).expect("read day"))
                .map(|file| {
                    fs::read_to_string(file.expect("receipt file").path()).expect("receipt")
                })
                .collect::<String>();
            assert_eq!(rows.lines().count(), 1, "{rows}");
            let receipt: serde_json::Value = serde_json::from_str(&rows).expect("receipt JSON");
            assert_eq!(receipt.get("http_status"), Some(&serde_json::json!(200)));
            let response_body = receipt
                .get("response_body")
                .and_then(serde_json::Value::as_str)
                .expect("stored JSON response fields");
            let saved: serde_json::Value =
                serde_json::from_str(response_body).expect("body fields JSON");
            assert_eq!(
                saved,
                serde_json::json!({"errors": [{"type":"RATE_LIMITED","message":"Query refused"}]})
            );
            assert_eq!(
                receipt.get("rate_limit_headers"),
                Some(&serde_json::json!({"x-ratelimit-resource":"graphql"}))
            );
            assert_eq!(receipt.get("refusal"), Some(&serde_json::json!("graphql")));
        }
    }

    #[test]
    fn direct_forge_uses_the_child_repository_for_credential_attribution() {
        let _lock = environment_lock();
        let environment = EnvironmentGuard::capture(&[
            "PATH",
            "OMP_SESSION_ID",
            "KNIVES_GH_CALL_LOG_DIR",
            "GH_CONFIG_DIR",
            "GH_HOST",
            "GH_REPO",
            "GH_TOKEN",
            "GH_ENTERPRISE_TOKEN",
        ]);
        let scratch = tempfile::tempdir().expect("scratch");
        let repo = scratch.path();
        let logs = repo.join("receipts");
        fs::write(
            repo.join("hosts.yml"),
            "forge.example:\n    user: fixture\n",
        )
        .expect("write configured Enterprise host");
        environment.set("OMP_SESSION_ID", "01234567-89ab-cdef-0123-456789abcdef");
        environment.set("KNIVES_GH_CALL_LOG_DIR", logs.to_str().expect("logs path"));
        environment.set("GH_CONFIG_DIR", repo.to_str().expect("config path"));
        environment.remove("GH_HOST");
        environment.remove("GH_REPO");
        environment.set("GH_TOKEN", "SyntheticPublic");
        environment.set("GH_ENTERPRISE_TOKEN", "SyntheticEnterprise");
        for args in [
            &["init", "-q"][..],
            &[
                "remote",
                "add",
                "origin",
                concat!("https://github", ".com/acme/widgets.git"),
            ],
        ] {
            assert!(
                Command::new("git")
                    .args(args)
                    .current_dir(repo)
                    .status()
                    .expect("start git")
                    .success()
            );
        }
        let _gh = replying_gh(&environment, "", "GraphQL: API rate limit exceeded.\n");
        let output = CliForge::output(repo, &["pr", "list"]).expect("run direct forge child");
        assert_eq!(output.status.code(), Some(1));
        let rows: String = fs::read_dir(logs)
            .expect("read logs")
            .flat_map(|day| fs::read_dir(day.expect("read day").path()).expect("read day files"))
            .map(|file| {
                fs::read_to_string(file.expect("read file path").path()).expect("read file")
            })
            .collect();
        let receipt: serde_json::Value = serde_json::from_str(&rows).expect("one JSON receipt");
        assert_eq!(
            receipt["token_source"], "GH_TOKEN",
            "child checkout chooses the host"
        );
        assert!(!rows.contains("Synthetic"));
    }

    #[test]
    fn a_direct_forge_typed_refusal_reads_gh_s_trace_and_returns_gh_s_own_stderr() {
        let _lock = environment_lock();
        let environment = EnvironmentGuard::capture(&[
            "PATH",
            "OMP_SESSION_ID",
            "KNIVES_GH_CALL_LOG_DIR",
            "GH_DEBUG",
            "DEBUG",
        ]);
        let scratch = tempfile::tempdir().expect("scratch");
        let repo = scratch.path();
        let logs = repo.join("receipts");
        environment.set("OMP_SESSION_ID", "01234567-89ab-cdef-0123-456789abcdef");
        environment.set("KNIVES_GH_CALL_LOG_DIR", logs.to_str().expect("logs path"));
        environment.remove("GH_DEBUG");
        environment.remove("DEBUG");
        let line = "GraphQL: API rate limit already exceeded for installation ID 170684165.\n";
        // What gh writes under `GH_DEBUG=api`, which knives asks for here.
        let trace = concat!(
            "* Request at 2026-12-30 16:09:33.310425259 +0000 UTC m=+0.100225063\n",
            "* Request to https://api.github.localhost/graphql\n",
            "> POST /graphql HTTP/1.1\n",
            "\n",
            "< HTTP/1.1 200 OK\n",
            "< X-Ratelimit-Remaining: 0\n",
            "< X-Ratelimit-Resource: graphql\n",
            "\n",
            "{\n",
            "  \"data\": null,\n",
            "  \"errors\": [\n",
            "    {\n",
            "      \"type\": \"RATE_LIMITED\",\n",
            "      \"message\": \"API rate limit already exceeded for installation ID 170684165.\"\n",
            "    }\n",
            "  ]\n",
            "}\n",
            "\n",
            "* Request took 6.60813ms\n",
        );
        let _gh = replying_gh(&environment, "", &format!("{trace}{line}"));
        let output = CliForge::output(repo, &["pr", "list"]).expect("run direct forge child");
        assert_eq!(output.status.code(), Some(1));
        assert_eq!(String::from_utf8_lossy(&output.stderr), line);
        let rows: String = fs::read_dir(logs)
            .expect("read logs")
            .flat_map(|day| fs::read_dir(day.expect("read day").path()).expect("read day files"))
            .map(|file| {
                fs::read_to_string(file.expect("read file path").path()).expect("read file")
            })
            .collect();
        let receipt: serde_json::Value = serde_json::from_str(&rows).expect("one JSON receipt");
        assert_eq!(receipt["refusal"], "graphql");
        assert_eq!(receipt["http_status"], 200);
        assert_eq!(
            receipt["rate_limit_headers"],
            serde_json::json!({"x-ratelimit-remaining": "0", "x-ratelimit-resource": "graphql"})
        );
    }

    /// Gives `replying_gh`'s fake a REST answer for one pull request.
    fn rest_pull(gh: &tempfile::TempDir, number: u64, login: &str) {
        fs::write(
            gh.path().join("rest").join(number.to_string()),
            format!(
                r#"{{"number":{number},"head":{{"ref":"feat/a",
                "repo":{{"owner":{{"login":"{login}"}}}}}}}}"#
            ),
        )
        .expect("write fake gh REST reply");
    }

    fn upstream() -> RepoIdentity {
        RepoIdentity {
            name_with_owner: "our-org/upstream".to_owned(),
            id: "R_upstream".to_owned(),
        }
    }

    /// The stderr `CliForge` reports for a reply its parser refused with
    /// `detail`, after `gh_stderr`.
    fn refused_stderr(gh_stderr: &str, detail: &str) -> String {
        let refusal = ForgeError::Query {
            detail: detail.to_owned(),
        };
        format!("{gh_stderr}\nknives refused the reply: {refusal}")
    }

    /// Whether `error` is gh's exit 1 reported with exactly `expected` as stderr.
    fn is_exit_one_with(error: &ForgeError, expected: &str) -> bool {
        matches!(error, ForgeError::Command { code: 1, stderr, .. } if stderr == expected)
    }

    /// A facts reply refusing `body`, which no parser tolerates.
    const BODY_REFUSED: &str = r#"{"data":{"repository":{"p7":{"number":7,"state":"OPEN",
        "headRefName":"feat/a","headRefOid":"aa","updatedAt":"2026-08-01T00:00:00Z","body":null}}},
        "errors":[{"type":"FORBIDDEN","path":["repository","p7","body"],
        "message":"body forbidden"}]}"#;

    /// What the facts parser says of `BODY_REFUSED`: the message and its field.
    const BODY_REFUSED_DETAIL: &str = "body forbidden (at repository.p7.body)";

    #[test]
    fn cli_forge_reads_the_facts_gh_prints_beside_a_head_ref_refusal() {
        // `gh api graphql` exits 1 whenever the reply carries `errors`, and still
        // prints the reply. That exit alone must not discard every answer the
        // forge gave: status read it as "pull request state unavailable".
        let _environment = environment_lock();
        let environment = EnvironmentGuard::capture(&["PATH"]);
        let gh = replying_gh(
            &environment,
            SAML_REFUSED_HEAD_REF,
            "gh: Resource protected by organization SAML enforcement.",
        );
        rest_pull(&gh, 7, "our-org");
        rest_pull(&gh, 8, "someone");

        let facts = CliForge
            .pull_facts(gh.path(), &upstream(), &[7, 8])
            .expect("the reply is read past gh's exit");

        assert_eq!(facts[&7].details.head_ref_deleted, None);
        assert_eq!(facts[&8].details.head_ref_deleted, Some(false));
        // The head owner the batch no longer asks for, read beside it.
        assert_eq!(
            facts[&7]
                .pull
                .head_repository_owner
                .as_ref()
                .map(|account| account.login.as_str()),
            Some("our-org")
        );
    }

    #[test]
    fn cli_forge_reads_the_facts_gh_prints_beside_an_unknown_number() {
        // The same exit for a number the forge does not know: the asked alias
        // is absent, the REST head-owner call for it is a 404, and every other
        // row stands.
        let _environment = environment_lock();
        let environment = EnvironmentGuard::capture(&["PATH"]);
        let gh = replying_gh(
            &environment,
            r#"{"data":{"repository":{"p7":{"number":7,"state":"OPEN","headRefName":"feat/a",
            "headRefOid":"aa","updatedAt":"2026-08-01T00:00:00Z"},"p300":null}},
            "errors":[{"type":"NOT_FOUND","path":["repository","p300"],
            "message":"Could not resolve to a PullRequest with the number of 300."}]}"#,
            "gh: Could not resolve to a PullRequest with the number of 300.",
        );
        rest_pull(&gh, 7, "our-org");

        let facts = CliForge
            .pull_facts(gh.path(), &upstream(), &[7, 300])
            .expect("an unknown asked number is absent, not a failed batch");

        assert!(facts.contains_key(&7));
        assert!(!facts.contains_key(&300));
    }

    #[test]
    fn cli_forge_keeps_the_command_failure_and_names_the_refusal_for_a_refused_body() {
        // A reply the parser refuses keeps the command's failure, gh's stderr,
        // and the refusal beside it.
        let _environment = environment_lock();
        let environment = EnvironmentGuard::capture(&["PATH"]);
        let gh = replying_gh(&environment, BODY_REFUSED, "gh: body forbidden");

        let error = CliForge
            .pull_facts(gh.path(), &upstream(), &[7])
            .expect_err("a refusal of anything but headRef fails the batch");

        assert!(
            is_exit_one_with(
                &error,
                &refused_stderr("gh: body forbidden", BODY_REFUSED_DETAIL)
            ),
            "was: {error}"
        );
    }

    #[test]
    fn cli_forge_keeps_gh_stderr_alone_for_a_failure_that_printed_no_graphql_reply() {
        let _environment = environment_lock();
        let environment = EnvironmentGuard::capture(&["PATH"]);
        let gh = replying_gh(
            &environment,
            r#"{"message":"Bad credentials","status":"401"}"#,
            "gh: Bad credentials (HTTP 401)",
        );

        let error = CliForge
            .pull_facts(gh.path(), &upstream(), &[7])
            .expect_err("a failure that printed no GraphQL reply stays the command's");

        assert!(
            is_exit_one_with(&error, "gh: Bad credentials (HTTP 401)"),
            "was: {error}"
        );
    }

    #[test]
    fn cli_forge_keeps_the_command_failure_beside_a_reply_naming_no_errors() {
        // Only a reply naming errors explains gh's exit 1. One naming none is no
        // answer, however whole its data looks, and holds no refusal to report.
        let _environment = environment_lock();
        let environment = EnvironmentGuard::capture(&["PATH"]);
        for errors in [r#""errors":[]"#, r#""errors":null"#] {
            let gh = replying_gh(
                &environment,
                &format!(
                    r#"{{"data":{{"repository":{{"p7":{{"number":7,"state":"OPEN",
                    "headRefName":"feat/a","headRefOid":"aa",
                    "updatedAt":"2026-08-01T00:00:00Z"}}}}}},{errors}}}"#
                ),
                "gh: something went wrong",
            );

            let error = CliForge
                .pull_facts(gh.path(), &upstream(), &[7])
                .expect_err("gh's exit stands when the reply names no error");

            assert!(
                is_exit_one_with(&error, "gh: something went wrong"),
                "{errors} was: {error}"
            );
        }
    }

    #[test]
    fn cli_forge_says_no_stderr_where_gh_wrote_none() {
        // gh can fail without a word on stderr: the failure says so, and still
        // names the refusal when knives refused the reply.
        let _environment = environment_lock();
        let environment = EnvironmentGuard::capture(&["PATH"]);
        let gh = replying_gh(&environment, BODY_REFUSED, "");

        let error = CliForge
            .pull_facts(gh.path(), &upstream(), &[7])
            .expect_err("a refusal of anything but headRef fails the batch");

        assert!(
            is_exit_one_with(&error, &refused_stderr("no stderr", BODY_REFUSED_DETAIL)),
            "was: {error}"
        );

        let gh = replying_gh(
            &environment,
            r#"{"message":"Bad credentials","status":"401"}"#,
            "",
        );

        let error = CliForge
            .pull_facts(gh.path(), &upstream(), &[7])
            .expect_err("a failure that printed no GraphQL reply stays the command's");

        assert!(is_exit_one_with(&error, "no stderr"), "was: {error}");
    }

    #[test]
    fn cli_forge_keeps_the_command_failure_for_sweep_timeline_and_consumer_replies_with_errors() {
        // These parsers tolerate no error, so gh's exit 1 stays each call's
        // failure, with the refusal beside gh's stderr.
        let _environment = environment_lock();
        let environment = EnvironmentGuard::capture(&["PATH"]);

        let saml = "Resource protected by organization SAML enforcement.";
        let gh = replying_gh(
            &environment,
            &format!(
                r#"{{"data":{{"repository":null}},"errors":[{{"type":"FORBIDDEN",
                "path":["repository"],"message":"{saml}"}}]}}"#
            ),
            &format!("gh: {saml}"),
        );
        let error = CliForge
            .sweep(gh.path(), &upstream())
            .expect_err("a sweep reply with errors is no answer");
        assert!(
            is_exit_one_with(&error, &refused_stderr(&format!("gh: {saml}"), saml)),
            "sweep was: {error}"
        );

        let missing = "Could not resolve to a PullRequest with the number of 7.";
        let gh = replying_gh(
            &environment,
            &format!(
                r#"{{"data":{{"repository":{{"pullRequest":null}}}},"errors":[{{"type":"NOT_FOUND",
                "path":["repository","pullRequest"],"message":"{missing}"}}]}}"#
            ),
            &format!("gh: {missing}"),
        );
        let error = CliForge
            .pull_timeline(gh.path(), &upstream(), 7)
            .expect_err("a timeline reply with errors is no answer");
        assert!(
            is_exit_one_with(&error, &refused_stderr(&format!("gh: {missing}"), missing)),
            "timeline was: {error}"
        );

        let unknown = "Could not resolve to a Repository with the name 'our-org/consumer'.";
        let gh = replying_gh(
            &environment,
            &format!(
                r#"{{"data":{{"repository":null}},"errors":[{{"type":"NOT_FOUND",
                "path":["repository"],"message":"{unknown}"}}]}}"#
            ),
            &format!("gh: {unknown}"),
        );
        let error = CliForge
            .consumer_head(gh.path(), "our-org/consumer")
            .expect_err("a consumer-head reply with errors is no answer");
        assert!(
            is_exit_one_with(&error, &refused_stderr(&format!("gh: {unknown}"), unknown)),
            "consumer head was: {error}"
        );
    }

    #[test]
    fn the_newest_comment_is_the_max_of_comments_and_reviews() {
        let payload = facts_payload(
            r#""p7":{"number":7,"state":"OPEN","headRefName":"feat/a","headRefOid":"aa",
            "updatedAt":"2026-08-01T00:00:00Z",
            "reviews":{"nodes":[{"submittedAt":"2026-08-02T00:00:00Z"}]},
            "comments":{"nodes":[{"createdAt":"2026-08-03T00:00:00Z"}]}}"#,
        );
        let facts = parse_pull_facts(&payload, &[7]).expect("facts parse");
        assert_eq!(
            facts[&7].newest_comment.as_deref(),
            Some("2026-08-03T00:00:00Z")
        );
    }

    #[test]
    fn the_body_and_unresolved_review_threads_are_read_from_the_facts_row() {
        let payload = facts_payload(
            r###""p7":{"number":7,"state":"OPEN","headRefName":"feat/a","headRefOid":"aa",
            "updatedAt":"2026-08-01T00:00:00Z",
            "body":"## Overview\nfix\n",
            "reviewThreads":{"pageInfo":{"hasNextPage":false},"nodes":[
            {"isResolved":true},{"isResolved":false},{"isResolved":false}]}}"###,
        );
        let facts = parse_pull_facts(&payload, &[7]).expect("facts parse");
        let details = &facts[&7].details;
        assert_eq!(details.body.as_deref(), Some("## Overview\nfix\n"));
        assert_eq!(details.unresolved_review_threads, Some(2));
        let query = pull_facts_query(&[7]);
        assert!(query.contains(" body "), "was: {query}");
        assert!(
            query.contains(
                "reviewThreads(first: 100) { pageInfo { hasNextPage } nodes { isResolved } }"
            ),
            "was: {query}"
        );
    }

    #[test]
    fn a_facts_row_without_body_or_threads_answers_none_for_both() {
        // An old recorded payload, or a forge that refused the fields: "not
        // answered", never "no body" or "no threads".
        let payload = facts_payload(
            r#""p7":{"number":7,"state":"OPEN","headRefName":"feat/a","headRefOid":"aa",
            "updatedAt":"2026-08-01T00:00:00Z"}"#,
        );
        let facts = parse_pull_facts(&payload, &[7]).expect("facts parse");
        let details = &facts[&7].details;
        assert_eq!(details.body, None);
        assert_eq!(details.unresolved_review_threads, None);
    }

    #[test]
    fn a_second_page_of_review_threads_leaves_the_count_unanswered_without_failing() {
        // Unlike the rollup and suite refusals, a long-lived pull request with more
        // than 100 review threads is realistic, and `facts_from` serves `status`
        // and `sync` too: the count reads as unanswered and everything else stands.
        let payload = facts_payload(
            r#""p7":{"number":7,"state":"OPEN","headRefName":"feat/a","headRefOid":"aa",
            "updatedAt":"2026-08-01T00:00:00Z","body":"text",
            "reviewThreads":{"pageInfo":{"hasNextPage":true},"nodes":[{"isResolved":false}]}}"#,
        );
        let facts =
            parse_pull_facts(&payload, &[7]).expect("a truncated thread list is not an error");
        let details = &facts[&7].details;
        assert_eq!(details.unresolved_review_threads, None);
        assert_eq!(details.body.as_deref(), Some("text"));
    }

    #[test]
    fn consumer_head_query_parses_the_default_branch_and_commit() {
        let head = parse_consumer_head(
            r#"{"data":{"repository":{"defaultBranchRef":{"name":"main","target":{"oid":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}}}}}"#,
        )
        .expect("consumer head parses");

        assert_eq!(head.branch, "main");
        assert_eq!(head.commit, "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa");
        let query = consumer_head_query();
        assert!(query.contains("defaultBranchRef"), "was: {query}");
        assert!(query.contains("target { oid }"), "was: {query}");
    }

    #[test]
    fn a_repo_identity_exposes_and_splits_the_forges_own_name() {
        let identity = parse_identity(r#"{"nameWithOwner":"our-org/some-repo","id":"R_kgDOxyz"}"#)
            .expect("identity parses");
        assert_eq!(
            identity.split().expect("owner/repo"),
            ("our-org", "some-repo")
        );

        let error = RepoIdentity {
            name_with_owner: "bare".to_owned(),
            id: "R_kgDOxyz".to_owned(),
        }
        .split()
        .expect_err("an unsplittable identity cannot be queried");
        assert!(matches!(error, ForgeError::Target { .. }), "was: {error}");
    }
    #[test]
    fn cache_list_contract_names_its_repository_and_omits_live_merge_state_fields() {
        let args = summary_list_args("our-org/some-repo");
        assert_eq!(
            args,
            [
                "pr",
                "list",
                "-R",
                "our-org/some-repo",
                "--state",
                "all",
                "--limit",
                "300",
                "--json",
                "number,state,reviewDecision,headRefName,headRefOid,updatedAt,isDraft,url,\
     baseRefName,mergeCommit"
            ]
        );
        assert!(!summary_fields().contains("mergeable"));
        assert!(!summary_fields().contains("mergeStateStatus"));
        assert!(!summary_fields().contains("headRepositoryOwner"));
    }

    #[test]
    fn the_head_owner_pages_cover_the_window_the_wide_list_reaches() {
        // The two must agree: a row the list returns whose owner no page
        // answers costs a call of its own.
        // The literal limit of the list arguments is the one the pages cover:
        // `REST_PAGES` is derived from `PR_LIST_LIMIT`, so only this pair can
        // drift.
        assert_eq!(summary_list_args("our-org/work").get(7), Some(&"300"));
        assert_eq!(PR_LIST_LIMIT, 300);
        assert_eq!(
            head_owner_page_path("our-org/work", 2),
            "repos/our-org/work/pulls?state=all&per_page=100&page=2"
        );
        assert_eq!(
            head_owner_path("our-org/work", 7),
            "repos/our-org/work/pulls/7"
        );
    }

    #[test]
    fn a_head_owner_page_answers_every_row_including_a_deleted_head_repository() {
        let page = r#"[
        {"number":7,"head":{"ref":"feat/a","repo":{"owner":{"login":"our-org"}}}},
        {"number":8,"head":{"ref":"main","repo":{"owner":{"login":"someone"}}}},
        {"number":9,"head":{"ref":"feat/gone","repo":null}}]"#;

        let owners = parse_head_owners(page).expect("a REST page parses");

        assert_eq!(owner_login(&owners, 7), Some("our-org"));
        assert_eq!(owner_login(&owners, 8), Some("someone"));
        // An answered absence: the head repository is gone, so #9 is ours
        // neither way, and the number is never asked again.
        assert_eq!(owners.get(&9), Some(&None));
        assert_eq!(owners.get(&10), None);
    }

    #[test]
    fn one_pull_request_answers_its_own_head_owner() {
        let pull = r#"{"number":7,"head":{"ref":"feat/a",
        "repo":{"owner":{"login":"our-org"}}}}"#;

        assert_eq!(
            parse_head_owner(pull).expect("a REST pull request parses"),
            Some(Account {
                login: "our-org".to_owned()
            })
        );
    }

    #[test]
    fn only_a_number_no_page_answered_is_asked_for_on_its_own() {
        let owners = BTreeMap::from([
            (
                7,
                Some(Account {
                    login: "our-org".to_owned(),
                }),
            ),
            (9, None),
        ]);

        // #9 is answered, #11 is not, and asking twice is still one call.
        assert_eq!(missing_owners(&owners, [7, 9, 11, 11].into_iter()), [11]);
    }

    #[test]
    fn a_row_only_an_author_search_finds_gets_its_head_owner_from_a_call_of_its_own() {
        // The pages cover the window the wide list reaches, but an author
        // search reaches past it: #900 is on no page, so only a call for #900
        // answers its owner. The forge refuses GraphQL's head owner, as an
        // organisation closed to classic tokens does, so nothing else can.
        let _environment = environment_lock();
        let environment = EnvironmentGuard::capture(&["PATH"]);
        let gh = tempfile::tempdir().expect("fake gh directory");
        install_fake_gh(
            &environment,
            gh.path(),
            r#"#!/bin/sh
echo "$*" >> "$(dirname "$0")/calls.log"
case " $* " in
  *" pr list "*)
    case "$*" in
      *headRepositoryOwner*)
        echo 'GraphQL: closed-org forbids access via a personal access token (classic).' >&2
        exit 1 ;;
      *"author:me"*) echo '[{"number":900,"state":"OPEN","headRefName":"feat/old","headRefOid":"bb","updatedAt":"2026-01-01T00:00:00Z","url":"u900","baseRefName":"main"}]' ;;
      *) echo '[{"number":7,"state":"OPEN","headRefName":"main","headRefOid":"aa","updatedAt":"2026-08-01T00:00:00Z","url":"u7","baseRefName":"main"},{"number":8,"state":"OPEN","headRefName":"feat/a","headRefOid":"ab","updatedAt":"2026-08-01T00:00:00Z","url":"u8","baseRefName":"main"}]' ;;
    esac ;;
  *" api "*)
    case "$2" in
      *"/pulls?"*"&page=1") echo '[{"number":7,"head":{"ref":"main","repo":{"owner":{"login":"closed-org"}}}},{"number":8,"head":{"ref":"feat/a","repo":{"owner":{"login":"me"}}}}]' ;;
      *"/pulls?"*) echo '[]' ;;
      *"/pulls/900") echo '{"number":900,"head":{"ref":"feat/old","repo":{"owner":{"login":"me"}}}}' ;;
      *) printf '%s' '{"message":"Not Found","status":"404"}'; echo 'gh: Not Found (HTTP 404)' >&2; exit 1 ;;
    esac ;;
  *) echo "unexpected gh $*" >&2; exit 1 ;;
esac
"#,
        );
        let target = RepoIdentity {
            name_with_owner: "up-org/up".to_owned(),
            id: "R_up".to_owned(),
        };

        let rows = CliForge
            .list_pull_requests(gh.path(), &target, &["me".to_owned()])
            .expect("the list reads past the refused field");

        let owner = |number: u64| {
            rows.iter()
                .find(|row| row.number == number)
                .and_then(|row| row.head_repository_owner.as_ref())
                .map(|account| account.login.as_str())
        };
        assert_eq!(rows.len(), 3);
        assert_eq!(owner(7), Some("closed-org"));
        assert_eq!(owner(8), Some("me"));
        assert_eq!(owner(900), Some("me"), "the call for the row no page holds");
        // One call for #900, and none for a row a page answered.
        let calls = fs::read_to_string(gh.path().join("calls.log")).expect("read the calls");
        let asked = |path: &str| {
            let expected = format!("api {path} --include");
            calls.lines().filter(|line| *line == expected).count()
        };
        assert_eq!(asked("repos/up-org/up/pulls/900"), 1, "{calls}");
        assert_eq!(asked("repos/up-org/up/pulls/7"), 0, "{calls}");
        assert_eq!(asked("repos/up-org/up/pulls/8"), 0, "{calls}");
    }

    #[test]
    fn only_the_forges_404_means_no_such_pull_request() {
        // Everything else is the call's own failure: tolerating a 401 would
        // read "this token cannot see the repository" as "no such number",
        // and every row would silently stop being ours.
        assert!(names_no_such_pull_request(
            r#"{"message":"Not Found","status":"404"}"#
        ));
        for reply in [
            r#"{"message":"Bad credentials","status":"401"}"#,
            r#"{"message":"Forbidden","status":"403"}"#,
            r#"{"message":"Server Error","status":"500"}"#,
            r#"{"message":"Not Found"}"#,
            "<html>gateway timeout</html>",
            "",
        ] {
            assert!(
                !names_no_such_pull_request(reply),
                "tolerated a reply that is no answer: {reply}"
            );
        }
    }

    fn owner_login(owners: &BTreeMap<u64, Option<Account>>, number: u64) -> Option<&str> {
        owners
            .get(&number)?
            .as_ref()
            .map(|account| account.login.as_str())
    }
    #[test]
    fn facts_batches_30_numbers_into_four_bounded_queries() {
        let numbers: Vec<u64> = (1..=30).collect();
        let sizes: Vec<usize> = numbers
            .chunks(FACTS_BATCH_CHUNK_SIZE)
            .map(<[u64]>::len)
            .collect();

        assert_eq!(sizes, [8, 8, 8, 6]);
    }

    #[test]
    fn live_queries_request_the_required_fact_and_sweep_shapes() {
        let sweep = sweep_query();
        assert!(
            sweep.contains("orderBy: {field: UPDATED_AT, direction: DESC}"),
            "was: {sweep}"
        );
        assert!(sweep.contains("first: 100"), "was: {sweep}");
        let facts = pull_facts_query(&[7, 300]);
        assert!(facts.contains("p7: pullRequest(number: 7)"), "was: {facts}");
        assert!(
            facts.contains("p300: pullRequest(number: 300)"),
            "was: {facts}"
        );
        assert!(facts.contains("mergeable"), "was: {facts}");
        assert!(facts.contains("mergeStateStatus"), "was: {facts}");
        assert!(facts.contains("comments(last: 1)"), "was: {facts}");
    }

    fn timeline_payload(nodes: &str) -> String {
        format!(
            "{{\"data\":{{\"repository\":{{\"pullRequest\":{{\"timelineItems\":\
             {{\"pageInfo\":{{\"hasPreviousPage\":false}},\"nodes\":[{nodes}]}}}}}}}}}}"
        )
    }

    #[test]
    fn a_force_push_carries_before_and_after_commit_and_tree_oids() {
        let payload = timeline_payload(
            r#"{"__typename":"HeadRefForcePushedEvent","createdAt":"2026-08-30T22:41:02Z",
            "beforeCommit":{"oid":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "tree":{"oid":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"}},
            "afterCommit":{"oid":"cccccccccccccccccccccccccccccccccccccccc",
            "tree":{"oid":"dddddddddddddddddddddddddddddddddddddddd"}}}"#,
        );

        let events = parse_pull_timeline(&payload, 7).expect("timeline parses");

        assert_eq!(
            events,
            vec![TimelineEvent {
                at: "2026-08-30T22:41:02Z".to_owned(),
                kind: TimelineEventKind::ForcePush {
                    before: CommitOids {
                        commit: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_owned(),
                        tree: "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".to_owned(),
                    },
                    after: CommitOids {
                        commit: "cccccccccccccccccccccccccccccccccccccccc".to_owned(),
                        tree: "dddddddddddddddddddddddddddddddddddddddd".to_owned(),
                    },
                },
            }]
        );
    }

    #[test]
    fn delete_and_restore_events_keep_the_forges_chronological_order() {
        let payload = timeline_payload(
            r#"{"__typename":"HeadRefDeletedEvent","createdAt":"2026-08-30T22:43:13Z"},
            {"__typename":"HeadRefRestoredEvent","createdAt":"2026-08-30T22:44:11Z"}"#,
        );

        let events = parse_pull_timeline(&payload, 7).expect("timeline parses");

        assert_eq!(
            events,
            vec![
                TimelineEvent {
                    at: "2026-08-30T22:43:13Z".to_owned(),
                    kind: TimelineEventKind::HeadDeleted,
                },
                TimelineEvent {
                    at: "2026-08-30T22:44:11Z".to_owned(),
                    kind: TimelineEventKind::HeadRestored,
                },
            ]
        );
    }

    #[test]
    fn an_unknown_timeline_event_type_rejects_the_whole_history() {
        let payload = timeline_payload(
            r#"{"__typename":"NewForgeTimelineEvent","createdAt":"2026-08-30T22:43:13Z"}"#,
        );

        let error = parse_pull_timeline(&payload, 7).expect_err("unknown event must not disappear");

        assert!(matches!(error, ForgeError::Query { .. }), "was: {error}");
        assert!(
            error.to_string().contains("NewForgeTimelineEvent"),
            "was: {error}"
        );
    }

    #[test]
    fn a_force_push_with_a_garbage_collected_before_commit_keeps_the_event() {
        let payload = timeline_payload(
            r#"{"__typename":"HeadRefForcePushedEvent","createdAt":"2026-08-30T22:41:02Z",
            "beforeCommit":null,"afterCommit":{"oid":"cccccccccccccccccccccccccccccccccccccccc",
            "tree":{"oid":"dddddddddddddddddddddddddddddddddddddddd"}}}"#,
        );

        let events = parse_pull_timeline(&payload, 7).expect("missing before commit is historical");

        assert_eq!(
            events,
            vec![TimelineEvent {
                at: "2026-08-30T22:41:02Z".to_owned(),
                kind: TimelineEventKind::ForcePush {
                    before: CommitOids {
                        commit: "unknown".to_owned(),
                        tree: "unknown".to_owned(),
                    },
                    after: CommitOids {
                        commit: "cccccccccccccccccccccccccccccccccccccccc".to_owned(),
                        tree: "dddddddddddddddddddddddddddddddddddddddd".to_owned(),
                    },
                },
            }]
        );
    }

    #[test]
    fn an_absent_pull_timeline_names_the_requested_number() {
        let error = parse_pull_timeline(r#"{"data":{"repository":{"pullRequest":null}}}"#, 88)
            .expect_err("a null pull request is unavailable");

        assert!(matches!(error, ForgeError::Query { .. }), "was: {error}");
        assert!(error.to_string().contains("#88"), "was: {error}");
    }
}
