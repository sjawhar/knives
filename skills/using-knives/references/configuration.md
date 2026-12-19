# Registry, checkout binding, trust and plugin

Read this when a checkout does not bind or binds twice, before you register a fork or change `repos.toml`, `repos.local.toml` or `[trust]`, and when you configure the OpenCode plugin. The field list, an example, how a checkout binds and what the registry refuses: [README.md, "Configuration"](../../../README.md#configuration). What a checkout needs to register: `knives register --help`.

## `knives register`

- The entry goes into the file that its `paste this into …` line names. That file is `repos.toml`. When a tool writes `repos.toml` from a source file, the entry goes into that source file: a paste into `repos.toml` does not survive the tool's next write. `repos.toml.source-sha256`, beside `repos.toml`, names the source file.
- When `repos.toml.source-sha256` names no single existing source file, the line names no file and says not to paste into `repos.toml`. Then ask the human which file holds the entry, and edit no file.
- `knives register` prints an entry only when no entry has this checkout's `upstream`. If the name it prints is already an entry's, compare that entry's `origin` with `git remote get-url origin` in the checkout. If they match, the entry is this fork under an old upstream URL: ask the human to correct the entry's `upstream`, and do not add a second entry.
- If the two `origin` values differ, ask the human to give the pasted entry an unused name in its `[repos.<name>]` header.
- If `knives register` prints `already registered as <name>`, change nothing.

## Registry traps

- `forbidden`: case-insensitive substrings matched against lines a branch adds since its fork point with upstream trunk; `--fork-only` branches are exempt. Blank terms and case-insensitive duplicates are refused, also across `repos.local.toml`. Audit reports hits and never blocks.
- `repos.local.toml` beside `repos.toml` holds only `forbidden` and `consumers` for entries `repos.toml` has. Its lists are appended to the entry's.

## Trust

- `repos` and `owners` match self-declared remote URLs, not forge identity: any checkout that declares a trusted remote matches. Prefer `roots` when unsure.

## OpenCode plugin

- Options: [docs/design.md, "OpenCode configuration"](../../../docs/design.md#opencode-configuration).
