# Recording, repairing, reaping and publishing a release

Read this when you finish a release by hand, when a write refuses or prints `could not check` or `is published`, when a reap keeps a cut, and before you push a release. Composition and edits: [release-composition.md](release-composition.md).

What a carrier is: `knives release cut --help`.

## `knives release adopt`

What it records and refuses: `knives release adopt --help`. Run it after any hand change on the release commit: a conflict resolved, a release log renumbered, a repair or restore, the fast-forward rebase before a push, or a new description or signature.

1. Read its counts. A renumbered heading line is expected there.
2. Exit `1`: it has already recorded. Repair the release, then adopt again.

- After a hand `jj restore --from <commit> --into <name> <path>...`, adopt with `--why`, then cut.

After an advance, `adopt` reads each superseded tip the replaced write keeps as a loss reference. A line that write already lacks is not charged again. At a path it leaves conflicted, carry a line forward only where the tip's newest listing write before it, held here, lacks it too, and neither the merged content outside the conflict regions nor any side a region adds holds it. Bases do not count. Unreadable regions or an unreadable earlier write carry nothing forward there.

Without `--allow-loss`, a lost line refuses the adopt (exit `3`, nothing written), naming each line. Review them, then put them back or use `adopt --allow-loss <reason>` to record the losses as `include --allow-loss` does. The reason must not be empty or only whitespace. It is separate from `--why`, which explains changes beyond the conflicts. The adopt keeps each tip in its own `loss_references`, also through another adopt, so the next cut charges none of the recorded lines again. A loss reference is no member; `--allow-drop` does not state these lines.

## When knives cannot check the release in hand

The line the write prints names the case and its remedy.

- `knives release adopt <name>` ends the `; unchecked:` mark.
- Never rewrite a commit the publish remote holds (`--ignore-immutable`), and never move a release behind it.

## When a write's push is refused

Every write a release command records — a cut, a `cut --at` record, a fixed branch's record, `include`, `drop`, `advance`, `rebase` and its drop of landed members, `adopt` — pushes its commit to the publish remote as `refs/knives/{cuts,edits,adopts}/<full commit id>` before it records it. Where the push is refused, the error names the commit, the remote, the ref and git's answer, no event is appended, and every bookmark is where it was before the command.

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
  builds a commit of its own after it. It moves no bookmark
  and appends no event, a withdrawal's included; the other writer's changes
  stay. The remote keeps that write's ref. The refusal names any event that
  already records its commit; otherwise, after a locked ledger read, it says
  the write is unrecorded. No reader treats the ref alone as a recorded write.
  Run the same command again against the fork as it is now.
- An error in that second check is no changed fork: the command names the
  write it pushed, says it moved no bookmark and appended no event, and fails
  with that error. Read the error before you run the command again.
- A `cut --at` whose second pass finds that another writer already recorded
  its same name at its same commit returns the normal already-recorded result,
  with no duplicate event or changed-fork refusal.

## When a refusal names a write this clone does not hold

knives' own fetch — `knives sync`, `knives start`, and `knives release adopt` where it fetches — brings every write the publish remote keeps under `refs/knives/{cuts,edits,adopts}/`. It stages them under `refs/knives-fetched/<remote>/`, makes each local root create-only, and indexes each root's commit as a hidden commit, so the gate reads the write as held, with no new visible commit and no new bookmark. A fixed branch's plain cut is the one exception: below.

- Run `knives sync`, then the refused command again.
- A line `<ref> is at <commit> here and at <commit> on <remote>: the local root was kept, not overwritten` means this clone's root of that write holds another commit than the remote's. knives never replaces a local root, and does not take the remote's commit under it.
- A write recorded before knives published its writes is on no remote. The stand-in below, or the fetch from where it lives, is the only way to read it.

## When a correction names a hidden write

On a fixed release branch, `cut --corrects WRITE` withdraws only a write that this clone made and then abandoned: this repository's operation history must show it visible before it became hidden. The walk follows every parent of an operation that merges others, up to 10000 operations. A write that knives' own fetch brought from another clone is indexed as hidden without ever becoming visible here. That import is not evidence of abandonment, and one clone never withdraws another clone's live write.

- A plain `cut` reads such an import, where the publish remote does not hold it, as a newest write this clone does not hold, as a clone that never fetched it does: the gate refuses the cut, and `knives release cut --allow-drop <commit>` records the publish remote's commit, not held against the write. That refusal says how to keep the write as `cut --corrects` says it (below), never `knives sync`, which changes nothing in a clone that already holds it. A newest write still visible here, or one whose history the walk could not read to its end, is held, and the gate's remedies apply.
- `cut --corrects` refuses an import and names the two other ways. Keep the write: move the branch to it and push it, or, where the publish remote's commit holds commits that the write lacks, record that commit and fix forward, as knives never moves the branch behind its publish remote. Or cut the publish remote's commit with `knives release cut --allow-drop <commit>`.
- Where the walk ends at its bound before it proves the transition, the refusal names keeping the write and running the correction in the clone that made it. It never guesses that a hidden write was abandoned.

## An absent listing cut

A member is normally read against the newest recorded write that lists it. An absent cut W has a held stand-in H only when all seven conditions hold:

1. The line is dated or a named series, not a fixed release branch.
2. W is a recorded knives cut, not withdrawn, with no carrier parent. Its text contains no `; unchecked:`, `; union:` or `; recorded: composed outside knives` mark.
3. H is the newest recorded, not withdrawn write before W, of an older release. This repository holds H with exactly W's recorded parents, in order.
4. Every other earlier write with those exact ordered parents is the write that H directly replaces as an adopt. H also records that same write as its measured baseline, not an automerge.
5. Where condition 4 applies, H records fix files. W records no waived, inconclusive or undecided fix of H, no absent H adopt, and no absent newest write.
6. No other earlier write of any release in the series could be rebased onto W's parents. It records another member count, or a held member has a change id that none of W's parents has. Missing commits prove nothing.
7. At least one of W's recorded parents has no bookmark. A first cut's fresh merge records a carried bookmark on every parent and cannot qualify.

Unclear event text fails the condition. The cut and advance use this same rule, as does the audit. The evidence line names the member, W and H, equal ordered parents and the fix check. Only a line H already lacked is carried forward. A line lost after H still needs `--allow-loss`. A newer write that lists only a descendant never stands in. Without this evidence, fetch the write the refusal names. No waiver makes an unread member readable.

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

Release commands never push a release name or a member branch: each command that records a write pushes only that write's own ref, `refs/knives/{cuts,edits,adopts}/<id>`, to the publish remote, before it records it. knives cannot tell at `cut` whether a later push signs (`git.sign-on-push`; jj's docs say what it signs: <https://docs.jj-vcs.dev/v0.45.1/config/#automatically-signing-commits>).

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

## Historical recording on a fixed branch

Use this only for an already published composition with explicit, frozen evidence.
Do not infer a parent's role from its position, bookmark or ancestry.

1. Fetch all required member, predecessor, reference and hand-fix objects.
2. Confirm publication of both releases by tags or the fixed branch's `record: published` notes.
3. Record the predecessor with `knives release cut --at <P1>`.
4. Read P2's real parent set and its Git tree ID.
5. Record P2 without changing its commit or tree:

```sh
knives release cut --at <P2> --predecessor <P1> \
  --member <M1> --member <M2> --tree <full-Git-tree-id>
```

Repeat `--member` for every real parent, exactly once. Each must be a member,
not a recorded write or carrier. P1 must be the newest active recorded write
of this fixed name in each member's history. The publish remote must hold P2.
All three new options form one evidence object and require fixed-branch `--at`.
Without it, ordinary unknown-parent refusals remain unchanged.

The Historical record keeps real parents separate from the inherited predecessor.
Member-own-line readers use eligible predecessor pins from their own active history.
The predecessor's inherited members and hand fixes remain separate obligations.
Review each refusal against its named member and listing reference. A line charge
includes its path and lines. A missing object or reference is not a genuine-loss
classification. Do not use a loss or drop override to fill an evidence gap.

Historical records have a lasting fork-wide compatibility cost. Knives v6.1.21
and v6.1.24 cannot interpret their kind. Their release-recording commands must
refuse on that fork, even for another release name or series. Upgrade every writer.
Do not edit a Historical entry into an ordinary event for an old client.

This does not fence all ref writes. When the unknown entry is present in the
first recording pass, refusal precedes preparation and publication. When it arrives
between passes, the remote may already hold a pushed retention ref. The second
pass must refuse without a successful composition event or named-bookmark move.
That retained, unrecorded ref is not a successful composition. Transport,
maintenance and tracking keep their actual semantics.

### Historical recording compatibility probes

Run these outside a shared development pod. Install the matching jj prerequisite
from the existing CI instructions first. Use only synthetic fixtures and local
bare repositories. No production or private ledger belongs in this run.

The ignored CLI probes require actual released binaries. They fail when an input
is missing or has the wrong version. A normal targeted run does not execute them
and is not compatibility proof. The between-pass probe exercises v6.1.24's two-pass
path. The v6.1.21 read and next-write probes remain required separately.

```sh
probe=$(mktemp -d /legion/scratch/tmp/knives-historical-probe.XXXXXX) || exit 1
for version in 6.1.21 6.1.24; do
  mkdir "$probe/$version" || exit 1
  curl --fail --location "https://github.com/sjawhar/knives/releases/download/v$version/knives-v$version-linux-x86_64.tar.gz" \
    --output "$probe/$version/knives-v$version-linux-x86_64.tar.gz" || exit 1
  curl --fail --location "https://github.com/sjawhar/knives/releases/download/v$version/SHA256SUMS" \
    --output "$probe/$version/SHA256SUMS" || exit 1
  (cd "$probe/$version" && sha256sum --check SHA256SUMS) || exit 1
  tar -xzf "$probe/$version/knives-v$version-linux-x86_64.tar.gz" -C "$probe/$version" || exit 1
done
export KNIVES_TEST_V6_1_21="$probe/6.1.21/knives-v6.1.21-linux-x86_64/bin/knives"
export KNIVES_TEST_V6_1_24="$probe/6.1.24/knives-v6.1.24-linux-x86_64/bin/knives"
sha256sum "$KNIVES_TEST_V6_1_21" "$KNIVES_TEST_V6_1_24"
TMPDIR=/legion/scratch/tmp cargo nextest run --all-targets --all-features --workspace \
  --run-ignored only -E 'test(historical_actual_)' \
  --success-output immediate --failure-output immediate
```

Keep each download, checksum result, binary digest, version, command status and
both output streams. A checksum or download failure stops the procedure. No result
is established by these instructions. Each old next-write probe must refuse without
an event or bookmark move. The between-pass probe also records the already-pushed
retention ref and verifies that no successful event records that write.

Repeat the non-ignored historical CLI regressions with the released repair binary:

```sh
KNIVES_TEST_BINARY=/absolute/path/to/released/knives TMPDIR=/legion/scratch/tmp \
  cargo nextest run --all-targets --all-features --workspace \
  -E 'test(historical_) | test(a_landing_with_no_recorded_write_beside_it_is_refused_whatever_its_bookmark)'
```

These synthetic probes do not prove recovery of a real history. That proof needs
the frozen full ledger series, refs and required Git objects, an independent
per-charge account, isolated destinations and before/after production-ref observations.
Keep unread evidence and genuine losses refused. A capability release does not
authorize a production reconstruction or a loss override.

### Member-own-line consumer inventory

The following are real CLI regressions, not source inspections. Each paired
control keeps a structurally readable record and removes Historical pinning.
It must reach the named reader rather than refuse at an earlier gate.
These are proof obligations until the tests run on the exact head.

| Reader | Regression | Discriminating control |
|---|---|---|
| Cut audit | `historical_cut_audit_uses_eligible_pins_and_has_a_discriminating_legacy_control` | The unpinned cut charges M1 with a changed inherited `fix.txt` line and exits `1`. The pinned cut exits `0` with the same structured parents and loss-reference fields. |
| Cut composition gate | `historical_gate_and_cut_audit_charge_only_the_members_own_new_loss` | Both cuts refuse the inherited member's newly lost line. Only the unpinned control also charges old M1 for that inherited line. |
| Edit held bases and edit losses | `historical_advance_and_include_reach_held_base_and_edit_loss_readers` | Advance and include each reach the loss check. Only the unpinned control charges remaining M2 for the inherited line. |
| Advance superseded-tip losses | The advance row of the same regression | Only the unpinned control additionally charges `M1@<old tip>` for the inherited line. |
| Adopt held bases | The non-superseded row of `historical_adopt_held_base_and_superseded_tip_losses_use_the_same_context` | The unpinned measure falsely charges M1 and exits `1`. The pinned measure exits `0`. |
| Adopt superseded-tip losses | The superseded row of the same regression | The unpinned old-tip reading refuses, exit `3`. The pinned reading records with no false old-tip loss. |

`historical_unread_held_base_stays_unread_in_edit_and_adopt` preserves the
legacy no-base result through both commands. The eligibility regressions use
`knives --json release members <name> --verify` to assert actual `fork_point`, charged paths and lines,
and exit codes. They cover off/on-predecessor rewrites, advances, old tips,
unrelated descendants, equal and incomparable predecessors, reversed ledger
order, below-base candidates, withdrawals, other subjects, `read_against` and
`ledger_as_of` horizons. The first-record regression also uses non-first-parent
ancestry. A record refuses if its actual member reading cannot start at its
explicit predecessor, including a predecessor below the ordinary base.
