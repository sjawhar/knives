# Fetching, claiming and stating work

Read this before `sync`, `preflight`, `start`, `finish`, `track` or `depends`, and when a command waits on a lock. What each does: its `--help`.

## `knives preflight`

It does not judge; pr-preflight owns the contribution gate.

## Claims: `start` and `finish`

What `start` and `finish` do, refuse and print: `knives start --help`, `knives finish --help`. After you check that nothing uses the workspace: `finish --force --why "<reason>"`.

Ordinary `start` rebuilds a missing shared workspace for the same named owner and identity kind.
No force is needed. The rebuilt claim records the current place and machine.
It keeps its start time and its reason unless `--why` supplies a new reason.
Existing-workspace and local-only resumes keep their original location metadata.

A rebuild publishes its leased resume before clearing stale registrations or creating the workspace.
If creation or the state save fails after publication, it does not release the claim automatically.
A workspace created before a save failure remains. Read the reported boundary and current state before another operation.
A confirmed earlier publication does not prove that the remote claim still has the same owner.

### Locks

- `start` and `finish` hold their branch's lock (`branch-locks/<owner>%2F<name>/<workspace>.lock` beside `state.json`), and the fork's lock only while they read the ledger; `track`, `depends`, `sync`, release writes, the sweep `finish` of a release claim runs, and `ledger migrate` hold the fork's lock (`fork-locks/<owner>/<name>.lock`). `sync` also holds the fork's sync lock (`sync-locks/<owner>%2F<name>.lock`) for its whole run, network included; only another `sync` of the fork waits on it. A command waits up to one minute, with pauses from 20 ms doubling to 2 s, with jitter, only for another that holds the same lock. The `state.json` write takes `state.lock`, also with a one-minute wait. Sighting and hook-session locks wait one second, with pauses from 20 ms to 200 ms.
- Each lock is the OS advisory lock on its file and ends with its process, also on SIGKILL. Never remove a lock file: a held lock belongs to a running process.
- When the wait runs out, the command exits `3`:

  ```text
  another knives command (pid 4242, holding for 73s) is holding <path>; try again in a moment
  ```

  With no readable pid it says `holder unknown, lock written 73s ago`.
- If the claim changed while a command ran (an older knives, or a hand edit), the save writes nothing to `state.json` and exits `3`; the workspace and the ledger event stay. Run `knives status` before you retry.
- A knives older than the fork locks takes only `state.lock`. Do not run it beside this one.

## State a PR link or dependency

Inference of a branch's PR can miss older or closed PRs and a superseding PR by someone else. State them with `knives track` and `knives depends` (their `--help`).

- A knives older than v6.1.0 cannot read a member-branch requirement: record one only when every machine that shares the fork's ledger runs v6.1.0 or later.
- `track --fork-only` is a legacy statement; placement never records fork-only (fork-work §3).
