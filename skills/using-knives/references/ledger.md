# The notch ledger

Read this before you read or write `knives notch`, when you interpret a ledger entry, set up sharing between machines, or run `knives ledger sweep` or `knives ledger migrate`.

Where the ledger lives and how an entry is stored: [README.md, "What it remembers"](../../../README.md#what-it-remembers). Forms and flags: `knives notch --help`.

## Reading and writing

- Record events and decisions. Do not copy what a detector computes.
- A release write records each parent's full commit and all its bookmarks, and the commit and change id it wrote. Find a lost member from that record, not from current bookmark names.
- Each write a release command records is kept as `refs/knives/{cuts,edits,adopts}/<full commit id>` and pushed to the fork's publish remote (`release`, else `origin`), never forced, before its event is appended. knives' own fetch (`knives sync`, `knives start`, and `release adopt` where it fetches) brings those refs to another clone: it stages them under `refs/knives-fetched/<remote>/`, makes each local root create-only, reporting and keeping one at another commit, and indexes each root's commit as a hidden commit, so knives reads the write with no new visible commit or bookmark. To read a write a refusal says this clone does not hold, run `knives sync`; never fetch into `refs/knives/` by hand, which overwrites a local root. A refused push appends no event and moves no bookmark: make the remote take it, then run the same command again, never `adopt` ([release-refusals.md](release-refusals.md#when-a-writes-push-is-refused)).
- Every recording command, `rebase` and its drop of landed members among them, pushes with the fork's lock released and checks again under it after the push. A changed-fork refusal appends no event and moves no bookmark. It identifies an event that already records the pushed commit, or says the write is unrecorded after a locked ledger read finds none. A `cut --at` that finds its same name and commit already recorded returns the normal already-recorded result without a duplicate event.
- A Historical composition records `kind = "historical"` and a `historical` table with full `predecessor` and `tree` IDs. Its parent list is the real Git parent set. The predecessor is inherited history, never a fabricated parent or carrier. Its inherited members and hand fixes remain held separately from each member's own lines.
- Later ordinary cut/edit/adopt/rebase records remain Event. Their optional `inherited_predecessor` retains the Historical history link separately from real Git parents. Keep the original Historical entry so an older client cannot read that later ordinary event and silently omit inherited obligations.
- A dated or series cut that records a superseded tip's lines as lost keeps that tip in `loss_references`. An advance keeps every old tip its pass reads because the new tip holds it, whether or not it records a lost line. An adopt reads each loss reference the replaced write keeps exactly once: a member parent of the adopted commit by its measure, a member kept through an inherited predecessor against its listing reference, and every other one, one with no base included, as a tip against the adopted tree. It records the lost lines only with `--allow-loss <reason>`, and keeps each loss reference in its own `loss_references`. A loss reference adds no membership or parent. A supersession-dependent lost member can also retain its existing kept-member evidence role.
- Absent listing writes follow the [stand-in and same-name published supersession rule](releases.md#an-absent-listing-cut), including its per-member loss-reference contract. Keep the event's parent order and bookmark labels intact. Its fix-check marks are evidence, not waivers of later losses.

## Upgrading from an older knives

- `knives ledger migrate --dry-run` cannot see failures that only a network read or a write would hit.
- Fix any problem `knives ledger migrate` reports and run it again.
- Historical records permanently require a client with Historical support for the whole fork ledger. Clients without that support include the published v6.1.21 and v6.1.24 binaries. Their release-recording commands must refuse even for another release name or series. Each machine sharing the ledger must update knives. This is not an all-machines-updated prerequisite. Do not change the kind for an unsupported writer.
- This is not a universal ref-write fence. An unknown Historical entry present at the first recording pass stops recording before preparation or publication. One arriving between passes can leave an already-pushed retention ref. The confirming pass must append no successful composition event and move no named bookmark. Transport, maintenance and tracking keep their actual semantics.

## Sharing between machines

A fork's ledger travels when its `repos.toml` entry sets `ledger = "<owner>/<name>"` and a git directory over the ledger root has that repository as `origin` and names this machine. The machine needs read and write access; without it, the pull fails.

```bash
git init ~/.config/knives/ledger
git -C ~/.config/knives/ledger remote add origin <ledger repository URL>
git -C ~/.config/knives/ledger config knives.machine <name>
# one per further ledger repository:
git init --bare ~/.config/knives/ledger-repositories/<dir>
git --git-dir ~/.config/knives/ledger-repositories/<dir> config core.bare false
git --git-dir ~/.config/knives/ledger-repositories/<dir> remote add origin <URL>
git --git-dir ~/.config/knives/ledger-repositories/<dir> config knives.machine <name>
```

- `knives.machine` is unique among the machines that share that repository, and is one ref name component: it spells `refs/knives/<machine>`.
- Never `git clone` a ledger repository into `ledger/`. knives reads only `refs/knives/*` and `refs/knives-claims/*`; the clone's `main` is an old snapshot that every read refuses.
- Each git directory carries only the forks whose `ledger` names its `origin`. For a `ledger` no `origin` names, knives makes a git directory in `ledger-repositories/` the first time it needs one and says so on stderr; one it cannot make is a problem ([docs/shared-claims.md, "Joining a ledger"](../../../docs/shared-claims.md#joining-a-ledger)).

Which commands pull the ledger first: [README.md, "What it remembers"](../../../README.md#what-it-remembers). What a sweep does: `knives ledger sweep --help`.
