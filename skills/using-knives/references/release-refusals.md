# When a release write is refused

Read this when the publish remote refuses a write's push, when a release write refuses or stops with an error after it has pushed, when a refusal names a write this clone does not hold, or when `cut --corrects` names a hidden write.

## When a write's push is refused

Every write a release command records — a cut, a `cut --at` record, a fixed branch's record, `include`, `drop`, `advance`, `rebase` and its drop of landed members, `adopt` — pushes its commit to the publish remote as `refs/knives/{cuts,edits,adopts}/<full commit id>` before it records it. Where the push is refused, the error names the commit, the remote, the ref and git's answer, no event is appended, and the write moved no bookmark (an import of Git's refs before it may have moved a local bookmark that tracks a remote ref Git moved, as jj's own import does).

- Make the remote take the push, then run the same command again; it makes and records the write. Never `adopt` such a write, and never force the ref.
- A rebase and its drop of landed members are staged and pushed before either event is appended, and land together only after both pushes: a refused push of either moves no bookmark and leaves no commit of the rebase visible, so there is nothing to put back, and the same `knives release rebase` makes both again. A rebase whose step fails before its push (a move the `immutable_heads()` rule refuses, a read jj refuses) writes nothing either, and prints none of the report of the writes it staged.
- Every recording command (a cut, a `cut --at` record, a fixed
  branch's record, `cut --corrects`, `adopt`, `include`, `drop`, `advance`,
  `rebase`) releases the fork's lock while pushing. If the fork changes during that
  push, the command checks it again under the lock and may refuse with `the
  fork changed while … was pushed`. It names the changed check, bookmark,
  workspace or reason to keep a commit: for example another writer's bookmark
  of the new cut's name, a bookmark made on the commit `adopt` writes again,
  the write `cut --corrects` withdraws made visible again, a release another
  writer moved or tagged during a rebase's push, a commit the rebase moves
  that a tag made then holds under the checkout's `immutable_heads()`, a
  commit the rebase copies that a tag set or deleted then names, or a fixed
  branch's cut that recorded the publish remote's commit before the push and
  builds a commit of its own after it. Just before it records, it reads Git's
  refs once more, and refuses so too where, since its second check, a plain
  `git push` or a jj command moved a branch its checks read — the branch it
  writes or records, a dated cut of any series, the trunk or a rebase's
  target, a member branch, or any branch that keeps a commit from being an
  orphan — a workspace checked out the commit it records or stepped off
  work it alone kept, or a `git tag` set, moved or deleted a tag on the
  history it records. Its write moves
  no bookmark and appends no event, a withdrawal's included; the other
  writer's changes stay. The remote keeps that write's ref. The refusal names any event that
  already records its commit; otherwise, after a locked ledger read, it says
  the write is unrecorded. No reader treats the ref alone as a recorded write.
  Run the same command again against the fork as it is now.
- An error in that second check is no changed fork: the command names the
  write it pushed, says its write moved no bookmark and appended no event, and fails
  with that error. Read the error before you run the command again.
- A `cut --at` whose second pass finds that another writer already recorded
  its same name at its same commit returns the normal already-recorded result,
  with no duplicate event or changed-fork refusal.

## When a refusal names a write this clone does not hold

knives' own fetch — `knives sync`, `knives start`, and `knives release adopt` where it fetches — brings every write the publish remote keeps under `refs/knives/{cuts,edits,adopts}/`. It stages them under `refs/knives-fetched/<remote>/`, makes each local root create-only, and indexes each root's commit as a hidden commit, so the gate reads the write as held, with no new visible commit and no new bookmark. A fixed branch's plain cut is the one exception: below.

- Run `knives sync`, then the refused command again.
- A line `<ref> is at <commit> here and at <commit> on <remote>: the local root was kept, not overwritten` means this clone's root of that write holds another commit than the remote's. knives never replaces a local root, and does not take the remote's commit under it.
- A write recorded before knives published its writes is on no remote. An absent listing may resolve by [the absent listing cut rule in releases.md](releases.md#an-absent-listing-cut). Otherwise fetch it from where it lives.

## When a correction names a hidden write

On a fixed release branch, `cut --corrects WRITE` targets only the newest write. That target must be a write this clone made and then abandoned: this repository's operation history must show it visible before it became hidden. Only an eligible older chain write has the [same-name publication exception in releases.md](releases.md#an-absent-listing-cut). The walk follows every parent of an operation that merges others, up to 10000 operations. A write that knives' own fetch brought from another clone is indexed as hidden without ever becoming visible here. That import is not evidence of abandonment, and one clone never withdraws another clone's live write.

- A plain `cut` reads such an import, where the publish remote does not hold it, as a newest write this clone does not hold, as a clone that never fetched it does: the gate refuses the cut, and `knives release cut --allow-drop <commit>` records the publish remote's commit, not held against the write. That refusal says how to keep the write as `cut --corrects` says it (below), never `knives sync`, which changes nothing in a clone that already holds it. A newest write still visible here, or one whose history the walk could not read to its end, is held, and the gate's remedies apply.
- `cut --corrects` refuses an import and names the two other ways. Keep the write: move the branch to it and push it, or, where the publish remote's commit holds commits that the write lacks, record that commit and fix forward, as knives never moves the branch behind its publish remote. Or cut the publish remote's commit with `knives release cut --allow-drop <commit>`.
- Where the walk ends at its bound before it proves the transition, the refusal names keeping the write and running the correction in the clone that made it. It never guesses that a hidden write was abandoned.
