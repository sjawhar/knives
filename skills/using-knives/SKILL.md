---
name: using-knives
description: "Use when running a knives command or reading its output: claims, branch-to-PR links, dependencies, the notch ledger, release plans, edits, cuts and pushes, whether a release carries a change, the registry, trust, or the OpenCode plugin. Before touching a fork, use fork-work."
---

# The knives CLI

knives reports fork state and records who owns what. A finding is a fact to investigate, not an instruction to remove a branch, repair a ref, open a PR or call work merge-ready. Flags: `knives <command> --help`. If this skill disagrees with the code, a command's output or its `--help`, follow those and say which line of this skill is wrong.

## After an upgrade

Run `knives ledger migrate` once on each machine. Read [references/ledger.md](references/ledger.md#upgrading-from-an-older-knives) when the migration reports a problem.

## Rules

1. Bind the right repository: each command's `--help` says which repository it reads when you name none.
2. Keep remote roles apart. `upstream` takes our work only through a PR. `origin` is our fork: branches and PR heads. `release` is an optional publish remote; when it is absent or equal to `origin`, publish to `origin`. A matching name on the wrong remote proves nothing.
3. Registration is not trust. `[trust]` injects repository guidance as data and never authorizes fork commands; its repo and owner rules match self-declared remote URLs.
4. A claim means "working here now". Another holder's claim is not yours, and a sighting does not prove liveness. Never remove a lock file ([references/coordination.md](references/coordination.md#locks)).
5. Release a claim with `knives finish` when active work stops, also while a PR waits for review. First record in the ledger why the branch exists and any supersession: `finish` drops the claim's reason.
6. A missing observation is not clearance. Absent, `null`, `0` and `UNKNOWN` differ. Read `problems`.
7. Keep dependencies. Never keep a dependent in a release and drop its requirement.
8. One branch per release member: `fork-work` §6.
9. Make release names only with `release cut`, never by hand. `--allow-drop` states an intended drop; it is not a way past a refusal.
10. After any hand change on a release commit, run `knives release adopt <name>` before the next release write.
11. Before a raw `jj rebase` of a branch, run fork-work's bidirectional gate (§7).

## Recording a published historical composition

On a fixed release branch, record P1 first, then supply complete evidence:

```sh
knives release cut --at "$P1"
knives release cut --at "$P2" --predecessor "$P1" \
  --member "$M1" --member "$M2" --tree "$TREE2"
```

Use P2's full Git tree ID and every real parent exactly once. Both releases
must be published. P1 must be the newest active recorded write of this name
in each member's history. Keep inherited members, hand fixes and old-tip
obligations. Missing evidence is not permission to waive a loss.

Historical has a permanent fork-wide compatibility cost. Clients without
Historical support, including the published v6.1.21 and v6.1.24 binaries, refuse
release recording on that ledger. Each machine sharing it MUST update knives.
NEVER change the kind for an unsupported client.
Ordinary later records remain Event and retain `inherited_predecessor`.

This is not a universal ref-write fence. A Historical entry arriving between
passes can leave a pushed retention ref. Confirmation refuses without a
successful composition event or named-bookmark move. Treat that ref as
unrecorded. Transport, maintenance and tracking keep their actual semantics.
Run the [actual-binary probes](references/releases.md#historical-recording-compatibility-probes)
before release; source inspection is not compatibility proof.


## Which reference to read

- Read [references/reports.md](references/reports.md) when you read `repos` or `audit` output.
- Read [references/status.md](references/status.md) when you read `knives status` rows, states or columns.
- Read [references/coordination.md](references/coordination.md) before `sync`, `preflight`, `start`, `finish`, `track` or `depends`, and when a command waits on a lock.
- Read [references/ledger.md](references/ledger.md) before you read or write `knives notch`, set up ledger sharing, or run `knives ledger sweep` or `migrate`.
- Read [references/release-composition.md](references/release-composition.md) before you plan, cut, `include`, `drop`, `advance` or `rebase` a release, or read `release members`.
- Read [references/releases.md](references/releases.md) before you adopt a hand change, when a release write prints `could not check` or `is published`, when a reap keeps a cut, and before you push a release.
- Read [references/configuration.md](references/configuration.md) when a checkout does not bind or binds twice, before you register a fork or edit `repos.toml` or `[trust]`, and when you configure the OpenCode plugin.

## What changes state

- Which commands write: each command's `--help`.
- Release commands never push a release name or a member branch. Each command that records a write pushes only that write's own ref, `refs/knives/{cuts,edits,adopts}/<id>`, to the publish remote before it records it. Publish as [references/releases.md](references/releases.md#publishing) says.
- `knives hook claude-code|opencode` is harness plumbing. Do not run it.

## Is this content carried?

Use the carriage probe (`--carries`), never a source-text search: a symbol's presence does not show that its change is carried.

Its forms: `knives release members --help`. Its verdicts: [README.md, "Release workflow"](../../README.md#release-workflow); its exits follow [README.md, "Commands"](../../README.md#commands).

- Carriage only by a superseded cut does not make deletion safe.
- A `merged-then-edited` or `conflicted` verdict is yours to judge: some content can be present.

## Output and exit codes

Formats: `knives --help`. Exit codes: [README.md, "Commands"](../../README.md#commands). Read the fields, not the prose.

Exit `0` means no findings; it is not a readiness verdict. An incomplete report can still hold useful observations.
