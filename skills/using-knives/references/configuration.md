# Registry, checkout binding, trust and plugin

Read this when a checkout does not bind or binds twice, before you register a fork or change `repos.toml`, `repos.local.toml` or `[trust]`, and when you configure the OpenCode plugin. The field list, an example, how a checkout binds and what the registry refuses: [README.md, "Configuration"](../../../README.md#configuration). What a checkout needs to register: `knives register --help`.

## `knives register`

- The entry goes into the file its `paste this into …` line names: `repos.toml`, or the file a render makes `repos.toml` from, which the record `repos.toml.source-sha256` beside it names. A paste into a rendered `repos.toml` does not survive the render. When that record names no single existing file, the line names none and says not to paste into `repos.toml`.
- If the name it prints is already an entry's and that entry's `origin` is this checkout's `origin` remote, the entry is this fork under an old upstream URL: ask the human to correct its `upstream` instead of adding a second entry.
- If the name is already an entry's with another `origin`, ask the human to choose an unused name.
- If it says `already registered as <name>`, change nothing.

## Registry traps

- `forbidden`: case-insensitive substrings matched against lines a branch adds since its fork point with upstream trunk; `--fork-only` branches are exempt. Blank terms and case-insensitive duplicates are refused, also across `repos.local.toml`. Audit reports hits and never blocks.
- `repos.local.toml` beside `repos.toml` holds only `forbidden` and `consumers` for entries `repos.toml` has. Its lists are appended to the entry's.

## Trust

- `repos` and `owners` match self-declared remote URLs, not forge identity: any checkout that declares a trusted remote matches. Prefer `roots` when unsure.

## OpenCode plugin

- Options: [docs/design.md, "OpenCode configuration"](../../../docs/design.md#opencode-configuration).
