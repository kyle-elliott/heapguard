# Allocation-free gates

A gate makes `cargo heapguard check` exit 1 when a named function may allocate, reallocate or has
an unknown effect. Repositories keep their gates in a task (`mise run heapguard`), in CI, in
`heapguard.toml` or as markers in the source; their `AGENTS.md` often states the rules. Add one
only when the user asks.

## Forms

| Form | Checks |
| --- | --- |
| `--assert-alloc-free <path>` / `assert_alloc_free = [...]` | One function |
| `--assert-alloc-free-prefix <path>` / `assert_alloc_free_prefix = [...]` | Every function at and below a path (whole `::` segments): a module or a type |
| `/// @heapguard:alloc_free` or `#[doc(alias = "heapguard::alloc_free")]` on a function | That function, on every `check` |
| `--deny-alloc` / `deny_alloc = true` | Any allocation or unknown diagnostic of the analyzed crates |

## Names

- The whole path as the report's `key` shows it, without the crate name: `ring::Ring::push`,
  `<dataflow::worklist::Worklist as dataflow::worklist::Queue>::push`. Whitespace and lifetimes
  do not matter (`Parser::<'a>::next` names `Parser::next`).
- A crate name in front limits it to the crates of that name: `x86_decoder::<...>::flow`. Two
  workspace members with one `[lib] name` are both checked.
- Generic arguments are optional: `Disassembler::decode_at` names
  `Disassembler::<A, D>::decode_at::<S>`.
- Names match whole paths, not substrings: `Instruction::operand` does not name
  `Instruction::operands_at_length`. A name that matches nothing fails the check with
  `matched no functions`.
- Find the exact name with `cargo heapguard inspect '<substring>' --mode deep -p <package>`, which
  prints the crate and the full path of each match, or with jq on `key`.

## Reading a failure

```text
heapguard: FAILED allocation-free assertion for `ring::ring::Ring::push`:
ring::ring::Ring::push

Effects:
    Heap allocation:   May
    ...
Primary allocation witness:
    ring::Ring::push()  at src/lib.rs:41:38
      └─ <... as std::iter::Iterator>::collect::<std::vec::Vec<u64>>()  at .../iterator.rs:2089:5
           └─ FromIterator::from_iter()
                └─ RawVec::grow_one()
                     └─ allocator::allocate()
```

The first frame's location is the call to change. An incomplete function also prints the path to
its unknown call. The exit code is 1 when any gate fails; the run checks every gate before it
exits.

## Adding a gate (only on request)

1. `cargo heapguard inspect '<path>' --mode deep -p <package>` shows no heap allocation, no
   reallocation and a complete summary on the current code.
2. Gate a monomorphic function or instance. A generic body that calls trait methods of its type
   parameters or drops a value of one holds only through the instances that the run analyzed, and
   only when it allocates nothing apart from those calls.
3. Gate all paths (no `--ignore-cold`) unless the repository's gates already leave cold paths out.
4. Prove the gate fires: add an allocation to the function, see the gate exit 1 with a witness,
   revert, see it exit 0.
5. Put the gate where the repository keeps its gates, in its style.

## `heapguard.toml`

Read from `--config <file>`, else from `heapguard.toml` beside `--manifest-path` or in the current
directory. Unknown keys are errors. Keys: `mode`, `closed_world`, `open_traits`, `profile`,
`target`, `features`, `all_features`, `no_default_features`, `include_derives`, `include_unwind`,
`max_recursion`, `max_fn_targets`, `custom_allocators`, `assume_alloc_free`, `assert_alloc_free`,
`assert_alloc_free_prefix`, `deny_alloc`, `no_unknown`, `ignore_cold`. Command-line flags add to
the lists of the file.
