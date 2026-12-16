# Recording, repairing, reaping and publishing a release

Read this when you finish a release by hand, when a write refuses or prints `could not check` or `is published`, when a reap keeps a cut, and before you push a release. Composition and edits: [release-composition.md](release-composition.md).

What a carrier is: `knives release cut --help`.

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

After an advance, `adopt` reads each superseded tip the replaced write keeps as a loss reference. It reads each loss reference exactly once: a member parent of the adopted commit by its measure of that member, a member kept through an inherited predecessor against its listing reference, and every other one as a tip, one whose rewrite the adopted commit merges and one with no base included. Over an unchecked or absent write, the measure counts a member parent's lines against the automerge and charges none, as for every member parent there. A tip that the trunk contains and the adopted commit's parents reach has no change of its own to read, and the adopt says so (for a member parent, in the base lines it prints when it records). A tip this repository does not hold refuses the adopt. A line that write already lacks is not charged again. At a path it leaves conflicted, resolve the tip's listing reference strictly before that write by [the rule below](#an-absent-listing-cut). Carry a line forward only where the effective held reference lacks it too, and neither the merged content outside the conflict regions nor any side a region adds holds it. Bases do not count. Unreadable regions or an unread older reference carry nothing forward there.

Without `--allow-loss`, a lost line refuses the adopt (exit `3`, nothing written), naming each line. Review them, then put them back or use `adopt --allow-loss <reason>` to record the losses as `include --allow-loss` does. The reason must not be empty or only whitespace. It is separate from `--why`, which explains changes beyond the conflicts. The adopt keeps each tip in its own `loss_references`, also through another adopt, so the next cut charges none of the recorded lines again. A loss reference adds no membership; `--allow-drop` does not state these lines.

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
- A write recorded before knives published its writes is on no remote. An absent listing may resolve by [the rule below](#an-absent-listing-cut). Otherwise fetch it from where it lives.

## When a correction names a hidden write

On a fixed release branch, `cut --corrects WRITE` targets only the newest write. That target must be a write this clone made and then abandoned: this repository's operation history must show it visible before it became hidden. Only an eligible older chain write has the [same-name publication exception below](#an-absent-listing-cut). The walk follows every parent of an operation that merges others, up to 10000 operations. A write that knives' own fetch brought from another clone is indexed as hidden without ever becoming visible here. That import is not evidence of abandonment, and one clone never withdraws another clone's live write.

- A plain `cut` reads such an import, where the publish remote does not hold it, as a newest write this clone does not hold, as a clone that never fetched it does: the gate refuses the cut, and `knives release cut --allow-drop <commit>` records the publish remote's commit, not held against the write. That refusal says how to keep the write as `cut --corrects` says it (below), never `knives sync`, which changes nothing in a clone that already holds it. A newest write still visible here, or one whose history the walk could not read to its end, is held, and the gate's remedies apply.
- `cut --corrects` refuses an import and names the two other ways. Keep the write: move the branch to it and push it, or, where the publish remote's commit holds commits that the write lacks, record that commit and fix forward, as knives never moves the branch behind its publish remote. Or cut the publish remote's commit with `knives release cut --allow-drop <commit>`.
- Where the walk ends at its bound before it proves the transition, the refusal names keeping the write and running the correction in the clone that made it. It never guesses that a hidden write was abandoned.

## An absent listing cut

A member is normally read against the newest recorded write that lists it. A held reference, absent-newest protection and a valid stand-in take precedence over same-name supersession. An absent cut W has a held stand-in H only when all seven conditions hold:

1. The line is dated or a named series, not a fixed release branch.
2. W is a recorded knives cut, not withdrawn, with no carrier parent. Its text contains no `; unchecked:`, `; union:` or `; recorded: composed outside knives` mark.
3. H is the newest recorded, not withdrawn write before W, of an older release. This repository holds H with exactly W's recorded parents, in order.
4. Every other earlier write with those exact ordered parents is the write that H directly replaces as an adopt. H also records that same write as its measured baseline, not an automerge.
5. Where condition 4 applies, H records fix files. W records no waived, inconclusive or undecided fix of H, no absent H adopt, and no absent newest write.
6. No other earlier write of any release in the series could be rebased onto W's parents. It records another member count, or a held member has a change id that none of W's parents has. Missing commits prove nothing.
7. At least one of W's recorded parents has no bookmark. A first cut's fresh merge records a carried bookmark on every parent and cannot qualify.

Unclear event text fails the condition. The cut and advance use this same rule, as does the audit. The evidence line names the member, W and H, equal ordered parents and the fix check. Only a line H already lacked is carried forward. A line lost after H still needs `--allow-loss`. A newer write that lists only a descendant never stands in.

**Same-name published supersession** applies only to an earlier unresolved absent listing W:

- Choose the newest later active recorded write P on the exact same release name R, in this repository's existing write order. P must differ from W and be held here. The existing publish-ref, tag or R's `record: published` note predicates must prove P published. This applies to fixed branches, dated names and named series.
- Another name or repository, wrong order, a withdrawn or unheld P, or missing, invalid or ambiguous proof does not qualify. Independent publication evidence for W prevents qualification. Failed or conflicted required publication reads are errors, not absence. A live write gains no exception.
- Skip qualified W only as a content reference. Resolve the next older listing of the same member by these same rules, including the stand-in conditions. An older absent listing that does not qualify stays unread, and an unreadable held tree is an error. No older listing means evidenced zero carried-forward lines, not ordinary `Unlisted` or permission to lose or drop anything. Only lines the effective held reference already lacked carry forward.
- The report names R, each skipped W and its qualifying P, and the effective held reference, unread older listing or zero. Publication proves no composition, ancestry or hand fix. Structural reconstruction requires a qualified ordinary native Cut with explicit, nonempty actual full-ID parents and no carrier labels. Adopt, other Edit, Historical, inherited-history, plain, recorded-outside and ambiguous legacy shapes stay `Unproven`.
- Previous-cut and newest-write members remain required, alongside obligations from qualified intermediate writes, hand fixes and old tips. Ordinary same-change-ID succession and the `--allow-loss`/named `--allow-drop` classifier still apply. Each writer keeps its computed references and adds each accepted lost member once only when that member's comparison used qualified supersession. Drops gain no reference, and existing member/evidence roles stay: a loss reference adds no membership or parent. Cut writers do not copy every earlier event's `loss_references`. Later reads find those events through `lists_at`.
- Edit/adopt-only histories without a recorded Cut retain qualified intermediate obligations only from older active writes within the caller-scoped baseline, excluding newest/out-of-scope writes without changing previous-Cut horizons or same-change/direct-parent exclusions.

Supersession withdraws nothing and adds no command, flag, event kind or ledger field. `cut --corrects` keeps its fixed-only, newest-target and local-abandonment rules. Only an eligible older compose-afresh chain step may use the shared later-publication exception without its object or operation log. Live or published writes stay protected. Ordinary withdrawal evidence remains `[W, Q]`, where Q is the commit the correction records. P is transient report and `Verdict` evidence, not a new ledger field.

If neither reference rule resolves the listing, fetch the write the refusal names. No waiver makes an unread member readable.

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

Release commands never push a release name or a member branch: each command that records a write pushes only that write's own ref, `refs/knives/{cuts,edits,adopts}/<id>`, to the publish remote, before it records it. knives cannot tell at `cut` whether a later push signs (`git.sign-on-push`; jj's docs say what it signs: <https://docs.jj-vcs.dev/v0.46.0/config/#automatically-signing-commits>).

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
not a recorded write or carrier. At least one member must be built on P1, and
P1 must be the newest active recorded write of this fixed name in each such
member's history. A member built below P1, whose history does not hold P1 (one
built on a commit of P1's history or of the trunk, say), may hold only recorded
writes P1 holds, each one checked; its own change is read from the commit where
its history meets P1's, the commit of P1's history it is built on, or from its
own trunk base where that is newer. One whose
history meets P1's at no one commit is refused, and so is one the trunk already
holds.
The publish remote must hold P2. This clone must hold every
recorded write of the name newer than P1 in the branch's write order. One older
than P1 that it does not hold is not asked for unless it holds a fix by hand (an
adopt): then the record refuses, naming each file of the fix, until it is
fetched or `--allow-drop` records the loss: `--allow-drop <adopt>` for the whole
fix, or `--allow-drop <adopt>:<file>` for one file where its event lists the
files. A list held only in the event's text is ambiguous: only the whole-fix
form names it.
`--predecessor`, `--member` and `--tree` form one evidence object and require fixed-branch `--at`.
Without it, ordinary unknown-parent refusals remain unchanged.

Both recording passes read the required commits, trees and blobs, including
selected member bases and listing references. Equal object IDs are not a
readability check. A successful retention push does not replace these reads.

The Historical record keeps real parents separate from the inherited predecessor.
Member-own-line readers use eligible predecessor pins from their own active history.
The predecessor's inherited members and hand fixes remain separate obligations.
Later ordinary records remain `kind = "event"`. Their optional
`inherited_predecessor` retains the history link without adding a Git parent.
The original Historical entry remains part of the ledger.

An inherited plain record continues its carrier's current members. The gate
checks superseded tips before recording them separately in `loss_references`.
They are listing obligations, not extra editable members. Later reads use that
record as their reference, so a legitimate member advance does not revive an old tip.

Review each refusal against its named member and listing reference. A line charge
includes its path and lines. A missing object or reference is not a genuine-loss
classification. Do not use a loss or drop override to fill an evidence gap.

Historical records have a permanent fork-wide compatibility cost. Clients without
Historical support include the published v6.1.21 and v6.1.24 binaries.
Their release recording must refuse even for another release name or series.
Each machine sharing that ledger must update knives. Do not change Historical
into Event for an unsupported client. There is no all-machines-updated prerequisite.

This does not fence all ref writes. When the unknown entry is present in the
first recording pass, refusal precedes preparation and publication. When it arrives
between passes, the remote may already hold a pushed retention ref. The second
pass must refuse without a successful composition event or named-bookmark move.
That retained, unrecorded ref is not a successful composition. Transport,
maintenance and tracking keep their actual semantics.
