# Recording a hand change on a release

Read this before you adopt a hand change on the release commit, when a release write refuses and tells you to run `knives release adopt`, and when a release write prints `could not check` or `is published`.

## `knives release adopt`

What it records and refuses: `knives release adopt --help`. Run it after any hand change on the release commit: a conflict resolved, a release log renumbered, a repair or restore, the fast-forward rebase before a push, or a new description or signature.

1. Read its counts. A renumbered heading line is expected there.
2. Exit `1`: it has already recorded. Repair the release, then adopt again.

- After a hand `jj restore --from <commit> --into <name> <path>...`, adopt with `--why`, then cut.

An adopt records the replaced write's parents, then each earlier write a
fast-forward added, labelled a carrier. Over a Historical record, or a write that
carries an inherited predecessor, it records them in the adopted commit's Git
parent order instead, with each member's recorded identity and branch labels and
a fast-forward's earlier write as a labelled carrier in its actual position.

After an advance, `adopt` reads each superseded tip the replaced write keeps as a loss reference. It reads each loss reference exactly once: a member parent of the adopted commit by its measure of that member, a member kept through an inherited predecessor against its listing reference, and every other one as a tip, one whose rewrite the adopted commit merges and one with no base included. Over an unchecked or absent write, the measure counts a member parent's lines against the automerge and charges none, as for every member parent there. A tip that the trunk contains and the adopted commit's parents reach has no change of its own to read, and the adopt says so (for a member parent, in the base lines it prints when it records). A tip this repository does not hold refuses the adopt. A line that write already lacks is not charged again. At a path it leaves conflicted, resolve the tip's listing reference strictly before that write by [the absent listing cut rule in releases.md](releases.md#an-absent-listing-cut). Carry a line forward only where the effective held reference lacks it too, and neither the merged content outside the conflict regions nor any side a region adds holds it. Bases do not count. Unreadable regions or an unread older reference carry nothing forward there.

Without `--allow-loss`, a lost line refuses the adopt (exit `3`, nothing written), naming each line. Review them, then put them back or use `adopt --allow-loss <reason>` to record the losses as `include --allow-loss` does. The reason must not be empty or only whitespace. It is separate from `--why`, which explains changes beyond the conflicts. The adopt keeps each tip in its own `loss_references`, also through another adopt, so the next cut charges none of the recorded lines again. A loss reference adds no membership; `--allow-drop` does not state these lines.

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
