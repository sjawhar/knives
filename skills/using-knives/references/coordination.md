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

- `start` and `finish` hold their branch's lock (`branch-locks/<owner>%2F<name>/<workspace>.lock` beside `state.json`), and the fork's lock only while they read the ledger; `track`, `depends`, `sync`, release writes, the sweep `finish` of a release claim runs, and `ledger migrate` hold the fork's lock (`fork-locks/<owner>/<name>.lock`). `sync` also holds the fork's sync lock (`sync-locks/<owner>%2F<name>.lock`) for its whole run, network included; only another `sync` of the fork waits on it. A command waits for a fork's or sync lock up to one minute, with pauses from 20 ms doubling to 2 s, with jitter, only for another that holds the same lock. A `start` or `finish` waits for its branch's lock as for the ledger's locks below, while its holder shows work and with the same line: the holder may be waiting as long for the ledger. The `state.json` write takes `state.lock`, also with a one-minute wait. Sighting and hook-session locks wait one second, with pauses from 20 ms to 200 ms.
- On a fork that shares its ledger, every command that carries the ledger takes `ledger.lock` (beside `state.json`) or the ledger git directory's `knives-transport.lock`: the claim change of `start` and `finish`, the send at the end of every write, `ledger sweep` and its passes, the pull before a decision, and `ledger migrate`. Each waits for each of them while the holder shows work: a holder writes a sign of work into the lock file every ten seconds, and the waiter gives up after a minute with no sign, or after 45 minutes however the holder works. It waits fifteen minutes for a holder that writes no signs, such as an older knives. `KNIVES_LEDGER_LOCK_WAIT`, in whole seconds, sets a fixed wait of that long in place of all this. Its first try that finds one held prints one line on stderr before it waits. One wait is shorter: `ledger migrate` pulls while it holds every fork's lock and `state.lock`, so its pull waits up to one minute for each transport lock. Do not run `ledger migrate` of an older knives beside a newer one: they take the locks in opposite orders, and one of them fails after a minute. The line:

  ```text
  knives: another knives command (pid 4242, `knives ledger sweep`, holding for 45s) is holding <path>; waiting for it while it shows work, up to 45m
  ```

  A command that prints it is waiting, not hung: let it finish, and do not start it again beside itself. Its line ends `waiting up to 15m for it` for a holder that writes no signs. A wait for a transport lock while the command holds `ledger.lock` (a claim change, a sweep, a send) waits no longer than that hold has left of its twelve minutes for fetches, pushes and such waits, and its line names that shorter wait: `waiting up to 12m for it`, or less. No line does not prove no wait: the line is best-effort, and is lost where knives cannot make the thread that writes it. A wait of zero (`KNIVES_LEDGER_LOCK_WAIT=0`) prints no line and gives up at its first try. A `ledger sweep` that cannot read the registry or a destination tries `ledger.lock` once, only to record that failure, and does not wait.
- Each lock is the OS advisory lock on its file and ends with its process, also on SIGKILL. Never remove a lock file: a held lock belongs to a running process. A holder stopped by a signal (SIGSTOP) keeps its lock but writes no signs of work, so its waiters give up a minute later. The signs come from a thread of the holder's own, so a holder whose own work hangs keeps writing them, and keeps its waiters until the 45 minutes run out.
- When the wait gives up, the command exits `3` (a pull before a decision instead reports it among that command's problems), saying why and what the holder last did:

  ```text
  another knives command (pid 4242, `knives finish feat/x`, holding for 400s) is holding <path>; it wrote no sign of work for 1m (its last, 61s ago: pushing the ledger for 75s); waited 185s for it; try again in a moment
  ```

  The holder's command words appear where its knives writes them into the lock file; an older knives writes its pid alone. With no readable pid it says `holder unknown, lock written 73s ago`. After 45 minutes it says `waited 45m for it, the longest this command waits for it however its holder works`; for a holder that writes no signs, `waited 15m for it`; after a fork's, sync or `state.lock`'s minute, `waited 1m for it`. A moment with no sign, as when one holder hands the lock to the next, ends no wait: only a minute with none does.
- If the claim changed while a command ran (an older knives, or a hand edit), the save writes nothing to `state.json` and exits `3`; the workspace and the ledger event stay. Run `knives status` before you retry.
- A knives older than the fork locks takes only `state.lock`. Do not run it beside this one.

## State a PR link or dependency

Inference of a branch's PR can miss older or closed PRs and a superseding PR by someone else. State them with `knives track` and `knives depends` (their `--help`).

- A knives older than v6.1.0 cannot read a member-branch requirement: record one only when every machine that shares the fork's ledger runs v6.1.0 or later.
- `track --fork-only` is a legacy statement; placement never records fork-only (fork-work §3).
