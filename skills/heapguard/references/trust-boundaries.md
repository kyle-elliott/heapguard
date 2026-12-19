# What a heapguard result guarantees

## The claim

`allocation_free: true` means: on every path of the function's MIR, including cold paths, no call
reaches an allocation or a reallocation, and every call was resolved. A deallocation (the drop of
an owned heap value) does not count. `hot_allocation_free` makes the same claim for the paths that
do not lead to a panic or an `Err` return.

The claim is about MIR, before LLVM optimizes:

- An allocation that heapguard reports may be optimized away, or may not happen at run time for
  the inputs you measure (`capacity exhausted` reports amortized growth, which a warm buffer
  avoids). A runtime count of 0 does not refute a finding on another input.
- A runtime allocation that heapguard does not report is a defect of heapguard or of an assumption
  below. Treat it as one.

## Unknown effects

`heap_unknown_effect` and `effects.incomplete: true` mean heapguard could not see what a call does:
a `dyn` call, a trait method of a type parameter in a generic body, the drop of a value whose
destructor depends on a type parameter of a generic body (`drop(x)` or the end of the scope of an
`x: T`, an `Option<T>`, the elements of a `Vec<T>`, `ptr::drop_in_place::<[T]>`; condition
`drop of a type parameter`; none when the bounds make `T: Copy`), a function pointer that no
immutable static table holds (or a table of more than `--max-fn-targets` functions), foreign code,
a function of a dependency without MIR in `--mode fast` or, in `--mode cached`, a generic function
of a dependency through its type parameters (use `--mode deep`), or a call past `--max-recursion`
(only a polymorphic recursion, `f::<T>` calling `f::<Vec<T>>`, reaches it: the walk follows every
other call chain to its end; a local instance that only such calls reach has an unknown entry of
its own: `polymorphic recursion limit reached`). An unknown effect is neither allocation-free nor
allocating. Gates fail on it. `--no-unknown` hides unknown diagnostics from the report and from
`--deny-alloc`; it removes no unknown from a function.

Foreign code is an unknown (`FFI boundary`), except the functions that heapguard knows to use no
heap: the SIMD kernels of `blake3`, the stack pointer read of `psm` (`stacker`), and on Linux
with glibc or musl the C library functions that wrap system calls (`syscall`, `read`, `getsockopt`,
`epoll_ctl`, `prctl`, `fcntl`, `ioctl`, `isatty`, ...), that map pages (`mmap`, `munmap`,
`madvise`: memory of the operating system, not of the heap) or that compute on memory
(`pthread_self`, `__errno_location`, `sigemptyset`, `memchr`). They match by the symbol that an
`extern "C"` declaration links to (its `#[link_name]`, else its name), in `libc` or in any other
crate (`errno`'s `errno_location`, linked to `__errno_location`). A C library function that may
allocate (`sysconf`, `dlsym`, `localtime_r`, `getaddrinfo`, `strdup`, `opendir`) stays unknown, and
so does every C library function on Windows, macOS and the BSDs.

A generic body whose only unknowns are calls through its type parameters has
`incomplete_reason: "type_parameter"`. An assertion on it holds when every instance that the run
analyzed holds and at least one exists, unless the body allocates or reallocates apart from those
calls (`effects.may`, or `hot_effects.may` under `--ignore-cold`): then it fails like any other
function. A crate outside the workspace may instantiate it with another type, whose `Drop` or trait
methods may allocate. This applies to nearly every generic body that takes a value of a type
parameter, since it drops the value; `unknown_witness` names any other unknown of the body that is
as hot before the drop.

A function pointer to a generic function whose type argument the pointer erases reaches the generic
body, not an instance, so a function that is not generic gets an unknown that no instance resolves
(`incomplete_reason: "unresolved"`). The drop of a `bytes::Bytes` is one: a `Bytes` made by
`Bytes::from_owner` drops its owner through `bytes::bytes::owned_drop::<T>` in its vtable, so every
function that drops a `Bytes` shows `drop(T) (drop of a type parameter)` below
`<bytes::Bytes as std::ops::Drop>::drop`. If no owner that the program passes to `from_owner`
allocates in its `Drop`, trust the call with `--assume-alloc-free bytes::bytes::owned_drop`; that
trusts the drop of every owner without checking it.

## Assumptions that the result trusts

- **`--assume-alloc-free` / `assume_alloc_free`** replaces the effects of the named callee with
  none, without checking: in every caller, and in `inspect` of the callee itself. A rule names the
  callee by the end of its canonical path, as witnesses print it (`Iterator::collect`,
  `std::fs::File::read`), in every crate of that name, such as each version of a dependency. A
  function or caller of the analyzed crate can be named with or without the name of the crate in
  front (`two::helper` or `helper`, `helper@two::run`). A rule that matches no function prints
  `heapguard: warning: ... matched no function in any analyzed crate`: fix it, as it trusts
  nothing. To audit an assumption, analyze again with a configuration without it
  (`--config <copy without the entry>`) and read the callee's source.
- **`--closed-world` / `closed_world`** resolves `dyn` calls of the traits that workspace members
  define through the workspace's implementations only. A crate outside the workspace that
  implements such a trait is not seen. `--open-trait` keeps a trait open. Traits of dependencies
  stay open.
- **Cold paths.** A cold effect runs only on the way to a panic or an `Err` return (`return
  Err(..)`, `?`, `map_err`/`ok_or_else` closures, `Poll::Ready(Err(..))`, panic messages), or in
  a `#[cold]` function outside the standard library. `--ignore-cold` drops cold effects from the
  report, `--deny-alloc` and the assertions. Check the `cold` flag of a finding you rely on: a
  path that is cold for heapguard may run on every call in your program.
- **What the analysis leaves out by default.** `#[derive]` implementations (`--include-derives`)
  and panic/unwind cleanup (`--include-unwind`).
- **The foreign functions that use no heap** (above) are a list, not analyzed: the C library
  functions are chosen by what they do in glibc and musl (a system call, a conversion on the
  stack, or a read of the caller's memory or of the state of the C library, with no allocation
  known). Their calls keep the `FFI` extended effect. The handler of a signal that `raise` or
  `kill` sends is outside the analysis.
- **Spawn hooks.** `thread::spawn` runs the hooks that the unstable `thread::add_spawn_hook`
  registers (libtest registers one); its model does not see what they run.

## What changes the answer

- The profile: `--profile release` drops `cfg(debug_assertions)` code, and the inlining of the
  profile (also `opt-level` of dependencies in `[profile.*.package."*"]`) changes which calls the
  MIR holds.
- The features of the run: test-only features in the dependency graph bring test-support code in.
- The mode: `fast` sees only the MIR that the dependencies export, `cached` their summaries (a
  generic function stays unknown through its type parameters), `deep` all of their MIR.
- The version of heapguard: `cargo heapguard --version` names the commit. A `diff` of reports of
  two versions mixes changes of the analysis into changes of the code; produce both with one
  version.
- An `async fn` item holds the effects of its body (the body runs when the future is polled), so an
  assertion on the item checks the body. Each instance of a generic `async fn` (`fetch::<u32>`)
  holds the effects of the body of that instance.

## Analyzer defects

Suspect heapguard when the source contradicts it: an allocation in the source (or in a runtime
count) that no finding reports, or a finding that the source cannot produce (an allocation from
`Vec::with_capacity(0)`).

1. Write the smallest crate that shows it, in a scratch directory outside the repository, with the
   `[profile]` settings and features of the repository (inlining changes results). Give the run its
   own `--target-dir` so it never touches the repository's reports.
2. Record the command, the output (`inspect --json` for the function), the expected result, and
   `cargo heapguard --version`.
3. File it on kyle-elliott/heapguard (`gh issue create -R kyle-elliott/heapguard`), then continue the user's task
   with the defect named in your report. Change heapguard only when the user asks.
