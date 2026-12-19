---
name: heapguard
description: "Runs and interprets cargo-heapguard, the interprocedural heap-allocation analyzer for Rust: picks mode, profile and closed-world, queries its JSON reports, checks allocation witnesses against the source, answers failed --assert-alloc-free gates, and proves allocation cuts with runtime counts. Use when asked to audit, find or reduce heap allocations in a Rust crate with heapguard, when `mise run heapguard` or a cargo-heapguard assertion fails, or when a repository gates functions as allocation-free. Not for runtime-only allocation profiling (dhat, counting allocators) or for changing heapguard's analyzer."
compatibility: "Requires cargo-heapguard from kyle-elliott/heapguard, installed by its install.sh or install.ps1 (the pinned nightly with rustc-dev, the lint library and the Dylint driver)."
---

# heapguard

`cargo heapguard` analyzes the MIR of a Rust crate or workspace and reports, for each function,
whether some path may allocate, reallocate, or call something whose effects it cannot resolve, with
a witness: the chain of calls from the function to the allocation. It answers "can this allocate,
and through what?" It does not count allocations at run time.

## Essential principles

1. **Run it; never infer.** A function is allocation-free only when a heapguard run on the current
   code says so. Not from reading the code, not from a subagent's word, not from reports that an
   earlier run left in `target/heapguard/`.
2. **A finding is a lead; runtime numbers are the result.** heapguard reports what the MIR may do on
   some path. Prove an allocation cut with a runtime allocation count and a timing of the workload,
   before and after.
3. **Gates belong to the repository.** Keep every gate the repository has. Do not add a gate, a
   `heapguard.toml`, an in-source marker, an allocation-count test or a task unless the user asks.
4. **Change the repository the user named.** When heapguard itself looks wrong, write a minimal
   reproduction and file an issue on kyle-elliott/heapguard; change heapguard only when asked.
5. **Missing data is a failure.** `matched no functions`, `the lint wrote no report`, a report
   without crates, or a crate with zero functions is never a pass. A rule that `matched no
   function in any analyzed crate` trusts nothing: fix its path.

## When to use

- Audit or reduce the heap allocations of a crate, a module or a hot path with heapguard.
- `mise run heapguard`, a CI step or a `cargo-heapguard check --assert-alloc-free ...` failed.
- Decide whether a function may allocate (real-time threads, interrupt handlers, hot loops).
- Compare the allocation effects of two versions of the code.

## When NOT to use

- Counting allocations at run time only: use a counting allocator, dhat or the repository's
  profiling tool. heapguard can point at the code afterwards.
- Changing heapguard's analysis: follow the `AGENTS.md` of the heapguard repository.
- Memory size questions (peak RSS, leaks): heapguard reports effects, not sizes or lifetimes.

## Before the first run

```bash
cargo heapguard doctor        # exit 0: toolchain, lint library and driver resolve, self-check passes
cargo heapguard --version     # 0.3.0 (<commit> <date>): note it in your report
```

If `doctor` fails, install from a clone of kyle-elliott/heapguard with `sh install.sh` (Linux, macOS) or
`./install.ps1` (Windows), then run `doctor` again. Do not copy binaries by hand. `cargo-heapguard`
runs the toolchain of its lint library whatever `RUSTUP_TOOLCHAIN` says; `HEAPGUARD_TOOLCHAIN`
overrides it.

A crate that builds with stable Rust can fail to build with that pinned nightly. The error then
names the cause after cargo's errors: a dependency that enables an unstable feature the nightly does
not have (with the `cargo update -p <crate>@<version>` that fixes it), or a `rust-version` newer
than the nightly. Report it; run the `cargo update` only with the user's consent or in a copy of the
repository, since it changes `Cargo.lock`.

## Pick the command

| Question | Command |
| --- | --- |
| Which functions allocate the most? | `cargo heapguard hotspots --mode deep --workspace --format json -o target/hg-hotspots.json` |
| Every finding, with witnesses, to triage | `cargo heapguard check --mode deep --workspace --format json -o target/hg.json` |
| Can function `X` allocate, and through what? | `cargo heapguard inspect 'X' --mode deep -p <package>` (substring; `--json` for raw entries) |
| Counts per crate | `cargo heapguard summary --mode deep --workspace` |
| Did a change add or remove allocations? | `check --format json -o` on both versions, then `cargo heapguard diff before.json after.json` |
| A gate of the repository failed | the gate command exactly as the repository defines it |

Options that change the answer:

- `--mode deep` reads the MIR of the dependencies; gates and audits use it. `cached` (the default)
  reads summaries of the dependencies, whose generic functions each instance completes with its
  own types (a condition that it cannot rebuild stays unknown) and whose calls through function
  pointer arguments each call completes with the functions that it passes; `fast` sees only the
  MIR that the dependencies export. Both report more unknown effects.
- `--profile release` analyzes the code that ships, without `cfg(debug_assertions)` code, so
  analyze the profile of the product. Its `opt-level` inlines nothing into the MIR that heapguard
  reads, outside the standard library.
- Features select the code: features that only tests enable (dev-dependency unification) bring
  test-support code into the analysis. Pass `-F`/`--no-default-features` to match the product.
- `--target <triple>` selects the `cfg` code of that target (`cfg(target_os = "windows")`, wasm,
  embedded); without it heapguard analyzes the host's. `cargo heapguard doctor --target <triple>`
  checks that the target's standard library is installed for heapguard's toolchain.
- `--closed-world` resolves `dyn` calls of traits that the workspace defines through the workspace's
  implementations. It assumes no crate outside implements them: right for an application, wrong
  for a library that others extend (`--open-trait <Trait>` keeps a trait open).
- `--contract <trait method or trait>=alloc-free` (`[contracts]`) gives the `dyn` calls of a trait
  of a dependency (`log::Log`, `tracing_core::Subscriber`) the stated effect and checks every
  impl that the run analyzes against it. Use one only when the user states it; results that rest
  on it list it under `contracts`.
- `--ignore-cold` leaves out effects that run only on the way to a panic or an `Err`. Use it to rank
  hot paths; a gate uses it only when the repository's gate does.

[references/trust-boundaries.md](references/trust-boundaries.md) explains what each result
guarantees and where it trusts an assumption.

## Run hygiene

- **One run per checkout at a time.** A run clears `target/heapguard/reports/` first. Never run two
  at once in one checkout, and never let subagents run heapguard on a shared checkout: run it once
  and give each subagent a slice of the JSON report.
- **Budget the cost.** Deep mode with `--closed-world` over a workspace of about 30,000 functions
  takes about 3 minutes and 5 GB of memory; a deep gate over five crates takes about 2 minutes. Run
  long analyses in the background with a timeout, and check that no other session's analysis is
  running (`ps -eo pid,etime,args | grep heapguard`) before you start one.
- **Fresh reports only.** The files in `target/heapguard/` belong to the last run, of whatever code
  and options. Run again before you rely on them, unless you produced them after your last edit.
- **Query, do not read.** Reports of large workspaces reach hundreds of megabytes. Write them with
  `-o` (create the parent directory first) and query them with jq:
  [references/report-json.md](references/report-json.md).

## Triage a finding

1. **Locate it.** `span` is the expression; `witness` and `witness_locations` give each call from
   the function to the allocation, with `file:line:col`.
2. **Classify it.** `category` (direct, reallocation, conditional, transitive, unknown,
   deallocation), `condition` (`capacity exhausted (16/16)`, `iterator-dependent`,
   `input-dependent`, `unresolved dynamic dispatch`), and `cold`. A generic function lists the
   calls through its type parameters under `conditions` instead: it is allocation-free if they
   are, and each instance (`first_clone::<String>`) has its own verdict and findings.
3. **Read the source** behind every finding you report or fix. The witness says where to look.
4. **Decide.** A hot allocation on a path the user cares about: fix it. A cold one: leave it unless
   asked. An unknown effect is neither free nor allocating: resolve it (`--mode deep`,
   `--closed-world`, `inspect` the callee) or report it as unknown.
5. **Suspect the tool** when the source contradicts heapguard: see "Analyzer defects" in
   [references/trust-boundaries.md](references/trust-boundaries.md).

Fixes that heapguard proves: `with_capacity(n)` or `reserve(n)` before a loop of at most `n` pushes;
reusing a buffer (`clear()`) instead of a new one; borrowing instead of `clone`, `to_string`,
`to_vec` or `to_lowercase`; `write!` into a reused `String` instead of `format!`; iterating instead
of `collect`ing.

## Reduce allocations

- [ ] `cargo heapguard doctor` passes.
- [ ] Measure first: a runtime allocation count (the repository's tool, dhat, or a throwaway
      counting global allocator) and a timing of the workload the user cares about.
- [ ] One heapguard run on the base: `check --mode deep [--profile release] [--closed-world]
      --format json -o target/hg-before.json`.
- [ ] Rank the hot findings (`hotspots`, or the jq recipes) and pick the functions on the path
      that matters.
- [ ] Fix them in the source; run the tests of the changed code.
- [ ] Run `check` again to `target/hg-after.json` and `cargo heapguard diff` the two reports.
- [ ] Measure again with the same workload and settings.
- [ ] Report the runtime counts and timings before and after, the heapguard diff, the findings
      left (unknown, cold, not on the path), and any heapguard defect you filed.

For a large workspace, split the work: run heapguard once, write one JSONL slice per crate or
module, and give each subagent its slice with these rules: read the source of every finding; a
heapguard claim that the source disproves is a finding about heapguard, not about the code.

## A gate failed

1. Run the repository's gate command unchanged. Read each `FAILED allocation-free assertion` line
   and the effect card below it: its primary witness ends at the allocation.
2. **The function allocates or has an unknown effect:** remove the allocation from the function or
   from the callee the witness names. Do not delete or weaken the gate, and do not add
   `--assume-alloc-free`, `--ignore-cold` or `--no-unknown` to turn it green. A generic function
   that is `allocation-free if` its conditions are fails through the card of an instance that
   allocates: fix that instance's type or its caller
   ([references/gates.md](references/gates.md#generic-functions)).
3. **`matched no functions`:** the function was renamed, moved or removed. Find its successor,
   prove it with `cargo heapguard inspect '<new path>' --mode deep`, and point the gate at the new
   path. Ask the user only when no successor exists.
4. **`the lint wrote no report`:** follow the message; the check has no data.
5. Run the gate again and report its exit code.

Add a gate only when the user asks; [references/gates.md](references/gates.md) gives the names,
forms and checks.

## Rationalizations to reject

| Thought | Why it fails | Do instead |
| --- | --- | --- |
| "The code clearly does not allocate." | Predictions from reading code fail: hidden `collect`, `sort`, `to_vec` and drop glue. | Run the gate or `inspect`. |
| "The gated function is gone, so drop its gate." | The successor loses its protection silently. | Move the gate to the successor after `inspect`. |
| "No diagnostics, so it is clean." | An analysis that saw nothing prints nothing. | Check that every crate has a report with functions. |
| "heapguard says allocation-free, so it is." | Assumptions, closed-world and MIR-level semantics bound the claim. | Read [trust-boundaries](references/trust-boundaries.md). |
| "Lock the win in with an allocation-free test or gate." | The user owns the gates; unrequested ones get removed. | Report the numbers instead. |
| "The reports in `target/heapguard` are recent." | They belong to the last run, of any commit. | Run again. |
| "heapguard is wrong here; I will fix the analyzer." | That is a different task in a different repository. | Reproduce minimally and file an issue. |
| "Add `--assume-alloc-free` or `--ignore-cold` to get green." | That changes what the gate checks. | Remove the allocation. |

## Done when

- [ ] Every statement about allocations rests on a heapguard run of the current code.
- [ ] Every finding you reported or fixed was read in the source.
- [ ] Every gate the repository had still exists and passes; you report the exit code of the run.
- [ ] An allocation cut is shown with runtime counts and timings before and after.
- [ ] No gate, marker, `heapguard.toml`, allocation test or task was added unless requested, and
      only the user's repository changed.
- [ ] Each suspected heapguard defect has a reproduction and an issue.
