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
| `instances[]` | The monomorphic instances that this crate analyzed of the generic functions of other workspace crates with conditions, as entries of `functions[]` (their `key` names their crate) |
| `diagnostics[]` | One entry per allocating, unknown or deallocating expression of each function (below): a macro that expands into several functions gives each an entry at its invocation |
| `rule_matches[]` | How often each rule of `--assume-alloc-free`, `--custom-allocator` and `--contract` matched in this crate and, with `--mode cached`, in the dependencies whose summaries it read: `{"flag", "rule", "matches"}`, `flag` being `assume_alloc_free`, `allocator` or `contract` (the `dyn` calls that took the contract and the impls checked against it); absent without rules |
| `contract_violations[]` | The impls of contracted trait methods that break their contract: those that this crate analyzed and, with `--mode cached`, those of the dependencies whose summaries it read. Each is `{"contract": {"method", "effect"}, "function", "crate_name", "location", "unknown", "foreign_alloc", "witness", "witness_locations", "cold"}`: the impl method (its `key` for one of this crate), its crate, its definition, whether it breaks the contract through an unknown effect rather than an allocation, whether only through an allocation of a foreign allocator (under `--deny-foreign-alloc`, absent otherwise), and the path to that effect. Absent when none |

### `functions[]`

| Field | Meaning |
| --- | --- |
| `key` | The canonical path of the function without the crate name (`scan::count_keywords`, `<Heap as Source>::size`, `helper::<u8, {closure@each::<u8>::{closure#0}}>`), as witnesses and diagnostics name it; unique within the crate. It depends only on the code, not on the version of HeapGuard or the `-C metadata` of the crates. Items of other crates are named by their crate and public path (`std::vec::Vec::<u8>::push`), a crate that shares its name with another by the end of the path of its root file (`hold::<foo@foo1::Thing>`), except a dependency of the standard library, which is `hashbrown@std` while the crate of crates.io of its name keeps its name (`count::<hashbrown::HashMap<u32, u32>>`), a crate named like an item at the root of the analyzed crate with a leading `::` (`wrap::<::dep::Thing>`); see [Names](../../../docs/reference.md#names). Terminal output and `hotspots` print the crate first (`lexer::scan::count_keywords`) |
| `effects.may` | Effects of some path: `"ALLOCATE \| REALLOCATE \| DEALLOCATE"` or a subset, `""` for none |
| `effects.must` | Effects of every path |
| `effects.incomplete` | Some call has unknown effects; `may` can miss effects |
| `hot_effects` | `may`, `must` and `incomplete` outside cold paths; only when they differ from `effects` |
| `extended_effects` | `HEAP_*`, `ATOMIC`, `LOCK`, `BLOCKING`, `PANIC`, `IO`, `FFI`, and `FOREIGN_ALLOC`. `PANIC`: some path may panic or abort, through a call (`panic!`, `unwrap`, a checked function of the standard library, `&s[a..b]`) or a runtime check of the compiler that may fail (a bounds check, an overflow when the profile checks overflow, a division or remainder by zero, a misaligned or null pointer), except the resume checks of `async` bodies, which only a broken executor triggers; see the effect card in `docs/reference.md`. `FOREIGN_ALLOC`: an allocation from a foreign allocator that is not the heap (Python's, through its C API), which `allocation_free` does not count; `--deny-foreign-alloc` makes the assertions fail on it |
| `allocation_free` | Neither allocates nor reallocates on any path, cold ones included, nothing unknown, and no `conditions`. A deallocation does not count |
| `hot_allocation_free` | The same, leaving out cold paths and cold conditions (what `--ignore-cold` gates check) |
| `asserted_alloc_free` | An in-source marker asserts it; `--assert-alloc-free` does not set it |
| `primary_witness`, `primary_witness_locations` | Frames from the function to its most important allocation (hot before cold, any allocation before an unknown call), and the `file:line:col` where each frame calls the next (`null` inside models) |
| `unknown_witness` | When incomplete: `frames`, `locations` and `condition` of the shortest path to an unknown call, hot before cold |
| `extended_witnesses[]` | Absent when empty: for `FOREIGN_ALLOC`, `{"effect", "frames", "locations", "cold"}` of the shortest path to the call of the foreign allocator, its last frame naming the allocator (`Python (foreign allocator)`) |
| `conditions[]` | A generic function only, absent when empty: the calls through its type parameters that each instance resolves, hot before cold, trait methods before drops, shorter paths first. Each is `{"text", "trait_method", "on", "witness", "locations", "cold"}`: the call as witnesses name it (`<T as std::clone::Clone>::clone`, `drop(T)`), the trait method (absent for a drop), the type that it is on (`T`, `<I as std::iter::IntoIterator>::IntoIter`), the frames and `file:line:col` from the function to the call, and whether only cold paths reach it. The function is allocation-free under its conditions when `effects` neither allocates, reallocates nor is incomplete (`hot_effects` under `--ignore-cold`) |
| `generic_item` | The id of the generic function, on a generic function with conditions and on its monomorphic instances in `functions[]` and `instances[]`, which links them for the gates; compare it only within one report |
| `contracts[]` | The trait contracts that `effects` rest on, `{"method", "effect"}`: a `dyn` call on a path of the function took the effect of the contract instead of an unknown. Absent when none |

### `diagnostics[]`

| Field | Meaning |
| --- | --- |
| `function` | The `key` of the function that holds the expression |
| `span` | `file`, `line`, `col` of the expression, and `byte_start`, `byte_end`: its offsets in the file as it is on disk, end exclusive |
| `category` | `heap_allocation`, `heap_reallocation`, `heap_conditional_allocation`, `heap_transitive_allocation`, `heap_unknown_effect`, `heap_deallocation` |
| `headline` | The first line of the terminal diagnostic |
| `condition` | `condition: capacity exhausted (16/16)`, `condition: iterator-dependent`, `condition: input-dependent`, `condition: unresolved dynamic dispatch`, `condition: generic target of an indirect call`, ... or `null` |
| `size` | `allocation size: 8 bytes` when known |
| `call_edges` | Calls between the expression and the allocation |
| `cold` | Allocates or reallocates (an unknown: reaches its unknown effect; a deallocation: runs) only on the way to a panic or an `Err` return, or in a `#[cold]` function of the workspace. Every allocation and unknown diagnostic of a `hot_allocation_free` function is cold. A call that allocates only on cold paths and reaches an unknown on a hot one is a cold allocation, and a `heap_unknown_effect` under `--ignore-cold` |
| `witness`, `witness_locations` | Frames and locations from the function to the allocation (an allocation diagnostic) or to the unknown call (`heap_unknown_effect`): a frame for each call, a recursive one too (`index` at the recursive call, then `index` at the clone), and no call twice |

## `hotspots --format json`

An array in rank order (most allocation sites first):
`{"crate_name", "package", "target_kind", "is_bin", "function", "sites", "direct", "cond", "trans",
"max_call_edges"}`.
`sites` counts allocation diagnostics, cold ones included; `function` is the `key`.

## `diff --format json`

`{"crates": [...], "totals": {...}, "regressions": [...], "improvements": [...]}`. Each entry of
`crates`, and `totals`, holds its `crate_name`, the counts before and after (`funcs_before`,
`free_before`, `free_if_before` (allocation-free under conditions), `alloc_diags_before`,
`direct_cond_before`, `unknown_before` and their `_after`), and
`unpaired_before`/`unpaired_after`: the functions of that side that pair by `key` with no function
of the other. Their changes are in neither list; a crate that only one report holds has all of its
functions unpaired. Each entry of `regressions` and `improvements` is `{"crate_name", "function",
"kind", "sites_before", "sites_after", "primary_witness", "conditions_added",
"conditions_removed", "verdict_before", "verdict_after", "change_witness"}`, where `crate_name` is
the crate as the tables name it (`shared (a1)`, `p (bin)`), `function` the `key` and
`primary_witness` the witness of the newer report, and the condition lists hold the `text` of the
conditions that the function gained and lost (absent when empty). `verdict_before` and
`verdict_after` say what each report says of the function: `allocation_free`,
`allocation_free_if_conditions` (allocation-free under its conditions), `allocating`
(`effects.may` allocates or reallocates, complete or not) or `incomplete` (no allocation, but an
unknown call). `change_witness` holds the frames of the witness of the change, of the newer report
for a regression and of the older one for an improvement: its `unknown_witness` for
`became_unknown` and `became_complete`, the `witness` of the first condition in
`conditions_added` for `gained_conditions` and in `conditions_removed` for `lost_conditions`, and
its `primary_witness` for the other kinds. A function gets the first
`kind` of this table that applies, so a regression wins over an improvement.
`--fail-on-regression` exits 1 when `regressions` is not empty.

| `kind` | In | Terminal label | Change |
| --- | --- | --- | --- |
| `became_allocating` | `regressions` | `alloc-free -> allocating` | Was allocation-free, also under its conditions, now may allocate |
| `became_unknown` | `regressions` | `complete -> unknown` | `effects.incomplete` turned true, whatever `effects.may` is |
| `gained_conditions` | `regressions` | `new conditions` | Has a condition that it did not have |
| `more_allocation_sites` | `regressions` | `more alloc sites` | More allocation diagnostics |
| `became_allocation_free` | `improvements` | `now alloc-free` | Was not allocation-free (also: allocation-free only under conditions), now is |
| `became_complete` | `improvements` | `unknown -> complete` | `effects.incomplete` turned false, but the function may still allocate |
| `lost_conditions` | `improvements` | `fewer conditions` | Lost conditions and gained none |
| `fewer_allocation_sites` | `improvements` | `fewer alloc sites` | Fewer allocation diagnostics |

Both reports have `schema_version` 3, or one has 2 (HeapGuard 0.2), which lists no conditions: a
function that it records complete had none, so each condition of the function in the other report
is new or lost; the conditions of a function that it records incomplete do not compare, and a
function that it marks `"incomplete_reason": "type_parameter"` (a generic function whose only
unknowns are calls through its type parameters) compares neither in completeness nor in
allocation freedom. `diff` fails on a report of schema 1 (HeapGuard 0.1): write it again.

## jq recipes

`R=target/hg.json` (a workspace report written with `-o`).

```bash
# Counts: functions, allocation-free, allocation-free under conditions, incomplete
jq '[.crates[].functions[]] | {functions: length,
    free: map(select(.allocation_free)) | length,
    free_if: map(select(.conditions and (.effects.incomplete | not)
      and (.effects.may | split(" | ") | any(. == "ALLOCATE" or . == "REALLOCATE") | not)))
      | length,
    incomplete: map(select(.effects.incomplete)) | length}' "$R"

# The conditions of the generic functions, with crate
jq -r '.crates[] | .crate_name as $c | .functions[] | select(.conditions)
       | "\($c)\t\(.key)\t\([.conditions[].text] | join(", "))"' "$R"

# One function, by its key
jq '.crates[].functions[] | select(.key == "scan::count_keywords")' "$R"

# The functions that may allocate outside cold paths, with crate
jq -r '.crates[] | .crate_name as $c | .functions[]
       | select((.hot_effects // .effects).may | split(" | ")
                | any(. == "ALLOCATE" or . == "REALLOCATE"))
       | "\($c)\t\(.key)"' "$R"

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
