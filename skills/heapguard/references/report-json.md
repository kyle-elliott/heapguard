# The JSON reports of cargo-heapguard

## Files

| File | Content |
| --- | --- |
| `-o <file>` of `check --format json` | The workspace report: `{"schema_version", "crates": [<crate report>, ...]}` |
| `target/heapguard/reports/<package>.<crate>.<kind>.report.json` | One crate report per analyzed crate of the last run (`<kind>` is its `target_kind`); each run deletes the directory first |
| `target/heapguard/run_config.json` | The options of the last run |
| `-o <file>` of `hotspots --format json` | The ranked rows of the hotspots table |
| `-o <file>` of `diff --format json` | The comparison of two workspace reports |

`target/heapguard` is `<cargo target dir>/heapguard`; `--target-dir` moves it. A run with
`--target <triple>` writes its `reports/` and `run_config.json` in `target/heapguard/<triple>/`.

## Crate report

| Field | Meaning |
| --- | --- |
| `crate_name` | The name of the crate, as Rust code names it (`-` as `_`) |
| `package` | The package of the crate. Two workspace members can give their libraries or binaries one name (`[lib] name`), so key on `package`, `crate_name` and `target_kind` together |
| `target_kind` | `lib`, `bin`, `example`, `test` (an integration test), `bench`, or `lib_test`, `bin_test`, `example_test`: the unit tests that `--tests` checks. The library, binary, examples, tests and benches of a package can share its name |
| `is_bin` | The crate has a `main`: a binary, an example, a test, a bench or unit tests |
| `functions[]` | The local functions (below) |
| `instances[]` | Instances of other crates' generic functions that this crate analyzed |
| `diagnostics[]` | One entry per allocating, unknown or deallocating expression of each function (below): a macro that expands into several functions gives each an entry at its invocation |
| `rule_matches[]` | How often each rule of `--assume-alloc-free` and `--custom-allocator` matched in this crate and, with `--mode cached`, in the dependencies whose summaries it read: `{"flag", "rule", "matches"}`, `flag` being `assume_alloc_free` or `allocator`; absent without rules |

### `functions[]`

| Field | Meaning |
| --- | --- |
| `key` | The canonical path of the function without the crate name (`scan::count_keywords`, `<Heap as Source>::size`, `helper::<u8, {closure@each::<u8>::{closure#0}}>`), as witnesses and diagnostics name it; unique within the crate. It depends only on the code, not on the version of HeapGuard or the `-C metadata` of the crates. Items of other crates are named by their crate and public path (`std::vec::Vec::<u8>::push`), a crate that shares its name with another by the end of the path of its root file (`hold::<foo@foo1::Thing>`), except a dependency of the standard library, which is `hashbrown@std` while the crate of crates.io of its name keeps its name (`count::<hashbrown::HashMap<u32, u32>>`), a crate named like an item at the root of the analyzed crate with a leading `::` (`wrap::<::dep::Thing>`); see [Names](../../../docs/reference.md#names). Terminal output and `hotspots` print the crate first (`lexer::scan::count_keywords`) |
| `effects.may` | Effects of some path: `"ALLOCATE \| REALLOCATE \| DEALLOCATE"` or a subset, `""` for none |
| `effects.must` | Effects of every path |
| `effects.incomplete` | Some call has unknown effects; `may` can miss effects |
| `hot_effects` | `may`, `must` and `incomplete` outside cold paths; only when they differ from `effects` |
| `extended_effects` | `HEAP_*`, `ATOMIC`, `LOCK`, `BLOCKING`, `PANIC`, `IO`, `FFI` |
| `allocation_free` | Neither allocates nor reallocates on any path, cold ones included, and nothing unknown. A deallocation does not count |
| `hot_allocation_free` | The same, leaving out cold paths (what `--ignore-cold` gates check) |
| `asserted_alloc_free` | An in-source marker asserts it; `--assert-alloc-free` does not set it |
| `primary_witness`, `primary_witness_locations` | Frames from the function to its most important allocation (hot before cold, any allocation before an unknown call), and the `file:line:col` where each frame calls the next (`null` inside models) |
| `unknown_witness` | When incomplete: `frames`, `locations` and `condition` of the shortest path to an unknown call, hot before cold; a `drop of a type parameter` after every other unknown as hot |
| `incomplete_reason` | `type_parameter` (a generic body whose instances resolve it) or `unresolved` |
| `generic_item` | The id of the generic function of an instance or of a polymorphic body in the run that wrote the report, which links them; compare it only within one report |

### `diagnostics[]`

| Field | Meaning |
| --- | --- |
| `function` | The `key` of the function that holds the expression |
| `span` | `file`, `line`, `col` of the expression, and `byte_start`, `byte_end`: its offsets in the file as it is on disk, end exclusive |
| `category` | `heap_allocation`, `heap_reallocation`, `heap_conditional_allocation`, `heap_transitive_allocation`, `heap_unknown_effect`, `heap_deallocation` |
| `headline` | The first line of the terminal diagnostic |
| `condition` | `condition: capacity exhausted (16/16)`, `condition: iterator-dependent`, `condition: input-dependent`, `condition: unresolved dynamic dispatch`, `condition: drop of a type parameter`, ... or `null` |
| `size` | `allocation size: 8 bytes` when known |
| `call_edges` | Calls between the expression and the allocation |
| `cold` | Allocates or reallocates (an unknown: reaches its unknown effect; a deallocation: runs) only on the way to a panic or an `Err` return, or in a `#[cold]` function. Every allocation and unknown diagnostic of a `hot_allocation_free` function is cold. A call that allocates only on cold paths and reaches an unknown on a hot one is a cold allocation, and a `heap_unknown_effect` under `--ignore-cold` |
| `witness`, `witness_locations` | Frames and locations from the function to the allocation (an allocation diagnostic) or to the unknown call (`heap_unknown_effect`): a frame for each call, a recursive one too (`index` at the recursive call, then `index` at the clone), and no call twice |

## `hotspots --format json`

An array in rank order (most allocation sites first):
`{"crate_name", "package", "target_kind", "is_bin", "function", "sites", "direct", "cond", "trans",
"max_call_edges"}`.
`sites` counts allocation diagnostics, cold ones included; `function` is the `key`.

## `diff --format json`

`{"crates": [...], "totals": {...}, "regressions": [...], "improvements": [...]}`. Each entry of
`crates`, and `totals`, holds its `crate_name`, the counts before and after (`funcs_before`,
`free_before`, `alloc_diags_before`, `direct_cond_before`, `unknown_before` and their `_after`),
and `unpaired_before`/`unpaired_after`: the functions of that side that pair with no function of
the other: by `key`, and against a report of HeapGuard 0.1 (`schema_version` 1) also by the
spelling that both versions share (without crate hashes, lifetimes, the default allocator and
parentheses around `dyn`, `<impl ..>` paths as methods of their self types, `core::` and `alloc::`
as `std::`), then by that spelling with each path inside brackets by its last segment (0.1 names
items through re-exports: `serde::Serialize` for `serde_core::Serialize`), each where that pairs
one function with one. Their changes are in neither list; a crate that only one report
holds has all of its functions unpaired. Each entry of `regressions` and `improvements` is `{"crate_name",
"function", "kind", "sites_before", "sites_after", "primary_witness"}`, where `crate_name` is the
crate as the tables name it (`shared (a1)`, `p (bin)`) and `function` the `key` of the newer
report. A function gets the first `kind` of this table that applies, so a regression wins
over an improvement. `--fail-on-regression` exits 1 when `regressions` is not empty.

| `kind` | In | Terminal label | Change |
| --- | --- | --- | --- |
| `became_allocating` | `regressions` | `alloc-free -> allocating` | Was allocation-free, now may allocate |
| `became_unknown` | `regressions` | `complete -> unknown` | `effects.incomplete` turned true, whatever `effects.may` is |
| `more_allocation_sites` | `regressions` | `more alloc sites` | More allocation diagnostics |
| `became_allocation_free` | `improvements` | `now alloc-free` | Was not allocation-free, now is |
| `became_complete` | `improvements` | `unknown -> complete` | `effects.incomplete` turned false, but the function may still allocate |
| `fewer_allocation_sites` | `improvements` | `fewer alloc sites` | Fewer allocation diagnostics |

## jq recipes

`R=target/hg.json` (a workspace report written with `-o`).

```bash
# Counts: functions, allocation-free, incomplete
jq '[.crates[].functions[]] | {functions: length,
    free: map(select(.allocation_free)) | length,
    incomplete: map(select(.effects.incomplete)) | length}' "$R"

# One function, by its key
jq '.crates[].functions[] | select(.key == "scan::count_keywords")' "$R"

# The functions that may allocate outside cold paths, with crate
jq -r '.crates[] | .crate_name as $c | .functions[]
       | select(.hot_allocation_free | not) | "\($c)\t\(.key)"' "$R"

# Hot allocation diagnostics per file, most first
jq '[.crates[].diagnostics[] | select((.cold | not) and
     (.category | IN("heap_deallocation", "heap_unknown_effect") | not))]
    | group_by(.span.file) | map({file: .[0].span.file, n: length}) | sort_by(-.n)' "$R"

# What is at one line
jq '.crates[].diagnostics[] | select(.span.file == "src/lib.rs" and .span.line == 27)
    | {category, headline, condition, cold, witness}' "$R"

# Why functions are incomplete, most common reason first
jq '[.crates[].functions[] | .unknown_witness.condition // empty]
    | group_by(.) | map({condition: .[0], n: length}) | sort_by(-.n)' "$R"

# One JSONL slice per crate for subagents (hot findings only)
jq -c '.crates[] | "\(.package).\(.crate_name).\(.target_kind)" as $c | .diagnostics[]
       | select(.cold | not) | {crate: $c} + .' "$R" > target/hg-findings.jsonl
jq -r '.crate' target/hg-findings.jsonl | sort -u | while read -r c; do
  jq -c --arg c "$c" 'select(.crate == $c)' target/hg-findings.jsonl > "target/hg-slice-$c.jsonl"
done
```
