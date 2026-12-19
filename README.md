# HeapGuard

HeapGuard finds the heap allocations of a Rust crate or workspace without running it. It follows
every call, through generics, closures, trait objects and the standard library, and reports each
expression that may allocate, with the chain of calls that leads to the allocation:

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

Use it to find the allocations on a hot path, to prove that a function never allocates and keep it
that way in CI, and to see whether a change added or removed allocations.

## Install

HeapGuard runs on Linux, macOS and Windows and needs [rustup](https://rustup.rs). The install
script installs the nightly toolchain that HeapGuard is built for, with the `rustc-dev` component
(about 1.4 GB; your projects keep their own toolchain), builds HeapGuard and installs
`cargo heapguard`:

```bash
git clone https://github.com/kyle-elliott/heapguard && cd heapguard
sh ./install.sh      # Linux and macOS
pwsh ./install.ps1   # Windows
cargo heapguard doctor
```

`doctor` checks the install and `cargo heapguard --version` names the commit it was built from. To
update, `git pull` and run the script again.

A small crate takes seconds. A `--mode deep --closed-world` run over a workspace of about 30,000
functions took about 3 minutes and 5 GB of memory. Like `cargo check`, an analysis runs the build
scripts and procedural macros of the code it analyzes: see [SECURITY.md](SECURITY.md).

## Quick start

In the directory of a crate or a workspace:

```bash
# The functions with the most allocations
cargo heapguard hotspots --mode deep --workspace

# Can this function allocate, and through which calls?
cargo heapguard inspect parser::parse_frame --mode deep

# Every allocation as a compiler warning with its witness, then a table per crate
cargo heapguard check --mode deep --workspace --format summary
```

`--mode deep` also reads the code of your dependencies and gives the most complete answer. The
default, `cached`, analyzes the crates of the workspace in dependency order and passes summaries
between them; `fast` analyzes one crate in one pass. `--profile release` analyzes the code that
ships, without `cfg(debug_assertions)` code. `--target <triple>` analyzes the code of another
target, such as `cfg(target_arch = "wasm32")` code, after `rustup target add --toolchain
nightly-2026-12-07 <triple>` installs its standard library for HeapGuard's toolchain.

## Read the results

| Lint | Default | Reports |
| --- | --- | --- |
| `heap_allocation` | `warn` | A direct allocation, with its size when it is known (`Box::new(42u64)`: 8 bytes) |
| `heap_reallocation` | `warn` | Buffer growth |
| `heap_conditional_allocation` | `warn` | An allocation under a condition (`Vec::push`, `format!`, `collect`, `HashMap::insert`) |
| `heap_transitive_allocation` | `warn` | An allocation in a function that this one calls |
| `heap_unknown_effect` | `warn` | A call HeapGuard cannot see through: `dyn Trait`, a function pointer, foreign code |
| `heap_deallocation` | `allow` | A deallocation or the drop of a heap value |

- An **unknown** effect is neither allocation-free nor allocating. `--closed-world` resolves the
  `dyn` calls of the traits that your workspace defines through the workspace's implementations.
  A **trait contract** (`--contract log::Log::log=alloc-free`) gives the `dyn` calls of a trait
  method the effect that it states, checks every implementation that the run analyzes against
  it, and lists the contracts that each result rests on.
- A generic function is **allocation-free if** its conditions are: the calls through its type
  parameters (`<T as Clone>::clone`, `drop(T)`) that each instance resolves. Each instance has its
  own verdict (`first_clone::<u32>` allocation-free, `first_clone::<String>` allocating), and a gate
  on the generic function passes when every instance that the workspace analyzes is
  allocation-free.
- A **cold** effect (note `cold path`) runs only on the way to a panic or an `Err` return.
  `--ignore-cold` leaves cold effects out.
- HeapGuard analyzes the code before LLVM optimizes it: an allocation it reports can be optimized
  away, and one that the compiler cannot see (foreign code) is reported as unknown.

[docs/reference.md](docs/reference.md) defines each result precisely.

## Keep hot paths allocation-free

```bash
# Fail (exit code 1, with the witness) if a function may allocate or has an unknown effect
cargo heapguard check --mode deep -p my_crate --assert-alloc-free parser::parse_frame

# Every function of a module or a type
cargo heapguard check --mode deep -p my_crate --assert-alloc-free-prefix parser::Frame

# Only the path that succeeds: leave out allocations on the way to an error
cargo heapguard check --mode deep -p my_crate --ignore-cold --assert-alloc-free parser::parse_frame

# Fail on any allocation or unknown effect in a crate
cargo heapguard check --mode deep -p my_no_alloc_crate --deny-alloc
```

A gate names a function by its whole path as the report shows it, such as `parser::parse_frame`
or `<Heap as Source>::size`, optionally after the crate name; `inspect` prints the paths. A name
that matches no function fails the check. A function marked in source with
`/// @heapguard:alloc_free` is checked on every run.

To compare two versions of the code, write a report of each and diff them:

```bash
cargo heapguard check --mode deep --workspace --format json -o before.json
# ... change the code ...
cargo heapguard check --mode deep --workspace --format json -o after.json
cargo heapguard diff before.json after.json --fail-on-regression
```

`--format sarif -o heapguard.sarif` writes SARIF 2.1.0 for code-scanning tools.

## Configure

`cargo heapguard` reads `heapguard.toml` beside the `--manifest-path`, else in the current
directory, or the file of `--config <file>`. Each key matches a command-line option:

```toml
mode = "deep"
profile = "release"
closed_world = true
ignore_cold = true
assert_alloc_free = ["parser::parse_frame"]
# Trusted as allocation-free without a check, such as a foreign hash function
assume_alloc_free = ["fast_c_hash"]

# The `dyn` calls of these trait methods take their effect; their implementations are checked
[contracts]
"log::Log::log" = "alloc-free"
```

## With a coding agent

The skill in [`skills/heapguard`](skills/heapguard/SKILL.md) teaches a coding agent to use HeapGuard
the way this README does: choose the mode and the profile, query the JSON reports instead of reading
them, check each finding against the source, fix a failed gate without weakening it, and prove an
allocation cut with runtime counts. The install script installs it into `~/.agents/skills` (omp,
Codex, Gemini CLI) and, when `~/.claude` exists, `~/.claude/skills` (Claude Code). This repository
is also a plugin marketplace, so the skill installs without a clone: in Claude Code,
`/plugin marketplace add kyle-elliott/heapguard` and `/plugin install heapguard@heapguard`; in omp,
`/marketplace add kyle-elliott/heapguard` and `/marketplace install heapguard@heapguard`.

To install HeapGuard and run it on a repository, start an agent in that repository and give it
this prompt:

```text
Install heapguard and audit the heap allocations of this repository with it.

1. If `cargo heapguard doctor` does not exit 0, clone https://github.com/kyle-elliott/heapguard
   beside this repository and run its install script (`sh install.sh` on Linux and macOS,
   `pwsh ./install.ps1` on Windows), then run `cargo heapguard doctor` again. The script also
   installs the heapguard skill; if you did not load it, read
   https://github.com/kyle-elliott/heapguard/blob/main/skills/heapguard/SKILL.md and follow it.
2. Run one analysis of the workspace:
   `cargo heapguard check --mode deep --profile release --workspace --format json -o target/heapguard-report.json`
   (add `--closed-world` if this is an application). On a large workspace it takes minutes and
   gigabytes of memory: run it in the background with a timeout, never two at once.
3. Query the report with jq: rank the functions that allocate outside cold paths, and read the
   source behind every finding you report.
4. Report the heapguard version, the counts (functions, allocation-free, allocation-free under
   conditions, incomplete), the hot allocations worth removing with file:line and witness, the
   unknown effects and why, and anything heapguard got wrong. Do not change code, add gates or
   add a heapguard.toml unless I ask.
```

## Commands

| Command | Does |
| --- | --- |
| `cargo heapguard check` | Analyzes and prints warnings; writes JSON or SARIF; enforces gates |
| `cargo heapguard inspect <name>` | Prints the effects and the witness of the matching functions |
| `cargo heapguard summary` | Prints a table of allocation-free and allocating functions per crate |
| `cargo heapguard hotspots` | Lists the functions with the most allocations (`--format json` for a JSON array) |
| `cargo heapguard diff <before> <after>` | Compares two JSON reports |
| `cargo heapguard doctor` | Checks the toolchain, the lint library and the driver of the install (`--target <triple>`: and the target's standard library), and runs the self-check of the lint |

`cargo heapguard <command> --help` lists the options of each.

## More

- [docs/reference.md](docs/reference.md): what each result means, gate names, assumptions, the
  outputs, the analysis, and how `cargo heapguard` runs the compiler.
- [CONTRIBUTING.md](CONTRIBUTING.md): building, testing and the layout of the code.
- [CHANGELOG.md](CHANGELOG.md): the changes of each release.
- [SECURITY.md](SECURITY.md): what an analysis and the install run, and how to report a
  vulnerability.

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE) or
  <https://www.apache.org/licenses/LICENSE-2.0>)
- MIT license ([LICENSE-MIT](LICENSE-MIT) or <https://opensource.org/licenses/MIT>)

at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in
the work by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without any
additional terms or conditions.

---

<p align="center">
  Made with ❤️ in <a href="https://omp.sh">omp</a> 🥧 · <a href="https://github.com/can1357/oh-my-pi">⭐ can1357/oh-my-pi</a>
</p>
