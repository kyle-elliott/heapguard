# Changelog

## 0.3.2 (2026-12-20)

This release cuts analysis overhead substantially through memoized type-holding checks, leaner
indirect-call MIR scans, and zero-copy static strings across the analysis and model crates, adds
polymorphic `Clone` shim support for function items and pointers along with missing stdlib and
`libc` models, and adds `--mode cached` coverage to the cross-platform install smoke tests.

- Handle compiler-generated polymorphic `Clone` shims for function items and function pointers as
  pure copies instead of opaque external calls.
- Model `std::thread::Thread::park` (`BLOCKING`), `std::thread::current::current_or_unnamed`,
  `std::sys::alloc::realloc_fallback`, `<Cow<str> as AddAssign<&str>>` / `AddAssign<Cow<str>>`,
  `Condvar`/`Command` `Debug`, `NulError` `Display`, and `libc::fchmod`.
- Exercise `--mode cached` alongside `--mode deep` in the cross-platform install smoke test on
  Linux, macOS, and Windows.
- Performance and allocation pass: memoize nested ADTs in `may_hold_fn_ptr` /
  `may_hold_const_provenance` with a zero-allocation primitive fast path and canonical
  environments for concrete types, skip `UseCounts` walks on bodies without reference/pointer call
  arguments and ignore non-local MIR visitors, skip pass 2 of `LocalIndirectFacts` when pass 1
  produces no known facts and skip `unsize_types` entries for scalars, use `Cow<'static, str>` for
  static symbolic sizes, custom predicates and proven-free reasons, avoid `FxHashMap` in dense
  `MiniCfg` graphs, and pre-size solver maps and witness frame vectors.

## 0.3.1 (2026-12-20)

Trait contracts settle `dyn` calls (#90), function-pointer propagation resolves function values
across locals, call arguments, constant vtables, `thread_local!` keys and sealed dependency traits
(#91), C library models move to reviewed data files with a `FOREIGN_ALLOC` effect (#92), and the
corpus regression check and release preparation live as `mise` tasks (#93). This release also fixes
`--ignore-cold` trusting dependency `#[cold]` hints (#99), duplicate keys for macro-generated impls
(#100), multi-static lazy initializers (#101), mutable function-pointer fields (#102), and missing
effects on models (#103).

- `--ignore-cold` no longer trusts the `#[cold]` functions and `core::hint::cold_path()` hints of
  the dependencies and of the standard library: they weigh branches for the optimizer, they mark
  no failure. Growing a `HashMap` or `HashSet` on `insert`, `entry` or `extend` (hashbrown's
  `#[cold]` `reserve_rehash`) is a hot allocation, as growing a `Vec` is, and so are the growth of
  a `SmallVec`, the lazy initializations and the lock slow paths that dependencies mark `#[cold]`:
  an `--ignore-cold` gate on them fails. Panics, aborts and `Err` returns stay cold in every crate,
  and the `#[cold]` functions and `cold_path()` hints of the workspace still mark cold paths; the
  note of a cold diagnostic says so (`or in a #[cold] function of the workspace`) (#99).
- Keys, witnesses and diagnostics print a constant argument or array length by its value
  (`<Uint<2> as Encode>::first`, `<[u8; 16] as SerializableState>::serialize`,
  `From<[u8; 16]>`) instead of the expression that the source writes, which in the impls that a
  macro generates for several values held the metavariables of the macro
  (`<Uint<{ nlimbs($bits) }> as Encode>::first`) and gave their methods one key; a constant of
  another crate printed its definition path (`Uint<crypto_bigint::::uint::U256::{constant#0}>`).
  A constant that depends on a generic parameter prints its expression as macros expand it
  (`{ N * 2 }`). The methods of impls of one trait whose headers print alike, such as those for
  `fn(&u8)` and `for<'a> fn(&'a u8)`, end in `#1`, `#2` as those under specialization do, so each
  function of a crate has a key of its own; the method of a specializing impl of another crate
  ends in the mark that its own crate gives it, which other crates left out
  (`<&mut String as std::fmt::Write::write_fmt::SpecWriteFmt>::spec_write_fmt#1`). The keys that
  held such a constant change once: in a corpus of 497 crates, the 490 report entries that shared
  a key have keys of their own (#100).
- Trait contracts (#90): `[contracts]` in `heapguard.toml` (`"log::Log::log" = "alloc-free"`, or
  a trait such as `"tracing_core::Subscriber"` for each of its methods) and `--contract
  METHOD=EFFECT` state the effect, `alloc-free` or `may-allocate`, of every impl of a trait
  method. A `dyn` call of the method that neither its receiver, the privacy of the trait nor
  `--closed-world` resolves takes that effect instead of `unresolved dynamic dispatch`, so
  `log_it(logger: &dyn log::Log, ..)` is allocation-free under `log::Log::log = "alloc-free"`. A
  condition `<L as log::Log>::log` that an instance makes such a call (`emit::<dyn log::Log>`)
  takes the effect too, also where `--mode cached` settles it from a summary. Each impl that
  the run analyzes is checked against the contract (`--mode cached` checks every impl of each
  dependency, `--mode deep` those that the walk reaches): one that breaks it is a
  `heap_contract_violation` (deny) at the method and an entry of `contract_violations` in the
  report; one of the workspace fails `check`, one of a dependency prints a warning. A function
  lists the contracts that its effects rest on (`contracts` in the report,
  ``Assumes the trait contract `log::Log::log` (alloc-free).`` in its effect card, and in the line
  of an allocation-free assertion that it passes), and a contract that matches nothing prints a
  warning. A contract, and a rule of `--assume-alloc-free` or `--custom-allocator`, names an item
  of a crate by its public path in the analysis of that crate too (`tracing_core::Subscriber`,
  defined as `tracing_core::subscriber::Subscriber`), so the summaries of a dependency follow it.
  A summary names the contracts that it rests on by their key and effect, so a summary cache read
  under other contracts names them right.
- `diff --format json` gives each function that changed what both reports say of it
  (`verdict_before`, `verdict_after`: `allocation_free`, `allocation_free_if_conditions`,
  `allocating` or `incomplete`) and the frames of the witness of the change (`change_witness`): of
  the newer report for a regression, of the older one for an improvement; the `unknown_witness`
  for a change of completeness and the witness of the first gained or lost condition for a change
  of conditions. The repository compares a build of HeapGuard with another on 497 of the 500 most
  downloaded crates of crates.io, with pinned versions and features: `mise run corpus-run`
  analyzes them and `mise run corpus-compare` lists, for two runs, the outcome and the counts of
  each crate and each function that changed, by verdict and by the end of the witness of its
  change. `mise run release-prep <version>` bumps the version in every file that names it and
  turns `## Unreleased` into the section of the release (#93).
- The C library functions that HeapGuard knows are reviewed data files of the repository, one per
  library, each entry citing the source it was checked against, and now cover zstd, Python's C API
  as `pyo3-ffi` declares it, OpenSSL and AWS-LC besides the C library of Linux, `blake3` and `psm`:
  a call of `ZSTD_compressBound` is complete and allocation-free instead of unknown at
  `FFI boundary`, one of `ZSTD_createCCtx` a conditional allocation through `malloc` (C `malloc`
  counts as the heap), one of `ZSTD_freeCCtx` a deallocation. AWS-LC matches by the symbols with a
  prefix of its version that `aws-lc-sys` links (`aws_lc_0_48_0_AES_ecb_encrypt`). A function that
  allocates from Python's allocator (`PyTuple_New`, `PyLong_FromLong`) is complete and allocates
  nothing from the heap, and carries the new extended effect `FOREIGN_ALLOC` (`Foreign alloc` on the
  effect card); allocation-free assertions pass on it, and fail on it with `--deny-foreign-alloc`
  (`deny_foreign_alloc` in `heapguard.toml`), the in-source markers in the lint and the `alloc-free`
  trait contracts too, showing the path to the allocator as an allocation witness does
  (`extended_witnesses` in the JSON report, carried through the summary caches). This holds for
  Python 3.12 and later, where `pyo3-ffi` declares `PyErr_GetRaisedException`; before 3.12 an
  allocation may run the finalizers of the garbage collector, and the call stays unknown. An entry
  of the data can require such a symbol of the declaring crate (`requires-declared`).
  `cargo heapguard doctor` checks the data against the specs and the crates that bind the libraries
  (#92).
- The models report every effect of the code that they stand for, as a walk of that code does
  (#103). `format!` reallocates (`format!("{name}.dll")` grows its string like the same code
  written by hand) unless its format string is a literal without arguments, which it copies:
  `format!("literal")` is one allocation of 7 bytes and `format!("")` allocates nothing. A model
  that allocates or reallocates panics on a capacity overflow or a failed allocation (`PANIC`),
  except `try_reserve`, `try_reserve_exact`, `Box::try_new` and `Box::try_new_uninit_in`, which
  return the error; `Vec::insert`, `remove`, `swap_remove`, `String::truncate`,
  `Once::call_once`, `LazyLock::force` and `deref`, and `Write::write_fmt` panic too.
  `str::replace` reallocates. The growth of a hash table frees its old table (`HashMap::insert`
  and `reserve`, `collect` and `from_iter` into a `HashMap`, `hashbrown`'s rehash),
  `Arc::make_mut` may release the last `Arc`, which drops the value and frees the block, and
  `fs::read`, `read_to_string`, `read_dir`, `canonicalize`, `path::absolute`, `Path::join`,
  `PathBuf::push`, `OsString::push`, `env::var` and `var_os` drop the argument that they take (a
  `PathBuf` frees its bytes). A table that builds its `RandomState` (`HashMap::new`, `default`,
  `with_capacity`, `from_iter`, `collect`, and those of `HashSet`, not `with_hasher`) reads the
  random keys of the system on the first use of a thread (`IO`, `BLOCKING`, `PANIC`).
- The I/O, path, environment and process calls of the standard library report what their code
  does (#103): those that copy a long path or name into a temporary C string, replace a value
  (`Command::current_dir`, `Command::env`), spawn a command or fail a `getcwd` free a buffer
  (`fs::read`, the queries of `fs` and `Path`, `env::var`, `available_parallelism`,
  `to_socket_addrs`); `env::var`, `vars`, `temp_dir`, `home_dir`, `set_var`, `Command::spawn`,
  `output` and `status`, `Backtrace::capture`, `Stdin::read_line` and `print!` take a lock and may
  wait for it (`LOCK`, `BLOCKING`, `ATOMIC`); `Path::exists`, `is_file`, `is_dir`, `metadata`,
  `current_dir`, `current_exe`, `path::absolute`, the entries of `read_dir`, the `Debug` of a
  `File`, `available_parallelism` and `to_socket_addrs` do I/O. `Thread::unpark`, the locks of the
  platform layer and the CPU feature detection are atomic.
- The pure functions of `core` and `std` panic on the arguments or the state that they check
  (#103): `chunks`, `windows`, `split_at`, `copy_from_slice`, `rotate_left`,
  `select_nth_unstable`, `sort_unstable` (an `Ord` that is no total order) and the other checked
  methods of slices, `str::split_at`, the radix of `char::to_digit`, `from_digit` and
  `from_str_radix`, `encode_utf8`, `ilog`, `ilog2`, `ilog10`, the `isqrt` of a signed integer, the
  `strict_` arithmetic, `clamp`, the arithmetic of `Duration`, `Instant` and `SystemTime`, the
  borrows of a `RefCell` (`borrow_mut`, `replace`, `==`, `clone`), `step_by(0)` and
  `align_offset`. The call decides the panics of its arguments: an atomic `load`, `store`,
  `compare_exchange`, `fetch_update` or `fence` panics unless its ordering is a constant that it
  takes, and the index of a slice, an array, a `str`, a `Vec` or a `String` through `Index`
  (`&s[a..b]`, `v[i]` on a `Vec`) panics, not the full range `&s[..]`. A generic function of `core`
  instantiated with a `RefCell`, a `Duration` or an atomic shows the effects of its impls
  (`iter.sum::<Duration>()`, the `Debug` of an atomic).
- `PANIC` covers the runtime checks of the compiler, as it covers the calls of panicking functions
  (#103): a bounds check (`v[i]` on a slice), an arithmetic overflow when the profile checks
  overflow (`overflow-checks`, on in `dev`), a division or a remainder by zero, a misaligned or null
  pointer dereference; not the resume checks of `async` bodies, which only a broken executor
  triggers. A check whose condition folds to its expected value (`a / 2`, `a[2]` of a `[u8; 4]`)
  cannot fail. A function of the standard library that the walk does not enter has the checks of
  its own body (`<[T]>::swap`), and its arithmetic (`<u32 as Add>::add` in a generic function,
  `pow`) checks overflow when the profile of the analyzed crate does. `--mode cached` takes the
  checks of a dependency from its summaries, as `--mode deep` walks them.
- No allocation verdict of ten crates of the corpus changes, nor any `incomplete` or condition;
  their effects gain these flags (with the runtime checks, 13,109 of 21,239 functions have `PANIC`,
  2,067 more than without them).
- A `match` on a local, and the `?` of it, take the arm of the variant that the local holds, so an
  error that a local holds until a `match` or `?` returns it is cold: serde_json's
  `let value = match peek { .. _ => Err(self.peek_invalid_type(..)) }; match value { Ok(value) =>
  Ok(value), Err(err) => Err(self.fix_position(err)) }` made its error a hot allocation once the
  `#[cold]` of `peek_invalid_type` no longer counted. A local that a mutable borrow or a raw
  pointer exposes is not followed, also not into the value that a function returns:
  `let slot = &mut value; *slot = Ok(..); value` made the `Err` that `value` held before cold
  (#99).
- A function pointer whose value the analysis sees resolves to its functions instead of
  `unresolved function pointer` (#91): a local or an argument that holds a function item, at each
  call site and through the generic functions that take it by value or by `&mut`
  (`let pred: fn(&&u32) -> bool = is_even; v.iter().filter(pred).count()`), a field of the promoted
  table that a generic function returns as a `&'static` reference, and the method of a type
  parameter made a pointer when Rust privacy closes its trait. The task vtable of `tokio` and the
  `JobRef` of `rayon` reach generic functions under their own declarations, so those calls now
  stop at `generic target of an indirect call` instead of an unseen pointer. `--mode deep` reads
  the private function pointer fields of a dependency from the writes of that crate as
  `--mode cached` does, so the `Searcher` of `memchr` that `aho-corasick` calls resolves in both
  modes. A pointer whose value is not visible (the `Waker` that a caller passes) stays unknown. On
  21 crates of the 500 most downloaded, `unresolved function pointer` falls from 3,466 to 1,136
  functions in `--mode deep` and from 3,775 to 2,131 in `--mode cached`; most of them now stop at
  a generic target (44 to 1,663 in deep), and the incomplete functions fall from 4,875 to 4,817 in
  deep and stay at 5,182 in cached, for 0.5% more instructions.
- A call through a function pointer field that only its crate writes is no longer allocation-free
  when other code may write the field: through a mutable borrow of it
  (`mem::replace(&mut self.cb, f)`), or, for a field of a type parameter (`f: P`), from a generic
  function that stores a value of its own. HeapGuard 0.3.0 resolved such calls to the functions
  of the other writes of the crate alone; they are unknown now unless the value that holds the
  field is known (#102).
- A reference that may point to one of several `static LazyLock`s (`if c { &A } else { &B }`)
  runs the initializer of each of them; HeapGuard 0.3.0 ran only the initializer of the last
  `static` that the function assigned, and a reference that may also point to another `LazyLock`
  is unknown (#101).
- `--mode cached` settles the calls of a dependency's function through the function pointers of
  its arguments with the functions that each call passes (`apply(is_even, 3)`, a `&Rule` whose
  public `fn` field the function calls, `v.iter().filter(pred)` inside the dependency), also
  through the functions of the dependency that pass the argument on, as `--mode deep` does; a
  call that passes functions that it does not know leaves them `unresolved function pointer`. A
  function pointer to the method of a type parameter that a generic function passes on
  (`T::Token::peek` in `syn`'s `Lookahead1::peek`) resolves as a call of the method, a condition
  of the generic function that each instance settles, in every mode (#91).
- A trait of a dependency that a public supertrait in a private module seals (`pub trait Sealed`
  in `mod private`) is closed: `--mode deep` resolves a `dyn` call of it in the dependency's code
  through the impls of that crate, as `--mode cached` does in the analysis of the dependency.
  HeapGuard 0.3.0 took the declared `pub` of the supertrait for an open trait (11 functions of
  `regex-automata` were unknown through `aho-corasick`'s `Automaton`).
- `--max-specializations` (`max_specializations` in `heapguard.toml` and `dylint.toml`,
  `HEAPGUARD_MAX_SPECIALIZATIONS`) bounds the specializations of one function for the function
  pointers and `dyn` types that its callers pass; a call past it walks the function without them.
  It was a fixed 32, and is 64 by default: `syn` calls its private `peek_impl` with the `peek` of
  more than 32 token types, so 250 of its functions were `unresolved function pointer` in
  `--mode deep` (258 to 8) and as many in `--mode cached`, for 0.2% more instructions on 24
  crates. Another value summarizes the dependencies again.
- `--mode cached` settles the function pointers that a value of a type parameter carries into a
  dependency's function: the conditions of its summary record the arguments that they get and
  the values that other conditions return, so `quote`'s `append_all(iter)` settles the `next` of
  the iterator that `IntoIterator::into_iter` makes of a `Filter` of a function pointer with that
  pointer, and a function pointer passed as a type parameter that implements a trait
  (`run(r: R)` with `R = fn(u32) -> bool`) resolves, as `--mode deep` does. A value that a
  condition gets behind a borrow stays unknown when the instance that settles the condition may
  write another function there. On 24 crates of the 500 most downloaded,
  `unresolved function pointer` falls from 2,059 to 1,518 functions in `--mode cached`
  (`serde_derive` 106 to 12, `syn` 308 to 8, `prost-derive` 55 to 0, `clap_derive` 28 to 0), each
  of them now stopping where `--mode deep` stops, for 1.0% more instructions (4.8% in `rayon`);
  `--mode deep` is unchanged.
- A generic function that reads a `thread_local!` key (`KEY.with(f)`, `KEY.try_with(f)`) calls
  the accessor of the key under its own declaration: the reference to the key is a constant that
  the compiler promotes with the type parameters of the function, which HeapGuard 0.3.0 did not
  evaluate, so the function and the summary that `--mode cached` reads stopped at
  `unresolved function pointer` while the instances resolved. `--mode cached` also settles a key
  that the caller passes to a dependency's function (`key: &'static LocalKey<T>`) with the
  accessor of the caller's key, as `--mode deep` does. On 31 crates of the 500 most downloaded,
  the incomplete functions fall from 6,504 to 6,041 in `--mode cached` (`tokio` 1,911 to 1,526,
  as in `--mode deep`; `parking_lot` 52 to 1) and from 6,111 to 6,034 in `--mode deep`, and
  `unresolved function pointer` from 2,538 to 839 and from 1,130 to 832, for 0.2% and 0.4% more
  instructions.

## 0.3.0 (2026-12-19)

Generic functions have conditional verdicts: the calls through their type parameters are
conditions that each instance resolves, not unknowns (#89). The models of collections run the
drops, iterator drops and key comparisons of the code they stand for (#96, #97, #98), and cached
and deep mode report the same effects.

Breaking:

- The JSON report and the summary caches have `schema_version` 3. A function entry lists its
  `conditions`: the calls of a generic function through its type parameters, a trait method of a
  type that a type parameter decides (`<T as std::clone::Clone>::clone`,
  `<<I as std::iter::IntoIterator>::IntoIter as std::iter::Iterator>::next`,
  `<F as std::ops::Fn<(u32,)>>::call`) or the drop of such a type (`drop(T)`), each with its
  `text`, `trait_method`, `on`, `witness`, `locations` and `cold`. A summary cache holds each
  condition once, and each path of a function to its conditions once, and is written without
  indentation: the summaries of a workspace of 54 members and 357 dependencies take 8% fewer
  bytes than with 0.2.1.
- `allocation_free` stays strict: it is false while a function has conditions. The `effects` of
  such a function are its effects when its conditions allocate nothing; it is allocation-free
  under its conditions when they neither allocate nor are incomplete.
- `effects.incomplete` and `heap_unknown_effect` mean real unknowns only: the unknowns
  `trait method of a type parameter` and `drop of a type parameter` are gone, and so are their
  diagnostics. A condition makes no diagnostic, so `--deny-alloc` passes a generic function that
  allocates nothing of its own; a caller that instantiates it with an allocating type reports the
  allocation at its call.
- The `incomplete_reason` field (`type_parameter`, `unresolved`) is gone; `generic_item` links a
  generic function with conditions to its instances.
- `diff` reads reports of schema 3 and of schema 2 (HeapGuard 0.2), and no longer those of schema 1
  (HeapGuard 0.1): their pairing by the spelling of 0.1 and by crate name without package is gone.
  Against a report of schema 2, which lists no conditions, a function that it records complete
  had none, so each condition that it has now is a `new conditions` regression (such as the drop
  of the elements of a generic collection that 0.2 missed); the conditions of a function that it
  records incomplete do not compare, nor the completeness and the allocation freedom of a function
  that it marks `incomplete_reason: type_parameter`, so an upgrade does not list every generic
  function.
- Gates: an allocation-free assertion (`--assert-alloc-free`, its prefix form, an in-source
  marker) on a generic function passes when it allocates nothing apart from its conditions and
  every monomorphic instance of it that the run analyzed in the workspace is allocation-free, and
  prints them (``heapguard: `demo::first_clone::<T>` is allocation-free if
  `<T as std::clone::Clone>::clone` is``). It no longer needs an instance, and an instance that
  allocates fails it with the instance's effect card. `--ignore-cold` leaves cold conditions out.

Changes:

- `--mode cached` instantiates the conditions of the summary of a dependency's generic function
  with the arguments of each instance, so `dep::first_clone::<u32>` is allocation-free and
  `dep::first_clone::<String>` allocates, as in `--mode deep`, instead of both being unknown. A
  condition whose type the summary cannot rebuild (one holding a `dyn` type) is unknown,
  `condition that the call cannot instantiate`.
- A generic function that a function pointer or `--closed-world` reaches under its own
  declaration (`bytes::bytes::owned_drop::<T>` in the vtable of a `bytes::Bytes`) gives its
  caller the unknown `generic target of an indirect call`.
- A generic function that another generic function calls is analyzed under the bounds of that
  caller, so its conditions follow what each caller knows (`<<J as Iterator>::Item as Clone>::clone`
  under `J: Iterator`, none under `J: Iterator<Item = u32>`) instead of those of the first caller
  analyzed.
- The lint's violation of an in-source marker on a generic function names the instance that
  allocates and notes the conditions of the function.
- `--max-conditions` (512 by default; `max_conditions` in `heapguard.toml` and `dylint.toml`,
  `HEAPGUARD_MAX_CONDITIONS`) bounds the conditions of one generic function; a function with more,
  with a condition whose type has more than 256 nodes, or in a cycle whose conditions do not
  settle, is unknown with `condition limit reached`. Another value summarizes the dependencies
  again.
- The effect card (`inspect`, failed assertions) of a generic function says
  `Allocation-free if ... is.` after its name and lists each condition with its witness;
  `summary` has the column `FreeIf`, the functions that are allocation-free under their
  conditions; `diff` reports `new conditions` (a regression) and `fewer conditions` (an
  improvement), lists the conditions that a function gained and lost
  (`conditions_added`, `conditions_removed`), and counts `free_if_before`/`free_if_after`.
- The calls that drop elements of a collection run their drop: `clear` and `truncate` of a `Vec`
  and a `VecDeque`, `clear` of a `HashMap` and a `HashSet`, `Vec::resize` and `resize_with` when
  they shrink, and the `insert` of a `HashMap`, `HashSet`, `BTreeMap` or `BTreeSet`, which drops
  the key that it gets for a key of the collection. A destructor that allocates makes such a call
  allocating, as it does for `pop`; the free of the heap memory of the elements
  (`Vec<String>::clear`) is a deallocation; in a generic function the drop is the condition
  `drop(T)`. Their models ran no drop, so `Vec<Noisy>::clear` was allocation-free although
  `<Noisy as Drop>::drop` allocates. `Vec<u8>::clear` and `String::clear` stay allocation-free
  (#96).
- `Vec::extend`, `Iterator::collect` and `FromIterator::from_iter` drop the iterator that they
  consume, with the items that it did not yield, and `collect` into a `String` drops each item
  after it appends its bytes: `v.extend(w.into_iter().take(1))` on a `Vec<Noisy>` allocates through
  `<Noisy as Drop>::drop` and was allocation-free. In a generic function these drops are the
  conditions `drop(I)`, `drop(<I as IntoIterator>::IntoIter)` and
  `drop(<I as Iterator>::Item)`, and the step of the iterator of an `I: IntoIterator` that
  `extend` and `from_iter` take is the condition
  `<<I as IntoIterator>::IntoIter as Iterator>::next`, which was missing (#97).
- The hash and B-tree maps and sets run the `Hash`, `PartialEq` and `Ord` impls of their keys:
  `insert` of a `HashMap` or `HashSet` hashes the key with the map's hasher
  (`<S as BuildHasher>::hash_one`) and compares it with `<K as PartialEq>::eq`, `reserve` hashes
  the keys again, `collect` and `from_iter` into a `HashMap` do both for each item, and `insert`
  of a `BTreeMap` or `BTreeSet` compares the key with `<K as Ord>::cmp`. Their models ran none of
  them, so a `Hash` impl that allocates was missed and a generic function got none of these
  conditions. A primitive key with the hasher of the standard library adds no call. The
  comparison closure that a lookup (`get`, `contains_key`, `remove`, `entry`) passes as a
  `&mut dyn FnMut` resolves under the bounds of a generic caller, so such a lookup has the
  conditions of its key instead of the unknown `unresolved dynamic dispatch` (#98).
- The `to_string` of a type that a type parameter decides runs the `Display` impl of each
  instance: in a generic function it is the condition `<M as std::string::ToString>::to_string`,
  which `--mode cached` settles as `--mode deep` walks it. A model took it for the allocation of
  a `String` whatever the type, so in cached mode the unknowns, reallocations and panics of the
  `Display` impl were missing (`dep::raw::<Dyn>`, whose `Display` calls a `dyn Fn`, was complete).
- The drop of a slice or an array of a type parameter is the condition of its element,
  `drop(T)`, as for the drop of a `Vec<T>` and the calls that drop elements of a collection: the
  `drop_in_place::<[T]>` of an inlined `Vec::clear` was `drop([T])` in `--mode deep` and
  `drop(T)` in `--mode cached`, so `diff` and the gates spelled one condition two ways.
- `--mode deep` and `--mode fast` build the dependencies whose MIR they read without MIR inlining
  (`-Zinline-mir=no`), as the driver analyzes the workspace crates and `--mode cached` every
  crate: a dependency built with `opt-level` 2 or more no longer inlines calls that the models
  describe, so `LazyLock::force` in such a dependency runs the initializer of its `static` in
  `--mode deep` as in `--mode cached` (with `opt-level = 3` for its dependencies, 74 functions of
  `tokio` become complete, through the model of `File::read` that `mio` calls). The first `deep`
  or `fast` run after the upgrade rebuilds the dependencies.
- The clone of an `Arc`, `Arc::make_mut`, `Once::call_once` and `call_once_force`, and the force
  and the deref of a `LazyLock` have the `ATOMIC` effect: their models stood for the atomic
  operations of their bodies without it, which `--mode deep` saw only where an optimized
  dependency inlined them.
- The summaries of a dependency apply the models and the rules that name its own functions, as
  the crates that call it do: `hashbrown`'s `HashTable::shrink_to_fit` reallocates through the
  model of its resize in `--mode cached` as in `--mode deep`, and a function of `parking_lot`
  blocks through the functions that it calls.
- A generic function of a dependency that drops a `T` through `drop_in_place::<T>` drops the value
  of an instance through its drop glue in `--mode cached`, as the walk of the instance does in
  `--mode deep`: the `Vec` that a future of `tokio` holds is freed when `MaybeDone::take_output`
  drops it.

## 0.2.1 (2026-12-19)

`--mode cached` reads summaries of the dependencies; the call depth limit is replaced by a bound on
polymorphic recursion; fixes of witnesses, diagnostics and crate labels.

- A crate of crates.io that the standard library also depends on (`hashbrown`, `libc`, `gimli`)
  keeps its name in keys and witnesses (`count::<hashbrown::HashMap<u32, u32>>`) instead of a
  label with its version or registry directory, which changed with `cargo update`; the standard
  library's own copy is `hashbrown@std` (#83).
- Functions that a macro expands from the same tokens, such as the two methods that clap's derive
  writes from one field, each get a diagnostic at the shared span, in the terminal and in the JSON
  report; only one of them had one. Against a report of 0.2.0, `diff` lists the others as functions
  that gained allocation sites (#88).
- The witness of an allocation diagnostic leads to an allocation: at a call whose callee
  allocates only on a cold path and reaches an unknown effect (an FFI call, a `dyn` call) on a hot
  one, it followed the unknown call. Such a call is now a cold allocation whose witness and
  condition are those of the allocation; the unknown stays the `heap_unknown_effect` of the call
  that makes it and the `unknown_witness` of its callers, and with `--ignore-cold` the call
  reports it, as does a failed in-source marker. The `primary_witness` of a function shows an
  allocation before an unknown call, as documented (#84).
- The walk follows each call chain to its end, however deep, so the deep generic chains of serde's
  derived deserializers resolve instead of stopping at `call depth limit reached`. Only a
  polymorphic recursion (`f::<T>` calling `f::<Vec<T>>`, which `cargo check` accepts) is bounded:
  `--max-recursion` (32 by default; `max_recursion` in `heapguard.toml` and `dylint.toml`,
  `HEAPGUARD_MAX_RECURSION`) replaces `--max-depth` (`max_depth`, `max_call_depth`,
  `HEAPGUARD_MAX_DEPTH`) and counts how often a function recurs on a call chain with larger generic
  arguments than before; a call past it is unknown with the condition
  `polymorphic recursion limit reached`. A function that stopped at the limit now shows what lies
  below it, an allocation or another unknown (such as `unresolved dynamic dispatch`), and the
  report lists the local instances that the deeper walk reaches. A witness shows at most 32 calls
  whatever the setting, the first 32 of a longer path (#87).
- `--mode cached` reads the summaries of the dependencies: Cargo runs the lint on every crate that
  it compiles, and each dependency writes the summaries of its functions beside its build
  artifacts when Cargo builds it, so a call into a crates.io crate or a path dependency outside
  the workspace gets the effects of the function instead of `opaque external call`. Later runs read
  them while Cargo keeps the build of the dependency; a new build of HeapGuard, another toolchain,
  and other `--max-recursion`, `--max-fn-targets`, `--include-unwind`, `--custom-allocator` or
  `--assume-alloc-free` options summarize the dependencies again. A generic function of a
  dependency has the summary of its body, whose calls through its type parameters stay unknown;
  `--mode deep` reads its MIR. Cached mode builds in `cached/` of HeapGuard's target directory
  (`std/` is that of `--mode fast` alone), and a rule that matches in a dependency counts in the
  `rule_matches` of the crates that read its summaries, once per dependency. The frames that the
  summary of another crate (a dependency or a workspace crate) brings into a witness name its items
  as the reading crate does, with the label of their crate and their public path in it
  (`bytes::BytesMut::shallow_clone`, `a::walk`), instead of the paths inside that crate
  (`bytes_mut::BytesMut::shallow_clone`, `walk`). On a workspace of about 55,000 functions, 37% of
  the functions are incomplete instead of 55% (`deep`: 24%), and 37 calls are opaque instead of
  49,171; the first run analyzes about 350 dependencies (10% more time; up to 4.7 GB for the
  largest), later runs take as long as before (#85).
- A function that calls a function of another crate whose summary allocates and is also
  incomplete names the unknown call of that summary in its `unknown_witness`, with its condition
  (`use_workers > a::workers > ... > std::ops::FnMut::call_mut`, `unresolved dynamic dispatch`),
  as does the hot unknown that `--ignore-cold` reports at a call whose allocation is cold, instead
  of stopping at the function of the other crate with the condition
  `unknown in the summary of another crate` (#86).
- A crate in which a generic function passes a projection of a parameter of its caller
  (`<impl Override as Override>::Behavior`) to another generic function, beside a blanket impl
  such as `impl<B: Behavior> Override for B`, compiles under `cargo heapguard` instead of failing
  with `error[E0275]: overflow evaluating the requirement` (#94).

## 0.2.0 (2026-12-19)

Functions are told apart by their identity in the compiler and named by canonical paths that do
not change with the build or the dependency graph; the models of the standard library match
items instead of printed paths. The names of functions and the JSON report change once.

Breaking: the names of functions and the JSON report change once. A report of HeapGuard 0.1 and
one of this version pair in `diff` where both spell a key alike; rules of the user may need to be
written as the new names read.

- The JSON report has `schema_version` 2. The `key` of a function is its canonical path, the name
  that witnesses and diagnostics show, unique in the report of its crate:
  - a crate that shares its name with another loaded crate is labeled by the end of the path of
    its root file (`hold::<foo@foo1::Thing>`) instead of ending the key in `#` and a hash; a crate
    named like an item at the root of the analyzed crate starts with `::` (`::dep::make`);
  - a closure is named by its path, also in generic arguments
    (`helper::<u8, {closure@each::<u8>::{closure#0}}>`), never by its span;
  - lifetimes and default generic arguments are left out (`Parser::next`, `Iter<u8>`, `Vec<u8>`,
    `HashMap<K, V>`), lifetimes also in references, bounds and the parameter of an `impl Trait`
    argument (`count::<impl IntoIterator<Item = &u8>>`);
  - a `dyn` type is never in parentheses (`Box<dyn Any + Send>`), and one of `Fn`, `FnMut`,
    `FnOnce` or their async forms has its arguments in parentheses as the source writes them
    (`Box<dyn std::ops::FnMut(u8)>`, `&dyn std::ops::Fn(&u8) -> bool`);
  - methods are named by their self type (`<Frame as Decode>::decode`, `Vec::<u8>::push`,
    `<[u64]>::sort`), never by their impl (`<impl ..>`);
  - the items of `core` and `alloc` are named by their paths in `std` in every crate, `#![no_std]`
    included, except where `std` names another item (`core::panicking::panic_fmt`);
  - an item of a dependency is named by its public path in its own crate, never through the
    re-export of another crate (`other::Thing` for `pub use other::Thing as T;`);
  - the functions of several `const _` blocks are `_::f`, `_#1::f`, `_#2::f`, and the methods of
    impls of one trait for one type under specialization `m`, `m#1`; in a test target the items
    that the test harness adds end in `#test`, so the tests and `main` keep their names.
  `display_name` (now always the key) and `generic_def` are gone; `generic_item` links a
  polymorphic body to its instances within one run, and `rule_matches` counts the matches of each
  rule of the user in the crate.
- `diff` pairs the functions of two reports of schema 2 by key. Against a report of HeapGuard 0.1
  it pairs the functions whose keys both versions spell alike once crate hashes, lifetimes, the
  default allocator, `<impl ..>` paths, async function bodies, parentheses around `dyn` and the
  `core::`/`alloc::` spellings are set aside, then those that are alike with each path inside
  brackets read by its last segment (0.1 names items through re-exports, `serde::Serialize` for
  `serde_core::Serialize`), one with one, and counts the others as unpaired.
- `--assume-alloc-free`, `--custom-allocator` and `--open-trait` match the canonical paths of the
  functions and trait methods, as witnesses print them, instead of their printed definition paths:
  a rule names a function by the end of its canonical path (`Iterator::collect`), also by its
  definition path when its crate re-exports it, and a method of a trait impl also by the trait
  method (`std::io::Read::read`) and by its self type (`std::fs::File::read`); an item of the
  analyzed crate with or without the name of the crate. A rule with generic arguments names the
  instance with exactly those arguments as the keys spell them. The effect of a function that
  `--custom-allocator` names comes from the name of the function alone, and its witness frame is
  its canonical path.
- `--assert-alloc-free`, `--assert-alloc-free-prefix` and `inspect` match the key; a query and a
  rule with generic arguments may be written with whitespace and lifetimes.

Other changes:

- Each function instance is told apart by its identity in the compiler, not by its printed path.
  Instances that printed alike shared one summary: the instances of a generic function over the
  closures of the instances of another generic function (`with_mut::<bool, {closure@…}>` called
  from two methods), the items at one path in several `const _` blocks, and the methods of two
  impls of one trait for one type under specialization. One could report the effects of the
  other: a method whose `assert!` may panic without `PANIC`, a receiver over atomics with the
  `LOCK` of a receiver over a mutex, a specialized `Copy` impl with the unknown `clone` of the
  general one. Each now has its own effects, and its own entry in the JSON report.
- The summary caches and the `--closed-world` index of trait implementations name functions and
  trait methods by their identity during the run (32 hexadecimal digits) instead of their paths.
  The caches of an earlier version are not read.
- `cargo heapguard doctor` runs a self-check of the lint on a generated crate when the toolchain,
  the lint library and the driver resolve (for `--target` when its standard library is installed):
  it verifies the rules of HeapGuard that depend on the toolchain, first which items of `core` and
  `alloc` `std` re-exports at the same path. The JSON report holds `self_check` (each check with the
  items it covered and its problems); a problem fails `doctor`.
- Writes to standard error (`write`, `write_all`, `write_vectored`, `flush` and `write!` or
  `writeln!` into `Stderr`, `&Stderr` and `StderrLock`) were reported to allocate, or to be
  unknown: standard error is unbuffered, so they are allocation-free and keep `IO`. The values that
  `writeln!` formats keep their own effects. `eprintln!` may still allocate: a test captures its
  output into a buffer.
- Soundness: the clone of a `Box<str>` was reported allocation-free, as the model of the clone of
  a box took the allocator for the boxed value. The model now describes the clones of a box of a
  sized value or of a slice only; the clone of a box of a string or a path allocates through its
  body.
- Soundness: a rule that a function of the standard library never allocates no longer describes a
  function that takes a callback (a function pointer, a closure, a `dyn Fn*`, or a type parameter
  bounded by `Fn*`): its body decides, so the callback is analyzed. The panic helper that runs the
  closure of `catch_unwind` and the closure-taking atomic updates (`fetch_update`) are walked.
- Soundness: a generic function that grows an empty collection of a type parameter
  (`Vec::new()` or `VecDeque::new()`, then `push`, `insert`, `reserve`, `extend` or
  `extend_from_slice`) was reported allocation-free, as an element of unknown size was taken as
  zero-sized. It now may allocate; an instance with zero-sized elements (`Vec<()>`) still does
  not (#81).
- The models and rules of the standard library describe the items they name, not the printed
  paths of those items: they hold for an item that `std` re-exports from `core` or `alloc` (a
  `#![no_std]` crate's `core::iter::Iterator::collect`, `std::rt::begin_panic`), for a method that a
  type takes from its trait (`write_all` and `read_exact` of `File`, which do not allocate), and
  for the inherent methods of `dyn Any`. A rule of a leaf module of `core` (`mem`, `ptr`) no
  longer covers the trait impls of the module, which run the code of their type arguments
  (`Debug`, `Hash`), and the rules of `core::simd` and `core::arch` cover the items that those
  modules re-export.
- The extended effects (`LOCK`, `BLOCKING`, `PANIC`, `IO`, `ATOMIC`) come from the items of the
  standard library and of the `parking_lot` crate: a function of another crate no longer gets them
  because its path contains `parking_lot::`, `::unwrap`, `::panic_` or `::sync::atomic::`; it still
  gets those of the functions that it calls. The items of the standard library get theirs at any
  spelling (`Mutex::<T>::lock`, `io::stdout`), and the `IO` of `std::fs`, `std::net`,
  `std::io::stdio` and `Command` comes from their functions and their impls of `Read`, `Write`,
  `Seek` and `BufRead` (`File` and `&File`), not from their other trait impls (the `Clone` of
  `Permissions`, the `Debug` of `File`). The address types of `std::net`, which `core` defines, no
  longer get `IO`.
- A rule of `--assume-alloc-free` or `--custom-allocator` that matches no function in any analyzed
  crate prints a warning (``heapguard: warning: --assume-alloc-free `nope::f` matched no function
  in any analyzed crate``), and so does a pattern of `--open-trait` that names no trait method of
  an unresolved call under `--closed-world`.
- `cargo heapguard doctor` also checks the models of the standard library on the toolchain: each
  names items that exist and that the analysis matches to it (`model specs`), and no rule that a
  function never allocates describes a function that takes a callback (`signature guard`).

## 0.1.4 (2026-12-19)

A soundness fix for a module named like a dependency, one report for each crate of a workspace,
report keys and `diff` that hold across HeapGuard versions, and the reviewed C library functions
matched in any crate that declares them.

- Soundness: an item at the root of a crate named like one of its dependencies (`mod dep` beside
  the crate `dep`) prints the items under it like those of the dependency (`dep::make`), and the
  first one that the analysis reached stood for the other: a call of the allocating `make` of
  `dep` could be reported allocation-free, depending on the order of the source. So did the
  methods of the impls of a trait for the `Thing` of the module and that of `dep`
  (`<dep::Thing as Size>::size`), and the items of a crate that `extern crate other as name;`
  renames at the root of the crate beside those under a local item `name`. Each function now
  keeps its own effects, and witnesses still name it by its path. Against a report of 0.1.3,
  only the keys that name an item of such a dependency by a path that starts with the shared name
  change, once: they end in `#` and a hash (`wrap::<dep::Thing>` for the `Thing` of `dep`,
  `<dep::Thing as Size>::size` for its impl). The keys of the analyzed crate's own items stay
  (`dep::make` of `mod dep`), and so do those that name the items of `core` by their paths in
  `std` beside a `mod core` (#73).
- The `key` of a function in the JSON report no longer changes with the build of HeapGuard or the
  `-C metadata` of a crate, so `diff` pairs the functions of reports of two HeapGuard versions:
  the instance of a generic function over a closure of a generic function's instance
  (`helper::<u8, {closure@each::<u8>::{closure#0}}>`) drops the hash that ended its key, and the
  hash of a function of one of two crates that share a name comes from the end of the path of
  its crate's root file (`foo-1.0.0/src/lib.rs`) instead of the id that `-C metadata` gives the
  crate. So does the instance of an `async fn` body. Against a report of 0.1.3 or earlier, these
  keys differ once (#71).
- Two workspace members whose libraries or binaries have one name (`[lib] name = "shared"`, a
  `[[bin]]` of one name) wrote the same report and summary cache: the one that finished last hid
  the other, whose functions went unreported and ungated while the run passed, and a crate that
  depended on it lost its summary. So did an example and a binary, or an integration test and a
  bench, of one name, and the unit tests of a library and a binary (`--tests`). Each crate now
  writes `reports/<package>.<crate>.<kind>.report.json`, and each compilation of it
  `cache/<package>.<crate>.<kind>.<stable crate id>.cache.json`, instead of
  `<crate>[.bin].report.json` and `<crate>[.bin].cache.json`; a run deletes `reports/`, and
  `cache/` when it reads caches, before the analysis, so it never reads a file of the old names.
  A member that a procedural macro or a build script uses, which Cargo compiles twice, no longer
  loses the cache that the crates calling it read, which left their calls unknown in
  `--mode cached` from run to run. Crate reports, the rows of `hotspots --format json` and the
  entries of `inspect --json` have the new fields `package` and `target_kind`; the tables name
  such crates by package or kind (`shared (a1)`, `p (lib test)`); `--closed-world` closes a call
  over the impls of both members, where it kept one; and `diff` pairs crates by package, name and
  kind, or by name and `is_bin` against a report of 0.1.3 or earlier (#72).
- On Linux with glibc or musl, the reviewed C library functions that use no heap (#56) are
  allocation-free whichever crate declares them, not only in `libc`: `errno` declares
  `__errno_location` as `errno_location`, which left every caller of `errno::errno` an unknown
  `FFI boundary`. A function matches by the symbol that its `extern "C"` or `extern "system"`
  declaration links to, its `#[link_name]` or else its name. A declaration that links a listed
  name to another symbol, or that has another ABI, stays unknown. The calls keep the `FFI`
  extended effect. On a 32-bit target where `libc` links a function to its symbol for a 64-bit
  `time_t` (`__fstat64_time64` of glibc with `_TIME_BITS=64`, `__fstat_time64` of musl 1.2), a
  call of it is now unknown (#77).
- `diff` dropped the changes of a function whose key names an item of `core` or `alloc` by its
  path in `std` in one report and by its own in the other, as 0.1.3 does in a crate that loads
  `std` (`<Builder as std::default::Default>::default` against
  `<Builder as core::default::Default>::default` of 0.1.2): it paired the functions by exact key
  and skipped the others silently. It now pairs the functions that are left by their keys with
  each path that starts with `core::` or `alloc::` read as starting with `std::`, where that pairs
  one key of each report, and counts the functions that stay without a partner per crate and in
  the totals: `unpaired_before` and `unpaired_after` in `--format json`, an `unpaired functions`
  line in the table when there are any (#78).

## 0.1.3 (2026-12-19)

A soundness fix for two crates that share a name, the models of standard-library items that a
dependency re-exports, and the frame of a recursive call in its witness.

- Soundness: two crates of one name, such as two versions of a dependency (`syn` 1 and 2) or the
  `hashbrown` of crates.io beside the one of the standard library, print their functions by the
  same path (`foo::make`), and the first one that the analysis reached stood for the other: a
  function that allocated through one version could be reported allocation-free, depending on
  the order of the source. Each function now keeps its own effects, witnesses still name it by its
  path, and the summary of a workspace member and the `--closed-world` index of its traits no
  longer stand for another crate of the same name (#66).
- The witness of a recursive call has a frame for that call: `return index(&next);` in `index`
  shows `index`, `index`, `<String as Clone>::clone`, ..., with `witness_locations` at the
  recursive call and then at the clone, where it read as if the recursive call were the clone. A
  witness also names each call of a cycle of functions once, also through the summary of another
  crate: it starts at a call that the path of the callee runs through again (#55).
- An item of the standard library that a dependency re-exports (`pub use std::sync::Condvar;`, as
  `wasm_sync` does) keeps its model, also where the code names it by its path in `std`:
  `Condvar::notify_one` is allocation-free instead of an opaque `wasm_sync::Condvar::notify_one`.
  Witnesses name such items by their path in `std` (`std::sync::Condvar::notify_one`). So does a
  `no_std` crate that reaches `std` only through a dependency, where the compiler prints them by
  the modules that define them (`std::sync::poison::condvar::Condvar::notify_one`); the models
  now apply to all of them, not only to `std::io::_eprint`. A rule of `--assume-alloc-free` names
  such an item by that path too: `wasm_sync::Condvar::notify_one` no longer matches it (#67).

## 0.1.2 (2026-12-18)

Fewer false unknowns from C library calls, standard-library functions and `write!`, an
option to analyze another target, explanations for builds that the pinned nightly breaks,
and five standard-library functions that were wrongly reported allocation-free.

- Soundness: `fs::hard_link`, `fs::set_permissions` and `thread::available_parallelism` were
  reported allocation-free although they allocate (a C string for a path of 384 bytes or more,
  the cgroup files that the last one reads), and so were `io::stdout()` and `io::stdin()`, whose
  first call builds the buffer of the stream. They now allocate conditionally, so a function that
  only locks, flushes or reads the standard output or input shows that first-call allocation
  (#58).
- On Linux with glibc or musl, a call of a `libc` function that wraps a system call (`syscall`,
  `read`, `getsockopt`, `setsockopt`, `epoll_ctl`, `prctl`, `fcntl`, `ioctl`, `isatty`,
  `pthread_self`, ...), maps pages (`mmap`, `munmap`, `madvise`: memory of the operating system,
  not of the heap) or computes on memory (`sigemptyset`, `memchr`) is allocation-free instead of an
  unknown `FFI boundary`, and so is `psm::rust_psm_stack_pointer`, which `stacker` calls. The
  calls keep the `FFI` extended effect. A `libc` function that may allocate (`sysconf`, `dlsym`,
  `localtime_r`, `getaddrinfo`, `strdup`, `opendir`) stays unknown, and so does every `libc`
  function on other targets (#56).
- More functions of the standard library that ship without MIR have reviewed effects instead of
  being opaque unknowns. Allocation-free: cloning a descriptor (`BorrowedFd::try_clone_to_owned`,
  `OwnedFd::try_clone`), `as_fd`, the reads and writes of `UnixStream`, `TcpStream`, `UdpSocket`,
  `UnixDatagram` and `Stdin` (`read_buf`, `read_vectored`, `write_vectored`, ...), socket options
  and addresses, `UnixStream::shutdown`, `File::stream_position`, `Metadata::accessed` and
  `created`, the getters of `Command` (`get_program`, `get_args`, ...), the capacity overflow
  error of the hash tables (`hashbrown`'s `Fallibility::capacity_overflow`), and the `Display`
  and `Debug` of `std` types that only write to the formatter (the standard streams, sockets,
  `Child`, `CString`, `StripPrefixError`, `VarError`, ...). Allocating: `SplitPaths::next`,
  `set_var` and `remove_var` (`setenv`/`unsetenv`), `env::vars`, `thread::spawn` (`Thread::new`,
  the native thread, the spawn hooks), `Stdin::read_line` and `read_to_end`,
  `os::unix::fs::symlink`, `CommandExt::pre_exec`, `CString::from(&CStr)` and the `Debug` of a
  `File`, which reads the path of its descriptor. The model of `thread::spawn` does not see what
  the hooks of the unstable `thread::add_spawn_hook` run (libtest registers one). A `no_std`
  crate whose dependency prints with `eprintln!` no longer has an opaque `std::io::stdio::_eprint`:
  the models also apply to the items of `std::io` printed by their defining module (#58).
- `write!` into a writer (`fmt::write`, which `fmt::Write::write_fmt` and `io::Write::write_fmt`
  call) has the effects of the `write_str` and `write_char` of the writer instead of an opaque
  external call: a writer that counts bytes or writes to a `File` or a socket is allocation-free
  and complete, a `String` or a writer that grows a `Vec` (also an `io::Write` into a `Vec<u8>`)
  allocates and is complete. A `&mut dyn fmt::Write` is an unresolved dynamic dispatch and a
  writer of a type parameter a trait method of a type parameter. An `--assume-alloc-free
  std::fmt::write` rule no longer matches anything: the effects of the writer replace that
  call (#57).
- `--target <TRIPLE>` on `check`, `inspect`, `summary` and `hotspots`, and `target` in
  `heapguard.toml`, analyze the code of another target, such as `cfg(target_arch = "wasm32")` or
  `cfg(target_os = "windows")` code, with the target's standard library. A run for a target keeps
  its reports in `target/heapguard/<TRIPLE>/`, beside those of the host. Without the target's
  standard library for the pinned toolchain, the run fails and names the `rustup target add`
  command; `doctor --target <TRIPLE>` checks it. The procedural macros of the workspace, which
  Cargo builds for the host, finish under `warnings = "deny"` as the other crates do. A
  `build.target` of the Cargo configuration no longer fails the second run with `the lint wrote no
  report` (#59).
- A build that fails because of the pinned nightly says why after cargo's errors: a dependency
  that enables an unstable feature that the nightly does not have (`error[E0635]` or
  `error[E0554]`, as `proc-macro2` before 1.0.60 does) is named with the `cargo update` that moves
  it to a newer release, and a crate whose `rust-version` is newer than the nightly is named with
  the rustc that it requires and the pinned toolchain. Under `--format json`, `inspect`, `summary`
  and `hotspots`, the compiler's errors now appear as they come instead of after cargo's (#60).

## 0.1.1 (2026-12-18)

Fixes from running HeapGuard over a large workspace: four ways in which allocating code was
reported allocation-free, unknowns that the standard library's allocator paths and formatting
caused, and the default `cached` mode, which ignored the features that Cargo unifies across a
workspace.

- `to_string()` of a `Display` type allocates the `String` that it returns, and a `write!` or
  `format!` argument, a field of a derived `Debug` and an entry of a debug builder have the
  effects of their `Display` or `Debug` implementation: all were reported allocation-free. The
  `Display` and `Debug` of `io::Error`, which format a custom error through `dyn Error`, are
  unknown instead of allocation-free (#33).
- The entry of each instance of a generic `async fn` (`fetch::<u32>`) holds the effects of its
  body, as the entry of the item does. An assertion on a generic body that allocates or
  reallocates apart from the calls through its type parameters fails, even when each of its
  instances passes: a body that boxes a `T` fails although its only instance boxes a zero-sized
  type. The JSON report gives `hot_effects` where they differ from `effects` (#34).
- A local instance that the walk first reaches at `--max-depth` (and so does not walk) has an
  unknown entry (`call depth limit reached`) instead of an allocation-free one, so an assertion on
  its generic body no longer passes through it (#49).
- The drop of a value whose destructor depends on a type parameter of a generic body (`drop(x)` or
  the end of the scope of an `x: T`, an `Option<T>` or a `(T, u8)`, the elements of a `Vec<T>`) is
  an unknown with the condition `drop of a type parameter` and `incomplete_reason:
  "type_parameter"`, as the drop glue of `[T]` already was (now with the same condition). It had no
  effect, so `--assert-alloc-free` passed a generic body that an instance outside the workspace
  makes allocate in its `Drop`; the assertion now holds only through the instances that the run
  analyzed. `T: Copy` drops nothing. `unknown_witness` names any other unknown that is as hot
  before such a drop. A function that drops a `bytes::Bytes` now has an unresolved unknown: the
  vtable of `Bytes::from_owner` drops the owner in a generic function (#48).
- The `cold` flag of a diagnostic agrees with `hot_allocation_free`: a call that allocates only on
  cold paths is cold also when its callee drops a value on its hot path, and the allocations in the
  body of a `#[cold]` function are cold. `--ignore-cold` reports and `--ignore-cold --deny-alloc`
  no longer count allocations that `--ignore-cold --assert-alloc-free` passes; a drop on a hot
  path stays a hot `heap_deallocation` (#36).
- `--mode cached` (the default) checks the selected packages in one `cargo check`, as `fast` and
  `deep` do, so it builds with the features that Cargo unifies across the workspace. A member that
  compiles only with a feature that another member enables no longer fails, and the analysis sees
  the code that `cargo check` builds. (#37)
- `std::alloc::alloc` (and `alloc_zeroed`, `realloc`, `dealloc`) and the `Allocator` methods of
  `Global`, as a crate that uses `std` names them, end the walk as allocator calls: a function that
  reaches them (`vec![0; n]`, the growth of a collection) is no longer incomplete through the call
  of `__rust_no_alloc_shim_is_unstable_v2` (#35).
- In a generic body, `ptr::drop_in_place` of `[T]`, `[T; N]` or `T` (also in the `Drop` of
  `SmallVec<[T; N]>`) has no effect when the bounds make `T: Copy`. Otherwise it is an unknown
  through the type parameter (`incomplete_reason: type_parameter`), which the instances resolve,
  not an opaque external call (#42).
- `Arc<[T]>::from(Vec<T>)` and `Rc<[T]>::from(Vec<T>)` are complete: the layout helpers of `Arc`
  and `Rc` use no heap (#41).
- A method of an impl that is generic over lifetimes only has one entry (`S::<'a>::copy`), which
  its calls share: an assertion on it fails once, and `summary`, `diff` and the JSON report count
  it once. A call of a generic function from another generic function adds no entry next to that
  of the definition. An instance of a function that takes a closure of a generic function names that
  closure by its path with the arguments of its parent (`apply::<{closure@parse::<u8>::{closure#0}}>`)
  instead of its span, so such instances no longer share a name. An `--assume-alloc-free` rule
  that named such a closure instance or an `S::<'_>::` instance by its old printed form needs the
  new name from the witness output (#38).
- Witness frames name the items of `alloc`, `core` and `std` by their crate, also when a dependency
  re-exports the crate (`pub extern crate alloc;`, as `smallvec` does):
  `alloc::collections::btree::node::NodeRef`, not `smallvec::alloc::collections::…` (#40).
- The `byte_start` and `byte_end` of a diagnostic's `span` in the JSON report are offsets in its
  file as it is on disk, as those of rustc's JSON diagnostics; they were positions in the
  compiler's source map, which point past the end of every file but the first (#39).
- `diff`: a function that gains an unknown effect is a `became_unknown` regression
  (`complete -> unknown`) even when it already allocated, so `--fail-on-regression` fails on it;
  one that loses its unknown effects but may still allocate is a new `became_complete` improvement
  (`unknown -> complete`). A function gets one kind, and a regression wins over an improvement
  (#52).

## 0.1.0 (2026-12-18)

The first public release.

- `cargo heapguard check`: an interprocedural analysis of the heap effects of each function of a
  crate or workspace, over the MIR of its monomorphic instances, with a witness (the chain of
  calls and source locations) for each allocation. Three modes: `fast`, `cached` (summaries
  between the crates of the workspace) and `deep` (the MIR of every dependency).
- Six lints: `heap_allocation`, `heap_reallocation`, `heap_conditional_allocation`,
  `heap_transitive_allocation`, `heap_unknown_effect` and `heap_deallocation`.
- Abstract interpretation of lengths and capacities of `Vec`, `String` and `VecDeque`, counted
  loops and capacities from runtime values, so a push within the reserved capacity is
  allocation-free.
- Gates: `--assert-alloc-free`, `--assert-alloc-free-prefix`, in-source
  `/// @heapguard:alloc_free` markers and `--deny-alloc`; `--ignore-cold` for the path that
  succeeds; `--assume-alloc-free` for trusted callees, instances and call sites;
  `--closed-world` and `--open-trait` for the traits of the workspace; `--profile release`.
- `inspect`, `summary`, `hotspots` (also as JSON), `diff` (with `--fail-on-regression`) and
  `doctor`; JSON and SARIF 2.1.0 reports; `heapguard.toml`.
- `install.sh` and `install.ps1` install the pinned nightly, `cargo-heapguard`, the lint library,
  the Dylint driver and the agent skill.
- The agent skill `skills/heapguard`, with its evals, also installable as a plugin.

[docs/reference.md](docs/reference.md) lists what the analysis resolves and its limitations.
