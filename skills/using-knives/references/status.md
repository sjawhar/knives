# Status fields

Read this when you read `knives status` rows, states or columns. A state is the strongest observed condition, not advice, and the state does not show every observation. States, columns and sighting tokens: `knives status --help`. What each finding kind means: [docs/design.md, "Detection rules"](../../../docs/design.md#detection-rules).

- `landed` replays the branch onto `<trunk>@upstream` and never reads a release, so a member that a release carries can read `conflicts-with-trunk`. Ask `knives release members --carries <branch>` for that.
