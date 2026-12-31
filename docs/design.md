# `knives`: multi-fork, multi-agent maintenance

## Goal

Make the state of a fork cheap enough to query that no agent has a reason to guess, and make collisions between agents visible before they cost work.

The motivating setup is seven forks of one upstream ecosystem, each carrying between one and thirteen open upstream PRs as independent branches, integrated into flat octopus merges (dated or fixed) that a consumer repo pins. Several agents work these repos concurrently on one machine. Nothing below is specific to that setup; the tool is configured per repo and holds no knowledge of any particular user, org, or upstream.

## Non-goals

- Replacing `gh`. PR creation stays `gh pr create`. `fork` supplies facts.
- Replacing `jj`. General VCS work stays in jj and `jj-agent-status`.
- Keeping machines in step. Two things travel between machines, through a git repository the registry names (`ledger`): the ledger, and the claims of each fork that names that repository. Nothing else does: sightings, pull request records and the claims of a fork that names no ledger stay on the machine that made them.
- Judgment. Anything of the form "have you read and understood X" is a skill, not a CLI check.
- Fixing agent laziness. A tool cannot make an agent add a missing API method instead of declaring it impossible.

## The problems

Four, from observation. Each is something a tool can actually fix.

**1. Stale or partial PR and review state.** A review four days older than the branch head sent an agent to rewrite already-fixed code. A PR already carrying three of our replies nearly got a fourth. Three PRs had changes requested when the agent believed one did. Whether a review still applies to the current head is a comparison nobody makes by hand.

**2. A pinned revision mistaken for a branch.** Two agents independently reported that a cherry-pick had dropped a line. Both were reading the revision a release pinned, not the branch tip, which had moved. This has a precise mechanical cause and a precise detector; see below.

**3. Multi-agent collision.** Two agents cutting the same release. One agent's amendments rewriting another's release octopus into a conflicted state. One agent running `jj edit` on a branch another agent's workspace already had checked out, putting two workspaces' `@` on one change, which is the direct precondition for divergence.

**4. Agents ignoring the target repo's conventions.** This is the only one whose cost lands outside the team, and it has a mechanical cause rather than a behavioural one: an agent working in a fork does not receive that fork's `AGENTS.md`, because instruction injection is bounded to the instance directory. An upstream maintainer raised this directly after receiving PRs that ignored a documented contribution policy.

A fifth, raised from experience rather than observed in the audit: **two agents building the same fix on differently named branches**. Nothing detects this today.

## Configuration

Everything user-specific is configuration. No user, org, or repository name appears in the tool.

Per repo, `knives` knows a set of **remotes by role**:

| Role | Purpose | Required |
|---|---|---|
| `upstream` | the repo we contribute to; fetch only, including `pull/N/head` | yes |
| `origin` | where our branches get pushed | yes |
| `release` | where release bookmarks get pushed | no, defaults to `origin` |

Most repos need two roles. A third exists only when branches and releases must live in different places, which happens when the upstream cannot push to our fork (GitHub does not offer "allow edits by maintainers" for organisation-owned forks, so PR branches sometimes have to live on a fork the maintainer can push to, while releases live somewhere with different ownership). That is one configuration, not the model.

**Trunk is configuration.** `base` configures upstream's trunk branch (default `main`), which is the branch we fork from, measure landed against, and target pull requests at. It is accessible via `entry.trunk()` and `entry.upstream_trunk()`. Configurable per repository when an upstream default branch uses a name like `dev`.

**Two release schemes.** `release_branch` configures an optional fixed release branch name (`ReleaseScheme::Fixed`). When absent, the repository uses dated releases (`ReleaseScheme::Dated`, e.g. `release/YYYY-MM-DD`, `release/YYYY-MM-DD.N` or `release/YYYY-MM-DD-<label>`). Parse-time validation rejects an empty `release_branch`, a name matching trunk, or a name in the `release/` namespace.

**Named release series.** One fork can release on several bases at once (upstream's `v9.3`, and a frozen `v9.2+ours` branch kept on the fork). `[repos.<name>.series.<series>]` declares a series with its own `base` and `base_remote`; the entry's own `base` stays the default series, so an entry without series is unchanged. A series cuts `release/<series>/YYYY-MM-DD[.N|-<label>]` (`ReleaseScheme::Series`), whose parser requires exactly one segment after the series prefix: under a plain prefix parse `release/9.2/<date>` would have ordered after every date and become the default series' newest cut. One parser reads every cut of every scheme (`ReleaseScheme::cut_key`): a date, then nothing, `.N` or `-<label>`, and each series has that one order, so two names of one date are ordered by the rest of the name in version order. `--series` rebinds the entry (`RepoEntry::for_series`), so `trunk()` and `release_scheme()` follow the selected series in every release verb; `immutable_heads()` always pins the default trunk and every series' base, whichever is selected. A fixed-scheme entry's default series still reaps its leftover `release/YYYY-MM-DD` cuts (`RepoEntry::dated_scheme`). A branch belongs to the series whose base it forks from latest (`release_model::series_fit`: that series' fork point strictly descends from every other's); ties (including every branch at or below a base that is an ancestor of another base) and criss-crosses fit nothing and are refused with the fork points. Membership never works by elimination: with named series, a declared base that does not resolve stops every release verb (exit 3, the base named), and a base with no single fork point with a tip fits that tip to no series. Verbs outside `release` (audit's forbidden scan, status's overlap and landed probes, `start`) still measure every branch against the default base. Cuts, the plan's candidates, `include` and `advance` take only the selected series' branches; `audit` checks drift for every series' cuts and notes each branch that fits no series. Series names are one `/`-free segment that does not look like a dated cut (git cannot hold `release/X` and `release/X/<date>` together), bases are unique and outside `release/`, and series do not combine with `release_branch`.

**Verified:** splitting the roles across two remotes works with no mirroring step. A branch pushed only to the branch remote, made a parent of a release octopus pushed only to the release remote, was fully resolvable from a fresh repo fetching only the release ref. The push carries parent commits as objects.

Release parents are **upstream PR refs, not necessarily our branches**. `git fetch upstream pull/N/head` costs 0.48s and needs no fork. Carrying a maintainer's PR instead of ours, or a PR that was never ours, is the same operation as carrying our own.

Two remotes are required and a third is optional. `upstream` is what we contribute to.
`origin` is our own copy, which for most people is the whole story. `release` is a
separate remote that releases are cut on, for the case where releases are consumed
internally and should not sit in a personal fork; the release remote is optional, and it
falls back to `origin` when absent, because not every fork is consumed by anything.

`consumers` is optional too: forge slugs for repositories that pin this repo's releases. Knives
reads supported pin files from each consumer repository's trunk through the forge, not from a
recorded checkout. Each scan is cached by the consumer's trunk commit. When the forge is down,
cached pins are explicitly labeled as cache-backed and the result remains incomplete; no cache is
never treated as an answer. A local path is intentionally not persisted: `--consumer PATH` is an
ad-hoc local scan. Recording slugs lets `knives repos` say which consumer is pinned behind the
newest cut without requiring local checkout inventories.

### Consumer-pin census

`knives consumers [FORK] [--consumer PATH]...` checks every recorded forge consumer plus
explicit ad-hoc local scans against the newest release on the live publish remote. A pin names a
release reference and may freeze its resolved commit. The census reports an unavailable forge as
incomplete even when it can show cache-backed pins, a local path that is missing as an unanswered
problem, a consumer that does not pin the fork as a note, and a pin whose reference or frozen
commit differs from the newest live release as a finding. It also reports local release view
disagreement with the live publish remote rather than treating the checkout as authority. The
command never edits consumer checkouts.

**The registry names repositories, not directories.** A `[repos.*]` entry carries `upstream`,
`origin`, and the optional `base`, `release`, `release_branch`, `test_count_command`,
`consumers`, `workspaces`, `forbidden` (identifiers an upstream-bound diff must not add; `audit`
scans for them), and `ledger` (the repository the fork's ledger is shared through); there is no
path field, and a file that still has one is refused
on load with the entry named. `config::load` then appends an optional `repos.local.toml` beside
the file: `forbidden` and `consumers` only, for entries the registry already has, checked with
the registry's own lists, so private terms and consumer slugs stay out of a shared registry.
A checkout is the entry whose `upstream` its own `upstream` remote matches, so an entry
follows the repository to wherever it is cloned and a machine's layout is not configuration.
Two entries cannot share an `upstream`; the file is refused with both names. `origin` and
`release` are compared and reported as notes (`origin remote is <X>; registry says <Y>`), never
used to bind.

Remote spellings are normalised before comparison: a value that parses as a URL (`scheme://` or
`user@host:path`) compares as host without user and path without trailing `/` or `.git`,
case-insensitively; a value that does not (a filesystem path) compares as its trimmed text, so two
directories that differ by `.git` stay two directories.

Knives manages **colocated** jj checkouts — what `jj git init` and `jj git clone` make by default —
and reads every checkout through
git. A workspace must be colocated too: `jj workspace add` creates a git worktree for the new
workspace, writing the `.git` file beside its `.jj`, when the workspace it runs from is colocated
and `git.colocate` is `true` (jj-vcs/jj#9941, after 0.45.0) — the default in every checkout knives
manages, and `--colocate` forces it. Standing inside a checkout, or inside a `knives start` workspace of one, binds it: the
nearest `.git` above the current directory is the root (a directory, or the pointer file a
linked worktree carries, which git resolves to its checkout), a fork checkout is a root that also
holds a real `.jj` directory, and a clone nested inside a checkout is its own root and never
inherits the enclosing identity. A `.jj` with no `.git` beside it is not a repository to knives:
a fork verb run inside one is refused (`has a .jj but no .git; knives reads a checkout through
git, so it must be colocated`), the hook says nothing about it, and the scan passes it over.
Outside one, `knives repos`, `status --all`, and naming a repository scan
`$HOME` to depth three for colocated checkouts (`.git` beside a real `.jj` directory; a workspace
carries a `.git` file, is not a candidate, and binds when you stand inside it), skipping dot-directories, not following symlinks, and not
descending below a `.jj` (a `.git`-only directory is not a
checkout and does not hide what is beneath it). An entry with no checkout found is
`not on this machine`: a row on the `repos` listing, one stderr line and no row during a sweep,
never a failing exit, since the registry is shared across machines that hold different subsets.
An entry with two is refused with both paths named, because choosing would answer about the
wrong copy. A checkout the scan could not read is named beside the entries it may have been —
on the refusal, on the `repos` listing, once on stderr during a sweep — while some entry is
still unplaced; once every entry is placed it is dropped, since the scan locates entries rather
than auditing every repository under `$HOME`.

`[trust]` decides whose instructions the hook injects. It is separate from `[repos.*]`: a fork
entry grants fork commands and the managed notice, never guidance.
- `repos`: forge slugs (`owner/repo`) trusted by identity, matched against any remote of a checkout, case-insensitively, `.git` stripped from both sides. The file is refused on load when a value is not a slug.
- `owners`: forge owners trusted for instruction guidance, matched case-insensitively against the owner segment of every remote URL of a checkout.
- `roots`: directory subtrees where all contained repositories are trusted for instruction guidance; `~` expands and a relative value is taken from the config directory.
- **Security posture:** identity and owner matching read self-declared remote URLs from the candidate checkout's own git configuration file — `git config --local`, never the user's, the system's, or the environment's (every variable `git rev-parse --local-env-vars` lists, `GIT_DIR` and `GIT_OBJECT_DIRECTORY` among them, and every `GIT_CONFIG_*` variable are removed before git runs; jj runs without the same repository variables, since it hands its environment to the git it runs). They are not forge-authenticated and grant guidance-as-data only, never fork-command access. The root is the nearest `.git`, the one marker a clone cannot carry: git refuses to check out a path component of that name whatever its type, so `.git` is always the repository's own, while a `.jj` — a store, a pointer file, a symlink, a working-copy record — is content any tree can commit and any clone delivers. So a `.jj` without `.git` is not a repository to knives, a `.jj` under a `.git` is that repository's content and gets that repository's verdict, a directory nested inside a checkout cannot inherit the enclosing checkout's identity, and a tree that arrives by clone cannot borrow another checkout's identity: the `.git` it arrives with names the remotes it was cloned from. jj is never run to decide identity, so a read never writes into anyone's checkout. Trust names repositories, so it follows a clone wherever it lands; a checkout with no remotes matches only via `roots`. `knives register` adds only a `[repos.*]` entry, which grants no guidance; no command writes `[trust]`. Verdicts are recomputed from `repos.toml` on every hook event, so an edit to `[trust]` acts on the next event.

## State

Local state is computed on demand. Store only what no amount of computing can recover:

- who is working on what, and why (the repo cannot know this; and it cannot be inferred from session working directories either, since an agent launched elsewhere may need to change a fork). On a fork whose registry entry names a `ledger`, this is one claim ref per branch on that ledger's repository, so it holds on every machine that shares it. The state file keeps a copy, which decides nothing
- why we carry a foreign PR as a release parent
- **what happened, and what was decided**: a ledger per fork, appended to and never rewritten, beside the state
  file. The two items above are current intent, rewritten whole on each change; `knives finish`
  deletes the one "why" the tool records. The ledger is the past tense: events this tool
  observed in its own commands, and judgments an agent asserted, each anchored to the
  subject's tip at write time.
- **branch statements**, on that ledger: a branch's stated pull request, its supersession
  pointer when one of our PRs closes in favour of another, its dependencies, and a
  **fork-only mark** for a branch we deliberately keep with no upstream PR yet. Without a mark,
  every such branch reads as an error in `knives status` forever. (2026-09-19: this mark
  predates Sami's ruling that "fork-only is not a real option" — a marked branch is an UPSTREAM
  member whose PR has not yet been opened, not a third destination.) Each is an entry carrying
  a `statement` field, never rewritten: per branch and kind, the newest `ts` is live, and
  stating it again, or forgetting it, is a newer entry.

A disposition is a terminal, past-tense human ruling: `merged-elsewhere`, `withdrawn`, or
`ruled-out`. It is an optional ledger field on a note, not a third kind and not derived state. A
write requires the ruling's text and at least one evidence item; a `#<n>` subject stamps that pull
request without trying to track a branch named `#<n>`. Readers can select notes, events, or
dispositions; the last class means notes that carry the optional field.

`knives notch --verify` re-checks selected entries against all commits visible to the repository
and the tips of each entry's subject, its local bookmark and the same name on each remote. It flags
a missing commit-shaped evidence token, a vanished anchor, or an anchor that has moved: the ref the
anchor was read from is at another commit now. That ref is the one the note's evidence chose, which
the entry records as `anchor_ref` (below), else the subject's local bookmark. A note its evidence
anchored at a remote's tip holds while that tip does, whatever the local bookmark holds; a note
anchored at the local bookmark, by its evidence or not, is flagged once that bookmark moves, even
while a remote still holds the old commit. A ref that is gone here, a deleted branch, leaves the
entry valid. That makes an old entry's context inspectable without rewriting its past-tense record.

## Forge snapshot and cache

Forge discovery is not a local detector: listing a repository's pull requests finds the small
set of numbers that matter, but the list is too expensive to use as a report's fact source. The
snapshot separates those jobs. **The cache discovers; a live batch decides.** The discovery cache
is `$XDG_CACHE_HOME/knives/forge/<owner>/<repo>.json` (default
`~/.cache/knives/forge/<owner>/<repo>.json`); it stores cheap pull-request rows and a watermark,
along with the repository identity and cache schema. A missing, invalid, or deleted cache simply
uses the cold discovery path.

### Invariants

**I1 — no trust without a same-run sweep.** A warm run performs a live delta sweep and retains a
cached entry only when the sweep shows that nothing at or after the watermark touched it. A cold
run uses a live reseed. When both the sweep and reseed fail, the forge is not consulted and no
cached pull-request data is used.

**I2 — report-surfaced facts are live.** Every pull-request number that appears in branch rows,
sync classification, stated pulls, or dependencies gets its complete fact row in one live,
by-number batch in that run. Cache rows only discover numbers and preserve shadowed prior
history:

| Source | Fields |
|---|---|
| Cache and wide-list discovery | number, state, review decision, head-ref name and object ID, update time, draft and owner state, URL, base ref, merge commit |
| Live batch only | mergeability state, diff totals (additions, deletions, changed-file count), nullable head-ref object, review and commit timestamps, newest-tip tree and parent tree IDs, check rollup, newest comment |
For an open pull request, the same answered live fields drive three present-state findings in
`knives status` and bracketed `knives pr` flags. `empty-diff` requires answered zero additions,
deletions, and changed-file count; `deleted-head-ref` requires an answered null head-ref object;
and `empty-tip-commit` requires the newest tip tree to equal its sole parent tree. Unanswered
fields are silent: absence is not evidence of an incident. The head-ref object is read through
the head repository, which can refuse a token the base repository accepts (a fork whose
organization enforces SAML): the forge then nulls it and names that field in `errors`. knives
reads such a null as unanswered, not as an answered null, and the rest of the batch stands.

`knives pr NUMBER --timeline` issues one on-demand, bounded `last: 100` query for that pull
request's head-ref and state events. It reports force pushes, deletion and restoration, closure,
reopening, and merging from the forge's event log; knives stores no push or commit history.

**I3 — a failed live batch fails closed.** When discovery succeeds but any live-batch chunk fails,
no snapshot exists. The report treats the forge as unavailable, reads no cached facts, and neither
advances the watermark nor writes the cache.

**I4 — a lost cache write only loses freshness.** A writer reads once, merges each row by
`updatedAt` (with this run's freshly fetched row winning ties), then writes a temporary file and
renames it. Its watermark comes from that same read. Concurrent writers can lose a newer row and
make the next run refresh it, but a surviving file cannot claim another writer's watermark without
that writer's rows.

### Failure semantics

| Condition | Behavior |
|---|---|
| Sweep and live batch succeed | Build a snapshot and mark the forge consulted. |
| Sweep overflows before reaching an entry older than the watermark | Cold-reseed the cache, replacing its pull-request map; a successful live batch builds a snapshot. |
| Sweep fails | Attempt a cold reseed; a successful live batch builds a snapshot. |
| Any live-batch chunk fails | Mark the forge unconsulted; use no cache, do not advance the watermark, and do not write the cache. |
| Sweep and reseed both fail | Mark the forge unconsulted and use no cached pull-request data. |
| Cache is unreadable, corrupt, or has a schema or repository-identity mismatch | Ignore it and use the cold path. |
| Cache write or rename fails after live success | Keep the live snapshot, mark the forge consulted, and report the cache problem as a note without changing the command's exit. |

### Landed-verdict cache

The same cache file stores landed verdicts. Each entry is keyed by the resolved branch-tip commit
ID, resolved upstream-trunk commit ID, knives version, and landed-probe schema version. If either
ref does not resolve in the current checkout, the verdict cache is not read. An installed knives
upgrade, or a probe-schema change, produces a new key and therefore a fresh landed probe.

## Detection rules

Ten detection rules, all resting on mechanical fields and graph queries rather than reasoning:

**1. Stale release parent (`stale-parent`).** Rests on `Repo::bookmark_tips` compared against release parent commits. When a PR branch is rebased upstream, jj moves the local bookmark to the new commit but the octopus keeps the old one, leaving a parent whose bookmark has moved to a descendant. The release then ships pre-rebase code with nothing in the bookmark list saying so.

**2. Landed upstream (`landed`).** Rests on `classify_landed`, which replays the branch onto the upstream trunk (defaulting to `main`) inside a dropped jj-lib transaction — no operation records it, no ref the repository's own commands read moves, and no concurrent jj view sees it; each replay does stay in the commit store, under the internal ref jj gives every commit it writes, until a `jj util gc` — and inspects the tree diff. The replay goes commit by commit and stops at the first conflict, which already decides the verdict: a commit replayed onto a conflicted parent carries the conflict forward with its own change added, so down a long branch the unresolved conflict can grow, and the later replays then cost far more than the first; on the branches measured for this, replaying the whole range never finished. A matching landed-verdict cache key reuses that result; a changed branch tip, trunk tip, knives version, or probe schema runs the replay again:

| Result | Meaning |
|---|---|
| empty | landed verbatim, drop it |
| conflicted | the trunk has content in the way — a maintainer's edit, an unrelated later change, or the branch's own squash |
| clean and non-empty | not landed, keep carrying |

Authorship- and PR-number-agnostic, which matters because our work sometimes lands under someone else's PR number. The replay cannot recognise a squash merge, though: a branch replayed onto a trunk that already carries its squash conflicts with itself. So the forge's evidence settles what the replay cannot: a merged pull request whose `mergeCommit` the local upstream trunk contains, with the local branch holding nothing past the merged head, reads `in-trunk` whatever the replay said — including a divergent bookmark the probe never ran on. A branch carrying commits past the merged head keeps its replay verdict, with a note.

**3. Divergence (`divergence`).** Rests on `Repo::divergent_changes`, querying whether a single change ID maps to multiple commit IDs across disconnected clones or local rewrites. The general rule: a change rewritten while any other reference still points at its old commit diverges. Divergence is routine, but the observed failure is agents reading `/0`, `/1` suffixes and `??` bookmarks as corruption and stopping.

**4. Double checkout (`double-checkout`).** Rests on `Repo::workspaces`, checking if two workspaces hold `@` on the same change ID, visible in `jj workspace list`.

**5. Failing CI checks (`checks-failing`).** Rests on `ChecksSummary::failing()` — a hard failure or a check held for action — over red conclusion states (`FAILURE`, `TIMED_OUT`, `CANCELLED`, `STARTUP_FAILURE`, `ACTION_REQUIRED`, or `ERROR`) on open pull requests. The `ERROR` conclusion is what external CI posting commit statuses emits for an aborted or infrastructure-failed build, and missing it made a red pull request read as clean green. `ACTION_REQUIRED` also arrives from the tip commit's check suites, not only its rollup: a fork pull request whose workflows await a maintainer's approval has one suite per gated workflow with that conclusion and zero check runs, which the rollup omits entirely — so the rollup alone showed one green lint check and read `ok` on 11 of 20 open pull requests of one upstream. The checks cell tells the two apart (`failing` versus `action-required`); the finding detail names the held workflows.

**6. Wrong target base (`wrong-base`).** Rests on `PullRequest::base_ref_name` against `RepoEntry::default_base()`, flagging open pull requests targeting a branch name other than the expected base. It cannot tell a pull request aimed at our fork's trunk from one aimed at upstream's trunk because both are usually named `main`, the forge exposes no base-repository field, and `gh` resolves to upstream anyway. An empty base is unknown, not wrong. Only open pull requests are checked.

**7. Commits carried elsewhere (`carried-elsewhere`).** Rests on `Repo::branches_containing(tip)`, querying whether the branch tip is reachable from another reference. It reports where found and says nothing about what it means: whether a maintainer took the work, rebased it, or coincidentally landed the same content is the reader's judgment. Our own release cuts, `@git` refs, and trunk are excluded because releases contain these tips by construction, and reporting that buried the real signal.

**8. Branch file overlap (`branch-overlap`).** Rests on `jj::changed_files_between` path sets computed from `fork_point(trunk | branch)`, grouping files modified by two or more active branches. One finding per file, naming every branch. It is a path comparison and nothing more.

**9. Stacked history (`stacked-history`).** Rests on `Repo::merges_between(trunks, tip)`: merge commits reachable from a branch tip but not from any known trunk position (`release_model::trunk_positions`: the upstream view, the fork's, the local bookmark) that join two or more lines none of them reaches. A member of a flat release is linear past the trunk, or, where a release is in hand, past what the other members carry (below); a merge in that range — a release cut, usually — means the branch carries every parent of that merge. Measuring past one trunk view alone charged a branch with upstream's own merges whenever that view was behind the branch's base; when no release ref names a merge the detail says so and points at `knives sync`. Where a release is in hand, `release_model::member_history` also measures past what it carries (`Repo::merges_with_side_lines`): a merge that is no release cut (no release ref names it, and the ledger records no knives write under a release name with its change id), whose side parents (every parent after the first) the members the branch would not replace already carry, brings only the branch's own line. What the release carries (`StackedHistoryContext::carried`) is, for every verb and for the plan, every member of the release in hand: its member parents, and each member that the newest recorded write at the release's commit keeps without merging it (`release_model::read_release_in_hand` reads the scoped `recorded_write_events` and `recorded_write_members` into `ReleaseReading::members`, and so into `ReleaseInHand::parents` in `src/release_edit.rs`), as the record of a release that merges one member onto its carrier keeps the carrier's recorded members, which the release holds through that carrier. So `include` takes a branch whose merge joins such a kept member as it takes one whose merge joins a member parent, and the commits it lists for a stacked branch are those past the trunk and every member, never a kept member's; `advance` and the plan's note on a local branch measure a branch the same way. One rule (`release_model::integrates`) says which verb takes it: a branch that merges the members it descends from joins beside them through `include`; one the last event recorded as one of those members continues it, and a named `advance` replaces that member and keeps the others (`release_model::replaced_member`). Both name the merge, and the plan measures each member against the other members, notes it, and names the same verb; one whose side parent the release lacks, or that merged its own earlier tip back in, is stacked, and the detail lists every commit the branch would bring. A branch landed on a release, one merge of the release and the branch's own line, holds that release cut by construction, and a fork that lands each branch on its release builds its next release of those landings. The release cuts a branch holds are every merge past the trunk that a release ref names or the ledger records (`Repo::merge_commits_between`), one that upstream has since taken a member of by merge commit included, though it joins fewer lines past the trunk. Where each of them is an ancestor of a member the branch would not replace, carriers left out, `release_model::landed_history` measures the branch past those members with `Repo::merges_between(trunks + members, tip)`: a merge with one parent past them lands that line on what they carry, whichever parent that is and whichever commit they carry it lands on (`MemberHistory::Landed`: the plan does not report it, `include` admits and names it, and the other verbs read it as they read carried merges); a merge of two or more lines past them, as a landing built on another landing the release does not carry, is stacked, and the detail names those merges and lists every commit the branch would bring. A branch whose tip is itself a release cut is never measured so: a landing on it, another member, would carry it, as it carries the landing, so a release that knives reads as a member of the next one would read flat. It is measured as before and stays stacked and named, the plan's one sign of that misreading. The guard sees only a release cut that a release ref names or the ledger records as a write; a release cut outside knives and never recorded is a plain merge to it, and reads as a landing. Where a release cut lies past those members, the branch is measured as before: a release cut that joins lines past the trunk is stacked and named, and one that joins none is no merge of that measure. `knives release` runs it on every member, the members a record keeps through its carrier included, and stops calling a cut `flat` when one is stacked, and on every local branch the plan would otherwise point `include` at, measured as `include` measures it, against every member, carriers left out; `include`, `advance` and the first `cut` refuse a stacked branch with the same detail; `knives status` runs it on branches with open pull requests, because such a pull request submits the whole fork; `knives preflight`, the pre-contribution gate, runs it on every local branch. Those two and the first cut measure past the trunk alone, so they report a landing too: its pull request would carry the whole release it landed on. Those two also name a merge by the release refs of every series of the fork (`release_model::releases_of_every_series`). So the detail of a branch built on a named series' release names that release, as it names a default-series release. Observed on a real fork: a three-parent cut read `flat` while one parent contained the previous 26-parent cut, and the same branch became an upstream pull request of 61 commits and 140 files the maintainer questioned. Observed on a fork that lands each branch on its release: a 13-parent release read 11 parents stacked, and 4 with the landing rule. Of the 7 that now read as expected, 6 are landings or fixes on earlier releases, and 1 is the previous release itself, cut outside knives and never recorded, so the guard above cannot see it. Of the 4 left, 3 join two lines past the other members and 1 holds no release cut and is measured as before.

**10. Orphaned claim (`orphaned-claim`).** Rests on the claim store against `Repo::bookmark_tips` and `Repo::workspaces`: a claim on a branch that no bookmark on any remote and no workspace names. `finish` releases a claim; a bookmark deleted around it leaves the claim behind as a row with no tip and nothing to say why.

**11. Immutable-heads rule (`immutable-heads-rule`).** Rests on `jj::repo_immutable_heads`: the `revset-aliases."immutable_heads()"` the repository's own jj config states, read by asking jj (`jj config list --repo`) rather than re-discovering its config files. The rule a managed fork runs under is `RepoEntry::immutable_heads()`: `trunk() | tags() | remote_bookmarks(exact:"<trunk>", exact:"upstream") | remote_bookmarks(exact:"<trunk>", exact:"origin") | <series bases> | remote_bookmarks(exact:"<release_branch>", exact:"origin") | remote_tags(remote=exact:"upstream")`, with the `release` remote's trunk and release branch added when one is configured — the trunks named outright because `jj git clone` pins `trunk()` to `<trunk>@origin` and the default alias picks whichever trunk-named ref is newest. Tags and the release branch pin every published release with its members, so no hand command (`jj restore --into`, `jj squash --into`, `jj rebase`) rewrites one: such a rewrite stays local, but the bookmarks on the rewritten commits move to the copies, and work built on them carries a release nobody published (it happened on 2026-11-22). jj's default also adds `untracked_remote_bookmarks()`, which in a fork walls every member tip beneath a superseded release ref a fetch re-materialized, or beneath another fork's pull request head; it is left out. Upstream's tags are pinned by where they were fetched from, since a fetch may leave them remote-only and 457 of oh-my-pi's sit off upstream's trunk. `knives release rebase` must move members beneath old tagged releases, and the release itself, so its one `jj rebase` runs under `RepoEntry::rebase_immutable_heads()`, the same rule without `tags()` and the release branch, passed with `--config` for that command alone (below). `knives start` writes the rule where none is stated, in jj's table form with a `doc` naming knives as the writer, and refreshes its own write when the entry's rule changes, so the next `start` in an existing fork moves it to this rule; a rule a human stated (its `doc` removed) is never overwritten. Any stated rule that differs is reported with the config file as subject and both rules in the detail — the detail says which of the two cases it is. Absence is not reported, because `start` resolves it.

### Reproduced in the lab

Two of the rules above were reproduced end to end in a controlled lab (bare upstream,
our fork, and a second clone acting as maintainer) rather than reasoned about. The
evidence is kept because it is what the rules rest on.

**1. Stale release parent.** When a PR branch is rebased upstream, jj moves the local bookmark to the new commit but the octopus keeps the old one, leaving a parent whose bookmark has moved to a descendant. The release then ships pre-rebase code with nothing in the bookmark list saying so. Reproduced:

```
9e267d24  bookmarks=[feat/gamma]
0700338c  bookmarks=[feat/beta]
876dc2d6  bookmarks=[]          <- stale; feat/alpha moved to 118d0fcf
```

The contrast is the whole rule: a **local** rewrite auto-rebases the octopus and carries the bookmark with it, while a **remote** rewrite does not. This is problem 2 above.

**2. Landed upstream.** Ancestry-based detection fails for squash merges, which is the common path. Verified: after a squash merge the branch's content was in trunk while `trunk..branch` still reported one file changed, indistinguishable from an unlanded branch. Rebase the branch onto trunk and read the result:

| Result | Meaning |
|---|---|
| empty | landed verbatim, drop it |
| conflicted | landed but modified by the maintainer, drop after a human reads the delta |
| clean and non-empty | not landed, keep carrying |

## Command surface

Every command takes the repo from the directory you are standing in. Naming it is for when you are somewhere else, or want a different one; the checkout is then found by scanning `$HOME` to depth three. Requiring the name everywhere was the loudest complaint from actually using this.

However wide the machine and however many repositories a command reads, one knives process runs at most eight `jj` children at once (`jj::MAX_CONCURRENT_JJ_PROCESSES`), and the others wait for one to exit. A `gh pr` call holds one of the eight too, since through the gh shim it re-enters `knives gh`, which reads the checkout's bookmark with `jj`. A child under a permit is killed and reaped before its permit returns when reading either of its pipes fails. On Linux the `jj` that `knives gh` starts gets a parent-death signal (SIGKILL), so it dies with a `knives gh` killed that way, though it may still be exiting when that `knives gh`'s permit returns, so for a moment one dying `jj` can sit beside eight running ones; a process group of its own would do that too, but would keep a Ctrl-C meant for knives from reaching that `jj`, as it does for the ledger's git. Elsewhere a killed child's own children are not followed: the git a `jj git fetch` starts finishes on its own. A shell command a person configures for knives to run, such as a release cut's test-count command, is outside the cap, and so is any `jj` it starts. A `jj` holds its repository's index for itself, up to 3 GiB resident on a large repository, and `status` compares branches on up to one thread per CPU: on a 288-CPU dev box sessions held 60 `jj` at once, past their 109 GiB memory cap, and the kernel killed them.

```
knives register [DIR]          add a [repos.<name>] entry for the checkout DIR (default: cwd) is
                               inside to repos.toml, or to the one file a render makes it from,
                               and print it; `already registered as <name>` when its upstream is
                               an entry's; refuses a name an entry has (`--name` gives another)
                               and an entry's origin under another upstream; warns when an
                               untracked remote looks like another fork of upstream
knives repos                   the repos knives manages, where each checkout was found (or
                               `not on this machine`), their release state, and whether a
                               recorded consumer is pinned behind the newest cut
knives consumers [FORK] [--consumer PATH]...
                               compare consumer pins with the newest live published release
knives pushed [BRANCH]... [--repo REPO]
                               compare local tips with the live remote refs that own them
knives audit [REPO] [--all] [--no-github]
                               reconcile remote refs, open pull heads, recorded cuts and edits, and
                               anonymous heads, with one row of facts per maintained branch;
                               reports only, never repairs
knives sync [REPO|--all]       fetch all remotes and tracked pull/N/head refs; classify each
                               tracked PR as new | unchanged | advanced | merged | closed
knives preflight [REPO]        programmatic pre-contribution facts (see below)
knives status [REPO|--all]     problem-first status map; aligned branch rows (branch, state,
                               tip, push, pr, review, checks, landed, claim, seen, notch),
                               grouped findings, and unmatched workspaces
knives pr NUMBER [--repo REPO] [--timeline]
                               one pull request's live state; --timeline reads its bounded forge event log
knives start BRANCH            claim (waiting for the claim lock; a refusal names the holder, its
                               workspace and what runs in it, or, for a claim on a shared ledger
                               whose activity this machine cannot read, its machine and when it
                               was taken), create the workspace, base it on the release's shared
                               base (falling back to fetched trunk); --why from the holder
                               replaces the claim's reason. A release name's start is the release
                               claim, the write lease for the release's refs: its workspace rests
                               on a new empty commit off the root commit, not on a release commit.
                               On a fork that shares its ledger, start pushes the claim there
                               before it opens the workspace, and when it cannot read or push the
                               claim it records none and exits 3
knives finish BRANCH           hand back claim and remove workspace; the branch, its bookmark,
                               and any open pull request survive the release; the claim comes back
                               even when jj cannot snapshot the working copy whole, and a workspace
                               kept that way, or one whose claim another owner held, is left as it is.
                               The ledger records its --why, with or without --force. On a fork that
                               shares its ledger, finish removes the workspace before it releases
                               the claim there, and when it cannot release it, it leaves the claim
                               and the state file as they were and exits 3; the next finish
                               releases it. The finish of a release claim,
                               once jj holds no workspace of the claim, abandons the earlier
                               commits of the release that nothing holds, in one jj operation,
                               also when it runs from inside the claim's workspace, and names
                               each one that something other than the release holds, with what
                               holds it; while the release holds conflicts, it abandons none
knives track BRANCH --pr N     state which PR a branch belongs to, overriding inference
knives depends BRANCH --on R#N  record that a branch cannot land before a pull request (upstream's or
                               the fork's own, the forge says which) or a member branch; --forget R
                               takes one back, and with --on corrects it
knives notch [SUBJECT]         read what happened here (bare: newest 20 human notes plus a
                               folded machine-event count; a subject: its whole chronology);
                               -m writes a note, --disposition requires --evidence
knives ledger sweep            commit, pull and push the shared ledger; single-flight; every write
                               sends its own entries before it exits, and exits 3 when they did
                               not arrive, so a sweep sends what a write could not, or pulls
knives ledger migrate          move what an older knives left onto what this one reads: the branch
                               statements state.json kept, onto the ledger, and each fork's ledger
                               directory, state keys and workspace sightings from its registry key
                               to its upstream name; a second run changes nothing
knives ledger retain [--repo NAME]
                               backfill local cut, edit and adopt retention refs;
                               README's "What it remembers" states the storage
                               and failure contract
knives release [NAME]          plan, cut, edit, adopt or reap a release under the configured scheme
knives release cut [NAME]      name a new cut of the composition in hand, verbatim (first cut: every branch); refuses to orphan commits or to silently drop members that the previous cut's ledger event holds, or that the newest recorded write of the newest release the ledger records in the series holds, or a file of the fix by hand of an adopt of any release of the series where the file's reference (the newest recorded write that holds the file with no conflict) still holds that fix, held file by file by the candidate's own tree, a deletion as content and a conflicted write as no reference, and refuses a cut against a newest recorded write this repository does not hold, naming the fetch ([--allow-drop DROP] waives only the one drop or write it names); an adopt whose commit this repository does not hold holds nothing and is named; refuses a candidate with the same tree and the same parents as the previous cut on the publish remote, and refuses while the release in hand carries a hand resolution no adopt recorded; on a fixed release branch whose composition in hand is its published commit, records that commit and never makes another (its earlier writes recorded as carriers; refused, naming the parent, where no parent is an earlier write and one holds one), and, with a previous release, refuses a composition in hand that is neither that commit nor a write the ledger records (push, then cut); [--at REV] on a fixed release branch records REV, a commit the published commit is or holds, the same way, where no cut event records it (else it is already recorded): an edit or an adopt at REV, such as the newest recorded write, is no cut event; a commit it records without making one keeps its message, and each false parent line of it is named on stderr, which changes neither the record nor the exit; [--corrects WRITE] withdraws an abandoned newest write the publish remote never held and that no tag or `record: published` note names, with each earlier write the publish remote never held either that its chain reaches: one an adopt names, and, below an include, drop, advance or rebase edit, the next older recorded write only where this clone holds it and abandoned it, or where a later recorded write of the branch that this clone holds is published and this clone does not keep that write visible (any other ends the chain and stays recorded, as does one a tag or a `record: published` note names), and records the published commit in its place; never pushes the release (on a fork that shares its ledger, the ledger event is pushed before it exits)
knives release cut NAME --at REV  record a release cut outside knives as NAME's recorded cut, with no commit and no temporary name; refuses a name git cannot hold as a ref, a commit that shares no history with the trunk, a conflicted commit or a working copy, a name that sorts before another release of the series, a ref of NAME at another commit, a published NAME the publish remote does not hold (naming the push that records it), a commit that merges no member, one that merges the previous release, and a member stacked on an earlier merge; refuses a commit that lacks a member of the previous cut's event or of the newest write of the newest release the ledger records in the series, or a file of the fix by hand of an adopt of any release of the series where the file's reference (the newest recorded write that holds the file with no conflict) still holds that fix, held file by file by REV's own tree, a deletion as content and a conflicted write as no reference, and a record against a newest write this repository does not hold, naming the fetch ([--allow-drop DROP] waives only the one drop or write it names); an adopt whose commit this repository does not hold holds nothing and is named; a parent the trunk holds is never a member; a NAME no ref holds gets a local bookmark; REV keeps its message, and each false parent line of it is named on stderr, which changes neither the record nor the exit; no reap; never pushes the release (on a fork that shares its ledger, the ledger event is pushed before it exits)
knives release cut --new-base REASON --new-base-proof LINK
                               on a fixed release branch, record the publish remote's commit as the start of a new upstream base: the record is held to no member of the old chain, which it leaves as it is, and names the new base, the reason, the proof's link and the old chain's last record with the base that one stood on; refused unless the one upstream commit every member parent stands on (`common_ancestor(members, trunk)`, carriers left out) is above the newest recorded write's fork point with the trunk and the two differ, naming each member no higher than the old base; refused for a member the upstream trunk already holds (it stands where the trunk stands and no line of its own is read), and for a release that merges no earlier write of the branch (nothing to read it against, so a file none of its members holds would be named nowhere); a parent that holds the newest recorded write by way of a commit that stands for it (`release_cut::versions_of` and `holds_a_version`: the write, a commit of its change or a standing rewrite of it, but no commit the write replaced with another tree, such as the cut an `adopt` rewrote (`release_cut::replaced_by_last`: the operation log shows it a predecessor of the write, or an event records it as an earlier write and its tree differs, which every clone reads; a fix by hand no event records is told only in the clone whose operations replaced it); the parent is one of them or a descendant, or reaches one apart from the trunk, below, as a release made on a rewrite of the write in another clone does, a commit of its change whose rewrite this clone never recorded), that the trunk does not hold, and that a `record: published` note of the branch names by its full id (`PublishedNotes::note_names_in_full`) is such a write though no event records it (a tag is not enough: it names no branch, so a tag on a branch stacked on the release would take that branch out of the member audit; nor is a prefix of the id, which may name another commit): the old chain's end, held as a carrier (`release_cut::old_chain_ends`, `EarlierWrites::hold_old_chain_ends`) and named in the event as `; the old chain ends at <commit>, which no event records`; such a parent that no such note names is refused, naming it and its full id, unless every path from it to the write passes through the trunk's history (`release_cut::versions_of`, `jj::Repo::reaches_apart_from`: no commit of `trunk..parent` is the write, a commit of its change or a standing rewrite of it that the write did not replace with another tree, or a child of one), as for a branch on a trunk that merged the release, which is a member as on every cut; the drift is read from the old chain's end that holds every other carrier (`release_cut::holding_end`, `release_cut::end_holds`: each is a Git ancestor of that end, or a rewrite of it that changed only its metadata is, `jj::Repo::is_metadata_rewrite`), so a release that merges the last record before its end reads as one that merges the end first, and every other cut reads it from the first carrier (`release_cut::drift_carrier`); where no end holds every carrier, as with two ends that diverge or an end on a rewrite that changed the last record's tree, the record is refused, naming the ends and the carriers (`release_cut::new_base_parents_refused`); a note states a publication only where `published` follows `record:` as a word and asks nothing (`release::states_publication`: after it no letter, digit or `_`, no `-` that one of those follows, no `?` first after it, at once or after spaces, and no `?` anywhere that no letter, digit or `_` follows; a `?` that one follows elsewhere starts a link's query); refused where the composition in hand is not the publish remote's commit, where the ledger records no write of the branch, where this repository does not hold that write, where the release merges no member of its own, and on a release of plain commits on a recorded write; a reason or link that holds a semicolon is a usage error, since the text's parts are marked off by one. What stays: those refusals, and the ones that read the release's own members. What ends is the hold on the old chain: the record says nothing of a fix by hand of the old chain that the release drops, keeps in part or rewrites to text no parent holds, and at such a file the next cut does not hold the fix either; at a file where the release keeps it whole, the next cut holds it; the proof answers for those changes. The next ordinary cut is held to the record's own member parents. Own members on the new base merged onto the old record pass: knives cannot tell them from a rebuilt line, and the reason and proof stand in the record
knives release cut --at REV --predecessor P --member M1 --member M2 --tree TREE
                               record a published fixed-branch Historical composition with
                               explicit predecessor/tree evidence and its true Git parents;
                               the complete evidence object is required
knives release reap            reap superseded dated release bookmarks everywhere locally and abandon their commits; all kept while the live cut carries conflicts; a name a live release claim holds is kept, and every name while the claims cannot be read
knives release include BRANCH  add a branch (or revision) to the release as one new parent; nothing else moves
knives release drop BRANCH     remove a branch's member from the release, a member parent or one its record keeps through its carrier; the branch and its bookmark are untouched; when no remaining member's history carries the parent, say after the write whether the release lost that content or its content did not change
knives release advance [BR..] [--from SHA]  move members, the member parents and those the record keeps through its carrier, to their branches' tips; named branches only, or every advanced member when bare; refuses a candidate that would replace more than one parent; --from names one branch's old parent directly, for a branch (e.g. `jj duplicate`-rebuilt) whose ancestry back to it is gone
knives release adopt [NAME] [--why TEXT] [--allow-loss REASON]
                               record the commit a release name holds now, finished by hand, as
                               its newest knives write (an `edited` ledger event); reports the
                               files it resolved, the files it changed beyond its baseline's
                               conflicts (those need --why) and each member's added lines it no
                               longer holds; exits 1 only against a recorded write, for a member's
                               line lost from a file the baseline left clean that is not a release
                               log, or none of a member's blocks left in a release log or a
                               conflicted file; where the commit's parent block is not true, the
                               commit is unpublished and jj may rewrite it, first writes its
                               message again with a true block (same tree, parents and change)
                               and records that commit; names each false parent line of a
                               published or immutable one on stderr
knives release members [REF] [--verify] [--carries REV] [--census] [--no-github]
                               the release's parents and holders; --verify reads each member's
                               own lines in the release and names each line it lacks, and names
                               each false parent line of the release commit and of the merge
                               below a one-parent release (exit 1);
                               --carries REV asks whether REV's content is carried (by REF, else
                               by every live release and upstream trunk); --census asks that of
                               every maintained branch
```

TOON is the machine default on any command when the environment says an agent is running it (or stdout is not a terminal): agents were grepping human output to count findings by detector, and JSON answered that at more tokens than the same structure needs. `--json` forces JSON exactly; `--text` forces prose.

### Mutation verification

`knives pushed` queries live remote refs and judges each name only against the remote that owns
it: release names against the publish remote, ordinary branches and pull heads against origin.
It reports equal, missing, differing, and remote-only branch states, including a branch that was
deleted locally while its remote ref remained. It changes neither remote nor local state.

`knives audit` applies that same reconciliation across a repository (or every registry entry with
`--all`), then checks open pull heads unless `--no-github`, zombie remote branches, each release
against the commits its recorded cuts and edits name, and anonymous heads. Its findings identify the observed drift; it never
repairs, deletes, pushes, or opens a pull request. A release finished by hand is drift until
`knives release adopt` records it as the name's newest write; that record is an edit event, which
the audit already reads. When releases publish to a separate remote, the audit also holds each
release ref on origin against the publish remote's ref of that name. At the same commit, origin's
ref is a copy, and the audit says so in a note. A name the publish remote does not have, or has at
another commit, makes origin's ref misplaced: a `remote-drift` finding that says what the publish
remote holds.
Per-pull history remains the separate, on-demand `knives pr <n> --timeline` read.

The report also carries `branches`, one row of facts per maintained branch (every local bookmark
that is neither the trunk nor a release name), and `template`, the upstream trunk's pull-request
template once per report; the `using-knives` skill is the field list. Every field is an
observation and `null` means unobserved; the facts never move the exit code. A divergent
(conflicted) bookmark has no single tip: a branch gets a `problems` line instead of a row, a
release-name bookmark gets its own `problems` line, and the trunk is `knives status`'s
`divergence` finding, not the audit's. The forbidden-identifier scans run on at most eight threads
however wide the machine: several owners audit one checkout in the same minute.

`knives notch` has two moods, split by `-m`: bare it reads, `-m` writes. A `-m` must hold text:
an empty or whitespace-only one is a usage error that writes nothing, as a note with evidence and
an anchor but no text says what it is about and never what happened.
Reading is intentional and nothing injects notches into a session, so the bare form returns the
newest human notes and folds machine events into one count rather than letting routine events
hide decisions. `--events` reads the full chronology; `--dispositions` reads every terminal
ruling. `--verify` re-checks selected entries without writing. The `status` breadcrumb is the
other half: each branch shows its newest note when one exists, otherwise its newest event, with
the number of sibling entries it masks. A disposition token prefixes that compact text.

A written note's anchor is the subject's tip, chosen among the subject's own refs: when an
`--evidence` item resolves to one of its tips here, the local bookmark or the same name on a
remote (the local one first where several hold the commit), the note is anchored there and records
that ref as `anchor_ref`, else it is anchored at what the subject resolves to here, its local
bookmark. A clone's local bookmark can stay behind the head another clone pushed, or be missing,
while the note is evidence of that head. Evidence that is no tip of the subject, such as the trunk
commit a reproduction ran on, never anchors it. A note its evidence did not anchor, on a subject
that resolves to no commit here or that a remote holds at another commit, is written as before and
its writer is warned on stderr; where a remote holds the subject, the warning says to name the head
with `--evidence`. knives' advice comes before refusal, and an unresolvable anchor never cost an
entry.

`knives repos` and `knives status` are deliberately separate: one answers "what am I maintaining", the other "what is the current state and what is being worked on right now". Conflating them was an earlier mistake in this design. `knives status` emits a problem-first map: `UNANSWERED` precedes the aligned branch table (`branch`, `state`, `tip`, `push`, `pr`, `review`, `checks`, `landed`, `claim`, `seen`, `notch`), followed by grouped findings. Absent display values are `-`; `push` displays `pushed` when its machine field is absent, and a divergent bookmark displays `divergent` in `tip`. `claim` and `seen` carry claim ownership and observation instead of a separate claims section. On-screen status display tokens use `failing` for failing checks and `none-ran` when no checks run.

### Which PR belongs to a branch

Inference finds an open pull request from our own copy of the repository, matched by head
branch name, with a `pr-<n>` bookmark understood as the fetched head of that number.
That is a good default and a bad rule, so `knives track` overrides it and accepts any
upstream PR, in any state, from any author: a PR opened before this tool existed, one the
maintainer closed because they wanted a different approach, or somebody else's that we
carry because ours was superseded. When the upstream and the fork's own repository are two
forge repositories, it asks the upstream for the number first, and refuses a number the
upstream does not have. The fork's own repository is the one the checkout's `origin`
remote names when that is a forge repository, else the registry's, as `status` and
`depends` read it.

### Dependencies

A branch can require a pull request in another managed repo. Dropping the required one
from a release without dropping the branch that needs it ships a release that cannot
work, which is exactly what happened when one repo's #4545 was dropped while a sibling's
#49 still needed it. An upstream pull request is satisfied when it has merged; an open PR
may still change or be rejected.

A requirement says what it names: `<upstream>#<n>` is a pull request on the fork's
upstream, and `origin:<owner>/<name>:<branch>` a member branch of the fork. Pull requests
go upstream, so a pull request on a fork's own repository is refused, by any spelling: this
fork's own `<owner>/<name>`, another fork's, or the key of a fork whose upstream is this
fork's own repository. `<repo>#<n>`, by a registry key or by an upstream's
`<owner>/<name>`, is that upstream's pull request, with no forge call. A record of a fork
pull request, `origin:<owner>/<name>#<n>`, which an older knives wrote, is still read, so
the ledger that holds it reads whole. `status` judges none and asks no forge about it: each
is a problem that names the `knives depends <branch> --forget <record>` command that takes
it back. A member branch is refused when it is the dependent itself, a base, a release or
a fetched `pr-<n>` head.

A member branch is satisfied once its current tip's work is in the upstream trunk: its row
is landed, or its landed verdict is in the trunk (set by the probe, or by its merged
upstream pull request when the trunk holds that merge and the tip holds nothing past what
it merged); or, for a member this checkout knows only as `<branch>@origin` (another
machine's, fetched), the same two tests on that copy: its merged upstream pull request
with a landing the trunk holds and nothing past what it merged, or an empty replay onto
the upstream trunk. A row judges the local tip only, so when `<branch>@origin` holds work
the local tip lacks (a local bookmark that did not follow a fetch), or the row has no single
local tip (a conflicted bookmark), that origin tip must pass too, as it would for a machine
holding only it. A merge alone is not enough: a pull
request merged into anything but the trunk, or a branch advanced past what merged, leaves
work the upstream lacks. A member no copy here holds cannot be judged, and is a problem until it is fetched;
the problem says its work may still be in a review base it merged into before it was
deleted. Without the landed probe (`status --no-landed`), a member not shown landed stays
an unmet finding: what is not shown to have landed is still needed. So does one under
`--no-github`, or on a fork whose upstream is no forge repository: only the forge shows a
squash merge, and it was not asked, so the finding says the member is not known to have
landed. When the forge was asked and did not answer, a member not shown landed cannot be
judged: a problem, not an unmet finding. A member recorded under two spellings of the
fork's own repository, by machines whose `origin` remotes differ, is one requirement. A
member record on a repository no spelling here gives is judged as a member only when the
forge names that repository as the fork's own (a former name); a branch of another fork's
own repository, or of one the forge names otherwise, is no member of this one, whatever a
branch of its name here says: a problem.

A report checks the requirements of every row; of a dependent this checkout holds only as
`<branch>@origin`, another machine's branch nobody here claims; and of a dependent held
nowhere, deleted. The forge is asked about every pull request on this fork's upstream that
any of them requires, row or not. A deleted dependent is judged by the newest commit any
ledger entry records for it: an entry about the branch records its tip when written, and a
release write records each parent's commit and the bookmarks there; that record is kept across
forgets and after the branch is deleted. It is a lower bound on the dependent's work, not
its final head: the branch can move on with nothing written. So when that commit is here
and has not landed, the dependent's requirements are checked (a branch merged into a review
base and then deleted still carries its work there), and a note says so. When it has
landed, is not here, or was never recorded, the dependent is not taken as done, and its
requirements are judged too: one that is met says nothing, since nothing the dependent
carried later can change it; each one that is unmet or cannot be judged is a problem that
names the dependent, what could not be read, what was seen of the requirement, and the
`knives depends <dependent> --forget …` command that takes those back, with a fetch
suggested only when the recorded commit is not here. The command takes each requirement's
records in one run while the forge answers as it did for `status`: every record of its
member on a repository that is not another fork's and that the forge did not name as
another, each as spelled (by its branch name when every such record spells a spelling here
and the name holds no `#`); a pull request, a record on another fork's repository, or one
the forge named as another, alone. If the forge stops answering between `status`
and the forget, a record `status` left out because the forge named it apart may be meant
again: the forget is refused (exit 3) and prints a command that takes it too. The problem
says when the command takes a record it does not list. Under
`--no-landed` a recorded commit can still be shown landed by its merged pull request's
landing, not by a replay: one shown landed is judged as above, like a missing or
unrecorded one, and one not shown landed has its requirements checked as a row's, with a
note that says it could not be shown landed.

A requirement is taken back by a `depends` forget followed by the list without it, two
entries stamped in that order and written newest first: a run cut short between them
leaves the list as it was, never empty. `--forget` takes a requirement by any spelling
`--on` takes or the record's own; an `origin:` prefix always names this fork's own
repository. A member recorded under two spellings here is one requirement. A member record
on a repository that is neither a spelling here nor another fork's is a record of this
fork's member only when the forge names that repository as the fork's own: with the forge
down, a forget whose outcome depends on it is refused (exit 3), and `--on` writes this
fork's spelling beside it and says the two may be one requirement. With the forge up,
`--on` reuses a record the forge places as the fork's own, and writes its own beside one
the forge names as another repository's, which is another requirement. A text spells a
record when it parses to the same kind, number or branch, and repository, the
repository's letter case aside; a branch name's case always counts.

A pull request is named with no forge call: by a registry key, that fork's upstream's; by
an upstream's `<owner>/<name>`, that upstream's. A spelling of this fork's own repository
is read first, and refused as a fork pull request, so when this fork's checkout or
registry `origin` spells its upstream, that upstream's `<owner>/<name>#<n>` is refused.
Such an `origin` is a configuration error: set it to this fork's own repository. Another
fork whose upstream is no forge repository, such as a path, has no `<owner>/<name>`: its
pull requests are named by its registry key exactly, and the key in another letter case is
refused (exit 2), naming the key. This fork's own path upstream is its registry key too,
taken in any letter case: `DEMO#12` records `demo#12`.

A pull request record is taken back without the forge: an upstream one as it is spelled
or as `--on` names it, a fork one as it is spelled. Only a member record whose repository
no spelling here gives needs the forge. The forge has no answer that means a repository
does not exist: GitHub answers a name it cannot resolve the same way for a repository that
is gone, for one the token cannot see, and in some outages. So a record whose repository
the forge does not name, by that answer or by a failure, is one the forge could not be
asked about. The texts of one command are weighed together: when counting each such
record as named would take back more than the forge's answers take, nothing is taken back
(exit 3), so neither an outage nor a repository the token cannot see decides what a forget
takes. Each such refusal prints a command that names every record of that member on a
repository that is not another fork's, each as it is spelled (by its branch name when
every such record spells a spelling here, and the name holds no `#`): every candidate is
then named directly, so no forge answer changes what it takes. It can take a record the
forge showed is another repository's: with the forge unable to say which repository one
text names, any of them may be meant; to keep one, run the forget again when the forge
answers. A text spelled exactly as a held upstream record names that record alone, whether or
not the registry knows its repository, and a `<repo>#<n>` text the registry reads as a pull
request names that pull request, as `--on` reads it, even when a member branch is named
so. A record on another fork's own repository is never a record of this fork's: a bare
branch name never names it, and a member token on that repository is refused unless a
record is spelled exactly so; then that record alone is taken back. Every machine
running this knives folds the two into the same list. A knives from before fork requirements
reads the same list only while it holds no member branch: it cannot read a list that
holds one, so the forget is the newest statement it reads there, and the branch requires
nothing. The forget restates the list the writing machine holds after its pull, and the
machines still agree on one list, but it can differ from what was meant, both ways. A
requirement another machine stated that had not reached the forgetting machine (unsent, or
sent after its pull) is not in
that list, and is lost on every machine. A list another machine writes after the forget
from a ledger that has not received it (the forget unsent, or sent after that machine's
pull) still holds the forgotten requirement, and brings it back; two forgets made that
way can undo each other. A fold that guarded against either would read the forget
differently from the knives before it.

### `knives preflight`

Only the programmatic half. It reports facts and does not ask questions:

- which convention files the target repo has (`AGENTS.md`, `CONTRIBUTING.md`, PR template) on its trunk (`<trunk>@upstream`, the tree a pull request is opened against, never the checkout's working copy), and whether they changed since last seen; a trunk it cannot read is a problem, not an absent file
- our current open-PR count against that repo, and any numeric limit its policy states
- whether the branch is claimed, stale, landed, or divergent

Everything of the form "have you read the contributing guide, and does this PR comply" is **skill-side**. A CLI cannot evaluate compliance and should not pretend to.

### `knives start`

Workspaces are effectively free: 0.15 to 0.55s to create, because tracked content is small even in large repos (one 3.2G checkout was 19M across 1278 tracked files, the rest being virtualenvs and the shared `.jj` store). The real cost of a new workspace is rebuilding language environments, not checkout.

`knives start` bases new work on the release's **shared base** when a release exists, falling back to the fetched trunk when none does, never on the current `@`. The shared base is the trunk point every member forks from, so a branch started there composes into the release without dragging newer upstream into the cut. Moving the composition to a newer trunk is `knives release rebase`: an intentional, separate decision, never a side effect of starting a branch. Never `@`, because an agent in a release workspace who runs `jj new` would inherit the release merge as a parent.

A release name is the exception. Its start is the release claim, the write lease for the release's refs, and its workspace rests on a new empty commit off the root commit, not on a release commit (`start::workspace_base`). A release write keeps each release commit it replaces while a working copy rests on it or above it, so a claim's working copy on the release would keep each commit that the claim's writes replace. A person moves it onto the release commit (`jj new <release>`) only for a hand resolution, and the finish of the claim abandons each earlier write of the release that nothing holds (`branch_verbs::sweep_earlier_writes`). A `finish` run from inside the claim's workspace moves its current directory to the checkout before it removes that workspace (`branch_verbs::leave_before_removal`), so the sweep opens the repository from a directory that exists.

A `start` refused because another identity holds the claim prints what the refused caller needs to judge it: the claim's workspace, every process this machine can see inside it with its process id and command, whether the claim was taken in this place, on this host in a boot that has ended, in another place, or in a place it does not record, what each of those facts proves, and what the list leaves out — this run's own processes, its harness session's processes, and any process this user cannot inspect. A holder's name sorts nothing when one machine holds forty claims of one session, and the only evidence on this machine that the work is live is a process inside the workspace. The refusal is decided from the state file, and on a fork that shares its ledger from the ledger's claim too, and printed before the repository is opened, so a checkout whose operation log cannot be read still says who holds the branch: it reports that the log could not be read in place of a sighting, and exits `2` rather than failing. The durable token for that state, which the ledger records, is `unreadable-operation-log`. No other surface scans the workspace: not the `finish` refusal, the notices after a seizure and after a resume, the hook's claim rows or `knives status`.

On a fork whose registry entry names a `ledger`, the claim that decides is a claim ref on that ledger's repository, `refs/knives-claims/<owner>/<name>/<branch>` (`ledger_git::claims`). It holds a commit with no parent, whose one file, `claim.toml`, records the holder. Every machine that shares the ledger reads that one ref. A take, a seize, a restate and a release are each one atomic push with the machine's own ref, which carries the entry that records the change. The push is leased on the claim commit the command read, or on no claim for a take, so when two machines start one branch at once, the ledger's repository takes exactly one of the two pushes. The read takes no lock; for the push, the command takes `ledger.lock` and then the ledger git directory's transport lock, `knives-transport.lock`, under the branch's lock. A sweep takes the same two in the same order: either may wait for the other, but the one order means the two never deadlock. Every command that takes either lock (a claim change, the send at the end of a write, a sweep and each of its passes, the pull before a decision, `ledger migrate`'s move of a fork's ledger directory) takes it through one acquisition, `FileLock::acquire_announced` with `LockWait::ledger()` (`FileLock::acquire_ledger` is the two together): it waits up to fifteen minutes (`LockWait::LEDGER`; `KNIVES_LEDGER_LOCK_WAIT` in whole seconds replaces it), and when its first try finds the lock held, it prints one line on stderr naming the lock, the holder's pid and command words, which each holder writes into the lock file after its pid, and the longest it waits. A thread of its own writes the line, so a stderr nobody reads cannot hold the wait; where no thread can be made, the line is lost, and a wait of zero prints none. The one exception to the wait is `ledger migrate`'s pull, below; a sweep that cannot find its destinations also only tries the lock, to record that failure. A one-minute wait made `start`, `finish` and every send give up on sami-devbox on 2026-12-18, where sweeps held `ledger.lock` for up to 305 s and each claim change for 28 s to 56 s, with the lock held in 898 of 900 one-second samples (INFRA-9271). Many commands wait at once there, so a waiter's pauses shrink as its wait grows, from 500 ms to 20 ms over five minutes (`LockWait::seniority`): the one that has waited longest tries most often, so it tends to take the lock first when its holder lets go; nothing queues the waiters, and a newer command can still win on its first, immediate try. A sweep held the lock across every pass until a pass found nothing new, and on that machine new entries kept arriving; now it holds the lock for one pass at a time: after a pass that finds new entries, it lets the lock go for a second (`ledger_sweep::PASS_YIELD`, twice the longest pause a waiter takes), so a claim change or send already waiting can take it first, and those entries go with that command or in the sweep's next pass. Before it lets the lock go it writes its log, so a wait for the lock again that runs out leaves the log of the passes it made. Where another command wrote or removed the log meanwhile, that command's record is newer than what the sweep knew and can hold what the sweep cannot look at again (its registry, a destination it never found), so the sweep leaves the log as that command left it from then on, and reports its own problems to its caller alone; so it does too where its own write before the yield failed, as it cannot tell what it left there. For the same reason, only a sweep or a send that found the lock free at once (a sweep, also only before its first yield) drops from `ledger-sweep.json` the skipped counts of a destination it did not find. The fifteen minutes bound each wait for one lock: a claim change waits for `ledger.lock` and then for the transport lock, under its branch's lock, so a second `start` or `finish` of the same branch waits for the branch's lock as long, with the same line (`FileLock::acquire_announced`). `ledger migrate` takes `ledger.lock` first, where a fork's ledger directory must move, before every fork's lock and `state.lock`, which other writers wait for one minute only, and never after them: a directory that appears once it holds them waits for the next run. Its pull under those locks waits at most a minute for each transport lock (`ledger_sweep::pull_at_within`), and a fork it could not pull keeps its statements for the next run. No command of this version takes `ledger.lock` while it holds a fork's lock or `state.lock`: `ledger migrate`, the one command that holds both, takes `ledger.lock` first. So the order cannot deadlock. A `ledger migrate` of 7.3.4 or older takes them the other way round, fork locks and `state.lock` and then `ledger.lock`, so the two run beside each other only until the first one-minute wait runs out, and that run fails and is run again. A claim that cannot be read or pushed is no claim: `start` records none, opens no workspace and exits `3`. A claim's activity can be read only on the machine that took it, in a config home that recorded that claim. Anywhere else, this machine's sightings and process table hold nothing of it. So the refusal of such a claim names the machine and when the claim was taken, and says why its activity cannot be read here. It prints no workspace, sighting, process or place line: each would read as evidence that nothing works on the branch. Standing in a workspace resumes a claim only on the machine that took it. A claim in the state file with no claim commit is a local claim: an older knives took it, or it was taken before the registry named a ledger. It binds this machine, as it always did. The state file's copy of a ledger claim decides nothing, and `knives status`, the hook and preflight read the copy, so they list this machine's claims only. [shared-claims.md](shared-claims.md) has the refusals, the messages and the join's details.

Ordinary owned resume rebuilds a genuinely missing shared workspace (`start::resume_shared`).
The native owner-and-kind rule must match, not workspace possession alone.
It prepares the native source and checks registrations without clearing them, then publishes
a Resumed claim/event with the exact internally read lease, even without a new reason.
Only a confirmed publication permits stale-registration cleanup and workspace creation.
The record keeps owner, kind and start time, retains an unsupplied reason, and updates place
and machine. Existing-workspace and local-only resumes keep their original location metadata,
except a claim this machine took in a boot of this host that has ended: any resume of it that
finds its workspace moves it to this place and boot, so its holder's finish from another place of
this boot is refused.
The rebuild uses a successful native location lookup and requires symlink-aware absence.
Metadata failure or an occupied destination does not count as absence.
Creation or save failure after publication never calls Take/seize's `release_unopened`.
It reports the partial boundary without claiming that the remote owner has not changed.
A valid workspace remains after save failure.

A fork whose `ledger` no git directory here has as its `origin` has that ledger joined where knives routes the fork to it (`ledger_sweep::join`): knives makes the git directory in `ledger-repositories` itself, as one is made by hand. A ledger that cannot be joined is tried again on every route, so `start`, `finish`, a pull and the send of a write join only the ledger of each fork they route, and a ledger of another fork that cannot be reached costs them nothing. A sweep joins every ledger the registry names. The send's `ledger-sweep.log` names no unreached ledger of a fork it did not route: it has nothing true to say of that ledger, and the next sweep says it again. A problem of the send's passes can still name another fork the same git directory carries. Each config home must write a ref of its own, so the machine name a join writes is never one whose ref the ledger's repository already holds, unless the ref is the session's own. In a harness session it is that session's name on the host, so a config home the same session makes again takes up the ref the ledger's repository holds under it and resumes its claims. In no harness session it is `<short host name>-<8 random hex digits>`, written once to the `knives.machine` of each git directory the join makes: two config homes of one host that join before either pushes leave the repository no ref to tell them apart by, so random digits keep their names apart. A git directory made by hand or by an installer keeps the `knives.machine` it was given; a join in another config home picks digits of its own, so the two cannot share a name. A repository that already holds the ref of the name a join drew holds another config home's, maybe still in use, and a join that took it up would be a second writer of it: the first push of either would leave the other refused at every write after. So that join draws other random digits, and takes nothing up. A write refused as another writer of its machine's ref names the command that gives the machine a name of its own (`git --git-dir=<git dir> config knives.machine <unique-name>`). The git directory's `origin` is the URL as the registry spells it, credentials and all, and every message that names it shows it with no userinfo.

`start` and `finish` take the lock of the branch they decide about, `branch-locks/<upstream>/<workspace>.lock` beside the state file (`store::BranchLock`), and hold it from before they read the branch's claim until they are done. The lock is named for the branch's workspace, its name with each `/` made `-` (`commands::wip::workspace_for`), so two names that share one workspace, `feat/a` and `feat-a`, share one lock, and no name's lock is a directory of another's; a workspace name that leaves no room for `.lock` in a 255-byte file name is named `.sha256-<its SHA-256 in hex>` instead, which no workspace name is, as none starts with `.`. Branch locks and sync locks each live under a root of their own, apart from the fork locks, with the upstream as one file name, each `%` as `%25`, each `/` as `%2F` and a leading `.` as `%2E`, or its `.sha256-` digest where that is too long for a file name, so no such lock is a fork's lock and none of one upstream is another's. A `start` or `finish` of the same branch waits for it with jittered pauses, so a wave of concurrently dispatched `start`s of one branch serialises instead of failing, while a `start` or `finish` of another branch, of this fork or any other, does not wait at all. Neither takes its fork's lock across its run: both wait on the network (the read and the push of the claim on a shared ledger, `jj git fetch`) and on slow local work (a snapshot, a workspace's removal), and a fork's lock held across that keeps every other writer of the fork waiting as long; a `finish` stalled in its read of the claim once held its fork's lock for 108 s. Each takes the fork's lock for its open of the store alone, which reads the state file and the fork's ledger and checks that nothing is left to migrate: `ledger migrate` moves the ledger under every fork's lock, so the open reads it whole, before or after the move. That read parses only the entry files that are new or changed since the fork's last read: each read of a fork's ledger keeps what it parsed in the fork's checkpoint, `ledger-checkpoints/2/<owner>/<name>/checkpoint.json` beside the state file (`ledger::checkpoint`). Since an entry file is never rewritten, the next read opens each file it lists as a full read opens it, takes from the checkpoint each whose device, inode, size and times (by `fstat` of the open file) are those the checkpoint kept, and reads and parses the others. It keeps a parsed file only when its stamp is the same before and after the read, and none that changed within five seconds before the read began, since a file system's clock may give a write a moment later the same times. A parse of every file of a fork of 21,341 entries held the fork's lock for about 40 s, while every other writer of the fork waits one minute for it; an open and an `fstat` of each takes about 0.2 s. The read fails where a full read cannot open a file, but a kept entry's bytes are not read again, so a disk read error on an unchanged entry file fails a full read and not this one. A checkpoint written in another format, by another knives build (its version and its executable file's device, inode, size and times) or from another directory, or one that cannot be read, is not taken; none larger than 256 MiB is read or written; and deleting one is always safe. The read of a claim takes no lock at all (`ledger_sweep::read_claim`): it writes no ref, so a sweep's fetch or a push through the same git directory runs beside it. What the fork's lock kept for them is kept another way: a claim is written only by a `start` or a `finish` of its branch, and the save refuses one that moved since the command read it; `superseded`, the one statement `finish` writes, only `ledger migrate` also writes, and no store opens on a state file or ledger that still holds what it migrates; `finish`'s sweep of a release's earlier writes takes the fork's lock for the sweep alone, as a release write holds it; and a reap, which keeps a release a claim holds, tries the lock of each release name under the fork's lock before it reads the claims, waiting for none, and keeps each name whose lock a `start` or `finish` holds. One wait stays: the push of a claim also moves this machine's own ledger ref, leased on its last commit, under `ledger.lock` and the transport lock, so the claim pushes of one machine still take turns there, as they take turns with a sweep, each waiting up to fifteen minutes and saying whom it waits for (`lock::FileLock::acquire_ledger`, above). `track` and `depends` take the lock of the fork they decide about, `fork-locks/<upstream>.lock` beside the state file, from before they read the fork's statements until they have appended the next one. `sync` holds the fork's sync lock, `sync-locks/<upstream>.lock` (`store::SyncLock`), for its whole run, the network included, and opens the store under it: it is the only writer of the pull request records, so two syncs of one fork take turns, each reads what the other recorded, and no record changes, or changes and changes back, while a sync asks the forge; nothing else takes that lock. It takes the fork's lock only once it has fetched every remote and asked the forge, and reads the state file and the ledger again under it (`Store::reread_locked`): a pull request whose record another writer changed while this one asked, which can only be a sync of an older knives that takes no sync lock, is left as that sync recorded it, and every other one is decided and written from what the second read finds, so a sync stalled on a fetch or on the forge keeps no other writer of its fork waiting. Every release write (`release cut`, with `--at` too, `include`, `drop`, `advance`, `rebase`, `adopt`, `reap`) takes the fork's lock (`store::ForkLock`) once it has asked the network what it asks: the pull of the ledger and the consumers' pins (`release::fetch`), the fetch an `adopt` makes of a release held here only on the publish remote, and the forge a bare `rebase` asks which pull requests merged. A command that records a write holds the lock for two passes and lets it go between them, for the push of its write (`release_recording::record_in_two_passes`, below): each pass reads the plan, the repository and the ledger it decides from (`release::Fetched::plan`) under the lock, and the second holds it until its last write. So the locked passes of two release writes on one fork on one machine take turns, and each reads the events of every pass before it: three `cut NAME --at REV` at once on one machine write one event, as each but the first finds the name already recorded at that commit, in its first pass or in its second (`Recording::complete_if_recorded`). A `reap` asks nothing, takes the lock first, and holds it until its last write. An `adopt` that fetched nothing, as its release had a local bookmark, and finds none under the lock refuses: another command changed the release while it asked the network, and the publish remote's ref is as old as an earlier fetch. A cut refused because the repository lacks a commit it must hold the cut against lets the lock go before it asks each remote (`git ls-remote`) where that commit can be fetched, to name that in the refusal: it writes nothing after. The lock is beside the state file, so it orders the writes of one machine only: a release write on another machine reads the event after its ledger pull. The lock is the kernel's lock on one open file, so a second acquire of it in the same process waits like any other waiter: a release verb opens the store only to read (`Store::open`, no lock), and a ledger append takes no lock, so nothing it runs while it holds the lock takes it again, and its second pass takes it only once the first has let it go. The plan and `members` write nothing and take none. The state file's own lock, `state.lock`, is held only by a save, for one read and write of the file: the save replays the command's changes onto the file as it is then, so a change another writer saved meanwhile survives, and a claim that moved since the command read it (a writer that bypassed the branch's lock) fails the save with nothing written. `preflight` decides nothing from what it read and takes no fork lock; `ledger migrate` takes the ledger's lock first where a fork's ledger directory must move, then every registered fork's lock, then rewrites the whole file holding `state.lock` for the whole run. A claim refused at the save is refused only in the state file: `start` has already made its workspace, or restated the reason of the claim it resumed, and appended its ledger event, and `finish` has already appended its release event, because the event is written first so that no state change lacks its provenance. On a fork that shares its ledger, the ledger's repository holds the claim's change before the save. A take or a seize whose save fails releases the claim there again, and a `finish` has already deleted the claim ref. `finish` settles who may hand the claim back before it reads the workspace, and disposes of the workspace after the save, so a refusal at either point leaves the directory as it is. The knives before fork locks takes only `state.lock`, so it and this one exclude each other only at the save; they must not run concurrently on one machine. A waiter on a fork's or a sync lock, a release write included, and on `state.lock` waits up to one minute (`lock::LockWait::CLAIM`: pauses from 20 ms doubling to 2 s, with jitter). A waiter on a branch's lock waits as the ledger's locks are waited for, up to fifteen minutes, with pauses whose longest shrinks from 500 ms to 20 ms, and says whom it waits for (`store::BranchLock::acquire_beside`, `lock::FileLock::acquire_announced`): its holder, a `start` or `finish` of the same branch, may wait that long for each of the ledger's locks during its claim change. A release write whose wait runs out gets `LockError::Held`, which names the holder's pid and command words where the lock file holds them, and otherwise says the holder is unknown and how long ago the lock was written, and the wait it gave up after, prints it, writes nothing and exits `3` (`main`'s error exit). The `using-knives` skill states the claim writers' wait and refusal messages. Each lock is the kernel's advisory lock on its file (`File::try_lock`, `flock` on Linux), held by the open handle and gone with the holder's process. A lock file is never unlinked: it is the inode every waiter locks, and a path delete after an unlock would put two waiters on two inodes, each holding "the" lock. A knives that takes `state.lock` by exclusive create and unlinks it on drop reads the persistent file as always held, and holds no OS lock while it runs, so this binary acquires beside it and its unlink leaves the two on two inodes; the two binaries must not run concurrently on one machine, hooks included. The holder writes its pid into the file after acquiring, then `knives` and its command words up to the first option (`knives finish feat/x`, never an option's value), in one write; a refusal names both. `start` holds its branch's lock across `fetch_all` and workspace creation, so a wave of N concurrent `start`s of one branch waits about N times one start's hold, and `start`s of N different branches wait for none, but for the turns their claim pushes take on a shared ledger. The sidecar locks — sightings, the hook's session state — wait a fraction of the claim budget: a stale one must never stall a hook event.

Every recording command (a cut, `cut --at`, a fixed branch's record of its
publish remote's commit, `cut --corrects`, `adopt`, `include`, `drop`,
`advance`, and `release rebase` with its drop of landed members) uses two
locked passes. The first reads the plan, repository and ledger, runs
every check, signs and stages its write, and makes its create-only local root.
Staging stores an unpublished jj operation: it exports no git branch, moves no
visible bookmark or working copy, and does not add the write to the head's
index. A fixed branch's record makes no operation, and stages nothing. The
command releases the fork lock before pushing the root, so a stalled
publication keeps no other writer of the fork waiting. It takes the lock again,
re-reads the repository and ledger, and runs the same checks against the same
write: the composition gate, the loss reading and the in-hand check, and for
`cut --corrects` the correction's checks, the publish remote's commit and the
withdrawn write's visibility among them. Network answers are reused, not
fetched under the lock. The rebase's second pass builds none of its writes
again, since a rebuild makes new commit ids: every gate of the rebase reads
its inputs, never its writes, so the inputs it compares (the release in hand
by its content, the target, the members, the stale bases, the release names
it keeps or takes along, read before the write that sheds stale bases, the
rule, the landed members' tips) and the landing's compare-and-swap stand for
them (`release_rebase::rebase_pass`).


`knives start` also states the fork's `immutable_heads()` (detector 11 has the rule and why) in the repository's own jj config when that config states none, refreshes the one it wrote earlier when the entry's rule has changed, and says so on stdout — naming a user-level rule the write now shadows, when there is one. knives' own library-side rewrites (`describe`, `abandon`, reap) keep jj's default pin set on purpose: a rebase may move a member out from under a stale ref; knives never rewrites what a remote still names.

`knives release rebase` moves the release's branch in process, as `jj rebase -b <release> -d <target>` moves it (`jj::Stage::rebase_branch_onto`): the roots of `<target>..<release>` with every descendant, read at the staged operation the move starts from, moved by jj-lib's `compute_move_commits` with the options jj's `rebase` passes with no flag, and each moved commit whose change the target already holds with the same content abandoned, as jj does without `--keep-divergent`. Before it moves anything it asks jj, read-only at that same staged operation (`jj --at-operation … log`), which of those roots `::(immutable_heads() | root())` holds, the check jj's own `rebase` makes of the roots and of nothing else. The roots reach jj as a revset alias in a temporary config file (`--config-file`), never in `-r`: Linux refuses any one argument longer than 131,072 bytes, and a list of a few thousand roots is longer. The read runs under `RepoEntry::rebase_immutable_heads()` (`--config` for that read alone; detector 11) where the checkout states the rule `knives start` wrote; where it states a person's own rule, or none, it runs under that rule as it stands and says so, so a pin a person added still refuses the move (`Commit … is immutable`), and nothing is written. The command snapshots the checkout's working copy before it stages the move, as jj's rebase did, and afresh in its second pass before it lands it, so an edit made there during the push is one the landing's compare-and-swap reads; where the landing moves the checkout's working copy, `jj workspace update-stale` checks it out at its new commit. The move rewrites every descendant of the moved members, including earlier published releases that rest on them but are no longer ancestors of the release in hand. Their tags stay on the originals, which keep their commit ids, and the move leaves an untagged copy of each with the original's change id; the tagged original is hidden by the rewrite, still named by its tag. That covers every tagged commit the move copies, fork releases and `keep/*` retention tags alike, since upstream's tags are immutable and a move that would copy one refuses. Before the move the command records the tagged commits in `roots(<target>..<release>)::` that are not ancestors of the release; afterwards it finds each one's copy (same change id, not the original, descended from the target) and abandons it in one staged operation, `knives: <release>: abandon rebased copies of earlier releases`, through the same `assert_mutable` gate as every other in-process rewrite. A copy with a local bookmark or a workspace's working copy on it, or a descendant that is not itself a copy being abandoned, is somebody's work: it stays, and the report names it and what rests on it. Copies stacked on each other, a retention tag on a commit built on an old release, go together, children first. Before any of this the command refuses, naming `knives start` as the refresh, when the checkout's config still states a rule an earlier `knives start` wrote that is no longer the fork's.

A branch that does get rebased onto a newer trunk (a maintainer asks for it) is still its own member: `advance`, `include` and `drop` match a member to its branch by change id as well as ancestry (`MemberSuccession`), and fall back to the parent set the release's last cut or edit event recorded — a `parents` field naming every bookmark at each parent (`release_model::member_parents`), which is what answers for a branch rebased outside jj or landed upstream, where the repository itself no longer can. Reading a rebased branch as a stranger to its release is what led agents to keep a second "release-lineage" copy of each pull request branch. One branch, on the shared base, rebased only when someone decides to; the release follows.

### `knives release`

Cuts, edits or repairs a release under the repository's configured scheme. Everything here is a check, never a prompt: a CLI in a non-interactive agent session has nobody to ask.

A release's parent set is its membership: a flat merge of feature and fix branches, never the upstream base — members fork from it, so it is reachable through every one of them, and no base/member role exists to classify. `include`, `drop` and `advance` are the membership edits. Each duplicates the release onto the changed parent set and writes each file by a rule close to git rerere's (`jj::edit_candidate`). The edit reads the plain merge of the release in hand's own parents, its carriers left out, with no release-log union, as `jj new` makes it. Where that merge leaves conflict hunks in a file, the release's own content there is a resolution, whether or not an adopt recorded it, unless the release still leaves every one of those hunks open with the sides it had. These gates, and the release-log one below, are read before the edit asks what any member contributes. The edit keeps a resolution only where the plain merge of the new parents leaves the same conflict at the path as the old merge, by conflict identity (below; `jj::edit::RuleTrees::ruled`), or holds what the duplicate holds there; a keep writes the resolution re-applied to the new merge, or the duplicate's value (below). So a new member that leaves the file as its merge base has it, whose side cancels with that base in each region, keeps the resolution. Everywhere else the edit writes the plain merge of the new parents in the file and names the file where that changed it, and says so when the release had also changed lines outside the conflict hunks jj showed for it (its own order of the terms, `jj::edit::Answered::hand_change_left_out`), a hand change that merge does not carry. A `CHANGELOG.md` or `RELEASE_NOTES.md`, whose old-merge conflict the release-log union joins, as every write applies it, is left to the union; the union then runs over what the edit wrote. The edit builds that write as a scratch candidate (`jj::EditCandidate`) and checks it before it commits anything (`jj::EditCandidate::lost_lines`, `release_edit::edit_losses`). The check reads each path where the candidate differs from the release in hand, and each path that an included or advanced member changes. It places each line of each remaining member's own change (`own_lines::place`), from the member's fork point with the trunk, or, for a member that the trunk contains, from where the trunk took it in (`release_edit::HeldBase`, below), in three versions of the file: the candidate, the release in hand and the plain merge of the new parents, each with its conflicts written out in jj's snapshot style (`jj::edit::placing`). A line counts as lost where the candidate lacks it away from any conflict, the release in hand holds it, holds it at a conflict or the edit brings it in, and the plain merge holds it or holds it at a conflict. Then the edit writes nothing, names each path, member and line with the remedy, and exits `3`. With `--allow-loss <reason>` it writes the candidate and names the same lines as lost. Its event then records `; lost: <path> (<member>: <n> line(s))` for each path and member, then `; why lost: <reason>`, after the delta and before the parents (`release_edit::loss_event_text`), so `release_model::unchecked_mark` never reads the reason as the mark. Where no line counts, the flag changes nothing. The signed rebuild refuses if its tree differs from the checked one, then stages the write without publishing an operation (`jj::EditCandidate::stage`). A rebase moves the release with jj's rebase, and its landed drop keeps the duplicate. A cut names the composition in hand verbatim and keeps the duplicate too: its composition gate holds each fix by hand. Nothing recomputes membership from the branch list after the first cut.

Conflict identity is the conflict of the plain merge at a path, read with what
each member contributed to it (`jj::edit::signature`). For each path the old
merge leaves conflicted, the edit asks the merge-contribution API of the
sjawhar/jj fork (`jj_lib::rewrite::merge_commit_trees_with_contributions`,
through `jj::edit::contributions`) twice: for the old parents with the new
parents they lack as reference, and for the new parents with the old parents
they lack as reference, each with the upstream trunk commit the edit reads as
base (`release_edit::ReleaseInHand::trunk`). Each parent is a member; an
`advance`'s new tip is the member of the tip it replaces, by the edit's own
record (`jj::EditRecord`, `jj::edit::member_tokens`), never by a bookmark.
Old and new occurrences are assigned independently: reusing a tip vacated
by another branch in the same edit does not conflate its old and new members.
The API reads jj's merge one step at a time, as the fork merges, and credits each
member with what it changed against the history it shares with the trunk and
the other members, so sides jj joins before a later parent conflicts with them
keep both members, and a member stacked on another keeps the other's credit.
It answers each path as resolved, inside a conflict at an ancestor (a conflict
between a directory and something else), a text conflict (the executable bit
jj resolves, and one reading of the conflict for each base it can be split
by, each reading's unresolved regions in file order) or one region of whole
values. jj splits a conflict into hunks by diffing every term against the base
it reads first, so that base decides the split, and a hunk one base shows can
merge under another; jj keeps the terms in the order its fold left them, which
follows the commit ids. So the API reads the conflict once with each distinct
base first, ordering the other terms canonically and ignoring serialized
virtual-base annotations. Where a reading leaves no hunk unresolved, the whole file is its
one region. Identity compares the readings as a set (`jj::edit::signature`),
each by its regions alone, never by its first base's whole text, which holds
lines outside every region: each region's distinct bases and sides,
each as a set, after the region's own
cancellation, and in each side its hidden duplicates: the byte
ranges, the deletion points of the base's text and, for a whole value, the
kind of value that two or more members contributed, each with its count.
Counts of 0 and 1 compare equal, so only a duplicate is identity beyond the
texts, and a path that newly resolves, or whose reading by any base gains or
loses a region, differs.
Where the new merge puts old conflicts under a conflict at an ancestor, the
release-log gate and the gate for a release that answered nothing are judged
on each old conflict, and the new merge is compared with the duplicate,
written and reported once at the ancestor (`RuleTrees::ruled_at`). That
write replaces the subtree, so the report also checks edits to clean
siblings against the directory sides it writes. A side carries a regular
file edit if it also holds the edit when it changes independent text.
An error of
the API fails the edit with its message. This comparison never supplies the
written tree: that remains jj's actual plain merge. The gate for a release
that answered nothing judges in jj's own order of the terms, the order jj
showed the person (`jj::edit::conflict_at`, `keeps_duplicate`): a conflict jj
left that another base's reading resolves, or a hunk another reading joins
with another, is still one the release answered. A release
that left every original conflict hunk open still keeps the duplicate, and
release-log union eligibility is still read from the actual old merge.

A keep writes the release's resolution re-applied to the new merge's resolved
text (`jj::edit::reapplied`): a three-way merge of the release's file and the
new merge's text over the old merge's, each merge's text its resolved hunks
with each region that does not resolve written as one placeholder line, the
same for that region in both merges. Each merge's hunks read the terms as a
reading of the API does, with that reading's first base first
(`jj::edit::with_first_base`): the old merge's first reading, and the new
merge's reading of the same regions (`jj::edit::replay_splits`), since a base
changed only outside the regions can sort another reading first. Each split
must leave as many regions as its reading, so the region a placeholder
stands for is the region identity compared. Before replay, Knives aligns the
clean text without using placeholders as anchors. A region on the other side
of a matching line is a different conflict, even if its terms and
contribution counts are unchanged. A conflict with any virtual base, or
without a base for replay, is not replayed. The
placeholders hold a nonce, the
SHA-256 of the texts merged, and a text that holds the nonce fails the edit.
So each region's answer and each hand edit outside the regions are carried,
and the new merge's changes elsewhere are taken. A release that left part of
the conflict open holds a conflict of its own; each of its terms is re-applied
alike, so a part it answered keeps its answer and a part it left open stays
open. Where the release's value
is not regular files of one executable bit, either merge is not a conflict
between regular files with one executable bit (`jj::regular_files`), either
split has another number of regions than the API's first reading, or that
merge does not resolve for some term, the keep
writes jj's duplicate
of the release, as before. jj's duplicate does arithmetic on whole terms: it
subtracts the old merge's sides and adds the new merge's, so where the old
merge keeps a member's side apart (its file whole, never joined) and the new
merge lacks it, the duplicate subtracts that side from text both merges
resolve away, and puts back, for one, a line two members deleted. A
re-applied keep that equals the duplicate changes nothing; one that differs
replaces it and is named nowhere, as any keep.

Each write a release command records is published before its event is appended (`ledger_retention::Publication::root`, `Publication::push`): its commit is kept under a create-only local root, `refs/knives/cuts/<full commit id>` for a cut of every kind (a knives cut, a `cut --at` record, a fixed branch's record of its publish remote's commit), `refs/knives/adopts/<id>` for an adopt and `refs/knives/edits/<id>` for every other edit (`include`, `drop`, `advance`, `rebase`, and the drop of landed members after a rebase), and that ref is pushed to the fork's publish remote (`RepoEntry::publish_remote`: `release` where the entry has its own release remote, else `origin`) under the same name, never forced, carrying the commit's ancestors. A remote that already holds the ref at that commit is a success, also where another writer's push of the same write reached it while this push was in flight: git refuses this push's creation of the ref (`reference already exists`), and a read of the remote's ref (`ledger_git::remote_ref`) then finds it at the commit. The publish remote is where every clone of the fork fetches from, as `git notes` keeps its notes under a namespace the tool pushes on purpose; the ledger's repository is not, since its fetch maps `refs/knives/*` to machine refs. A publish remote whose push URL names another repository than its fetch URL, each as git expands it (`ledger_git::remote_urls`, compared with `remote_url::same_remote`), is refused before anything is pushed, with no event appended and no bookmark moved, and the error names the remote, its fetch URL and each push URL (`ledger_retention::PublishError::PushesElsewhere`). The writer a recording command records with (`main::scribe_for`, `Scribe::publishing_to`) appends no event of a write this process did not publish (`ledger_retention::before_record`), and a withdrawal names no new commit and publishes nothing, so `cut --corrects` publishes the cut before any withdrawal. A write is published before the operation that makes or moves a bookmark to it is committed. Every recording command (a cut, `cut --at`, a fixed branch's record, `cut --corrects`, `adopt`, `include`, `drop`, `advance`, and `rebase` with its drop of landed members) stages its write and pushes it between two locked passes (below): the cut's rebuild and name (`jj::Candidate::stage`), the bookmark `cut --at` makes, adopt's rewrite of the parent lines (`jj::describe_commit`), an edit (`jj::EditCandidate::stage`), and the rebase's whole chain (the write that sheds stale bases, the move, the restore of the pushed release names, the re-describe, the cleanup of the copies the move made and the drop of landed members) land only after the push and the second pass's checks, adopt abandons earlier writes only then, and a fixed branch's record makes no operation at all. So a refused push appends no event and leaves every bookmark where it was, and the same command makes and records the write again once the remote takes the push, with no `adopt`. A rebase records two writes, its re-describe and the drop of landed members after it: it stages both on one chain, pushes both before either event, and appends them in order once both land; the drop reads the rebased release as its source, with no carrier and no plain commit left by the write before the move, so it needs no event of the rebase. A refused push of either leaves only the unpublished stage: no bookmark moved, nothing is put back, and another session's operations and every working-copy snapshot stand as they were. A step of the rebase that fails before the push leaves nothing either, and its held report, which describes writes that never land, is not printed. The error names the commit, the remote, the ref and git's answer (`ledger_retention::PublishError`).

For each of those commands, publication has separate local-root and network
steps (`Publication::root`, `Publication::push`), with no open jj transaction or
fork lock held during the push (`release_recording::record_in_two_passes`).
Their signed rebuilds use `Candidate::stage` and `EditCandidate::stage`. Only
after the second pass agrees does `Staged::land` tentatively merge the stage on
the current head. Every local bookmark and every workspace working-copy commit
that this tentative landing would move must still hold its first-pass value.
The check covers new bookmarks and workspaces too, not just the original staged
delta. It also re-runs the same keep/abandon/hide decisions at the current head
and refuses new descendants of commits it would hide or a newly hidden parent.
A parent already hidden when staging began remains accepted. Rewrites of work
that existed before staging preserve their operation predecessors; ordinary
release edits and cuts replay as one new operation, and adopt's rewrite of the
parent lines keeps its predecessor. No export or published operation precedes
these checks.

Only a successful landing appends the prebuilt, compared events and prints the
write's report: a withdrawal's before its cut's, and an adopt's after it
abandons the earlier writes nothing rests on. A changed answer or preimage exits
`3`, names what changed and says the same command can run again. It moves no
bookmark and appends no event. The remote keeps the pushed ref. The refusal
calls it unrecorded only if the ledger read under the second lock has no event
whose first evidence is that commit; otherwise it identifies that event. If
the locked read fails, it says the status could not be checked. Another
writer's operations and ledger entries remain untouched. A `cut --at` whose
second pass finds its very name and commit already recorded explicitly
completes without another write: its held lines print and its normal
already-recorded exit is returned, with no changed-fork note or duplicate
event. Every other second-pass outcome without confirmation is a changed
fork, which exits `3`; an error is none: where a second pass returns an
error, which no change of the fork explains, or the fork's lock cannot be
taken again after the push, the command names the pushed refs and their
recorded status as the refusal does, says it moved no bookmark and appended
no event, and fails with that error and its whole chain, as every error fails
a command (`release_recording::record_in_two_passes`).
A second pass that takes another path than the first, because the fork
changed during the push, is a changed fork, never an error: a fixed branch's
cut whose first pass recorded the publish remote's commit, and so staged no
commit, and whose second reaches a cut of its own refuses so and names that
change (`release_recording::Recording::changed_path`).
The rebase's landing also asks again, at the head, what its move read from
the repository (`jj::Staged::land`): whether the `immutable_heads()` it ran
under holds a root it moved, as a tag, a trunk or a remote bookmark made
during the push can pin one under the checkout's own rule; and which commits
it rewrites outside the release's ancestry a tag names, the tagged commits
whose copies the rebase abandons. Either answer changed refuses it, naming
the commit. A tag on a member alone changes neither answer under the rule
`knives start` writes for the rebase, which holds no tag, and the move hides
that commit with the tag still on it, as `jj rebase` does. Nor does a tag on
a commit that the stage's base does not index, as a fetch during the push
brings one with its commit: the move never read it. Its first-pass
report prints after the landing, before its events; the repeated headings of
its last write print once, after them.


The push of a write (`ledger_git::push_ref`) has a deadline of its own, half an hour (`ledger_git::run::PUBLICATION_DEADLINE`), where the ledger's own fetch and push are ended after a minute: it carries every commit of the write that the publish remote lacks, and the user's pre-push hooks run inside it, where a hook can scan each commit that it sends. A push ended at that deadline is a refusal like any other, and its message names the deadline.

Another clone reads those writes through `jj::fetch_all`. `knives sync` and `knives start` use every declared series publish remote (`bind::Fork::declared_publish_remotes`). `knives release adopt` fetches from the selected series' publish remote when the release has no local bookmark. After `jj git fetch --all-remotes`, knives fetches `refs/knives/{cuts,edits,adopts}/*` from each requested remote with `--prune` into `refs/knives-fetched/<remote>/` (`ledger_retention::published_refspecs`). A fetch straight into `refs/knives/` could overwrite a local root, even without `+` (git-fetch(1), "Refspec"). Each local root is then made from its staged copy with the create-only update a write's own root is made with (`ledger_retention::take_published`, `create_root`). A local root at another commit than the remote's is kept and reported in one line naming the ref, both commits and the remote. A remote's ref that is not at the commit its name names is reported and not taken. A remote that keeps none is no error. `sync` carries those lines as notes, and `start` and `adopt` print them. jj imports no ref outside `refs/heads`, `refs/tags` and the remote-tracking refs, and jj-lib resolves a commit id only through its index (`CommitPrefixResolver::try_resolve`), so a commit that only such a ref holds does not resolve in a clone where jj never held it. The fetch therefore indexes the commit of every local root that jj's index lacks, with its unindexed ancestors, as a hidden commit (`jj::index_hidden`, `MutableRepo::index_commits`), in one operation, `knives: index <n> published release write(s) as hidden commits`. Full-id resolution, ancestry, revsets and the member line readers read it. The commit stays out of the view's heads, existing bookmarks and the working copy stay in place, and an already indexed commit is left as it is. Since every knives fetch indexes every local root jj lacks, an index jj rebuilds from the operation log, which keeps only commits some view or operation named, is filled again by the next fetch.

A release made outside knives is recorded with `knives release cut NAME --at REV` (below). `in_hand_write` and `adopt` measure a matched write's own change against its parents less its carriers (`release::write_composition`) and rebase that change onto the release's members (`Repo::holds_rebased_write`), so a jj rebase of the release over a member rewritten in place reads as recorded.

A release finished by hand is recorded with `knives release adopt [NAME] [--why TEXT]`. The record is an edit event (`edited <release> as <commit> (change <id>) with <n> parent(s): adopted: …; parents: …`), so `release_model::recorded_writes`, the audit and every older knives that reads edit events take the commit as the name's newest write with no reader change; the ledger is shared with machines on older builds. Its `parents` copy the event of the write it replaces, so `advance` and `include` keep each member's branch names. That write is the newest recorded write whose recorded parents, carriers left out, match the commit's parents, carriers left out, by commit or by a visible rewrite. The commit is measured against that write rebuilt on the commit's member parents, the tree `Repo::holds_rebased_write` reads (the write itself when the commit equals an older recorded write), so a member rewritten in place, which makes jj rebase the release, is no change of the commit's own; where this repository does not hold the write or its event carries the `; unchecked:` mark (`Replaced::is_baseline`), it is measured against a fresh merge of the member parents with the release-log union, and the output says which. A file changed beyond that baseline's conflicts is a repair or a renumber, so it needs `--why`, which the event keeps. The event's `fix_files` (`ledger::Entry::fix_files`, `release_adopt::fix_files`) list the files the commit resolved by hand, then those it changed beyond the conflicts, each path whole with how it changed (`ledger::FixFile`, `ledger::FixChange`), beside the text, which names the same files joined by `, ` as every knives reads them. The text cannot give back a path that holds `, `, `; ` or ` (why: `, and the list can. The list is an optional frontmatter key, the ledger's compatible extension point: an older knives ignores it, and this one reads an event without it, as an older knives writes it, from the text. A word for how a file changed that this knives does not know reads as `FixChange::Unknown`, and its path stays a file of the fix. For each member and changed file, `adopt` counts the member's non-blank added lines, from its fork point with the trunk, or, for a member that the trunk contains, from where the trunk took it in (`release_edit::HeldBase`, below), that the commit does not hold. It exits `1` (`LostLines::is_finding`) only when the baseline is a recorded write, never an automerge, and only for a member's line lost from a file the baseline left without a conflict that is not a release log, or for none of a member's blocks left in a release log or a conflicted file; a block cut down there is reported, and the exit stays `0`. Those counts do not refuse the adopt: a person reviewed the resolution, and a gate needs a measured failure of review first. The superseded-tip check below can refuse it before it records anything.

An adopt separately reads each superseded tip O the write W it replaces keeps in `loss_references` (`release_adopt::superseded_tip_losses`). Each loss reference W carries is read exactly once (`release_adopt::measure`): `lost_lines` reads each member parent of the adopted commit that has a base (`forked`), `read_kept_members` reads each kept member it reaches with a base (`KeptReadings::compared`), and every other one is read as a tip (`Replaced::superseded_tips`), one whose rewrite `lost_lines` reads and one with an `Unread` base among them. Over an unchecked or absent W, `lost_lines` counts a member parent's lines against the automerge and charges none, as for every member parent over an automerge. A tip's base is the one `jj::Repo::release_base` gives; where the trunk contains the tip and the adopted commit's parents reach it, that base is the tip itself, so no line of it is read, and the adopt prints a line saying that the trunk holds it and a parent of the release reaches it. For a member parent of the adopted commit, the only line is the `HeldBase::Unread` line that `measure` prints with the other base lines when the adopt records. A tip this repository does not hold refuses the adopt with `release::UNREAD_REFERENCE`, and nothing is written. It reads O's own lines from its base against the adopted tree and carries forward W's already-lost lines. At a path W leaves conflicted, it carries a line forward only where O's held reference before W lacks it too: O's newest listing write before W (`CompositionBaseline::listing_write_before`), held here, or the held write that same-name published supersession reaches from it (`release::member_reference_before`); and W's merged content outside its conflict regions and every side a region adds lack it (`jj::Repo::member_lines_by_side`, `own_lines::MemberLines::carry_forward_where_each`). The file merge is jj's own hunk merge, not a reading of the whole-file adds: a line deleted in a clean hunk stays absent even when another hunk conflicts. Bases never count; unreadable regions or an unreadable earlier write carry nothing forward at that path. Each remaining loss refuses the adopt before any write (exit `3`), naming each line; `adopt --allow-loss <reason>` records the lines with `release_edit::loss_event_text`, as include records a loss. Its reason has include's grammar and non-blank rule, separate from `--why`. The adopt keeps each tip in its own loss references, including through another adopt, so the next cut reads it against that adopt. It is still no member, and `--allow-drop` states none of its lost lines.

The commit's parent block (below) can be false, since jj keeps a message when it rewrites a release over a member rewritten in place. Where the block has a false line or a parent with no true line (`release::read_parent_block`), and adopt may write the held commit (`release_adopt::kept_as_it_is`: it is unpublished, as `release_adopt::is_published` reads it, the publish remote holding it, a tag on it or a `record: published` note of the name naming it, and jj's default rule does not hold it immutable, `jj::Repo::immutable_pin`, read before any write; as for knives' other library-side rewrites, the repository's own `immutable_heads()` setting is not read), adopt writes the message again. The new message drops each false line and keeps every other line, and each parent line it adds takes its source from `Adoption::provenance`, a carrier's source being its carrier label; the doc of `release::rewritten_parent_block` is the rule's home, line by line, and `knives release adopt --help` gives it. The reader and the rewrite test the first line with the same function (`release::release_first_line`) and sort the block's lines once, the same way (`release::sort_block`). Adopt decides this after `refuse_unfinished` and `measure` and before `abandon_unheld_writes` and `record`, so a refusal writes nothing. The write sets only the description (`jj::describe_commit`, which unions no release log). A working copy on a descendant would move with the rewrite, so `jj::describe_commit` refuses one, read in the view the rewrite starts from (`jj::JjError::WorkingCopyAbove`), and adopt says so, naming the workspace and `jj new 'trunk()'`, and exits `3` having written nothing; any other jj error at the write exits `3` too. The new commit then stands for the held one in `abandon_unheld_writes`, in the event's evidence and text, and in the report (`release_adopt::report_parent_lines`). Where the newest recorded write itself, its event unmarked, has a block that is not true and adopt may write it (`release_adopt::Newest::Itself`), adopt writes it again and records the copy as it records a re-signed write (`Newest::Rewritten`), so a second adopt finds nothing to adopt. A published commit, and one that jj's default rule holds immutable, keeps its message: adopt records it as it is or, where it is the newest recorded write itself or a re-signed or metaedited copy of a published write, finds nothing to adopt, and names each false line on stderr with the reason (`release_adopt::name_kept_false_lines`); the event and the exit stay as they are.

For a cut only, `jj::Repo::cut_hold` supplements the no-clean-order rule below.
The supplemental reader enumerates bounded contextual placements of the fix,
the reference's change and each member's change, in every permitted order.
All complete results must equal the subject's exact bytes. Missing placements,
fix conflicts, differing results and exhausted bounds leave the fix undecided.
The baseline must be a recorded commit. Each member's base must be that commit
or have an unchanged file on every path from that baseline to the member base.
A synthetic baseline, multiple base heads or an unread origin is not a certificate.
All involved files must be resolved regular text with the same mode. Adopt and
edit keep the ordinary reader; this proof adds no waiver. The refusal names the
cause the cut hit after the no-clean-order clause, which every cut-only cause
follows. The file's shape is read first (`Repo::cut_proof_files`): a file that
is not one-mode text keeps `Undecided::NoCleanOrder`, whatever its origins.
Then `jj::Undecided::UnprovenOrigin` names the first member whose base the
graph does not certify and its `jj::OriginGap` (`Repo::member_origin_gap`;
an automerge baseline and a rebuilt write are separate gaps).
`Undecided::Placements` names the first complete placement whose file differs
from the subject's, the first differing line, a placement that gives the
subject's file where the proof reached one, and whether the proof read every
placement (`placement::prove`'s `Refusal::Differ`, which outranks a later
conflict or bound); and `Undecided::PlacementBound` the bound. A proof that
conflicts before any placement differs keeps `Undecided::NoCleanOrder`.

No flag lets a cut go ahead over an undecided fix: `--allow-drop` and
`--allow-loss` do not name one (`AllowDrop::names_every`). Only a decision
record decides it. The release owner, once a review rules the file correct,
runs `knives release decide RELEASE --at COMMIT --path PATH --evidence LINK`
(`release_decide::run_release_decide`). Like every release write it pulls
the ledger first and refuses on what the pull or the read could not bring
(`release::pulled_ledger`), then reads the commit and appends under the
fork's lock. It refuses (exit `3`, nothing written) a COMMIT this repository
cannot read and a PATH that is not one resolved regular file there
(`jj::Repo::file_bytes`), and a RELEASE that no series of the fork owns is a
usage error. The record is one event of RELEASE, owner and email stamped by
the `Scribe` as on every event, LINK its evidence, and one
`ledger::DecidedFile` in its `decided_files` list: the path whole, the
SHA-256 of the file's exact bytes at COMMIT (`release::sha256_hex`) and
COMMIT's full id. Its text starts `decided `, so no reader of a release's
writes (`release_model::recorded_write`, `ledger_retention::release_anchor`)
takes it for one, and an older knives ignores the list. A cut that records a
commit, a fixed release branch's or `cut NAME --at REV`'s
(`CompositionGate::decided_release`), reads its release's records after the
gate's check, for each file the check left undecided, whatever the
`jj::Undecided` cause (`release::apply_decision_records`, called only from
`release_cut::recorded_composition_check` for `CutSubject::Committed`). A
file is carried only where a record names exactly that full commit and
exactly that path, and the SHA-256 of the file's bytes at the commit is the
record's; the cut prints a line that names the record. A record that names
them with another SHA-256 leaves the file undecided, and the refusal says so
(`UndecidedFile::at_cut`, `release::FileAtCut`). Nothing else is read
differently: a lacked file stays lacked, a record of another release, commit
or path decides nothing, and an `adopt`, an edit and a candidate read no
record. The undecided line of a cut's refusal (`release_cut::decision_remedy`)
ends with the command, its release, the cut's full commit and the path filled
in. Where the cut's commit holds no one regular file at the path, which
`decide` would refuse, it names no command and says instead that no decision
record can decide the file; a candidate, which is no commit yet, is told that
a record decides a file only at a commit a cut records.

For a new regular file created only in a committed cut's merge resolution,
`knives release decide ... --resolution-only` writes a separate
`resolution_files` list with the reviewed file's full cut id, path and
SHA-256. The committed-cut audit removes that path from unexplained drift only
when the record's release, commit, path and hash match, and the path is absent
from the previous release, upstream trunk and every parent. It leaves losses,
existing-file drift and fix-by-hand checks unchanged. Older knives ignore the
list; it is never read as a `decided_files` entry.

A release cut outside knives, by a person or a script, is recorded with `knives release cut NAME --at REV` (`release_cut::record_hand_cut`). It makes no commit, uses no temporary name and makes no throwaway cut. The record is the cut event a knives cut writes, with `; recorded: composed outside knives` in its text and no `unchecked` mark, so `adopt`, the edit verbs and another machine's audit read the name as recorded with no reader change. The name's grammar comes first (`requested_cut`: a usage error, exit `2`; on a fixed scheme `--at` takes the fixed scheme's recording path, `release_cut::fixed_record_at`, not this one). A name git cannot hold as a ref has no `CutKey` (`ids::ref_segment_flaw`, the one rule a series name is held to as well), so it is never the newest cut nor reaped, and `release::cut_name` refuses it with the rule it breaks. Then the pulled plan. Then the gates come in order (`hand_cut_gates`), each a refusal that writes nothing and exits `3`: REV is one commit that shares history with the trunk (`jj::Repo::shares_history`: a common ancestor other than the root commit, so the root commit and a commit made on the root apart from the trunk are refused), with no conflict and no workspace on it (`release_adopt::refuse_unfinished_commit`, which `adopt` shares); a recorded write of NAME is REV, which is already the record, or the commit is `adopt`'s, and the refusal names the recorded commit; NAME sorts after every other release of the series, locally, on the publish remote and in the ledger (`newer_release`, which reads the newest other ref as `release_model::previous_release_for_record` does, once, before the gates); each ref of NAME names REV, and with none the local bookmark NAME is made at REV, after every check; a published NAME is one the publish remote holds. A published REV the publish remote lacks only waits for its push, so that refusal gives the commands that make the bookmark where no ref exists, push NAME to the publish remote and run the record again (`unpushed_record_remedy`), never the published remedy of a hand edit. Each command a record prints holds NAME as one shell word (`ledger::shell_word`): a label may hold `$`, a quote or a backtick, so a name with any character outside `A-Za-z0-9._/+-` is single-quoted. The command exits with the worse of the plan's exit and its own (`Exit::worst`), so a record, or a name already recorded at REV, exits `0` when the plan is clean. The members are REV's parents, carriers left out (`hand_cut_composition`, which keeps each member with where it came from, `release::parent_sources`), and a parent a trunk position reaches (`release_model::trunk_reaches`) is never one: it is kept apart as a base, which the event does not record and the audit reads beside the members (`AuditContext::trunk_parents`). REV is refused when it merges no member, when one is the series' previous release (`release_model::previous_release_for_record`, which is never a member; `previous_parent_remedy`), and when one carries a merge past the trunk (`chain_record_remedy`). Those two refusals share one clause (`release_cut::FLAT_RELEASE`): the first ends `which is never a member; a release must be a flat octopus merge of the trunk and its member branches: merge the members, not the previous release`, and the second ends `a member above stacks on an earlier merge; a release must be a flat octopus merge of the trunk and its member branches: rebase each member above off the trunk`. The audit reads each member and each base by its own lines (`release::audit_cut`, below): each member from its own fork point with the upstream trunk (`AuditContext::upstream_trunk`), and each base from the fork point of all the members and the trunk (`HandCut::base`, `AuditContext::trunk_parent_base`). Like `members --verify`, it carries nothing forward from an earlier release (`AuditContext::previous` is `None`), so a member whose own line REV lacks is missing, and the line is named. Its drift is measured apart from that (`AuditContext::drift_from`, which carries the `DriftBase` its rows name): from the newest other release of the series, the release in hand a cut measures from, so a file no member, base or trunk explains refuses REV. A file that the gate holds of a fix by hand is left out of the drift, and only such a file (`release::CutAudit::leave_fixes_to_gate`, with the gate's `CompositionGate::fixes`, after a knives cut's audit too): a fix is no member's content, so no member tip explains its loss, and the gate, not the drift check, judges that file and refuses a subject that lacks it, once, naming its adopt and the file. The series' first record follows no release, so its drift is measured from its members' fork point with the trunk (`HandCut::base`, `AuditContext::drift_trunk`). A first knives cut builds its own tree and runs no drift check; a first record can hold any change, and every later record measures from it, so a change no member explains refuses it as it refuses a later record. Each row of such a file names the base it was measured from (`release::unexplained_row`, `release::DriftBase`): `the members' fork point with the trunk` for a first record, `the previous release` for every other cut and record. The composition gate follows. Every composition gate, a knives cut's, the fixed scheme's recording path's and a record's, holds its subject against one baseline (`release_model::CompositionBaseline::read`, whose `except` is the name of the record the gate holds, `release_cut::CompositionGate::read_baseline`): the previous cut's event (`release_model::last_series_cut`), and the newest write of the release in hand (`release_model::CompositionBaseline::newest_write`, the first of the series' writes in their one order, `release_model::series_write_events`), which is the newest name in the series' one order that the ledger records a cut or edit of (the fixed branch under a fixed scheme), NAME aside for a record, at its newest cut, edit or `adopt` event. The gate never holds its subject to less because this repository lacks something: a recorded member it cannot resolve counts as dropped, and a newest write it does not hold refuses the subject (`CompositionCheck::absent_write`), since nothing here can tell what that write carries. The members of each event are its evidence after the commit, less, for the newest write, the parents its parent set labels as a carrier (`release_model::event_members`). The subject must carry each member that either event records, once each (`CompositionBaseline::members`, `release::uncarried_recorded_members`); a reachable rewrite of a member carries it only when it stands for it (`jj::Repo::standing_rewrites_of`, with `jj::Repo::stands_for`: a successor of it, which has it among its predecessors in jj's operation log, or a commit with its tree), so an older version of the member, which only shares its change id, carries nothing for it. A recorded member that none of these carries is read by its own lines in the subject, from its own fork point with the trunk (`jj::Repo::member_lines`). It is dropped where the subject lacks one of its lines, and inconclusive (`CompositionCheck::inconclusive`), which refuses nothing, where the subject leaves one of its paths conflicted and it lacks nothing else. The one change-id rule the gate keeps is the succession the ledger records: a member of the previous cut whose change id a member of the newest write has is superseded by that member, as `advance` recorded it, and is not held, while a member this repository does not hold stays held. The cut event restates a member a `drop` removed after that cut, and the newest write holds a member an `include` added after it. No ancestry carries a fix by hand. Each `adopt` the ledger records of any release of the series, before or after that release's cut, that recorded a fix by hand is held file by file, each file against its reference (`release::adopted_fixes`, `release::adopted_fix`, `release::measured_fix_files`, `CompositionDelta::fixes`, `release::fix_lacks`; `release_model::adopted_fix_replaces` reads the write an adopt replaced from the adopt event's own text). A file's reference is the newest of the series' recorded writes, the newest release first and each release's newest write first (`release_model::series_writes`, whose first is the newest write, as both read `release_model::series_write_events`), that holds the file with no conflict (`release::FixReferences::of`, `jj::Repo::conflicted_at`, `release::HeldFile::reference`, `release::FixReference`): a knives write that leaves the file with conflict markers neither ends its hold nor is what a subject is held to there, and the walk stops at a write this repository does not hold, which leaves the file no reference here and is named with its release (`FixReference::Unread`). The fix is the adopt's change against the baseline `adopt` measured it against, the replaced write rebuilt on the adopt's composition or an automerge of that composition (`release::fix_baseline`, which reads it by the one rule `adopt` reads it by, `release::baseline_write` and `release::resolution_baseline`; `jj::ResolutionBaseline`). Its files are the paths that change holds (`jj::resolution_changes`), and the files its event names (`release_model::adopted_fix_text`, which reads the event once, and `release_model::AdoptedFixText::files`, which gives the event's `fix_files` list, each path whole and once). An event without the list, as an older knives writes it, names its files in the text's `resolved by hand` and `changed beyond the baseline's conflicts` parts alone (`AdoptedFixFiles::from_text`, `release_model::text_lists`), where a path that holds `, `, `; ` or ` (why: ` reads back in pieces: so it names every run of at most 16 of a list's pieces (`release_model::TEXT_PATH_PIECES`) joined back with the separators between them, each run once and as a slice of the text (`release_model::text_pieces`, which reads the list once for each separator, and `release_model::text_paths`, which skips a run already named by a hash set), so a list of n pieces gives at most 16·n paths, never every run of a list that any peer's ledger may carry. The adopt's change gives the fix's real files, so of those runs only the paths the adopt's own tree holds are files of the fix (`jj::Repo::held_paths`): a piece such as `y.txt` of `x, y.txt` is none. Where that baseline is the automerge (`release::FixBaseline::Adopted` with no `replaced` write), the change against it also holds each earlier fix by hand that the replaced write carried, each held as its own adopt holds it (an adopt this repository does not hold holds nothing, `release::SeriesFixes::absent`), so `release::adopted_fix` holds this adopt to the paths of the change that its event names (`release_model::AdoptedFixText::names`, the filter `release::measured_fix_files` takes), a wider read than the two lists: a `fix_files` list names a path it holds, and an older event's text names a path that its whole fix region holds between the separators `adopt` writes around a file (`release_model::names_in_raw`): the match reads the whole region, the reason after the lists included, so it can name an extra file the region holds, never one less. An adopt whose commit this repository does not hold holds nothing: nothing here can tell what its fix changed, so it counts neither for nor against a subject, and the gate names it (`release::SeriesFixes::absent`, `CompositionCheck::absent_adopts`). A string that is no repository path, as a peer's ledger may carry, is no file (`jj::is_repository_path`), so it is never held and never an error. A deletion is content: a path's absence is a value as any other (`jj::Repo::same_path_value`). The hold on a file of the change lasts while the change replays empty onto the file's reference there (`jj::Repo::uncarried_resolution_paths`, which replays the whole change once for each reference and reads each path's outcome on its own; a path the baseline left conflicted is carried only where the target holds the adopt's value, since no three-way replay over a conflict can read one), so the hold on a file that the fix deleted ends only where its reference holds the file again. The hold on a named file that the change leaves out, as where this repository measures against an automerge, lasts while its reference holds what the adopt holds there, nothing at both included. A file with no reference stays held. So a fix that a later cut or edit kept stays held at every later release, and a later write that removes the fix from a file, or changes its lines there again, ends the hold on that file alone. Where this repository does not hold the newest write, no fix is held, and the gate refuses for that write. In the subject's own tree, the candidate a cut builds or REV, two fast paths carry a held file first, and no order of the members' changes is read there, whatever it would give (`release::fix_lacks`): the change replays empty there (`HeldFile::replayed`, `jj::Candidate::uncarried_resolution_paths`), so a member that changes other lines of a file whose lines the fix changed costs nothing, or, where the reference is a write (`FixReference::Write`), the subject holds exactly what the file's reference holds there, nothing at both included (`release::CutSubject::same_path_value`), as a later adopt or `include` can change that file again. Each member's lines are read by the member-line reading there, as for any release. Next, a held file that the subject leaves conflicted is inconclusive (`CompositionCheck::inconclusive_fixes`, `CompositionCheck::is_inconclusive`) where the newest recorded write is conflicted there too, before any order is read: the conflict came from a recorded write, so the knives cut goes ahead, exit `1`, names the fix as inconclusive, lists it in its event after `; unverified: `, and leaves the conflict for the person to resolve in place and adopt. A file with no reference here (`FixReference::Unread`, `FixReference::Conflicted`) has the replay alone, so it is otherwise lacked: a subject that holds a file that the fix deleted lacks the fix. Every other held file, whose reference is a write, is read by the order rule with the members of the release being checked (`CompositionDelta::members`, each named as its local bookmark names it, `release::release_member_name`, which `release::fix_findings` passes to `release::fix_lacks`) for one answer of four, carried, lacked, lost or undecided (`jj::Repo::reference_hold`, `jj::Candidate::reference_hold`, both reading `jj::Repo::hold_of`; `jj::ReferenceHold`). The members that change the file are those whose tip the reference's history does not hold and whose base and tip differ there (`jj::Repo::file_changes`); where none does, or one is a commit this repository does not hold, the file is lacked. A member's base at the file is read from the heads (`index().heads`) of one set: its common ancestors with the reference, and the tip of each other such member that is an ancestor of it, so a change that two members hold counts once (`jj::Repo::shared_base_value`): with one head, its value there; with several that hold one value there, that value; with several that hold different values, their merge (`jj_lib::rewrite::merge_commit_trees`, Git's recursive merge over their own common base) read there and resolved (`jj_lib::tree_merge::resolve_file_values`), so a head that changed nothing there adds nothing; where there is no head or that merge is not clean, the base cannot be read, and no order that holds that member is clean. Their changes are applied to the reference's value one at a time, never as one flattened merge: each step is one jj-lib `Merge` with the value so far and the member's tip as sides and its base as the base, resolved as jj-lib resolves a file conflict, the trivial merge and then the line merge of the contents (`jj_lib::tree_merge::resolve_file_values`), so it reads the line merge that `git merge-file` reads, and a step that leaves a conflict ends its order. The orders are those in which each member comes after every other such member that is an ancestor of it (`jj::built_on_masks`), and members with no such relation in any order, enumerated depth-first and memoised on each state, the members applied and the value after them, so no state is explored twice (`jj::OrderWalk`); each state keeps, for each final value that it reaches, the count of its clean complete orders and the smallest of them by member name, so the counts stay exact, and its ends do not depend on where the walk started, so one memo serves every start. knives orders at most `jj::MAX_ORDERED_MEMBERS` (8) members that change one file, at most 8! = 40,320 orders before the states repeat. Where the clean orders give one value, the file is carried where the subject holds that value and each line of the fix, else lacked (`ReferenceHold::Lacked`, which `--allow-drop` states). Every carry, the cut-only proof's below included, is held to the fix's own lines (`jj::Repo::fix_line_hold`): the fix's change is read as a member's own change is (`own_lines`, `MemberLines::read_path`), from each value of the adopt's baseline at the file that differs from the adopt's value to the adopt's value (`jj::fix_starts`: the baseline's value where it holds one; for a conflict, each side as jj materializes the file, its merged content outside the conflict regions with that side's text in each region, `jj::conflict_texts`, so a line that came in cleanly from one side is no line of the fix; for a side with no file, as in a modify/delete conflict, each base of the conflict that holds one, with that base's own executable bit, so a line that neither side changed is none either (where jj cancels every such base against a side that holds the same file, as where that side changed only the executable bit, each stored base that holds a file), and, where no base holds one, which only a conflict of more than two sides can give, no file; a side that holds a file takes the conflict's merged executable bit, or its own where that bit is in conflict), and a line of that change that the subject lacks, and that the reference did not already lack (`MemberLines::carry_forward`: the fix's lines as they stand in the reference), is lost, a path the reading cannot read aside (`own_lines::LostKind::unreadable`). Each lost line is charged to each member that changes the file whose own commits change it: the reading against the member's base holds the line and the reading against its tip lacks it (`own_lines::lacks_entry`). Where each lost line is charged, the file is lost (`ReferenceHold::Lost`, `jj::FixLineLoss`), as a line of another member that a member's own commits change is lost: `release::fix_findings` adds each charged member to `CompositionCheck::lost` with those lines (`release::LostLine::fix`, `release::LostFix`; `CompositionCheck::add_lost` names each member once), so `--allow-drop` does not state it, the refusal names the member (`release_cut::lost_member_reference`: `its own commits change lines of the fix by hand of <release>'s adopt <commit>`) and each line (`release_cut::lost_release_lines`: `(a line of the fix by hand of <release>'s adopt <commit>, lost in <release>)`), and `--allow-loss` records them (`release_cut::lost_event_text`: `(<member>: <n> line(s) of the fix by hand of <release>'s adopt <commit>, lost in <release>)`), which names the fix, so a stand-in reads that cut as one that went without it (`CompositionBaseline::stand_in`). Where a lost line is charged to no member, the file is lacked, which no reason records. So a member that removes or replaces a line of the fix is a loss that needs a reason, and a member that changes the line next to it, or that holds each line of the fix again, as one rebuilt on the other side of a conflict that the fix resolved, leaves the fix carried. The reference's file counts, not the adopt's own, as later writes may have changed the file beside the fix: a member that adds a line beside the fix's lines, those of a conflict resolved by hand included, leaves the fix carried. Where no order is clean from the reference's value, the established loss is read as the mirror of the carry rule (`jj::OrderWalk::fix_undone`), and only where exactly one member changes the file (the walk holds one change, `jj::OrderWalk::steps`): where two or more do, no start shows the fix undone, before any start is read, and the file stays undecided, with no waiver. For each value of the adopt's baseline at the file (`jj::ResolutionBaseline`, read only here: its value where it holds one, else each side of the conflict it holds, its added terms) that differs from the adopt's value there, the same search, with the same member, base, memo and bound, starts from that value. The fix is shown undone from such a start where both hold: the member's change applies cleanly onto it and gives the subject's exact value, so the subject is the baseline with that member's change and without the fix; and that change, read against that same start, does not touch the fix's lines (`own_lines::touches_change`, `own_lines::meet`, on the line diff `ContentDiff::by_line` that `own_lines` reads lines with, `own_lines::line_hunks`, each regular file read through the store by `jj::OrderWalk::file` only for a start whose step gives the subject's value): no hunk of the line diff from the start's file to the subject's file touches a hunk of the line diff from the start's file to the adopt's file, the fix's hunks. Each hunk is read as a half-open range `[a, b)` of the start's lines, an insertion as the empty range at its place; two hunks touch where their ranges overlap or meet at an end (`a1 <= b2 && a2 <= b1`), so an insertion at a place touches any hunk that starts or ends there, and two adjacent hunks touch, whether either inserts, removes or replaces lines, as where the fix inserts a line before one that the member replaces. Where the subject equals the start verbatim, the member's change touched nothing; otherwise, where any of the three is not a regular file (absent, a symlink, a submodule, a directory) or both the adopt and the subject change the executable bit from the start, the member's change touched the entry itself, so that start shows nothing. The fix's lines in the subject are then the baseline's own, reverted whole, and the file is lacked, the waivable refusal of any lacked fix, which `--allow-drop` naming the file states and records. A side equal to the adopt's value, as where a resolution kept one side verbatim, is never used, as it shows nothing. A member that touches the fix's lines leaves the file undecided, with no waiver: no reading of lines can tell, inside a line that a member changed too, whether the fix's part of it survived, as where a fix deletes a line a member deletes too, or a member changes another field of the line the fix changed, so a person settles it. The touch test reads the members' net change, the start's file against the subject's, and with two or more members their touches of the fix's lines can cancel in it, whether or not one is built on another: a lower member can change a fix's line and an upper one put it back, and two unrelated members on different bases can do the same, one order of them clean from the start, as where one changes the fix's line and another, built on an earlier write that already held that change, puts it back. So knives reads the established loss for one member only, and two or more members that change the file leave it undecided. Where no order is clean and the fix is not shown undone, where the clean orders give different values, or where more than 8 members change the file, the file is undecided (`jj::Undecided`: `NoCleanOrder` and `Bound` with the members' names, `Ambiguous` with each value, `absent` or `<kind> <mode> <id>`, its count of clean orders and the smallest of them, `jj::OrderResult`, `jj::order_results`), as a conflict in every order, or two clean results, shows only that knives cannot read the file, not that the fix is gone. A held file that the subject leaves conflicted where the newest write is not, as for a cut from a bookmark left at a conflicted write that a later adopt resolved, is never carried: it lacks the fix, and the cut is refused with the command that moves the release to the newest write, unless the order rule leaves it undecided. A record never leaves a conflict, as a conflicted REV is refused first. A fix the subject lacks is named by its adopt with each file it lacks (`CompositionCheck::dropped_fixes`, `release::LackedFix`). A fix the subject leaves undecided at a file is named by its adopt with each such file and why (`CompositionCheck::undecided_fixes`, `release::UndecidedFix`, `release::UndecidedFile`): it refuses the subject, exit `3`, nothing recorded, whatever `--allow-drop` names or `--allow-loss` gives (`release_cut::AllowDrop::names_every`), unless a decision record decides the file (above), with `<repo>: refusing to cut: this cut of <commit> leaves undecided the fix by hand of <release>'s adopt <commit>, in <n> file(s): <files>` and a line for each file (`release_cut::undecided_lines`, `release_cut::undecided_line`), each saying `--allow-drop does not settle this, since the release may hold that fix`, then how a decision record settles it (`release_cut::decision_remedy`, above); where nothing else refuses, the refusal's last line gives its outcome alone (`release_cut::closing_line`). One predicate decides whether the gate refuses (`CompositionCheck::refuses`). Each message names a member with the event that records it (`release_cut::HeldRecords`, which also carries the record the gate holds, set once in `CompositionGate::held`, and the commit the cut records where its subject is a commit, set by `release_cut::recorded_composition_check`; the words for each kind of event are `release_cut::HeldRecord`'s, which the refusal, the `--allow-drop` line, the inconclusive row and the cut event share): a cut names the previous cut first, as it always has, and a member only the newest write holds as `which <release>'s newest recorded write (an edit) holds`; a record names the newest write first, as `the newest release that the ledger records in the series`, and a member only the previous cut holds with that cut. A cut that records a commit (`release::CutSubject::Committed`: the publish remote's commit for a plain cut of a fixed release branch, REV for `--at REV`, never `CompositionGate::in_hand`, which takes the local release where it differs) names that commit wherever its refusal names the cut, as `this cut of <commit>` (`HeldRecords::this_cut`), so the refusal's first line names it; a candidate's refusal names `this cut`. Where the publish remote's commit of the newest write's release holds commits that the write lacks, the remedy records the commit the cut records as it is, each drop named, and its fix-forward, a merge onto the publish remote's commit, follows only where that commit is the publish remote's (`release_cut::PublishedPast::remedy`): after the record of an older REV, the later releases are recorded in order, and no merge onto REV is made. The newest write, where it is not held here, is named with its kind, its commit and its release, and each fix the subject lacks with its adopt's release, its commit and each file it lacks (`release_cut::fix_title`, `release_cut::fix_files`, which the messages and the cut event share). A refusal ends with its remedy (`refusal_remedy`; what each lacked fix asks for is `release_cut::fix_remedy`'s, the one place that reads a lacked fix's shape for its remedy, `release_cut::FixRemedy`): a record is built again carrying each fix, and after a fetch when this repository does not hold that write, carrying what it carries; where a subject lacks a file that has no reference here, no commit carries that file until this repository holds the write where the walk for its reference stopped, so the remedy first says to fetch that write, named by the remote and the branch or tag that has it now (`release_cut::unread_fetch`), a record before it is built again and a cut in place of the bare fetch below; a cut gets a member of the previous cut back with `include`, and for a member only the newest write holds, a write not held here, or a fix it lacks, it is told to fetch, then move that release to the write (`jj bookmark set`), because the release here is older than that write and an `include` on it would write a second write beside it. That first fetch is named only where origin or the publish remote has a branch or tag at that commit: an edit abandons the commit it replaced and a later write moves the ref that held it, so a fetch may bring nothing. `release_cut::fix_remedy` asks the fork's remotes (`release_cut::Remotes`: origin, and the publish remote where it is another remote, each read at most once per refusal, and only when a fix asks, with one `git ls-remote` of its branches and tags, `jj::remote_refs`) for a ref at a full commit id that starts with the ledger's, which may be short, as the audit compares a recorded commit (`release_cut::Advertised::at`, which names a peeled tag without its `^{}`). Where neither has the write where a lacked file's reference walk stopped, that file counts as one with no reference, so the adopt of the new content stays the way on. For a write not held here, both remedies go on (`release_cut::adopt_remedy`): where the fetch does not bring that commit, as when git refused the push of a write that `adopt` had recorded, `knives release adopt <release>`, its release one shell word, records the commit this repository holds as the release's newest write. For a fix that names its files, both remedies go on too (`release_cut::fix_adopt_remedy`): to keep the new content of its files, the newest write's release is edited by hand to hold it and adopted, so that adopt holds those files. A record is asked for a commit that carries a fix only where a commit can carry it (`release_cut::FixRemedy::commit_carries`), and only those fixes are counted in `that fix`, `those fixes` or `each fix`: where each file of a fix that the record lacks has no reference at all (`FixReference::Conflicted`) and is no file of the adopt's change, no commit carries that fix until an adopt gives those files a reference, so the record keeps the adopt of the new content and `--allow-drop` for it; a file of the adopt's change, carried by a commit that the change replays empty onto, keeps the commit step. `--allow-drop` naming each drop states the drops, and the event restates each event as what it is, `; previous cut <name> recorded <n> member(s)` or `; <release>'s newest recorded write (an edit) holds <n> member(s)`, a member only the other event held as `; dropped from <event>: …`, a newest write this repository does not hold as `; not held against <event> <commit>, which this repository does not hold`, each fix the subject went without as `; without the fix by hand of <release>'s adopt <commit>, in <n> file(s): <files>`, and the adopts this repository does not hold as `; not held against <n> adopt(s) this repository does not hold: …`. The gate reads that release from the ledger, never from the newest other ref: on a fork whose older refs sit on other lines, that ref is no release REV follows. The fixed scheme's path that records a published commit the ledger lacks runs the same two checks (`checked_committed_cut`) against the same baseline, and records only while the previous cut's event names another commit. No orphan gate, reap, signing or push of the release runs.
Once the audit, the composition gate and `--allow-drop` let a commit through, `checked_committed_cut` reads its parent block (below) against all of its parents, so each of its callers meets it: `record_hand_cut` for `cut NAME --at REV`, and the fixed scheme's record of the publish remote's commit, or of `--at`'s (`release_cut::fixed_record_at`). None of them writes a commit, so a false line is a finding, never a refusal: the cut names each false line on stderr and records the commit as it is, and the event and the exit stay as they are. A refused commit's block is never read. A parent with no line is not named.

A fixed branch can record a historical composition whose real parents are all
members, not a carrier, with `cut --at P2 --predecessor P1 --member M1 --member M2
--tree TREE2`. `release_cut::checked_historical` checks both publications, the
publish remote's hold of P2, P1's active recorded identity under that same name,
the exact parent set, the resolved Git tree and each member's history. At least
one member must be built on P1 (hold it in its history), or the record would
inherit nothing of P1, and P1 must be the newest applicable write in the history
of each member built on it. A member built below P1, whose history does not hold
P1 (as a member composed beside those stacked on the release is, built on a commit
of P1's history or of the trunk), inherits nothing of P1: every recorded write of
the name in its history must be one P1 holds, so P1 stays the newest write the
record inherits. Every such write is read (`Repo::in_history_of`), not only the
newest: writes neither of which holds the other keep the ledger's order, so the
newest one the member holds may be one P1 holds while an older one is not. It
resolves each active recorded write of the name to its full id first, newest
first in the branch's write order down to P1, and refuses with exit `3`, naming
the write, when the repository does not hold one: an unread write newer than P1
could be newer than P1 in a member's history. A write older than P1 in that order
need not be held: a member built on P1 finds its newest applicable write at or
before P1, and a member built below P1 is read against every write the repository
holds, since a write it does not hold is in the history of no commit it holds. So a
superseded edit that an older knives recorded without publishing it does not
refuse the record. An older write it does not hold that holds a fix by hand (an
adopt, `adopted_fix_replaces`, or a record of plain commits that lists fix files)
does: nothing here can read that fix, and a fix unread is unknown, never held. The
refusal names each such write and each file of its fix that `--allow-drop` does
not name: `--allow-drop <write>` names the whole fix, and `--allow-drop
<write>:<file>` one file of a fix whose event lists its files (`fix_files`); a
list read from the event's text alone (`AdoptedFixFiles::from_text`) is
ambiguous, so no value names one file of it. The record's event states each fix
it goes without (`HistoricalRecord::unread_drops`). No event's text accounts for
such a fix: a cut's text carries a free-text `--allow-loss` reason, so no clause
in it is evidence. Both recording passes use
`checked_committed_cut` and the ordinary composition gate. The record also checks
that the reading of each member built on P1 starts at P1
(`HistoricalRecord::require_predecessor_bases`). A member built below P1 is read
from the commit where its history meets P1's, the commit of P1's history it is
built on, where that is at or above its ordinary base, and from its ordinary base
otherwise: `release_pins::Pins::member_base` takes a tip that is, or succeeds, a
member of a Historical record whose predecessor the tip does not hold to that fork
point (`Pins::below_base`). The record computes the base every later reader takes
and refuses where its own audit read the member from another, so the record and
every later reader agree. It also refuses a member built below P1 whose history
meets P1's at no one commit, and one the trunk already holds, which
`members --verify` takes as a base, never a member. Only a recorded member built below its record's
predecessor takes this base: a successor of a member built on it that was
rewritten off it keeps the ordinary reading. A recorded member this repository
does not hold is passed over there, never read.
A failed retention-ref push appends no event.
Repeating a recorded composition keeps the ordinary no-duplicate refusal.

This record has ledger `Kind::Historical` and a `historical` table containing
the full predecessor and tree IDs. Its text retains `cut <name> as …`, with the
current actor and time. `parents` are the real Git parents. The predecessor is
not a parent or carrier label. Recorded-write readers, history ordering and
`ledger_as_of`, anchors, retention and confirmation recognize this kind.
Ordinary `plain_commits_carrier` and `withdrawn_write` remain Event-only.
`RecordedCut::lists` and `read_release_in_hand` retain kept members through
the explicit predecessor as well as ordinary carriers.
Later ordinary cut/edit/adopt/rebase records retain Event semantics. Their optional
`inherited_predecessor` stores the same history link without fabricating a Git
parent. Listing and release-in-hand readers consume it. Ordinary drafts never
become Historical merely because they retain that link.


`release_pins::Pins` is an explicit context for the audit, gate, edit counts,
advance's old tips, adopt's measure and adopt's superseded tips. It comes from
the reader's active recorded writes, not a global ledger read. Baseline readers
honor `read_against`, subject, series, withdrawals and the caller's existing
history horizon. Ledger-only readers use `recorded_write_events` for their name.
Pending first-record evidence joins the same context. Carriage stays unpinned.
The old repository derivation is `Repo::unpinned_member_base`, with no alias.

For an ordinary base b and tip T, eligibility requires `b <= P < T` by ancestry
and an `AtTip` or `Succeeds` relation to a real member parent through
`MemberSuccession`. Only eligible associations participate in precedence.
Exact associations precede succession associations. Equal predecessors count
once. Select the unique highest predecessor by ancestry or refuse incomparable
identities, independent of event order. No eligible pin leaves the complete
legacy reading unchanged. `HeldBase::Unread` stays unread. Every later
carry-forward, overlap and loss-point read uses the selected base unchanged.
The cut's line-loss diagnostics name the actual listing reference separately
from the release that lost the line.

The compatibility cost is permanent and fork-wide. Clients without Historical
support include the published v6.1.21 and v6.1.24 binaries.
Their release-recording commands must refuse even for another subject.
Each machine sharing the ledger must update knives.
This is not an all-machines-updated prerequisite or approval gate.
This is not a universal ref-write fence. An entry
already visible at the first pass stops recording before preparation or
publication. An entry arriving between passes can leave an already-pushed
retention ref, but no successful composition event or named-bookmark move.
Transport, maintenance and tracking retain their own semantics. Actual older
binary probes are required. Source reading is not a compatibility result.


`members --verify` reads a release against the release it replaced, never a later release. A member starts at its own base. A member built on a release starts at that release. A member stacked on another member keeps its own base. When a member built on it changed every lost line again (rewrote a line it added, or put back a line it removed), the result is unresolved. The output names those members and the lost lines. `--verify` and a cut then exit `1` without refusing the record. A line that only the release, or a member not built on it, changed stays missing. `--verify` also reads the release commit's parent block (below) against its parents and, where it reads a one-parent release's members from the merge below it (`release::composing_merge`), that merge's block against the merge's parents; no commit between the two is read (`release::false_parent_lines`). Each false line is a row, `` !! the message of <commit> holds `<line>`, which names none of its parents as `parent <full commit id> from <source>` `` (`release::false_parent_line_text`). Where the release commit holds one, a line says that `knives release adopt` writes its parent lines again where the release is unpublished and jj's default rule does not hold it immutable; where the merge below holds one, a line says that `adopt` writes only the release commit's lines, never the merge's (`release::false_parent_rows`). A false line exits `1` (`release_carries::members_exit`), and a problem still exits `3`. A parent with no line is no finding. The JSON report's `false_parent_lines` (`release::MembersReport::false_parent_lines`) lists each as `{commit, line}`; it is always present, and empty without `--verify`, which alone reads a block.

A release write refuses over an unrecorded release. The release in hand is unrecorded when its tree differs from the tree of its matched recorded write rebased onto the release's parents, carriers left out: the merge of those parents, plus the write, minus the merge of the write's own parents. So a jj rebase of the write, a fast-forward carrier copy and a metadata rewrite read as recorded, and a hand edit does not; a release equal to any recorded write of its name reads as recorded without that computation. While the release is unrecorded, `cut` refuses (exit `3`, nothing written) whatever its audit would say, and `include`, `drop`, `advance` and `rebase` refuse (exit `3`) before they write, each naming `knives release adopt <name>`. Without the refusal, one cut would carry an unmeasured hand edit forward under a new name, and the next audit would read it as a recorded write. Where the release is a published dated or series release (a tag or a `record: published` note) that the publish remote does not hold, the refusal prints the published remedy instead (`release::published_remedy_text`): the edit is redone under a new dated name and the old name is forgotten, never deleted; [the `using-knives` skill's release-adopt reference](../skills/using-knives/references/release-adopt.md#the-published-remedy) has the steps. knives refuses only where it can measure. A matched write this repository does not hold leaves the tree uncomputable, a release whose parents no recorded write matches has nothing to compute against, and a name the ledger records no write of has no write to compute from, so such a release is unchecked (`release::Unchecked`, `release::InHandWrite::NoRecord`): the write goes ahead, prints one line saying knives could not check the release in hand, why, that it did not fetch, and what records it, and ends its ledger event with `; unchecked: W absent`, `; unchecked: no match` or `; unchecked: no record`. A cut over such a release still runs its composition gate, which refuses while this repository does not hold the newest recorded write of the series (`CompositionCheck::absent_write`). A release that is a marked write, or a jj rebase or metadata rewrite of it, is unchecked too (`release::Unchecked::Inherited`), and each write over it carries the reason on, until `adopt`, whose event carries no mark, records it. The tree decides before the mark: where this repository holds the marked write, a release whose tree carries a change on top of it, such as a conflict resolved by hand, is unrecorded, and every write refuses it until `adopt` records it (`release::in_hand_write`). The audit notes the newest write of a name while its event carries the mark. A release whose every parent is a carrier has no member to compose, so every write refuses it whatever its recorded writes, with a remedy by state (`release::no_match_refusal`): the published remedy for a published dated or series release; where the publish remote holds the write the resolution sits on, the release made again on that write's members and the commit the push follows, with the resolution's tree, which rewrites nothing the publish remote holds (no remedy says `--ignore-immutable`); otherwise a squash of the resolution into the release commit; then `adopt`. A name with no recorded write at all is never refused, except by that all-carrier refusal, so a fork whose ledger predates knives is not blocked; each write over it is marked `; unchecked: no record`. Nothing measures such a release, and `adopt` has no write of it to replace, so a cut over it still writes, with its exit unchanged, and prints each divergence it carries as unmeasured (`release::CarriedFrom::Unledgered`): `the ledger records no write of the release in hand, so nothing measured its divergence from this member; check that divergence by hand`. Its event carries the mark, so `adopt` of the new name records it, and the cut after that carries the divergence forward as a recorded write's.

A fast-forward carrier is a parent that is an earlier write of the same release name, which a push adds when it rebases the release onto its published position to make the push a fast-forward. The ledger's cut and edit events of the name, the visible rewrites of one, the change ids those events name (a pushed copy keeps its write's change id), and the parents a recorded event of the name lists under the carrier label define the set (`release_model::EarlierWrites::carriers`). The publish remote's commit of the name is in it only where it is one of those; where the ledger records no write of the name at all, as for a fork whose ledger predates knives, so there is no order of writes to break; or where it is a commit made on top of the release, every parent of it one of those, such as a pushed resolution: that holds no member a cut could record, and the `adopt` of the release made again on it records it under the label. On a fixed branch, such a commit of one parent that a tag or a `record: published` note names (`EarlierWrites::published_on_top`) is a release of plain commits (below), which the cut records and every edit and `adopt` refuses until then. A released merge whose every parent is one of those stays a carrier, and `adopt` refuses it as a release whose members match no recorded write (`release::no_match_refusal`). A release published by hand that no event records, of a name the ledger records writes of, is not in it. Only `adopt`'s record of the fast-forward parent it took writes that label (`release_model::carrier_label`), never for a member of the write it replaces; the cut event of a release of plain commits lists the write it is on under it, and an `include` over that recorded release lists the release itself under it (below). Once the publish ref has moved past it, the label is the only record of a carrier that no event records as a write, such as a published resolution that the release was made again on. A recorded write is a release merge and a member is a feature branch, so the two never share a change id, and the test cannot take a member for a carrier. The plan and `members` label a carrier `<name> earlier write (carrier, not a member)` and do not count it as stacked. Every write that composes from a release's parents leaves the carriers out: it writes an in-between commit on the other parents with the release's own tree, duplicates that, and records the in-between commit abandoned, in the same transaction (`rebase`, whose jj CLI rebase cannot share one, does this in a write of its own first). So a resolution made over a carrier becomes the release's own change, and no working copy moves. Kept as a member, a carrier would pile up, one more with every push. After a write records its abandons, it also abandons, until none is left, each new visible head that nothing holds (a bookmark, a working copy, a tag, or a remote ref other than the name's own tracked ref on its publish remote) when that head is an earlier write of the name or a commit whose newer version is still visible, and names each one. So a carrier a write leaves out stays hidden behind its publish ref, and anything else the write exposes, such as a member with no bookmark, stays visible for the audit to report. While the written release carries conflicts, nothing is hidden.

A release of plain commits is a fixed branch's published commit (a tag or a `record: published` note of the branch names it), of one parent, whose history reaches a recorded write, its carrier, through commits that no event records: commits of one parent each, such as a change by hand pushed on a release, or commits with merges among them, such as changes by hand pushed on a merge, made outside knives, of the write and a side line (`release_cut::plain_release`). A published merge is the ordinary record's, which reads its parents as carriers and members. The carrier is the one earlier write (`EarlierWrites::known`: the writes this clone holds and the parents a recorded event labels a carrier) in the history of the commit's parent whose own history holds every other one (`release_cut::newest_of`), and the commits are those in the commit's history and not in the carrier's (`jj::Repo::commit_ids_between`). The plain cut of the publish remote's commit, `cut --at` and `cut --corrects` record it as one cut event at that commit whose only recorded parent is that write, under the carrier label, with no member parent; no merge among its commits is recorded as a release of its own. Its text says `plain commit(s) on <write>` where the commits are of one parent each, and `commits, merges among them, on <write>` where `jj::Repo::merge_commits_between` finds a merge among them (`PlainRelease::merges`); no reader parses either wording. `release_model::plain_commits_carrier` knows such an event by that shape, which no other cut event has, and every reader of it reads it by that one test: `release_model::cut_record` reads it as a cut whose members are those its evidence keeps, the write's recorded members (`; keeps <n> recorded member(s) it does not merge`), never one of the plain commits, and `EarlierWrites` keeps its commit, its carrier and those members for the release in hand at it (below); a drop is read from those members as from any record's members (below). Each withdrawal of `cut --corrects` reads those members, the ones its record keeps (`release_cut::kept_members`), as the members the commit merges (`release_cut::Withdrawal::drops`), as it reads a merge's member parents, so its line names only a member of the withdrawn write outside them that the commit does not carry. The change of those commits, the write's tree to the release's (`jj::resolution_changes` against `ResolutionBaseline::Written` of the write), what a side line merged among them brings in included, is the record's fix by hand: the event lists its files in `fix_files`, as an `adopt` event does, and `release_model::plain_commits_carrier` names the write that fix is measured against. Commits that change no file of the write in sum list no file (`plain commit(s) on <write>, which change no file of it`, or `commits, merges among them, on <write>, which change no file of it`): that record holds no fix, and is the record all the same. `release::adopted_fixes` reads each such event that lists a file beside each adopt's, measured against its carrier's own tree (`FixBaseline::Carrier`), so every later cut and record holds each of those files as it holds an `adopt`'s, and a composition that drops or reverts that change is refused for that file. Its audit reads no member and no drift, since that change is the fix; the gate holds it to the write's members, and a line of one it lacks is lost, recorded only with `--allow-loss`. Two refusals keep releases recorded in the order of their history (exit `3`, nothing written). Where the history of the commit's parent holds earlier writes none of which holds every other, as where a merge joins two writes made apart, no one write is the carrier, and the refusal names the writes that no other one holds. Where one of the commits other than the release is a release of the branch published and never recorded, a `record: published` note of the branch naming it, or a tag naming it while its history holds an earlier write of the branch (a tag on a commit that holds none, such as an upstream release that a member or a side line brings in, names no release of the branch), the refusal names each such commit and the `knives release cut --at` of the oldest, which records it first. The same commits that nothing publishes are no release: one commit on the write is a carrier commit made on top of the release, `adopt`'s to record, and more are refused by `refuse_unknown_release_parents`. Once recorded, the release in hand at that commit reads, for an edit, the plan and `rebase`, through `release_model::read_release_in_hand`: its members are those its record keeps, the carrier's recorded members, which it holds through its history, with no carrier, and the commit itself kept with its carrier (`ReleaseReading::kept`, `RecordedPlainRelease`). An edit that changes none of those members, an `include`, composes on it, first among the new parents (`release_edit::edit_parents`), under the carrier label in the message and the event (`release_edit::record_edit_event`), with the release's own change measured against its own parent, which the new parents hold through it: the write descends from the publish remote's commit, holds every plain commit's change, and needs no fast-forward, and the next cut of it once pushed records the release as its carrier. An edit that drops or advances one of them, and `rebase`, compose them afresh with that change, as an edit over any write does, and keep the plain commits' change as an edit keeps an `adopt`'s fix by hand: the release is measured against the merge of those members (`ReleaseReading::measured`, `jj::Measured::Against`), so `jj::duplicated_from` first writes it again on them with its own tree and the duplicate onto the new parents holds the plain commits' change over the carrier, the files the record lists, with whatever the carrier resolved over its members. No plain commit is a parent or a member of the write, which does not descend from the release, so its push takes the fast-forward recipe, and the next cut names the release its carrier. `rebase` composes so in its write before the move (`release_rebase::shed_stale_bases`), and classifies the record's members in place of the release's parents (`classify_rebase_parents`); the landed drop after it, and one where the release already holds the target, read those members and measure the release so too (`drop_landed_members_in`). A bare `advance` moves each of them whose branch moved past the commit the release keeps, so it never says every member is at its tip while one is not. A branch built on the plain commits descends from the carrier (`ReleaseInHand::on_plain_commits`): it is stacked on the release (`ReleaseInHand::stacked_under`), so `include` and `advance` refuse it and a bare `advance` passes over it, and `drop` reads no member's later state in it. No plain commit under the release is read as a member, a dropped or advanced parent, a stale parent or a landing; the plan lists the release alone, under the carrier label (`Plan::read_parents`).

A release that merges one member onto its carrier, recorded by a plain cut, holds the carrier's recorded members through that carrier, and its record keeps them (`; keeps <n> recorded member(s) it does not merge`). `release_model::read_release_in_hand` is the one function that gives the members of the release in hand: its member parents, then each member its record keeps (from the scoped `recorded_write_events` and `recorded_write_members`, or for the record of a release of plain commits the members it keeps, its carrier's recorded members; `ReleaseReading::unmerged`) that a carrier of the release holds in its history (for the record of a release of plain commits, its carrier), that the release's base does not hold (`release_model::holds_kept_member`), and that no member parent stands for as a rewrite (`jj::Repo::standing_rewrites_of`). The release's base is the trunk commit its members are read from, its shared base with the upstream trunk tip or else that tip (`release::members_base`), the one base that the composition gate's `reaches_any` reads (`release::CompositionDelta::base`), and every reader of the members passes that base, never a list of trunk positions: `include`, `drop`, `advance` and the bare `advance` (`ReleaseInHand::read`), an edit's parents and loss check, `rebase` and its landed drop, the plan (`Plan::read_parents`), the cut gate and the drop rule (`release_cut::run_release`). A kept member that the base holds has landed and is no member; one that upstream merged after the base stays a member until a rebase moves the base past it, as a member parent does; and one that a member parent rewrites is read as that parent; a kept member this clone does not hold is left out, but for a record of plain commits, which keeps it. A release that no active `recorded_write_events` entry records at that commit, such as one published by hand as a merge of one member onto its carrier, has no record: its candidates are the members that each of its carriers' writes lists (`RecordedCut::lists`) and that are not still removed, the newest recorded write being that carrier's or listing it too (`release_model::listed_by_carriers`), and each counts by the same tests, no member parent and never merged as one. Every reader of the release in hand reads that one list. In `src/release_edit.rs` it is `ReleaseInHand::parents`: `include`, `drop` and `advance` find a kept member as a member, a bare `advance` names one whose branch moved, and every verb's stacked-history context measures a branch against every member. `rebase` classifies every member (`classify_rebase_parents`), writes the release on them before the move (`shed_stale_bases`), so the kept ones move with the member parents, and drops a landed one (`drop_landed_members_in`). The plan lists them among the members and measures a local branch against them, for a record of plain commits too (`Plan::read_parents`). Every edit over such a release, of whatever verb, composes every member afresh, the kept ones among its parents, measured against them (`release_edit::edit_parents`, `ReleaseReading::measured`, `jj::Measured::Against`), so the write keeps what the release resolved over its members, and its loss check reads a kept member's lines as any member's (`release_edit::edit_losses`). The write does not descend from the release, so its push takes the fast-forward recipe. A release whose record keeps no member beyond its parents, and one that no event records whose carriers list none, reads as its member parents alone (`release_model::read_release`), and so does every reader that matches a recorded write or measures a composition by the release's own parents (`release::in_hand_write`, `release::fix_baseline`, `release_cut::hand_cut_composition`).

On a fixed release branch whose ledger records a write, `include`, `drop`, `advance`, `rebase` and `adopt` refuse (exit `3`, nothing written) while the publish remote's commit of the branch is no earlier write: a release published without knives that no event records, a release of plain commits included (`release::unrecorded_published_refusal`, called from `refuse_edit_in_hand` and `adopt`). The refusal names that commit and `knives release cut --at <commit>`, the cut that would record it first, where `release::unrecorded_releases_below` finds no commit that no event records below it on an earlier write, or reads it as one the cut records on its own: a release of plain commits with no unrecorded release among them (`release::plain_reading`), or a commit with an earlier write among its parents and no candidate that a tag or a note names. That cut applies its own gates and can refuse the commit, as `refuse_unknown_release_parents` does where its parents hold an earlier write and none of them is one. Otherwise the refusal lists those commits as candidates, oldest first, and names the newest earlier write in the commit's history by ancestry (`jj::Repo::newest_in_history_of`; of several made apart, the first in `EarlierWrites::known` order); `refuse_unknown_release_parents` prints the same list where two or more stand below. A commit's place in the history cannot tell a release from a member, and a member can carry a tag, so the list can stand where `knives release cut --at <commit>` would record the commit as it is; the operator checks each and records only the releases, oldest first. Without it, a write over such a release would leave it out of the parent set it records: the fast-forward recipe makes the release a parent of the next write, and `adopt` records it under the carrier label, never as a release, so the ledger would never hold its composition and the branch's writes would no longer read in the order of their history. A released merge whose every parent is a recorded write is no such release: it is an earlier write (above), as `adopt` reads it. A name the ledger records no write of is not refused (above), and a dated or series release takes a new name at every cut, so the refusal is the fixed branch's alone. A plain `cut` takes no such refusal: it is what records the publish remote's commit.

The composition gate reads a drop from the members of the release being checked and from the write that left the member out. A recorded member that the subject lacks a line of is a drop where the previous cut or the newest recorded write lists it, by the rule of the members of the release in hand (`RecordedCut::lists`: a member parent of that write, or a member that its record keeps through its carrier without merging it, which one of its carriers holds and the release's base does not, which for the record of a release of plain commits is a recorded member of its carrier; one that a member parent of it rewrites is listed as that parent), no member of the release being checked is it, stands for it as a rewrite (`jj::Repo::standing_rewrites_of`) or holds it in its history, such as a branch built on it, and the write that left it out is an edit that composes the release afresh (`release::ledger_drop`, which reads those histories in this clone). Those members are `release::CompositionDelta::members`, read by `release_model::read_release_in_hand` at the release's base, never by a rule of the drop's own: the member parents of the composition in hand and the members its record keeps through its carrier, or, for the published commit or the `--at` REV that no event records yet, the members its carriers list; for a release of plain commits that the cut records, the members of its carrier, the recorded write the plain commits are on (`release_cut::plain_release`), never a plain commit; and a candidate's own member parents with those the record of the composition in hand keeps (`release_cut::run_release`). The write that left the member out is selected once, for the decision and for every message that names it (`CompositionBaseline::left_out`, `release_model::LeftOut`): the first write after the newest that lists the member (`RecordedCut::lists`, read at that base), in the series' one order of writes and from every write whatever `read_against` keeps, that has no member parent that holds the member in its Git history. Its member parents are read from its own event (`RecordedCut::member_parents`), so a parent that the event records with no carrier label is one, though it is an earlier write, as an older knives recorded the write an `include` composed on. Whether that write composes the release afresh is read from its event too (`CompositionBaseline::composes_afresh`, `release_model::composes_afresh`): an edit whose delta begins `included `, `dropped `, `advanced ` or `rebased `. Where no write left the member out, or a cut or an `adopt` did, it is no drop: it is read line by line, and on a fixed branch each line it lacks is a loss that only `--allow-loss` records. A member that only some other earlier write listed is not asked about, so a drop, an `include` of a branch built on the member, and a drop of that branch leave a drop. The one exception is a member listed only by an absent intermediate write that a later published write of its name supersedes (`CompositionBaseline::superseded_obligations`): it stays an obligation that this rule never reads as a drop, so its lines and the ordinary loss and drop rules decide it. A carrier is no member of the release being checked: its history neither ends a drop that an edit made nor proves that the member is carried. Where this clone does not hold a member parent of a later write whose history the answer needs, as no member parent of that write that it holds holds the member, and that parent is no absent native cut that a later published write of its name supersedes and whose explicit recorded parents answer it (`CompositionBaseline::left_out_with_evidence`), nothing proves the drop (`LeftOut::Unknown`, `CompositionCheck::unproven`, `UnprovenDrop`): the gate refuses, names that write as the one whose member parent is to be fetched, never as one that left the member out, names the fetch of that commit, and `--allow-drop` does not waive it (`release_cut::unproven_lines`, `release_cut::unread_fetch_remedy`). The gate keeps its own answers for the other commits it needs: a member read against a listing write the clone lacks, where neither a stand-in nor a later published write of its name resolves it (`release::member_reference`), is refused, naming its fetch, and `--allow-drop` does not waive it (`CompositionCheck::unread`); a newest recorded write the clone lacks is refused unless `--allow-drop` names its commit (`CompositionCheck::absent_write`). Such a drop is not read against a write that lists it, `--allow-drop` states it in every clone, whether or not the clone holds the writes that listed and removed the member, and on a fixed branch it stays a drop though a carrier's history holds it, as after the fast-forward recipe (`CompositionCheck::removed`, `release_cut::sort_out_losses`; `release_cut::kept_members` keeps no such member in the event). A member that a member of the release being checked is, stands for or holds is no drop: it is read against the newest write that lists it, and on a fixed branch a line it lost is a loss, recorded only with `--allow-loss`; so is a line lost of a member dropped and then included again, by its own commit or through a branch built on it, or a rewrite of one, that stays a member of the release being checked: a member brought back is read again line by line against the newest write that lists it (`release::member_reference`), which carries forward a line that write already lacked. A member of the release being checked that the trunk tip reaches and its base does not is read as any member is, never dropped for the trunk's reach (`release::uncarried_recorded_members`). The drop rule is asked before that reading (`release::read_lacking_member`): a drop is read from the members of the release being checked and from the writes' events, never from the subject's lines. The record of a release the ledger missed (`cut --at`, `release_cut::missed_release`), one that a newer recorded write descends from or whose own record is the newest recorded write, an edit or an `adopt`, which is no cut event, reads each member against the writes in its own history alone (`CompositionBaseline::read_against_history_of`), and the drop from that release's own members and from every write recorded before it, against the ledger as it stood after the write that release follows, the newest recorded write in its history before it, never its own edit or `adopt` (`release_model::ledger_as_of`): a drop made before the fast-forward recipe stays a drop at the record of a missed release published on the recipe's `adopt`, a line that the recipe's `adopt` lost is charged at the record of that `adopt`'s release, and a removal recorded after that release does not change its record. Whether a cut's candidate merges a member is read from the candidate's own parents, never from a carrier of the composition in hand that it leaves out (`release_cut::subject_history`).

Losses are sorted out the same way on every scheme. A dated or series cut gives the gate its composition in hand too (`CompositionGate::in_hand`, the release in hand's name for the `record: published` notes that `release_cut::LossPass` reads), so a recorded member that a member of the cut holds in its history and that lacks lines against its reference is lost, not dropped (`release_cut::sort_out_losses`): refused naming each line, recorded with `--allow-loss`, never stated with `--allow-drop`. Such a member is no member parent of the cut, so the event keeps it in `Entry::loss_references` (`release_model::superseded_tips`), never in its evidence; a fixed release branch's cut keeps it in its evidence. The listing-write rule takes the write as one that lists the tip, so the tip's lines are read against that write (`release::read_against_reference`). `CompositionBaseline::members`, the drop rule (`RecordedCut::lists`, `CompositionBaseline::left_out`), the members kept through a carrier and every edit read evidence and parents only, so the tip is no member; an older knives ignores the field and charges those lines again, never fewer. `advance` adds one pass beside R11's count (`release_edit::replaced_tip_losses`): for each member whose old tip it replaces with a tip built on it, it reads the old tip's own lines from its base against the candidate (`jj::EditCandidate::member_lines`), carried forward against the old tip's reference by that same reading; each line left is lost as R11's are, refused without `--allow-loss` and recorded with it. The event keeps every old tip this pass reads as a loss reference, whether or not it records a lost line. A path left conflicted charges nothing in that pass; the adopt reads it as above. A tip the pass does not read, as under `advance --from` with a new tip that does not hold it, gets no reference. Where this repository does not hold the tip's reference, and neither a stand-in nor a later published write of its name resolves it (`release::member_reference`), the advance writes nothing and names the write and its fetch, whatever `--allow-loss` gives.

The record of a release cut outside knives (`cut NAME --at REV` of a dated or series release, `release_cut::record_hand_cut`) sorts out its recorded members' losses the same way, with NAME and REV as the gate's `in_hand`, so a loss is read in REV's history, and keeps each such member as a loss reference (`release_cut::hand_cut_loss_references`). A member parent of REV that lacks its own lines is still refused, to be made again: only a fixed branch's record turns such a parent into a loss (`release_cut::lost_parents`, run where `CompositionGate::record` is `None`).

Every gate's check of whether a release carries a member reads the member by its own lines
(`own_lines`, through `jj::Repo::member_lines`, or `jj::Candidate::member_lines` for a cut's
candidate): `members --verify`, the audits of a knives cut and of `cut NAME --at`
(`release::audit_cut`), and the composition gate (`release::uncarried_recorded_members`).
`--carries` and `--census` read a tip that a release reaches the same way (below). A release
merge names its members as parents, so
every member is an ancestor whatever the merge's tree holds, and only the content shows whether a
hand resolution kept a member's change. The member's own change is the diff from its fork point
with the upstream trunk (`Repo::fork_point`) to its tip, read with no rename detection. So the
trunk's commits after that fork point are never charged to
the member, and members that fork at different trunk commits are each measured from their own fork
point. A revision that the trunk contains is its own fork point (`Repo::change_base` reads only
that the trunk contains it). `Repo::release_base` asks first whether the release reaches such a
revision: then the release carries it by ancestry, and nothing more is read. Otherwise
`Repo::taken_in` reads how the trunk took it in: `roots(first_ancestors(trunk) & revision::)`,
one revset, is the oldest of the trunk's first-parent commits that contain it. Where that commit
is a merge, the base is the
revision's fork point with that merge's first parent (`TakenIn::Merged`). Where it is the
revision itself, as after a fast-forward or a direct push (`TakenIn::OnTrunkLine`), the base
is the newest commit of the revision's first-parent line, other than the root commit, that one of
the release's parents holds (`Repo::line_base`; for a cut, its candidate's parents). The composition gate
keeps its guard: a recorded member that the trunk contains, that the subject does not reach and
that is no member of the release being checked is dropped with no reading; a member of that
release that the trunk took in after its base is read from these bases. R11's check and adopt's
measure read a member that the trunk contains
from the same bases, though the release holds it as a parent (`release_edit::HeldBase`). On the
first-parent line its holders are the release's other parents that do not contain its tip. The
output names the base it read the member from, or says that it read no line of the member where
no other parent gives a base. The rule follows each line of that change from the tip to the
release, as `git blame --reverse` follows a line forward, instead of replaying the change as one
commit. The member's hunks are the line diff of its base and the tip, and the survival diff is the line
diff of the tip and the release (jj-lib's `ContentDiff::by_line`). The release carries the member
when it holds each non-blank line that the member added, and does not hold again, at the hunk's
place, all the non-blank lines of a hunk that the member removed, nor any removed line that holds
a letter or a digit (a line of punctuation alone counts only with its whole hunk: another change's
new code at that place ends in such lines too). A line that the survival diff replaces is followed
by its words (`own_lines::words`, with `own_lines::difflib`, a port of
Python's `difflib.SequenceMatcher`). It is held when the release's replaced range holds at least
one of its words and every word that the member's change added to it, and does not hold again, at
that line, all the words that the change removed from it. A line that the member changed only in
whitespace is held only where the line diff keeps it byte for byte. A range of more than 30000
words on either side (`own_lines::WORD_LIMIT`) is not followed by words: its lines count as lost,
and the reading names the range. The word step builds a range's word diff before it asks for a
line's pair, so the pairing of a member hunk's removed and added lines (`words::pair_hunk`) runs
once per hunk, and only for a hunk where the word step follows a range. It pairs no line of more
than 30000 words, so its matcher never compares a line longer than the word step's bound. A
release log follows its own clause (under "Expect real
conflicts" below). A path that is not text (a NUL byte in its first 8000 bytes, a symlink or a
submodule) is carried where the release holds the tip's value there, a deletion where the release
holds nothing there, an added text file with no non-blank line where the release holds a file
there, and the executable bit of a file that the member adds, or whose bit it changes, where the
release's file has the tip's bit. A text file of the member's that the release holds as a file that
is not text is lost whole (`a text file`): its bytes are no reading of the member's lines. A file
that the member adds is its change whole: where the release holds another version of it, blank
lines aside, and the reading lost nothing of it, the path cannot be read
(`LostKind::AddedFileChanged`), as a conflict cannot. The member's change from the trunk holds
such a file whole, so it cannot show a line that the member's own history removed (a member stacked
on a branch that adds the file, or one that merged such a branch in); rather than walk that
history, the rule leaves the file to a person, and an innocent edit of it by another change, or a
hand resolution of it, needs that look too. A cut's audit carries such an entry forward where the
release before it held the same change (`release::audit_cut`), as it carries a lost line, so a
resolution does not fail its own re-cut forever. Spec R11's placement reads the same rule. An edit
of another
change next to the member's lines, in the same merge hunk or on the same line, that keeps the
member's own words makes no member read missing, unless it puts back what the member removed. A
path where the release, or the member's tip, holds an unresolved conflict cannot be read. There
the member reads inconclusive (`own_lines::Reading::Inconclusive`), where it lacks nothing else
(in a cut's audit, nothing else that the release in hand does not lack too), and missing where it
also lacks a line elsewhere. A conflict in any other path changes nothing. Each command names in
its text each line that a member lacks, with its path, and each line that the release holds only
by its words, with the release's lines that hold them (`release::lost_lines` and
`release::held_by_words_lines`). `members --verify` also names them in its JSON report
(`own_lines::MemberLines`). A line held only by its words does not make the member read missing.

`knives release members --carries REVISION` is the content answer rather than an ancestry guess.
With no REF it compares the revision with every live release and the upstream trunk, reporting an
exact, rewritten, rebased, merged-then-edited, conflicted, or not-carried verdict with the commit
that is its evidence; `knives release members REF --carries REVISION` retains the explicit
single-target query. It also answers when no release exists, against the upstream trunk alone,
rather than refusing; that is the only target needed to decide whether unreleased work would be
orphaned. A revision is safe only when a live release or the trunk carries its content; a
superseded release is consulted only after those targets miss and does not make the result safe.
A tip that a release reaches is read by its own lines, as `members --verify` reads a member,
through the same reader (`carriage::holds_own_lines`, over `jj::Repo::member_lines`): two commands
of one tool read one fact one way, and no second check decides whether a line is held. An
ancestor tip of the upstream trunk, which knives does not compose, is carried-exact. An ancestor
tip of a release is carried-exact when the release holds every line of its change from its base
by the rule above (`Repo::release_base`, `own_lines::MemberLines::holds_every_line`): no line that
the change added is lost, no line that it removed is put back, no line is held only by its words,
and no path of the change holds an unresolved conflict, in the release or at the tip. It is
merged-then-edited otherwise: the answer exits 3 for a person to judge, and lists newest first the
release's commits the tip does not reach that changed a file of its change, each read against the
automatic merge of its parents (`Repo::edited_since`). The commands differ in two places, where
`--verify` reports and passes and `--carries` leaves the judgment to a person. A line that another
change edited, which the release holds only by its words, is a changed line: `--verify` reads the
member carried (exit 0) and names the line, and `--carries` reads merged-then-edited. A path of
the change that holds an unresolved conflict, in the release or at the tip, is inconclusive in
`--verify`, which exits 0 where the member lacks nothing else, and merged-then-edited in
`--carries`. A conflict in another path is no conflict of the change, and neither command sees it.
Lines that other changes added or edited next to the tip's own are no line of the tip's. A replay
of the tip's change onto the release conflicts there though nothing of the tip is missing (a
member's deletion beside another member's rewrite of the line before it, or several members'
entries at one place that a resolution kept side by side), so a replay decides no tip that the
release reaches. What the own-lines rule does not read it does not read for either command, so
both read as carried: blank lines that the release dropped; a removed hunk that the release
writes back edited; and lines of punctuation alone of a removed hunk that the release puts back
while other lines of the hunk stay removed (`own_lines` reads such a line as lost only with its
whole hunk). A `knives depends` record of the branch it was built on is named in a note and never
decides the verdict. A tip the target does not reach is replayed onto it, from their common
ancestor against the trunk (`Repo::tree_replay_outcome`) and from its base against a release
(`Repo::base_replay_outcome`): an empty replay is carried-rewritten, and otherwise a standing
rewrite that the target reaches makes it carried-rebased, where, against a release, the release
holds every line of the rewrite's own change from its own base too, by the same reading, else
conflicted or not-carried. In the census a merged-then-edited row is no orphan and does not change
the exit.

`knives release members --census` turns that same check into a census. Its primary matrix contains
every maintained branch against the live releases and upstream trunk. Superseded releases are
checked only when that matrix is complete and every answered verdict is not-carried; an unanswered
row stays unanswered. Anonymous heads belong to `knives audit`'s orphan-commit detector.

The `orphans` list may contain qualified unknown entries: a branch's content is not carried
anywhere, but its unanswered pull state makes it a deletion-unsafe candidate. The row's `orphan`
field is three-state: `true` is a deletion-safe proven orphan, `false` is not an orphan, and
`null` means carriage or pull state is unanswered. Consumers must handle `null` as incomplete.

`knives release members [REF]` reads the release's direct parent list, which is the membership
source of truth, and names every bookmark still holding a parent plus branch tips that advanced
beyond one. `--verify` reads each member's own lines in the release by the rule above
(`release::gather_members`, `release::audit_cut`), with no previous release and no drift check.
Each member has one row: `<member>: carried (replay empty)`, `<member>: content check inconclusive
(…)`, or `!! <member>: the cut tree is missing or diverges from the member's content`, with the
lines that it lacks below the row. The JSON's `audit` names the missing members in `missing` and
the inconclusive ones in `inconclusive`. A member in neither list is carried. `carried`, which
names the members a cut carries forward, stays empty here. `audit.members` holds each member's
reading (`release::CutAudit::members`). A missing member is a finding. Parent counts come from the
repository's parent list, not text that happens to look like a parent declaration.

After the orphan gate and before the content audit, a cut is refused (exit `3`) when it has the same tree and the same parents as the previous cut on the publish remote: the candidate is built by duplicating the in-hand previous release onto the same parents, so its tree and parents always match the local previous release, and the published copy is the one consumers can pin. Two exceptions: a dated previous release every consumer pin freezes, and a published dated previous release — a tag names its local or published commit, or a `record: published …` note on the release names one in its evidence (`release::published_release`; other `record:` rows do not count). The edit verbs refuse both and send the operator to a new dated cut, so a verbatim cut under a name that sorts after it is allowed (exit `0`) and says why — that name is the composition the edits then apply to. The exception is judged from the same pin scan the plan printed, against the release the candidate is compared with; a fixed release branch (no other name to take) stays refused, and a fixed branch is never published in this sense, since it moves forward by design. Ahead of both comparisons, a dated name that does not sort after the newest release — by the same order the reap keeps the newest name by (`ReleaseScheme::cut_key`: the date, then the rest of the name in version order, then that rest as bytes) — is refused (exit `3`) before a candidate is built: the reap that follows every dated cut keeps only the newest name, so the cut would be created and taken straight back in the same command, reported as success. A name the series owns but that order cannot read, such as `release/9.2/foo`, has no key: `cut_name` refuses it as a usage error (exit `2`) with the grammar, it is never the newest release, and the reap never takes it. A member rewritten with the same content is a different parent, so a cut of it is a new composition and lands; a previous cut not yet pushed is not compared.

Every mutating verb applies as **one jj operation**, written through jj-lib in a single transaction and described in the operation log as knives' own act (`knives: release/X: included feat/y`, `knives: cut release/X`, `knives: reap …`) rather than as a trail of raw `jj` invocations. Failure before the commit writes nothing, so a half-applied edit is unconstructible. A cut audits a **candidate** built in a scratch transaction that is never committed: a failed audit evaporates without a trace, and a passing one rebuilds the spec, verifies the published tree is identical to the audited one, and creates-and-names the release in one operation. Git refs are exported in the same step, so `git` and `gh` in a colocated checkout see the result immediately. Rewrites honor jj's stock `immutable_heads()` (trunk, tags, untracked remote bookmarks) — the reap flow depends on that refusal. Identity for written commits resolves the way the jj CLI resolves it — the same system, user, repo and workspace files and `JJ_USER`/`JJ_EMAIL`, with `[[--scope]]` conditions judged by jj-lib's own resolver — and so does the `signing` table (`behavior`, `backend`, `key`, `backends.*`) for every commit knives publishes — a committed transaction, and the merge of divergent operations any load may make: an unsigned cut under a signing policy shows Unverified, and re-signing it by hand changes its id. Scratch transactions (the landed probes, a cut's candidate) sign nothing, since nothing they write is published. Every other behavioral setting stays at jj's defaults. Only `jj git fetch` and the composition rebase (`release rebase`, defined as `jj rebase -b <release> -d <target>`) remain subprocess calls, deliberately (#18).

- **Support both dated and fixed release schemes.**
  - **Dated scheme (default):** `knives release` inspects consumer pins to decide whether a release is pinned. Pinned releases require a new dated suffix (`release/YYYY-MM-DD`); unpinned releases repair in place. `knives release cut NAME` executes the cut, and `knives release cut NAME --at REV` records one cut outside knives. Under the fixed scheme, `knives release cut --at REV` records REV, a commit the publish remote's commit of the branch is or holds, as its own cut records a published composition the ledger lacks.
  - **Fixed scheme (`release_branch` set):** `knives release` takes no name argument and advances the fixed branch in place via a sideways bookmark move (`jj::set_bookmark_anywhere`). Publishing remains manual. A cut does not descend from the published position, so a publish remote that takes only fast-forward moves gets the release rebased onto its parents and the published position, its tree put back, then `knives release adopt` after that last rewrite, then a plain `git push <remote> <commit>:refs/heads/<name>`, never `jj git push`, which moves the remote branch sideways whenever it is still where jj last fetched it. The release then carries the published position as a carrier, which a cut's candidate leaves out, so the candidate never matches the published commit, and `adopt` is what records it; a later plain `cut` while the composition in hand is that commit records it as the branch's cut and makes no commit. A published position that no event records is no carrier: the edit verbs, `rebase` and `adopt` refuse while the publish remote holds one, and name the `knives release cut --at <commit>` that would record it first, which the cut can still refuse, or, where more commits that no event records stand below it, list them as candidates to check and record oldest first. The cut carries the *local* composition in hand under this scheme as under the dated one (`release::previous_release_for_cut`), unpushed edits included; reading the publish remote instead once made a fixed cut duplicate the stale published position and silently revert them. The published position is read separately from the publish remote-tracking reference (`{fixed}@release` or `{fixed}@origin`) and reported alongside (`release::previous_position`). Fixed release selection considers only the local fixed branch and its publish-remote counterpart.
- Build from explicit commit IDs and verify the parent count before pushing.
- Expect real conflicts. knives writes one resolution itself, at every release write (the cut and its publish rebuild, `include`, `drop`, `advance`, `rebase`): a `CHANGELOG.md` or `RELEASE_NOTES.md`, in any directory, whose conflict is only each side inserting its own block at the same place (`changelog_union`). The blocks the release already had go below the ones the write brings in: the union writes the earlier release's block last where that release inserted its own text there, and the other sides' blocks before it: those a parent of the release holds in the order of those parents, whatever order jj built the conflict in (the sjawhar/jj fork from 0.46.0, the jj-lib knives builds with and the `jj` binary alike, merges three or more commits in the order of their commit ids; `jj::sides_in_parent_order`), and any other side where jj's term order put it, as in a fresh composition with no earlier release or where `Merge::simplify` cancelled the earlier release's term. It names each file with the first line of each block it wrote. Most places it writes each block whole, byte for byte, as knives 4.0.1 did. It joins lists only at the one shape a reader is sure of (`changelog_union::joined_blocks`): in a file with one `## [Unreleased]` heading line outside code fences, the place is inside that section (no other `#` or `##` heading or setext underline follows that line above the place, and no code fence is open there), and every block written there is plain `### ` lists (`changelog_union::plain_lists`: blank lines, then `### ` headings, each over blank lines, list items and continuation lines that start with whitespace; no other heading, no code fence, no setext underline, no prose, and a final newline). The union counts that heading line in the whole file it writes: where it joined at a place and the file holds a second one below, it writes the union again with every block whole, so a joined entry always stands in a file's one `[Unreleased]` section, where the content checks hold it. There each `### ` heading, such as `### Fixed`, has one target, its first list in the last block that has it, and each earlier block's list under that heading joins it: its entries go above the target's own, in the union's order of sides. Entry lines are kept byte for byte. A joined list's heading and its blank lines are written once; where the target has no entries of its own, its blank lines are written below the joined entries too, so a blank line still parts them from the next heading. A block keeps the blank lines before its first list, and a block left with blank lines only is neither written nor named. One block can be the target under one heading and lose its list under another; a heading is the same heading only where its text is the same, so one that differs by case or by a trailing space keeps its own list. Where the place is not plain lists in a file's one `[Unreleased]` section, each block is written whole, and the write prints one line for the file that names each `### ` heading that two of the blocks there leave in one section (``CHANGELOG.md: left `### Fixed` twice: knives joins only …; join them by hand``); a heading that one block holds more than once stays as that block wrote it, and that line does not name it. The content checks read a release log as knives writes it (`own_lines`, with `changelog_union::unreleased_lines`). A non-blank line that a member added to a release log is held wherever the line diff puts it, when the release's file has exactly one `## [Unreleased]` heading line and that section holds the same line, trailing whitespace aside. The section runs from that heading line to the next `#` or `##` heading or setext underline outside a code fence, as the union reads it (`changelog_union::UnreleasedReader`). So an entry that the union joined into another list, or moved within the section, still reads as carried. Whoever wrote the line does not matter: a line that another member or the release also holds counts, as the check counts no occurrences. A line that only a released section holds, such as `## [1.0.0]`'s, is not held this way, and a release with no `## [Unreleased]` heading line or more than one holds no line this way. Elsewhere a line is read as in any other file (`knives release members`, above). That resolution is the same every time, so a person writing it by hand adds nothing. It never renumbers: two blocks that claim one version stay, and settling them is a person's. Everything else stays a person's too: a release-log conflict where a side changed or removed lines another side kept, a side's inserted block with no final newline that something else would follow, and every conflict in another file. Written verbatim, such a block's last line would run into the next line, and the union never adds a byte to keep them apart, so it unions such a block only where it ends the file. Independent branches that each append a config key land in the same regions; one ten-parent cut carried a 4-sided conflict in one file and a 3-sided one in another. Keep every branch's addition, keep a shared helper defined exactly once, land a config key in every loader, and record the result with `knives release adopt` before the next write.
- Name each `### ` heading that a written changelog repeats in `[Unreleased]`. After every release write (the cut, `cut --at`, `include`, `drop`, `advance`, `rebase`) and every `adopt` that records a tree, knives reads each `CHANGELOG.md` and `RELEASE_NOTES.md` that `changelog_union::eligible` names in the tree that the command writes or records, whether the command changed it or not (`jj::repeated_headings`). It skips a file that the tree leaves conflicted, and a file with no single `## [Unreleased]` heading line. It counts the `### ` headings of that section by their exact line, outside code fences (`changelog_union::repeated_headings`). For each heading that the section holds more than once, it prints one line, once for each file and heading in a command: ``CHANGELOG.md: [Unreleased] holds `### Added` twice; knives changed no line for it; join them by hand before you push``. The line says `twice` for a heading held twice and `N times` for one held more often. When and for which write the lines print is README.md's rule ("Release workflow"; `release::with_last_write_headings`). It also names a heading that the union's left-twice line names inside that one `[Unreleased]` section. It changes no byte. A clean merge can leave such a heading: a member's own new `### Added` block can merge with no conflict above the release's `### Added` list. Joining the lists is a person's, recorded with `knives release adopt --why`.
- Compare the merged test count against a single contributing branch. A total lower than one branch's own count means a branch's tests were dropped.
- Stamp per-parent provenance recording where each parent came from — the branch holding it, the trunk that reaches it, or its own id — as the message's parent block (`release::Cut::message`, `release::parent_line`): the first line `release: <name>`, an empty line, then `parent <full commit id> from <source>` lines up to the next empty line. A series' first cut writes one for each branch that holds a parent (`release_model::carried_branches`), its source that branch, so two where two branches hold one parent, and every other write one for each parent (`release::parent_sources`), its source a branch that holds it; a parent no branch holds gets one line whose source is the trunk ref that reaches it or its own 12-character id. An edit's message adds what the edit changed as its own paragraph (`release::composition_message`). `rebase`'s write that sheds stale bases writes such a message too (`release_rebase::shed_stale_bases`), so a move after it that fails leaves a true block. This records provenance and pins nothing, since a jj octopus's parents are already specific commits. `release::read_parent_block` reads a block against a commit's parents: a line of the block that starts with the word `parent`, with no blank before it and a space, a tab or nothing after it, is true where it reads `parent <id> from <source>` and its id is one of the parents' full ids, compared whole, and its source is not read; a paragraph after the block is not read either. jj keeps a message when it writes a commit again, so a member rewritten in place under a release leaves a line that names a commit that is no parent. Three commands read the block: `adopt`, which writes it again on a commit that is unpublished and that jj's default rule does not hold immutable (above); the cuts that record a commit without one of their own, which name each false line on stderr (`release_cut::checked_committed_cut`); and `members --verify`, which names each false line and exits `1` (`release::gather_members`). `knives sync` and `knives audit` read no parent line: a release's membership is its parent set.
- **Clean up workspaces whose branch no longer exists anywhere.** A branch the cut did not carry is not dropped, merely not a member. A workspace is named as cruft only when the ledger names its branch, no bookmark of that branch is left locally or on any remote, and no live claim holds it: a workspace knives did not make, or one an agent holds, is someone's work.

Releases stay **flat**. A nested integration node was considered and rejected: it makes dropping a landed parent harder, forces staleness detection to recurse, creates code that cannot be upstreamed until several PRs land, and destroys the empty-merge invariant that makes a cut verifiable. The case that prompted it dissolved by exposing an object rather than copying its fields.

## Harness adapters

`knives hook` holds the hook core. `knives hook claude-code` and `knives hook opencode` read one
event from standard input, apply the same repository and guidance logic, and write their
harness-specific response. The command logs failures but exits successfully, so a hook failure
does not interrupt an agent session.

| Shape | Harness | Adapter | Event behavior |
|---|---|---|---|
| A | Claude Code | A plugin-bundled shell hook calls `knives hook claude-code`. | `SessionStart` emits a notice when the working directory is a managed repository. `PostToolUse` handles relevant tools that name a path, adding an unspent notice and guidance. `PreCompact` and a compact `SessionStart` clear session state. `SessionEnd` deletes it. |
| B | OpenCode | The in-process TypeScript plugin is a shim that spawns `knives hook opencode`. | `tool.execute.after` uses the notice and guidance parts in one response budget. `chat.system` returns formatted guidance and its raw bodies. `shell.env` uses `KNIVES_OWNER` when set, then resolves an owner from a managed working directory. `compacting` clears session state. |
| C | oh-my-pi | The `omp/extensions/knives.ts` extension adapts the OpenCode hook core. | `resources_discover` exposes bundled skills. `tool_result` and `before_agent_start` apply the notice and guidance hooks, and `session.compacting` clears state. It leaves Pi's built-in `bash` tool intact, preserving its approval and sandbox behavior. |

Each session records, per repository, the notices it had and whether it was `guided`, and per
fork the claim roster it was told. The Claude Code adapter records the notice at `SessionStart`,
then marks guidance after a relevant foreign-repository tool use. It omits guidance when the
event working directory is in that repository, because Claude Code already loads the session
repository's `CLAUDE.md`. The OpenCode adapter records both after any nonempty addition, so its
notice and guidance consume one budget.

The OpenCode protocol fails soft. For a parsed event, a processing failure returns that event's
empty response envelope. Malformed input returns an empty object. Both cases keep the hook exit
successful.

Every hook invocation arms a watchdog thread that ends the process after 30 seconds
(`KNIVES_HOOK_DEADLINE_MS` overrides; zero or absurd values fall back). Harnesses spawn the hook
with a piped stdin and can abandon the handler that would write it — OMP times handlers out at
30 seconds and keeps the session moving — which without the watchdog leaves the process blocked in
its stdin read forever. On 2026-08-25 that leaked one immortal process per agent tool call across
~22 sessions until ~13k concurrent `knives` processes exhausted a devbox. A response is worthless
after the harness's own timeout anyway, so dying loses nothing. The watchdog exits `Incomplete`
(3), never clap's usage code (2): both the Claude Code wrapper and the TypeScript shim read 2 as
"binary too old" and 3 as load, which degrades silently. The TypeScript shim adds the same
guarantee from its side: it SIGKILLs its child after 10 seconds (`KNIVES_INVOKE_TIMEOUT_MS`
overrides, bounded to the 32-bit timer range) without condemning the binary, and refuses to hold
more than four children in flight per process, degrading to an empty response instead. The Claude
Code shell wrapper bounds its own stdin read with `timeout 35 cat` where timeout(1) exists,
covering the window before the binary's watchdog can arm.

The OMP extension uses Pi's native `bash` implementation rather than replacing it. Oh My Pi
exports its session id into its tool shells as `OMP_SESSION_ID` or, in other builds,
`PI_SESSION_ID` (and `CLAUDECODE=1`); the bash output is not a terminal, so CLI output is
machine-readable through the agent-environment path. Commands that need an owner take the first
harness session variable set — `KNIVES_OWNER`, `CLAUDE_CODE_SESSION_ID`, `OMP_SESSION_ID`, then
`PI_SESSION_ID` — then the managed working directory's recorded owner (never one an anonymous
claim recorded), before falling back to the operating-system user. Two sessions of one harness
under one OS user are two claimants; only the harness's own name for the session tells them apart.
A claim taken under the operating-system user is anonymous (`os-user`), and two anonymous names
never match, even under one user name: `start` resumes such a claim only from inside its own
workspace, and `finish` releases it without `--force` only from there, under the same user name.

### Trust boundary

Instruction injection is bounded to the instance directory:

```
while (current.startsWith(root) && current !== root)   // root = instance directory
```

For a session rooted in one repo reading a file in another, that is false on entry and nothing is injected. An agent can therefore read, edit and open PRs against a fork while that fork's `AGENTS.md` is never in context. That is problem 4, and it is mechanical rather than careless.

**The boundary is a security control and this design must not defeat it.** If any read injected the read file's directory guidance, reading untrusted content would become a prompt-injection vector: an adversarial `AGENTS.md` arrives as a `<system-reminder>`, which a model treats as instruction rather than data. The risk is acute for anyone who authors adversarial fixture trees on purpose.

So the adapters re-establish an equivalent boundary rather than removing it:

- **The allowlist is `[trust]`, which provides three ways to name guidance roots.** `repos` names repositories by identity (`owner/repo`, matched against any remote of a checkout), `owners` names forge owners (matched case-insensitively against remote URLs), and `roots` names directory subtrees. Any one rule true is enough; any tree none of them names receives no guidance.
  `[repos.*]` names maintained forks and provides fork commands and the managed notice only; a fork entry grants no guidance, and trust for a fork's own instructions is a `[trust]` rule like any other.
  - Distinct sections preserve parse-time invariants. A fork entry requires `upstream` and `origin` so malformed entries fail on load, and a `[trust] repos` value that is not a forge slug fails there too. No command writes the file, so nothing can drop a table on rewrite.
- **Inject a trusted repo's own `AGENTS.md` files**, from the touched file's directory up to the repository root, nearest first, plus our own overlay, which lives outside the repo. Trusting a repository means trusting its instruction files wherever they sit in it.
- **Mention `CONTRIBUTING.md` rather than injecting it.** Flagging that it exists is what the agent needs; its contents are long, and every injected byte is instruction-channel surface.
- **Containment by `relative()`, never string prefix**, so a sibling path like `<dir>-2` cannot pass as `<dir>`.
- **Canonicalise symlinks before the containment test**, or a symlink inside a managed repo can smuggle an untrusted tree's guidance in.

Both adapters inspect write-side tools as well as reads, so a grep-then-edit sequence can reach
the same notice and guidance path as a read.

The OpenCode adapter also supports **claim-token injection**. Claims cannot live in shell
environment variables, because each tool call is its own process and subagents are spawned by
the harness rather than by that shell, so an `export` reaches nothing.

`config.instructions` is the non-adapter alternative and does support absolute out-of-tree
paths, but it is static: pointing it at every managed repo injects all of them into every session
regardless of relevance.

One genuine upstream bug found nearby: the boundary test uses a raw string prefix, which widens the trust boundary past intent. A `relative()`-based containment check already exists elsewhere in the same codebase and is the model to copy. A second issue, guidance being silently dropped for image and PDF reads, fails closed and is low severity.

### What it injects, and when

When a relevant call names a file inside a repository the registry knows — a managed fork, a
trusted repository, or both — the adapters can produce these two parts:

- **A notice**, for a managed fork. That this is a knives-managed fork, that another agent may
  be working in it, which branches are claimed and by whom, and to use knives rather than jj or
  git directly. This is the one place the tool addresses the reader directly. It is emitted
  even when the repository has no `AGENTS.md`, which used to mean nothing was emitted at
  all and an agent was never told where it had walked into.

  One notice with every claim and its whole reason ran to about 10k tokens in a busy fork,
  and came again after any claim changed and at every workspace. So a session keeps the
  roster it was told and how each claim was last shown, and the notice says only what it
  lacks: the whole roster once (a line per claim, cut to fit Claude Code's 10,000-character
  limit, the rest counted), then only what changed, and the claim on the touched workspace's
  branch whole whenever it was not last shown whole as it is now. The session forgets what it
  was told when its context loses the block that told it: at compaction and `/clear`, and in
  oh-my-pi when a shake drops the block. oh-my-pi's extension before 6.1.5 reports guidance
  blocks alone, and a binary that took a notice missing from its report as lost told the whole
  roster again on every turn after a change; a report without `notices` now leaves the roster
  as told, and the first report with them tells again each roster it cannot check. A Claude
  Code subagent keeps its own record. Claude Code plans a notice without the session lock, so
  two parallel calls can both deliver it.
  Claude Code's limit holds for the notice and the guidance together: the notice gets the
  room the guidance leaves, and when that is too little, the guidance waits for the next
  call. A registry key longer than 100 characters is cut where a notice or the guidance
  names it.
- **The repository's own guidance**, for a repository `[trust]` names, when it has any, framed
  as data. A managed fork that no trust rule names gets the notice and no guidance. Claude
  Code shows text over its limit only as a preview, so guidance too long for it is given as a
  pointer to its files, with their lengths, and is recorded as pointed at, not as given. A
  change to the files points at them again.

Triggered by files a call actually names, `path`, `filePath`, or an absolute or `~`-rooted path
in a command, and deliberately not by a command's working directory. A
batch of `gh` and `git` calls whose working directory sat inside a repository used to
spend that repository's one injection while touching no repository content, so a later
read of a real file got nothing.

The record is stored in a file for each harness and session. Its per-repository records and
per-fork rosters survive calls made through different OpenCode plugin instances and prevent a
repository from spending the same announcement budget more than once.

### OpenCode configuration

An OpenCode installation from the release archive loads this plugin:

```jsonc
"plugin": [
  ["file:///<prefix>/share/knives/opencode/plugins/knives.ts",
   { "notice": true, "guidance": true, "owner": true, "skills": true }]
]
```

For development from a checkout, use its plugin path instead:

```jsonc
"plugin": [
  ["file://{env:HOME}/knives/default/plugin/knives.ts",
   { "notice": true, "guidance": true, "owner": true, "skills": true }]
]
```

All default to on, and a plain string entry keeps them that way. They are separable
because they cost very different amounts: the notice is a line per claim the first time
and a few lines after that, the guidance can be 35KB of somebody else's contribution
rules, `owner` only exports `KNIVES_OWNER` into shell environments, and `skills` only adds
the release's bundled `skills` directory to OpenCode's skill paths.

### OpenCode binary discovery

The OpenCode shim resolves the binary in this order: `KNIVES_BIN`, the sibling
`<prefix>/bin/knives` in an installed release tree, the development tree's
`target/debug/knives`, then `knives` on `PATH`. The development tree comes before `PATH` so a
`file://` development install uses the checkout build instead of an older installed binary.
The Claude Code shell hook uses an executable `KNIVES_BIN`, then `knives` from `PATH`. It always
exits zero, so failures never break the session.

## Enforcement

Layered, cheapest first, escalating only on evidence:

1. **Default-correct paths.** `knives start` bases on the fetched trunk (defaulting to `main`); `knives preflight` before contributing.
2. **Detectors in `knives status`**, including two workspaces on one change.
3. **Advisory claims** with a description, plus `knives wip` showing file overlap between active claims. File overlap is the strongest duplicate-work signal available and is what the prior art converged on; every real collision observed was same-file.
4. **Hard refusal**, only if 1 to 3 prove insufficient. A `jj` shim is the mechanism and follows an established local pattern, where a shims directory sits first on `PATH` and already contains a `gh` wrapper written for jj, with tests.

Layer 2 exists in this form because the author of this spec caused a two-workspaces-on-one-change collision by hand within an hour of writing it. Habit and documentation did not prevent it; a one-line check would have.

## Verification

Measured or reproduced, not reasoned: workspace creation cost and tracked-versus-total size; the split-remote topology, end to end from a fresh repo; foreign `pull/N/head` fetch against a real upstream; stale parent after remote rebase; local-rewrite propagation; squash-merge landing detection and its three outcomes; cross-clone divergence; and codegraph's silent-staleness failure.

| What | Result |
|---|---|
| `jj workspace add`, largest repo | 0.545s |
| `jj workspace add` at a named revision | 0.151s, 177 files |
| Largest repo's tracked content | 19M across 1278 files, of 3.2G on disk |
| `git fetch upstream pull/N/head` | 0.48s |
| `codegraph init` on a fresh workspace | 1.68s |
| `codegraph sync` on a stale index | 415ms |
| Stale codegraph index queried for a file present on disk | `No results found` |
| Change ID for one commit across two disconnected clones | identical |

## Open questions

- Closed-not-merged while the branch lives on, which staleness bots produce. Distinguish from supersession and from a deliberate fork-only branch. (2026-09-19: same note as above — a deliberate fork-only branch predates the ruling that fork-only is not a real option; treat it as an UPSTREAM member awaiting its PR, not a third state.)
- A foreign `pull/N/head` advancing under a release, and whether re-cutting should be automatic or offered.
- Whether the claim gate's hard refusal earns its cost. The finish guard's did not: holding a claim through review blocked other agents for nothing, since a released branch, its bookmark, and its pull request all survive.
- Workspace lifecycle beyond what `knives finish` cleans up. They are cheap to create, which is why they accumulate.
- Codegraph integration. A stale index answers queries with silence rather than a warning, and `sync` costs 415ms, so any integration must sync before querying. Deferred; not important to resolve now.
