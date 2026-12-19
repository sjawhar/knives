# Restoring a loss

Read this when a line of a drop sweep's net diff has no verdict: it is a loss to restore. `$t` and `<fork>` are as in [drop-sweep.md](drop-sweep.md). `$t/cand` and `$t/par` are the candidate and parent copies of the loss's `<path>`, as the count pass in drop-sweep.md writes them; run its two `file show` lines again for `<path>` if a later path overwrote them. Write `$t/fork` with `jj --ignore-working-copy file show -r <fork> 'root:"<path>"' > "$t/fork"`; when `<fork>` names several heads, write it from their merged tree instead, `$g show <tree>:<path> > "$t/fork"`, as drop-sweep.md's net diff does. Copy `$t/par` to `$t/restore`; the steps below change that copy.

- Restore by block and merge. Never type it. A **block** is the removed and added lines between two context lines.
- A block with a printed line goes back whole, with its settled lines. A settled line next to a loss can be part of the lost code.
- Put each block of the parent copy with no printed line back to its fork side. Then merge: `git merge-file -p "$t/cand" "$t/fork" "$t/restore"`, with the fork copy from `file show -r <fork>`. Rule on what it lands and on each conflict.
  - A line the candidate already holds at that place comes out once and is `carried`.
  - A place that the candidate rewrote is a conflict. Read it by hand, with the restore side as the lost block. `git merge-file --diff3` shows the full place.
  - A shared run of four or more lines with a letter or digit comes out once, between two conflicts. Each side needs it.
- Never use a two-way `diff` of parent and candidate. It pairs lines by text and loses parts of the block.
- The restore is a member, classified like others, never a drop. When the candidate does that work in a different place, put the restore there.
