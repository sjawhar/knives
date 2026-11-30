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

`--allow-loss` and the cut's `--allow-drop` differ (`knives release include --help`, `knives release cut --help`). Each needs a stated intent; neither is a way past a refusal you have not read. Keep the reason and its dependency effects.
