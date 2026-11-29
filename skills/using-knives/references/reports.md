# Read-only reports

Read this when you read `knives repos` or `knives audit` output. Each report's flags: its `--help`.

## `knives repos`

- A claim's `repo` in `state.json` is an `upstream_name`: match it against `upstream_name`, never `name`.
- `not on this machine` (`path: null`) is a scan miss, not proof of absence.

## `knives audit`

```jsonc
{"branch": "feat/x", "tip": "<full local commit id>",
 "origin_tip": "<full live commit id>", "tip_matches_origin": true, "fork_only": false,
 "pull": {"number": 1426, "url": "…", "head": "<headRefOid>", "head_matches_tip": true,
          "mergeable": "MERGEABLE", "merge_state_status": "CLEAN", "review_decision": "APPROVED",
          "checks": {"total": 13, "pending": 0, "conclusions": {"SUCCESS": 11, "ACTION_REQUIRED": 2}},
          "unresolved_review_threads": 2, "template_missing": ["Approach"]},
 "forbidden": [{"file": "infra/app.py", "line": 9, "term": "acme-corp", "text": "<the added line>"}]}
```

| Field | Read it as |
|---|---|
| `origin_tip`, `tip_matches_origin` `null` | Origin has no such branch: observed absence, not a failed read. |
| `pull` absent | No open PR answered. The forge was skipped, the PR settled, or a lookup got no answer: read `problems`. |
| `mergeable`, `merge_state_status` `null` or `UNKNOWN` | Not computed by the forge. No mergeability observation. |
| `review_decision: null` | No decision. Not approval. |
| `checks` | `pending` counts checks with no conclusion. `ACTION_REQUIRED` waits for maintainer approval and ran nothing. `total: 0` means no checks ran, not passing. |
| `unresolved_review_threads` | `0` is an observed zero. `null` is no answer, or more than one page (100 threads); exit `0` does not make it zero. |
| `template_missing` | Headings of upstream's PR template absent from the body. `[]`: none missing. `null`: no template, or no body answer. |
| `forbidden` | `[]`: scanned, no hits. Absent: no terms, fork-only, or an unreadable diff (with a problem). Never read absent as empty. |

- `template: {file, headings}` appears once per report; `null` with no template or no forge.
- `--no-github` gives no `pull`, `template: null`, and the problem `open pull-head reconciliation was skipped (--no-github)`.
- In text, a `-` is a placeholder, not zero. Read the fields from JSON or TOON.

### Release drift

- A local name at an earlier recorded write is drift, also when another machine's newer write is not fetched here. Fetch; do not adopt for that, because `adopt` records the commit you hold as the newest write.
- After the published remedy, one `release-drift` line stays on the old published name when its published commit is itself an all-carrier hand edit: a resolution made on top of the release and pushed under its name. It is true and needs no action.
