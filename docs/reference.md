# HeapGuard reference

The precise meaning of HeapGuard's results, the rules of its gates and assumptions, its outputs,
what the analysis resolves, and how `cargo heapguard` runs the compiler. The
[README](../README.md) shows how to use it.

## What a result means

### Allocation-free

An allocation-free function neither allocates nor reallocates on any path, has no unknown effect,
and has no [condition](#conditions-of-generic-functions). A deallocation (the drop of an owned heap
value) does not count: it fails neither `--assert-alloc-free` nor `--deny-alloc`. The
`heap_deallocation` lint (`allow` by default) reports it, and the JSON report keeps it in the
`effects` of the function.

The entry of an `async fn` (or `gen fn`) holds the effects of its body too: the item only builds
the future, and the body (`name::{closure#0}`, which keeps an entry of its own) runs when the
future is polled. So `--assert-alloc-free name` checks the body. The entry of each instance of a
generic `async fn` (`name::<u32>`) holds the effects of the body of that instance.

### Cold effects

A **cold** effect runs only on the way to a panic, an abort or an `Err` return: `return
Err(format!(..))` (in an `async fn` too), the error a `?` returns, `Poll::Ready(Err(..))` of a
`Future::poll`, the closures of `ok_or_else`/`map_err` (a local closure that only cold calls reach
is cold as a whole, its own diagnostics included), the message of a `panic!`, the handling of a
failed allocation (`handle_alloc_error`, the `Err` of `try_reserve`), an error that a local holds
until a `match` or `?` returns it (`let r = .. Err(make_error()) ..; match r { Ok(v) => Ok(v),
Err(e) => Err(wrap(e)) }`: a `match` on a local takes only the arm of the variant that it holds,
unless a mutable borrow or a raw pointer of the local may change it). This holds in every crate,
the standard library and the dependencies included.

The workspace can mark more paths cold: a call that only a `core::hint::cold_path()` of a
workspace crate reaches is cold, and so are a call of a `#[cold]` function of the workspace and the
effects of its body. The `#[cold]` functions and `cold_path()` hints of the dependencies and of the
standard library are not: they weigh branches for the optimizer, not failures, and mark paths that
a hot path pays, such as the growth of a hash table (hashbrown's `#[cold]` `reserve_rehash`, behind
`HashMap::insert`, `entry` and `extend`), the growth of a `Vec`, or the large-input branch of the
sort. To leave out such a call, make it from a `#[cold]` function of your own.

Cold diagnostics carry the note `cold path`, the JSON report marks them `"cold": true` and gives
each function `hot_allocation_free`. `--ignore-cold` (`ignore_cold = true` in `heapguard.toml`)
drops them from the report and from `--deny-alloc`, and the allocation-free assertions check
`hot_allocation_free`. A diagnostic is cold when its hot paths hold none of the effects that it
reports: an allocation diagnostic when they neither allocate nor reallocate, a
`heap_unknown_effect` when they reach no unknown effect, a `heap_deallocation` when they do not
deallocate. A call whose callee drops a value on its hot path and allocates only on a cold one is
cold, and the drop stays a hot `heap_deallocation` in the callee. A call whose callee allocates
only on a cold path and reaches an unknown effect on a hot one is a cold allocation; with
`--ignore-cold` the call reports that unknown instead, so the report and `--deny-alloc` agree with
`hot_allocation_free`.

### Unknown effects

A call whose effects HeapGuard cannot resolve is a `heap_unknown_effect`, and the function that
makes it has `effects.incomplete`: a `dyn` call that neither the local code, the privacy of the
trait (a trait that only its crate can implement: one that it does not export, or one sealed by
such a supertrait, `pub trait Sealed` in a private module too, also in a dependency),
`--closed-world` nor a [trait contract](#trait-contracts) resolves, a function pointer whose
functions the analysis does not see (the vtable of a `Waker` that a caller passes, a table of
more than `--max-fn-targets` functions), foreign code other than the
[functions of C libraries that HeapGuard describes](#the-analysis) (condition `FFI boundary`), a
function of a dependency without MIR in `--mode fast` (condition
`opaque external call`; `--mode cached` reads the summary of the dependency), a call past the
recursion limit, or a [condition](#conditions-of-generic-functions) that no instance decides:
`generic target of an indirect call`, `condition that the call cannot instantiate` and
`condition limit reached`. The walk follows each call chain to its end, however deep, except a
polymorphic recursion: a function that recurs with ever larger generic arguments (`f::<T>` calling
`f::<Vec<T>>`), which
`cargo check` accepts and a build rejects. It enters no instance of a function that recurs on the
chain with larger generic arguments than at each instance before more often than
`--max-recursion` (32 by default; `max_recursion` in `heapguard.toml`); a recursion down a type
(`<Wrap<T> as Walk>::walk` calling `T::walk`) never reaches it. A local instance that only such
calls reach (`f::<Vec<Vec<u8>>>` past the limit) is not walked: its own entry is unknown too, with
the condition `polymorphic recursion limit reached`. A drop of a type that needs none under the
bounds of the generic body or of its caller (`T` or `[T]` with `T: Copy`) has no effect, and a
value that only borrows, guards or weakly points to a `T` (`&T`, `MutexGuard<'_, T>`, `Weak<T>`,
`PhantomData<T>`) drops none. An incomplete function also carries
`unknown_witness` in the JSON report: the frames and locations of the shortest path to a call whose
effects are unknown, and its `condition` (such as `unresolved dynamic dispatch`): a hot unknown
before a cold one, however long their paths. Its primary witness shows a known allocation first, a
cold one before a hot unknown, so the effect card of a failed assertion prints both. The summary
of another crate carries the path and the condition of its unknown as well, so a path through that
crate continues
to the unknown call. A call whose callee both allocates and has an unknown effect is one
allocation diagnostic, whose witness leads to the allocation that the callee's primary witness
shows; the unknown is a `heap_unknown_effect` at the call that makes it and the `unknown_witness`
of each function that reaches it.

`--no-unknown` leaves `heap_unknown_effect` diagnostics out of the report and `--deny-alloc`; it
makes no function allocation-free.

### Conditions of generic functions

A generic body calls through its type parameters: a trait method of a type that a type parameter
decides (`s.put(2)` in `fn total<S: Store>(s: &S)`, `<<I as IntoIterator>::IntoIter as
Iterator>::next` in a `for` loop over an `I: IntoIterator`, `f(1)` of an `F: Fn(u32)`), or the drop
of such a type (`drop(x)` or the end of the scope of an `x: T`, an `Option<T>` or a `(T, U)`, the
elements of a `Vec<T>` that it drops or that `clear` and `truncate` remove, the drop glue that
`ptr::drop_in_place` runs on `[T]` in the `Drop` of a buffer). Each monomorphic instance resolves
these calls, so they are the **conditions** of the body, not unknowns. The JSON report lists them
under `conditions` (`<S as Store>::put`, `drop(T)`), each with its witness from the function to the
call, and a generic function that calls another takes on the conditions of its callee that its own
type parameters decide. A call that the privacy of the trait or `--closed-world` resolves is no
condition, and a drop of a type that needs none under the bounds of the body or of its caller
(`T: Copy`) has no effect.

The `effects` of a function with conditions are its effects when none of its conditions allocates
or is unknown. The function is not allocation-free (`allocation_free` is false), but
**allocation-free if** its conditions are: the effect card, `summary` (column `FreeIf`) and the
gates show it. A condition is cold when only cold paths reach it (`"cold": true`); `--ignore-cold`
leaves it out. Conditions make no diagnostic: a generic body that allocates nothing of its own
shows no `heap_unknown_effect` at `s.put(2)` and passes `--deny-alloc`, while the callers that
instantiate it with an allocating type report the allocation at their call.

Each monomorphic instance has its own verdict: `total::<Mem>` is allocation-free when
`<Mem as Store>::put` is, and `total::<Heap>` allocates when `<Heap as Store>::put` does, with the
witness through that impl. Its entry carries the `generic_item` of its body, and the report of a
crate lists its instances of the generic functions of other workspace crates under `instances`.
`--mode deep` walks each instance with the MIR of the dependency. `--mode cached` reads the summary
of the generic function, whose conditions each instance instantiates with its own type arguments
(`dep::first_clone::<String>` resolves `<String as Clone>::clone`); a condition whose type the
summary cannot rebuild for the instance, such as a type that holds a `dyn` type
(`<T as Sink<Box<dyn Debug>>>::put`), is an unknown (`condition that the call cannot
instantiate`). A trait call whose type arguments are a `dyn` type themselves, behind references
or not (`<T as PartialEq<dyn Any>>::eq`), is a `dyn` call, `unresolved dynamic dispatch`, in the
generic function; `--mode deep` resolves both in the walked instance.

A body that may allocate or reallocate apart from its conditions (`may` of its `effects` holds
`ALLOCATE` or `REALLOCATE`; of its `hot_effects` under `--ignore-cold`) is allocating, as a
function that is not generic: `vec![x.clone()]` allocates for every `T`, and
`fn make<T: Default>() -> Box<T>` allocates, although its only instance, `make::<()>`, boxes a
zero-sized value.

A function that is not generic never has conditions: a condition that reaches it is an unknown. A
generic function that a call reaches under the bounds of its own declaration rather than with the
arguments of the call, through a function pointer that erases its type arguments or through
`--closed-world`, has conditions that the call does not decide (the drop of a `bytes::Bytes` made
by `Bytes::from_owner` calls `bytes::bytes::owned_drop::<T>` through its vtable): its conditions
are an unknown of the caller, `generic target of an indirect call`. A generic function with more
conditions than `--max-conditions` (512 by default; `max_conditions` in `heapguard.toml`), with a
condition whose type has more than 256 nodes, or in a cycle whose conditions do not settle, is
unknown (`condition limit reached`).

### Witnesses

Witnesses in the JSON report (`witness_locations`, `primary_witness_locations`) and in the effect
cards of failed assertions give the source location (`file:line:col`) of each frame: where it calls
the next one, also in the frames that the summary of another crate brings in. Those frames name
the items of that crate as the reading crate names them, by the label of the crate and its public
path there, else its definition path (`bytes::BytesMut::shallow_clone`, `::a::Buf::grow` beside a
root item named `a`), while the report of a crate names its own items without the crate. Frames
name each item of the standard library by its path in `std` (`std::sync::Condvar::notify_one`),
also where a dependency re-exports it (`pub use std::sync::Condvar;`) and where a `no_std` crate
reaches `std` only through a dependency; a crate that does not load `std` names them by `core` and
`alloc`. The items that `std` does not re-export have the path of their crate
(`alloc::collections::btree::node::NodeRef::new_leaf`), also when a module of the crate declares
`extern crate alloc;` or a dependency re-exports the crate (`pub extern crate alloc;`). The models
of the standard library read the same paths, so they apply wherever the crate sees the item.

Each call has a frame, a recursive one too: the witness of `return index(&next);` in `index`
starts with two `index` frames, the recursive call and then the call in `index` that allocates
(`stream.command.clone()`), and the same holds for a call of another function of a cycle. A
witness names a call once: when the path of the callee runs through the same call again, also
through the summary of another crate, the witness starts at that call, and `call_edges` counts the
calls of that shorter path. A witness shows at most 32 calls below its first frame: a longer path
shows its first 32, and `call_edges` counts all of its calls.

## Gates

| Form | Checks |
| --- | --- |
| `--assert-alloc-free <path>`, `assert_alloc_free` | One function |
| `--assert-alloc-free-prefix <path>`, `assert_alloc_free_prefix` | The functions at and below a path (whole `::` segments): a module or a type |
| `/// @heapguard:alloc_free` or `#[doc(alias = "heapguard::alloc_free")]` on a function | That function, on every `check` |
| `--deny-alloc`, `deny_alloc` | Every allocation and unknown diagnostic of the analyzed crates |
| `--contract <method>=<effect>`, `[contracts]` | Every impl of the trait method in the workspace ([Trait contracts](#trait-contracts)) |
| `--deny-foreign-alloc`, `deny_foreign_alloc` | With the assertions above, in-source markers and `alloc-free` contracts included, also an allocation from a foreign allocator (`FOREIGN_ALLOC`: Python's), which they pass otherwise; the failure shows the path to the allocator |

`--assert-alloc-free` names one function by its whole path as the report's `key` shows it
(`parser::Frame::decode`, `<Heap as Source>::size`), optionally after its crate name
(`my_crate::parser::Frame::decode`), with or without generic arguments (`Disassembler::decode_at`
names `Disassembler::<A, D>::decode_at::<S>`), and with any whitespace and lifetimes.
`Instruction::operand` does not name `Instruction::operands_at_length`, and a path that names no
function fails the check. `inspect` matches substrings of the key.

Each function has one entry, whose `key` is unique in the report of its crate. A generic function
has the entry of its definition (`Crew::<D>::home`) and one for each monomorphic instance; a call
from another generic function (`Crew::<D>::home` in `perform::<D>`) adds none, and neither does a
method of an impl that is generic over lifetimes only (`S::copy` of `impl<'a> S<'a>`).

A generic function with [conditions](#conditions-of-generic-functions) passes an assertion when it
is allocation-free under its conditions and each monomorphic instance of it that the run analyzed
is allocation-free: the entries of its own crate and the `instances` of the other workspace crates
(that takes the summary caches of `--mode cached` or `--mode deep`). It then prints its conditions,
at most four and then how many more (`inspect` lists all of them):

```text
heapguard: `demo::first_clone::<T>` is allocation-free if `<T as std::clone::Clone>::clone` is
```

An instance that may allocate or is unknown fails the assertion of the body, which prints its
conditions and the effect card of each failing instance
(``FAILED allocation-free assertion for `demo::first_clone::<T>`: it is allocation-free if
`<T as std::clone::Clone>::clone` is, and 1 of its 2 analyzed instances may allocate or are
unknown``). A generic function that allocates apart from its conditions, or has an unknown effect,
fails as any other function. The pass trusts the closed world of the workspace: a crate outside it
may instantiate the body with a type whose methods or `Drop` allocate, and the conditions name what
such a type has to provide. An in-source marker on a generic function follows the same rule; when
the lint runs without `cargo heapguard`, it checks the instances of the crate of the function.
`--ignore-cold` leaves cold conditions out of the check and the line.

#### Names

Keys, witnesses and diagnostics name functions and types by their canonical paths:

- an item of the analyzed crate by its path in the crate (`scan::count_keywords`); an item of
  another crate by its crate and its public path there, never through the re-export of a third
  crate (`other::Thing` for a dependency's `pub use other::Thing as T;`), else by its definition
  path (`alloc::raw_vec::RawVecInner::grow_amortized`);
- the items of `core` and `alloc` by their paths in `std` (`std::vec::Vec::<u8>::push`) in every
  crate, `#![no_std]` included, except where `std` names another item or none
  (`core::panicking::panic_fmt`, `core::fmt::rt::Argument::new_display`);
- a crate that shares its name with another loaded crate that the analyzed crate can name by the
  end of the path of its root file (`foo@foo1::Thing`, `hashbrown@hashbrown-0.15.2::HashMap`);
- a dependency of the standard library, which the analyzed crate reaches only through `std`,
  `core`, `alloc`, `proc_macro` or `test` (`hashbrown`, `libc`, `gimli`), by `@std`
  (`hashbrown@std::HashMap`) where another loaded crate has its name, else by its name alone; a
  crate of that name that the analyzed crate can name has no label for it
  (`hashbrown::HashMap` for one of crates.io, whatever its version);
- a crate named like an item at the root of the analyzed crate with a leading `::`
  (`::dep::make` beside a `mod dep`);
- a method by its self type: `<Frame as Decode>::decode` of a trait impl, `Vec::<u8>::push` and
  `<[u64]>::sort` of an inherent one, `std::io::Read::read` for a trait method that no impl
  resolves; a closure by the path of its parent instance
  (`apply::<{closure@parse::<u8>::{closure#0}}>`), also inside the arguments of another closure;
- generic arguments without trailing default arguments (`Vec<u8>`, not
  `Vec<u8, std::alloc::Global>`), and no lifetimes: not in generic arguments, references, bounds,
  nor in the parameter of an `impl Trait` argument (`count::<impl IntoIterator<Item = &u8>>`);
- a constant argument or array length by its value (`<Uint<2> as Encode>::first`,
  `<[u8; 32] as State>::serialize`), never by the expression that the source or a macro writes
  (`{ nlimbs($bits) }`, `[u8; sizes::$n::USIZE]`); one that depends on a generic parameter by its
  expression as macros expand it (`<Pair<N, { N * 2 }> as Len>::len`);
- a `dyn` type never in parentheses (`Box<dyn std::any::Any + Send>`), one of `Fn`, `FnMut`,
  `FnOnce` or their async forms with its arguments in parentheses as the source writes them
  (`Box<dyn std::ops::FnMut(u8)>`, `&dyn std::ops::Fn(&u8) -> bool`, no `-> ()`);
- items of one name in one scope by their place (`_::helper`, `_#1::helper` for the functions of
  two `const _` blocks); in a test target, the items that the test harness adds end in `#test`
  (`main#test`), so the tests keep their names; the methods of impls of one trait whose headers
  print alike end in `#1`, `#2` after those of the first: under specialization the most general
  impl comes first, otherwise the impl defined first (`<fn(&u8) as Name>::name` and
  `<fn(&u8) as Name>::name#1` for the impls for `fn(&u8)` and `for<'a> fn(&'a u8)`).

A rule (`--assume-alloc-free`, `--custom-allocator`, `--open-trait`, `--contract`) names an item of
the analyzed crate with or without the name of the crate in front (`decode::table` or
`my_crate::decode::table`).

`check` evaluates every gate, prints the effect card and the witness of each failure, and exits
with 1 when one fails.

## Assumptions

### Trusted callees

`--assume-alloc-free` (`assume_alloc_free` in `heapguard.toml`) treats callees as allocation-free
without checking them; it overrides the models of the standard library:

```bash
# Every call of a function (a path, or the end of one after `::`), such as an FFI function
cargo heapguard check --assume-alloc-free fast_c_hash --assert-alloc-free call_ffi
# One generic instance, as witnesses name it
cargo heapguard check --assume-alloc-free "<std::str::Chars<'_> as std::iter::Iterator>::collect::<std::string::String>"
# The calls that one function makes itself
cargo heapguard check --assume-alloc-free 'Iterator::collect@decode::processor_dependent'
# The calls whose expression spans a line of a file (the end of its path)
cargo heapguard check --assume-alloc-free 'collect@src/decode.rs:212'
```

A rule names a function by its canonical path ([Names](#names)) or by the end of it after `::`,
with any whitespace and lifetimes: an item of the standard library by its path in `std`, also
where a dependency re-exports it (`std::sync::Condvar::notify_one`, not
`wasm_sync::Condvar::notify_one`), an item of the analyzed crate with or without the name of the
crate (`decode::table`, `my_crate::decode::table`). An item that its crate re-exports matches its
definition path too (`dep::inner::Foo::make` of `pub use inner::Foo;`), also in the analysis of
that crate, where it matches its public path as well (`dep::Foo::make`, as the crates that use it
name it), and a method of a trait impl matches the trait method (`Read::read`) and its self type
(`File::read`). A rule with generic
arguments names the instance with exactly those arguments. A rule after `@` trusts only those
calls of the callee: the callee keeps its effects everywhere else. A rule without `@` also replaces
the effects of the function itself, so `inspect` of a trusted function shows none; analyze with a
configuration without the rule to see them. A path names the function in every crate of that
name, such as each version of a dependency. `--custom-allocator` names functions as rules without
`@` do. A rule of either option that matches no function in any analyzed crate prints a warning
(``heapguard: warning: --assume-alloc-free `nope::f` matched no function in any analyzed crate``),
and the JSON report counts the matches of each rule in each crate (`rule_matches`), with those in
the analyses of the dependencies whose summaries the crate read.

### Closed world

`--closed-world` (`closed_world = true`) resolves a `dyn` call of a trait that a workspace member
defines through the implementations of that trait in the workspace; the traits of dependencies stay
open, as crates outside the workspace may implement them, also a trait of another version of a
workspace member, which has the same path. `--open-trait` (`open_traits`) keeps traits open: its
path matches whole `::` segments anywhere in the canonical path of a trait method, after the name
of its crate, so `Codec` keeps every method of `codec::Codec` and of `plugin::Codec` open but none
of `Codecs`, and `Codec::encode` keeps only that method open. A pattern names a trait of the
analyzed crate with or without the name of the crate in front (`PureCodec` or
`codec_traits::PureCodec`). A pattern that names no trait method of an unresolved call prints a
warning.

```bash
cargo heapguard check --closed-world --workspace
cargo heapguard check --closed-world --open-trait Plugin --workspace
```

### Trait contracts

A contract states the effect of every impl of a trait method, and a `dyn` call of the method that
nothing else resolves takes that effect instead of an unknown:

```toml
[contracts]
"log::Log::log" = "alloc-free"
"tracing_core::Subscriber" = "alloc-free" # every method of the trait
"std::io::Write::write" = "may-allocate"
```

```bash
cargo heapguard check --contract log::Log::log=alloc-free
```

A key names a trait method by its canonical path or the end of it after `::`, as a rule of
`--assume-alloc-free` names a function, or a trait, which stands for each of its methods; the
contract of a method comes before that of its trait, and the command line before
`heapguard.toml`. The effect is one of:

- `alloc-free`: every impl is allocation-free: it neither allocates nor reallocates and has no
  unknown effect (it may deallocate). A `dyn` call of the method may deallocate, nothing else.
  Under `--deny-foreign-alloc` an impl that allocates from a foreign allocator breaks it too
  (`it allocates from a foreign allocator`), as it fails an allocation-free assertion.
- `may-allocate`: an impl may allocate, reallocate and deallocate. A `dyn` call of the method is a
  known allocation (`Potential allocation · trait contract`), not an unknown, and no impl breaks
  the contract.

The assumption stays visible: the witness of such a call ends in the contract
(`log::Log::log (contract: alloc-free)`), and the function that makes it, and each function that
reaches it, also through the summary of another crate, lists the contracts that its effects rest
on: `contracts` in the JSON report, ``Assumes the trait contract `log::Log::log` (alloc-free).``
in its effect card, and in the line of an allocation-free assertion that it passes:

```text
heapguard: `dynlog::log_it` is allocation-free under the trait contract `log::Log::log` (alloc-free)
```

The run checks against its contract each impl of a contracted method that it analyzes: the
methods of the workspace crates (a provided method of the trait too), and the instances of
generic impls that the walk reaches. `--mode cached` analyzes each dependency on its own and
checks every impl of it, and a workspace crate reports the violations of the dependencies whose
summaries it reads, directly or through those of another dependency. `--mode deep` analyzes no
dependency on its own: it checks an impl of a dependency only when the walk of a workspace crate
reaches it (a call that its receiver devirtualizes, an instance of a generic impl). An impl that
breaks the contract (a generic one under its conditions) is a `heap_contract_violation` (deny) at
the method and an entry of `contract_violations` in the report of the crate. One of the workspace
fails `check`:

```text
heapguard: FAILED contract in `app`: `<Loud as log::Log>::log` (app/src/lib.rs:21:5) breaks the contract `log::Log::log` (alloc-free): it may allocate
```

One of a dependency prints a warning (``heapguard: warning: in the dependency `noisy`, ...``) and
fails no gate, as the program may install another impl; the warning says that a `dyn` call that
reaches that impl breaks the assumption. Under `--ignore-cold`, an impl that allocates only on
cold paths keeps the contract.

A contract stands only for an unknown:

- A call that HeapGuard resolves takes the effects of the impls that it reaches: a receiver of a
  known type, a trait that its privacy closes, or `--closed-world`, which closes the traits of the
  workspace first; the contract applies to the calls that stay open, such as those of the traits
  of dependencies or of `--open-trait`.
- `--assume-alloc-free` comes first: a trusted call site needs no contract, and a trusted impl
  keeps the contract unchecked.
- A condition of a generic function (`<L as log::Log>::log` in `fn emit<L: log::Log + ?Sized>`)
  stays a condition: each instance resolves it to its impl, which the run checks against the
  contract. An instance that makes it a `dyn` call (`emit::<dyn log::Log>`, or
  `emit::<&dyn log::Log>` through the impl for `&T`) takes the contract as a `dyn` call does, in
  `--mode deep` and in `--mode cached`, where the summary of the generic function settles it. An
  unknown that a condition becomes (`generic target of an indirect call`) stays unknown.

A contract that matches no `dyn` call and no impl in any analyzed crate prints a warning
(``heapguard: warning: --contract `nope::Trait` matched no `dyn` call or impl of a trait method in
any analyzed crate``), and `rule_matches` counts the calls and impls of each (`"flag":
"contract"`).

## Outputs

### Effect card (`inspect`, failed assertions)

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
    Foreign alloc:     None

Primary allocation witness:
    solver::solve()
      └─ std::boxed::Box::<[witness::WitnessFrame; 1]>::new_uninit()
           └─ alloc::alloc::exchange_malloc()
                └─ allocator::allocate()
```

`Panic` (`PANIC` in the JSON report) is `May` when some path of the function, a cold one too, may
panic or abort:

- a call of a function that panics or aborts: `panic!`, `unwrap`, `expect`, `handle_alloc_error`,
  a function of the standard library that checks its arguments or its state (`chunks(0)`,
  `split_at`, `RefCell::borrow_mut`, a growth of a `Vec` on capacity overflow, `try_reserve`
  excepted), the index of a slice, a string, a `Vec` or a `String` through `Index` (`&s[a..b]`,
  `v[i]` on a `Vec`, not `&s[..]`), an atomic operation whose ordering is not a constant that it
  takes;
- a runtime check of the compiler that may fail: a bounds check (`v[i]` on a slice or an array), an
  arithmetic overflow when the profile checks overflow (`overflow-checks`, on in the `dev`
  profile; the arithmetic of the standard library, such as `<u32 as Add>::add` or `pow`, follows
  the profile of the analyzed crate), a division or a remainder by zero, a misaligned or null
  pointer dereference; except the resume checks of `async` bodies, which only a broken executor
  triggers. A check whose condition the MIR folds to its expected value (`a / 2`, `[0u8; 4][2]`)
  cannot fail. A function of the standard library that the walk does not enter has the checks of
  its own body (`<[T]>::swap`), not those of the functions that it calls.

The card of a generic function with conditions says after its name whether it is allocation-free
under them, and lists each condition, with `(cold paths only)` for a cold one, and its witness
after the effects:

```text
demo::count_items::<I>

Allocation-free if `<<I as std::iter::IntoIterator>::IntoIter as std::iter::Iterator>::count` and `<I as std::iter::IntoIterator>::into_iter` are.

Effects:
    Heap allocation:   None
    ...

Conditions:
    <<I as std::iter::IntoIterator>::IntoIter as std::iter::Iterator>::count
        count_items::<I>()  at src/lib.rs:6:5
          └─ <<I as std::iter::IntoIterator>::IntoIter as std::iter::Iterator>::count()
    <I as std::iter::IntoIterator>::into_iter
        count_items::<I>()  at src/lib.rs:6:5
          └─ <I as std::iter::IntoIterator>::into_iter()
```

The card of a function that allocates from a foreign allocator shows the shortest path to the
call, as the allocation witness does, its last frame the allocator:

```text
Foreign allocation witness:
    object()  at app/src/lib.rs:3:5
      └─ pyobj::new_object::<pyobj::Tuple>()  at pyobj/src/lib.rs:19:5
           └─ <pyobj::Tuple as pyobj::Alloc>::alloc()  at pyobj/src/lib.rs:14:18
                └─ pyobj::PyTuple_New()  at pyobj/src/lib.rs:2:5
                     └─ Python (foreign allocator)
```

`inspect --json` prints the report entries of the matching functions, each as `{crate, package,
target_kind, is_bin, function}`.

### JSON report

`check --format json -o <file>` writes `{"schema_version", "crates": [...]}` (`schema_version` 3
since HeapGuard 0.3, which lists the `conditions` of generic functions; 2 since HeapGuard 0.2),
one report per crate with its `functions`, its `instances` of the generic functions of other
workspace crates, its `diagnostics`, the matches of the rules of the run (`rule_matches`), and the
impls that break a trait contract (`contract_violations`). The
fields, with jq recipes, are listed in
[`skills/heapguard/references/report-json.md`](../skills/heapguard/references/report-json.md).

### Summary

`summary` (and `check --format summary`) prints a row per crate and the totals: the local
functions (`Funcs`), the allocation-free ones (`Free`), the generic ones that are allocation-free
under their conditions (`FreeIf`), and the allocation diagnostics in the function itself
(`Direct`), under a condition such as `capacity exhausted` (`Cond`) and in callees (`Trans`), and
the `heap_unknown_effect` diagnostics (`Unknown`). With `--ignore-cold` (or `ignore_cold` in
`heapguard.toml`), `Free` and `FreeIf` judge the hot paths.

### Hotspots

`hotspots` ranks the functions by their allocation diagnostics, with the `Direct`, `Cond` and
`Trans` columns of the summary and the most call edges to an allocation (`Depth`). A function with
more diagnostics ranks first; a tie goes to the one with more allocations in itself
(`direct + cond`), then by crate and function name. `--format json` writes the rows as an array of
`{crate_name, package, target_kind, is_bin, function, sites, direct, cond, trans, max_call_edges}`,
where `sites` is `direct + cond + trans`.

### Diff

`diff before.json after.json` compares two reports per crate and lists the functions that became
allocating (also those that were allocation-free under their conditions), gained an unknown
effect, gained conditions or gained allocation sites (`regressions`), and those that became
allocation-free, lost their unknown effects (became complete), lost conditions or lost sites
(`improvements`). Conditions compare by their text, and the table lists the gained ones with `+`
and the lost ones with `-`. A function appears once, with the first kind of
[`diff --format json`](../skills/heapguard/references/report-json.md#diff---format-json) that
applies: a regression wins over an improvement. `--format json` writes them, each with what both
reports say of it (allocation-free, allocation-free under its conditions, allocating or
incomplete) and the witness of its change;
`--fail-on-regression` exits with 1 when there is a regression. A crate pairs with the crate of the
same package, name and kind. It pairs the functions of two paired crates by their `key`, which
depends only on the code: a function keeps its key under another version of HeapGuard and another
`-C metadata`. Produce both reports with one version of HeapGuard all the same, or the diff mixes
changes of the analysis into changes of the code. The functions that have no partner, such as a
renamed, removed or added function or those of a crate that only one report holds, are counted in
`unpaired_before` and `unpaired_after` of the crate and of the totals, and the table shows them
under the crate as `unpaired functions` when there are any: their changes are not listed.

`diff` reads reports of schema 3 and of schema 2 (HeapGuard 0.2). A report of schema 2 lists no
conditions: it holds the calls through type parameters as unknowns, and marks a generic function
whose only unknowns they are with `"incomplete_reason": "type_parameter"`. Against it, a function
that it records complete had no condition, so each condition that the function has now is new
(`new conditions`); the conditions of a function that it records incomplete do not compare, and
neither do the completeness and the allocation freedom of a `type_parameter` function, so the diff
of an upgrade does not list every generic function. A report of schema 1 (HeapGuard 0.1) fails
the diff: write the baseline again with this version.

### SARIF

`check --format sarif -o <file>` writes SARIF 2.1.0 for code-scanning tools.

### Doctor

`doctor` resolves the toolchain, the lint library and the Dylint driver as an analysis does,
reports each part, a failed one with its error, and exits with 1 when one does not resolve. In the
JSON report, `toolchain.source` tells where the toolchain comes from: `env` (`HEAPGUARD_TOOLCHAIN`),
`lint_library` (the lint library installed beside `cargo-heapguard`) or `default` (`nightly`);
`toolchain.name` is the full name when `rustup` resolves it, else the requested one. A part that
does not resolve has a null `path` (`rustc` for the toolchain) and its `error`.
`doctor --target <TRIPLE>` also reports the standard library of that target (`target.std`, the
directory where `rustup target add` installs it) and fails, with the command that installs it,
when the toolchain does not have it.

When the parts resolve, `doctor` compiles a generated crate with the lint in its self-check mode
and reports each check (`self_check.checks`: its `name`, the number of items it `checked` and its
`problems`), for the target of `--target` when its standard library is installed, else for the
host. The checks verify the rules of HeapGuard that depend on the toolchain: `std spelling`, the
items of `core` and `alloc` that `std` re-exports at the same path. A problem, or a self-check that
does not run (`self_check.error`), fails `doctor`: the build of HeapGuard does not match its
toolchain.

```json
{
  "ok": true,
  "version": "0.3.0 (15b2c85282c3 2026-12-19)",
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
  },
  "self_check": {
    "checks": [{ "name": "std spelling", "checked": 8623, "problems": [] }],
    "error": null
  }
}
```

## The analysis

HeapGuard analyzes `rustc` MIR over the call graph of concrete monomorphized instances, and
summarizes each function bottom-up over the strongly connected components of that graph.

- **Monomorphization-aware interprocedural analysis**: `fn duplicate<T: Clone>(x: &T) -> T` is
  proven allocation-free for `duplicate::<u64>` and `duplicate::<Arc<u64>>`, while
  `duplicate::<String>` and `duplicate::<Box<u64>>` are flagged with full monomorphized witnesses.
  The generic body itself (`duplicate::<T>`) is allocation-free if `<T as Clone>::clone` is: that
  call is its [condition](#conditions-of-generic-functions), unless the privacy of the trait or
  `--closed-world` resolves it.
- **Zero-sized types and empty collections**: `Box::new(())`, `Vec::new()`,
  `Vec::with_capacity(0)`, `HashMap::default()` and `Arc::clone(&a)` are proven allocation-free,
  and so is the drop of a buffer that never allocated (a `Vec::new()` without a push).
- **Abstract interpretation of conditional allocations**:
  - Tracks constant integers, `Vec` / `String` / `VecDeque` length and capacity intervals,
    relational `len < capacity` invariants, counted `for _ in start..end` / `start..=end` loops,
    string-literal byte lengths in `String::push_str`, and `Cow::Borrowed`/`Owned` discriminants.
  - Proves `let mut v = Vec::with_capacity(128); for i in 0..128 { v.push(i); }` allocation-free
    while flagging a subsequent `v.push(128)` as `Conditional allocation · capacity exhausted
    (128/128)`.
  - Tracks capacities that come from runtime values: after `Vec::with_capacity(n)` (or
    `reserve(n)`, `reserve_exact(n)`, also on a `&mut Vec`), at most one push for each item of a
    loop over `0..n` is proven allocation-free; so is a loop over `xs` (also through `iter`,
    `enumerate`, `filter`, `map`, `take`, ...) after `with_capacity(xs.len())` or
    `reserve(xs.len())`, and `extend_from_slice(xs)` after `reserve(xs.len())`. A second push for
    an item, a push after the loop, or a loop over `0..n + 1` stays `capacity exhausted`.
  - Proves `let mut s = String::with_capacity(16); s.push_str("hello"); s.push_str(" world");`
    allocation-free while flagging `s.push_str("overflow!")` as `Conditional allocation · capacity
    exhausted (20 > 16)`.
- **Local devirtualization and function pointers whose value the analysis sees**: resolves
  `let f: fn() = helper; f();` and local `&Concrete as &dyn Trait` coercions before falling back to
  `heap_unknown_effect`. A function pointer that a local or an argument holds resolves to the
  functions that it was made of at each call site, as a closure does (the walk specializes a
  function for the function pointers and `dyn` types of each call, up to `--max-specializations`
  of them, 64 by default; `max_specializations` in `heapguard.toml`: a call past it walks the
  function without them), also through the generic
  functions that take it by value or by `&mut` (`let pred: fn(&&u32) -> bool = is_even;
  v.iter().filter(pred).count()` calls `is_even`; `Filter::next` passes `&mut self.predicate` to
  `find`). A constant that a generic function promotes holds the functions of its value under the
  function's own declaration too, when that value does not depend on the type parameters: the
  `&KEY` of `KEY.with(f)` in `fn with_data<F>(f: F)` reaches the accessor that `thread_local!`
  puts in the key. A call that may write another function behind a `&mut` forgets what it held: a function
  that is not generic in the pointer's type, or a generic one that gets another value of that type
  parameter (another argument, a bound other than the `Fn*` traits, auto traits, `Sized`, `Copy` and
  `Clone`, a `'static` bound, which allows a `dyn Any` downcast) or returns a value that may hold
  one. This trusts that a safe generic function writes a value of its type parameter only from one
  that it gets, as Rust's type system makes it unless the function casts the pointer to another type
  in `unsafe` code or a crate enables the unstable `specialization` feature. A field that only its
  crate can write (a private struct or a private field) holds the functions that the crate writes
  into it, in its functions, `static`s, `const`s and promoted constants (the
  `&Vtable { poll: poll::<T, S>, .. }` that a generic function returns as a `&'static Vtable`); a
  `#[derive(Clone)]` copies them. Such a field is one declared as a function pointer or an
  `Option` of one, and a mutable borrow of it (`mem::replace(&mut self.cb, f)`) makes it unknown;
  a field of a type parameter (`f: P`) resolves through the value that holds it. `--mode deep`
  reads the fields of a dependency from the writes of that crate, as `--mode cached` does in its
  analysis. A method of a type parameter made a function pointer (`T::Token::peek` passed to a
  function that calls it) resolves where the generic function that makes it, or a function that
  it passes it to, calls it: as a call of the method there, a condition of the generic function
  that each instance settles (unless the trait is closed, see below). Stored into a field that
  other functions read (`<T as Job>::execute` in a `JobRef`), it holds the method of each impl of
  the trait when Rust privacy closes the trait. A generic function that such a pointer reaches
  under its own declaration gives its conditions as `generic target of an indirect call`.
- **Formatting**: an argument of `format_args!` (`write!`, `format!`, `println!`, ...), and a
  value that `#[derive(Debug)]` or a debug builder (`debug_struct`, `debug_list`, ...) formats
  as a `&dyn Debug`, runs the formatting trait implementation of its type: `write!(f, "{}", x)`
  has the effects of `<X as Display>::fmt`, a derived `Debug` those of the `Debug` of each field,
  and a `&dyn Display` argument is `heap_unknown_effect`. The writes of a `Formatter` count where
  it is built over its writer: `x.to_string()` grows the `String` that it returns, and a
  `Display::fmt` that only writes text and numbers to its `Formatter` stays allocation-free, also
  in a dependency built with `opt-level = 3`.
  `write!` into a writer (`fmt::write`, which `fmt::Write::write_fmt` and `io::Write::write_fmt`
  call) has the effects of the `write_str` and `write_char` of the writer's type: a writer that
  counts bytes or writes to a `File` or a socket stays allocation-free, one that grows a `Vec`
  (also an `io::Write` into a `Vec<u8>`) allocates, a `&mut dyn fmt::Write` is
  `heap_unknown_effect`, and the methods of a writer of a type parameter are conditions of the
  generic function. The `Display` and `Debug` of `io::Error` are
  `heap_unknown_effect`: they format a custom error through `dyn Error`, and an OS error through
  `std`.
- **Function-pointer tables in immutable statics**: a call through a function pointer read from a
  `static` or `const` table (arrays, slices, structs, `Option<fn>`, also of another crate and
  through the references, structs and closures that carry the table into other functions) resolves
  to the functions of its evaluated initializer. A `static mut`, a `static` with interior
  mutability, or a local table that a mutable borrow may rewrite stays `heap_unknown_effect`, and
  so does a table of more than `--max-fn-targets` functions (64 by default; `max_fn_targets` in
  `heapguard.toml`).
- **Functions of C libraries**: a call of a foreign function is `heap_unknown_effect`
  (`FFI boundary`), except the functions of the C libraries that HeapGuard describes as data:
  files of the repository (`crates/heapguard-models/data/c-libraries/<library>.toml`), each entry
  reviewed against the source of its library, not analyzed. An entry names the symbols of its
  functions, the source that it was checked against (the file and the function) and one effect:
  - `heap-free`: no heap. The SIMD kernels of `blake3`; the reads of the stack pointer and of the
    stack direction of `psm` (`rust_psm_stack_pointer`, which `stacker` calls); the functions of
    zstd that compute, read a frame or set a parameter (`ZSTD_compressBound`, `ZSTD_isError`,
    `ZSTD_getFrameContentSize`, `ZSTD_CCtx_setParameter`); the functions of Python's C API that
    read (`Py_IncRef`, `PyType_IsSubtype`, `PyErr_Fetch`) or release the lock of the interpreter
    (`PyEval_SaveThread`); getters of OpenSSL (`OPENSSL_sk_num`, `BN_cmp`); and, on Linux with
    glibc or musl, functions of the C library, chosen by what they do in glibc and musl: the
    wrappers of system calls (`syscall`, `read`, `write`, `close`, `socket`, `accept4`,
    `recvmsg`, `getsockopt`, `setsockopt`, `epoll_ctl`, `epoll_wait`, `prctl`, `fcntl`, `ioctl`,
    `isatty`, `sigaction`, `clock_gettime`, `getpid`, `stat`, `kill`, ...), the functions that
    map, unmap or advise pages (`mmap`, `munmap`, `madvise`, `mprotect`, `mremap`, `mlock`, ...:
    memory of the operating system, not of the heap), and the functions that compute on the
    caller's memory or read the state of the thread (`pthread_self`, `__errno_location`,
    `sigemptyset`, `memchr`, `strlen`, ...). A signal that `raise` or `kill` sends runs its
    handler outside the analysis, as a signal at any other point does. AWS-LC's AES and ChaCha20
    primitives, `CRYPTO_memcmp`, `OPENSSL_cleanse` and getters (`EC_GROUP_get_curve_name`,
    `EVP_PKEY_up_ref`), which `aws-lc-sys` links by symbols with a prefix of its version
    (`aws_lc_0_48_0_AES_ecb_encrypt`): an entry matches it at any version.
  - `allocates`: may allocate from the heap, through `malloc` of the C library or the allocator
    that the caller gave the library (`ZSTD_customMem`, `CRYPTO_set_mem_functions`), and may free
    what it allocated before: a conditional allocation whose witness ends in `malloc()`
    (`ZSTD_createCCtx`, `ZSTD_decompressStream`, `ZSTD_compress`, `BN_new`). The heap of a C
    library is the heap that HeapGuard reports on: `malloc` is the allocator of Rust's `System`,
    and `libc::malloc` is an allocator terminal too.
  - `frees`: may free to the heap (`ZSTD_freeCCtx`, `ZSTD_CCtx_reset`, `CRYPTO_free`, AWS-LC's
    `OPENSSL_free`): a deallocation, whose witness ends in `free()`.
  - `foreign-allocator`: allocates from an allocator that manages memory of its own and is not the
    heap, Python's (`PyObject_Malloc`, `PyMem_Malloc`): `PyTuple_New`, `PyDict_New`,
    `PyLong_FromLong`, `PyBytes_FromStringAndSize`, `PyList_Append`, and the functions that
    allocate only the built-in exception of a bad argument (`PyTuple_Size`, `PyTuple_GetItem`,
    `PyBytes_AsString`). Such a call is complete, allocates nothing from the heap, and carries the
    `FOREIGN_ALLOC` extended effect. An allocation-free assertion passes on it; with
    `--deny-foreign-alloc` it fails, and its failure shows the path to the call, whose last frame
    is `Python (foreign allocator)`. These entries hold from CPython 3.12: before, the allocation
    of an object that the garbage collector tracks (a tuple, a dict, an exception) may collect
    cycles at once and run the finalizers of unreachable objects, among them the `Drop` of a class
    of `pyo3`, while from 3.12 it only schedules the collection. So they apply only where the crate
    that declares the function also declares `PyErr_GetRaisedException`, which `pyo3-ffi` declares
    only for Python 3.12 and later (`cfg(Py_3_12)`, which an `abi3` build for an older version does
    not set); elsewhere the call stays unknown.

  An entry may require that the crate that declares the function also declare another symbol
  (`requires-declared`): one that the library added in the version from which the effect holds,
  so the binding crate tells the version that it targets, also where the analyzed crate is
  another one (a `pyo3` function in `--mode deep`).

  A function matches by the symbol that its declaration links to, its `#[link_name]` or else its
  name, whichever crate declares it and with any ABI but Rust's: `libc`, or `errno`, which declares
  `__errno_location` as `errno_location`, or a crate's own `extern "C"` block. A link name that
  starts with `\u{1}` is the symbol of the linker as it is, as `bindgen` writes it for AWS-LC; on
  Apple and 32-bit Windows it has the leading `_` of the C symbols of the target. A symbol of a
  version of glibc (`cfgetispeed@GLIBC_2.2.5`, as `libc` links it) matches as the function. A
  declaration that links a known name to another symbol (`#[link_name = "my_read"] fn read`), or
  that has the Rust ABI (`extern "Rust"`), stays unknown, and so does a `libc` function on a 32-bit
  target where `libc` links it to its symbol for a 64-bit `time_t` (`__fstat64_time64` of glibc
  with `_TIME_BITS=64`, `__fstat_time64` of musl 1.2). The functions of the C library hold on
  Linux with glibc or musl; on other targets (Windows, macOS, the BSDs) every C library function
  stays unknown. The other libraries hold on every target. Python's functions were reviewed in
  CPython 3.9 to 3.14, whose symbols `pyo3-ffi` links. GraalPy and PyPy 3.12 and later export the
  same names and were not reviewed: their calls match CPython's entries. `pyo3-ffi` links an older
  PyPy by other symbols (`PyPyTuple_New`), which stay unknown. Every function
  without an entry stays unknown, among them those that may allocate or run code that the data
  does not see: in the C library `sysconf` (in glibc, `_SC_TZNAME_MAX` may load the time zone),
  `dlsym`, `localtime_r`, `strerror_r`, `getcwd`, `getaddrinfo`, `strdup`, `opendir`, `closedir`,
  `fopen`, `setenv`, `qsort`, `pthread_create`, the `printf` family and the name service
  (`getpwnam_r`); in zstd the compression of a context whose parameters the caller set
  (`ZSTD_compressStream2`, `ZSTD_endStream`: it calls the sequence producer that the caller may
  register); in Python's C API `Py_DecRef` (the deallocator of the type, which a class of `pyo3`
  implements in Rust), `PyGILState_Ensure`, `PyGILState_Release`, `PyEval_RestoreThread` and the
  calls of Python code (`PyObject_Call`, `PyObject_GetAttr`, `PyLong_AsLong`); and in AWS-LC every
  function with an error path, which allocates the error state of the thread, or a call through a
  table of methods (`EVP_PKEY_bits`, `RAND_bytes`, `HKDF_expand`). These calls keep the `FFI`
  extended effect. Trust a call whose arguments rule out the heap with
  `--assume-alloc-free` (`'sysconf@src/pool.rs:42'` for a `sysconf(_SC_PAGESIZE)`).
  `cargo heapguard doctor` checks the data on its toolchain: no spec of HeapGuard contradicts it,
  and the data of a library whose crate the toolchain loads (`libc`) matches a declaration of that
  crate.
- **Cross-crate summary caching**: per-crate summaries, keyed by the identity of each function in
  the compiler during the run (the hash of its definition path, and of its arguments for an
  instance; the same across `pub use` re-exports), let `--mode cached` resolve calls into other
  crates without `-Zalways-encode-mir`: into the workspace crates, whose caches each run rewrites,
  and into the dependencies, each of which writes its summaries beside its build artifacts when
  Cargo builds it, so later runs read them while Cargo keeps that build. The summary of a crate
  stands only for its own functions, not for those of another crate of the same name. A generic
  function has the summary of its body, with its conditions, which a crate that calls an instance
  instantiates with the arguments of the instance, and the summaries of the instances that its own
  crate analyzed. A function whose arguments hold function pointers by their type
  (`f: fn(u32) -> bool`, a `&Rule` with a `fn` field) has the calls through them as conditions of
  its summary, which a crate that calls it settles with the functions that it passes, also through
  the functions that pass the argument on; a call that passes functions that it does not know
  leaves them `unresolved function pointer`, as the report of the function itself does. A value
  of a type parameter carries them too: the conditions that get it record that value, and the
  value that such a condition returns (`append_all<I: IntoIterator>(iter: I)` calls
  `<I as IntoIterator>::into_iter(iter)`, then the `next` of the iterator that it returns), so the
  caller that passes a `Filter` of a function pointer settles `next` with that pointer. A value
  that a condition gets behind a borrow stays unknown for every condition of the function when
  the instance that settles it may write another function behind it, unless it is the receiver
  of a standard accessor (`Iterator::next`) or a safe generic function keeps it. A shared
  `'static` reference to memory that holds a function pointer (`key: &'static LocalKey<T>`) is
  settled with the functions of the static or constant that the caller passes. The
  summaries of a crate hold each condition once, and the witness of a condition to its first two
  frames. Summaries hold nothing that a later build of HeapGuard reads: Cargo
  builds a dependency again for a new build of HeapGuard, another toolchain, and other options
  that change a summary (`--max-recursion`, `--max-fn-targets`, `--max-conditions`,
  `--max-specializations`, `--include-unwind`, `--custom-allocator`, `--assume-alloc-free`,
  `--contract`). A rule of the user that matches in the analysis of a dependency counts once in
  `rule_matches` of each workspace crate that reads its summaries, directly or through those of
  another dependency, and an impl of a dependency that breaks a contract is in
  `contract_violations` of each such crate. A summary names the contracts that it rests on by
  their key and effect, so a crate that reads it under other contracts (a summary cache of
  another run) still names them right.
- **Crates that share a name**: two versions of one crate (`syn` 1 and 2) name their items by
  their crate and the end of the path of its root file that tells the crates apart
  (`foo@foo1::make` for `foo1/src/lib.rs`), so a name does not change with the build of
  HeapGuard, the `-C metadata` of the crate or the directory of the checkout. The standard
  library's own copy of a crate of crates.io (`hashbrown`, `libc`, `gimli`) names its items
  `hashbrown@std::…`, and the crate of crates.io keeps its name, so its keys do not change with
  its version. A dependency named like an item at the root of the analyzed crate (`mod dep`
  beside the crate `dep`) names its items with a leading `::` (`::dep::make`,
  `<::dep::Thing as Size>::size`), and a crate that `extern crate other as name;` renames at the
  root by its own name. Each function keeps its own effects, and the items of the analyzed crate
  keep their paths (`dep::make` of `mod dep`). Two workspace members whose libraries or binaries
  have one name (`[lib] name = "shared"`), and the library, binaries, examples, tests and benches
  of a package that share its name, each keep their own report and summary cache. The tables name
  such a crate with its package or its kind (`shared (a1)`, `p (bin)`, `p (lib test)`), a gate
  that names a function after the crate name (`shared::first`) checks it in each crate of that
  name, and `--closed-world` closes a call over the impls of each.
- **Diagnostics at the source**: macro calls like `format!()` and `vec![]` give one diagnostic at
  the macro invocation for each function that they expand into (a derive that writes two methods
  from one field gives each its own), and `#[derive(...)]` implementations are left out unless
  `--include-derives` asks for them. Panic and unwind cleanup paths are left out unless
  `--include-unwind` asks for them.

### Limitations

HeapGuard reports allocation effects of the source and MIR, not the allocator calls of the
optimized machine code. LLVM may remove a heap allocation, and foreign code or a dependency whose
MIR is not available can have effects that MIR does not show; HeapGuard marks those conservatively
as `heap_unknown_effect`. The functions of the standard library without MIR that HeapGuard has
reviewed have models instead; the model of `thread::spawn` does not see what the hooks of the
unstable `thread::add_spawn_hook` run (libtest registers one).

## How `cargo heapguard` runs

### Modes

| Mode | Sees |
| --- | --- |
| `fast` | The MIR of each crate, the MIR that its dependencies happen to export, and the models of the standard library, in one pass |
| `cached` (default) | Every crate in dependency order, each with the summaries of the crates it calls: each dependency when Cargo builds it, the workspace crates in each run |
| `deep` | The workspace crates in dependency order, each with the summaries of the workspace crates it calls, after a rebuild with `-Zalways-encode-mir`, so the MIR of every dependency |

Every mode reads the MIR of the crates outside the standard library without MIR inlining: the
Dylint driver compiles the crates that it analyzes at `-Zmir-opt-level=0`, as Clippy does, and
`fast` and `deep` build the dependencies whose MIR they read with `-Zinline-mir=no`, so the
`opt-level` of a profile erases no call that a model describes (`LazyLock::force` in a dependency
built with `opt-level = 3`). The standard library ships its MIR optimized.

Each mode checks the selected packages in one `cargo check`, with the features that Cargo unifies
across them, so the analysis sees the code that `cargo check` of those packages builds. Cargo
checks a crate after the crates that it depends on, so `cached` and `deep` find their summaries;
`--closed-world` checks the affected packages again in its rounds. In `cached` mode the driver
compiles the dependencies too: each writes the summaries of its functions and emits no
diagnostics. The first run analyzes every dependency once (build scripts, procedural macros and a
standard library that `-Zbuild-std` compiles excepted); later runs analyze the workspace crates
and the dependencies that Cargo builds again.

`--target <TRIPLE>` (or `target` in `heapguard.toml`) passes the target to each `cargo check`: the
analysis sees the `cfg` code of that target (`cfg(target_os = "windows")`,
`cfg(target_arch = "wasm32")`) and the target's standard library, which must be installed for the
pinned toolchain (`rustup target add --toolchain nightly-2026-12-07 <TRIPLE>`; a run without it
fails and names that command). A target specification file (`<name>.json`) needs no installed
standard library: Cargo builds it with `-Zbuild-std` from your configuration. Cargo builds the
procedural macros and build scripts for the host and applies `RUSTFLAGS` to the target's crates
only, so in `deep` mode the dependencies of a workspace procedural macro keep only the MIR that
they export.

### Files

`cargo heapguard` builds in `<cargo target dir>/heapguard` (`--target-dir` moves it):

| Path | Content |
| --- | --- |
| `reports/<package>.<crate>.<kind>.report.json` | The report of each crate of the last run; each run deletes the directory first |
| `cache/<package>.<crate>.<kind>.<id>.cache.json` | The summary cache of each compilation of a crate |
| `run_config.json` | The options of the last run, which the lint reads |
| `workspace_cha.json` | The index of trait implementations of `--closed-world` |
| `<TRIPLE>/` | The `reports/`, `cache/`, `run_config.json` and `workspace_cha.json` of the last run with `--target <TRIPLE>` |
| `std/`, `cached/`, `deep/` | The build directories of `fast`, `cached` and `deep`; Cargo builds for a `--target` (or a `build.target` of its configuration) in `<TRIPLE>/` of each |
| `cached/**/lib<crate>-<hash>.heapguard.json` | The summaries of each dependency, beside the metadata of its build (`lib<crate>-<hash>.rmeta`), which a rebuild replaces |

`<package>` is the package of the crate, `<crate>` its crate name, and `<kind>` the kind of its
target: `lib`, `bin`, `example`, `test` (an integration test), `bench`, or `lib_test`, `bin_test`,
`example_test` for the unit tests that `--tests` checks, so no two targets of a run share a file.
`<id>` is the stable crate id of the compilation in hexadecimal: Cargo compiles a member twice
when a procedural macro or a build script uses it as well as the code that runs, and each crate
reads the cache of the compilation that it links to.

Two runs in one target directory at a time overwrite each other's reports. A run fails when a
selected package wrote no report, so a gate never passes without data.

### Toolchain, lint library and driver

The lint links to the `rustc_driver` of the nightly pinned in
[`rust-toolchain.toml`](../rust-toolchain.toml) and loads into no other. `cargo heapguard` runs the
toolchain of the lint library installed beside it (`heapguard_lint@<toolchain>`; override with
`HEAPGUARD_TOOLCHAIN`) with that toolchain's own `cargo` and `rustc`, whatever a version manager
such as mise sets in `RUSTUP_TOOLCHAIN`, and without a configured `rustc-wrapper` or
`rustc-workspace-wrapper` (sccache would replay cached outputs instead of running the lint).

So a crate that builds with stable Rust can fail to build under `cargo heapguard`, in two ways that
the error explains after cargo's own errors, which it shows unchanged:

- A dependency enables an unstable feature that the pinned nightly does not have (`error[E0635]`,
  unknown feature, or `error[E0554]`), as releases of `proc-macro2` before 1.0.60 enable
  `proc_macro_span_shrink` on every nightly. The error names the dependency and the
  `cargo update -p <crate>@<version>` that moves it to a newer release, once no version requirement
  pins it with `=`.
- A crate's `rust-version` is newer than the pinned nightly. The error names the crate, the rustc
  that it requires and the pinned toolchain, and for a dependency the
  `cargo update -p <crate>@<version> --precise <version>` that selects an older release.

Any other failed build, such as an error in a workspace member, ends with the plain error that
`cargo check` failed.

It takes the lint library from `HEAPGUARD_LINT_LIB`, else from beside the executable or the
`release` and `debug` directories next to it; the driver from beside the executable or those
directories, else from `$DYLINT_HOME/drivers/<toolchain>/`, else from
`~/.dylint_drivers/<toolchain>/`. `--lint-lib` and `--driver` name them explicitly.

The install scripts install the pinned nightly with `rustc-dev` and `llvm-tools-preview`, install
`dylint-link` when it is missing, and install `cargo-heapguard` and the lint library into
`~/.cargo/bin` and the driver into `~/.dylint_drivers/<toolchain>/dylint-driver`, where
`<toolchain>` is the full name, such as `nightly-2026-12-07-x86_64-pc-windows-msvc`. The nightly
has the standard library of the host only: `rustup target add --toolchain nightly-2026-12-07
<TRIPLE>` adds that of another target for `--target`.

### Configuration

`heapguard.toml` (beside `--manifest-path`, else in the current directory, or `--config <file>`)
sets the options of every command; unknown keys are errors. Its keys: `mode`, `closed_world`,
`open_traits`, `profile`, `target`, `features`, `all_features`, `no_default_features`,
`include_derives`, `include_unwind`, `max_recursion`, `max_fn_targets`, `max_conditions`,
`max_specializations`, `custom_allocators`, `assume_alloc_free`, `contracts` (a table),
`assert_alloc_free`, `assert_alloc_free_prefix`, `deny_alloc`, `deny_foreign_alloc`,
`no_unknown`, `ignore_cold`. Command-line options add to its lists.

When the lint runs through `cargo dylint` rather than `cargo heapguard`, it reads `[heapguard_lint]`
of `dylint.toml`:

```toml
[heapguard_lint]
max_recursion = 32
max_fn_targets = 64
max_conditions = 512
max_specializations = 64
include_unwind_paths = false
include_drops = true
skip_derive_macros = true
custom_allocators = ["my_arena::alloc"]
report_path = "target/heapguard-report.json"
cache_out_path = "target/heapguard-cache.json"
summary_cache_paths = []
```
