//! Layer 2: the semantic models of the standard library collections and allocating calls.
//!
//! [`ModelRegistry`] answers a path with an allocator terminal (Layer 1) or a model of this
//! layer. The models live in one submodule for each family of types.

mod collections;
mod shared;
mod text;
mod vec;

use crate::effects::EffectSummary;
use crate::terminals::{
    AllocatorTerminal, match_allocator_terminal_normalized, match_link_symbol, normalize_def_path,
    normalize_def_path_cow,
};
use crate::types::{AbstractCount, AbstractPredicate, AbstractSize, AllocationKind};
use serde::{Deserialize, Serialize};

/// Distinguishes genuine Rust standard-library semantic guarantees from
/// implementation-specific behavior (Section 6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ModelGuarantee {
    /// Guaranteed by the Rust standard library specification (e.g., `Vec::new()` never allocates).
    SemanticGuarantee,
    /// True of the current standard library implementation, though not strictly guaranteed forever.
    ImplementationSpecific,
}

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
    /// `Vec::extend_from_slice`: grows by the slice length.
    VecExtendFromSlice,
    /// `Vec::extend` and `Vec::append`: grows by an unknown iterator or source-vector length.
    VecExtend,
    /// `Vec::resize`: grows to the new length.
    VecResize,
    /// `Vec::reserve`: grows when the spare capacity is short.
    VecReserve,
    /// `Vec::clear`: keeps the buffer.
    VecClear,
    /// `Vec::pop`: never allocates.
    VecPop,
    /// `Vec::truncate`: keeps the buffer.
    VecTruncate,
    /// `Vec::clone`: allocates a buffer of the same length.
    VecClone,
    /// `Vec::shrink_to_fit`: may reallocate to a smaller buffer.
    VecShrink,
    /// `vec![elem; n]`: allocates `n` elements.
    VecFromElem,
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
    /// `String::clear`: keeps the buffer.
    StringClear,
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
    /// `HashMap::with_capacity`: allocates unless the capacity is zero.
    HashMapWithCapacity,
    /// `HashMap::insert`: grows when the table is full.
    HashMapInsert,
    /// `HashMap::reserve`: grows when the spare capacity is short.
    HashMapReserve,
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
}

/// Contextual type/argument facts provided by the compiler extractor (`heapguard-rustc`)
/// when querying a semantic model.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallTypeContext {
    /// Byte size of the primary allocated element / payload type `T` (if known).
    pub elem_size: Option<u64>,
    /// True if the primary allocated type `T` is a zero-sized type (ZST).
    pub is_elem_zst: Option<bool>,
    /// Known constant capacity / length argument (e.g. `128` in `Vec::with_capacity(128)`).
    pub const_capacity_arg: Option<u64>,
    /// True if a custom (non-`Global`) allocator type parameter is in use.
    pub has_custom_allocator: bool,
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
}

/// The target container family of an `Iterator::collect::<B>()` call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CollectTarget {
    /// Collecting into `alloc::vec::Vec<T>`.
    Vec,
    /// Collecting into another modeled allocating standard-library collection (`String`, `HashMap`, ...).
    OtherModeled,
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
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SemanticModelSummary {
    /// The normalized path that the model matched.
    pub canonical_path: String,
    /// The modeled operation.
    pub op: CollectionOp,
    /// The heap effects of the call.
    pub effects: EffectSummary,
    /// How the call allocates.
    pub kind: AllocationKind,
    /// The bytes that one allocation takes.
    pub size: AbstractSize,
    /// When the call allocates.
    pub predicate: AbstractPredicate,
    /// How many allocations one call makes.
    pub count: AbstractCount,
    /// Whether the standard library guarantees the model.
    pub guarantee: ModelGuarantee,
    /// The standard library version that the models describe.
    pub stdlib_version: String,
    /// Synthetic internal witness frames appended to explain the underlying allocator path
    /// (e.g., `RawVec::grow_one` -> `allocator::allocate`).
    pub witness_tail: Vec<String>,
}

/// Unified lookup result across Layer 1 (allocator terminals) and Layer 2 (semantic models).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelLookup {
    /// A Layer 1 allocator entry point.
    Terminal(AllocatorTerminal),
    /// A Layer 2 standard library model.
    Semantic(SemanticModelSummary),
}

/// Registry of Layer 1 allocator terminals and Layer 2 stdlib semantic models.
#[derive(Debug, Clone)]
pub struct ModelRegistry {
    /// The standard library version that the models describe.
    pub stdlib_version: String,
    /// The normalized paths of the user's allocator functions.
    pub custom_allocators: Vec<String>,
}

impl Default for ModelRegistry {
    fn default() -> Self {
        Self {
            stdlib_version: "std-1.x".to_owned(),
            custom_allocators: Vec::new(),
        }
    }
}

impl ModelRegistry {
    /// A registry for `stdlib_version` with the user's allocator functions.
    #[must_use]
    pub fn new(stdlib_version: impl Into<String>, custom_allocators: Vec<String>) -> Self {
        let custom_allocators = custom_allocators
            .into_iter()
            .map(|c| normalize_def_path(&c))
            .collect();
        Self {
            stdlib_version: stdlib_version.into(),
            custom_allocators,
        }
    }

    /// Look up a function path (and optional link symbol) in Layer 1 terminals and Layer 2 models.
    #[must_use]
    pub fn lookup(
        &self,
        def_path: &str,
        link_symbol: Option<&str>,
        ctx: &CallTypeContext,
    ) -> Option<ModelLookup> {
        if let Some(terminal) = link_symbol.and_then(match_link_symbol) {
            return Some(ModelLookup::Terminal(terminal));
        }
        if let Some(terminal) = match_link_symbol(def_path) {
            return Some(ModelLookup::Terminal(terminal));
        }

        let norm = normalize_def_path_cow(def_path);
        if let Some(terminal) = match_allocator_terminal_normalized(&norm, &self.custom_allocators)
        {
            return Some(ModelLookup::Terminal(terminal));
        }

        self.model_of(def_path, &norm, ctx)
            .map(ModelLookup::Semantic)
    }

    /// Look up only Layer 2 semantic models.
    #[must_use]
    pub fn match_stdlib_model(
        &self,
        def_path: &str,
        ctx: &CallTypeContext,
    ) -> Option<SemanticModelSummary> {
        let norm = normalize_def_path_cow(def_path);
        self.model_of(def_path, &norm, ctx)
    }

    /// The model of `def_path`, whose normalized form is `norm`.
    fn model_of(
        &self,
        def_path: &str,
        norm: &str,
        ctx: &CallTypeContext,
    ) -> Option<SemanticModelSummary> {
        let query = Query {
            def_path,
            norm,
            ctx,
            zst: ctx.is_elem_zst.unwrap_or(ctx.elem_size == Some(0)),
            stdlib_version: &self.stdlib_version,
        };
        query
            .vec()
            .or_else(|| query.vec_from_input())
            .or_else(|| query.raw_vec())
            .or_else(|| query.boxed())
            .or_else(|| query.string())
            .or_else(|| query.shared())
            .or_else(|| query.collections())
            .or_else(|| query.text())
            .or_else(|| query.cow())
            .or_else(|| query.hash_maps())
            .or_else(|| query.collect())
            .or_else(|| query.slice_to_vec())
    }
}

/// One lookup of a Layer 2 model: the path in both forms and the facts of the call.
struct Query<'a> {
    /// The path as the compiler printed it.
    def_path: &'a str,
    /// The path of [`normalize_def_path`].
    norm: &'a str,
    /// The facts of the call.
    ctx: &'a CallTypeContext,
    /// The element type is zero-sized.
    zst: bool,
    /// The standard library version of the registry.
    stdlib_version: &'a str,
}

impl Query<'_> {
    /// The size of one element: zero, its bytes, or `sizeof(T)` by name.
    fn elem_size(&self) -> AbstractSize {
        match (self.zst, self.ctx.elem_size) {
            (true, _) => AbstractSize::Zero,
            (false, Some(bytes)) => AbstractSize::from_bytes(bytes),
            (false, None) => match &self.ctx.elem_type_name {
                Some(ty) => AbstractSize::Symbolic(format!("sizeof({ty})")),
                None => AbstractSize::Unknown,
            },
        }
    }

    /// A model that the standard library guarantees, with no internal witness frames.
    fn model(
        &self,
        op: CollectionOp,
        effects: EffectSummary,
        kind: AllocationKind,
        size: AbstractSize,
        predicate: AbstractPredicate,
        count: AbstractCount,
    ) -> SemanticModelSummary {
        SemanticModelSummary {
            canonical_path: self.norm.to_owned(),
            op,
            effects,
            kind,
            size,
            predicate,
            count,
            guarantee: ModelGuarantee::SemanticGuarantee,
            stdlib_version: self.stdlib_version.to_owned(),
            witness_tail: Vec::new(),
        }
    }
}

impl SemanticModelSummary {
    /// The model holds for the current implementation only.
    fn implementation_specific(mut self) -> Self {
        self.guarantee = ModelGuarantee::ImplementationSpecific;
        self
    }

    /// The internal frames that explain the allocator path, such as `RawVec::grow_one`.
    fn via(mut self, frames: &[&str]) -> Self {
        self.witness_tail = frames.iter().map(|frame| (*frame).to_owned()).collect();
        self
    }
}
