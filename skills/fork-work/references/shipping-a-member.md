# Ship the fork member, and open the upstream PR alongside

Read this before you do any of these to a fork member: push it to the fork remote, record its review, give it to the release-claim holder, pin or deploy its release in the consumer, or open or work on its upstream pull request.

1. Push one commit on the release's shared base to the fork remote. Record it with `knives notch`.
2. Give the tip and the red→green evidence to the release-claim holder, who includes it in the release in hand and publishes. Nobody holds the release claim: do this yourself (`maintaining-fork-release`).
3. The consumer pins the published name and deploys.

- A release member is a branch on the fork remote. Record its review by branch and exact SHA, not as a PR: pull requests target `upstream` only, never the fork. Only `knives release` puts a member in a release.
- The release owner's process opens the upstream PR (`pr-preflight`) from a commit with an `Omp-Session` trailer, once the `placement:` notch says UPSTREAM. It gates nothing: not the release, the pin or the deploy. Before opening it, follow `skill://outside-message`: skip the ask if the project qualifies through prior pull requests or an approved enrollment template; for a first contribution to a project we do not run where no pull request of ours counts and no enrollment record lists it, wait for Sami to approve the exact pull request text.
- After it opens, its review rounds, body edits, rebases and close are the owning session's work, not a human's.
