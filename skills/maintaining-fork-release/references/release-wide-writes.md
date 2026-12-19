# Release-wide writes

Read this before a release-wide write: a release rebase, a member rehome an owner handed back as `rehome needed`, or a hand resolution on the release commit (step 4).

## The barrier

1. Stop admitting owners for that repository.
2. Wait until every affected member claim is released. Hold the release claim while you integrate: it is the write lease for release refs, not leave to push an owner's PR head.
   - `knives start <release name> --why <reason>` takes the release claim. `knives finish <release name>` releases the claim.
   - Make each hand resolution on the release commit in the claim's workspace. The claim's working copy rests on the root commit, and a release write moves no working copy. So before each hand resolution, run `jj new <release name>` there. Resolve, run `jj squash`, move the working copy back off the release (`jj new 'root()'`), and record it with `knives release adopt`: adopt refuses to write a release's parent lines again while a working copy rests on a commit above it.
   - A working copy of another workspace (the main checkout's, say) that rests on a release commit keeps it after `finish`, so move that working copy off (`jj new 'root()'`) before `finish`. What `finish` abandons and what keeps a superseded release: `knives finish --help`, `knives release reap --help`.
3. Check again just before the write that no member claim exists. A new external claim means back off. Other repositories continue.

## Rebase and check each member

- Pick the target from the need: `knives release --repo <repo> rebase [<target>]`. Record `rehome:` with the target and the resulting release commit.
- Exit `0` is not enough. Each affected member must be on the target, keep its patch and have no conflicts:

  ```sh
  knives release --repo <repo> members <release> --verify
  jj -R <checkout> --ignore-working-copy log -r '<target> ~ ::<member-commit>' --no-graph   # per member; empty: the target is an ancestor
  ```

  Content carriage does not prove that a member moved. A member still on the old base is unresolved work.
- A member with no conflict left can still be broken. At each rebased tip, conflicted or clean, run the type checker and its own tests, and audit the new trunk call sites against what the member changed. Repair a break on the member, not on the release commit.

## Hand resolutions on the release commit

- knives resolves only the release-log union ([README.md, "Release workflow"](../../../README.md#release-workflow)). Every other release conflict, a renumber of two blocks that claim one version, and a repair of the composition are yours, on the release commit.
- Record each with `knives release adopt <release>` before the next write. Read its counts: a renumbered heading line is expected; any other missing line is a lost change to repair.
- Follow any remedy `adopt` or a refusal prints, step by step, in its order. The `using-knives` skill's [release-adopt.md](../../using-knives/references/release-adopt.md) has notes on each: "knives release adopt", "When knives cannot check the release in hand", "The published remedy".
- For an absent listing write, follow the shared [stand-in and same-name published supersession rule](../../using-knives/references/releases.md#an-absent-listing-cut).

## After the write

- Resume verification for all affected PR heads. Never push a rewritten head without its claim and fresh verification. Keep its original, expected and candidate heads separate in the re-dispatch.
- If an external actor moves a branch under an owner, inspect the content from old to new. For trunk-only movement, record the original head, the new head and the reparented candidate commits. The owner then reviews and tests again before it pushes.
- A verdict covers one tree. A conflict with the user's intent needs a real decision.
