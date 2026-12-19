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
| `--contract <method>=alloc-free` / `[contracts]` | Every impl of the trait method in the workspace (the `dyn` calls of the method assume it) |
| `--deny-foreign-alloc` / `deny_foreign_alloc = true` | With the assertions above, in-source markers and `alloc-free` contracts included, also an allocation from a foreign allocator (`FOREIGN_ALLOC`: Python's), which they pass otherwise; the failure shows the path to the allocator |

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
its unknown call, and under `--deny-foreign-alloc` a function that allocates from a foreign
allocator the path to it (`Foreign allocation witness:`, ending in `Python (foreign allocator)`).
The exit code is 1 when any gate fails; the run checks every gate before it exits.

A function that is allocation-free under a trait contract passes and names it
(``heapguard: `app::log_it` is allocation-free under the trait contract `log::Log::log`
(alloc-free)``). A trait contract fails at the impl that breaks it, with the witness of its
allocation:

```text
heapguard: FAILED contract in `app`: `<Loud as log::Log>::log` (app/src/lib.rs:21:5) breaks the contract `log::Log::log` (alloc-free): it may allocate
    <Loud as log::Log>::log()  at app/src/lib.rs:22:20
      └─ std::fmt::format()  at .../fmt.rs:652:1
```

Fix the impl or drop the contract; a contract that the code does not keep makes every result that
rests on it wrong. An impl of a dependency only warns (`heapguard: warning: in the dependency
...`): the program may install another impl, but a `dyn` call that reaches that one breaks the
assumption.

## Generic functions

A generic function has conditions: the calls through its type parameters that each instance
resolves (`<T as std::clone::Clone>::clone`, `drop(T)`). A gate on it passes when it allocates
nothing apart from its conditions and each monomorphic instance that the run analyzed in the
workspace is allocation-free, and prints the conditions it rests on:

```text
heapguard: `codec::first_clone::<T>` is allocation-free if `<T as std::clone::Clone>::clone` is
```

An instance that allocates fails the gate of the generic function:

```text
heapguard: FAILED allocation-free assertion for `codec::first_clone::<T>`: it is allocation-free if `<T as std::clone::Clone>::clone` is, and 1 of its 2 analyzed instances may allocate or are unknown:
codec::first_clone::<std::string::String>
...
```

Fix the instance's type (its `Clone`, its `Drop`) or the caller that instantiates it, as the
instance's witness shows; the conditions of the generic function are not a defect. The pass rests
on the instances of the workspace: a crate outside it may instantiate the function with a type
whose methods allocate.

## Adding a gate (only on request)

1. `cargo heapguard inspect '<path>' --mode deep -p <package>` shows no heap allocation, no
   reallocation and a complete summary on the current code.
2. Gate a monomorphic function or instance where you can. A generic function holds under its
   conditions and through the instances that the run analyzed (above), and only when it allocates
   nothing apart from its conditions.
3. Gate all paths (no `--ignore-cold`) unless the repository's gates already leave cold paths out.
4. Prove the gate fires: add an allocation to the function, see the gate exit 1 with a witness,
   revert, see it exit 0.
5. Put the gate where the repository keeps its gates, in its style.

## `heapguard.toml`

Read from `--config <file>`, else from `heapguard.toml` beside `--manifest-path` or in the current
directory. Unknown keys are errors. Keys: `mode`, `closed_world`, `open_traits`, `profile`,
`target`, `features`, `all_features`, `no_default_features`, `include_derives`, `include_unwind`,
`max_recursion`, `max_fn_targets`, `max_conditions`, `max_specializations`, `custom_allocators`,
`assume_alloc_free`, `contracts` (a table: `"log::Log::log" = "alloc-free"`), `assert_alloc_free`,
`assert_alloc_free_prefix`, `deny_alloc`, `deny_foreign_alloc`, `no_unknown`, `ignore_cold`.
Command-line flags add to the lists of the file.
