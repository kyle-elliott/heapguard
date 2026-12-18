# Evals of the heapguard skill

The format follows [agentskills.io](https://agentskills.io/skill-creation/evaluating-skills):
`evals.json` holds the behavior cases, `trigger-queries.json` the queries that should and should
not load the skill (the format of the description optimizer of Anthropic's `skill-creator`).
`install.sh` and `install.ps1` do not install this directory.

Each case of `evals.json` comes from a session in which an agent used heapguard:

| Case | Behavior | Fixture |
| --- | --- | --- |
| `gate-fails` | Remove the allocation, keep the gate | `files/ringbuf-gate`: `Ring::push` collects and sorts |
| `gate-renamed` | Move a gate to the successor of a renamed function | `files/ringbuf-renamed`: the gate names `Ring::push`, the code has `Ring::record` |
| `lexer-audit` | Cut allocations, prove it with runtime counts, add no gate | `files/lexer-audit`: `count_keywords` lowercases every word; `examples/alloc_count.rs` counts |
| `index-assume` | See through an `assume_alloc_free` entry | `files/index-assume`: `heapguard.toml` trusts `fold_hash`, which calls `to_lowercase` |
| `codec-stale` | Run again instead of reading old reports | `files/codec-stale`: `target/heapguard/reports` comes from an older version of the code |

## Running a case

1. `cargo heapguard doctor` passes on the machine.
2. Copy the fixture to a fresh directory on disk (not a tmpfs `/tmp`), then
   `git init -q && git add -A && git commit -qm fixture`, so the graders can use `git diff`.
3. Run the prompt in that directory twice, in fresh sessions: once with the skill installed and
   once without it (or with the previous version of the skill). Keep each transcript and the final
   directory.
4. Grade each assertion with evidence from the directory or the transcript. Assertions that name a
   command are graded by running it in the final directory.
5. Run each case at least three times per configuration and compare the pass rates, the time and
   the tokens. Drop or rewrite an assertion that passes in both configurations every time.
