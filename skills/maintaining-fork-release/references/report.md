# Reporting verified outcomes

Read this before you write the report of a sweep (SKILL.md step 6).

- Build the report from saved observations and notches. Refresh the population for PRs that moved or merged; never lose a row or an original item's disposition.
- Statuses stay separate: **accounted for**, **verified**, **published**, **consumed**, **blocked**. A handback proves only accounting. A skipped gate or a unit suite is not end-to-end verification.
- Each cell cites a notch or saved observation:

  `<repo>#<n>: CI <head-specific run conclusions/pending> / review comments <unresolved, dispositions> / review <fresh-context verdict> / e2e <surface evidence or not run> / forbidden <remaining hits>`

  `<repo>/<release>: composition <verified|blocked> / published <revision|not published> / consumers <resolved revisions|blocked> / runtime <evidence|not run>`

- A release-only member row gives its owner or disposition, carriage and verification, with no claimed PR review.
- Pending CI stays yours after handback: watch it with a background watcher and repair failures. Approval-gated `action_required` stays **unrun**: reproduce the job locally. Do not ask maintainers to approve workflows.
