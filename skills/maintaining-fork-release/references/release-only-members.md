# Release-only members

Read this before you claim, classify or drop a release-only member: a release parent with no open PR.

Release-only members are yours, with the same claim, evidence and independent review as an owner's PR:

- Claim a named branch before anyone edits it. An anonymous member (a release parent no branch names) gets no new branch.
- Before any drop, read [drop-sweep.md](drop-sweep.md) and follow it.
- Classify with evidence (supplied upstream, proposed upstream, downstream configuration, obsolete) in `knives notch <branch> -m ... --evidence ...`, or on the release for an anonymous member.
- Invent no PRs. Do not include an open PR in a release automatically.
