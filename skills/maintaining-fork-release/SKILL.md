---
name: maintaining-fork-release
description: Use when asked to maintain a set of fork pull requests, address upstream debt, or verify and ship the forks' releases and consumer pins. For one pull request alone, use maintaining-fork-pr. For command semantics, use using-knives.
---

# Maintaining fork pull requests and releases

If this skill disagrees with the code, a command's output or its `--help`, follow those and say which line of this skill is wrong.

You own the requested outcome, not only the dispatched PRs.

- A PR-only request ends at verified PR maintenance: no release or deployment change. Upstream debt or good releases also need step 5.
- Obey explicit exclusions, for example "no deployment".
- `fork-work` governs workspace entry, `using-knives` command semantics, `using-jj` version control.
- Read [references/report.md](references/report.md) before you write any report of this work, interim or final: how to build it, its separate statuses, and the row for each PR, release and release-only member.

## 1. Read `knives notch` first

- The notches are the record of this work. There is no separate inventory document; do not make one.
- Map the requested repositories with `knives repos` and the registry file it reads. The upstream slug is the entry's `upstream` URL without `.git`, not the registry name.
- Read in this order, with names from the output before:

  ```sh
  knives repos
  knives status <repo>
  knives notch --repo <repo>
  knives release --repo <repo> members
  knives notch <release> --repo <repo>
  knives notch <branch> --repo <repo>
  knives notch --pr <number> --repo <repo>
  knives notch --verify <subject> --repo <repo>
  ```

- Bare `notch` shows only recent context: read each relevant chain in full. `--pr` also finds a PR's former branches.
- Unprefixed notes are valid context. A later note can supersede one. A recorded requirement still holds when a later release lost its implementation.
- Read output as printed, without `--json`, whenever you read it yourself. Use `--json` only when executed code filters, counts or joins it. Page a truncated capture in full.
- Read upstream contribution files and workflows for the gates, and project guidance for consumer wiring.

**Done when:** you read each repository's relevant chains and separate inherited obligations from stale assertions.

## 2. Account for release members and open PRs

- The population is the union of release members and open PR branches. Count an overlapping branch once, with both identities. Match PRs by upstream slug and number, release-only members by parent commit.
- When release parent, branch tip and PR head differ, keep all three in the row: a composition gap, not a duplicate.
- Use `knives status`, `knives release members`, `knives audit` and `knives consumers` for each repo. Reconcile the audit's open-head discrepancies before you claim full coverage.
- A merged or closed PR does not prove that a release no longer needs its delta.
- Exit `3`, `problems`, or a missing checkout, forge, record or page is not zero work: keep counts provisional and investigate.
- List repositories outside the requested set once. Do not dispatch them.
- Keep scratch in `~/.cache/knives-sweep/<unique-run>/<repo>/pr-<number>/` and `.../<repo>/release/`, never in a workspace or `/tmp`. Save outputs, diffs, drafts and gate logs there unchanged, and name the paths.
- The report starts: `Population: <p> open PRs and <r> release-only members, <u> distinct work items across <n> requested forks; coverage complete|incomplete (<timestamp>)`. Name every incomplete source.

**Done when:** every union member is accounted for and each count cites saved output.

## 3. Dispatch one owner per PR

- Give each PR one `maintaining-fork-pr` owner, at most eight active. See each start's claim or refusal before the next batch. The PR stays yours until merge or reassignment.
- Run owners and their reviewers on a strong model, not a fast tier, which works the steps as a checklist.
- A claim held outside this sweep: report its `why` and continue. A quiet `seen` does not prove the holder died. Never force a claim or restore the jj operation log.
- Read [references/owners.md](references/owners.md) before you dispatch an owner: what each dispatch holds.
- Release-only members (release parents with no open PR) are yours: read [references/release-only-members.md](references/release-only-members.md) before you do any work on one.

**Done when:** each open PR has an owner or a named blocker, and each release-only item an owner or a disposition.

## 4. Review, record and coordinate integration

- When an owner sends a packet, a handback or a `decision:`, read [references/owners.md](references/owners.md): the relay checks, accepted dispositions, and which questions reach the human.
- The claim holder writes the branch. A lone branch's rebase follows `fork-work`. A release-member rebase is yours.
- Before a release-wide write (a release rebase, a `rehome needed` handback, a hand resolution on the release commit), read [references/release-wide-writes.md](references/release-wide-writes.md): the claim barrier, the per-member checks and the `adopt` record.
- Pending CI stays yours after handback: watch it with a background watcher and repair failures. Approval-gated `action_required` stays **unrun**: reproduce the job locally. Do not ask maintainers to approve workflows.

**Done when:** each packet has a verdict, each handback agrees with notches and current state, and each integration change has preserved-content evidence.

## 5. Finish release and consumer verification

Do this step when the request includes releases, upstream debt or consumption.

- Read [references/release-and-consumers.md](references/release-and-consumers.md) whenever you do this step, and do its five stages in order. In stage 2, classify each member in the release notch before you compose the release.
- An external prerequisite blocks publication or consumption: record the exact blocker and report the stage **blocked**.
- Decide membership, naming, rehome and compatible repairs yourself. Ask the human only for missing authority, a change of direction or a conflict with stated intent.

**Done when:** intended content is verified in the release and at the requested consumer or runtime boundary, or that boundary is reported blocked with evidence.

## 6. Report verified outcomes

- Do not open unsolicited PRs or issues, go around credential gates, or change shared configuration to make a gate green.
