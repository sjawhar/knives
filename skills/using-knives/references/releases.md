# Release routing, absent listing cuts and reap

Read this when the recorded write a member is read against (its listing reference) is a cut this clone does not hold, and when `knives release reap` keeps a cut. Composition and edits: [release-composition.md](release-composition.md).

What a carrier is: `knives release cut --help`.

The other release cases have their own references:

- Before you adopt a hand change on the release commit, when a release write refuses and tells you to run `knives release adopt`, and when a release write prints `could not check` or `is published`: [release-adopt.md](release-adopt.md).
- When the publish remote refuses a write's push, when a release write refuses or stops with an error after it has pushed, when a refusal names a write this clone does not hold, or when `cut --corrects` names a hidden write: [release-refusals.md](release-refusals.md).
- Before you push a release: [release-publishing.md](release-publishing.md).
- Before you run `knives release cut --at` to record releases already published on a fixed release branch: [release-historical.md](release-historical.md).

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

## `knives release reap`

What it keeps and why: `knives release reap --help`.

- A cut that something rests on stays with its refs; the reap names it. Move your own empty working copy with `jj new <live cut>` and reap again. Another workspace's working copy is its owner's to move.
- The quiet keep exits `0` with its `kept <name>` line: every descendant is reachable from the name's own ref on the publish remote or from a tag on those commits, and nothing else (no working copy, local bookmark or other ref) names one. The old name after the published remedy is kept this way.
