//! Layer 2: the semantic models of the standard library collections and allocating calls.
//!
//! A [`SemanticModel`] is one behavior of a call, which [`SemanticModel::evaluate`] gives under
//! the facts of the call ([`CallTypeContext`]). The models live in one submodule for each family
//! of types; the specs ([`model_specs`](crate::model_specs)) name the functions they describe.

mod collections;
mod shared;
mod sync;
mod text;
mod vec;

#[doc(inline)]
pub use collections::CollectionModel;
#[doc(inline)]
pub use shared::SharedModel;
#[doc(inline)]
pub use sync::SyncModel;
#[doc(inline)]
pub use text::TextModel;
#[doc(inline)]
pub use vec::VecModel;

use crate::effects::{EffectSummary, ExtendedEffects, HeapEffects};
use crate::terminals::AllocatorTerminal;
use crate::types::{AbstractPredicate, AbstractSize, AllocationKind};
use bitflags::bitflags;
use serde::{Deserialize, Serialize};

/// Identifies a modeled standard library collection / allocation operation
/// so that abstract interpretation in `heapguard-analysis` can refine it with
/// value/capacity/discriminant state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CollectionOp {
    /// `Vec::new`: never allocates.
    VecNew,
    /// `Vec::with_capacity`: allocates unless the capacity is zero.
    VecWithCapacity,
    /// `Vec::push`: grows when the capacity is exhausted.
    VecPush,
    /// `Vec::push_within_capacity`: never allocates or grows the buffer.
    VecPushWithinCapacity,
    /// `Vec::extend_from_slice`: grows by the slice length.
    VecExtendFromSlice,
    /// `Vec::extend` and `Vec::append`: grows by an unknown iterator or source-vector length.
    VecExtend,
    /// `Vec::resize`: grows to the new length.
    VecResize,
    /// `Vec::reserve`: grows when the spare capacity is short.
    VecReserve,
    /// The `clear` of a `Vec`, `String`, `VecDeque` or hash table: empties the buffer and keeps
    /// it.
    VecClear,
    /// `Vec::pop`: never allocates.
    VecPop,
    /// The `truncate(len)` of a `Vec`, `String` or `VecDeque`: shortens the buffer to `len` items
    /// (bytes of a `String`) and keeps it.
    VecTruncate,
    /// `Vec::clone`: allocates a buffer of the same length.
    VecClone,
    /// `Vec::shrink_to_fit`: may reallocate to a smaller buffer.
    VecShrink,
    /// `vec![elem; n]`: allocates `n` elements.
    VecFromElem,
    /// Zero-allocation buffer transfer or empty non-byte container construction
    /// (`Box<[T]>::into_vec`, `PathBuf::new`, `OsString::new`).
    ZeroAllocMove,
    /// `String::new`: never allocates.
    StringNew,
    /// `String::with_capacity`: allocates unless the capacity is zero.
    StringWithCapacity,
    /// `String::push`: grows when the capacity is exhausted.
    StringPush,
    /// `String::push_str`: grows by the input length.
    StringPushStr,
    /// `String::reserve`: grows when the spare capacity is short.
    StringReserve,
    /// `String::clone`: allocates a buffer of the same length.
    StringClone,
    /// `str::repeat`: allocates the repeated string.
    StringRepeat,
    /// `Box::new`: allocates unless the payload is zero-sized.
    BoxNew,
    /// `Arc::new`: allocates the shared block.
    ArcNew,
    /// `Arc::clone`: bumps the count.
    ArcClone,
    /// `Arc::make_mut`: clones the payload when it is shared.
    ArcMakeMut,
    /// `Rc::new`: allocates the shared block.
    RcNew,
    /// `Rc::clone`: bumps the count.
    RcClone,
    /// `Cow::to_mut`: allocates when the value is borrowed.
    CowToMut,
    /// `Cow::into_owned`: allocates when the value is borrowed.
    CowIntoOwned,
    /// `HashMap::new`: never allocates.
    HashMapNew,
    /// `HashMap::with_capacity` and the other hash tables with a capacity (`http::HeaderMap`):
    /// allocates unless the capacity is zero.
    HashMapWithCapacity,
    /// `HashMap::insert`: grows when the table is full.
    HashMapInsert,
    /// `HashMap::reserve`: grows when the spare capacity is short.
    HashMapReserve,
    /// A probe of a hash table for a key (hashbrown's `RawTableInner::find_inner`): never
    /// allocates and keeps the table.
    HashTableProbe,
    /// The rehash of a hash table (hashbrown's `RawTableInner::reserve_rehash_inner`,
    /// `resize_inner` and `rehash_in_place`): moves the elements into a new table or within the
    /// table.
    HashTableRehash,
    /// `VecDeque::new`: never allocates.
    VecDequeNew,
    /// `VecDeque::with_capacity`: allocates unless the capacity is zero.
    VecDequeWithCapacity,
    /// `VecDeque::push_back` and `push_front`: grow when the capacity is exhausted.
    VecDequePush,
    /// `BTreeMap::new` and `BTreeSet::new`: never allocate.
    BTreeNew,
    /// `BTreeMap::insert` and `BTreeSet::insert`: may allocate a node.
    BTreeInsert,
    /// An I/O, path, environment or process call that allocates its result.
    IoAlloc,
    /// `Iterator::collect`: allocates for an allocating target.
    IterCollect,
    /// `format!` and `fmt::format`: allocates the output string.
    Format,
    /// `ToString::to_string` and other allocating string conversions.
    ToString,
    /// `<[T]>::to_vec` and `to_owned`: allocates a copy.
    SliceToVec,
    /// The growth of a `RawVec`, when the walk enters it.
    RawVecGrow,
    /// `Once::call_once` and `LazyLock::force`: run an initializer at most once; the call itself
    /// never allocates.
    OnceInit,
}

impl CollectionOp {
    /// Whether this operation can shrink length, clear elements, or alter capacity in a way that
    /// is unsound to flatten unconditionally out of a branching counted loop.
    #[must_use]
    pub const fn prevents_branching_loop_collapse(self) -> bool {
        match self {
            Self::VecClear
            | Self::VecPop
            | Self::VecTruncate
            | Self::VecResize
            | Self::VecShrink
            | Self::VecReserve
            | Self::StringReserve
            | Self::HashMapReserve => true,
            Self::VecNew
            | Self::VecWithCapacity
            | Self::VecPush
            | Self::VecPushWithinCapacity
            | Self::VecExtendFromSlice
            | Self::VecExtend
            | Self::VecClone
            | Self::VecFromElem
            | Self::ZeroAllocMove
            | Self::StringNew
            | Self::StringWithCapacity
            | Self::StringPush
            | Self::StringPushStr
            | Self::StringClone
            | Self::StringRepeat
            | Self::BoxNew
            | Self::ArcNew
            | Self::ArcClone
            | Self::ArcMakeMut
            | Self::RcNew
            | Self::RcClone
            | Self::CowToMut
            | Self::CowIntoOwned
            | Self::HashMapNew
            | Self::HashMapWithCapacity
            | Self::HashMapInsert
            | Self::HashTableProbe
            | Self::HashTableRehash
            | Self::VecDequeNew
            | Self::VecDequeWithCapacity
            | Self::VecDequePush
            | Self::BTreeNew
            | Self::BTreeInsert
            | Self::IoAlloc
            | Self::IterCollect
            | Self::Format
            | Self::ToString
            | Self::SliceToVec
            | Self::RawVecGrow
            | Self::OnceInit => false,
        }
    }

    /// The integer argument of this operation that counts its elements, bytes or capacity, when
    /// it takes one: the one table of the argument roles of the operations.
    #[must_use]
    pub const fn count_arg(self) -> Option<CountArg> {
        let (index, role) = match self {
            Self::VecWithCapacity
            | Self::StringWithCapacity
            | Self::VecDequeWithCapacity
            | Self::HashMapWithCapacity => (0, CountRole::Capacity),
            Self::VecFromElem => (1, CountRole::ElementCount),
            Self::VecReserve | Self::StringReserve | Self::HashMapReserve => {
                (1, CountRole::Additional)
            }
            Self::VecExtendFromSlice | Self::StringPushStr => (1, CountRole::BulkLength),
            Self::VecTruncate | Self::VecResize => (1, CountRole::NewLength),
            // `shrink_to(min_capacity)` shares `VecShrink` with `shrink_to_fit`, which takes no
            // count.
            Self::VecNew
            | Self::VecPush
            | Self::VecPushWithinCapacity
            | Self::VecExtend
            | Self::VecClear
            | Self::VecPop
            | Self::VecClone
            | Self::VecShrink
            | Self::ZeroAllocMove
            | Self::StringNew
            | Self::StringPush
            | Self::StringClone
            | Self::StringRepeat
            | Self::BoxNew
            | Self::ArcNew
            | Self::ArcClone
            | Self::ArcMakeMut
            | Self::RcNew
            | Self::RcClone
            | Self::CowToMut
            | Self::CowIntoOwned
            | Self::HashMapNew
            | Self::HashMapInsert
            | Self::HashTableProbe
            | Self::HashTableRehash
            | Self::VecDequeNew
            | Self::VecDequePush
            | Self::BTreeNew
            | Self::BTreeInsert
            | Self::IoAlloc
            | Self::IterCollect
            | Self::Format
            | Self::ToString
            | Self::SliceToVec
            | Self::RawVecGrow
            | Self::OnceInit => return None,
        };
        Some(CountArg { index, role })
    }

    /// The index of the argument that gives the elements of the buffer of a constructor, which
    /// allocates in proportion to it (`with_capacity(n)` -> `0`, `from_elem(x, n)` -> `1`).
    #[must_use]
    pub const fn capacity_arg_index(self) -> Option<usize> {
        match self.count_arg() {
            Some(CountArg {
                index,
                role: CountRole::Capacity | CountRole::ElementCount,
            }) => Some(index),
            Some(CountArg {
                role: CountRole::Additional | CountRole::BulkLength | CountRole::NewLength,
                ..
            })
            | None => None,
        }
    }

    /// The size of one element of the buffer of this operation when the operation fixes it,
    /// whatever its type arguments: one byte for a byte buffer (`String`), and unknown for a hash
    /// table, whose allocation holds control bytes and spare buckets besides the entries, so a
    /// zero-sized key never makes it free. `None` when the element type gives the size.
    #[must_use]
    pub const fn fixed_elem_size(self) -> Option<AbstractSize> {
        match self {
            Self::StringNew
            | Self::StringWithCapacity
            | Self::StringPush
            | Self::StringPushStr
            | Self::StringReserve => Some(AbstractSize::Exact(1)),
            Self::HashMapNew
            | Self::HashMapWithCapacity
            | Self::HashMapInsert
            | Self::HashMapReserve => Some(AbstractSize::Unknown),
            Self::VecNew
            | Self::VecWithCapacity
            | Self::VecPush
            | Self::VecPushWithinCapacity
            | Self::VecExtendFromSlice
            | Self::VecExtend
            | Self::VecResize
            | Self::VecReserve
            | Self::VecClear
            | Self::VecPop
            | Self::VecTruncate
            | Self::VecClone
            | Self::VecShrink
            | Self::VecFromElem
            | Self::ZeroAllocMove
            | Self::StringClone
            | Self::StringRepeat
            | Self::BoxNew
            | Self::ArcNew
            | Self::ArcClone
            | Self::ArcMakeMut
            | Self::RcNew
            | Self::RcClone
            | Self::CowToMut
            | Self::CowIntoOwned
            | Self::HashTableProbe
            | Self::HashTableRehash
            | Self::VecDequeNew
            | Self::VecDequeWithCapacity
            | Self::VecDequePush
            | Self::BTreeNew
            | Self::BTreeInsert
            | Self::IoAlloc
            | Self::IterCollect
            | Self::Format
            | Self::ToString
            | Self::SliceToVec
            | Self::RawVecGrow
            | Self::OnceInit => None,
        }
    }
}

/// What the count argument of a collection operation counts ([`CollectionOp::count_arg`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CountRole {
    /// The capacity of a new collection: `with_capacity(n)`, a constructor without a receiver.
    Capacity,
    /// The elements of a new vector: the `n` of `vec![elem; n]`.
    ElementCount,
    /// The spare capacity that `reserve(additional)` asks for.
    Additional,
    /// The length of what a bulk push appends: the slice of `extend_from_slice`, the string of
    /// `push_str`, whose constant is a string literal.
    BulkLength,
    /// The length that `truncate(len)` and `resize(len, value)` leave.
    NewLength,
}

/// The count argument of a collection operation ([`CollectionOp::count_arg`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CountArg {
    /// Its index among the arguments of the call, where a method takes its receiver first.
    pub index: usize,
    /// What it counts.
    pub role: CountRole,
}

/// Where to extract the cloned element type `T` for [`CompanionKind::ElemClone`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ElemCloneSource {
    /// First generic type parameter (`Vec::clone`, `Box::clone`, `slice::to_vec`, `Arc::make_mut`).
    FirstTypeArg,
    /// Parameter `idx` of the instantiated call signature (`Vec::resize` = 2, `from_elem` = 0).
    InputParam(usize),
    /// Element type `T` of a `&[T]` parameter at `idx` (`Vec::extend_from_slice` = 1).
    InputSliceElem(usize),
}

/// How the effects of the companion call of a modeled call join the call. The walk always adds
/// the companion: its unknowns (a `dyn` call, FFI) join in every case.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CompanionTiming {
    /// All its effects when the model is allocation-free; otherwise the allocation of the model
    /// stands for its allocations (the element clones of `Vec::clone`), and only its unknowns
    /// join.
    IfModelFree,
    /// Also all its effects when abstract interpretation proves the outer call allocation-free
    /// (`Vec::resize`).
    IfProvenFree,
    /// Always: the allocation of the model cannot stand for the companion's. The companion runs
    /// where the model allocates (`Arc::make_mut` clones the shared payload into the block that
    /// it allocates), where the model does not (`Vec::resize` drops the elements that it removes
    /// when it shrinks), or on every call (`collect` drops the iterator that it consumes).
    Always,
}

/// The companion kinds that one model has at most ([`SemanticModelSummary::companions`]): the
/// steps of an iterator, its drop, and the hash of the keys of the items, as `collect` into a
/// `HashMap` makes them.
pub const MAX_COMPANIONS: usize = 3;

/// Describes the user-supplied iterator, closure, or `Clone` companion call invoked internally by
/// a modeled standard-library operation, or the drops of the elements that it removes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum CompanionKind {
    /// No companion user callback or `Clone` call.
    #[default]
    None,
    /// `Iterator::collect`: invokes `<Self as Iterator>::next`.
    IteratorNext,
    /// `FromIterator::from_iter` / `Vec::extend`: invokes `IntoIterator::into_iter` + `Iterator::next`.
    IntoIterNext {
        /// Signature parameter index of the `IntoIterator` input.
        arg_idx: usize,
    },
    /// `Vec::resize_with`: invokes `FnMut::call_mut` on the closure parameter. A
    /// `&mut dyn FnMut` parameter (hashbrown's `RawTableInner::find_inner`) is called through the
    /// trait object, which resolves to the closure that the call site passes.
    FnMutArg {
        /// Signature parameter index of the `FnMut` closure.
        arg_idx: usize,
        /// When the walk adds the call.
        timing: CompanionTiming,
    },
    /// `Once::call_once` and `Once::call_once_force`: invoke `FnOnce::call_once` on the closure
    /// parameter, with the argument tuple of its `FnOnce` bound.
    FnOnceArg {
        /// Signature parameter index of the `FnOnce` closure.
        arg_idx: usize,
    },
    /// `LazyLock::force` and `<LazyLock as Deref>::deref`: invoke the initializer `F` of the
    /// `LazyLock<T, F>` of parameter 0. A `fn() -> T` initializer is the one of the `static` that
    /// the argument points to.
    LazyInit,
    /// hashbrown's rehash (`RawTableInner::reserve_rehash_inner`, `resize_inner`,
    /// `rehash_in_place`): calls the hasher of each element, a `&dyn Fn(&mut RawTableInner, usize)
    /// -> u64` parameter, through the trait object, which resolves to the closure that the call
    /// site passes; while unwinding from a panic of the hasher, `rehash_in_place` calls the drop
    /// function of the elements, an `Option<unsafe fn(*mut u8)>` parameter.
    HashTableRehash {
        /// Signature parameter index of the hasher.
        hasher_arg: usize,
        /// Signature parameter index of the drop function, when the call takes one.
        drop_arg: Option<usize>,
    },
    /// Invokes `<T as Clone>::clone` on the element type.
    ElemClone {
        /// Where to extract `T` from the call instance / signature.
        source: ElemCloneSource,
        /// When the walk adds the call.
        timing: CompanionTiming,
    },
    /// Drops values of the first `type_args` type arguments of the instance: the elements that
    /// the operation removes (`Vec::clear`, `truncate`, the shrink of `Vec::resize`, the entries
    /// `(K, V)` of `HashMap::clear`), or the argument that it does not keep (the key that
    /// `HashMap::insert` gets for a key of the map, the element of `vec![elem; 0]`). The walk adds
    /// the drop of each of these types that needs one, as for the drop of a value: the
    /// destructors that it runs, the drop of a type parameter (`drop(T)`, a condition), and the
    /// free of the heap memory that it owns.
    ElemDrop {
        /// How many type arguments of the instance, from the first, the operation drops values
        /// of.
        type_args: usize,
    },
    /// Drops the iterator `<I as IntoIterator>::IntoIter` of the `IntoIterator` input that the
    /// operation consumes, after its last step, with the items that it did not yield
    /// (`Vec::extend`, `Iterator::collect`, `FromIterator::from_iter`); with `items`, also each
    /// item that it yields (a `String` that `collect` builds from `String`s keeps their bytes, not
    /// them; a `HashMap` drops the key and the old value of a key that it has). The walk adds
    /// these drops as [`CompanionKind::ElemDrop`] does.
    IterDrop {
        /// Signature parameter index of the `IntoIterator` input (`self` of `collect`).
        arg_idx: usize,
        /// The operation drops the items that it takes from the iterator.
        items: bool,
    },
    /// The calls that a hash table, a `HashMap<K, V, S>` or `HashSet<K, S>` that the receiver
    /// points to or that the operation returns (`collect`, `from_iter`), makes on a key:
    /// `<S as BuildHasher>::hash_one(&key)`, which builds a hasher, runs `<K as Hash>::hash` and
    /// finishes the hasher, and with `eq` `<K as PartialEq>::eq`, which compares the key with the
    /// keys of its bucket. A key of a primitive type adds no comparison, and no hash with the
    /// hasher of the standard library; an operation on another type (a `collect` into a
    /// `String`) adds nothing.
    HashKey {
        /// The operation compares the key with the keys of the table (`insert`; `reserve` only
        /// hashes them again).
        eq: bool,
    },
    /// `<K as Ord>::cmp` of the key `K`, the first type argument of the instance, which a B-tree
    /// compares with its keys (`BTreeMap::insert`, `BTreeSet::insert`). A key of a primitive type
    /// adds none.
    OrdKey,
}

impl CompanionKind {
    /// When the walk adds this companion call.
    #[must_use]
    pub const fn timing(self) -> CompanionTiming {
        match self {
            Self::FnMutArg { timing, .. } | Self::ElemClone { timing, .. } => timing,
            // The hasher runs where the rehash allocates the new table; the drops run where the
            // model does not allocate, or after its allocation; a key is hashed or compared on
            // every call.
            Self::HashTableRehash { .. }
            | Self::ElemDrop { .. }
            | Self::IterDrop { .. }
            | Self::HashKey { .. }
            | Self::OrdKey => CompanionTiming::Always,
            Self::None
            | Self::IteratorNext
            | Self::IntoIterNext { .. }
            | Self::FnOnceArg { .. }
            | Self::LazyInit => CompanionTiming::IfModelFree,
        }
    }
}

/// Contextual type/argument facts provided by the compiler extractor (`heapguard-rustc`)
/// when querying a semantic model.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallTypeContext {
    /// Byte size of the primary allocated element / payload type `T` (if known); zero for a
    /// zero-sized type.
    pub elem_size: Option<u64>,
    /// Pretty element type name for symbolic size display (e.g. `Operand`).
    pub elem_type_name: Option<String>,
    /// A `collect` into a `Vec` from an iterator that the in-place iteration of the standard
    /// library takes: its facts when the call is one.
    pub in_place_collect: Option<InPlaceCollect>,
    /// The target container family of `Iterator::collect::<B>()`, when known from the compiler.
    pub collect_target: Option<CollectTarget>,
    /// True when a conversion such as `String::from(Box<str>)` transfers ownership of an
    /// existing buffer without allocating.
    pub zero_alloc_buffer_move: bool,
    /// True when `Cow<'_, B>::to_mut` or `into_owned` is instantiated with a borrowed type `B`
    /// other than the heap-allocating stdlib unsized types (`str`, `[T]`, `Path`, `OsStr`, `CStr`),
    /// so its MIR (`<B as ToOwned>::to_owned`) should be walked instead.
    pub cow_borrowed_is_unmodeled: bool,
    /// The call returns a `HashMap` or a `HashSet` whose hasher is a `RandomState` that it builds
    /// (`new`, `default`, `with_capacity`, `from_iter`, `collect`), not one that it takes
    /// (`with_hasher`).
    pub builds_random_state: bool,
}

impl CallTypeContext {
    /// The size of one element type: zero, its bytes, or `sizeof(T)` by name. An element type
    /// whose layout is unknown (a type parameter) may take bytes, so its size is never zero.
    #[must_use]
    pub fn elem_type_size(&self) -> AbstractSize {
        match (self.elem_size, &self.elem_type_name) {
            (Some(bytes), _) => AbstractSize::from_bytes(bytes),
            (None, Some(ty)) => {
                AbstractSize::Symbolic(std::borrow::Cow::Owned(format!("sizeof({ty})")))
            }
            (None, None) => AbstractSize::Unknown,
        }
    }

    /// The size of one element of the buffer of `op`: the one that `op` fixes
    /// ([`CollectionOp::fixed_elem_size`]), else the one of the element type.
    #[must_use]
    pub fn op_elem_size(&self, op: CollectionOp) -> AbstractSize {
        op.fixed_elem_size()
            .unwrap_or_else(|| self.elem_type_size())
    }
}

/// The target container family of an `Iterator::collect::<B>()` call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CollectTarget {
    /// Collecting into `alloc::vec::Vec<T>`.
    Vec,
    /// Collecting into `String`.
    String,
    /// Collecting into `std::collections::HashMap`.
    HashMap,
    /// Collecting into an unmodeled target (`()`, `Result`, `Option`, custom `FromIterator`, or a
    /// type parameter) whose `FromIterator::from_iter` MIR should be walked instead.
    Unmodeled,
}

/// The facts of a `collect` into a `Vec<U>` from in-place adapters (`map`, `filter`,
/// `enumerate`, `zip`, `take`, ...) over a `vec::IntoIter<T>`: the standard library writes the
/// items into the buffer of the source when the layouts allow it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct InPlaceCollect {
    /// The layout of the source element `T`.
    pub source: ElementLayout,
    /// The layout of the destination element `U`.
    pub dest: ElementLayout,
    /// `InPlaceIterable::MERGE_BY`: the source items that one destination item takes at most,
    /// or `None` when the count overflowed.
    pub merge_by: Option<u64>,
    /// `InPlaceIterable::EXPAND_BY`: the destination items that one source item gives at most,
    /// or `None` when the count overflowed.
    pub expand_by: Option<u64>,
}

/// The size and the alignment of an element type, in bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ElementLayout {
    /// The size.
    pub size: u64,
    /// The alignment.
    pub align: u64,
}

/// Semantic summary produced by Layer 2 stdlib models.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SemanticModelSummary {
    /// The modeled operation.
    pub op: CollectionOp,
    /// The heap effects of the call.
    pub effects: EffectSummary,
    /// The bytes that one allocation takes.
    pub size: AbstractSize,
    /// When the call allocates.
    pub predicate: AbstractPredicate,
    /// Synthetic internal witness frames appended to explain the underlying allocator path
    /// (e.g., `RawVec::grow_one` -> `allocator::allocate`).
    pub witness_tail: &'static [&'static str],
    /// The companion user callbacks, iterator steps, element clones and element drops of this
    /// modeled operation, [`CompanionKind::None`] in the slots that it does not use.
    pub companions: [CompanionKind; MAX_COMPANIONS],
    /// The effects of the call besides the heap: `PANIC` for a call that may allocate or
    /// reallocate, whose capacity overflow panics and whose allocation failure aborts through
    /// `handle_alloc_error`, unless it returns the error (`try_reserve`). The effects of one
    /// function, such as the bounds check of `Vec::remove`, are extended specs of it.
    pub extended: ExtendedEffects,
}

/// Unified lookup result across Layer 1 (allocator terminals) and Layer 2 (semantic models).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelLookup {
    /// A Layer 1 allocator entry point.
    Terminal(AllocatorTerminal),
    /// A Layer 2 standard library model.
    Semantic(SemanticModelSummary),
}

/// A Layer 2 model: one behavior of a call of the standard library (or of a modeled dependency),
/// which [`SemanticModel::evaluate`] gives under the facts of the call. The specs
/// ([`model_specs`](crate::model_specs)) name the functions that each model describes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SemanticModel {
    /// `Vec<T>`, its `RawVec` and `Box<T>`, and the buffer operations that other collections
    /// share with `Vec`.
    Vec(VecModel),
    /// `VecDeque`, the B-trees, the hash tables, `collect` and `to_vec`.
    Collection(CollectionModel),
    /// `String`, `str`, formatting, the allocating I/O, path, environment and process calls,
    /// and the compiler bridge of `proc_macro`.
    Text(TextModel),
    /// `Arc`, `Rc` and `Cow`.
    Shared(SharedModel),
    /// `Once`, `LazyLock` and the creation of threads.
    Sync(SyncModel),
    /// `http::HeaderMap::with_capacity(n)` and `tonic::metadata::MetadataMap::with_capacity(n)`:
    /// allocate the index and entry tables unless `n` is zero, refined at the call like
    /// `HashMap::with_capacity`.
    HeaderMapWithCapacity,
}

bitflags! {
    /// The facts of a call that [`SemanticModel::evaluate`] reads from its [`CallTypeContext`],
    /// so the compiler side computes only those ([`SemanticModel::context_needs`]).
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
    pub struct ContextNeeds: u8 {
        /// The layout of the element type: [`CallTypeContext::elem_size`] and
        /// [`CallTypeContext::elem_type_name`] (also read for the element size of the modeled
        /// call that abstract interpretation refines).
        const ELEM_LAYOUT = 1;
        /// The target family of a `collect`: [`CallTypeContext::collect_target`].
        const COLLECT_TARGET = 1 << 1;
        /// The facts of a `collect` in place: [`CallTypeContext::in_place_collect`].
        const IN_PLACE = 1 << 2;
        /// The move of a buffer into a `String`: [`CallTypeContext::zero_alloc_buffer_move`].
        const BUFFER_MOVE = 1 << 3;
        /// The borrowed type of a `Cow`: [`CallTypeContext::cow_borrowed_is_unmodeled`], and
        /// the layout of the element of a borrowed slice, as [`ContextNeeds::ELEM_LAYOUT`].
        const COW_BORROWED = 1 << 4;
        /// The hasher of a hash table that the call builds:
        /// [`CallTypeContext::builds_random_state`].
        const HASHER = 1 << 5;
    }
}

impl SemanticModel {
    /// The summary of the call under `ctx`; `None` sends the call to the next rule (a summary,
    /// purity or the body): a `Cow` of a borrowed type without a model, or a `collect` into a
    /// target without one.
    #[must_use]
    pub fn evaluate(self, ctx: &CallTypeContext) -> Option<SemanticModelSummary> {
        let call = Call::new(ctx);
        match self {
            Self::Vec(model) => Some(model.evaluate(&call)),
            Self::Collection(model) => model.evaluate(&call),
            Self::Text(model) => Some(model.evaluate(&call)),
            Self::Shared(model) => model.evaluate(&call),
            Self::Sync(model) => Some(model.evaluate()),
            Self::HeaderMapWithCapacity => Some(call.with_capacity(
                CollectionOp::HashMapWithCapacity,
                &["http::HeaderMap::try_with_capacity", "allocator::allocate"],
            )),
        }
    }

    /// The facts of the call that [`SemanticModel::evaluate`] and the walk read for this model.
    #[must_use]
    pub const fn context_needs(self) -> ContextNeeds {
        match self {
            Self::Vec(model) => model.context_needs(),
            Self::Collection(model) => model.context_needs(),
            Self::Text(model) => model.context_needs(),
            Self::Shared(model) => model.context_needs(),
            Self::Sync(_) => ContextNeeds::ELEM_LAYOUT,
            // A crate outside the sysroot: the walk builds no facts for it.
            Self::HeaderMapWithCapacity => ContextNeeds::empty(),
        }
    }
}

/// The facts of one call that a model reads.
pub(crate) struct Call<'a> {
    /// The facts of the call.
    ctx: &'a CallTypeContext,
    /// The element type is zero-sized.
    zst: bool,
}

impl<'a> Call<'a> {
    /// The facts of a call under `ctx`.
    const fn new(ctx: &'a CallTypeContext) -> Self {
        Self {
            ctx,
            zst: matches!(ctx.elem_size, Some(0)),
        }
    }

    /// Unified `with_capacity` model for `Vec`, `String`, `VecDeque`, and `HashMap`/`HashSet`:
    /// free for zero-sized elements. The walk refines a constant capacity at the call.
    fn with_capacity(
        &self,
        op: CollectionOp,
        via: &'static [&'static str],
    ) -> SemanticModelSummary {
        let elem_size = self.ctx.op_elem_size(op);
        if elem_size == AbstractSize::Zero {
            return SemanticModelSummary::free(op);
        }
        SemanticModelSummary::conditional_alloc(op, elem_size, AbstractPredicate::NonZeroCapacity)
            .via(via)
    }

    /// Unified `reserve` model for `Vec`, `String`, `VecDeque`, and `HashMap`/`HashSet`: free
    /// for zero-sized elements.
    fn reserve(&self, op: CollectionOp, via: &'static [&'static str]) -> SemanticModelSummary {
        let elem_size = self.ctx.op_elem_size(op);
        if elem_size == AbstractSize::Zero {
            return SemanticModelSummary::free(op);
        }
        SemanticModelSummary::conditional_grow(op, elem_size, AbstractPredicate::CapacityExhausted)
            .via(via)
    }

    /// The growth of a buffer by one or more elements of the element type, which grows when the
    /// capacity is exhausted, through `via`: free for zero-sized elements.
    fn grow(&self, op: CollectionOp, via: &'static [&'static str]) -> SemanticModelSummary {
        if self.zst {
            return SemanticModelSummary::free(op);
        }
        SemanticModelSummary::conditional_grow(
            op,
            self.ctx.elem_type_size(),
            AbstractPredicate::CapacityExhausted,
        )
        .via(via)
    }

    /// Unified `shrink_to_fit` / `shrink_to` model for `Vec` and `VecDeque`.
    fn shrink(&self, op: CollectionOp) -> SemanticModelSummary {
        if self.zst {
            return SemanticModelSummary::free(op);
        }
        SemanticModelSummary::new(
            op,
            EffectSummary::conditional(HeapEffects::REALLOCATE | HeapEffects::DEALLOCATE),
            AbstractSize::Unknown,
            AbstractPredicate::CapacityExhausted,
        )
        .via(&["RawVec::shrink", "allocator::reallocate"])
    }
}

impl SemanticModelSummary {
    /// How the call allocates: the classification of its effects.
    #[must_use]
    pub const fn allocation_kind(&self) -> AllocationKind {
        self.effects.classify(false)
    }

    /// A model without internal witness frames or a companion.
    const fn new(
        op: CollectionOp,
        effects: EffectSummary,
        size: AbstractSize,
        predicate: AbstractPredicate,
    ) -> Self {
        let extended = if effects
            .may
            .intersects(HeapEffects::ALLOCATE.union(HeapEffects::REALLOCATE))
        {
            ExtendedEffects::PANIC
        } else {
            ExtendedEffects::empty()
        };
        Self {
            op,
            effects,
            size,
            predicate,
            witness_tail: &[],
            companions: [CompanionKind::None; MAX_COMPANIONS],
            extended,
        }
    }

    /// The model of a call that builds the `RandomState` of its table when `ctx` says so
    /// ([`CallTypeContext::builds_random_state`]): its keys are a thread local whose first use
    /// on a thread reads the random keys of the system (from `/dev/urandom` without the system
    /// call), and whose access panics once the thread local is destroyed.
    fn with_hasher_of(mut self, ctx: &CallTypeContext) -> Self {
        if ctx.builds_random_state {
            self.extended |= ExtendedEffects::IO
                .union(ExtendedEffects::BLOCKING)
                .union(ExtendedEffects::PANIC);
        }
        self
    }

    /// The model of a call that may also free a buffer when it allocates: the old table of a
    /// rehash, the old block of `Arc::make_mut`, a temporary C string of an I/O call.
    const fn frees_buffer(mut self) -> Self {
        if self
            .effects
            .may
            .intersects(HeapEffects::ALLOCATE.union(HeapEffects::REALLOCATE))
        {
            self.effects.may = self.effects.may.union(HeapEffects::DEALLOCATE);
        }
        self
    }

    /// The model of a call that returns the failure of its allocation (`try_reserve`,
    /// `Box::try_new`) instead of panicking.
    const fn fallible(mut self) -> Self {
        self.extended = self.extended.difference(ExtendedEffects::PANIC);
        self
    }

    /// Provably allocation-free model (`EffectSummary::bottom()`).
    const fn free(op: CollectionOp) -> Self {
        Self::new(
            op,
            EffectSummary::bottom(),
            AbstractSize::Zero,
            AbstractPredicate::Never,
        )
    }

    /// Definite single heap allocation.
    const fn definite_alloc(op: CollectionOp, size: AbstractSize) -> Self {
        Self::new(
            op,
            EffectSummary::definite(HeapEffects::ALLOCATE),
            size,
            AbstractPredicate::Always,
        )
    }

    /// Conditional allocation (`ALLOCATE` only, at most once).
    const fn conditional_alloc(
        op: CollectionOp,
        size: AbstractSize,
        predicate: AbstractPredicate,
    ) -> Self {
        Self::new(
            op,
            EffectSummary::conditional(HeapEffects::ALLOCATE),
            size,
            predicate,
        )
    }

    /// Conditional growth (`ALLOCATE | REALLOCATE`, at most once).
    const fn conditional_grow(
        op: CollectionOp,
        size: AbstractSize,
        predicate: AbstractPredicate,
    ) -> Self {
        Self::new(
            op,
            EffectSummary::conditional(HeapEffects::ALLOCATE.union(HeapEffects::REALLOCATE)),
            size,
            predicate,
        )
    }

    /// The internal frames that explain the allocator path, such as `RawVec::grow_one`.
    fn via(mut self, frames: &'static [&'static str]) -> Self {
        self.witness_tail = frames;
        self
    }

    /// Adds a companion user callback / iterator / `Clone` / drop contract of this operation, in
    /// the first free slot of [`Self::companions`].
    fn with_companion(mut self, companion: CompanionKind) -> Self {
        let slot = self
            .companions
            .iter_mut()
            .find(|slot| **slot == CompanionKind::None);
        debug_assert!(
            slot.is_some(),
            "a model has at most `MAX_COMPANIONS` companions"
        );
        if let Some(slot) = slot {
            *slot = companion;
        }
        self
    }
}
