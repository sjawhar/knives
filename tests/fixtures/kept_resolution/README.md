# kept_resolution fixtures

The conflict shape of a real `knives release include` that lost the release's own resolution of a
file the new member does not change. Every distinct line is relabelled `line NN`, so the files keep
which lines are equal and nothing else of their source.

Source: `packages/coding-agent/src/session/agent-session.ts` of `cybermonklabs/oh-my-pi`, at the
commits below. The include was of `fix/collected-job-pid-names-no-process` (`16e10cdec72b`, whose
file is the trunk's) over the release `fb450da557e7`, which merges `92b7067fab2a` onto its carrier
and keeps the other members through it.

| File | Source commit | What it is |
|---|---|---|
| `trunk.txt` | 9058ab9d2296 | the trunk every member forks from |
| `r.txt` | 67d92bb66a9d | an earlier release in the history of `b` and `c`, never a member |
| `gamma.txt` | 92b7067fab2a | the member that the release merges onto its carrier, on the trunk |
| `b.txt` | 98757faafe6a | a member the release keeps through its carrier, on `r` |
| `c.txt` | aa37258dc9e3 | a second such member, on `r` |
| `release.txt` | - | the release's resolution: `git merge-file --union` of the merge of `b` and `c` with `gamma` over the trunk |

The files were cut down by deleting lines while jj-lib 0.45.1's merge of `gamma`, `b` and `c`
(the trunk as the base of `b`, `r` as the base of `c`) and its merge of the same three and a new
member on the trunk that leaves the file as the trunk has it leave a different number of conflict
regions, with `b` and `c` merging cleanly.
