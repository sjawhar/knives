# Recording, repairing, reaping and publishing a release

Read this when you finish a release by hand, when a write refuses or prints `could not check` or `is published`, when a reap keeps a cut, and before you push a release. Composition and edits: [release-composition.md](release-composition.md).

What a carrier is: `knives release cut --help`.

## `knives release adopt`

What it records and refuses: `knives release adopt --help`. Run it after any hand change on the release commit: a conflict resolved, a release log renumbered, a repair or restore, the fast-forward rebase before a push, or a new description or signature.

1. Read its counts. A renumbered heading line is expected there.
2. Exit `1`: it has already recorded. Repair the release, then adopt again.

- After a hand `jj restore --from <commit> --into <name> <path>...`, adopt with `--why`, then cut.

## When knives cannot check the release in hand

The line the write prints names the case and its remedy.

- `knives release adopt <name>` ends the `; unchecked:` mark.
- Never rewrite a commit the publish remote holds (`--ignore-immutable`), and never move a release behind it.

## The published remedy

A dated or series release is **published** when a tag names its commit, or a `record: published …` notch on the release names that commit in its evidence. Consumers were given that commit, so a hand edit R cannot be recorded under the name while the publish remote lacks R, nor when every parent of R is a carrier. `adopt` and every write then print one line, `<name> is published (<what marks it>), so a hand edit cannot be recorded under it: …`. Follow its steps in order:

1. Move `<name>` back to its published commit or, when every parent of R is a carrier, to W, the recorded write R sits on. The step gives `jj bookmark set <name> -r <commit> --allow-backwards` when the local name sits at R.
2. If the working copy is on R or on an empty commit on R: `jj new 'trunk()'`. Never `jj new <W>`.
3. Cut a new dated name.
4. `jj restore --from <R> --into <new name>`, then `knives release adopt <new name> --why '<what the edit does>'`.
5. Where the publish remote lacks R: `jj abandon <R>`. When something else rests on R, the line ends `then stop: <R> is not to be abandoned, as …`; stop there.
6. `jj bookmark forget <name>`. Never `jj bookmark delete`: a push carries a delete to the remote.

The remedy never moves the old name or its tag on the publish remote.

### The new cut's expected exit 1

The cut of step 3 exits `1` once in two states. It is still written, and the later steps end the finding.

- `<name>@<remote>` names another commit than step 1 moved `<name>` to. The cut prints `<name> names both <a> and <b>, and their trees differ (<n> files)`. Step 6 ends it.
- The remote lacks R, and R descends from the step 1 target. The cut takes `--allow-drop <commit>` for each commit the remedy names and must print `--allow-drop: nothing dropped: the <n> commit(s) the cut does not carry are still visible: …` with exactly those commits; its reap must print `kept <name>: it has descendants, whose heads are …`. Any other answer is a stop. Steps 5 and 6 end it.

## `knives release reap`

What it keeps and why: `knives release reap --help`.

- A cut that something rests on stays with its refs; the reap names it. Move your own empty working copy with `jj new <live cut>` and reap again. Another workspace's working copy is its owner's to move.
- The quiet keep exits `0` with its `kept <name>` line: every descendant is reachable from the name's own ref on the publish remote or from a tag on those commits, and nothing else (no working copy, local bookmark or other ref) names one. The old name after the published remedy is kept this way.

## Publishing

Release commands never push a release name, tag or branch.
Each write pushes its commit and every member commit the publish remote lacks.
The remote keeps the write under `refs/knives-kept/`, which consumers do not read, even if a later write drops a member.
knives cannot tell at `cut` whether a later push signs (`git.sign-on-push`; jj's docs say what it signs: <https://docs.jj-vcs.dev/v0.45.1/config/#automatically-signing-commits>).

- Where the repository signs on push, publish in this order, so that the published release's parent lines name its signed members. Take `R` as `(remote_bookmarks(remote=<publish-remote>)..<name>) & mutable() & author_email(exact:"<user.email>") & ~signed() & ~<name>`, where `<user.email>` is what `jj config get user.email` prints, written exactly.
  1. Where `jj log -r '<R>'` lists a commit, `jj sign -r '<R>'`.
  2. `knives release adopt <name>`.
  3. Go on only when `jj log -r '<R>'` lists nothing and `knives release members <name> --verify` names no false parent line (its JSON `false_parent_lines` is empty) and does not exit `3`; its exit `1` for other findings does not hold the push. Where `jj log -r '<R>'` still lists a commit, repeat from step 1.
  4. Push a new release name: `jj git push --remote <publish-remote> --bookmark <name>`.
  5. After that push, `knives release adopt <name>` on the same machine; it records the signed copy.

  A fixed release branch takes steps 1 to 3, then the fast-forward below in place of steps 4 and 5.
- Where the repository does not sign on push, publish a new release name with `jj git push --remote <publish-remote> --bookmark <name>`.
- A release pushed in the old order, before its members were signed, as sjawhar/rocq's `a635833c` was: `adopt` records the published commit as it is and names its false lines, and `members --verify` exits `1` on it. There is no repair of a published message, because knives never moves a published name. The next knives write of the series writes a true block.

A release the publish remote moves only forward (a fixed release branch) needs a fast-forward: a knives write does not descend from the published head.

```sh
jj git fetch --remote <publish-remote>
old=$(jj log -r '<name>@<publish-remote>' --no-graph -T commit_id)
pre=$(jj log -r <name> --no-graph -T commit_id)
jj rebase -r <name> -d <parent-1> -d <parent-2> -d "$old"     # every parent in order, then the published head
jj restore --from "$pre" --into <name>                         # put the write's tree back
JJ_USER='<author>' JJ_EMAIL='<email>' jj metaedit --update-author <name>   # only to change the author
knives release adopt <name> --why "fast-forward of $pre onto the published head $old"
git push <publish-remote> "$(jj log -r <name> --no-graph -T commit_id):refs/heads/<name>"
```

- Adopt after the last rewrite and before the push: the publish ref still names the old head then, so `adopt` reads it as a carrier.
- Change the author only with `jj metaedit`. Git plumbing drops jj's `change-id` header, and another machine then cannot read the pushed copy as a carrier.
- Push with no `+` and no `--force`, and stop when git refuses. Never `jj git push` here: it moves the remote branch whenever it is where jj last fetched it, which hides the non-fast-forward refusal.
- Record each release before the next is published on it. How to record a release published by hand: `knives release cut --help`.
