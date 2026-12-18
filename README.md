# HeapGuard

**Interprocedural heap-allocation effect analyzer for Rust**, built as a standalone CLI tool (`cargo-heapguard`) backed by a compiler-independent analysis engine and a thin [Dylint](https://github.com/trailofbits/dylint) compiler integration layer.

HeapGuard analyzes `rustc` MIR over concrete monomorphized `Instance<'tcx>` call graphs, annotating Rust expressions with direct, conditional, transitive, deallocation, and unknown heap effects alongside exact call-stack allocation witnesses:

```text
warning: Transitive allocation · 2 call edges
  --> decoder.rs:49:5
   |
49 |     decode_instruction(&mut ops);
   |     ^^^^^^^^^^^^^^^^^^^^^^^^^^^^
   |
   = note: allocation witness:
           main()
             └─ decode_instruction()
                  └─ decode_operands()
                       └─ std::vec::Vec::<Operand>::push()
                            └─ RawVec::grow_one()
                                 └─ allocator::allocate()
   = note: condition: capacity exhausted
   = note: allocation size: 8 bytes
```

## Architecture

The workspace is separated into seven crates so compiler-independent models, analysis, reporting, and CLI orchestration stay insulated from `rustc_private` changes:

| Crate | Compiler-independent | Responsibility |
| --- | --- | --- |
| [`heapguard-models`](crates/heapguard-models) | Yes | `HeapEffects` / `EffectSummary` lattice, `ExtendedEffects`, Layer 1 allocator terminals, Layer 2 stdlib semantic models |
| [`heapguard-analysis`](crates/heapguard-analysis) | Yes | Instance-sensitive call graph, Tarjan SCC fixed-point solver, shortest-path witnesses, interval/relational abstract interpreter |
| [`heapguard-report`](crates/heapguard-report) | Yes | Witness tree rendering, diagnostic projection, terminal summary tables, effect cards, JSON & SARIF 2.1.0 reports, cross-crate summary caches |
| [`heapguard-rustc`](crates/heapguard-rustc) | No (`rustc_private`) | Demand-driven `Instance<'tcx>` discovery, MIR extraction, layout queries, counted-loop & string-literal MIR lowering, local fn-ptr & `dyn` devirtualization, macro callsite span projection |
| [`heapguard_lint`](crates/heapguard-lint) | No (`rustc_private`) | Thin Dylint `LateLintPass` registering 6 lints, deduplicating macro expansions, skipping noisy `#[derive]` boilerplate by default, and writing JSON reports & caches |
| [`heapguard-cli`](crates/heapguard-cli) | Yes | `cargo-heapguard` CLI orchestrating `fast`, `cached` (topological cross-crate caching), and `deep` (`-Zalways-encode-mir`) analysis modes, CI gates, SARIF export, and function inspection |
| [`heapguard-driver`](crates/heapguard-driver) | No (`rustc_private`) | The Dylint driver (`dylint-driver`) that `cargo-heapguard` loads the lint into, built from the Dylint revision of `dylint_linting` for the pinned nightly |

## Installation

HeapGuard runs on the nightly pinned in [`rust-toolchain.toml`](rust-toolchain.toml) (`nightly-2026-12-07`): the lint links to that `rustc_driver` and loads into no other. The install scripts install that nightly with `rustc-dev` and `llvm-tools-preview`, install `dylint-link` when it is missing, and build and install:

- `cargo-heapguard` and the lint library `heapguard_lint@<toolchain>` into `~/.cargo/bin`;
- the Dylint driver into `~/.dylint_drivers/<toolchain>/dylint-driver` (`<toolchain>` is the full name, such as `nightly-2026-12-07-x86_64-pc-windows-msvc`).

```bash
git clone https://github.com/napbat/heapguard && cd heapguard
pwsh ./install.ps1   # Windows
sh ./install.sh      # Linux and macOS
```

The install scripts also install the agent skill of [`skills/heapguard`](skills/heapguard) into `~/.agents/skills/heapguard` (read by omp, Codex and Gemini CLI) and, when `~/.claude` exists, into `~/.claude/skills/heapguard` (Claude Code). `cargo heapguard doctor` checks an install.

The driver is built from this workspace (`heapguard-driver`), not by Dylint's driver builder: that one builds `dylint_driver` 6.4.0 from crates.io, which does not compile on the pinned nightly (it names the private `rustc_session::config::ErrorOutputType`).

`cargo-heapguard` runs the toolchain of the lint library installed beside it (override with `HEAPGUARD_TOOLCHAIN`) with that toolchain's own `cargo` and `rustc`, whatever a version manager such as mise sets in `RUSTUP_TOOLCHAIN`, and without a configured `rustc-wrapper` (sccache would replay cached outputs instead of running the lint).

## With a coding agent

The skill in [`skills/heapguard`](skills/heapguard/SKILL.md) teaches a coding agent to use HeapGuard the way this README does: choose the mode and the profile, query the JSON reports instead of reading them, check each finding against the source, fix a failed gate without weakening it, and prove an allocation cut with runtime counts. To install HeapGuard and run it on a repository, start an agent (omp, Claude Code, Codex, Gemini CLI) in that repository and give it this prompt:

```text
Install heapguard and audit the heap allocations of this repository with it.

1. If `cargo heapguard doctor` does not exit 0, clone https://github.com/napbat/heapguard
   beside this repository and run its install script (`sh install.sh` on Linux and macOS,
   `pwsh ./install.ps1` on Windows), then run `cargo heapguard doctor` again. The script also
   installs the heapguard skill; if you did not load it, read
   https://github.com/napbat/heapguard/blob/main/skills/heapguard/SKILL.md and follow it.
2. Run one analysis of the workspace:
   `cargo heapguard check --mode deep --profile release --workspace --format json -o target/heapguard-report.json`
   (add `--closed-world` if this is an application). On a large workspace it takes minutes and
   gigabytes of memory: run it in the background with a timeout, never two at once.
3. Query the report with jq: rank the functions that allocate outside cold paths, and read the
   source behind every finding you report.
4. Report the heapguard version, the counts (functions, allocation-free, incomplete), the hot
   allocations worth removing with file:line and witness, the unknown effects and why, and
   anything heapguard got wrong. Do not change code, add gates or add a heapguard.toml unless
   I ask.
```

## CLI Usage (`cargo-heapguard`)

### Check a crate or workspace
```bash
# Default cached mode: analyzes workspace crates in dependency order and shares cross-crate summaries
cargo-heapguard check --workspace

# Fast mode (single-pass local MIR + available upstream MIR + stdlib models)
cargo-heapguard check --mode fast -p my_crate

# Deep mode (passes -Zalways-encode-mir for full upstream MIR coverage)
cargo-heapguard check --mode deep -p my_crate

# Analyze the release profile (`profile = "release"` in heapguard.toml): the code under
# `cfg(debug_assertions)` is left out, as in the shipped build
cargo-heapguard check --mode deep --profile release -p my_crate

# Print compiler diagnostics followed by a per-crate summary table
cargo-heapguard check --format summary --workspace

# Export structured JSON or SARIF 2.1.0 for CI pipelines
cargo-heapguard check --format json -o target/heapguard-report.json --workspace
cargo-heapguard check --format sarif -o target/heapguard.sarif --workspace
```

### Enforce allocation-free hot paths in CI
```bash
# Fail with exit code 1 + full allocation witness if any listed function allocates or is unknown
cargo-heapguard check --assert-alloc-free parser::parse_frame --assert-alloc-free hot_loop -p my_crate

# Every function of a module or a type
cargo-heapguard check --assert-alloc-free-prefix parser::Frame -p my_crate

# Gate the path that succeeds: leave out allocations that run only on the way to an error
cargo-heapguard check --ignore-cold --assert-alloc-free parser::parse_frame -p my_crate

# Fail if any allocation diagnostic is emitted in the crate
cargo-heapguard check --deny-alloc -p my_no_alloc_crate
```

A function marked in source with `/// @heapguard:alloc_free` (or `#[doc(alias = "heapguard::alloc_free")]`) is asserted allocation-free on every `check`, with the rules of `--assert-alloc-free`.

An allocation-free function neither allocates nor reallocates, and has no unknown effect. A deallocation (the drop of an owned heap value) does not count: it fails neither `--assert-alloc-free` nor `--deny-alloc`. The `heap_deallocation` lint (`allow` by default) reports it, and the JSON report keeps it in the `effects` of the function.

`--assert-alloc-free` names one function by its whole path as the report shows it (`parser::Frame::decode`, `<Heap as Source>::size`), optionally after its crate name (`my_crate::parser::Frame::decode`), with or without generic arguments (`Disassembler::decode_at` names `Disassembler::<A, D>::decode_at::<S>`); `Instruction::operand` does not name `Instruction::operands_at_length`, and a path that names no function fails the check. `--assert-alloc-free-prefix` names the functions at and below a path (whole segments). `inspect` keeps matching substrings. The entry of an `async fn` (or `gen fn`) holds the effects of its body too: the item only builds the future, and the body (`name::{closure#0}`, which keeps an entry of its own) runs when the future is polled. So `--assert-alloc-free name` checks the body.

A **cold** effect runs only on the way to a panic or an `Err` return — `return Err(format!(..))` (in an `async fn` too), the error a `?` returns, `Poll::Ready(Err(..))` of a `Future::poll`, the closures of `ok_or_else`/`map_err` (a local closure that only cold calls reach is cold as a whole, its own diagnostics included), the message of a `panic!` — or in a `#[cold]` function of a non-standard crate (the standard library's `#[cold]` functions are the amortized growth of collections, which stays hot). Cold diagnostics carry the note `cold path`, the JSON report marks them `"cold": true` and gives each function `hot_allocation_free`; `--ignore-cold` (`ignore_cold = true` in `heapguard.toml`) drops them from the report and from `--deny-alloc`, and the allocation-free assertions check `hot_allocation_free`.

A polymorphic body whose only unknowns are calls through its type parameters (`s.put(2)` in `fn total<S: Store>(s: &S)`) has `"incomplete_reason": "type_parameter"` in the JSON report; other incomplete functions have `"unresolved"`. The assertions check such a body through its monomorphic instances that the run analyzed, in its own crate and in the crates that call it (the report of a crate lists its instances of other crates' bodies under `instances`; that takes the summary caches of `--mode cached` or `--mode deep`): `--assert-alloc-free total` passes when each instance passes, such as `total::<Mem>`, and fails when one may allocate or when there is none. This trusts the closed world of the workspace: a crate outside it may instantiate the body with another type.

### Trust functions, instances and call sites

`--assume-alloc-free` (`assume_alloc_free` in `heapguard.toml`) treats callees as allocation-free; it overrides the models of the standard library:

```bash
# Every call of a function (a path, or the end of one after `::`), such as an FFI function
cargo-heapguard check --assume-alloc-free fast_c_hash --assert-alloc-free call_ffi
# One generic instance, as witnesses name it
cargo-heapguard check --assume-alloc-free "<std::str::Chars<'_> as std::iter::Iterator>::collect::<std::string::String>"
# The calls that one function makes itself
cargo-heapguard check --assume-alloc-free 'Iterator::collect@decode::processor_dependent'
# The calls whose expression spans a line of a file (the end of its path)
cargo-heapguard check --assume-alloc-free 'collect@src/decode.rs:212'
```

A rule after `@` trusts only those calls of the callee: the callee keeps its effects everywhere else.

Witnesses in the JSON report (`witness_locations`, `primary_witness_locations`) and in the effect cards of failed assertions give the source location (`file:line:col`) of each frame: where it calls the next one, also in the frames of another workspace crate that a summary cache brings in.

An incomplete function (`effects.incomplete`) also carries `unknown_witness` in the JSON report: the frames and locations of the shortest path to a call whose effects are unknown, and its `condition` (such as `unresolved dynamic dispatch`). Its primary witness shows a known allocation first, so the effect card of a failed assertion prints both. When the unknown lies in another crate below a known allocation of its summary, the path ends at that crate's function, whose own entry names the call.

### Close the traits of the workspace
```bash
# Resolve the `dyn` calls of the workspace's traits through their implementations in the workspace
cargo-heapguard check --closed-world --workspace
# Keep the methods of every trait named `Plugin` open
cargo-heapguard check --closed-world --open-trait Plugin --workspace
```

`--closed-world` (`closed_world = true` in `heapguard.toml`) resolves a `dyn` call of a trait that a workspace member defines through the implementations of that trait in the workspace; the traits of dependencies stay open, as crates outside the workspace may implement them. `--open-trait` (`open_traits`) keeps traits open: its path matches whole `::` segments anywhere in the path of a trait method, so `Codec` keeps every method of `codec::Codec` and of `plugin::Codec` open but none of `Codecs`, and `Codec::encode` keeps only that method open.

### Inspect full inferred effects for any function
```bash
cargo-heapguard inspect solver::solve -p heapguard-analysis
```

```text
heapguard_analysis::solver::solve

Effects:
    Heap allocation:   May
    Heap reallocation: May
    Heap deallocation: May
    Atomics:           None
    Locks:             None
    Blocking:          None
    Panic:             May
    I/O:               None
    FFI:               None

Primary allocation witness:
    solver::solve()
      └─ std::boxed::Box::<[witness::WitnessFrame; 1]>::new_uninit()
           └─ alloc::alloc::exchange_malloc()
                └─ allocator::allocate()
```

### Print a workspace summary table
```bash
cargo-heapguard summary --mode cached --workspace
```

### List the top allocating functions
```bash
# The 20 functions with the most allocation diagnostics, with the `Direct`, `Cond` and `Trans`
# columns of the summary and the most call edges to an allocation (`Depth`)
cargo-heapguard hotspots --workspace

# The same rows as a JSON array, in rank order
cargo-heapguard hotspots --top 50 --format json -o target/heapguard-hotspots.json --workspace
```

Each JSON row holds `crate_name`, `is_bin`, `function`, `sites` (`direct + cond + trans`), `direct`, `cond`, `trans` and `max_call_edges`. A function with more diagnostics ranks first; a tie goes to the one with more allocations in itself (`direct + cond`), then by crate and function name.

### Check an installation
```bash
# The version, with the commit and its date in a build from a git checkout
cargo-heapguard --version

# Resolve the toolchain, the lint library and the Dylint driver as an analysis does
cargo-heapguard doctor
cargo-heapguard doctor --json
```

```text
cargo-heapguard 0.1.0 (15b2c85282c3 2026-12-14)
```

`doctor` reports each part, a failed one with its error, and exits with 1 when one does not resolve. In the JSON report, `toolchain.source` tells where the toolchain comes from: `env` (`HEAPGUARD_TOOLCHAIN`), `lint_library` (the lint library installed beside `cargo-heapguard`) or `default` (`nightly`); `toolchain.name` is the full name when `rustup` resolves it, else the requested one. A part that does not resolve has a null `path` (`rustc` for the toolchain) and its `error`:

```json
{
  "ok": true,
  "version": "0.1.0 (15b2c85282c3 2026-12-14)",
  "toolchain": {
    "name": "nightly-2026-12-07-x86_64-unknown-linux-gnu",
    "source": "lint_library",
    "rustc": "/home/me/.rustup/toolchains/nightly-2026-12-07-x86_64-unknown-linux-gnu/bin/rustc",
    "error": null
  },
  "lint_library": {
    "path": "/home/me/.cargo/bin/libheapguard_lint@nightly-2026-12-07-x86_64-unknown-linux-gnu.so",
    "error": null
  },
  "driver": {
    "path": "/home/me/.dylint_drivers/nightly-2026-12-07-x86_64-unknown-linux-gnu/dylint-driver",
    "error": null
  }
}
```

## Registered Lints

| Lint | Default Level | Purpose |
| --- | --- | --- |
| `heap_allocation` | `warn` | Direct heap allocation with exact byte size when statically known (e.g., `Box::new(42u64)` → `8 bytes`, `Vec::with_capacity(16)` → `128 bytes`) |
| `heap_reallocation` | `warn` | Heap reallocation / buffer growth |
| `heap_deallocation` | `allow` | Explicit deallocation or heap-owning drop glue (opt-in via `#[warn(heap_deallocation)]`) |
| `heap_conditional_allocation` | `warn` | Conditional allocation (`Vec::push`, `String::push_str`, `String::clone`, `format!`, `Iterator::collect`, `Cow::to_mut`, `HashMap::insert`) |
| `heap_transitive_allocation` | `warn` | Allocation inherited transitively across one or more callee edges |
| `heap_unknown_effect` | `warn` | Unresolved dynamic dispatch (`&dyn Trait`), trait methods of type parameters in generic bodies, function pointers, FFI boundaries, or opaque external calls |

## Key Analysis Capabilities

- **Monomorphization-aware interprocedural analysis**: `fn duplicate<T: Clone>(x: &T) -> T` is proven allocation-free for `duplicate::<u64>` and `duplicate::<Arc<u64>>`, while flagging `duplicate::<String>` and `duplicate::<Box<u64>>` with full monomorphized witnesses. The generic body itself (`duplicate::<T>`) is not allocation-free: its `<T as Clone>::clone` may run any implementation, so it is `heap_unknown_effect` unless closed-by-privacy or `--closed-world` CHA resolves the trait.
- **ZST & empty-collection awareness**: `Box::new(())`, `Vec::new()`, `Vec::with_capacity(0)`, `HashMap::default()`, and `Arc::clone(&a)` are proven allocation-free, and so is the drop of a buffer that never allocated (a `Vec::new()` without a push).
- **Abstract interpretation for conditional allocations**:
  - Tracks constant integers, `Vec` / `String` / `VecDeque` length and capacity intervals, relational `len < capacity` invariants, counted `for _ in start..end` / `start..=end` loops, string-literal byte lengths in `String::push_str`, and `Cow::Borrowed`/`Owned` discriminants.
  - Proves `let mut v = Vec::with_capacity(128); for i in 0..128 { v.push(i); }` allocation-free while flagging a subsequent `v.push(128)` as `Conditional allocation · capacity exhausted (128/128)`.
  - Tracks capacities that come from runtime values: after `Vec::with_capacity(n)` (or `reserve(n)`, `reserve_exact(n)`, also on a `&mut Vec`), at most one push for each item of a loop over `0..n` is proven allocation-free; so is a loop over `xs` (also through `iter`, `enumerate`, `filter`, `map`, `take`, ...) after `with_capacity(xs.len())` or `reserve(xs.len())`, and `extend_from_slice(xs)` after `reserve(xs.len())`. A second push for an item, a push after the loop, or a loop over `0..n + 1` stays `capacity exhausted`.
  - Proves `let mut s = String::with_capacity(16); s.push_str("hello"); s.push_str(" world");` allocation-free while flagging `s.push_str("overflow!")` as `Conditional allocation · capacity exhausted (20 > 16)`.
- **Local devirtualization & constant function-pointer resolution**: Resolves `let f: fn() = helper; f();` and local `&Concrete as &dyn Trait` coercions statically before falling back to `heap_unknown_effect`.
- **Function-pointer tables in immutable statics**: A call through a function pointer read from a `static` or `const` table (arrays, slices, structs, `Option<fn>`, also of another crate and through the references, structs and closures that carry the table into other functions) resolves to the functions of its evaluated initializer. A `static mut`, a `static` with interior mutability, or a local table that a mutable borrow may rewrite stays `heap_unknown_effect`, and so does a table of more than `--max-fn-targets` functions (64 by default; `max_fn_targets` in `heapguard.toml`).
- **Cross-crate summary caching**: Serializes per-crate summaries keyed by compiler-canonical `DefPath` (invariant across `pub use` re-exports) so `--mode cached` resolves cross-crate calls without requiring `-Zalways-encode-mir`.
- **HIR presentation / MIR analysis**: Macro calls like `format!()` and `vec![]` project to a single diagnostic at the macro invocation span, and `#[derive(...)]` boilerplate is suppressed by default (opt-in via `--include-derives`).

## Configuration (`dylint.toml`)

```toml
[heapguard_lint]
max_call_depth = 32
max_fn_targets = 64
include_unwind_paths = false
include_drops = true
skip_derive_macros = true
custom_allocators = ["my_arena::alloc"]
report_path = "target/heapguard-report.json"
cache_out_path = "target/heapguard-cache.json"
summary_cache_paths = []
```

## Building & Testing

Requires the nightly of `rust-toolchain.toml` with `rustc-dev` and `llvm-tools-preview`, and `dylint-link` (the linker of `.cargo/config.toml`):

```bash
cargo install dylint-link --version 6.4.0 --locked
cargo build --workspace
cargo nextest run --workspace
mise run lint   # formatting and Clippy, as the pre-push hooks of prek.toml
mise run ci     # every check: lint, tests, doc tests, rustdoc, `[lints]` and the 1000-line gate
```

When `RUSTUP_TOOLCHAIN` is set (mise sets it to `stable` in projects with `rust = "stable"`), it overrides `rust-toolchain.toml`: unset it, or run `cargo +nightly-2026-12-07 …` instead; the mise tasks unset it. The tests build the lint library and the driver of the workspace and run those, without the installed ones. `AGENTS.md` lists the conventions of the code.

## Semantics & Limitations

HeapGuard reports **source/MIR-level allocation effects**, not guaranteed allocator calls in final optimized machine code. LLVM may elide heap allocations during optimization, and opaque FFI or unavailable upstream MIR can introduce effects that MIR cannot observe (marked conservatively as `heap_unknown_effect`).
