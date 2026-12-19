# Composing a release

Read this before you plan, cut, `include`, `drop`, `advance` or `rebase` a release, or read `knives release members`. Hand changes, unchecked writes, published releases, reap and pushing: [releases.md](releases.md).

The release model, the verbs and the release-log conflict union: `knives release <verb> --help` and [README.md, "Release workflow"](../../../README.md#release-workflow).

## The model's traps

- Only a release that a ref names or the ledger records is known as a release cut: record a release cut outside knives before you trust a flat plan (`knives release cut --help`).
- Before a raw `jj rebase` of a member, run fork-work's bidirectional gate (§7); it holds the commands.

## Names, series and schemes

- Make a name only with `release cut NAME`, and a new one only when an edit in place is refused.
- Under a fixed release branch, release verbs read the published position from the local `<name>@<publish-remote>` tracking bookmark, so fetch first when freshness matters.

## When an edit refuses

The refusal names the remedy. Before you run an edit again with `--allow-loss`, read the lines it named.

An `advance` over a rewrite of the member's own lines is refused for each line of the old tip that the release would lose. A dated or series cut is refused for each line of a recorded member that a member of the cut holds, such as an old tip under its new one. `--allow-loss <reason>` records those lines and keeps the old tip as a loss reference, so the next cut charges none of them; `--allow-drop` does not state them. A refusal that still names an unread write takes the fetch, never a waiver: `knives sync` brings every write the publish remote keeps ([releases.md](releases.md#when-a-refusal-names-a-write-this-clone-does-not-hold)).

A supplied `--allow-loss` reason does not waive unread evidence or an unproven member drop. If the composition check still refuses, it retains the computed losses without requesting that reason again.

An advance keeps every old tip its pass reads as a loss reference, whether or not it records a lost line. It leaves conflicted paths for a person, and `adopt` reads those tips against the person's resolution ([releases.md](releases.md#knives-release-adopt)). A tip the pass does not read, as under `advance --from` with a new tip that does not hold it, gets no reference. A loss reference adds no membership.

An `advance` of a member to a tip built on it reads the tip past what the release in hand holds: a member built on earlier writes of the release moves, and `include` of it names `advance`. A stacked-history refusal of such a tip names a merge or release cut past what the release holds, a line the tip would bring in; no flag passes it.

An edit or cut whose `refs/knives/…` push the publish remote refuses writes and records nothing, and moves no bookmark. Make the remote take the push and run the same command again ([releases.md](releases.md#when-a-writes-push-is-refused)).

Absent listing writes follow the shared [stand-in and same-name published supersession rule](releases.md#an-absent-listing-cut), without waiving a loss or drop.

Members listed only by a [qualified intermediate write](releases.md#an-absent-listing-cut) stay obligations even when neither the previous cut nor the newest write lists them. Refusals, allowance statements and the cut event identify their source as an earlier recorded write. Dropping them still needs the ordinary named `--allow-drop` allowance.

`--allow-loss` and the cut's `--allow-drop` differ (`knives release include --help`, `knives release cut --help`). Each needs a stated intent; neither is a way past a refusal you have not read. Keep the reason and its dependency effects.

## Historical evidence on a fixed branch

Record the published predecessor first. Then record the published composition
without changing its commit or tree:

```sh
knives release cut --at "$P1"
knives release cut --at "$P2" --predecessor "$P1" \
  --member "$M1" --member "$M2" --tree "$TREE2"
```

`TREE2` is P2's full Git tree ID. Supply every real Git parent exactly once.
P1 must be an active recorded write of the same fixed name. At least one member
must be built on P1, and P1 must be the newest applicable write in each such
member's history; a member built below P1 may hold only recorded writes P1
holds and is read from the commit where its history meets P1's. Both releases
need publication
evidence; the publish remote must hold P2. Missing, partial or contradictory
evidence refuses. Without evidence, the ordinary unknown-parent refusal stays.

P1 is inherited history, not a fabricated parent or a carrier-labelled member.
Its kept members and hand fixes remain obligations alongside each real
member's own change and separate old-tip references. Later ordinary records
keep Event semantics and carry `inherited_predecessor`. A loss reference
adds no membership. Review each member, listing reference, path and lost line;
fetch unread evidence instead of using a waiver.

The compatibility cost is permanent and fork-wide. Clients without Historical
support, including the published v6.1.21 and v6.1.24 binaries, refuse release
recording on a ledger holding Historical, even for another configured release name.
Each machine sharing that ledger must update knives. Do not change Historical
into Event for an unsupported client.

This is not a universal ref-write fence. If the entry arrives between recording
passes, a retention ref can already have been pushed. The confirming pass
refuses without a successful event or named-bookmark move. That retained ref
is unrecorded; transport, maintenance and tracking retain their actual semantics.
