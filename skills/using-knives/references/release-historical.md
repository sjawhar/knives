# Recording a published historical composition

Read this before you record a release already published on a fixed release branch with `knives release cut --at <P2> --predecessor <P1>`.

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
Keep the predecessor's inherited members, hand fixes and old-tip obligations: each remains a separate obligation.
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
