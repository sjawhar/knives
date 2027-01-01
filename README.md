# knives

Reports the state of several forks worked by several agents at once.

If you maintain forks of upstream projects, carry patches on branches, and integrate them into
release branches, the state you need is spread across jj, the forge, and whatever your
consumers pin. Answering "is this branch still worth carrying" by hand means several commands
and a guess. Agents guess instead of asking, and two of them working the same repository
collide without noticing.

`knives` answers those questions in one command.

```
$ knives status
libcore  trunk main  release release/2026-07-30  forge consulted (72ms)
  UNANSWERED  1
    cannot tell whether feat/response-filter landed, because local differs from origin
  branches    3
    branch                 state           tip           push                         pr           review             checks   landed  claim                seen  notch
    feat/client-headers    conflicted      d9ae60977abc  pushed                       #4565 draft  approved           failing  -       ada/harness-session  17m   -
    feat/response-filter   checks-failing  5da4e7a7a123  origin=4c94fb019abc (behind)  #4561        no-review          failing  landed?  -                    -     -
    fix/session-isolation  approved        4e8975585def  pushed                       #4559        approved           ok       -       -                    -     -
  findings    6
    divergence        2  qnslzxkkrmnl, qwpowwlkzuym
    checks-failing    2  #4526, #4565
    unmergeable       1  #4565
    stale-review      1  #4559
```

The first branch there reads as finished from every angle a person checks: approved, pushed,
nothing left to write. It is a draft, its CI is red, and the forge cannot merge it.

## No suggested fixes

Every finding used to carry a suggested fix. The suggestions were wrong often enough to be a
liability: drop a branch that had never landed, open a pull request that already existed,
re-cut a release nothing pinned. They are gone. A finding now says what was observed and
nothing about what it means.

The same rule decides what the tool refuses to say. Verdicts describe observations rather than
conclusions, so replaying a branch onto the trunk gives `in-trunk`, `conflicts-with-trunk`, or
`not-in-trunk`, never "the maintainer modified your work". A branch whose local tip differs
from origin gets `landed?`, because replaying it would judge content the pull request does not
contain, and refusing to answer beats guessing. Anything the tool could not determine goes to
an `unanswered` section and sets a non-zero exit, instead of being rendered as a fact.

No check reasons about intent. Each one is a forge field or a jj graph query. The reasoning is
yours.

## What it checks

Per branch: local tip, push status, pull request and state, review decision, CI check status, landed verdict against upstream trunk, flags, and the newest ledger entry.

Across branches: divergent bookmarks, release parents that are no longer their branch tip, two
workspaces holding the same change, two branches changing the same file, commits carried into
somebody else's branch, and cross-fork dependencies that have not merged yet.

`knives sync` fetches every remote, brings back release writes from each series' publish remote
(see "What it remembers"), discovers tracked pull requests from the forge snapshot,
then classifies each as new, unchanged, advanced, merged, closed, or reopened and reports comment activity
since the last run. When another fetch of the same clone wins a ref update, the remote fetch, the
fetch of the published release writes and each carried foreign pull-request fetch are retried up to
four more times after short jittered waits
(under 1.5 s in all). A fetch error does not always distinguish a concurrent writer from a lock
left by a crashed process, so a persistent lock also costs those retries.

When a failed ref update identifies a local Git ref lock, knives names the file. Before you remove
it, check that no Git or Jujutsu process uses the repository, including its linked worktrees and
Jujutsu workspaces. Then remove only the named file and retry. Knives does not remove it
automatically: an active process can hold the lock with no open file descriptor.

An interrupted packed-ref rewrite can also leave `packed-refs.new`. If a retry names that file,
check that the repository is still idle before removing it. Do not remove `packed-refs` itself.

## What it remembers

Local state is computed on demand. Forge discovery uses
`$XDG_CACHE_HOME/knives/forge/<owner>/<repo>.json` (default
`~/.cache/knives/forge/<owner>/<repo>.json`). **The cache discovers; a live batch decides.**
It selects pull request numbers from cache, then fetches a complete live row for every pull
request that reaches a report. A cache write failure after a successful live fetch emits a
`forge cache not saved: …` note and preserves the command's exit. Deleting the cache file is
always safe: the next status run uses cold forge discovery and re-runs its landed probes.

One thing cannot be computed: why. `knives finish` deletes the claim that said why a branch
exists, and after that the only honest answer to "what is this branch" is archaeology.

So each fork has a ledger directory at `~/.config/knives/ledger/<owner>/<name>/`, beside the
state file, named for its upstream repository in lowercase so that every machine files it in
the same place. Each entry is an immutable Markdown file with TOML frontmatter between `+++`
fences and a prose body, carrying the writer's `git config user.email` when one is set. A write
is one atomic no-clobber rename, and an entry is never rewritten. Outside `knives ledger
migrate`, a machine removes an entry in two cases only: its own uncommitted repeat of a transition
another machine already shared, and the entry of a claim change that the ledger's repository did
not take. A read of a fork's ledger keeps what it parsed in
`~/.config/knives/ledger-checkpoints/2/<owner>/<name>/checkpoint.json`, so the next read parses
only the entries that are new or changed since, and those it first read within 5 s of their write.
It still opens every entry file, so it fails where a full read cannot open one, but it does not
read a kept entry's bytes again: a disk read error on an unchanged entry file fails a full read and
not this one. Deleting a checkpoint is always safe. Every command
that witnesses something writes to the ledger as part of doing it: claims taken and handed back,
pull requests stated, dependencies recorded, the full parent set of every release cut, and each
tracked pull request that merged, closed, reopened or advanced. Agents add their own judgments by
hand:

```
knives notch '#1413' -m "split to a plugin; the original branch will not land" \
  --disposition ruled-out --evidence https://forge.example/org/libcore/pull/1413
knives notch --dispositions
knives notch --verify '#1413'
```

A disposition is a terminal, past-tense ruling (`merged-elsewhere`, `withdrawn`, or
`ruled-out`) backed by evidence; it remains a human note, not a detector result. A `#<n>`
subject also stamps that pull request, so `knives notch --pr <n>` finds it without tracking a
fictional branch. Bare `knives notch` shows the newest human notes and folds machine events into
one count; `--events` reads their full chronology. `--verify` re-checks selected
commit-shaped evidence and anchors against the repository as it is now. A note is anchored at
the subject's tip that its `--evidence` names, local or on a remote, else at its local bookmark;
an entry its evidence anchored records that ref as `anchor_ref`. When its evidence names none of
the subject's tips, and that local bookmark is missing or a remote holds the subject elsewhere, the
write says so on stderr. `--verify` flags an anchor as moved when the ref it was read from is at
another commit now.

A read selects entries by subject. A selector that is a commit id (7 to 40 hexadecimal
characters) is read as a commit instead when the ordinary selection, AFTER `--pr`, `--events`
and `--dispositions` have been applied, holds nothing: the entries whose anchor, evidence or
subject names it. So an entry whose subject is that commit under pull request 13 does not stop
a `--pr 12` read from answering as a commit read; what the fallback needs is that nothing
survived the filters, not that no entry anywhere carries the subject. The recorded value must
itself be hexadecimal: a note whose subject is `<id>-release` begins with the id and is about a
release, not about that commit. The match runs BOTH ways, because a selector and a recorded
value are each as long as whoever wrote them chose: a log prints 7 or 12 characters where a
ledger entry often holds all 40, so the entry is found whether its value is the longer or the
shorter form. The shorter of the two must still be 12 characters, or as long as the selector
when that is shorter, so a short value cannot name half the repository. Case is ignored. `--pr`
narrows a commit read to the entries under that pull request — stamped with it, or written
about it by subject as `#14` — which is the same test an ordinary `--pr` read uses, and
`--verify` with a commit selector re-checks the entries the same read shows, in the same entry
class, rather than reporting `checked: 0` because no entry's subject is that commit.
The report carries `read_by: commit`, and the prose says
"read by commit", so a reader can tell that answer from a subject read. Before this a commit id
matched nothing and printed `matched: 0`, which looked like a commit nobody had written about.

Before recording a cut, an edit or an adopt, knives keeps its commit under the
immutable Git ref `refs/knives/cuts/<full-commit-id>`,
`refs/knives/edits/<full-commit-id>` or `refs/knives/adopts/<full-commit-id>`
in that checkout and pushes that ref to the series' publish remote under the
same name, never forced. The shared ledger can then record a write that
another clone can fetch.
Every write a command records is published this way: a cut, a `cut --at`
record, a fixed branch's record of its publish remote's commit, `include`,
`drop`, `advance`, `rebase` and the drop of landed members after it, and
`adopt`; a withdrawal names no new commit and publishes nothing.
A remote that already holds the ref at that commit is a success, also where
another writer's push of the same write reached it first. A failed ref
write or a refused push records nothing: the error names the commit, the
remote, the ref and git's answer, and every bookmark is where it was before the
command, as the commit is published before its bookmark moves, so the same
command runs again once the remote takes the push. A publish remote whose push
URL, as git expands it, names another repository than its fetch URL is refused
the same way before anything is pushed, naming the remote, its fetch URL and
each push URL, since no clone that fetches from it would find the write there.
Every recording command,
`rebase` and its drop of landed members among them, makes and checks its
write under the fork's lock without moving anything, lets the lock go for the
push, then takes it again
and checks everything again before it moves a bookmark or appends an event, so
a slow push keeps no other writer of the fork waiting; where the fork changed
during the push, it exits `3`, names what changed, moves no bookmark and
appends no event, and the same command can run again. An error in taking the
lock again or in that second check, which no change of the fork explains,
fails the command with that error, after a line that names the write it pushed
and says that it moved no bookmark and appended no event. A `cut --at` whose same
name and commit another writer already recorded returns its normal
already-recorded result, without a duplicate event. An existing local ref at
another commit or a symbolic ref, including a dangling one, is not replaced.
Release edits and reaping keep these refs, so Git garbage collection cannot
prune those recorded commits.

`knives sync` and `knives start` bring back these refs from every publish remote
used by the fork's series. `knives release adopt`, when it fetches, brings
them back from the selected series' publish remote. Each fetch uses a
staging namespace, `refs/knives-fetched/<remote>/`, never into `refs/knives/`,
and makes each local root from its copy, create-only: a local root at another
commit than the remote's is reported in one line naming the ref, both commits
and the remote, and is kept, and a remote's ref that is not at the commit its
name names is reported and not taken. It then indexes the commit of each local
root as a hidden commit,
as jj keeps an abandoned one, in one operation, so knives resolves, reads the
ancestry of and reads the lines of a write another clone recorded, with no new
visible commit, no new bookmark and the working copy untouched. A remote that
keeps no such refs is no error. A publish remote absent from the checkout is skipped.

After upgrading, run `knives ledger retain --repo <name>` in each checkout to
backfill its older recorded cuts, edits and adopts, including shared-ledger
entries. It neither fetches nor pushes objects, nor changes ledger entries. The
report counts roots retained, including existing matching roots, and lists
absent commits separately. Unreadable entries, object reads, or ref writes are
problems (exit `3`). Ordinary invocation bookkeeping can refresh the workspace
sightings sidecars. Run it again after recovering an absent object. It does not
reconstruct an absent commit or change cut preservation.

A fork's ledger travels between machines when its `repos.toml` entry names the repository its
ledger belongs to (`ledger = "<owner>/<name>"`), and a git directory over the ledger root has that
repository as its `origin` and names this machine (`knives.machine`): the root's own `.git`, or
one in `~/.config/knives/ledger-repositories/`, one per repository the ledgers travel through.
Where no git directory has that `origin`, knives makes one in `ledger-repositories/` the first
time it needs one, and says so on stderr. Every write sends its entries once it has decided,
before the command exits: it commits them to the machine's own ref, pulls every other machine's,
and pushes. A write whose entries did not reach the ledger, a `knives notch` note among them,
exits `3` after one line per fork:

```
<fork>: <n> ledger entries this command wrote did not reach the ledger <ledger> (<git dir>): <cause>; `knives ledger sweep` sends them
```

When a Git fetch or push for the ledger exceeds its deadline, knives signals Git and its helpers
to terminate. It gives them time to release locks before forcibly stopping them.

For one entry the line reads `1 ledger entry`. The entries stay on the machine. One sweep or send
runs at a time: each holds `ledger.lock`, beside the ledger root, and a `start` or `finish` holds
it for its claim change. Each command that takes it, or the transport lock of a ledger's git
directory (`knives-transport.lock`, held for each fetch or push, and for the pull before a
decision), waits up to fifteen minutes while another holds it. When its first try finds the lock
held, it prints one line on stderr, then waits:

```
knives: another knives command (pid <pid>, `<command>`, holding for <n>s) is holding <lock file>; waiting up to 15m for it
```

A thread of its own writes the line, so a stderr nobody reads cannot hold the wait; where no
thread can be made, the line is lost and the wait goes on. A wait of zero
(`KNIVES_LEDGER_LOCK_WAIT=0`) prints no line, and gives up at its first try. A sweep that
cannot find its destinations (the registry, or a destination, cannot be read) waits for
nothing: it tries `ledger.lock` once, only to write that failure to `ledger-sweep.log`, and
leaves the log alone when another command holds it.

knives needs a stderr that someone reads. When stderr is a full pipe nobody drains, the wait
still ends at its bound, but the command's next message (for a `finish`, `nothing was
released: ...`) blocks, and the command does not exit. 7.3.4 and earlier block at that same
message, as every knives command does at its first write to such a stderr; the only new case is a
pipe with room for that message but not for the waiting line before it.

`<command>` is `knives` and the holder's command words up to its first option, such as
`knives ledger sweep` or `knives finish feat/x`, which each holder writes after its pid in the
lock file. A holder whose lock file names no pid reads `holder unknown, lock written <n>s ago`,
and one an older knives took names its pid alone. A waiter that has waited longer tries more
often than a newer one, so it tends to take the lock first; nothing queues them. The fifteen
minutes bound each wait for one lock, not a whole command: a claim change waits for
`ledger.lock` and then for the transport lock, under its branch's lock, so a second `start` or
`finish` of the same branch waits for that branch's lock as long, with the same line. When a
wait runs out, the command stops as it does when the ledger cannot be written, naming the
holder, the lock and the wait (`...; waited 15m for it; try again in a moment`): a `start`, a
`finish` or a write's send exits `3`, and a pull before a decision is one of the problems that
command reports. One command waits less: `ledger migrate` pulls while it holds every fork's lock
and `state.lock`, which other writers wait one minute for, so its pull waits up to one minute
for each transport lock, and a fork it cannot pull keeps its statements for its next run. Do not
run `ledger migrate` of an older knives beside this one: the two take `ledger.lock` and the fork
locks in opposite orders, and the one whose one-minute wait runs out first fails.
`KNIVES_LEDGER_LOCK_WAIT`, in whole seconds, replaces the fifteen minutes. A sweep passes over
every git directory until a pass finds nothing new. It holds `ledger.lock` for one pass at a
time: after a pass that finds new entries, it writes its log, lets the lock go for a second, so a
command already waiting for it (a `start` or `finish`, a write's send) can take it first, and the
entries go with that command or in the sweep's next pass. Where that command rewrote
`ledger-sweep.log` meanwhile, or the sweep's own write of it failed, the sweep leaves the log as
it is and reports its own problems alone; so does a sweep that cannot take the lock back for its
next pass. Nothing ever rebases.
`ledger-sweep.log`, beside `ledger.lock`, holds the problems of the last sweep or send that wrote
it, and exists only while that one failed: a sweep that left it as above reports its own failure
to its caller only. A command that decides from the ledger (`status`, `sync`, `audit`, `pushed`,
`depends`, `track --forget`, the release plan, `cut`, `rebase`, `adopt` and the edits,
`release members` without a `REF`) pulls it first, and says so in its problems when it cannot pull
it, or cannot join it. A release write, `depends` and `track --forget` then write nothing and exit `3`:
each is built from what the ledger states, and another machine's newer statement may be among
what could not be pulled.
When two machines both sync after one merge, the second does not record it again; only two that
each commit it before either pulls keep both.

On such a fork, a branch's claim is a ref on the ledger's repository, so it holds on every machine
that shares the ledger and runs a knives that reads claim refs. `start` and `finish` pull no
ledger before they decide; they read the claim, and change it in one push with the entry that
records the change. When they cannot read it or push the change, they exit `3`: `start` records no
claim and opens no workspace, and `finish` leaves the claim and the state file as they were.
`finish` pushes the release after it disposes of the workspace, and the next `finish` releases a
claim whose push failed.
The `using-knives` skill's ledger reference has the setup, and
[docs/shared-claims.md](docs/shared-claims.md) describes the claim refs.

Ordinary `start` also rebuilds a missing workspace when the shared claim names the same
non-anonymous owner and identity kind. It publishes a leased resume before clearing stale
registrations or creating the workspace. The claim keeps its start time.
It keeps the previous reason unless `--why` supplies a new one.
A rebuild records the current place and machine.

Existing-workspace and local-only resumes
keep their original location metadata, except a claim this machine took in a boot of this host that
has ended: any resume of it that finds its workspace moves it to this place and boot. If creation or the state save fails after publication,
the resumed claim is not released automatically. A created workspace stays available when the save fails.

An older knives kept branch statements in `state.json` and filed each fork's ledger under its
registry key. This one refuses such a state file or ledger, naming `knives ledger migrate`, which
moves both once: every statement onto the ledger, and every directory, `state.json` key and
workspace sighting to the fork's upstream name. A second run changes nothing.

`knives status` carries the newest human note for each branch, preferring it over a newer machine
event. Its compact notch cell prefixes a disposition, if any, and appends the count of entries it
masks, so the question "what is this weird branch" is usually answered before you ask it.

## Install

### Prerequisites

- `git`, `curl`, `tar`.
- `gh`, the GitHub CLI, logged in (`gh auth login`). Every command that reads the forge goes
  through it, and every call names its repository: a fork's pull requests are read from its
  upstream's repository, or from its origin's when the upstream is a local path. gh takes none
  from the checkout's remotes, so a `gh repo set-default` there changes no report.
  Install: <https://github.com/cli/cli#installation>.
- `jj` built from the sjawhar/jj tag knives' `jj-lib` comes from (the `jj-lib` line in
  `Cargo.toml`). The installed `jj` must agree with the library about the on-disk repository
  format and about merge results: from 0.46.0 the fork merges three or more commits in the order of
  their commit ids (sjawhar/jj#4), and a conflict knives computes must match the one `jj` wrote.
  Install the build of that tag:

  ```
  t=v0.48.0-sami.20261231-031217
  curl -fsSL "https://github.com/sjawhar/jj/releases/download/$t/jj-$t-x86_64-unknown-linux-musl.tar.gz" \
    | tar xzf - ./jj
  install -Dm755 jj ~/.local/bin/jj
  ```

  (On macOS or ARM Linux, take the matching asset from the
  [same release](https://github.com/sjawhar/jj/releases/tag/v0.48.0-sami.20261231-031217).) Each
  knives release names its tag; a newer `jj`, or upstream's, is not supported.

knives reads a checkout's identity through git, so a jj workspace must carry a `.git` file beside
its `.jj`: work in a colocated jj repository (`jj git init --colocate`, or `jj git clone --colocate`).
`jj workspace add` then writes the `.git` file for each new workspace, because `git.colocate` is
`true` by default (jj-vcs/jj#9941; `--colocate` forces it, `--no-colocate` opts out).

### The binary

Release archives are built for Linux x86_64 only; elsewhere, build from source (below).

Download the latest release archive and unpack it under `~/.local/opt`:

```
v=$(curl -fsSL https://api.github.com/repos/sjawhar/knives/releases/latest | sed -n 's/.*"tag_name": *"\([^"]*\)".*/\1/p')
curl -fsSLO "https://github.com/sjawhar/knives/releases/download/$v/knives-$v-linux-x86_64.tar.gz"
mkdir -p ~/.local/opt && tar xzf "knives-$v-linux-x86_64.tar.gz" -C ~/.local/opt
install -Dm755 ~/.local/opt/knives-$v-linux-x86_64/bin/knives ~/.local/bin/knives
```

Make sure `~/.local/bin` is on your `PATH` (for bash: `echo 'export PATH="$HOME/.local/bin:$PATH"' >> ~/.bashrc`,
then open a new shell), and check with `knives --version`.

Or with [mise](https://mise.jdx.dev), using the `v` resolved in the first line above:

```
mise use -g "github:sjawhar/knives@$v"
```

A bare `github:sjawhar/knives` can resolve to an older release, because mise skips releases younger
than `minimum_release_age` (24 hours by default, or the value you configure); add `minimum_release_age_excludes = ["github:sjawhar/knives"]` under
`[settings]` to take the newest.

### Plugins

Install the Claude Code plugin separately:

```
/plugin marketplace add sjawhar/knives
/plugin install knives@knives
```

The Claude Code plugin ships its hooks and skills. The binary still comes from the release archive
above. Without that binary, the hooks exit silently. An old binary emits a SessionStart system
message that asks you to update knives or set `KNIVES_BIN`.

Install the OpenCode plugin from the release archive by adding its path to `opencode.json`:

```jsonc
"plugin": [
  "file:///<prefix>/share/knives/opencode/plugins/knives.ts"
]
```

`<prefix>` is the unpacked archive: `$HOME/.local/opt/knives-<tag>-linux-x86_64` for the download
above (write the absolute path), or `$(mise where github:sjawhar/knives)` with mise. It changes with
each release, so update `opencode.json` when you upgrade.

The plugin finds `<prefix>/bin/knives` automatically. It registers the skills included in the
archive without another configuration step.

Or build from source with a Rust toolchain:

```
cargo install --path .
```

Then stand inside a checkout and add it to the registry:

```
knives register
```

## Configuration

`~/.config/knives/repos.toml` names repositories, not directories. knives finds
the checkout by its `upstream` remote — walking up from where you stand, or
scanning `~` to depth three when you are not inside one.

```toml
[repos.libcore]
upstream = "https://forge.example/org/libcore"
origin = "https://forge.example/ours/libcore"
base = "main"                         # optional: upstream's trunk (defaults to main)
release = "https://forge.example/company/libcore"   # optional: where releases publish
consumers = ["company/workbench"]     # optional: forge slugs that pin this repo's releases
forbidden = ["acme-corp", "internal.example"]   # optional: identifiers an upstream-bound diff must not add
ledger = "company/knives-ledger"      # optional: the repository this fork's ledger is shared through

[repos.tool]
upstream = "https://forge.example/org/tool"
origin = "https://forge.example/ours/tool"
release_branch = "integration"        # optional: fixed release branch instead of dated cuts
workspaces = "~/.worktrees/tool"      # optional: where `knives start` opens branch workspaces

[repos.prover]
upstream = "https://forge.example/org/prover"
origin = "https://forge.example/ours/prover"
release = "https://forge.example/company/prover"   # publishes the default series
base = "v9.3"                         # the default series: cuts release/YYYY-MM-DD[.N|-<label>]

[repos.prover.series."9.2"]             # optional: a second release series, cuts release/9.2/YYYY-MM-DD[.N|-<label>]
base = "v9.2+ours"    #   its own base; `knives release --series 9.2 ...` acts on it
base_remote = "origin"                #   optional: the remote holding the base (defaults to upstream)
publish_remote = "origin"             #   optional: where this series publishes

[trust]
repos = ["company/workbench"]         # repositories whose AGENTS.md is injected, by identity
owners = ["ours", "company"]          # every repository under these owners
roots = ["~/projects/company"]        # every repository under these directories
```

A fork entry does not grant guidance; `[trust]` does, and it follows the
repository wherever it is cloned. From anywhere inside a checkout,
`knives register` adds the entry for it and prints what it added. It writes
`repos.toml`, unless a tool renders `repos.toml` from another file and keeps a
record beside it, `repos.toml.source-sha256`: an entry written into a rendered
`repos.toml` does not survive the render. When the record has one line
`source <absolute path>` and that file exists, `register` writes that file,
and knives reads the entry after the next render; commit the file where it
lives. Otherwise it writes nothing, prints the entry, names the record and
exits `3`. The file keeps its text and gains the entry at its end. It is read
and written under a lock on its directory, so two registers of one file never
lose an entry, and written by a rename once the whole file loads as a
registry. The file as it is then decides: a name another entry has is refused
(`--name` gives another), and so is an entry with the checkout's `origin` under
another `upstream`, with the fix for each side.
Trust is decided for the repository of the nearest `.git` above a file: a repository nested in
another never borrows the outer one's identity, and one with no remotes matches only by `roots`.

A fork entry must carry `upstream` and `origin`. That is enforced when the file parses, so a
malformed entry fails there rather than at the first query. `release` is a third optional
remote for when releases are consumed somewhere other than your own fork; it falls back to
`origin`. Two entries cannot share an `upstream`: the entry is the repository's identity, so the
file is refused on load with both names. Nor can two entries whose upstreams name one
`<owner>/<name>` on different forges: a fork's ledger, claims and branch statements are kept under
its upstream's `<owner>/<name>`, which names no host, so those would merge.

A checkout is the entry whose `upstream` its own `upstream` remote matches; `.git`, a trailing
`/`, and letter case do not matter, and a value that is not a URL (a filesystem path) compares as
its trimmed text. A checkout whose `origin` or `release` remote differs from the registry still
binds, and `status` and `repos` carry a note saying so: `origin remote is <X>; registry says <Y>`.
A checkout whose `origin` is an entry's but whose `upstream` matches no entry (the upstream was
renamed in `repos.toml` or in the checkout, not both) does not bind: `status`, `repos`, a named
verb and the session hook each name the fork, both spellings and the fix, `git remote set-url
upstream` or the `repos.toml` edit, rather than reading the fork as absent.

`knives start` opens a branch's workspace beside the checkout, named for the branch: the
`<name>/default` layout, where the workspaces are `default`'s siblings. A checkout at `~/<name>`
has no room for siblings, so its entry sets `workspaces` to the directory they go in instead.
`~` expands and a relative value is taken from the config directory, so write it as `~/…`. A
`workspaces` inside the checkout is refused by `knives start` and `finish` whenever they would use
it. The setting places new workspaces only: an existing one is found at the path jj recorded for
it, so changing `workspaces` leaves the live ones where they are, and `start`, `finish` and the
possession check still find them there.
An owned shared rebuild also uses the recorded path when that workspace's directory is gone.

`consumers` records forge slugs, not checkout paths. Knives reads supported pin files from each
consumer repository's trunk and caches that scan by the trunk commit. If the forge is unavailable,
cached results are labeled as such and the command is incomplete; pass `--consumer PATH` for an
ad-hoc local scan without recording the path.

`forbidden` lists identifiers an upstream-bound diff must not add: your org, your product, your
hosts. `knives audit` reports every line a branch adds over its fork point with the upstream trunk
that contains one; a branch stated `--fork-only` is exempt. Absent, no scan runs. The `using-knives`
skill has the matching and load rules.

Values you do not want in a shared registry (internal names for `forbidden`, private consumer
slugs) go in an optional `repos.local.toml` beside `repos.toml`. It holds only `[repos.<name>]`
tables, each with `forbidden` and/or `consumers`, for entries `repos.toml` already has; its lists
are appended to that entry's and checked as one, so a term in both files is a duplicate. Any other
key or table, or an entry `repos.toml` lacks, is refused with the overlay named:

```toml
[repos.libcore]
forbidden = ["acme-corp"]
consumers = ["an-org/a-consumer"]
```

`ledger` names, as `<owner>/<name>`, the repository a fork's ledger belongs to: the one that
carries its entries between machines. A repository name may start with a dot
(`someone/.knives-ledger`). Without it the fork's ledger and its claims stay on each machine that
writes them. With it, the fork's claims are held on that repository too, for every machine that
shares it. A
fork whose `upstream` is a filesystem path names no repository another machine could share, so
`ledger` is refused on it. knives 4.0.1 and older refuse an entry key that they do not know, so
an older knives refuses a `repos.toml` that sets a key it predates, such as `ledger`.
A newer knives ignores an unknown key of a `[repos.<name>]` or series table, and names it in one
line on stderr:
`knives: warning: <registry path>: [repos.<name>] has an unknown key <key>; it is ignored`
(a series table is named `[repos.<name>.series.<series>]`). Every other table refuses an unknown
key. Upgrade knives on every machine that reads the file before adding a new key.

A series name is one segment with no `/` that git can hold in a ref name and that is not shaped
like a dated cut. Each series' `base` is a branch outside `release/`, and no other series and not
the default trunk use it. Series do not combine with `release_branch`. A series base that does not
resolve stops every release verb (exit `3`) until it is fetched, or its `base_remote` names the
remote that holds it.

Set `publish_remote = "origin"` in a named series to publish to the fork's
`origin` even when the repository has a separate `release` remote. Set
`publish_remote = "release"` only when the repository's `release` differs
from `origin`. With the field omitted, the series uses the same remote as the
default series. That is `release` when it differs from `origin`, otherwise
`origin`. knives sends the retained cut, edit and adopt refs there. Use the
same remote when pushing the release bookmark and tags.

Before adding `publish_remote` to a shared registry, install a Knives release
that supports it and check `knives --version` in the environments that will
write releases. Check any pinned executable paths as well. Older binaries
warn about the field and still push retained writes to the repository's
default publish remote.

Every command takes its repo from the directory you are standing in, wherever that checkout
lives. Name one only when you are somewhere else; knives then scans `~` three directories deep
for colocated jj checkouts (`.git` beside a real `.jj`), as `knives repos` and `status --all` always
do. The scan skips directories whose name starts with `.`, follows no symlink and does not look
inside a jj checkout below `~`; a `knives start` workspace is not a candidate, and binds only when
you stand in it. An entry with no checkout found reads `not on this machine`, and an entry with two
is refused with both paths named.

A checkout has one spelling, however you reached it: knives resolves its path through symbolic
links and then reads it through the mount that shows the most of its filesystem. Where `~/src` is a
bind mount of `/data/src`, a clone found as `~/src/x` is `/data/src/x` to every command, so the
paths jj recorded for its workspaces (relative to the clone) name the same directories whichever
way the command was started. A process working in a workspace counts as live under any of its
spellings.

## Commands

| | |
|---|---|
| `knives repos` | what is managed, where each checkout was found (or `not on this machine`), the newest release each has cut, and whether registered forge consumers pin it |
| `knives consumers [FORK] [--consumer PATH]...` | compare registered forge consumers and ad-hoc local scans with the newest release on the live publish remote; reports only |
| `knives pushed [BRANCH]... [--repo REPO]` | compare local branches with the live remote refs that own them; reports only |
| `knives audit [REPO] [--all] [--no-github]` | reconcile remote refs, open pull heads, recorded cuts and edits, and anonymous heads, with one row of facts per maintained branch (the `using-knives` skill has the fields); reports only and never repairs |
| `knives status` | the main report |
| `knives pr NUMBER [--repo REPO] [--timeline]` | one pull request's live state; `--timeline` adds its bounded forge event log |
| `knives sync` | fetch, then classify what happened to each tracked pull request |
| `knives preflight` | the facts to check before contributing upstream |
| `knives start` | take a branch and get your own workspace: on its tip, or on the release's shared base for a new one; waits for the claim lock, and a refusal names the holder (the `using-knives` skill has the lock's mechanism, wait and messages); states the fork's `immutable_heads()` (trunk and tags, the trunk named on every knives remote, the release branch where it is published, and every tag fetched from upstream, so a hand command cannot rewrite a published release) in the repo's jj config where none is stated, and refreshes the one it wrote earlier. A release name's start is the release claim, the write lease for the release's refs: its workspace rests on a new empty commit off the root commit, not on a release commit, and its line says so. On a fork whose `ledger` is set, the claim is held on that ledger's repository, for every machine that shares it, and a refusal names the machine that holds it; the claim change waits up to fifteen minutes for each of the ledger's locks, saying whom it waits for ("What it remembers", above). Ordinary start rebuilds a missing workspace for the same named owner and kind, updating the claim's place, boot and machine. A failed read or publication creates no workspace. An unreadable held record or a lease lost to another owner exits `2`; other read/publication failures, including unknown push outcomes, exit `3` |
| `knives finish` | hand a branch back so another agent can pick it up; its bookmark and any open pull request survive. It snapshots the workspace into jj first and names the commit that keeps it, except an empty working copy with no description that jj abandons when `finish` forgets the workspace, and refuses while another process on this machine works in the workspace or when the claim was taken on another host or agent box. A claim this machine (its ledger git directory, or this config home where the fork shares no ledger) took on this host in a boot that has ended (a host that booted again, or a pod made again after its node's kernel booted again; a pod made again on the same running kernel is still refused) is not refused for its place: the claim records the boot it was taken in, every process of that boot ended with it, and the entry the finish writes says so. When jj cannot snapshot the working copy whole it hands the claim back all the same, keeps the workspace exactly as it is, and exits `3`, and the next `knives start` of that branch adopts that directory. The ledger records its `--why`, with or without `--force`. The finish of a release claim, once jj holds no workspace of the claim (it forgot it, or there was none), abandons the earlier commits of the release that nothing holds, in one jj operation, also when it runs from inside the claim's workspace, since it moves its current directory to the checkout before it removes that workspace, and names each one that something other than the release holds, with what holds it; while the release holds conflicts, it abandons none and says so. On a fork whose `ledger` is set, it releases the claim on that ledger's repository, waiting up to fifteen minutes for each of the ledger's locks and saying whom it waits for ("What it remembers", above); when it cannot read that claim, it changes nothing and exits `3`; it releases the claim after it disposes of the workspace, and when it cannot write that release, it leaves the claim and the state file as they were and exits `3`, and the next `finish` releases the claim |
| `knives track` | state which upstream pull request a branch belongs to, when inference cannot find it; when the upstream and the fork's own repository are two forge repositories, the upstream is asked, and a number it does not have is refused |
| `knives depends BRANCH [--on REQ]... [--forget REQ]...` | record that a branch cannot land before a pull request on its fork's upstream or a member branch, and say which in the record; `REPO#N` is a pull request on that fork's upstream, with no forge call; a pull request on a fork's own repository is refused, since pull requests go upstream, and a record of one an older knives wrote is still read, reported by `status` and taken back by `--forget` as it is spelled; `--forget` takes a requirement back, with `--on` corrects one, takes nothing back (exit 3) when the forge cannot say whether more member records are meant, and every machine running this knives that shares the ledger reads the same list |
| `knives notch [SUBJECT] [-m TEXT] [--disposition TOKEN]` | read the ledger or write a human note; `-m` must hold text, and an empty or whitespace-only one is a usage error (exit `2`) that writes nothing; dispositions require evidence, `--dispositions` reads terminal rulings, and `--verify` re-checks selected entries |
| `knives ledger sweep` | commit, pull and push the shared ledger; every write sends its own entries before it exits, so a sweep sends what a write could not, or pulls |
| `knives ledger migrate` | move what an older knives left onto what this one reads: the branch statements `state.json` kept, one statement entry each, and every fork's ledger directory, state keys and workspace sightings from its registry key to its upstream name; a second run changes nothing |
| `knives ledger retain [--repo NAME]` | keep each locally available recorded cut, edit and adopt reachable through immutable Git refs, pushing nothing; list absent commits without reconstructing them; default to the current checkout |
| `knives release` | plan a release, edit its membership, cut one, record one cut or finished by hand, decide a file a cut leaves undecided, or reap superseded cuts |
| `knives release cut NAME --at REV` | record a release cut outside knives as NAME's recorded cut; no commit is made. REV must name one commit with no conflict that shares history with the trunk, NAME must sort after every other release of the series (record the older name first), and every ref of NAME must name REV; a NAME no ref holds gets a local bookmark at REV; a published NAME the publish remote does not hold is refused with the commands that push it and record it again. A parent the trunk holds is never a member, REV must merge a member, and a REV that merges the series' previous release is refused. The commit is audited as a cut is, its drift measured from the release it follows, and it must carry each member of the previous cut's event and of the newest write (cut, edit or `adopt`) of the newest release the ledger records in the series, and the fix by hand of each `adopt` of any release of the series, file by file, at each file where the file's reference, the newest recorded write that holds the file with no conflict, still holds the adopt's content: REV's own tree must carry the adopt's change there, by a replay; a write that leaves a fixed file conflicted neither ends its hold nor is its reference, and a deletion is content, so a REV that holds a file the fix deleted lacks the fix; an older adopt event that names its files in its text alone holds each path of up to 16 pieces that its text may name and the adopt's own tree holds; an adopt whose commit this clone does not hold holds nothing, and the command names it; a clone that does not hold the newest write is refused and told to fetch it, and a REV that lacks a file whose reference walk stops at a write this clone does not hold is told to fetch that write where origin or the publish remote has a branch or tag at it, and else to keep the new content with `adopt`; `--allow-drop DROP` lets REV go without the one drop it names (below). REV's message is read, never written: each false line of its parent block (below) is named on stderr, and changes neither the record nor the exit. On a fixed release branch, `knives release cut --at REV` takes no NAME and records REV, a commit the publish remote holds, as the branch's cut (below) |
| `knives release cut --new-base REASON --new-base-proof LINK` | on a fixed release branch, record the publish remote's commit as the start of a new upstream base, for a fork that moved onto a newer upstream commit and rebuilt its line there. The record holds the release to no member of the old chain: none of its members is compared with one of theirs, none is named lost, and the old chain's entries are left as they are. Its own member parents are read as any cut reads them, and the next ordinary cut is held to those. It is refused unless every member parent of the release stands on a newer upstream commit than the branch's newest recorded write: the one upstream commit they all stand on must be above that write's own fork point with the trunk, and the two must differ; a member still on the old base is named. A member that the upstream trunk already holds is refused: it stands where the trunk stands, and this repository reads no line of its own, so a line of it that the release lost would be named nowhere. A release that merges no earlier write of the branch is refused: without the write it leaves there is nothing to read it against, and a file of the release that none of its members holds would be named nowhere, which an ordinary cut of such a release names. That write is an earlier recorded write, or a release of the old chain published after the newest one that no event records: a parent that holds the newest recorded write (it descends from it, is the same change, descends from a standing rewrite of it, such as a copy re-signed before its first push, or reaches a commit of its change apart from the upstream trunk, as a release made on a rewrite of it in another clone does, but never by way of a commit that write replaced with another tree, such as the cut an `adopt` rewrote, which lacks the adopt's fix: a write an event records is told so in every clone, and a fix by hand that no event records only in the clone whose operations replaced it), that the upstream trunk does not hold, and that a `record: published` note of the branch names by its full commit id (`knives notch <branch> -m "record: published ..." --evidence <full commit id>`). A tag is not enough: it is read in this clone and names no branch, so a tag on a branch stacked on the release would take that branch out of the member audit. Nor is a prefix of the id, which may name another commit, or a note whose word after `record:` is not `published` ended by the end of the text or by a character that joins no word to it: no letter, digit or `_`, and no `-` that one of those follows; a question, a `?` that comes first after it (at once or after spaces, whatever follows) or a `?` anywhere after it that no letter, digit or `_` follows, states nothing either, while elsewhere a `?` that one follows starts a link's query and asks nothing (`record: published? no`, `record: published?no`, `record: published ? no`, `record: published v1.0.0? no` and `record: published-candidate` state nothing, `record: published at https://example.test/releases?tag=v1`, `record: published! Release …` and `record: published- Release …` do); every reader of `record: published` notes reads that word so. The record reads each such parent as the old chain's end, a carrier and no member, and names it, so no release published after the last record needs a record of its own first; the proof answers for its changes as for every other change of the old chain. A parent that holds the newest recorded write and that no such note names is refused, naming it and the note with its full id, unless every path from it to that write passes through a commit the upstream trunk holds (it reaches the write, a commit of its change, or a standing rewrite of it only through the trunk's history), as for a branch made on a trunk that merged the release: such a branch is a member, as on every other cut. A release that merged the trunk and also holds the write by a path of its own still needs the note. Where the release merges other earlier writes as well as an end, the drift is read from the end that holds every one of them, whatever the order of the parents: each is a Git ancestor of that end, or a rewrite of it that changed only its metadata (a re-sign) is. Where no end holds them all, as with two ends that diverge, or an end made on a rewrite that changed the last record's tree merged beside that record, the record is refused, naming the ends and the earlier writes. Every other cut reads the drift from the first carrier, as before. A carrier is no member, so a release whose own members all stand on the new base, merged onto the old record, passes: knives cannot tell that from a line rebuilt on the new base, and the reason and the proof link stand in the record for whoever reads it. It is refused too where the composition in hand is not the publish remote's commit of the branch, where the ledger records no write of the branch, where this repository does not hold that write, where the release merges no member of its own, and on a release of plain commits on a recorded write. What stays: the refusals above, and every refusal that reads the release's own members, such as a line of one of them that the release lost, or a file that neither they nor the trunk explain. What ends is the hold on the old chain: the record says nothing of a fix by hand of the old chain that the release drops, keeps in part or rewrites to text no parent holds, and at such a file the next cut does not hold the fix either; at a file where the release keeps it whole, the next cut holds it; the proof answers for those changes. Both halves are one object, each needs the other, neither may be empty, neither may hold a semicolon, which marks off the parts of a record's text, and `--new-base` beside `--at`, `--corrects` or the historical evidence is a usage error (exit `2`). knives stores the link and judges no proof. The event says `; starts a new upstream base at <commit>; why the new base: <REASON>; proof of the earlier changes: <LINK>; the old chain's last record is <name> <commit>, which stood on <commit>`, then `; the old chain ends at <commit>, which no event records` where the release merges such an end (each end named, comma-separated) |
| `knives release cut --allow-loss REASON --expect FILE` | cut only where the losses and the composition the cut finds are exactly those of FILE, the approved packet of the review that waived the loss; the cut reads FILE once and compares in both passes, the first before anything is written; a difference in the first pass refuses (exit `3`), names the first difference and writes nothing; `--expect` without `--allow-loss` is a usage error (exit `2`); with the global `--json` and no `--allow-loss`, a first-pass refusal over losses that `--allow-loss` alone would let through prints the findings report on stdout: the packet of those findings with `approved_by` null, for the reviewer to approve (below) |
| `knives release adopt [NAME] [--why TEXT] [--allow-loss REASON]` | record the commit a release name holds now, finished by hand or re-signed, as that name's newest knives write; it reports what the commit changed against the write it replaces and how many of each member's added lines it no longer holds, and asks for `--why` for a change outside that write's conflicts; it refuses lines lost from the superseded tips that write keeps unless `--allow-loss` states the reason (below); either reason being empty or only whitespace is a usage error (exit `2`); where the commit's parent block (below) has a false line or a parent with no line, the commit is unpublished and jj's default rule does not hold it immutable, it writes the message again with a true block on a copy with the same tree, parents and change, moves the name to it and records the copy |
| `knives release decide RELEASE --at COMMIT --path PATH --evidence LINK` | record the release owner's decision, after a review rules the file correct, that PATH at the cut commit COMMIT carries the fixes by hand a cut of RELEASE leaves undecided there: one ledger event of RELEASE with the owner and email, the review as its evidence, and a `decided_files` entry that binds PATH whole, COMMIT's full id and the SHA-256 of the file's exact bytes at COMMIT, which knives reads from the commit; a COMMIT it cannot read, or a PATH that is not one regular file there, is refused (exit `3`) and nothing is written; a RELEASE that is no release of the fork is a usage error (exit `2`). It writes no commit, moves no bookmark, and decides nothing for an `adopt` or an edit (below) |
| `knives release members [REF] [--verify] [--carries REV] [--census] [--no-github]` | list a release's direct member parents, their holders and advances; `--verify` reads each member's own lines in the release and names each line it lacks, and names each false line of the parent block (below) of the release commit, and of the merge below a one-parent release, with exit `1`; `--carries REV` asks whether REV's content is carried — by REF, or by every live release and upstream trunk; `--census` asks that of every maintained branch, conditionally checks superseded releases, and reports qualified orphans |
| `knives register [DIR] [--name NAME]` | add the checkout's registry entry to `repos.toml`, or to the file a render makes it from, and print it; or print `already registered as <name>` and write nothing |
| `knives hook` | harness plumbing, not for humans |
| `knives gh` | fork-aware `gh` passthrough |

When the environment indicates an agent is running a command (or stdout is not a terminal),
the report is emitted as [TOON](https://github.com/toon-format/toon) — the same structure as
JSON at fewer tokens. `--json` forces JSON exactly; `--text` forces prose. The two machine
encodings are lossless renderings of one report.

Exit codes: `0` nothing to report, `1` findings, `2` usage, `3` something could not be
answered, or a write did not reach the ledger its fork shares.

### Timing

Set `KNIVES_TIMING=1` to write one `timing gh <repo> <duration>ms: <argv summary>` line to
standard error for every forge call. Timing is diagnostic output and does not change the report.

## GitHub CLI passthrough

`knives gh -- <args...>` absorbs the fork-routing logic of the `gh` bash shim:

* **Shim re-entry**: invoked with the `knives-gh-shim` first on PATH and no `KNIVES_GH_SHIM_DEPTH` marker, `knives gh` hands the call to that shim verbatim and does nothing else. The shim applies its agent-session rules (no keyring login, the App routing include) and re-enters knives with the depth marker and `KNIVES_REAL_GH` set, so a direct `knives gh` never runs gh on the user's own login where `gh` would not. The depth marker decides, not `KNIVES_REAL_GH`: a hand-set override with the shim on PATH still re-enters it, so the override is not a way around the shim.
* **Target resolution**: the repository of a `gh pr`, `gh issue` or `gh agent-task view` selector URL (`gh pr view https://<host>/<owner>/<repo>/pull/<n>`, `.../issues/<n>`; gh acts on that repository whatever `-R` says, so it comes first), `-R` passthrough, the repository a `gh repo view|clone|fork|edit|delete|archive|unarchive|sync|set-default` call names (`gh repo view <owner>/<repo>`, also after `--`; `gh repo fork --org <org>` routes by the organization it creates the fork in), `GH_REPO`, `gh repo set-default` markers, remote preference, and `gh api` owner extraction. Remote preference passes over a remote whose URL is a local path or a `file://` URL, as gh does, so a clone of a local repository routes by its GitHub remote. A target whose owner is no GitHub login routes nothing, and no later source stands in for it: `gh api repos/a:b/x` and `-R a:b/x` act on owner `a:b` (gh reads `-R` and `GH_REPO` as a URL or as `[HOST/]OWNER/REPO`, never as `host:owner/repo`), so knives mints no token, says so on stderr, and gh runs on its own auth (in an agent session knives refuses the call; see **Agent calls no token routes**).
* **`gh api` endpoints**: the owner of a `repos/<owner>/…`, `orgs/<owner>/…` or `users/<owner>` endpoint routes the call, before every other source. knives reads the endpoint as GitHub reads its path: up to a `?` or `#`, with each `%XX` escape of a letter, digit or `-._~` decoded. gh fills a `{owner}` or `:owner` endpoint owner from `GH_REPO` or the checkout, so such a call routes by those, as gh does. Only the endpoint names an owner, and only a `graphql` endpoint's query does (see below): a URL in a flag's value (`--template`, `-f`) or GraphQL text in a REST call's fields names none. A `graphql` call's query is the value of its `query=` field (`-f`, `-F`, `--raw-field` or `--field`); its `repository(owner:)` or `organization(login:)` names the owner, wherever `owner:` stands in the argument list, or names a variable whose field (`-F owner=acme`) does. knives skips `#` comments and string contents when it reads the query, and reads `owner` only as a whole GraphQL name (`name:"widgets"owner:"acme"` names acme). Text in a `--template`, `--jq`, `-H` or other option value names none. A typed field whose value is `@<path>` (`-F query=@query.gql`, `-F owner=@owner.txt`) is the file's text, as gh sends it, read relative to the working directory; `-f` sends `@<path>` as text. When knives cannot know the query or the owner's value, the call names no owner and routes as a GraphQL call that names none (see Node-id GraphQL calls): a value gh reads from standard input (`@-`), a file that is not a regular file knives can read, and any call with `--input`, whose file gh sends as the body, so its `query=` fields are no query. The endpoint may also be a full https URL of GitHub's API hosts, which gh sends as it is, with `GH_TOKEN`: `https://api.github.com/repos/<owner>/…` (REST, and `/graphql`, whose owner comes from the query as for `gh api graphql`) or `https://uploads.github.com/repos/<owner>/…`, in any case. Its path routes as the same path given alone does. gh 2.98 picks the token by the host as it is written, so it sends no `GH_TOKEN` to that host with a port or a trailing dot (`https://api.github.com:443/…`, `https://api.github.com./…`), nor to any other host, nor with a URL that carries a user (gh sends that user's credentials instead): knives mints nothing for such a call, and gh runs on the caller's own auth for that host. gh does send `GH_TOKEN` to a full URL of `github.com` itself, of a subdomain such as `gist.github.com`, or of a `*.ghe.com` host, and a URL of another scheme such as `ftp://api.github.com/…` is no request to GitHub's API; knives mints an App token for none of these, and routes no such call by the checkout or `GH_REPO`: only an https URL of `api.github.com` or `uploads.github.com` gets one. The same holds for a call whose endpoint is a path, and for every other command: knives mints an App token only when gh sends the call to `github.com`, as gh normalizes a host (`github.com` or any subdomain of it, in any case). gh picks that host from `--hostname`, `GH_HOST`, a repository's or selector URL's host, a fork's source repository (`gh repo fork <source> --org <org>` goes to the source's host), or, for `gh search`, `GH_HOST` alone (a `-R` filter only narrows the search). A call gh sends anywhere else, such as `gh api --hostname acme.ghe.com repos/acme/widgets`, mints nothing and runs on the caller's own auth for that host; in an agent session that does not require a token (see **Required token**), such a call routes as any other, as it did before this rule.
* **Plain http refusal**: a `gh api` call that names a plain `http://` URL, of any host, in any case, exits 1 before any token is minted, whatever token the caller holds: gh would send `GH_TOKEN` to a GitHub host, and the caller's `GH_ENTERPRISE_TOKEN` to any other host, unencrypted. Every word gh may take as the endpoint counts. A call that gh sends to the `github.localhost` family (by `--hostname`, `GH_HOST` or a repository's host), whose API gh reaches over plain http, exits 1 the same way: `github.localhost` itself and every subdomain of it, such as `x.github.localhost`, since gh normalizes a repository's or `GH_HOST`'s host in that family to `github.localhost`. A call that reaches GitHub while `GH_HOST` or `GH_REPO` names a host of that family, in any case, exits 1 too. An argument word that holds the name only as text, such as a search term or a template (`gh pr list --search github.localhost`, `gh api … --template github.localhost`), names no host, and the call runs. A call that reaches GitHub also exits 1 when gh's `hosts.yml` (under `GH_CONFIG_DIR`, else `$XDG_CONFIG_HOME/gh` or `~/.config/gh`) or any git remote URL of the checkout the call runs in names a host of that family anywhere in its text, block or flow style alike: gh may pick such a host from either (`gh auth status` checks every configured host). A call gh answers without GitHub runs (`GH_HOST=github.localhost gh version`, `gh pr list --help`). Each refusal is one stderr line that names no part of the call. Limit: knives checks the destination of the call as written. gh itself follows an HTTP redirect and, with `--paginate`, the `next` link of each page, so a server that answers with an `http://` location or link is not checked; GitHub's API answers with `https://` locations and links.
* **Flags before `api`, `search` or `co`**: gh's command finder skips leading flags, so `gh -X GET api <endpoint>` runs `gh api`. knives reads a `gh api` or `gh search` call's endpoint and owner, and expands gh's `co` alias, only when `api`, `search` or `co` is its first word. A call with a flag before it routes as any other call does (by `-R`, `GH_REPO` or the checkout), as before. One such call exits 1 before any mint: a flag before `api` and any word that starts with `http://`, in any case, since knives cannot tell which word gh takes as the endpoint. knives finds `gh auth` after leading flags as gh does (`gh --help=false auth token` is a `gh auth` call).
* **Limit, flag shapes**: knives reads `-R` only as a word of its own (`-R <owner>/<repo>`, `-R<owner>/<repo>`, `--repo`), not inside a short-flag cluster (gh reads `gh pr list -dRx` as `-d -R x`). It also does not follow a placeholder that gh fills into a full URL endpoint after knives reads it (`{owner}`, `{repo}`, `{branch}`, `:owner`, `:repo`, `:branch`; gh fills `https://api.{repo}/…` with the repository name). Such calls route as before.
* **Required token**: with `KNIVES_GH_REQUIRE_TOKEN` set to anything but empty or `0`, a call that would reach GitHub with no token exits 1 before gh runs, with one stderr line that says why and what to do: no target names an owner, the target's owner is no login, no helper gave a token (or its password is blank), the token variable gh reads is set but empty or whitespace alone (a blank `GH_TOKEN` hides `GITHUB_TOKEN`, as it does for gh; in an agent session an empty `GH_TOKEN` is routed as if unset), the call goes where gh sends no `GH_TOKEN` (another host, or GitHub's API host written with a port or a trailing dot), gh sends it to a host other than `github.com` (see `gh api` endpoints; a full URL endpoint counts only as an https URL of `api.github.com` or `uploads.github.com`), or the call is a `gh auth` command that checks a login (`gh auth status`). A call runs when it carries a token of the caller's (`GH_TOKEN` or `GITHUB_TOKEN` gh reads for its host, `GH_ENTERPRISE_TOKEN` or `GITHUB_ENTERPRISE_TOKEN` for an enterprise host, or an `Authorization` header or URL user that holds a credential: a header of a scheme alone, such as `Authorization: Bearer`, Basic's encoding of an empty user and password (`Authorization: Basic Og==`, or `Og` or `Og=`), or an empty user, holds none), or when it reaches no API: local commands (`alias`, `config`, `completion`, `help` and its topics such as `gh environment`, `version`, `--version`, `preview`, `__complete`, `gh extension list|remove|create`, `gh skill list`, `gh repo set-default --view|--unset`, `gh auth token|switch|setup-git|git-credential`), a command group named alone (`gh pr`, `gh issue`, `gh repo` and the other groups of gh 2.98, by name or alias such as `gh cs`, `gh ext`, `gh rs` or `gh at`, and the groups nested in `gh repo`: `autolink`, `deploy-key`, `gitignore` and `license`, which print their help) and help (`--help` or `-h`). For such a call knives asks no helper and mints nothing. A help flag right after another flag word may be that flag's value (`gh issue list -a --help`), so it does not count, and in `gh auth`, `gh config` and `gh repo`, where `-h` can take a value, only a last `-h` counts. A `--` right after a flag word may also be that flag's value (`gh api user -p -- --help=false` sends the request), so a help flag after it can clear help but not set it; since a `--` may be a flag's value any number of times, a `--help=false` (or another value that is not true) anywhere in the call, after any `--`, makes it no help. A call with a flag before its command is never read as local. The agent gh shim sets the variable: an agent session has no login of its own, and a call with no token gets GitHub's anonymous answers instead of a refusal that says why. Without the variable, an agent session still refuses a call with no target, with a target whose owner is no login, or with a target no helper answered for (see **Agent calls no token routes**).
* **Node-id GraphQL calls**: a `gh api graphql` call in which knives finds no owner (no `repository(owner:)` or `organization(login:)` in the query or its fields) and no `GH_REPO`, such as a mutation that takes only a node id (`enqueuePullRequest`, `archivePullRequest`), is routed by the checkout. A GitHub node id holds at most its repository's database id, never its owner, so knives cannot know whether the checkout's owner is the node's. GitHub answers a node of another owner with `Could not resolve to a node with the global id`, as it does a node that does not exist. For such a call knives copies gh's stderr through as it arrives, and when gh fails with that answer, adds one line after it: the owner knives ran the call as, the checkout that chose it, and `GH_REPO=<owner>/<repo>` as the fix (`gh api` takes no `-R`). stdout and the exit status are gh's.
* **Token export**: reads git's credential helper config for `gh-app-token` as git's credential operation reads it (so `GIT_CONFIG`, which steers only the `git config` command, does not count), asks it over the credential-helper protocol, and exports `GH_TOKEN` for the child process. The helper is the one git runs first for every path on the host: the first entry of `credential.https://github.com/.helper` after that key's last empty value, which clears every helper before it as it does for git, must be `!gh-app-token <profile>`, where `<profile>` is one plain word (letters, digits, `.`, `_` and `-`; no quotes, `$` or second word). knives matches no other credential URL, so when another helper key (`credential.helper`, the `helper` of an empty `[credential ""]` subsection, or a `credential.<url>.helper` that may match) resets the list, names a helper between that reset and ours, or names `gh-app-token` after that point, or an entry has no value, knives cannot be sure which profile git runs and mints nothing. The helper's stderr is relayed; when it exits non-zero, answers `quit=1`, or answers something that is not UTF-8, `knives gh` exits with that code (1 for the last two) instead of running gh. No `gh-app-token` helper, or an exit-0 answer with no password, leaves gh on its own auth (in an agent session knives refuses the call instead; see **Agent calls no token routes**, and **Required token**). gh holds that token for the whole call, so knives tells the helper, through `GH_APP_TOKEN_MIN_LIFETIME`, how many seconds it must stay valid: a fresh installation token's full hour for a call that watches (`gh run watch`, `gh pr checks --watch`, `gh agent-task create|view --follow`), half an hour for any other. The helper mints afresh rather than hand out a cached token with less life left.

  The helper decides the token for each owner. An owner its App covers gets that installation's token. For any other owner, a call that asks for a public read gets a read-only App token, narrowed to one public repository of an owner the App covers, where the profile names that repository: it reads public repositories and writes nothing. A call asks for that with `GH_APP_TOKEN_PUBLIC_READ=1` in its environment, which knives passes on to the helper; the agent gh shim sets it on each call. Otherwise the call gets the profile's fallback secret (a personal access token) where the profile names one, and else a `quit=1`. An owner the helper cannot serve also gets a `quit=1`, with the reason on stderr, and knives does not run gh.
* **Agent calls no token routes**: an agent session's gh config holds a placeholder in place of a login, which GitHub answers with `HTTP 401: Bad credentials`, and no login for any other host. So in an agent context (the markers **Call records** names), a call that would reach GitHub on that config token is refused before gh runs, with exit code 1: one with no target, one whose target's owner is no GitHub login, and one whose target no helper answered with a token. The message says how to name the repository, and that this is not lost access, so no broker key, person's token or `GH_TOKEN` is the fix. An empty `GH_TOKEN`, which gh reads as unset, is routed there as if unset (outside an agent session it still leaves gh on its own login). A call that sends nothing to GitHub (`--help`, a command group with no subcommand, `alias`, `config`, `version`, a help topic, `extension list`, `repo set-default --view`) and a call that carries a credential of the caller's (`GH_TOKEN`, `GITHUB_TOKEN`, an enterprise token, an `Authorization` header) run as before. In an agent session the no-target line no longer ends with "Setting GH_TOKEN bypasses App routing."
* **Limit, gh aliases**: knives expands one gh alias: `co`, which gh 2.98 writes into a fresh config as `pr checkout`. A call whose first word is `co` is read, routed, checked and recorded as `gh pr checkout` and the words after it, and gh runs the caller's own words. knives expands no other alias. gh expands an alias (`gh alias set x 'api …'`) after knives has read the call, so knives routes and checks the alias' words (`gh x`), not the command gh runs: the refusals above and the endpoint owner do not reach it. `gh alias list` prints only YAML, and a shell alias (`!…`) runs a program, so knives cannot expand them safely.
* **Watch restarts**: `gh run watch` and `gh pr checks --watch` on a token knives minted run for 55 minutes at most, since gh cannot take a new token mid-call. Still watching then, gh is ended (SIGTERM), the terminal is taken out of gh's alternate screen, a fresh token is minted, one stderr line says so, and the same command runs again; the last run's exit status is the call's, so `--exit-status` and `pr checks`' exit 8 keep their meaning. `gh agent-task … --follow` is never restarted: gh runs agent-task commands only on a device-flow OAuth login, never an App token, and a rerun `create` would submit a second task. Neither is a watch on an inherited `GH_TOKEN`. A positive `KNIVES_GH_WATCH_RESTART_SECS` overrides the 55 minutes (for tests).
* **Detached HEAD compensation**: inside a jj checkout, where git's HEAD is detached, `gh pr` subcommands get the active jj bookmark injected as their target when the call names none. Those `gh pr` calls run gh with a `git` wrapper first on its PATH that answers HEAD reads (`symbolic-ref HEAD`, `rev-parse --abbrev-ref HEAD`, `branch --show-current`) with that bookmark, or `__jj_detached__` when the working copy has none; every other git invocation goes to the next `git` past the wrapper on PATH, and that git runs with PATH cut to the entries after the wrapper, so a shim below it that scans PATH for the real git cannot pick the wrapper and exec back into it.
* **Call records**: In an agent context, each call Knives runs appends one JSON line. An agent marker such as `OMP_SESSION_ID` or `AGENTBOX_SESSION`, or the `gh-app-routes.gitconfig` include, enables recording. Each record carries the UTC start time, session and host, subcommand, safe argument summary, credential route and exit code. For `gh api` it also carries the method and path, cut at its query string and its fragment. The argument summary retains up to two words after the subcommand, one for `gh search`, and stops at flags, free text and token-shaped values. It omits request bodies and URL query strings and credentials. A URL argument is cut at its fragment as well.

  A refused single-response `gh api` call with captured output records `http_status` and the `x-ratelimit-limit`, `x-ratelimit-remaining`, `x-ratelimit-used`, `x-ratelimit-reset`, `x-ratelimit-resource`, `retry-after`, and `x-github-request-id` headers that GitHub returned. Knives scans the whole header block and saves only these values, up to 1 KiB per value. An incomplete header block or an oversized selected value sets `response_headers_truncated`. An explicit `--include` still prints the complete header block.

  `response_body` holds up to 4 KiB of selected JSON fields. For REST it keeps `message`, `documentation_url`, and `status`. For GraphQL it keeps `type` and `message` from up to four errors. If the body is invalid JSON or exceeds the 64 KiB parsing limit, `response_body_bytes` holds its byte count. Knives reads the response gh already received. Terminal output, pagination, silent mode, and verbose mode keep gh's streams.

  For a typed command such as `gh pr list`, and for a `gh api` call whose output Knives does not capture, Knives sets `GH_DEBUG=api` for gh and reads gh's HTTP trace from gh's stderr. The trace adds no request, and gh prints the `Authorization` value as blocks. Knives removes the trace before it relays stderr, so the caller gets the bytes gh writes without the variable. A refused call records the status, the same selected headers and the body fields of the first response in the trace that GitHub refused for a limit, or else of the last response. When gh colours its output (`GH_FORCE_TTY`, `CLICOLOR_FORCE`), Knives reads the trace past the colour codes and relays gh's colours unchanged. If the body the trace prints is not JSON, `response_body_bytes` holds the byte count of the printed body. Knives asks for the trace for `api`, `cache`, `gist`, `issue`, `label`, `org`, `pr`, `project`, `repo`, `ruleset`, `run`, `search`, `secret`, `variable` and `workflow`. Knives never changes a `GH_DEBUG` or `DEBUG` that the caller set. When the caller's value holds `api`, or for `gh api --verbose`, Knives reads the trace and relays it unchanged.

  The class comes from GitHub's response: the type or message of each GraphQL error or the REST `message`, then the `retry-after` and `x-ratelimit-remaining` headers. Without a response, gh's line names the class only when it names an HTTP status. A line with no status that names a limit gives `unknown`, because gh joins the messages of all GraphQL errors with `, `. `refusal` can be `primary`, `secondary`, `graphql`, or `unknown`. Successful calls record a null `refusal` and `http_status`. `gh auth` inherits stderr directly.

  A refusal without a response records `refusal_stderr` up to 4 KiB and the `http_status` that gh's line names. It writes `rate_limit_headers` as null and sets `response_headers_unavailable_reason` to the cause: `gh's trace shows no response to this call`, `gh's trace shows no response: the request failed before GitHub answered`, `gh's trace shows overlapping requests, so no response is attributable`, `gh's trace of the request is too long to read`, `gh's trace outgrew what knives holds back`, `gh's trace ended inside a request`, `gh api printed no response knives could read`, or `gh typed command exposes no response headers` when Knives did not ask for the trace. A GraphQL refusal of a typed command also records `rate_limit_resource` as `graphql`.

  The trace has limits. gh prints a text body without a prefix: a body line that is exactly gh's closing line (`* Request took <duration>`) ends the request early, and the body lines after it reach the caller. A line gh writes while a request is open is held and dropped with the trace; of the commands Knives asks the trace of, none writes one, and Knives does not ask it of `gh release`, whose `verify` writes debug lines of its own while its requests are open, or of `gh status`, which can print its error while a request is open. After gh's `error connecting to <host>`, Knives holds up to 8 lines and drops them only when gh's advice line follows them, as it does after the resolver's error that gh prints while debugging; otherwise they reach the caller. A `[git ...]` line whose arguments hold a newline reaches the caller. An unended trace reaches the caller in full. After 16 MiB of held stderr, Knives relays the rest as gh writes it, with the trace.

  For environment authentication, `token_source` names the selected variable. GitHub.com and hosted GitHub Enterprise use `GH_TOKEN` before `GITHUB_TOKEN`. GitHub Enterprise Server uses `GH_ENTERPRISE_TOKEN` before `GITHUB_ENTERPRISE_TOKEN`. The other sources are `gh_config` for gh's configuration or keyring fallback and `authorization_header` for an explicit API header or credentials in the API URL. App routing records the helper `profile`, repository `owner`, and token kind: `installation` for an App token, the read-only token of a public read included (that one spends the budget of the installation that owns the repository it is narrowed to, not `owner`'s), and `fallback` for a profile's fallback secret. Knives scrubs the values of `GH_TOKEN`, `GITHUB_TOKEN`, `GH_ENTERPRISE_TOKEN`, `GITHUB_ENTERPRISE_TOKEN` and the minted token, token-shaped values, URL userinfo and query strings, and echoed request values from stored response fields and diagnostics.

  Read the JSON lines from `<UTC day>/<host>.jsonl` under the first applicable directory.

  1. `KNIVES_GH_CALL_LOG_DIR`
  2. `$AGENTBOX_DURABLE/knives/gh-calls`
  3. `/mnt/durable/$USER/knives/gh-calls` when it exists on the host and `AGENTBOX_DURABLE` is unset
  4. `$XDG_STATE_HOME/knives/gh-calls`, with `~/.local/state` as the default state directory

  For a UTC day in an explicitly configured log directory, read receipts with `jq -c 'select(.refusal != null or .http_status == 401 or .http_status == 403 or (.http_status == 200 and has("response_body")))' "$KNIVES_GH_CALL_LOG_DIR/$day/"*.jsonl`. Treat an unidentified limit as unknown. The files stay on the machine. Signal handlers record the status and refusal observed before SIGTERM, SIGINT or SIGHUP ended the call. SIGKILL leaves no record. The receipt writer leaves the command's output and exit code intact even if the file cannot be written.

Use `--` to separate Knives' options from the arguments to `gh`.

The routing table stays in gitconfig (`gh-resolved` markers, credential helpers). Knives reads it, does not own it.

Escape hatches:

* `KNIVES_GH_BYPASS` on the shim bypasses `knives gh` entirely; a direct `knives gh` reaches the shim first, so the bypass holds there too.
* `KNIVES_REAL_GH` points `knives gh` at a specific real `gh` binary on the shim's inner pass. A value that is itself a marker-bearing shim is ignored in favor of the PATH scan — a poisoned override must never re-enter the shim — and setting it does not skip the shim re-entry above.

## Release workflow

A release is a flat octopus merge of feature and fix branches, and its parent set is its membership: a branch is in the release exactly when the release has its parent. The upstream base is never a direct parent — every member forks from it, so it is reachable through each of them, and there is no role to classify. Membership changes only through stated edits. `knives release include` adds one parent, `knives release drop` removes one (and, when no remaining member's history carries the dropped parent, says once the release is written whether it lost that content or kept exactly the content it had), and `knives release advance` moves member parents to their branches' current tips — refusing outright, rather than silently deduping, if the same branch would replace more than one parent, and accepting `--from <old-sha>` to name one branch's old parent directly when a `jj duplicate` rebuild has left it with no ancestry back to the commit it replaces. A drop requires `--why`, the reason recorded on the release; it must hold a reason, and one that is empty or only whitespace is a usage error (exit `2`). `knives release rebase` moves the composition onto a newer upstream commit, the equivalent of `jj rebase -b <release> -d <target>`. Each member's commits that the target's history does not hold move, with their bookmarks. A member that the target's history holds does not move. Bare, it targets the first upstream trunk commit that contains every merged pull request, then drops the members whose landed branches carry nothing more (`--no-drop` keeps them); with nothing merged it asks for a commit. A flat release has no base parent, so the target reaches it only through a parent on the target: a member, or a carrier (an earlier write of the release). The drop does not keep the carriers, so a carrier on the target does not count. So where no member that stays is on the target, the drop keeps the landed members that are, and says why. Where none is, it drops nothing and exits `3`. When the move leaves the rebased tip of a member conflicted, the rebase names that member, by its branch or by its short commit id, with its conflicted files, and exits `1`. The member stays in the release: resolve it on its branch. The report that ends the command names it: the rebase's own, or the landed drop's when the drop writes. That report says `no conflicts in this release` only when neither the release nor a moved member holds a conflict. A conflicted release with no conflicted member still exits `0`. A landed drop that refuses exits `3`, also when a moved member is conflicted. A rebase that moves nothing, because the release already contains the target, names no member. Each edit duplicates the release onto the changed parent set, and keeps a resolution only where the same conflict comes back, as git rerere does. Where the plain merge of the release's own parents, its carriers left out (what `jj new` of them holds), leaves a conflict in a file, the release's own content there is its resolution, whether or not an adopt recorded it. The edit keeps that resolution where the plain merge of the new parents leaves the same conflict there, by conflict identity (below). So an included member that leaves the file as its merge base has it keeps the resolution: its side cancels with that base in each region of the conflict. Two other kinds of file keep what the duplicate writes in them. One is a `CHANGELOG.md` or `RELEASE_NOTES.md` whose conflict the release-log union joins: it is left to the union. The other is a file whose every conflict hunk the release still leaves open, with the sides it had. Elsewhere the edit writes the file as that plain merge, with or without a conflict, and names the file where that changed it: `<repo>: <path>: written as the plain merge of the new parents (the resolution answers another conflict), with no conflict` (or `which leaves a conflict`). Where the release had also changed lines outside that conflict, a second line says the hand change was not carried. The edit still exits `0`. So a drop or an advance of the member whose version a resolution took keeps the other members' lines, and a conflict that changed is left for a person to resolve and adopt. Before an edit writes anything, it checks what it would write. For each remaining member, it reads each line of the member's own change at the line's place in three versions of the file: the written one, the release in hand, and the plain merge of the new parents. It reads no line of a member that the trunk holds on its first-parent line where no other parent gives that member a base (below). A conflict counts as text there, with its markers. A line counts as lost when the written file lacks it away from any conflict, the release in hand holds it or holds it at a conflict (or the edit brings it in), and the plain merge holds it or holds it at a conflict. Then the edit writes nothing and exits `3`. It prints `<repo>: refusing to write <release>: <path> would lose <member>'s lines; nothing written`, each lost line, and the remedy: run the edit again with `--allow-loss <reason>`, put the named lines back by hand, and record that with `knives release adopt <release> --why <reason>`. A line at a conflict that the edit leaves is not counted: that conflict is reported for a person, as before. `include`, `drop` and `advance` take `--allow-loss <reason>`. An empty or whitespace-only reason is a usage error (exit `2`). With it, the edit writes what the check refused, prints `<repo>: <path>: <member>'s lines lost by this write (--allow-loss)` with each line, and exits `0`. Its ledger event records `; lost: <path> (<member>: <n> line(s))` for each path and member, then `; why lost: <reason>`, after the delta. Where nothing counts, the flag changes nothing. After the check's lines, for each member that the trunk holds on its first-parent line, the edit names the base that it read the member from, or says that it read no line of it. A conflicted release log can hold `## [Unreleased]` more than once, and then its `[Unreleased]` section holds no line. An entry that the union joined into another list can then read as lost although the file still holds it, so check the named lines before you put any back. `knives audit` does not read `; lost:`. `knives release cut` names a new cut of the composition in hand, verbatim: nothing joins, nothing advances, and a branch created since the last release enters through `include`, never by existing. Only the first cut, with no composition to carry, starts from every branch.

Knives compares the conflict regions in the old and new parents' plain merges. Jujutsu splits text against the first base term, so Knives compares the set of readings with each distinct base first. It compares each reading's regions in file order, including the surviving bases and sides and the executable bit. Virtual-base labels and marker syntax are not file text. A non-text conflict is compared as a whole; so is a reading with no unresolved hunk.

For each side, Knives also compares the bytes, deletion points and whole-value kind that two or more members contributed. It reads that attribution from Jujutsu's merge, one step at a time, so two independent members can still count twice when Jujutsu shows their shared side only once. If a drop changes three contributors to two, the edit writes the new conflict even when the displayed sides are unchanged. A change from zero to one does not change the identity.

When the conflict identity matches, Knives re-applies a regular-file resolution to the new merge's resolved text. It puts a matching placeholder in each corresponding conflict region and uses a three-way merge to carry the hand resolution and any edits outside the regions. If the release left part of the conflict open, it re-applies each term separately. Knives keeps Jujutsu's duplicate instead if it cannot reconstruct matching text partitions, if either has a virtual base, or if re-applying a term conflicts.

If a conflict with the same text moves across unchanged lines, Knives writes the new conflict instead of reusing the answer at the old location. If a file/directory conflict replaces a whole directory, Knives writes the plain merge at that directory and reports any hand edit it cannot carry, including changes to clean siblings.

An `advance` that replaces a member's old tip with a tip built on it also checks the old tip's own lines, which the new tip's change does not hold where the new tip rewrote them. It reads them as the composition gate reads a recorded member: from the old tip's base, against the written release, each carried forward where the effective listing reference below already lacked it. Each line left is lost as above, named under `<member>@<old tip>`: without `--allow-loss` the advance writes nothing and exits `3`; with it, the event records those lines as `; lost: <path> (<member>@<old tip>: <n> line(s))`. The event keeps every old tip this pass reads in its `loss_references`, whether or not it records a lost line. A path the advance leaves conflicted is left for a person; the next `adopt` reads these tips against the resolution. A tip the pass does not read, as under `advance --from` with a new tip that does not hold it, gets no loss reference. A loss reference adds no membership or parent. A supersession-dependent lost member can retain its existing kept-member evidence role. If the shared rule below leaves the listing unread, the advance writes nothing, exits `3`, and names that write and its fetch by knives' own fetch (``fetch <commit> with `knives sync`, then run the advance again``), whatever `--allow-loss` gives.

Absent listing writes follow the shared [stand-in and same-name published supersession rule](skills/using-knives/references/releases.md#an-absent-listing-cut). All content-reference readers use that rule and its limits.

A release commit's message names its parents in a parent block. Its first line is `release: <name>` and its second is empty; the block is the lines after them, up to the next empty line. knives writes lines `parent <full commit id> from <source>` there: a series' first cut one for each branch that holds a parent, its source that branch, so two lines where two branches hold one parent, and every other write one for each parent, its source a branch that holds it. A parent no branch holds gets one line whose source is the trunk ref that reaches it or its own 12-character id. Where `adopt` writes the line of a parent that is an earlier write of the name (a carrier, below), its source is `<name> earlier write (carrier, not a member)`. A paragraph after the block, such as what an edit changed, is not part of it. One `\r` at a line's end is dropped, then its trailing spaces and tabs, so a line of only spaces ends the block. A parent line is a line of the block that starts with the word `parent`, with no blank before it and a space, a tab or nothing after it. It is true where it reads `parent <id> from <source>`, its words parted by spaces or tabs, and its id is one of the commit's parents, compared whole: a prefix, or the id in another case, names no parent. Its source is not checked. Any other block line is no parent line. A message whose first line does not start `release: `, or that has no empty second line, has no block. The block records where each parent came from; the parent set, not the block, is the membership. jj keeps a commit's message when it writes a commit again, so a member rewritten in place under a release leaves a line that names a commit that is no parent. Three commands read the block against the commit's parents, each as its section below says: `adopt`, `members --verify`, and a cut that records a commit without making one (`cut NAME --at REV`, and a fixed release branch's cut of its published commit or of `--at`'s). `knives sync` and `knives audit` do not read it.

Every release write resolves one kind of conflict itself. Where a `CHANGELOG.md` or `RELEASE_NOTES.md`, in any directory, conflicts only because each side inserted its own block at the same place, the write keeps what each side inserted, with the blocks the release already had below the blocks the write brings in. At most places it writes each block whole, byte for byte. In a file with one `## [Unreleased]` heading, inside that section, where every block is plain `### ` lists, it joins lists: for each `### ` heading, the lists of the last block that has the heading stay as that block wrote them, and every other block's lists of that heading join its first one, each entry line byte for byte. So the heading is written once, unless that last block holds it more than once. Where a place is not plain lists in a file's one `[Unreleased]` section, the write prints a line that names each `### ` heading that two of its blocks leave in one section there, for you to join by hand; that line does not name a heading that one block holds more than once. It names each such file with the first line of each block, and its ledger event lists the files. knives never renumbers, so two blocks that claim one version stay as their members wrote them. A conflict in which a side changed or removed lines another side kept, every conflict in another file, a renumber and a repair of the composition stay a person's. So does a side's inserted block with no final newline that something else would follow. Written verbatim, its last line would run into the next line, and the write never adds a byte to keep them apart. Such a block is unioned only where it ends the file. The content checks (the audits of `release cut`, its composition gate and `members --verify`) read a member by its own lines (below). A non-blank line that a member added to a `CHANGELOG.md` or `RELEASE_NOTES.md` is held wherever the line diff puts it, when the release's file has exactly one `## [Unreleased]` section and that section holds the same line, trailing whitespace aside. So an entry that the union joined into another list still reads as carried. A line that only a released section holds is not held this way. In a file with no `## [Unreleased]` heading, or with more than one, a line is read as in any other file.

After every release write (`cut`, `cut --at`, `include`, `drop`, `advance`, `rebase`) and every `adopt` that records a tree, knives reads each `CHANGELOG.md` and `RELEASE_NOTES.md` in the release's tree, whether the command changed it or not. It skips a file that is still conflicted and a file with no single `## [Unreleased]` heading. For each `### ` heading that the `[Unreleased]` section holds more than once, it prints one line, once for each file and heading: ``CHANGELOG.md: [Unreleased] holds `### Added` twice; knives changed no line for it; join them by hand before you push``. The line says `twice` for a heading held twice and `N times` for one held more often. A command prints these lines once, for the release its last write left. When a step after a write fails, the command still prints them for that write, then reports the failure. It also names a heading that the left-twice line names inside that one `[Unreleased]` section. knives changes no byte for it. A clean merge can leave such a heading: a member's own new `### Added` block above the release's `### Added` list merges with no conflict. Join the lists by hand, then record the release with `knives release adopt --why`.

A person finishes the rest on the release commit itself, then runs `knives release adopt [NAME] [--why TEXT]`. It records the commit the name holds now as the name's newest knives write: one `edited` ledger event, which `audit` and every reader of edit events already read. It matches the commit to the newest recorded write whose parents equal the commit's parents, carriers left out on both sides, each parent matching as the recorded commit or a visible rewrite of it. It measures the commit against that write rebuilt on the commit's member parents (the write itself when the commit equals an older recorded write), so a member rewritten in place is no change of the commit's own; where this repository does not hold the write or its event carries the `; unchecked:` mark, it measures against a fresh merge of the member parents with the release-log union. It reports the files resolved by hand; the files changed beyond the baseline's conflicts, which need `--why`; and, for each member and changed file, how many of the lines the member added since its fork point the commit no longer holds. It reads a member that the upstream trunk contains from where the trunk took it in (below). A `--why` must hold a reason: one that is empty or only whitespace is a usage error (exit `2`), refused before anything is read or written. It records first, then exits `1` only when it measured against a recorded write, never against a fresh merge, and found a member's added line lost from a file the baseline left without a conflict that is not a release log, or none of a member's blocks left in a release log or a conflicted file; a block cut down there is reported and exits `0`. It refuses (exit `3`, nothing written) a commit that still has conflicts, one a workspace has checked out, a parent set no recorded write matches, on a fixed release branch any commit while the publish remote's commit of the branch is a release that no event records (below), and a hand edit of a published release that the publish remote does not hold. For that last one it prints the published remedy: the edit is redone under a new dated name, and the old name is forgotten, never deleted ([the `using-knives` skill's release-adopt reference](skills/using-knives/references/release-adopt.md#the-published-remedy) has the steps, and the new cut's expected exit `1`).
Where the commit changed a file, the `adopt` event also carries `fix_files`: one `{path, change}` record for each file of its fix by hand, each path whole. `change` is `resolved` for a file resolved by hand, or `beyond` for a file changed beyond the baseline's conflicts. The composition gate reads that list before the event's text. An adopt event that an older knives wrote has none.

`adopt` also reads each superseded tip O that the write W it replaces keeps in `loss_references`. It reads O's own lines from O's base against the adopted tree, carrying forward lines W already lacks. Each loss reference W keeps is read exactly once: a member parent of the adopted commit by the adopt's measure of that member, a member W keeps through its inherited predecessor against its listing reference, and every other one as a tip, including one whose rewrite the adopted commit merges and one with no base. Over an unchecked or absent W, the measure counts a member parent's lines against the automerge and charges none, as for every member parent there. A tip that the trunk contains and the adopted commit's parents reach has no change of its own to read, and the adopt says so (for a member parent, in the base lines it prints when it records). A tip this repository does not hold refuses the adopt, which writes nothing.

At a path W leaves conflicted, W alone proves nothing. Resolve O's listing reference strictly before W by the [shared rule](skills/using-knives/references/releases.md#an-absent-listing-cut). Carry a line forward only where the effective held reference lacks it too, and neither W's merged content outside its conflict regions nor any side a region adds holds it. A region's bases do not count. Where the regions or the effective earlier reference cannot be read, nothing is carried forward at that path.

Each remaining lost line refuses the adopt (exit `3`, nothing written), naming each line. `adopt --allow-loss <reason>` records them as `include --allow-loss` records a loss: `; lost: <path> (<member>@<old tip>: <n> line(s)); why lost: <reason>`. Its reason must not be empty or only whitespace, and is separate from `--why`. The adopt keeps each such tip in its own `loss_references`, also when it replaces another adopt. The next cut reads O against the adopt and charges none of those recorded lines again. A loss reference adds no membership, and `--allow-drop` never states its lost lines.

`adopt` refuses a name the ledger records no cut or edit of, such as a release cut outside knives: it has no write to replace. `knives release cut NAME --at <commit>` records such a release first (below), or a knives write over it does.

Until that record exists, the release in hand is unrecorded: its tree differs from the tree of its matched recorded write rebased onto the release's parents, carriers left out. While it is, `cut`, `include`, `drop`, `advance` and `rebase` refuse (exit `3`), write nothing, and name `knives release adopt <name>`, which asks for `--why` only for a change outside the conflicts. Where knives cannot check the release in hand — this repository does not hold the matched write, no recorded write matches the release's parents, or the ledger records no write of its name — the write goes ahead. It prints one line that says knives could not check the release, why, that knives did not fetch, and what records it, and its ledger event ends with `; unchecked: <reason>`: `W absent`, `no match` or `no record`. A cut still runs its composition gate, which refuses while this repository does not hold the newest recorded write of the series. `audit` notes such a write. A release that is a marked write, or a jj rebase or metadata rewrite of it, stays unchecked: a write over it goes ahead and carries the mark on until `adopt` records the release. A release that carries a change by hand on top of a marked write that this repository holds, such as a conflict resolved by hand, is unrecorded: every write refuses it until `adopt` records it. A release whose every parent is an earlier write of it has no member to compose, so every write refuses it, with a remedy by state. A release that equals any recorded write of its name, or a copy of one with the same change id, parents and tree, is recorded, or unchecked where that write is marked. A release whose name has no recorded write at all is never refused, unless its every parent is an earlier write of it, so a fork whose ledger predates knives is not blocked; a write over it is marked `; unchecked: no record`, and `adopt` records the name that write wrote.

A release re-signed or metaedited after a knives write, by `jj describe`, `jj sign`, `jj metaedit` or a push that signs, keeps that write's change, parents and tree under a new commit id. Run `adopt` on the machine that re-signed it, after the last rewrite, while that write is unpublished. It records the new commit, the one that is pushed, in one event that holds no fix by hand, and it says which commit it recorded. Another machine on the same ledger then reads the release as recorded once it has fetched it. Without that `adopt`, the ledger names only the old commit, which no other machine holds: there `audit` reports `could not compare` and `release-drift`, and the next cut is refused. Where pushes sign, publish in the order [the `using-knives` skill's release-publishing reference](skills/using-knives/references/release-publishing.md#publishing) gives under "Publishing". That `adopt` changes no content, so a tag on the new commit, or a publish remote that does not hold it yet, does not refuse it. Conflicts that the knives write left do not refuse it either: they are that write's own. It still refuses a commit that a workspace has checked out. The write is published when the publish remote holds the recorded write (its old commit id), a tag is on that commit, or a `record: published` note names that commit, for every release scheme, a fixed release too. Then the `adopt` prints `nothing to adopt`, exits `0` and writes no event: recording the new commit would make every other machine wait for a push that moves a published name. Where the newest event of the name is marked `; unchecked:`, `adopt` reads the commit, the write itself or a new copy of it, as any release knives could not check: it checks it as any hand edit, so it may refuse it (with the published remedy, say), and otherwise it measures it and records it, which ends the mark. Otherwise an `adopt` of the newest recorded write itself writes nothing and prints `nothing to adopt`, unless the write's parent block is not true, the write is unpublished and jj's default rule does not hold it immutable (below).

`adopt` also reads the commit's parent block (above) against the commit's parents. Where a line is false, or a parent has no true line, and the commit is unpublished and jj's default rule does not hold it immutable, it writes the message again before it records. The new message drops each false line, adds one line for each parent that has none and, where the old first line does not start `release: `, the first line `release: <name>`, and keeps every other line; `knives release adopt --help` gives the rule line by line. This holds for a re-signed or metaedited write too, and for the newest recorded write itself, which is otherwise nothing to adopt (above). A second `adopt` then finds nothing to adopt. While a workspace's working copy rests on a commit on top of the commit, the rewrite would move that working copy, so `adopt` refuses (exit `3`, nothing written) and says to run `jj new 'trunk()'` in that workspace first. The commit is published when the publish remote holds it, a tag is on it, or a `record: published` note names it. A published commit, and one that jj's default rule holds immutable (a tag on a commit above it, say), keeps its message: `adopt` records it as it is, or finds nothing to adopt where it is the newest recorded write itself or a re-signed or metaedited copy of a published one, and names each false line on stderr with the reason. Its exit is the one it gives without that line.

A push made a fast-forward of the release's published position — the release rebased onto its own parents and `<release>@<publish remote>`, its tree then put back with `jj restore` — gives the release an earlier write of itself as one more parent: a carrier. A carrier is any parent the ledger records as a cut or edit of the name, a visible rewrite of one, a commit whose change id a recorded cut or edit event of the name names (a pushed copy keeps its write's change id), or a parent a recorded event of the name lists as `<name> earlier write (carrier, not a member)`, a label that `adopt`'s record of the fast-forward parent it took writes, and an `include` over a recorded release of plain commits for that release (below); it is never a member. The publish remote's commit of the name is a carrier only where it is one of those, where the ledger records no write of the name at all (a fork whose ledger predates knives), or where it is a commit made on top of the release, every parent of it one of those (a resolution pushed on top of a write); a release published by hand that no event records, of a name the ledger records writes of, is none. `knives release adopt` accepts it, the plan and `members` label it `<name> earlier write (carrier, not a member)` and count it as no stacked member, and every write that composes from the release's parents (`include`, `drop`, `advance`, `cut`, `rebase`) leaves it out: the release is first written again on its other parents with its own tree, so whatever it resolved over the carrier becomes its own change and carries forward. Each push adds one carrier and the next write leaves it out, so carriers never pile up. The fork runs `knives release adopt` after the fast-forward rebase and before the push, so the ledger's newest write is the commit the push publishes, and pushes that commit with a plain `git push`, never `jj git push`, which moves the remote branch whenever it is still where jj last fetched it, a sideways or backward move included. A write then hides, in the same operation, each head it leaves that nothing holds (no bookmark, working copy, tag, or remote ref other than the name's own tracked ref on its publish remote) when that head is an earlier write of the name or a commit whose newer version is still visible, and names each one; so a carrier a write leaves out stays hidden behind its publish ref. Any other head it leaves, such as a member with no bookmark, stays visible for audit to report. While the written release carries conflicts it hides nothing.
Without that `adopt`, nothing records the pushed commit: another machine's next edit over it is marked `; unchecked: W absent`, and its next cut is refused until it holds the newest recorded write. A push that git refuses after `adopt` leaves a recorded write that the fork lacks, and `audit` reports `release-drift` for it until the next write or `adopt`.

On a fixed release branch whose ledger records a write, `include`, `drop`, `advance`, `rebase` and `adopt` refuse (exit `3`, nothing written) while the publish remote's commit of the branch is a release that no event records, such as one published by hand: the fast-forward recipe over it would make it a parent of the next write, whose record would leave it out, so the ledger would never hold that release and its writes would no longer read in the order of their history. The refusal names that commit and `knives release cut --at <commit>`, which records it first (below); then run the write again. The publish remote's commit is not refused where it is a carrier (above): a recorded write, a rewrite or pushed copy of one, a commit of one parent made on top of the release that no tag and no `record: published` note names, or a merge whose every parent is one of those, such as a released merge of recorded writes, which `adopt` refuses as a release whose members match no recorded write. A commit of one parent made on top of the release that a tag or such a note names is a release of plain commits, which a cut records (below), so it is refused until then. A plain `cut` is not refused by this: it is what records the publish remote's commit.

One branch is the release member, and the upstream pull request head unless the two need
different bases; there is never a second copy in the release lineage. New branches fork from the release's shared base (`knives start` puts them there,
or on the fetched upstream trunk when no release exists) and are linear past it, so a new branch
composes into the release without forcing a rebase; an existing branch is continued from its tip,
and a name that exists only on upstream is still a new branch here. Moving the composition to a newer trunk is
`knives release rebase`, a decision of its own. When a branch is rebased onto a newer trunk,
`advance` still recognises it as the same member by change id, which `jj rebase` keeps. A
branch that does not compose into the release means the release is behind: move the release,
never mint a "release-lineage" sibling of the branch on an older base. A member whose own
history carries a release merge (one a release ref names, or one the ledger records knives
writing) that no other member carries, or a merge bringing in a line the rest of the release
lacks, is reported as `stacked-history`, and the plan stops calling the cut `flat`. A merge
whose side parents the release already carries brings nothing but the member's own line:
`include` takes such a branch beside the members it merges, a named `advance` takes one that
continues a member (the one the last event recorded under its name, keeping the others it
merged), and both name the merge. The members of the release in hand are its member parents
and each member that the newest recorded write at the release's commit keeps without merging
it, as the record of a release that merges one member onto its carrier keeps the carrier's
recorded members (`; keeps <n> recorded member(s) it does not merge`), which the release holds
through that carrier, where a carrier of the release holds it in its history (for the record of
a release of plain commits, its carrier), the release's base does not hold it, and no member
parent of the release stands for it as a rewrite. The release's base is the trunk commit its
members are read from, its shared base with the upstream trunk tip, the one base that the
composition gate reads too, and every reader of the members reads it. A kept member that the
base holds has landed and is no member; one that upstream merged after the base stays a member
until a rebase moves the base past it, as a member parent does; and one that a member parent
rewrites (the old commit of a member whose rewrite a
release published by hand merges onto its carrier) is read as that member parent. A release
that no event records yet, such as one published by hand as a merge of one member onto its
carrier, has no record: each member that a carrier's write lists is a kept member of it by the
same tests, where it is not still removed (the newest recorded write is that carrier's, or
lists it too), and none of them is a member parent. Every reader of the release in hand reads
such a kept member as it reads a member parent, the drop rule included (below). `include`,
`advance` and the plan's note on a local branch measure a branch
against every member: a branch whose merge joins a kept member is included as one whose merge
joins a member parent is, and one whose merge brings in a commit that no member and no trunk
position holds is still refused: the refusal lists the commits the branch brings past the
trunk and every member, which are the commits the release does not carry, and so no commit of
a kept member. `drop` and `advance` find a kept member as a member, a bare `advance` names one
whose branch moved, `include` of a branch that moved past one points at `advance`, `rebase`
moves it with the member parents, and the plan lists it among the members. Every edit over
such a release, `include` of a new member among them, composes every member afresh, the kept
ones among its parents, measured against them, and keeps the release's own change over them,
what it resolved over its members; its loss check reads a kept member's lines as any member's.
The new commit does not descend from the published one, so its push takes the fast-forward
recipe. Where the record keeps no member beyond the release's parents, or no event records the
release, its members are its member parents. A fork that lands each branch on its release, as
one merge
of the release and the branch's own line, builds its next release of those landings, and each
landing holds the release merge it landed on by construction. Where other members carry every
release merge a member holds (a carrier, above, is no member and counts for none of them), the
member is measured past what they carry: a landing that brings one line of its own is
expected, the plan does not report it, and `include` takes it;
a merge there that joins two or more lines none of them has, as a landing built on another
landing the release does not carry, is `stacked-history`, and the detail names that merge and
lists every commit the member brings. A member that is itself a release merge (one a release ref names, or one the ledger records)
is never read as a landing, so a release that knives reads as a member of the next one is
still reported.
`knives status`, `knives preflight` and the first cut have no release in hand and measure past
the trunk alone, so they still report a landing: a pull request opened from it carries the whole
release it landed on.

`knives release members --verify` reads each member's own lines in the release, against the
release it replaced (in a dated series the newest of our releases named before it, never a later
one; on a fixed branch the branch's release in hand, for a commit with no recorded write): a line
that release also lacked, of a member it holds, is carried from it, and the member's row says so.
A member built on a release, a landing among them, starts at that release, so it answers for
everything its first-parent line holds over it. A member whose every lost line a member built on
it changed again (a line it added that the later member rewrote, or one it removed that the later
member put back: the commit the two share holds the member's version, and the later member's tip
does not) reads unresolved: the row names those members and the lines, and the exit is `1`. A
line that only the release, or a member not built on it, changed stays missing. A text file the
member changed that the release no longer holds at its path reads missing (`absent from the
release`): no other file is read in its place, so a move another member made is the member's
review to judge. A release whose commit is a hand edit on top of its cut is verified through the
cut's members, with a note that says so.
`--verify` also reads the release commit's parent block (above) against its parents. Where it
reads the members of the merge below a one-parent release, it reads that merge's block against
the merge's parents too; no commit between the two is read. Each false line is a row that starts
`!! the message of <commit> holds` and quotes the line. Where the release commit holds one, a line
below says that `knives release adopt` writes its parent lines again where the release is
unpublished and jj's default rule does not hold it immutable; where the merge below holds one, a
line says that `adopt` writes only the release commit's lines, never the merge's. A false line is
a finding (exit `1`); a problem still exits `3`. A parent with no line is no finding here. With
`--json`, `false_parent_lines` lists each false line as `{commit, line}`, with the full id of the
commit whose message holds it. The field is always present, and empty without `--verify`.
`knives release members --carries REVISION` compares the revision with every live release and the
upstream trunk. `knives release members TARGET --carries REVISION` asks exactly one target.
`knives release members --census` asks that of every maintained branch.

Against a release, `--verify`, the audits of `release cut` and its composition gate read a
member by its own lines, and so do `--carries` and `--census` for a tip that the release reaches
(below). Its own change is the diff from its fork point with the
upstream trunk to its tip. So the upstream commits after that fork point are not charged to it,
however far the trunk has moved, and members that fork at different trunk commits are each
measured from their own fork point.

A revision that the upstream trunk contains is its own fork point with the trunk, so its change
is read from another base. A release that reaches the revision carries it. Otherwise the base
depends on how the trunk took the revision in:

* Upstream merged it by a merge commit, also through another branch: the base is its fork point
  with the first parent of that merge.
* Its tip is on the trunk's first-parent line, as after a fast-forward or a direct push: the
  history does not record where it began. The base is the newest commit of that line below the
  tip that a parent of the release holds. That base charges the revision with each trunk commit
  between the base and the commit where the revision began.

The composition gate does not read a recorded member that the trunk contains, that the release
does not reach and that is no member of the release in hand (above). It counts that member as
dropped. A member of the release in hand that upstream merged after its base is read as any
member is. The check of `include`, `drop` and `advance`
and the measure of `knives release adopt` read a member that the trunk contains from these bases
too, although the release holds it as a parent. On the trunk's first-parent line its base comes
from the other parents: the newest commit of that line below the member's tip that another parent
holds, where that parent does not hold the tip. The output names that base. Where no other parent
gives a base, the check and the measure read no line of the member, refuse nothing for it, and
say so.

The change is read with no rename detection: a rename is the deletion of the old path and the
addition of the new one. The release carries the member when all of these hold:

* The release holds each non-blank line that the member added.
* The release does not hold again, at the place where the member removed them, all the non-blank
  lines of a hunk that the member removed. Nor does it hold again there any line that the member
  removed and that holds a letter or a digit, whatever it holds of the lines around it. A line of
  punctuation alone (`}`, `},`, `);`) counts only with its whole hunk: another change's new code at
  the same place ends in such lines too.
* Where the release changed a line that the member added or changed, it holds the line by its
  words. It holds at least one of the line's words and every word that the member's change added
  to it. It does not hold again, at that line, all the words that the member's change removed from
  it. A line that the member changed only in whitespace is held only where the line diff keeps it
  byte for byte.
* A text file that the member adds with no non-blank line is held where the release has a file at
  that path. A file that the member deletes is held where the release has no file there. The
  executable bit of a file that the member adds, or whose bit it changes, is held where the
  release's file has the tip's bit.
* A path that is not text (a binary file, a symlink or a submodule) is held where the release holds
  there what the member's tip holds. A text file that the release holds as a binary file is lost
  whole.
* A line that the member added to a `CHANGELOG.md` or `RELEASE_NOTES.md` is also held by the
  release-log rule (above).

Unless the release-log rule (above) holds it, a line is followed by its place in the file, not by
its text. The survival diff is the line diff of the member's tip and the release. A line that
another change moved, word for word, to another place in the same file is lost where that diff
deletes it at its old place: the same text at the new place does not hold it. Where the move falls
inside a range that the survival diff replaces, the word step reads the line instead, and the line
can be held by its words, so which block of a file reads as moved depends on the line diff.
A command that refuses lost lines treats such a line as it treats its other lost lines: where its
`--allow-loss <reason>` records those, it records this one too, and the reason can name the place
the line moved to. A later reading that carries such a loss forward from an earlier release or
write (above) matches it by its path and its line in the member's tip, not by its text, so a later
change that also deletes the line at its new place is not refused for it. `--carries` and
`--census` carry no loss forward.

An edit of another change next to the member's lines, or on the same line, that keeps the member's
own words does not make the member read missing, unless it puts back what the member removed. A
range of more than 30000 words on either side is not followed by its words: its lines count as
lost, and the output says that the word step did not run there. To find the line that an added
line replaced, knives pairs the lines that the member's hunk removes with the lines it adds. It
pairs only in a hunk where the word step follows a range. It pairs no line of more than 30000
words: the line rule alone reads such a line. Each command names each line that a member lacks,
with its path. It also names each line that the release holds only by its words, with the
release's lines that hold them, so that you see the words that another change put around the
member's own. Such a line does not make the member read missing and changes no exit status.
Each command names these lines in its text. `members --verify` also names them in its JSON
report.

A path where the release, or the member's tip, holds an unresolved conflict cannot be read. Nor can
a file that the member adds, where the release holds another version of it, blank lines aside, and
the reading lost no line of it: the member's change from the trunk holds the file whole, so it
cannot show a line that the member's own history removed from it, as for a member stacked on a
branch that adds the file. A person reads such a file; an edit of it by another change, or a hand
resolution of it, needs that look too. A cut's audit carries such a file forward where the release
before it held the same change. A member with
such a path reads inconclusive, where the member lacks nothing else. A member with such a path and
a lost line elsewhere reads missing. A conflict in another path of the release does not change the
reading.

`--verify` prints one row for each member: `<member>: carried (replay empty)` for a member that
the release carries, `<member>: content check inconclusive (an unresolved conflict, or a file it
adds that the release changed; read the path named below, then re-check)` for an inconclusive one,
and `!! <member>: the cut tree is missing or diverges from
the member's content` for a missing one, with each line that it lacks below the row. A missing
member is a finding (exit `1`). With `--json`, `audit.members` holds each member's reading:
`reading`, `lost`, `held_by_words` and `word_step_skipped`.

`--carries` and `--census` read a tip that a release reaches by its own lines too, from the same
base and through the same reader as `--verify`. Against the upstream trunk, which knives does not
compose, an ancestor tip is `carried-exact`. Against a release, an ancestor tip is
`carried-exact` where the release holds every line that the tip's change adds, does not hold
again a hunk that it removes, holds no line of it only by its words, and holds no unresolved
conflict in a path of it, nor does the tip. Lines that other members added or edited next to the
tip's lines change none of its lines, so they do not matter. Otherwise it is `merged-then-edited`
(exit `3`): a person judges it, with the release's commits since that changed its files; no
`knives depends` record makes it carried.

The two commands differ in two places, where `--verify` reports and passes and `--carries` leaves
the judgment to a person. A line that the release changed, so that it holds the line only by its
words, is a changed line: `--verify` reads the member carried (exit `0`) and names the line, and
`--carries` reads `merged-then-edited` (exit `3`). A path with an unresolved conflict, in the
release or at the tip, reads inconclusive in `--verify`, which exits `0` where the member lacks
nothing else, and `merged-then-edited` in `--carries`. `--carries` and `--census` name no line;
`--verify` does. What the own-lines reading does not read, it does not read for `--carries`
either, so both read these as carried: blank lines that the release dropped; and a removed hunk
that the release writes back edited, or of which it puts back only lines of punctuation alone
(`}`, `},`) while other lines of the hunk stay removed.

A tip that the target does not reach is read by a replay of its change instead. Against either
target it is `carried-rewritten` when its net change replays empty, else `carried-rebased` when a
rewrite that stands for it (a successor in jj's operation log, or a commit with its tree) is an
ancestor and, against a release, the release holds every line of the rewrite's own change too, as
above, else `conflicted` or `NOT carried`.

Before cutting, the orphan gate looks for commits that only the previous release or its descendants reach. These keep a commit: a local bookmark, a bookmark of `origin` or of the publish remote (tracked or not), each target of such a bookmark that is conflicted, a parent of the previous release, and the upstream trunk. A bookmark with a release name keeps nothing. On a fork with a fixed release branch, a release name is that branch's name alone. On any other fork, it is a name that starts with `release/`. A bookmark of `upstream` other than the upstream trunk, or of any other remote, keeps nothing either, because its owner can delete it. When a commit that nothing keeps would be stranded, the cut refuses (exit `3`) and lists each such commit ID. Pass `--allow-drop <commit>` for each of them when dropping it is intentional. The published remedy lists the commits that a cut would drop through the same keepers.

The orphan check gives jj its keeper and dated-release commit lists in a temporary jj config file,
as a revset alias, never as a command-line argument: Linux refuses any one argument longer than
131,072 bytes, and a list of a few thousand commit IDs is longer.

`--allow-drop DROP` lets a cut or record go without the one drop that DROP names, and only that one; repeat it for each. DROP is a commit, by at least its first 12 characters (a member the gate names as a drop, one that an edit left out and no member of the release being checked holds, or that the commit's history does not hold, a commit the orphan gate names, or the newest recorded write where this repository does not hold it, or, on a fixed release branch's plain cut, holds it only as another clone's write that it never kept visible and the publish remote does not hold, below), or a file of a fix by hand, by its path for every adopt that lacks it there or as `ADOPT:PATH` for one adopt. A drop that no DROP names still refuses, and a DROP that names no drop refuses the write (exit `3`, nothing written). Each refusal ends with `  name each drop: --allow-drop …`, giving the flag of every drop it lists.

On a fixed release branch, a member that the cut's commit merges, as a parent or through a carrier or another member, and whose line the commit lacks, has lost that line: it is no drop, unless it is a drop for the release being checked (below). A cut's candidate merges what its own parents hold, never what only a carrier of the composition in hand that it leaves out holds. A plain cut, the record of the published commit and `cut --at REV` refuse such a commit (exit `3`, nothing written) in one refusal that names each lost line, a parent's and a recorded member's alike, with its member and the release that lost it, and says once to re-run with `--allow-loss <reason>`, so the reason is given for every line it records. Where the audit refuses the commit for something else too, such as a file no member explains or a member read against a write this clone does not hold, it refuses for that first. The release that lost a line is the oldest published release in the commit's history, after the effective listing reference when one exists, whose tree lacks the line, else the commit itself. A release is published only where a tag names its commit or a `record: published` note names it; a write the ledger records and nothing publishes is none. `knives release cut --allow-loss <reason>` records the commit, keeps each such member a recorded member, and never names it dropped: its event names each lost line, `; lost: <path>:<line>, <path>:<line> (<member>, <member>: <n> line(s), lost in <release>)` for each path and release, one group naming every member that lost exactly those lines there, as members stacked on one another do, then `; why lost: <reason>`, as `include --allow-loss` records a loss. Give the review that judged the loss; a reason that is empty or only whitespace is a usage error (exit `2`). The loss sits before the records the cut was held against, so a reason that holds `; parents: ` or ends like an `unchecked` mark reads as neither. Where the cut loses no line, the flag changes nothing. `--allow-drop` naming such a member names no drop, and the refusal says that `--allow-loss` records its lines. A dated or series cut sorts out losses the same way: a recorded member required by the composition gate that a member of the cut holds in its history, such as a member's old tip under its new one, and that lacks lines against the effective listing reference, has lost those lines and is no drop. The cut is refused naming each line, the release that lost it being the cut itself where no published release in the history of the release in hand lacks it, and `--allow-loss` records them; `--allow-drop` does not state them. Its event keeps such a member, which no member parent of the cut is, in its `loss_references`, without gaining a member role from that reference: it is no member of the cut, and a later write that lists it is read against this cut, which lacks those lines. A fixed release branch's cut keeps it in its evidence, as above. A supersession-dependent lost member can keep that evidence role and also appear in `loss_references` under the [per-member persistence rule](skills/using-knives/references/releases.md#an-absent-listing-cut). `cut NAME --at REV` of a dated or series release sorts out the losses of its recorded members the same way, read in REV's history; a member parent of REV that lacks its own lines is refused there, to be made again. A recorded member that no member of a dated or series cut holds is a drop, as is one that the drop rule below makes one.

A drop is read from the members of the release being checked and from the write that left the member out. A recorded member that the cut lacks a line of is a drop where the previous cut or the newest recorded write lists it, by the rule of the members of the release in hand (above: a member parent of that write, or a member that its record keeps through its carrier without merging it, which for the record of a release of plain commits is a recorded member of its carrier, below; one that a member parent of it rewrites is listed as that parent), no member of the release being checked, read by that same rule at its base, is that member, stands for it as a rewrite, or holds it in its history, such as a branch built on it, and the write that left it out is an edit that composes the release afresh: an `include`, `drop`, `advance` or `rebase`. The write that left it out is the first write after the newest write that lists it, in the series' one order of writes, that has no member parent that holds it in its history. That write's member parents are read from its own event, so a parent that the event records with no carrier label, as an older knives recorded the earlier write that an `include` composed on, is a member parent of that write. Where no write left the member out, it is no drop; where a cut or an `adopt` left it out, it is no drop either: it is read line by line, so each line it lacks is a loss, which only `--allow-loss` records. A member that only some other earlier write listed is not asked about, so a drop, an `include` of a branch built on the member, and a `drop` of that branch leave the member a drop. The members of a release being checked that no event records yet, such as a commit published by hand as a merge of a member onto its carrier, are the ones its carriers list (above); those of a release of plain commits that the cut records are its carrier's, never a plain commit; and a candidate's are its own member parents and the members its carrier's record keeps. A carrier is no member of the release being checked, so its history neither ends a drop that an edit made nor shows that the member is carried. knives reads the lists and the parents from the events the ledger records, never from a bookmark, and reads those histories in this clone. Where this clone does not hold a member parent of a later write whose history the answer needs, as no member parent of that write that it holds holds the member, nothing proves the drop: the cut or record is refused (exit `3`, nothing written), names that write as the one whose member parent is to be fetched, and names the fetch of that commit (`fetch <remote>'s <ref>, which holds <commit>, then cut again` where origin or the publish remote has a branch or tag at it), and `--allow-drop` does not waive it. Such a drop is not read against a write that lists it, and `--allow-drop` states it in every clone, whether or not the clone holds the edits that listed and removed it: a member that `knives release drop` removed stays a drop after the fast-forward recipe, although the published commit's carrier holds it in its history, and the cut event names it dropped and does not keep it as a member. This holds for a member that the release's record kept through its carrier, which every edit over that release lists among its parents but a `drop` of it (above). A removed member that a remaining member of the release being checked still holds is no drop, and a line it lost is a loss, which only `--allow-loss` records; so is a line lost of a member dropped, included again and then published without that line. A member that a member of the release being checked brings back, such as a branch built on it, or a rewrite of a branch built on it, is no drop either: it is read again line by line against the newest recorded write that lists it, so a line that write already lacked is not charged, and a line it held that the cut lacks is a loss, which `--allow-drop` cannot state and only `--allow-loss` records. `cut --at` of a release the ledger missed reads the drop from that release's own members and from every write the ledger recorded before that release, a drop edit that the release's history does not hold among them: a member dropped before the fast-forward recipe stays a drop at the record of a missed release published on the recipe's `adopt`. A removal recorded after a release does not change that release's record.

On a fixed release branch whose composition in hand is the publish remote's commit, `cut` records that commit and never makes another: a cut of it would make its tree on its parents, the branch's earlier writes left out, and the event lists each of those as a carrier, not a member. With a previous release, a composition in hand that is neither the publish remote's commit nor a write the ledger records (one made by hand on it, on a rewrite of it, or afresh) is refused (exit `3`, nothing written), with the push before the cut: a cut of it would make a commit of its own, which the remote cannot take as a fast-forward, the published commit and its members left out. A write knives recorded and not pushed yet, such as an `include`'s, is cut as before, and that cut's event keeps the recorded members it does not merge, as a record's does. `knives release cut --at REV`, with no NAME, records REV the same way: REV must be the publish remote's commit of the branch or in its history, and no cut event may record it already; an edit or an `adopt` at REV, such as the newest recorded write, is no cut event. So releases published one on the other and never recorded are recorded in order, the oldest first, each by its own commit, also where a newer recorded write descends from them (a release the ledger missed, below). Neither the cut of the publish remote's commit nor `--at` makes a commit, so the recorded commit keeps its message: once every gate lets the commit through, the cut names each false line of its parent block (above) on stderr, and that changes neither the event nor the exit. A parent of the recorded commit that is an earlier write of the branch (a write the ledger records, a rewrite of one, a parent a recorded event labels a carrier, or the publish remote's commit made on top of such writes, other than one of one parent that a tag or a `record: published` note names, or of a branch the ledger records no write of) is a carrier, and every other parent is a member. knives reads no role from a parent's place, its descent or a member's bookmarks. Where no parent is an earlier write and a parent holds one, that parent may be a release published on that write and never recorded, or a member built on it, and nothing in the ledger says which: the cut refuses (exit `3`, nothing written), names each such parent and the write it holds, and says to record the release it was made on first with `--at`. A published release of plain commits on a recorded write is the one exception (below). The record starts from the newest recorded write of the branch that lists the member, whichever write the commit follows, never the commit itself. Its effective reference follows the [shared resolution rule](skills/using-knives/references/releases.md#an-absent-listing-cut). Only a line that reference already lacked carries forward without `--allow-loss`. An older listing left unread by that rule still refuses the cut (exit `3`, nothing written), naming the write and its fetch. A drop for the release being checked is read against no write that lists it (above). The record of a release the ledger missed reads each member against the newest write that lists it among the writes in that release's own history. A line that the commit otherwise lacks of a member it merges is lost: the cut is refused (exit `3`, nothing written), naming each line with the release that lost it and giving `--allow-loss`, with which the commit is recorded and the event names each lost line (above). The drift is measured from the commit's first carrier (else the followed write), so a change by hand that no member explains is named; a release of plain commits reads none, its change being its fix by hand (below). A record of a commit composed by hand ends with `; unchecked: no match`: its members match no recorded write, so knives could not check it against one, and the mark says so (above). The record is still the previous cut and the newest write that the next cut or record is held against: each member it lists is read against it, and a later release that loses a line it held is refused. The event also keeps, as recorded members, each member of the previous cut and of the newest recorded write that the commit does not merge as a parent, whether it carries it through a carrier or a rewrite, or `--allow-loss` recorded a lost line of it (`; keeps <n> recorded member(s) it does not merge: …`), so a later release that loses one of their remaining lines is refused. A cut over a composition in hand that no knives write or adopt measured reads its members against their recorded writes in the same way; where this clone does not hold the newest write, it carries no lost line of that write's members forward, so `--allow-drop` naming the absent write never lets such a line through. When the ledger's newest write of the branch is a commit the publish remote never held and that this clone abandoned (below), the cut is refused and names it; `knives release cut --corrects <commit>` (with `--at REV` to record REV) then withdraws that write with a `withdrew <branch>'s recorded write …` event and records the commit in its place, and no reader takes the withdrawn write for a write of the branch again. With that write it withdraws each earlier write that the write replaces, directly or through the writes below it, and that no publication evidence protects, each with an event of its own. An `adopt` event names the write it replaces, which is withdrawn whether or not this clone holds its commit, provided no independent publication evidence protects it: left recorded, the write an unpushed `adopt` replaced would be the newest recorded write, a commit no clone of the fork holds, and the cut would be refused naming it. Below an edit by `include`, `drop`, `advance` or `rebase`, the chain steps to the next older recorded write of the branch, which nothing proves is the write the edit was made on: another clone's write can sit between them in the ledger, and an edit can be made on an older write than the newest. That write is withdrawn only where this clone proves local abandonment, or it meets the [older-chain publication exception](skills/using-knives/references/releases.md#an-absent-listing-cut). An ineligible or still-visible write ends the chain and stays recorded. The cut is then held against it as against any newest write. The chain also stops before a published write, which stays recorded, and after a write that is neither such an edit nor an `adopt` that names a write, such as a cut; `--corrects` withdraws nothing else. The cut prints each event's line, which names each member of the write it withdraws that the recorded commit does not carry. `--corrects` refuses a write that is still visible: it is not abandoned, and is still to be pushed. It also refuses a write the publish remote holds, itself or a rewrite of it, at its commit or in its history: that write was published.
A visible newest write that `--corrects` refuses is kept by moving the branch to it only where that leaves nothing the publish remote holds behind; otherwise the refusal says to abandon it and run `--corrects` again, which records the published commit, then the fix-forward below for what the write held.

Correction eligibility for the newest target needs local operation-history evidence: the exact write was visible in an earlier view and is hidden now. `--corrects` never withdraws another clone's live write. The walk reads back from the head through every parent of each operation, an operation that merges two sessions' operations included, each operation once, up to 10000 operations. A published write that knives' own fetch indexed only as hidden is not abandoned in this clone, and a fetch never makes it so: `--corrects` refuses it and names the two other ways, each a command that works in this clone. One keeps the write: move the branch to it (`jj bookmark set <branch> -r <commit> --allow-backwards`) and push it, or, where the publish remote's commit holds commits that the write lacks, record that commit and then the fix-forward below for what the write held, as knives never moves the branch behind its publish remote. The other is `knives release cut --allow-drop <commit>` (with `--at REV` to record REV), which records the publish remote's commit not held against the write. Where the walk reaches its bound without that evidence, the refusal names keeping the write and running the correction in the clone that made it.

A plain cut of a fixed release branch reads such an import, where the publish remote's commit does not hold it, as a newest write this clone does not hold, as a clone that never fetched it reads it: the gate refuses the cut as held against an absent newest write, and `--allow-drop <commit>` lets it go ahead, its event recording `; not held against <branch>'s newest recorded write (…) <commit>, which this repository does not hold`. Every read of that cut, its audit's included, reads the write so, and no other command does. That refusal names keeping the write as `cut --corrects` names it, and never `knives sync`, which changes nothing in a clone that holds the write already: move the branch to it (`jj bookmark set <branch> -r <commit> --allow-backwards`) and push it, or, where the publish remote's commit holds commits that the write lacks, record that commit with `knives release cut --allow-drop <commit>`, then the fix-forward below for what the write held. A newest write still visible here, or one whose history the walk could not read to its end, is held, and the gate's own remedies apply; one that this clone abandoned refuses the plain cut, which names `--corrects`.

A release of plain commits is a published commit of a fixed release branch (a tag or a `record: published` note of the branch names it), of one parent, whose history reaches a recorded write, its carrier, through one or more commits that no event records: commits of one parent each, such as a change by hand pushed on a release, or commits with merges among them, such as changes by hand pushed on a merge, made outside knives, of the write and a side line. Its commits are those in its history and not in the carrier's, and the carrier is the one recorded write in its history whose own history holds every other one. A plain `cut` of it as the publish remote's commit, `cut --at <commit>`, and `cut --corrects <write>` (with or without `--at`) record it as one cut event at that commit whose carrier is that write: its text reads `cut <branch> as <commit> (change <id>) with 0 parent(s): plain commit(s) on <write>, whose change over it is held as a fix by hand in <n> file(s): …; carries <branch>'s earlier write(s), not members: <write>`, and where its commits include a merge, `commits, merges among them, on <write>, …` in place of `plain commit(s) on <write>, …`. No merge among them is recorded as a release of its own. It merges no member: its members are that write's recorded members, which the gate holds it to and the event keeps (`; keeps <n> recorded member(s) it does not merge: …`), never one of the plain commits. The line of each write `cut --corrects` withdraws reads those members as the release carries them, as it reads a merge's member parents, so it names only a member of the withdrawn write outside them that the release does not carry. The change of those commits, the write's tree to the release's, file by file, is its fix by hand, what a side line merged among them brings in included: the event lists those files in `fix_files`, as an `adopt` event does, and every later cut and record holds each of them as it holds an `adopt`'s fix, so a later composition that drops or reverts that change is refused for that file. Where those commits change no file of the write in sum, as a commit and its revert do, the text reads `plain commit(s) on <write>, which change no file of it` (or `commits, merges among them, on <write>, which change no file of it`) and the event lists no file: it holds no fix, and is read as the record of the release all the same. Every reader knows the record by its shape, whichever wording its text has: one recorded parent, under the carrier label, and no member parent. No drift is read for it, as that change is the fix. Each line of a recorded member that the release lacks is lost (above): the cut is refused, then `--allow-loss <reason>` records it. Readers order the record by history, as every write of the branch: it is the newest cut only where no recorded cut descends from it. The cut is refused (exit `3`, nothing written) where one of its commits, other than the release, is a release of the branch published and never recorded: a `record: published` note of the branch names it, or a tag names it and its history holds a recorded write of the branch (a tag on a commit that holds none, such as an upstream release that a member or a side line brings in, names no release of the branch). The refusal names each such commit and the `knives release cut --at <commit>` of the oldest, which records it first, so releases are recorded in the order of their history. It is refused too where the release's history holds recorded writes of the branch none of which holds the others, as where a merge joins two writes made apart: no one write is its carrier, and the refusal names those writes. The same commits that nothing publishes are no release: one commit of one parent on a recorded write stays `adopt`'s to record, and more are refused as a commit that merges no release it was made on. While such a release is the publish remote's commit and no event records it, `include`, `drop`, `advance`, `rebase` and `adopt` refuse and name `knives release cut --at <commit>` (above). Once a cut records it, the release in hand at that commit merges no member, and none of its plain commits is read as one: its members are the ones its record keeps, the carrier's recorded members, which it holds through its history, each by the rule of the members of the release in hand (above), so one that the trunk holds is no member. `include` composes on the release itself: it is the first of the new parents, before the branch it brings in, labelled `<branch> earlier write (carrier, not a member)` in the new commit's message and in the edit's event, so the new commit descends from the published one and holds every plain commit's change, and the cut that records it once it is pushed names the release its carrier. `drop`, `advance` (named, or bare, which names each member whose branch moved past the commit the release keeps) and `rebase` change one of those members, so each composes them afresh with that change, as an edit over any write does, and keeps the plain commits' change as an edit keeps an `adopt`'s fix by hand: the release's own change, measured against the merge of those members, is written onto the new parents, so the new commit holds the plain commits' change over the carrier, the files the record lists, with whatever the carrier resolved over its members. No plain commit becomes a parent or a member, and the edit's event names none. A branch built on the plain commits, which descends from the carrier, is no member's later state: `include` and `advance` refuse it as stacked on the release, a bare `advance` passes over it, and `drop` finds no parent of it. The new commit does not descend from the published one, so its push takes the fast-forward recipe, which gives it the release as a carrier, and a member that such a `drop` removed is a drop that the next cut's `--allow-drop` states (above). `rebase` first writes the release on those members, its plain commits left out and their change kept, then moves them onto the target. The plan lists the release alone as its parent, labelled as a carrier, and reads those members as its members, as `include` does: its note on a local branch measures the branch against them, so a branch whose merge joins one of them is not called stacked. Where the release already holds a bare rebase's target, a plain commit that a merged pull request's branch names is no member, so nothing is dropped or written.

Every write of a fixed release branch records a commit of its one name, so knives orders the branch's writes by their history: a write whose commit is in another write's history is the older one, whichever the ledger recorded first. The ledger's own order, the order the events were written in, decides only where history cannot: where this clone does not hold one of the two commits, or neither is in the other's history (an edit composes its members afresh, so it holds no earlier write but a recorded release of plain commits that an `include` composes on, below). Every reader of the branch's writes reads that order: the newest recorded write and the previous cut that a cut or record is held against, the write `--corrects` withdraws, the write `adopt` replaces, the parent set `include` and `advance` match a member by, and the write `audit` holds the branch's refs to. A published release that a newer recorded write descends from, and that no cut records, is a release the ledger missed: `knives release cut --at REV` records it, the oldest first. So is a published release whose own record is the branch's newest recorded write, an edit or an `adopt`, such as the fast-forward recipe's `adopt` before a later release was published on it: an edit or an `adopt` at REV is no cut event. REV must be published: a tag names its commit, or a `record: published` note of the branch names it. A commit of the branch's history that nothing publishes, such as a member or a merge never released, is refused as not published, and a REV that a cut already records is refused as `is already recorded` (each exit `3`, nothing written). The record reads REV against the newest recorded write in REV's own history before it, never against REV's own edit or `adopt` nor a later write: its carriers, its audit, its composition gate and the fixes by hand it is held to all come from the ledger as it stood after that write, so a newer write, held in this clone or not, neither holds REV to its members nor stops the record. A REV in whose history the ledger records no write is refused. Where a newer write descends from REV, the command prints, after the recorded line, the write REV was read against and the newer write it is older than. Once recorded, REV reads as older than every write that descends from it, so no reader takes it for the newest write or the previous cut, and `audit` reports no `release-drift` for it; where no write descends from it, its record is the newest write, and the next plain `cut` of a later release published on REV records that release with REV as the previous recorded cut. A plain `cut` of the publish remote's commit still waits for the branch's newest recorded write, as above.

Before the content audit runs, a cut with the same tree and the same parents as the previous cut on the publish remote is refused: a new name would ship nothing and only ask consumers to re-pin. Two exceptions: a dated release every consumer pins by revision, and a published dated release (a tag names its commit, or a `record: published …` note on it names that commit). The edit verbs refuse both — editing in place would reach nobody, or move what was published — and say to cut a new dated release, so a verbatim cut under a name that sorts after it is allowed and says why, and the edits then apply to the new name. A fixed release branch (which has no other name to take) stays refused. Before either comparison, a dated name that does not sort after the newest release is refused outright: the reap after a dated cut keeps only the newest name, so such a cut would be created and taken straight back in the same command. Each series has one order. A name is `release/[<series>/]YYYY-MM-DD[.N|-<label>]`, where `.N` is one or more digits (never `.N.M`), a `<label>` holds no `/`, and git can hold the whole name as a ref. It sorts by its date, then by the rest of the name in version order: a run of digits compares as a number, any other run as bytes, and a shorter name sorts before a longer one that starts with it. So `release/9.2/2026-11-15-speed-8.0.9` sorts before `…-speed-8.0.10`, and that before `…-speed-8.1` and `…-speed-8.1.1`, and a `.N` name sorts after each `-<label>` name of its date, as `-` sorts before `.`. A later name on one date supersedes an earlier one. A name the series cannot sort, such as `release/9.2/foo`, is a usage error (exit `2`) that gives the grammar; it is never the newest release, and the reap never takes it. A member rewritten with the same content is a new parent, so a cut of it is a new composition. A previous cut not yet pushed has no consumer to protect and is not compared.

When no member order merges cleanly, a cut may still carry a hand fix. Knives
enumerates the contextual placements of the fix, reference and member changes
in every permitted member order. Every complete result must equal the cut's
exact bytes. An unread placement, conflicting fix, divergent result or bound
exhaustion leaves the fix undecided. The baseline must be a recorded commit,
and each member's base must be that commit, or every path from the baseline to
the base must leave the file unchanged. Synthetic baselines and unproved
origins stay undecided. All files must be regular text with the same mode.
This is a reading, not a waiver. The refusal's line for such a file starts
`its members' changes conflict in every order` and names the cause the cut
hit after it. `, and the cut does not read their placements, since the
origins of their lines are not proved: …` names the first member whose base
is not proved, that base, and why: the adopt's baseline is an automerge of its
parents, or the write it replaced rebuilt on its members, neither of which a
commit holds; the base is not one commit; it holds another file; a commit
between it and the baseline changes the file; it does not descend from the
baseline; or it is more than 4096 commits from it. `, and their placements
give different files: …` names the member order of a placement that gives the
release's file and of one that does not, and the first line where that one
differs; where both apply the members in one order, the line says that order
gives two files. `, and no placement of the fix and their changes gives this
release's file: …` is said only where the reading read every placement;
where a conflict or the bound ended it first, the line says the placements do
not all give the release's file. `, and the cut's proof takes more than the
4096 steps knives reads` and `, and the cut does not read their placements,
since a version of the file it reads has more than 2048 lines` name the bound
it reached. A file that
is not text of one mode, or a reading that conflicts before any placement
differs, keeps the plain line.

No flag lets a cut go ahead over an undecided fix. Only a decision record
decides it: after a review rules the file correct, the release owner runs
`knives release decide RELEASE --at COMMIT --path PATH --evidence LINK`, and
the ledger gets one event of RELEASE that binds PATH, COMMIT's full id and
the SHA-256 of the file's exact bytes at COMMIT, with LINK as its evidence.
A cut that records a commit (a fixed release branch's cut, or `cut NAME
--at REV`) reads, for each file it leaves undecided for any cause, the
records of its release that name exactly its commit and exactly that path.
Where one of them holds the SHA-256 of the file's bytes there, the file is
carried, and the cut prints `<path>: decided at <commit> by a decision
record of <release> (<owner>, <ts>; evidence <link>): …`. Where the records
name it with another SHA-256, the file stays undecided and the refusal says
`a decision record of <release> names <path> at <commit> with sha256 <hex>,
but the file there has sha256 <hex>, so it decides nothing`. Nothing else
changes: a file the cut lacks stays lacked, a record of another file, another
commit or another release decides nothing, and an `adopt`, an edit and a
candidate that knives builds read no record. The line of each undecided file
in a cut's refusal ends with the command to run, the cut's full commit and
the file filled in: once a review rules this file correct, the release owner
records that with `knives release decide <release> --at <commit> --path
<path> --evidence <link>`. Where the cut's commit holds no one regular file at
the path, which `decide` would refuse, the line names no command and says
instead `no decision record can decide it, since the file is not one regular
file at <commit>`. A candidate is no commit yet, so its refusal says instead
that a decision record decides a file only at a commit that a cut records.

For a new regular file created only by a published cut's merge resolution,
whose unexplained drift prevents recording the cut, the release owner can
instead record its review with `knives release decide RELEASE --at COMMIT
--path PATH --evidence LINK --resolution-only`. The event stores the full
commit, path and SHA-256 in a separate `resolution_files` list. A cut of that
release at that commit reads the file as reviewed only if its bytes match and
it is absent from the previous release, the upstream trunk and every merge
parent. This does not settle member losses, existing-file drift or an
undecided fix by hand. Older knives ignore this list.

When an undecided fix, unread member or unproven drop refuses the cut after `--allow-loss` already
gave a reason, the refusal does not ask for it again. Nothing is recorded.

A second pre-publish gate normally holds the candidate against two ledger events: the previous cut's event, and the newest recorded write (its cut, its newest edit or an `adopt`) of the newest release that the ledger records in the series. That release is the release in hand, unless this machine has not fetched a newer cut that the ledger records. Those baseline events stay unchanged. Required obligations from qualified intermediate writes also pass through the ordinary succession and allowance rules ([same-name published supersession](skills/using-knives/references/releases.md#an-absent-listing-cut)). This repository must hold the newest write: a repository that does not hold it cannot tell what it carries, so the cut or record is refused (exit `3`), writes nothing, and names that write, its release and its commit, with `knives sync`, knives' own fetch, which brings it and, for when `knives sync` does not bring it (a push that git refused after `adopt` recorded the write), `knives release adopt <release>`, which records the commit this repository holds as the newest write; it never falls back to holding less unless `--allow-drop` names that write's commit. A member that either event records counts once, so a member that `include` added after the last cut is held, and a member that `drop` removed after it is restated; a member of the previous cut whose change id a member of the newest write has is superseded by that member, as `advance` recorded it. A recorded member whose content the candidate does not carry (not a parent and not reached by the candidate's base, no rewrite that stands for it — a successor of it in jj's operation log, or a commit with its tree — that is a parent or that the base reaches, and the candidate lacks a line of its own, read from its fork point with the upstream trunk as above) refuses the cut and is named with the event that records it. Each recorded member starts from the newest recorded write of the series that lists it (the previous cut, a later edit or an `adopt`, whichever is newest in the order of the writes, whether or not this repository holds it). The shared resolution rule determines its effective reference. A line that reference already lacked is carried forward and never charged again, as an edit's event lists only its parents and so stops listing a member it carries, and no `--allow-drop` is needed for it; a line that reference held and the candidate lacks still refuses. Ancestry through another parent carries nothing on its own. A member that no member of the release being checked is, stands for or holds, and that an edit that composes the release afresh left out, is a drop instead, read against no write that lists it (above). Where the shared rule leaves an older listing unread, a member that the candidate lacks a line of refuses the cut or record (exit `3`), which writes nothing and names that write and its fetch (`fetch <remote>'s <ref>, which holds <commit>, then cut again` where origin or the publish remote has a branch or tag at it, else ``fetch <commit> with `knives sync`, then cut again``). It cannot skip to an arbitrary older write, and no `--allow-drop` lets it through. The refusal then lists each line that such a member lacks, under `lines each member lacks:`. With `--allow-drop` naming the member, the cut lists the same lines after the lines that state the drop. A recorded member that is conflicted in one of its own paths, in the candidate or at the member's tip, and that lacks nothing else, is named as inconclusive and refuses nothing. An older version of the member that only shares its change id carries nothing for it; a member recreated outside jj, or reworded, with an identical tree is named as carried by its twin where that twin is a parent, and a member that landed upstream and entered the candidate through its base passes without comment. The gate holds each fix by hand that an `adopt` of any release of the series recorded, before or after that release's cut, file by file, each file against its reference: the newest recorded write of the series that holds the file with no conflict. A knives write that leaves a fixed file with conflict markers is no reference: it neither ends the hold on that file nor holds what a subject must hold there, so a record after an `advance` that left the fix conflicted must still carry the fix. A knives cut over that conflicted write goes ahead (exit `1`), names the fix as inconclusive at the file, and leaves the conflict to be resolved in place and adopted; a cut that leaves the file conflicted where the newest write holds no conflict there, as from a bookmark left at an older write, is refused and told to move the release to the newest write. The files of a fix are those of its adopt event's `fix_files` list and those that the adopt's change against its baseline changes; an adopt event that an older knives wrote names its files in its text alone, where a path that holds `, `, `; ` or ` (why: ` reads back in pieces, so only such a path that the adopt's own tree holds is a file of the fix. Where that baseline is an automerge of the adopt's members, as in a repository that does not hold the write the adopt replaced, the change against it also holds each earlier fix by hand that the replaced write carried, and each of those is the fix of the adopt that made it, held as that adopt holds it (an adopt this repository does not hold holds nothing, below): so there a file of the change is a file of this fix only where the adopt's event names it, in its `fix_files` list or, for an older event, whole in its text; that match reads the whole fix region, the reason after the lists included, so it can name an extra file the region holds, never one less. An adopt whose commit this repository does not hold holds nothing: nothing here can tell what it changed, so it counts neither for nor against the subject, the cut or record names it (`the fix by hand of <release>'s adopt <commit> holds nothing here: this repository does not hold <commit>, …`) and goes on, and the event records it as `; not held against <n> adopt(s) this repository does not hold: <commits>`. A deletion is content: where the fix deleted a file, the file's absence is the fix. The hold on a file lasts while its reference holds the adopt's content there: the adopt's change at that file replays empty onto the reference, so the hold on a file that the fix deleted ends only where the reference holds the file again. So a fix adopted on an earlier release and carried by each later release stays held; a later write that removes the fix from a file, or changes the fix's lines there again, ends the hold on that file alone, and the other files of the fix stay held; and `--allow-drop` naming a file lets a release go without the fix there. The candidate carries a held file when the adopt's change at that file replays empty onto it, so a member that changes other lines of a file whose lines the fix changed costs nothing (a file that the fix added has no other lines, and its replay onto other content there conflicts), or, where the file's reference is a recorded write, when it holds what that reference holds there. On these two paths no order of the members' changes is read, whatever they give, and each member's lines are read by the member-line reading, as for any release. A held file that the candidate leaves conflicted where the newest write is conflicted there too is inconclusive, as above, before any order is read. On any other file whose reference is a recorded write, the members that change the file are the members of the release being checked whose tip the reference's history does not hold and whose base and tip differ there; where none does, the candidate lacks the fix there. A member's base at the file is read from the heads of its common ancestors with the reference and of the tips of the other such members that it is built on, so a change that two members hold counts once: their value there where they hold one value, else their merge over their own common base, as Git's recursive merge reads it, so a head that changed nothing there adds nothing; where that merge is not clean, the base cannot be read, and no order that holds that member is clean. Their changes are applied to the reference's file one at a time, never as one merge, in every order in which a member comes after each other such member that it is built on, and members with no such relation in any order: each step merges the file so far with one member's change from its base to its tip, as jj merges a file, the line merge that `git merge-file` reads, and a step that conflicts ends its order. The candidate carries the file where the clean orders all give its file and it holds each line of the fix there, and lacks the fix there where they all give another. A line of the fix is read as a member's own line is read, from the adopt's baseline file to the adopt's file, and as it stands in the reference: a line that the reference already lacks is never charged. Where the baseline left the file conflicted, it is read from each side as jj writes that side, the merged file outside the conflict with that side's text inside it, and, for a side that deleted the file, from the conflict's base, so a line that came in cleanly from one side, or that neither side changed, is no line of the fix. Where the candidate lacks a line of the fix, that line is lost, as a line of another member that a member's own commits change is lost, and it is charged to each member whose own commits change it: the member's base holds the line and its tip lacks it. So the cut or record is refused (exit `3`) and writes nothing; it names each such member as `<member> (its own commits change lines of the fix by hand of <release>'s adopt <commit>)`, and each such line under `lines each member lacks:`, ending `(a line of the fix by hand of <release>'s adopt <commit>, lost in <release>)`. `--allow-drop` does not state such a line; `--allow-loss <reason>` records each one with its member, as `; lost: <path>:<line> (<member>: <n> line(s) of the fix by hand of <release>'s adopt <commit>, lost in <release>)`. A lost line of the fix that no member's commits change leaves the fix lacked there, which `--allow-loss` does not record. So a member that removes or replaces a line of the fix needs a reason, while a member that changes the line next to it, or that holds each line of the fix again, as one rebuilt on the other side of a conflict that the fix resolved, costs nothing. The reference's file counts, not the adopt's own, since a later write may have changed the file beside the fix: so a member that adds a line beside the fix's lines, those of a conflict resolved by hand included, costs nothing. Where no order is clean from the reference's file, the fix is shown undone, the mirror of the carry rule, only where exactly one member that the reference's history does not hold changes the file and the candidate is the adopt's baseline with that member's change and without the fix: for the adopt's baseline file, or each side of the conflict that the fix resolved, that differs from the adopt's own file there, the member's change applies cleanly onto it and gives the candidate's exact file, and that change, read against that same file, does not touch the fix's lines: no hunk of the line diff from that file to the candidate's file touches a hunk of the line diff from that file to the adopt's file. Each hunk is read as a range of that file's lines, an insertion as the empty range at its place; two hunks touch where they overlap or meet at an end, so an insertion at a place touches any hunk that starts or ends there, and two adjacent hunks touch, whether either inserts, removes or replaces lines. Where the candidate equals that baseline value verbatim, the member's change touched nothing; otherwise, where any of the three is not a regular file (absent, a symlink, a submodule, a directory) or both the adopt and the candidate change the executable bit from the baseline, the member's change touched the entry itself, so that start shows nothing. The fix's lines in the candidate are then the baseline's own, reverted whole, and the candidate lacks the fix there: the refusal is the one for any lacked fix, and `--allow-drop` naming the file states the drop. A side that the fix kept verbatim is the adopt's own file, so it shows nothing. A member that touches the fix's lines leaves the file undecided: no reading of lines can tell, inside a line that a member changed too, whether the fix's part of it survived, so a person settles it. Where two or more members change the file, no fix is shown undone from any baseline value, and the file is undecided too: the touch is read from the members' changes taken together, and with two or more members their touches of the fix's lines can cancel there, whether or not one is built on another, as where one member changes a fix's line and another, stacked on it or built on another base beside it, puts it back. So knives reads the established loss for one member only. Where no order is clean and the fix is not shown undone, where two clean orders give different files, or where more than 8 members change the file, nothing here reads whether the candidate carries the fix there: the file is undecided, and the cut or record is refused (exit `3`) and writes nothing. The refusal's first line is `<repo>: refusing to cut: this cut of <commit> leaves undecided the fix by hand of <release>'s adopt <commit>, in <n> file(s): <files>`, and a line for each file, `<repo>: <file>: `, says why: `its members' changes applied in different clean orders give different files`, with each file that the clean orders give as `<value> from <n> clean order(s), such as <order>` (`<value>` is `absent` or `<kind> <mode> <id>`, and `<order>` is the smallest of those orders by member name); `its members' changes conflict in every order`, with those members; or `<n> members change it, more than the 8 whose orders knives reads`, with those members. Each such line says `--allow-drop does not settle this, since the release may hold that fix`: neither `--allow-drop`, whatever it names, nor `--allow-loss` states, records or lets through an undecided file. It then says how a decision record settles it (above). A file that has no reference here is carried by the replay alone. So a candidate that holds a file the fix deleted lacks the fix, unless a member that the reference's history does not hold adds that file again. Only the candidate's own tree counts, as REV's tree does for a record: an adopt on its first-parent line carries nothing for it, since its own merge can undo the fix. A fix is no member's content, so the audit's drift check leaves each file that the gate holds to the gate, and only those. A candidate that lacks a fix at a file is refused once, by the gate, naming the adopt, its release, its commit and each file it lacks. The refusal restores a member of the previous cut with `include`; for a member that only the newest write holds, for a fix, or for a newest write this repository does not hold, it says to run `knives sync`, then move the release to that write, naming its commit; and for a fix that names its files, to keep the new content of its files, it says to edit the newest write's release by hand to hold that content and run `knives release adopt <release>`. `--allow-drop` naming each drop states the drops are intended, and the new cut's ledger event then records exactly which members were dropped, a member that only the newest write held named with that write, a newest write this repository does not hold as `; not held against <release>'s newest recorded write (a cut) <commit>, which this repository does not hold`, and each fix it went without as `; without the fix by hand of <release>'s adopt <commit>, in <n> file(s): <files>`.
A cut that records a commit, the publish remote's commit of a fixed release branch for a plain cut or REV for `--at REV`, names that commit wherever its refusal names the cut, its first line included (`<repo>: refusing to cut: this cut of <commit> does not carry …`), and never names the local release in its place where the two differ. A refusal never says to move a release behind what its publish remote holds. Where `<release>@<publish remote>` holds commits that the newest write lacks (it is neither that write, nor in its history, nor a recorded write of the release or a rewrite of one, as a commit published outside knives on that write or beside it is), the refusal says, in place of the move, to record as it is first the commit that the cut records (the published commit, or REV for `--at REV`): re-run with `--allow-drop` naming each drop it lists, so the ledger names what that commit lacks. Where that commit is the published one, the fix-forward follows: `<release>` made a merge of that commit and a branch that carries what was dropped (`jj new <commit> <branch> -m '<release>, fixed forward on <commit>'`, `jj bookmark set <release> -r @`, then `jj new 'trunk()'`), pushed, then the cut again, which records that merge with the published commit, now the newest recorded write, as its carrier and the branch as a member. After the record of an older REV the refusal names no fix-forward: no merge is made onto REV, and the later releases are recorded in order. Nothing is merged into a commit the ledger has not recorded, and the refusal names no edit by hand, which would rewrite the published commit. Where this repository does not hold the newest write, it cannot tell whether that write holds the published commit, so the refusal says to run `knives sync`, then cut again.
A refusal gives the move to the newest write, where it names one, as `jj bookmark set <release> -r <commit> --allow-backwards`, and names a fetch from origin or the publish remote, where it has a branch or tag at the commit, as `fetch <remote>'s <ref>, which holds <commit>`.

`knives release cut` audits a candidate merge built in a scratch transaction that is never committed. The audit reads each member by its own lines in the candidate, each member from its own fork point with the upstream trunk (above). So it finds a member's line that an auto-merge or a lockfile resolution lost, and it names each such line, with its path, under the member's row. It also checks for unexplained diff drift against the previous release. A line that the candidate lacks is carried forward when the release in hand lacks it too. A member whose every lost line is carried forward reads as carried forward, not missing, and a member with any other lost line reads missing. A member reads inconclusive only where the candidate, or the member's tip, holds an unresolved conflict in one of its paths, and the member lacks nothing else that the release in hand does not lack too. Divergence the release in hand already carried is reported, never refused — the audit charges a cut only with divergence it introduces — and each such row says how the release in hand stands to its recorded writes. Over a recorded write, the divergence is a resolution knives wrote or `adopt` recorded, and the row says it is carried forward: the cut refuses an unrecorded release in hand before it audits, whatever the audit would say, so no cut carries an unmeasured hand edit of a recorded release forward under a new name. Over a release knives could not check, the cut says so, its carried rows name `knives release adopt`, and its event carries the `; unchecked:` mark. Over a release whose name has no recorded write at all, nothing recorded or measured the divergence, and `adopt` refuses such a release, so each row reads `the ledger records no write of the release in hand, so nothing measured its divergence from this member; check that divergence by hand`; the cut is still written, with the exit it would have without the rows, says knives could not check the release in hand, and its event carries the `; unchecked: no record` mark until `adopt` records the new name. A failed audit writes nothing at all — the candidate simply evaporates — and a passing one publishes the creation and naming of the release as a single operation, after verifying the published tree is identical to the audited one.

`knives release reap` cleans up superseded dated release bookmarks by forgetting their refs locally and across tracking remotes before abandoning their merge commits. Reaping also runs automatically after every successful dated cut. Superseded means "not the newest name of the series in its one order", so a later name on one date retires an earlier one, and a labelled name is read like any other. A superseded cut that something rests on — a workspace's working copy on it or above it, empty or not, or any other descendant, on the cut, on a commit an edit wrote under its name, or on a rewrite of either — is kept with its refs, the reason named, and the reap exits with findings: abandoning it would rebase what rests on it onto the merge's parents, rewriting a working copy from outside its workspace, which can leave the workspace stale, into a fresh, possibly conflicted merge. It is the rule an edit applies to the commit it replaces. A superseded name that a live release claim holds (`knives start <name>`, as this machine's state file records it) is kept too, with its refs, and the reap exits with findings: its line ends ``held by the release claim of <holder>; `knives finish <name>` releases it``. When the reap cannot read that state file, it keeps every superseded name and says why, because a name it reaped then could be one that a claim holds. One keep has no finding: a superseded name kept only for what that name published, where every descendant of its commits is reachable from the name's own ref on the publish remote or from a tag, and nothing else names one of them. That is the old name after the published remedy; the reap prints its `kept` line and exits `0` (the `using-knives` skill's releases reference has the rule). A later reap retires the cut once nothing rests on it: jj drops an empty, undescribed working copy when it moves on, and one with changes stays a descendant until it is rebased off the cut. A superseded cut that a tag, an untracked remote bookmark or another local bookmark (a `keep/…` retention name) still names has its refs forgotten and its commit kept. While the live cut still carries unresolved conflicts, every superseded cut is kept: the previous release is the only record of how those conflicts were last resolved, and an abandon-and-recut needs it. Reaping never modifies remote repositories; subsequent fetches may re-materialize forgotten remote refs as untracked bookmarks, which is harmless and cleared by the next reap. With `--json`, or for an agent, the standalone reap prints one document instead of prose.

An edit follows consumer pin state exactly as a rebase does: when every pin of that release is frozen on a revision, editing it in place would reach nobody, so the edit refuses and says to cut a new dated release; a consumer frozen on an older release is not reached either way and does not block the edit. A pin is of the release when it names the branch or when it freezes the exact commit the publish remote holds for it — a lockfile written from an installed commit (`?rev=<sha>`) never names the release, and read by name alone it counted as no pin at all. An edit or a rebase refuses a published dated release the same way, naming the tag or `record: published` note that marks it. A rebase leaves every other pushed or published release name on its commit; one never pushed follows its rewrite. An edit also refuses when the upstream trunk cannot be resolved, because it is the trunk that separates the release's base parents from its members.

When releases publish to a separate remote, `knives audit` holds each release ref on origin against the publish remote's ref of that name, both read live. Where both name the same commit, origin's ref is a copy, and a note says so: `origin has release ref <name> at <id>, a copy of <publish-remote>'s <name> at the same commit`. Where the publish remote has no such name, or has it at another commit (a re-signed copy too), origin's ref is misplaced: a `remote-drift` finding on `<name>@origin` whose detail ends `this ref is misplaced`.

### Cutting only what a review approved: `knives release cut --allow-loss REASON --expect FILE`

`--allow-loss` gives one reason for the whole run: once it is given, the cut records any loss it finds. `--expect FILE` binds it to the review that approved the loss. The cut goes ahead only where the losses and the composition it finds are exactly those of FILE, the approved packet. This works on every recording cut: a plain cut, `--at`, `--corrects`, `--new-base`, and a cut that builds its commit. `--expect` needs `--allow-loss`; alone it is a usage error (exit `2`).

The cut reads FILE once, at its start, and compares inside the command:

- In the first pass, before it makes the write's root ref. A difference refuses the cut (exit `3`): `<repo>: refusing to cut <release>: what it found is not the approved packet <file>: <first difference>; nothing was written`. No root ref is made, nothing is pushed and no event is appended. A match prints `<repo>: --expect: what the cut found is exactly the approved packet <file>, approved by <approver> (<approval>)` after the `--allow-loss` lines.
- In the second pass, again. A difference there is a change of the fork, which every recording command refuses: `<repo>: cut wrote nothing: the fork changed while …: …; the comparison with the approved packet changed; …`. The root ref that the first pass pushed stays on the publish remote as a write that no event records. Nothing is rolled back.
- A packet that cannot be read refuses the cut (exit `3`) before the cut itself reads the fork: `<repo>: refusing to cut <release>: the approved packet <file> is unreadable: <reason>; nothing was written`. Only the checks every `release` command makes before it starts, such as that each release series' base resolves, come first.

Every other refusal and every second-pass check stays as it is: `--expect` only adds a reason to refuse.

The packet is one JSON object, UTF-8:

```json
{
  "release": { "name": "integration", "commit": "<full id, or null>" },
  "composition": {
    "members": [{ "name": "feat/beta", "commit": "<full id>" }],
    "carriers": [{ "commit": "<full id>" }],
    "read_against": { "release": "integration", "kind": "cut", "commit": "<full id>" }
  },
  "losses": [{
    "member": { "name": "feat/alpha", "commit": "<full id>" },
    "listing_write": { "release": "integration", "kind": "cut", "commit": "<full id>" },
    "path": "alpha.txt", "kind": "added", "line": 2, "text": "alpha\ttwo",
    "lost_in": "<full id>", "fix": null, "multiplicity": 1
  }],
  "approved_by": { "approver": "<who approved>", "approval": "<link to the approval>" }
}
```

- Every field is required. `release.commit`, `read_against`, `listing_write`, `line`, `text`, `lost_in` and `fix` (`{ "name", "commit" }`, the fix by hand the line is of) may be null, but must be present. `release.commit` is null only for a cut that builds its commit; a cut that records an existing commit must name that commit.
- These make the packet unreadable: an unknown field; a field given twice, at any depth; a value of the wrong type, an array where the form has an object included; a commit that is not a full 40-character lowercase id; an integer outside 1 to 4294967295, or written with a fraction or an exponent; two members or two carriers with one commit; two loss records with one identity (every field but `multiplicity`); an empty `losses` array; an `approver` or an `approval` that is empty or only whitespace. So a cut that finds no loss matches no packet.
- Each value is knives' own. `kind` is `added`, `removed`, `file`, `mode`, `word-limit`, `conflict` or `added-file-changed`. `text` is the line as knives holds it: its tabs are tabs, never the U+FFFD that knives prints for one, and it is cut at 300 characters. For `added-file-changed`, `text` is knives' digest of the release file's non-blank lines, not a hash of the file. A member is named by its full id, once, as the cut event's text names it, even where an earlier record holds it by a short id or twice; a member the event keeps beyond its parents is named by the branch at its commit, else the trunk, else its short id. A loss's `member` has the name `members` gives that commit: its recorded name, never the `<name>@<short id>` label a refusal prints. The first pass says on stderr each member that is named by its short id, one line for each: `<repo>: the cut event records the member <full id>, which no branch and no trunk holds, so its name here is its short id <short id>`, or `…, which this repository cannot read, …` for a member knives cannot read.
- `members` holds every member the event records: its parents, its unverified members and its kept members. `members` and `carriers` compare as sets. `read_against` is the record the cut is read against, or null where there is none, as for a `--new-base` cut. A loss record matches `multiplicity` findings that are equal to it in every field; a finding that differs in any field, `lost_in` included, is another loss.
- The packet comes from the review that approved the loss, never from the run it checks. A packet whose `approved_by` is null is unreadable (exit `3`): `… the approved packet <file> is unreadable: its approved_by is null: …`.

#### The findings report: `knives --json release cut`

With the global `--json` and no `--allow-loss`, `release cut` prints the findings report. It does so when its first pass refuses over lost lines that `--allow-loss <reason>` alone would let through. Then stdout holds exactly one JSON object, in the packet's form: what the cut found, with identical findings grouped in one record whose `multiplicity` counts them, and `"approved_by": null`. The report comes from the same reading of the cut's findings that the comparison with a packet uses. So the report with only `approved_by` filled in is the packet that approves exactly these findings. The refusal itself is unchanged: nothing is written and the exit is `3`. A refusal that `--allow-loss` alone would not lift (a drop that no `--allow-drop` names, a write this repository does not hold, an unused `--allow-drop`) prints no report.

With `--json` and no `--allow-loss`, every line that `release cut` prints once it starts goes to stderr, whether or not it prints a report: the cut cannot know before its gates run whether one will follow. With `--allow-loss`, `--json` changes nothing.

The report is no packet: `--expect` refuses it while `approved_by` is null. The reviewer who approves the losses fills in `approved_by`. knives has no option that fills it in, that writes a packet file, or that reads a cut's own findings as its packet.

### Recording a release cut outside knives: `knives release cut NAME --at REV`

`knives release cut NAME --at REV` records REV, a release that a person or a script composed outside knives, as NAME's recorded cut. It makes no commit, uses no temporary name and makes no throwaway cut. Then `adopt`, the edit verbs and `audit` read the release as recorded, on another machine after its next ledger pull. A hand change on a release that knives wrote is `adopt`'s to record, not this command's.

**Record the older name first.**

Its gates come in this order. Each refusal writes nothing and exits `3`, unless the gate says otherwise:

1. NAME is a dated cut of the series, in the grammar above, that git can hold as a ref. Else the command is a usage error (exit `2`). On a fixed release branch, `knives release cut --at REV` takes no NAME: REV must be the publish remote's commit of the branch or one in its history, the oldest unrecorded release first. A REV that a newer recorded write of the branch descends from, or whose own record is the newest recorded write, an edit or an `adopt`, is a release the ledger missed (above): it must be published, a tag or a `record: published` note naming it, and it is read against the newest recorded write in its own history before it, never its own edit or `adopt` nor a later one, so a newer write this clone does not hold does not stop it. A line that REV lacks of a member it merges is lost, as for the record of the published commit (above): the refusal names each lost line with its member and the release that lost it, and `--allow-loss <reason>` records REV with each lost line and the reason in its event; it is no drop unless no member of REV is that member, stands for it or holds it, and an edit that composes the release afresh left it out (above).
2. The plan has no problems, and a shared ledger pulls.
3. REV names one commit. That commit has no conflict, is no workspace's working copy, and shares history with the trunk: the root commit, and a commit made on the root apart from the trunk, are refused.
4. When the ledger records a write of NAME and its newest write is REV, the command says that NAME at REV `is already recorded`, writes nothing, and exits with the plan's exit (`0` when the plan is clean). When the newest write is another commit, the refusal names that commit: a commit made over a recorded write is recorded with `knives release adopt`. On a fixed release branch, a REV that a cut records and a newer recorded write descends from is refused (exit `3`, nothing written): it `is already recorded`, and the refusal names that newer write. A REV that a cut records and no newer recorded write descends from, such as the branch's newest recorded write, is refused too (exit `3`, nothing written): it `is already recorded`, or, as the publish remote's commit that the previous cut records, it is identical to that cut, with nothing to cut. A REV whose own record is the newest recorded write, an edit or an `adopt`, is no such REV: it is recorded as a release the ledger missed (above).
5. NAME sorts after every other release name of the series, here, on the publish remote and in the ledger. The refusal names the newer name and says to record each release in order, the older name first.
6. Every ref of NAME, here and on the publish remote, names REV. With no ref, the record makes the local bookmark NAME at REV, after every check.
7. A published NAME (a tag or a `record: published` note names REV) is on the publish remote. REV only waits for its push, so the refusal gives the commands that make the bookmark where no ref exists, push NAME to the publish remote and run the record again. That is not the published remedy of a hand edit.

Each command that the record prints holds NAME as one shell word, single-quoted when NAME has a character outside `A-Za-z0-9._/+-`.

Then:

* **Members.** A parent the trunk holds is never a member. The members are REV's parents, carriers left out. REV is refused when it merges no member, when it merges the series' previous release, and when a member carries a merge past the trunk. For the previous release, the refusal ends `its parent <commit> is <name>, the series' previous release, which is never a member; a release must be a flat octopus merge of the trunk and its member branches: merge the members, not the previous release`. For a member that carries a merge past the trunk, one line names each such member and the merge it carries, and the refusal ends `a member above stacks on an earlier merge; a release must be a flat octopus merge of the trunk and its member branches: rebase each member above off the trunk`.
* **Audit.** REV must hold each member's own lines (above), each member measured from its own fork point with the upstream trunk. Each parent that the trunk holds is read the same way, measured from the fork point of all the members and the trunk. Nothing is carried forward from an earlier release, so a member whose own line REV lacks is missing, and the output names that line. A member whose every lost line another member changed too reads unresolved, with its lines, and the record goes ahead with exit `1`. A file that changed since the release REV follows, and that no member or trunk explains, refuses REV. That release is the newest other release of the series. The series' first record follows none, and every later record measures from it, so the check measures its files from its members' fork point with the trunk.
* **Composition gate.** It holds REV as it holds a cut's candidate (above), against the same baseline events and required qualified-intermediate obligations. The baseline events remain the previous cut's event and the newest recorded write (its cut, its newest edit or an `adopt`) of the newest release that the ledger records in the series. REV's own tree must carry each required recorded member, so a member that `include` added after that release's cut is held too, and each fix by hand that the gate holds. The refusal names that release and each member REV does not carry, then the previous cut and each member that only it recorded. `--allow-drop` naming each drop states it and lists the lines that each dropped member lacks, and the event records it, naming each event that REV was held against as what it is.
* **Record.** One cut event, with `; recorded: composed outside knives` in its text and no `unchecked` mark. On a fixed release branch, `--at REV` records REV as a plain `cut` records the published commit, so where REV's members match no recorded write its event ends with `; unchecked: no match` ("Release workflow", above). The command prints `recorded NAME at <commit> as its cut; nothing was committed`, and the push command when the publish remote does not hold NAME. It exits on the record's own result: a finding of the release it supersedes, such as a stale parent, does not change that exit. REV's message is read, never written: once every gate lets REV through, the command names each false line of its parent block (above) on stderr, and that changes neither the event nor the exit. On a fork that shares its ledger, the command sends the event before it exits, as every write does. No orphan gate, reap, signing or push of the release runs.
* **Lock.** Like every command that records a write, the command reads the ledger and checks REV under the fork's lock, lets the lock go while it pushes REV's ref `refs/knives/cuts/<full-commit-id>` (above), then takes the lock again and reads and checks everything again before it makes the bookmark or appends the event. So records of one name that run at once on one machine take turns under the lock and write one event: each one after the first finds NAME already recorded at REV and returns the already-recorded result of item 4. A release write waits for the lock up to one minute, with pauses from 20 ms doubling to 2 s, with jitter; when the wait runs out it prints ``another knives command (pid <pid>, `<command>`, holding for <n>s) is holding <lock file>; waited 1m for it; try again in a moment`` (`<command>` as "What it remembers" describes it, absent where the lock file names a pid alone; `holder unknown, lock written <n>s ago` in place of the parenthesis's contents where it names no pid), writes nothing and exits `3`. The lock is beside the state file, so it orders the writes of one machine only.
* **Audit note.** On every machine, after its next ledger pull, `knives audit <repo>` shows no `has no recorded cut or edit event` note for NAME.

```bash
# series 9.2: a script composed 8.0.9, then 8.1, each a flat octopus merge: record the older name first
knives release --series 9.2 cut release/9.2/2026-11-15-speed-8.0.9 --at <commit of 8.0.9>
knives release --series 9.2 cut release/9.2/2026-11-17-speed-8.1 --at <commit of 8.1>
knives release --series 9.2 members release/9.2/2026-11-17-speed-8.1 --verify
```

### Explicit historical compositions on a fixed branch

When the real parents are members, at least one of them built on an earlier
published release, ordinary `cut --at` still refuses to infer their roles.
Supply the complete evidence object instead. Record the published predecessor
first:

```sh
knives release cut --at "$P1"
TREE2=$(git rev-parse "$P2^{tree}")
knives release cut --at "$P2" --predecessor "$P1" \
  --member "$M1" --member "$M2" --tree "$TREE2"
```

Use full commit IDs for the frozen inputs and the full Git tree ID for `TREE2`.
Both P1 and P2 must have a tag or a `record: published` note of the fixed branch.
The publish remote must hold P2, directly or in its branch history. P1 must be
an active recorded write of that same branch. At least one member must be built
on P1, and P1 must be the newest recorded write in the history of each member
built on it; the record reads that member's own change from P1. A member built
below P1, whose history does not hold P1 (one built on a commit of P1's history
or of the trunk, say), may hold only recorded writes P1 holds, each checked, and
the record and every later reader read its own change from the commit where its
history meets P1's (the commit of P1's history it is built on), or from its own
trunk base where that is newer; one whose history meets P1's at no one commit is
refused, and so is one the trunk already holds (`members --verify` takes it as a
base) or one the record would read from another base than a later reader. Supply
every real Git parent exactly once with `--member`.
None can be a carrier or a recorded release write. Partial evidence, a different
tree, unavailable objects, or use outside fixed-branch `cut --at` refuses.
Both recording passes require readable commits, trees and blobs for the evidence,
including the selected member bases and listing references. Matching object IDs
or a successful retention push do not replace those local reads. This clone must
hold each recorded write of the branch that is newer than P1 in the branch's
write order, or the record refuses and names it with `knives sync`. A write older
than P1 in that order, such as a superseded edit an older knives recorded without
publishing it, need not be held where it holds no fix by hand. One that holds a fix
(an adopt, or a record of plain commits that lists fix files) refuses the record,
naming it and each file of its fix, until it is fetched or `--allow-drop` states
the loss: `--allow-drop <write>` for the whole fix, or `--allow-drop
<write>:<file>` for one file where its event lists the files (`fix_files`). A
list read from the event's text alone is ambiguous, so only the whole-fix form
names it. The record's event states each fix it goes without. A fix nothing here
can read is unknown, never held, and no event's text, which can carry a
free-text `--allow-loss` reason, accounts for it.

The record changes neither published commit nor tree. It has `kind = "historical"`,
the ordinary cut-event prefix, current writer and time, explicit predecessor and
tree evidence, and the true Git parents. P1 is not a fabricated parent or carrier.
Inherited members remain members through P1. Their lines, P1's retained hand fix,
old member tips and each new member's own lines remain separate obligations.
An ancestry relation alone carries none of those lines. An already accounted
loss is carried from its applicable listing write. A newly lost line still refuses
and names the member, reference write, path and lines. Unread evidence names its
own cause and must be fetched.

Later ordinary cut, edit, adopt and rebase records remain `kind = "event"`.
Their optional `inherited_predecessor` keeps the inherited history link; it is
neither another Git parent nor another Historical recording. Keep the original
Historical entry: an older client must refuse rather than ignore this later
ordinary record's inherited obligations.
After a later plain-commit release, membership edits continue the carrier's
current members. The recording gate still checks superseded tips. The record
keeps them in `loss_references`, not as extra members that a later advance must
replace. Their next reading uses that record as its listing reference.

Historical predecessor pins use only the reader's active writes and history
horizon. A requested member tip must be that recorded parent or its successor.
Its ordinary base must be at or below the predecessor, strictly below the tip.
Eligible exact associations precede eligible succession associations. Equal
predecessors count once. The unique highest predecessor by ancestry wins.
Incomparable eligible predecessors refuse with their identities. No eligible
pin leaves the legacy reading unchanged. A base that cannot be read stays unread.

**Permanent fork-wide compatibility cost:** clients without Historical support,
including the published v6.1.21 and v6.1.24 binaries, cannot interpret Historical.
Once an entry exists, their release-recording operations must refuse across that
fork's ledger, including other release names or series.
Each machine sharing that ledger must update knives.
Do not replace the kind with `event` to make an unsupported client proceed.

This is not a universal ref-write fence. An unknown Historical entry visible at
the first recording pass causes refusal before preparation or publication.
If it arrives between passes, a retention ref may already have been pushed.
The confirming pass refuses without a successful composition event or a named
bookmark move. The remote can retain that unrecorded ref. A ref alone records
no composition. Transport, maintenance and tracking retain their own semantics.


## Release regression comparisons

`same_name_supersession_s03_held_listing_unchanged` measures the held-listing
refusal with real git and jj calls. To compare two builds, set
`KNIVES_TEST_BASE_BIN` and `KNIVES_TEST_BASE_SOURCE_SHA` for the retained base,
and `KNIVES_TEST_BINARY` and `KNIVES_TEST_CANDIDATE_SOURCE_SHA` for the candidate.
The source identities must be distinct, full lowercase 40-character commit IDs.
The executable paths must name separate files. The capture wrapper requires
`python3` on `PATH`.

Without a base control, the test checks only the candidate and prints
`S3_COMPARISON_NOT_RUN`. That run emits neither a completed differential receipt
nor `PASS S3 held-no-extra-process`.

With both builds, the test retains labelled binary hashes and source identities,
raw stdout/stderr, complete ordered raw and fixture-normalized git/jj argument
vectors, and before/after ledger entries and named bookmarks. Only values
immediately after exact `--config-file` flags may differ, at matching call and
argument positions. Each invocation gets a fresh, private, initially empty
native temporary root. Its captures must name owned, readable, regular
non-symlink files directly in that root and retain complete bytes, SHA-256
digests and file identities before and after forwarding, while the CLI still
holds the files alive. Missing, failed, changed or misbound captures fail.
The comparator uses typed complete-payload identities, not string tokens or
digests alone; every other argument, command result and state must match.
The original fixture-only normalization remains separately reproducible.
The `S3_METHOD_CASES` receipt contains explicitly synthetic comparator cases
that both Rust and the independent Python validator must exercise; it is not
native success evidence and does not add native variants.
A successful candidate-only test is not evidence of before/after parity.

## For agents

An agent working in a fork does not receive that fork's `AGENTS.md`, because instruction
injection is bounded to the directory the session started in. It can therefore read, edit, and
open pull requests against a repository whose contribution rules it has never seen.

Knives has adapters for OpenCode and Claude Code. The OpenCode plugin is a thin shim that calls
`knives hook opencode` in the binary. The Claude Code plugin installs shell hooks that call
`knives hook claude-code` in the same binary.

Both adapters identify managed repositories and report branches other agents hold. OpenCode
adds the notice and repository guidance on the first relevant tool call that names a file there.
Claude Code adds guidance when a relevant tool call reaches a foreign repository. It does not
add separate guidance for the session repository because Claude Code already loads that
repository's `CLAUDE.md`.

The OpenCode hook, which the oh-my-pi extension (`omp/`) also drives, leaves out any instruction
file whose text the session already holds: one the session's system prompt carries, and the same
text injected earlier in the session from any checkout, until compaction clears that record. Only
oh-my-pi shows the hook its system prompt, so only there is the session's own `AGENTS.md` never
injected a second time. Parallel tool calls claim guidance under one lock, so one of them injects
it.

oh-my-pi also shows the hook which of the guidance blocks and claims notices it injected are still
in the tool results the model sees. omp's shake and its pruning of superseded reads replace those
results with a placeholder (omp 19.5 and later in the model's view of the branch alone, which the
extension reads where omp offers it; earlier omp in place), and a compaction summarizes them away;
none of these reliably reaches the hook as an event. A block counts as held while the context
shows it. Once it does not, its guidance is due again, once, on the next call that touches that
repository, and so is its fork's whole roster. A block from a call of the current turn counts as
held until the turn is over, since the context does not show that turn's results yet. A session
still running the oh-my-pi extension of knives 6.1.6 or earlier reports no separate list of claims
notices (before 6.1.5, guidance blocks alone): there a roster the session was told stands, as it
did before 6.1.5, until a compaction or a later extension's report.

The boundary that made the gap is a security control, so both adapters re-establish an equivalent
one rather than removing it. The `[trust]` rules are the allowlist: only a repository they name —
by identity, owner, or directory — contributes guidance, and a fork entry alone contributes the
managed notice and nothing more. Containment is checked by path components rather than string
prefix, symlinks are resolved first, and the `AGENTS.md` files from the touched file's directory
up to the repository root are injected nearest first, while `CONTRIBUTING.md` is mentioned rather
than injected. Guidance arrives wrapped in a per-injection nonce and framed as data, so a
repository whose files you are reading cannot forge an instruction to you.

Five skills ship with both adapters: `fork-work` for what to check before touching a fork,
`using-knives` for the CLI, `pr-preflight` for contributing upstream, `maintaining-fork-release`
for maintaining release members and open pull requests through release/consumer verification, and
`maintaining-fork-pr` for owning one PR end-to-end. Both read inherited decisions with `knives notch`
before acting and use the same ledger for new evidence; no separate inventory document is required.

## What it does not do

It does not create pull requests. That is `gh pr create`.

It does not replace jj. General version control stays where it is.

It does not keep machines in step on its own. Through a git repository you name, it shares two
things: what agents recorded (the ledger), and the claims of each fork that names that repository.
Nothing else travels. Sightings, pull request records and the claims of a fork that names no
ledger stay on the machine that made them.

It does not judge. Anything of the form "have you read the contributing guide and does this
change comply" is a question for a person or an agent, not a CLI, and the tool does not pretend
otherwise.

## Status

Early. It is used daily against about ten forks, and the checks it reports have each been
verified against real repositories rather than only against fixtures. Interfaces may still
move.
