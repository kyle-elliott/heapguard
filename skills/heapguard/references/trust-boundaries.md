# What a heapguard result guarantees

## The claim

`allocation_free: true` means: on every path of the function's MIR, including cold paths, no call
reaches an allocation or a reallocation, every call was resolved, and the function has no
conditions. A deallocation (the drop of an owned heap value) does not count. `hot_allocation_free`
makes the same claim for the paths that do not lead to a panic or an `Err` return.

A generic function with `conditions` claims less: it is allocation-free if its conditions are, the
calls through its type parameters that each instance resolves (`<T as std::clone::Clone>::clone`,
`drop(T)`). Each instance has its own verdict.

The claim is about MIR, before LLVM optimizes:

- An allocation that heapguard reports may be optimized away, or may not happen at run time for
  the inputs you measure (`capacity exhausted` reports amortized growth, which a warm buffer
  avoids). A runtime count of 0 does not refute a finding on another input.
- A runtime allocation that heapguard does not report is a defect of heapguard or of an assumption
  below. Treat it as one.

## Unknown effects

`heap_unknown_effect` and `effects.incomplete: true` mean heapguard could not see what a call does:
a `dyn` call, a function pointer whose functions heapguard does not see (the vtable of a `Waker`
that a caller passes, or a table of more than `--max-fn-targets` functions; a local, an argument,
a constant table or a field that only its crate writes resolves), foreign code, a function of a
dependency without MIR in `--mode fast`, a call past `--max-recursion` (only a polymorphic
recursion, `f::<T>` calling
`f::<Vec<T>>`, reaches it: the walk follows every other call chain to its end; a local instance
that only such calls reach has an unknown entry of its own: `polymorphic recursion limit
reached`), or a condition that no instance decides: `generic target of an indirect call` (below),
`condition that the call cannot instantiate` (in `--mode cached`, a condition of a dependency's
summary whose type the instance cannot rebuild, such as one holding a `dyn` type; `--mode deep`
walks the instance) and `condition limit reached` (more than `--max-conditions`). An unknown
effect is neither allocation-free nor allocating. Gates fail on it. `--no-unknown` hides unknown
diagnostics from the report and from `--deny-alloc`; it removes no unknown from a function.

Foreign code is an unknown (`FFI boundary`), except the functions of C libraries that heapguard
describes as reviewed data (`crates/heapguard-models/data/c-libraries`). They match by the symbol
that a declaration links to (its `#[link_name]`, else its name), with any ABI but Rust's, in the
binding crate or in any other (`errno`'s `errno_location`, linked to `__errno_location`):

- No heap: the SIMD kernels of `blake3`, the stack pointer read of `psm` (`stacker`), the zstd
  functions that compute, read a frame or set a parameter (`ZSTD_compressBound`, `ZSTD_isError`,
  `ZSTD_CCtx_setParameter`), Python's C API that reads (`Py_IncRef`, `PyType_IsSubtype`,
  `PyErr_Fetch`, `PyEval_SaveThread`), OpenSSL getters (`OPENSSL_sk_num`, `BN_cmp`), AWS-LC's AES
  and ChaCha20 primitives and `CRYPTO_memcmp` (by its versioned symbols), and on Linux
  with glibc or musl the C library functions that wrap system calls (`syscall`, `read`,
  `getsockopt`, `epoll_ctl`, `prctl`, `fcntl`, `ioctl`, `isatty`, ...), that map pages (`mmap`,
  `munmap`, `madvise`: memory of the operating system, not of the heap) or that compute on memory
  (`pthread_self`, `__errno_location`, `sigemptyset`, `memchr`).
- The heap through `malloc` (a conditional allocation, witness ending in `malloc()`) or `free`:
  `ZSTD_createCCtx`, `ZSTD_decompressStream`, `ZSTD_freeCCtx`, `BN_new`, `CRYPTO_free`. C `malloc`
  is the heap heapguard reports on.
- Python's allocator (`PyTuple_New`, `PyLong_FromLong`, `PyList_Append`, `PyTuple_Size`): complete,
  no heap allocation, and the `FOREIGN_ALLOC` extended effect. Assertions pass on it unless
  `--deny-foreign-alloc`, whose failure shows the path to the allocator. Only for Python 3.12 and later, where `pyo3-ffi` declares
  `PyErr_GetRaisedException` (not an `abi3` build for an older version): before 3.12 such an
  allocation may run the garbage collector's finalizers, so the call stays unknown.

Everything else stays unknown: C library functions that may allocate (`sysconf`, `dlsym`,
`localtime_r`, `getaddrinfo`, `strdup`, `opendir`), every C library function on Windows, macOS and
the BSDs, zstd's streaming compression (`ZSTD_compressStream2`: a sequence producer callback),
`Py_DecRef` (the type's deallocator), `PyGILState_Release`, calls of Python code
(`PyObject_Call`, `PyLong_AsLong`), and AWS-LC functions with an error path or a method table
(`EVP_PKEY_bits`, `RAND_bytes`).

## Conditions of generic functions

The calls of a generic body through its type parameters (a trait method of `T`, of
`<I as IntoIterator>::IntoIter`, of an `F: Fn`, and the drop of a `T`, an `Option<T>` or the
elements of a `Vec<T>`; none when the bounds make `T: Copy`) are its `conditions`, not unknowns:
they make no diagnostic, and `--deny-alloc` passes a generic body that allocates nothing of its
own. An assertion on the generic function holds when it allocates nothing apart from its
conditions (`effects.may`, or `hot_effects.may` under `--ignore-cold`) and every monomorphic
instance that the run analyzed in the workspace is allocation-free; with no instance, it holds on
the conditions alone. A crate outside the workspace may instantiate it with another type, whose
`Drop` or trait methods may allocate: the conditions list what such a type must provide.

A function pointer to a generic function whose type argument the pointer erases reaches the generic
body, not an instance, so the caller gets its conditions as an unknown that no instance resolves
(`generic target of an indirect call`). The drop of a `bytes::Bytes` is one: a `Bytes` made by
`Bytes::from_owner` drops its owner through `bytes::bytes::owned_drop::<T>` in its vtable, so every
function that drops a `Bytes` shows that unknown below `<bytes::Bytes as std::ops::Drop>::drop`. If
no owner that the program passes to `from_owner` allocates in its `Drop`, trust the call with
`--assume-alloc-free bytes::bytes::owned_drop`; that trusts the drop of every owner without
checking it.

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
- **Trait contracts, `--contract <method>=<effect>` / `[contracts]`**, give a `dyn` call of a
  trait method (or of any method of a named trait) that nothing else resolves the stated effect:
  `alloc-free` (no allocation, no unknown) or `may-allocate` (a known allocation). The run checks
  every impl that it analyzes against the contract: those of the workspace fail `check`, those of
  the dependencies whose summaries it reads only warn (`--mode cached` checks every impl of each
  dependency; `--mode deep` only those that the walk reaches), and an impl that no crate of the
  run analyzes (one that the program gets from elsewhere) is trusted. A result that rests on a
  contract lists it (`contracts` of the function, `Assumes the trait contract ...` in its card,
  `(contract: alloc-free)` at the end of its witness): state it when you report the result. A
  call that the receiver's type, the trait's privacy or `--closed-world` resolves ignores the
  contract, and a condition of a generic function stays a condition until an instance makes it
  a `dyn` call (`emit::<dyn log::Log>`), which takes the contract.
- **Cold paths.** A cold effect runs only on the way to a panic, an abort or an `Err` return
  (`return Err(..)`, `?`, `map_err`/`ok_or_else` closures, `Poll::Ready(Err(..))`, panic
  messages, a failed allocation), or in a `#[cold]` function or behind a `core::hint::cold_path()`
  of the workspace. The `#[cold]` functions and hints of dependencies and of the standard library
  do not count: the growth of a `HashMap` behind hashbrown's `#[cold]` `reserve_rehash` is hot.
  `--ignore-cold` drops cold effects from the report, `--deny-alloc` and the assertions. Check the
  `cold` flag of a finding you rely on: a `#[cold]` function of the workspace is cold for
  heapguard even when it runs on every call in your program.
- **What the analysis leaves out by default.** `#[derive]` implementations (`--include-derives`)
  and panic/unwind cleanup (`--include-unwind`).
- **The functions of C libraries** (above) are reviewed data, not analyzed: each entry cites the
  file and function of the library's source it was checked against (glibc and musl, zstd,
  CPython 3.9 to 3.14, OpenSSL). GraalPy and PyPy 3.12 and later export Python's names and match
  the CPython entries without a review of their own; LibreSSL does the same for OpenSSL's. Their
  calls keep the `FFI` extended effect. The handler of a signal that
  `raise` or `kill` sends is outside the analysis.
- **Spawn hooks.** `thread::spawn` runs the hooks that the unstable `thread::add_spawn_hook`
  registers (libtest registers one); its model does not see what they run.
- **Function pointers behind `&mut`.** A function pointer keeps its functions across a call of a
  safe generic function that gets it behind a `&mut` of its type parameter (`Filter::next` passes
  `&mut self.predicate` to `find`) and has no other value of that parameter, no bound that makes
  one and no `'static` bound: Rust's type system lets such a function write only the values that
  it gets, unless it casts the pointer to another type in `unsafe` code or a crate enables the
  unstable `specialization` feature.

## What changes the answer

- The profile: `--profile release` drops `cfg(debug_assertions)` code. Its `opt-level` changes no
  call of the MIR outside the standard library: every mode reads that MIR without MIR inlining.
- The features of the run: test-only features in the dependency graph bring test-support code in.
- The mode: `fast` sees only the MIR that the dependencies export, `cached` their summaries (an
  instance of a generic function instantiates the conditions of its summary; a condition it cannot
  rebuild stays unknown; a call settles the calls through the function pointers of its arguments
  with the functions that it passes, also when a value of a type parameter carries them into the
  trait methods that the function calls, as the `Filter` that `quote`'s `append_all` iterates),
  `deep` all of their MIR.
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
   `[profile]` settings and features of the repository (both change results). Give the run its
   own `--target-dir` so it never touches the repository's reports.
2. Record the command, the output (`inspect --json` for the function), the expected result, and
   `cargo heapguard --version`.
3. File it on kyle-elliott/heapguard (`gh issue create -R kyle-elliott/heapguard`), then continue the user's task
   with the defect named in your report. Change heapguard only when the user asks.
