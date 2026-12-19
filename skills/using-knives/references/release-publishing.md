# Publishing a release

Read this before you push a release.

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
