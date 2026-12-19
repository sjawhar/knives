# Registry, checkout binding, trust and plugin

Read this when a checkout does not bind or binds twice, before you register a fork or change `repos.toml`, `repos.local.toml` or `[trust]`, and when you configure the OpenCode plugin. The field list, an example, how a checkout binds and what the registry refuses: [README.md, "Configuration"](../../../README.md#configuration). What a checkout needs to register: `knives register --help`.

## `knives register`

- The human pastes the entry into the file that its `paste this into …` line names. With no `repos.toml.source-sha256` beside `repos.toml`, that file is `repos.toml`.
- When `repos.toml.source-sha256` has exactly one `source` line naming an existing file by absolute path, the `paste this into …` line names that file. A tool writes `repos.toml` from it, so a paste into `repos.toml` does not survive the tool's next write.
- When `repos.toml.source-sha256` exists but cannot be read or is not UTF-8 text, has no `source` line or more than one, or its `source` line does not name an existing file by absolute path, the `paste this into …` line names no file. Ask the human which file holds the entry, and edit no file.
- In a checkout with `origin` and `upstream` remotes, when an entry's `upstream` is the same remote as this checkout's `upstream`, `knives register` prints `already registered as <name>` with that entry's registry key. Add no entry. For a URL with a host, knives compares host and path, ignoring case, scheme, user, port, surrounding slashes and a final `.git`; a local path or a hostless `file://` URL compares as text, trimmed of whitespace and trailing slashes.
- When it prints an entry instead, run `knives status` in the checkout before you give the entry to the human. If its `problems` say this checkout `has <fork>'s origin, but its upstream remote is …`, do not give the human the entry. Ask the human which upstream is right; that line names both places to correct it, the checkout's `upstream` remote and the entry's `upstream`.
- If `knives status` reports no such problem and the name `knives register` prints is already an entry's, ask the human for an unused name in the pasted entry's `[repos.<name>]` header.

## Registry traps

- `forbidden`: case-insensitive substrings matched against lines a branch adds since its fork point with upstream trunk; `--fork-only` branches are exempt. Blank terms and case-insensitive duplicates are refused, also across `repos.local.toml`. Audit reports hits and never blocks.
- `repos.local.toml` beside `repos.toml` holds only `forbidden` and `consumers` for entries `repos.toml` has. Its lists are appended to the entry's.

## Trust

- `repos` and `owners` match self-declared remote URLs, not forge identity: any checkout that declares a trusted remote matches. Prefer `roots` when unsure.

## OpenCode plugin

- Options: [docs/design.md, "OpenCode configuration"](../../../docs/design.md#opencode-configuration).
