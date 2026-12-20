# Registry, checkout binding, trust and plugin

Read this when a checkout does not bind or binds twice, before you register a fork or change `repos.toml`, `repos.local.toml` or `[trust]`, and when you configure the OpenCode plugin. The field list, an example, how a checkout binds and what the registry refuses: [README.md, "Configuration"](../../../README.md#configuration). What a checkout needs to register: `knives register --help`.

## `knives register`

- It adds the entry at the end of `repos.toml`, and the line under the entry says so. With `repos.toml.source-sha256` beside `repos.toml`, a tool writes `repos.toml` from another file, so an entry written into `repos.toml` would not survive the tool's next write. When that record has exactly one `source` line naming an existing file by absolute path, `knives register` writes that file instead, and its line names it.
- That file is another repository's: commit and publish it there, by that repository's own rules (its `AGENTS.md`). knives reads the entry after the tool's next render.
- When `repos.toml.source-sha256` exists but cannot be read or is not UTF-8 text, has no `source` line or more than one, or its `source` line does not name an existing file by absolute path, it writes nothing, prints the entry, names the record and exits 3. Find the file the tool renders `repos.toml` from (the tool's own instructions name it), add the entry at its end, and commit it there.
- In a checkout with `origin` and `upstream` remotes, when an entry's `upstream` is the same remote as this checkout's `upstream`, `knives register` prints `already registered as <name>` with that entry's registry key and writes nothing. For a URL with a host, knives compares host and path, ignoring case, scheme, user, port, surrounding slashes and a final `.git`; a local path or a hostless `file://` URL compares as text, trimmed of whitespace and trailing slashes.
- When an entry in the file it writes has this checkout's `origin` under another `upstream`, it refuses (exit 2) with both spellings. Find which is right where the fork is hosted: the hosting service's current name for the fork's parent is the upstream (on GitHub, `gh repo view <owner>/<name> --json parent` for the fork's `<owner>/<name>`). Then correct the wrong side as the refusal says: the checkout's `upstream` remote, or the entry's `upstream` in the file it names.
- When the name it would give the entry is already an entry's, it refuses (exit 2). Run it again with `--name <name>`, a name no entry has, such as the upstream's `<owner>-<name>`.
- A warning that an untracked remote looks like another fork of upstream does not stop the write. If that remote is your fork, rename the remotes so it is `origin`, and set the entry's `origin` to it.

## Registry traps

- `forbidden`: case-insensitive substrings matched against lines a branch adds since its fork point with upstream trunk; `--fork-only` branches are exempt. Blank terms and case-insensitive duplicates are refused, also across `repos.local.toml`. Audit reports hits and never blocks.
- `repos.local.toml` beside `repos.toml` holds only `forbidden` and `consumers` for entries `repos.toml` has. Its lists are appended to the entry's.

## Trust

- `repos` and `owners` match self-declared remote URLs, not forge identity: any checkout that declares a trusted remote matches. Prefer `roots` when unsure.

## OpenCode plugin

- Options: [docs/design.md, "OpenCode configuration"](../../../docs/design.md#opencode-configuration).
