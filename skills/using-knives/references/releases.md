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

### Historical recording compatibility probes

Run every command in this section outside the shared development pod.
Use knives CI or an approved builds Job with the repository's matching jj version.
Keep caches, temporary files and evidence under `/legion/scratch/tmp`.
Use only public source, synthetic fixtures and local remotes in a public Job.
Never give that Job a credential or a private ledger.

The scenario executable uses the same `Lab` fixtures for Cargo, head and released
binaries. `KNIVES_TEST_BINARY` selects the CLI per call. The complete external
scenario requires both older binaries and all focused controls. Missing inputs,
wrong versions or wrong digests fail. The normal tests announce their external
dependencies and do not establish older-client compatibility.

Build the exact source revision supplied by the source owner:

```sh
scratch=$(mktemp -d /legion/scratch/tmp/knives-historical.XXXXXX) || exit 1
export TMPDIR="$scratch/tmp"
export CARGO_HOME="$scratch/cargo"
export CARGO_TARGET_DIR="$scratch/target"
mkdir -p "$TMPDIR" "$CARGO_HOME" "$scratch/head/bin" "$scratch/evidence/external" || exit 1
SOURCE_SHA=$(git rev-parse HEAD) || exit 1
cargo test --release --locked --test release_historical_record --no-run \
  --message-format=json >"$scratch/cargo.jsonl" || exit 1
HISTORICAL_TEST=$(jq -r \
  'select(.reason == "compiler-artifact" and .target.name == "release_historical_record" and .executable != null) | .executable' \
  "$scratch/cargo.jsonl") || exit 1
test -x "$HISTORICAL_TEST" || exit 1
cp "$CARGO_TARGET_DIR/release/knives" "$scratch/head/bin/knives" || exit 1
HEAD_BIN="$scratch/head/bin/knives"
EVIDENCE="$scratch/evidence"
sha256sum "$HEAD_BIN" "$HISTORICAL_TEST" || exit 1
```

Keep Cargo's JSON, the source SHA, toolchain versions and binary digests.
Copy the head binary before building mutants so a mutant cannot overwrite it.
Retain generation-pinned Job outputs. Verify their generation and digest after download.

Acquire the older public archives outside the credential-free build Job:

```sh
OLD_621_DIR="$scratch/old-621"
OLD_624_DIR="$scratch/old-624"
mkdir -p "$OLD_621_DIR" "$OLD_624_DIR" || exit 1
gh release download --repo sjawhar/knives v6.1.21 \
  --pattern knives-v6.1.21-linux-x86_64.tar.gz --pattern SHA256SUMS \
  --dir "$OLD_621_DIR" || exit 1
gh release download --repo sjawhar/knives v6.1.24 \
  --pattern knives-v6.1.24-linux-x86_64.tar.gz --pattern SHA256SUMS \
  --dir "$OLD_624_DIR" || exit 1
test -f "$OLD_621_DIR/knives-v6.1.21-linux-x86_64.tar.gz" || exit 1
test -f "$OLD_624_DIR/knives-v6.1.24-linux-x86_64.tar.gz" || exit 1
(cd "$OLD_621_DIR" && sha256sum --check --ignore-missing SHA256SUMS) || exit 1
(cd "$OLD_624_DIR" && sha256sum --check --ignore-missing SHA256SUMS) || exit 1
tar -xzf "$OLD_621_DIR/knives-v6.1.21-linux-x86_64.tar.gz" -C "$OLD_621_DIR" || exit 1
tar -xzf "$OLD_624_DIR/knives-v6.1.24-linux-x86_64.tar.gz" -C "$OLD_624_DIR" || exit 1
OLD_621="$OLD_621_DIR/knives-v6.1.21-linux-x86_64/bin/knives"
OLD_624="$OLD_624_DIR/knives-v6.1.24-linux-x86_64/bin/knives"
"$OLD_621" --version || exit 1
"$OLD_624" --version || exit 1
sha256sum "$OLD_621" "$OLD_624" || exit 1
```

The required extracted binary digests are:

| Version | SHA-256 |
| --- | --- |
| v6.1.21 | `43cedcf78ec22ad8fff4fc1b4760b00db60f5104dcf44b16cce473c5cd14b645` |
| v6.1.24 | `343e583d4af642f9af819b0311fb40824b51cf03205b114fab3e245c46765a93` |

Keep each archive, checksum file, checksum result and version output.
The fixture executable also checks these extracted binary digests.
`--ignore-missing` excludes checksum rows for platform archives not downloaded;
the selected archives must exist, and a failed or empty verification stops.
Do not substitute a rebuilt binary that only prints the expected version.

The source owner supplies the fourteen focused `.patch` files outside the release
branch. Set `CONTROL_PATCHES` to that directory. The proof owner builds each
independently from `SOURCE_SHA`, serially, in disposable source worktrees.
These commands belong to the proof owner, not a source worker forbidden VCS writes:

```sh
CONTROL_PATCHES=$(realpath -- "$CONTROL_PATCHES") || exit 1
controls="$scratch/controls"
mkdir -p "$controls" || exit 1
printf '[]\n' >"$controls/rows.json" || exit 1
for patch in "$CONTROL_PATCHES"/*.patch; do
  test -f "$patch" || exit 1
  name=${patch##*/}
  directory="$controls/${name%.patch}"
  git worktree add --detach "$directory" "$SOURCE_SHA" || exit 1
  git -C "$directory" apply --recount --unidiff-zero "$patch" || exit 1
  cargo build --release --locked --manifest-path "$directory/Cargo.toml" || exit 1
  mkdir -p "$directory/proof-bin" || exit 1
  cp "$CARGO_TARGET_DIR/release/knives" "$directory/proof-bin/knives" || exit 1
  binary="$directory/proof-bin/knives"
  patch_digest=$(sha256sum "$patch") || exit 1
  patch_digest=${patch_digest%% *}
  binary_digest=$(sha256sum "$binary") || exit 1
  binary_digest=${binary_digest%% *}
  jq --arg name "$name" --arg patch "$patch" --arg patch_sha256 "$patch_digest" \
    --arg binary "$binary" --arg binary_sha256 "$binary_digest" \
    '. + [{name: $name, patch: $patch, patch_sha256: $patch_sha256,
      binary: $binary, binary_sha256: $binary_sha256}]' \
    "$controls/rows.json" >"$controls/rows.next.json" || exit 1
  mv "$controls/rows.next.json" "$controls/rows.json" || exit 1
done
head_digest=$(sha256sum "$HEAD_BIN") || exit 1
head_digest=${head_digest%% *}
jq -n --arg source_sha "$SOURCE_SHA" --arg head_sha256 "$head_digest" \
  --slurpfile mutants "$controls/rows.json" \
  '{source_sha: $source_sha, head_sha256: $head_sha256, mutants: $mutants[0]}' \
  >"$EVIDENCE/external/mutants.json" || exit 1
```

The executable validates every patch and binary digest in `mutants.json`.
It requires the five P-row patches and the nine C1–C9 patches.
C10/C11 are deliberately unpinned and use valid legacy controls instead.
Keep the patches, build logs and manifest with the invocation captures.
No production option, environment switch or cargo feature disables Pins.

Run each ordinary case against the frozen head binary:

```sh
"$HISTORICAL_TEST" --list >"$EVIDENCE/registered-tests.txt" || exit 1
require_listed() {
  if ! grep --fixed-strings --line-regexp --quiet -- "$1: test" \
    "$EVIDENCE/registered-tests.txt"; then
    printf 'Required exact libtest case was not listed: %s\n' "$1" >&2
    return 1
  fi
}
for CASE in \
  historical_records_real_topology_and_inherited_provenance \
  historical_evidence_refusals \
  historical_pin_eligibility_and_precedence \
  historical_history_scope_and_legacy_differentials \
  historical_consumer_inventory \
  historical_preservation_controls \
  historical_record_preservation_refusals \
  historical_recording_state_transitions \
  historical_reader_writer_inventory \
  historical_report_readers; do
  require_listed "$CASE" || exit 1
  KNIVES_TEST_BINARY="$HEAD_BIN" KNIVES_TEST_CAPTURE_DIR="$EVIDENCE/$CASE" \
    "$HISTORICAL_TEST" --exact "$CASE" --nocapture || exit 1
done
require_listed historical_external_binary_scenarios || exit 1
KNIVES_TEST_BINARY="$HEAD_BIN" KNIVES_TEST_OLD_621="$OLD_621" \
  KNIVES_TEST_OLD_624="$OLD_624" KNIVES_TEST_CAPTURE_DIR="$EVIDENCE/external" \
  "$HISTORICAL_TEST" --exact historical_external_binary_scenarios \
  --ignored --nocapture || exit 1
```

Every invocation retains its actual argv, cwd, binary identity, complete streams,
direct exit and before/after entry and ref identities. Independent Git/jj reads
retain their actual outputs too. A nonlocal rehearsal destination stops the
runner before knives starts. Do not treat a green libtest line as the evidence.
Read the command captures and state changes.

The capture guard includes `ledger/.git` and every `ledger-repositories/*`
git directory beside it. Prepare each registry ledger's local git directory first.
The guard refuses an unjoined ledger before knives can derive a new network destination.

The external scenario checks both older clients' reads, transport and each valid
release operation. It first proves each operation without Historical.
It then introduces the actual Historical bytes and a later ordinary record.
The unknown-kind refusal must name the Historical file.
Only v6.1.24 has the tested between-pass state. Its already-pushed ref can remain
unrecorded. No v6.1.21 between-pass result is claimed.

After release, select the published release that contains the reviewed change.
The command below reads the latest release. Stop if its source does not contain that change.
Derive the tag and asset from its metadata, then verify the downloaded archive:

```sh
RELEASE_DIR="$scratch/published"
mkdir -p "$RELEASE_DIR" || exit 1
gh release view --repo sjawhar/knives --json assets,tagName,targetCommitish \
  >"$RELEASE_DIR/metadata.json" || exit 1
RELEASE_TAG=$(jq -er '.tagName' "$RELEASE_DIR/metadata.json") || exit 1
ASSET=$(jq -er '
  .tagName as $tag |
  [.assets[] | select(.name == ("knives-" + $tag + "-linux-x86_64.tar.gz")) | .name] |
  if length == 1 then .[0] else error("expected one published Linux x86_64 archive") end
  ' "$RELEASE_DIR/metadata.json") || exit 1
ARCHIVE="$RELEASE_DIR/$ASSET"
gh release download "$RELEASE_TAG" --repo sjawhar/knives \
  --pattern "$ASSET" --pattern SHA256SUMS --dir "$RELEASE_DIR" || exit 1
test -f "$ARCHIVE" || exit 1
(cd "$RELEASE_DIR" && sha256sum --check --ignore-missing SHA256SUMS) || exit 1
gh release view "$RELEASE_TAG" --repo sjawhar/knives \
  --json assets,tagName,targetCommitish >"$RELEASE_DIR/selected-metadata.json" || exit 1
gh attestation verify "$ARCHIVE" --repo sjawhar/knives --format json \
  >"$RELEASE_DIR/attestation.json" || exit 1
tar -xzf "$ARCHIVE" -C "$RELEASE_DIR" || exit 1
HEAD_BIN="$RELEASE_DIR/${ASSET%.tar.gz}/bin/knives"
"$HEAD_BIN" --version || exit 1
sha256sum "$ARCHIVE" "$HEAD_BIN" || exit 1
```

Compile the same test executable from the reviewed release source.
Repeat every scenario with this downloaded release binary as `HEAD_BIN`.
Rebuild the focused controls from that corresponding source.
Bind the merge, workflow source, tag, archive digest, attestation and binary digest.
Attest the downloaded archive, not the extracted executable.

These synthetic instructions establish no compatibility or real-history result.
The proof owner separately brackets every rehearsal batch with complete production
fork and ledger ref observations through narrowed read-only access.
Any failed observation or changed production ref fails that batch.
Private real-history recovery and charge classification remain outside the public Job.
The approved real-history route first reproduces the original refusal with the
verified v6.1.23 binary, or reports the explicit v6.1.24 substitution.
It then runs head P1 and attempts P2 only after P1 succeeds without a loss override.
A timeout, unread object or genuine loss is not successful recovery.

### Member-own-line consumer inventory

`historical_consumer_inventory` executes every semantic entry path below.
`historical_external_binary_scenarios` repeats them and applies focused controls
on the identical fixture state. The files and tests are proof inputs, not results.

Each command below follows `knives release --repo demo`.
`P2`, `P1`, `M1`, `M2`, `TREE2`, `BRANCH`, `WRITE`, `REV` and `TARGET` are fixture operands.

| Row | Consumer | Command after repository binding |
| --- | --- | --- |
| C1 | Candidate and committed cut audit | `cut` and `cut --at P2 --predecessor P1 --member M1 --member M2 --tree TREE2` |
| C2 | Composition gate | `cut` / `cut --at P2` |
| C3 | New/current held member | `include BRANCH` and `drop BRANCH --why 'fixture drop'` |
| C4 | Replaced old held member | `advance BRANCH` |
| C5 | Replaced-tip loss pass | `advance BRANCH` with a descendant holding the old tip |
| C6 | Adopt member measure | `adopt integration --why 'fixture resolution'` |
| C7 | Adopt superseded-tip losses | `adopt integration --why 'fixture resolution'` after a recorded advance and actual conflict resolution |
| C8 | Audit through member verification | `members integration --verify` |
| C9 | Withdrawal's member check | `cut --corrects WRITE` for an abandoned ordinary write |
| C10 | Deliberately unpinned carriage | `members --carries REV` and `members --census` |
| C11 | Deliberately unpinned release base | `rebase TARGET` with inherited members retained |

C3-drop retains its original comparator and adds the R11 duplicate-log drop shape.
K removes a trunk line before P1, and M1 restores it.
The synthetic Historical setup uses the reviewed-loss mechanism to account for
that inherited removal being undone. The compared drop receives no loss waiver.
The P1-based reader must charge M1's restoration. Its focused unpinned control
must execute the lossy drop without that charge.

The P-row comparisons cover off-predecessor rewrites, unrelated descendants,
below-base and inactive candidates. P5b removes only the ineligible candidate,
not the separate eligible association. Eligibility precedes precedence.
P6 alone compares the pre-change binary on a ledger without Historical.
Its inconclusive readings retain a real ordinary listing write, then repeat
with that non-newest listing absent in an independent clone, then with a held
listing write that holds the subject's non-blank lines of the member's added file.
The actual v6.1.24 binary must record the requested inconclusive member.
An earlier refusal cannot satisfy the comparison.
The ordinary unknown-parent refusal runs at E1. H4-durable-fields covers durable
fields and current stamping, not line-level delta proof. C1/C8 provide separate
line-level controls. H5-H6 covers inherited updates, independent-machine
transport and L1-L3 preservation at the next composition.
`historical_preservation_controls` covers L4-L7.
HL1–HL3 independently refuse a missing kept line, retained fix or new member line
at the Historical command itself.
P4-P10 covers unique-highest and incomparable predecessors.
`historical_report_readers` covers N1-head-N2.
P6-head-control proves ordinary operations against head; the complete external
scenario still requires head and actual v6.1.21/v6.1.24 compatibility probes.
N1 compares every semantic field exactly. Only the old client's UnknownKind
problem and consequent exit differ. The captured reports retain actual numeric
`forge.elapsed_ms` observations, which are excluded from equality alone.
N2 checks the newest recorded write's unchecked note in `report.notes`, not findings.

