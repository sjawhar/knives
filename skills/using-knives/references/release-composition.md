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

An `advance` over a rewrite of the member's own lines is refused for each line of the old tip that the release would lose. A dated or series cut is refused for each line of a recorded member that a member of the cut holds, such as an old tip under its new one. `--allow-loss <reason>` records those lines and keeps the old tip as a loss reference, so the next cut charges none of them; `--allow-drop` does not state them. A refusal that names a write this repository does not hold, and its fetch, takes the fetch, never a waiver: `knives sync` brings every write the publish remote keeps ([releases.md](releases.md#when-a-refusal-names-a-write-this-clone-does-not-hold)).

An advance keeps every old tip its pass reads as a loss reference, whether or not it records a lost line. It leaves conflicted paths for a person, and `adopt` reads those tips against the person's resolution ([releases.md](releases.md#knives-release-adopt)). A tip the pass does not read, as under `advance --from` with a new tip that does not hold it, gets no reference. A loss reference is no member.

An edit or cut whose `refs/knives/…` push the publish remote refuses writes and records nothing, and moves no bookmark. Make the remote take the push and run the same command again ([releases.md](releases.md#when-a-writes-push-is-refused)).

A dated or series cut can read an absent listing cut against a held stand-in only from the [seven evidence conditions](releases.md#an-absent-listing-cut). A later loss still needs a reason. A descendant-only listing is not a stand-in.

`--allow-loss` and the cut's `--allow-drop` differ (`knives release include --help`, `knives release cut --help`). Each needs a stated intent; neither is a way past a refusal you have not read. Keep the reason and its dependency effects.
