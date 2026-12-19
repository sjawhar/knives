# Registry, checkout binding, trust and plugin

Read this when a checkout does not bind or binds twice, before you register a fork or change `repos.toml`, `repos.local.toml` or `[trust]`, and when you configure the OpenCode plugin. The field list, an example, how a checkout binds and what the registry refuses: [README.md, "Configuration"](../../../README.md#configuration). What a checkout needs to register: `knives register --help`.

## `knives register`

- The entry goes into the file that its `paste this into …` line names. With no `repos.toml.source-sha256` beside `repos.toml`, that file is `repos.toml`. When that record names exactly one existing source file by absolute path, a tool writes `repos.toml` from that file, and the line names it: a paste into `repos.toml` does not survive the tool's next write.
- When that record cannot be read, or does not name exactly one existing source file, the line names no file to paste into. Ask the human which file holds the entry, and edit no file.
- `knives register` prints `already registered as <name>` when an entry's `upstream` is this checkout's `upstream` remote (knives compares host and path, ignoring case, scheme, user, port and a final `.git`). Then change nothing.
- Otherwise it prints an entry. Before you give it to the human, run `knives status` in the checkout. If its `problems` say the checkout `has <fork>'s origin, but its upstream remote is …`, the checkout is that fork with another upstream, and a second entry is wrong. Ask the human which upstream is right; that line names both fixes, the checkout's `upstream` remote or the entry's `upstream`.
- If the name `knives register` prints is already an entry's, ask the human to give the pasted entry an unused name in its `[repos.<name>]` header.

## Registry traps

- `forbidden`: case-insensitive substrings matched against lines a branch adds since its fork point with upstream trunk; `--fork-only` branches are exempt. Blank terms and case-insensitive duplicates are refused, also across `repos.local.toml`. Audit reports hits and never blocks.
- `repos.local.toml` beside `repos.toml` holds only `forbidden` and `consumers` for entries `repos.toml` has. Its lists are appended to the entry's.

## Trust

- `repos` and `owners` match self-declared remote URLs, not forge identity: any checkout that declares a trusted remote matches. Prefer `roots` when unsure.

## OpenCode plugin

- Options: [docs/design.md, "OpenCode configuration"](../../../docs/design.md#opencode-configuration).
