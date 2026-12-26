# Ship the fork member, and open the upstream PR alongside

Read this before you do any of these to a fork member: push it to the fork remote, record its review, give it to the release-claim holder, pin or deploy its release in the consumer, or open or work on its upstream pull request.

1. Push one commit on the release's shared base to the fork remote. Record it with `knives notch`.
2. Ship it in the next release at once, alone if need be. A release never waits for an unfinished change, and whoever finishes a change cuts its release: give the tip and the red→green evidence to the release-claim holder only if that release publishes now, and otherwise cut and publish it yourself (`maintaining-fork-release`).
3. The consumer pins the published name and deploys.

- A release member is a branch on the fork remote. Record its review by branch and exact SHA, not as a PR: pull requests target `upstream` only, never the fork. Only `knives release` puts a member in a release.
- The release owner's process opens the upstream PR (`pr-preflight`) from a commit with an `Omp-Session` trailer, once the `placement:` notch says UPSTREAM. It gates nothing: not the release, the pin or the deploy. Before you open it, follow `outside-message`, which says when its text needs Sami's approval and when it does not. A first contribution to a project we do not run, where no pull request of ours counts and no enrollment record lists it, waits for Sami to approve the exact pull request text.
- After it opens, its review rounds, body edits, rebases and close are the owning session's work, not a human's.
