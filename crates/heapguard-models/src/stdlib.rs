use crate::effects::{EffectSummary, HeapEffects};
use crate::terminals::{
    AllocatorTerminal, match_allocator_terminal_normalized, match_link_symbol, normalize_def_path,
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
    VecNew,
    VecWithCapacity,
    VecPush,
    VecExtendFromSlice,
    VecResize,
    VecReserve,
    VecClear,
    VecPop,
    VecTruncate,
    VecClone,
    VecShrink,
    VecFromElem,
    StringNew,
    StringWithCapacity,
    StringPush,
    StringPushStr,
    StringReserve,
    StringClone,
    StringClear,
    StringRepeat,
    BoxNew,
    ArcNew,
    ArcClone,
    ArcMakeMut,
    RcNew,
    RcClone,
    CowToMut,
    CowIntoOwned,
    HashMapNew,
    HashMapWithCapacity,
    HashMapInsert,
    HashMapReserve,
    VecDequeNew,
    VecDequeWithCapacity,
    VecDequePush,
    BTreeNew,
    BTreeInsert,
    IoAlloc,
    IterCollect,
    Format,
    ToString,
    SliceToVec,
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
}

/// Semantic summary produced by Layer 2 stdlib models.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SemanticModelSummary {
    pub canonical_path: String,
    pub op: CollectionOp,
    pub effects: EffectSummary,
    pub kind: AllocationKind,
    pub size: AbstractSize,
    pub predicate: AbstractPredicate,
    pub count: AbstractCount,
    pub guarantee: ModelGuarantee,
    pub stdlib_version: String,
    /// Synthetic internal witness frames appended to explain the underlying allocator path
    /// (e.g., `RawVec::grow_one` -> `allocator::allocate`).
    pub witness_tail: Vec<String>,
}

/// Unified lookup result across Layer 1 (allocator terminals) and Layer 2 (semantic models).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelLookup {
    Terminal(AllocatorTerminal),
    Semantic(SemanticModelSummary),
}

/// Registry of Layer 1 allocator terminals and Layer 2 stdlib semantic models.
#[derive(Debug, Clone)]
pub struct ModelRegistry {
    pub stdlib_version: String,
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
        if let Some(sym) = link_symbol {
            if let Some(terminal) = match_link_symbol(sym) {
                return Some(ModelLookup::Terminal(terminal));
            }
        }
        if let Some(terminal) = match_link_symbol(def_path) {
            return Some(ModelLookup::Terminal(terminal));
        }

        let norm = normalize_def_path(def_path);
        if let Some(terminal) =
            match_allocator_terminal_normalized(&norm, &self.custom_allocators)
        {
            return Some(ModelLookup::Terminal(terminal));
        }

        self.match_stdlib_model_normalized(def_path, &norm, ctx)
            .map(ModelLookup::Semantic)
    }

    /// Look up only Layer 2 semantic models.
    #[must_use]
    pub fn match_stdlib_model(
        &self,
        def_path: &str,
        ctx: &CallTypeContext,
    ) -> Option<SemanticModelSummary> {
        let norm = normalize_def_path(def_path);
        self.match_stdlib_model_normalized(def_path, &norm, ctx)
    }

    /// Look up only Layer 2 semantic models given an already-normalized def-path.
    #[must_use]
    pub fn match_stdlib_model_normalized(
        &self,
        def_path: &str,
        norm: &str,
        ctx: &CallTypeContext,
    ) -> Option<SemanticModelSummary> {
        let zst = ctx.is_elem_zst.unwrap_or_else(|| ctx.elem_size == Some(0));
        let elem_size = || match (zst, ctx.elem_size) {
            (true, _) => AbstractSize::Zero,
            (false, Some(bytes)) => AbstractSize::from_bytes(bytes),
            (false, None) => match &ctx.elem_type_name {
                Some(ty) => AbstractSize::Symbolic(format!("sizeof({ty})")),
                None => AbstractSize::Unknown,
            },
        };

        let make = |op: CollectionOp,
                    effects: EffectSummary,
                    kind: AllocationKind,
                    size: AbstractSize,
                    predicate: AbstractPredicate,
                    count: AbstractCount,
                    guarantee: ModelGuarantee,
                    witness_tail: &[&str]| {
            SemanticModelSummary {
                canonical_path: norm.to_owned(),
                op,
                effects,
                kind,
                size,
                predicate,
                count,
                guarantee,
                stdlib_version: self.stdlib_version.clone(),
                witness_tail: witness_tail.iter().map(|s| (*s).to_owned()).collect(),
            }
        };

        // --- Vec<T> ---
        if matches!(
            norm,
            "alloc::vec::Vec::new" | "alloc::vec::Vec::new_in" | "alloc::vec::Vec::default"
        ) {
            return Some(make(
                CollectionOp::VecNew,
                EffectSummary::bottom(),
                AllocationKind::Direct,
                AbstractSize::Zero,
                AbstractPredicate::Never,
                AbstractCount::Zero,
                ModelGuarantee::SemanticGuarantee,
                &[],
            ));
        }

        if matches!(
            norm,
            "alloc::vec::Vec::with_capacity" | "alloc::vec::Vec::with_capacity_in"
        ) {
            if zst || ctx.const_capacity_arg == Some(0) {
                return Some(make(
                    CollectionOp::VecWithCapacity,
                    EffectSummary::bottom(),
                    AllocationKind::Direct,
                    AbstractSize::Zero,
                    AbstractPredicate::Never,
                    AbstractCount::Zero,
                    ModelGuarantee::SemanticGuarantee,
                    &[],
                ));
            }
            if let Some(cap) = ctx.const_capacity_arg {
                return Some(make(
                    CollectionOp::VecWithCapacity,
                    EffectSummary::definite(HeapEffects::ALLOCATE),
                    AllocationKind::Direct,
                    elem_size().mul_const(cap),
                    AbstractPredicate::Always,
                    AbstractCount::One,
                    ModelGuarantee::SemanticGuarantee,
                    &["RawVec::with_capacity_in", "allocator::allocate"],
                ));
            }
            return Some(make(
                CollectionOp::VecWithCapacity,
                EffectSummary::conditional(HeapEffects::ALLOCATE),
                AllocationKind::Conditional,
                elem_size(),
                AbstractPredicate::NonZeroCapacity,
                AbstractCount::Bounded { min: 0, max: 1 },
                ModelGuarantee::SemanticGuarantee,
                &["RawVec::with_capacity_in", "allocator::allocate"],
            ));
        }

        if matches!(
            norm,
            "alloc::vec::Vec::push"
                | "alloc::vec::Vec::push_mut"
                | "alloc::vec::Vec::push_within_capacity"
        ) {
            if zst || norm.ends_with("push_within_capacity") {
                return Some(make(
                    CollectionOp::VecPush,
                    EffectSummary::bottom(),
                    AllocationKind::Direct,
                    AbstractSize::Zero,
                    AbstractPredicate::Never,
                    AbstractCount::Zero,
                    ModelGuarantee::SemanticGuarantee,
                    &[],
                ));
            }
            return Some(make(
                CollectionOp::VecPush,
                EffectSummary::conditional(HeapEffects::ALLOCATE | HeapEffects::REALLOCATE),
                AllocationKind::Conditional,
                elem_size(),
                AbstractPredicate::CapacityExhausted,
                AbstractCount::Bounded { min: 0, max: 1 },
                ModelGuarantee::SemanticGuarantee,
                &["RawVec::grow_one", "allocator::allocate"],
            ));
        }

        if matches!(
            norm,
            "alloc::vec::Vec::reserve" | "alloc::vec::Vec::reserve_exact"
        ) {
            if zst || ctx.const_capacity_arg == Some(0) {
                return Some(make(
                    CollectionOp::VecReserve,
                    EffectSummary::bottom(),
                    AllocationKind::Direct,
                    AbstractSize::Zero,
                    AbstractPredicate::Never,
                    AbstractCount::Zero,
                    ModelGuarantee::SemanticGuarantee,
                    &[],
                ));
            }
            return Some(make(
                CollectionOp::VecReserve,
                EffectSummary::conditional(HeapEffects::ALLOCATE | HeapEffects::REALLOCATE),
                AllocationKind::Conditional,
                elem_size(),
                AbstractPredicate::CapacityExhausted,
                AbstractCount::Bounded { min: 0, max: 1 },
                ModelGuarantee::SemanticGuarantee,
                &["RawVec::reserve", "allocator::allocate"],
            ));
        }

        if norm == "alloc::vec::Vec::clear" || norm == "alloc::vec::Vec::truncate" {
            let op = if norm.ends_with("truncate") {
                CollectionOp::VecTruncate
            } else {
                CollectionOp::VecClear
            };
            return Some(make(
                op,
                EffectSummary::bottom(),
                AllocationKind::Direct,
                AbstractSize::Zero,
                AbstractPredicate::Never,
                AbstractCount::Zero,
                ModelGuarantee::SemanticGuarantee,
                &[],
            ));
        }

        if matches!(
            norm,
            "alloc::vec::Vec::pop" | "alloc::vec::Vec::swap_remove" | "alloc::vec::Vec::remove"
        ) {
            return Some(make(
                CollectionOp::VecPop,
                EffectSummary::bottom(),
                AllocationKind::Direct,
                AbstractSize::Zero,
                AbstractPredicate::Never,
                AbstractCount::Zero,
                ModelGuarantee::SemanticGuarantee,
                &[],
            ));
        }

        if matches!(
            norm,
            "alloc::vec::Vec::extend_from_slice"
                | "alloc::vec::Vec::extend"
                | "alloc::vec::Vec::append"
                | "alloc::vec::Vec::insert"
        ) {
            if zst {
                return Some(make(
                    CollectionOp::VecExtendFromSlice,
                    EffectSummary::bottom(),
                    AllocationKind::Direct,
                    AbstractSize::Zero,
                    AbstractPredicate::Never,
                    AbstractCount::Zero,
                    ModelGuarantee::SemanticGuarantee,
                    &[],
                ));
            }
            return Some(make(
                CollectionOp::VecExtendFromSlice,
                EffectSummary::conditional(HeapEffects::ALLOCATE | HeapEffects::REALLOCATE),
                AllocationKind::Conditional,
                elem_size(),
                AbstractPredicate::CapacityExhausted,
                AbstractCount::Bounded { min: 0, max: 1 },
                ModelGuarantee::SemanticGuarantee,
                &["RawVec::reserve", "allocator::allocate"],
            ));
        }

        if matches!(
            norm,
            "alloc::vec::Vec::resize" | "alloc::vec::Vec::resize_with"
        ) {
            if zst {
                return Some(make(
                    CollectionOp::VecResize,
                    EffectSummary::bottom(),
                    AllocationKind::Direct,
                    AbstractSize::Zero,
                    AbstractPredicate::Never,
                    AbstractCount::Zero,
                    ModelGuarantee::SemanticGuarantee,
                    &[],
                ));
            }
            return Some(make(
                CollectionOp::VecResize,
                EffectSummary::conditional(HeapEffects::ALLOCATE | HeapEffects::REALLOCATE),
                AllocationKind::Conditional,
                elem_size(),
                AbstractPredicate::CapacityExhausted,
                AbstractCount::Bounded { min: 0, max: 1 },
                ModelGuarantee::SemanticGuarantee,
                &["RawVec::reserve", "allocator::allocate"],
            ));
        }

        if matches!(
            norm,
            "alloc::vec::Vec::shrink_to_fit" | "alloc::vec::Vec::shrink_to"
        ) {
            return Some(make(
                CollectionOp::VecShrink,
                EffectSummary::conditional(HeapEffects::REALLOCATE | HeapEffects::DEALLOCATE),
                AllocationKind::Reallocation,
                AbstractSize::Unknown,
                AbstractPredicate::CapacityExhausted,
                AbstractCount::Bounded { min: 0, max: 1 },
                ModelGuarantee::ImplementationSpecific,
                &["RawVec::shrink", "allocator::reallocate"],
            ));
        }

        if norm == "alloc::vec::Vec::clone" {
            if zst {
                return Some(make(
                    CollectionOp::VecClone,
                    EffectSummary::bottom(),
                    AllocationKind::Direct,
                    AbstractSize::Zero,
                    AbstractPredicate::Never,
                    AbstractCount::Zero,
                    ModelGuarantee::SemanticGuarantee,
                    &[],
                ));
            }
            return Some(make(
                CollectionOp::VecClone,
                EffectSummary::conditional(HeapEffects::ALLOCATE),
                AllocationKind::Conditional,
                elem_size(),
                AbstractPredicate::NonEmptyInput,
                AbstractCount::Bounded { min: 0, max: 1 },
                ModelGuarantee::SemanticGuarantee,
                &["RawVec::with_capacity_in", "allocator::allocate"],
            ));
        }

        if matches!(
            norm,
            "alloc::vec::from_elem"
                | "alloc::slice::into_vec"
                | "alloc::slice::hack::into_vec"
        ) {
            if zst || ctx.const_capacity_arg == Some(0) {
                return Some(make(
                    CollectionOp::VecFromElem,
                    EffectSummary::bottom(),
                    AllocationKind::Direct,
                    AbstractSize::Zero,
                    AbstractPredicate::Never,
                    AbstractCount::Zero,
                    ModelGuarantee::SemanticGuarantee,
                    &[],
                ));
            }
            let size = ctx
                .const_capacity_arg
                .map_or_else(elem_size, |n| elem_size().mul_const(n));
            let (effects, kind, predicate) = if ctx.const_capacity_arg.is_some() {
                (
                    EffectSummary::definite(HeapEffects::ALLOCATE),
                    AllocationKind::Direct,
                    AbstractPredicate::Always,
                )
            } else {
                (
                    EffectSummary::conditional(HeapEffects::ALLOCATE),
                    AllocationKind::Conditional,
                    AbstractPredicate::InputDependent,
                )
            };
            return Some(make(
                CollectionOp::VecFromElem,
                effects,
                kind,
                size,
                predicate,
                AbstractCount::One,
                ModelGuarantee::SemanticGuarantee,
                &["allocator::allocate"],
            ));
        }

        // --- RawVec internals (when MIR traverses into RawVec) ---
        if norm.starts_with("alloc::raw_vec::RawVec")
            && (norm.ends_with("::grow_one")
                || norm.ends_with("::grow_amortized")
                || norm.ends_with("::grow_exact")
                || norm.ends_with("::reserve")
                || norm.ends_with("::reserve_exact")
                || norm.ends_with("::reserve_for_push")
                || norm.ends_with("::with_capacity_in")
                || norm.ends_with("::allocate_in"))
        {
            if zst {
                return Some(make(
                    CollectionOp::RawVecGrow,
                    EffectSummary::bottom(),
                    AllocationKind::Direct,
                    AbstractSize::Zero,
                    AbstractPredicate::Never,
                    AbstractCount::Zero,
                    ModelGuarantee::ImplementationSpecific,
                    &[],
                ));
            }
            return Some(make(
                CollectionOp::RawVecGrow,
                EffectSummary::conditional(HeapEffects::ALLOCATE | HeapEffects::REALLOCATE),
                AllocationKind::Conditional,
                elem_size(),
                AbstractPredicate::CapacityExhausted,
                AbstractCount::Bounded { min: 0, max: 1 },
                ModelGuarantee::ImplementationSpecific,
                &["allocator::allocate"],
            ));
        }

        // --- Box<T> ---
        if matches!(
            norm,
            "alloc::boxed::Box::new"
                | "alloc::boxed::Box::new_in"
                | "alloc::boxed::Box::new_uninit"
                | "alloc::boxed::Box::new_uninit_in"
                | "alloc::boxed::Box::new_zeroed"
                | "alloc::boxed::Box::new_zeroed_in"
                | "alloc::boxed::Box::try_new"
                | "alloc::boxed::Box::try_new_uninit_in"
        ) {
            if zst {
                return Some(make(
                    CollectionOp::BoxNew,
                    EffectSummary::bottom(),
                    AllocationKind::Direct,
                    AbstractSize::Zero,
                    AbstractPredicate::Never,
                    AbstractCount::Zero,
                    ModelGuarantee::SemanticGuarantee,
                    &[],
                ));
            }
            return Some(make(
                CollectionOp::BoxNew,
                EffectSummary::definite(HeapEffects::ALLOCATE),
                AllocationKind::Direct,
                elem_size(),
                AbstractPredicate::Always,
                AbstractCount::One,
                ModelGuarantee::SemanticGuarantee,
                &["alloc::alloc::exchange_malloc", "allocator::allocate"],
            ));
        }

        if norm == "alloc::boxed::Box::clone"
            || (norm.ends_with("::clone") && norm.contains("Box"))
        {
            if zst {
                return Some(make(
                    CollectionOp::BoxNew,
                    EffectSummary::bottom(),
                    AllocationKind::Direct,
                    AbstractSize::Zero,
                    AbstractPredicate::Never,
                    AbstractCount::Zero,
                    ModelGuarantee::SemanticGuarantee,
                    &[],
                ));
            }
            return Some(make(
                CollectionOp::BoxNew,
                EffectSummary::definite(HeapEffects::ALLOCATE),
                AllocationKind::Direct,
                elem_size(),
                AbstractPredicate::Always,
                AbstractCount::One,
                ModelGuarantee::SemanticGuarantee,
                &["alloc::boxed::Box::new", "allocator::allocate"],
            ));
        }

        // --- String ---
        if matches!(
            norm,
            "alloc::string::String::new" | "alloc::string::String::default"
        ) {
            return Some(make(
                CollectionOp::StringNew,
                EffectSummary::bottom(),
                AllocationKind::Direct,
                AbstractSize::Zero,
                AbstractPredicate::Never,
                AbstractCount::Zero,
                ModelGuarantee::SemanticGuarantee,
                &[],
            ));
        }

        if norm == "alloc::string::String::with_capacity" {
            if ctx.const_capacity_arg == Some(0) {
                return Some(make(
                    CollectionOp::StringWithCapacity,
                    EffectSummary::bottom(),
                    AllocationKind::Direct,
                    AbstractSize::Zero,
                    AbstractPredicate::Never,
                    AbstractCount::Zero,
                    ModelGuarantee::SemanticGuarantee,
                    &[],
                ));
            }
            if let Some(cap) = ctx.const_capacity_arg {
                return Some(make(
                    CollectionOp::StringWithCapacity,
                    EffectSummary::definite(HeapEffects::ALLOCATE),
                    AllocationKind::Direct,
                    AbstractSize::from_bytes(cap),
                    AbstractPredicate::Always,
                    AbstractCount::One,
                    ModelGuarantee::SemanticGuarantee,
                    &["Vec::with_capacity", "allocator::allocate"],
                ));
            }
            return Some(make(
                CollectionOp::StringWithCapacity,
                EffectSummary::conditional(HeapEffects::ALLOCATE),
                AllocationKind::Conditional,
                AbstractSize::Unknown,
                AbstractPredicate::NonZeroCapacity,
                AbstractCount::Bounded { min: 0, max: 1 },
                ModelGuarantee::SemanticGuarantee,
                &["Vec::with_capacity", "allocator::allocate"],
            ));
        }

        if matches!(
            norm,
            "alloc::string::String::push" | "alloc::string::String::push_str"
        ) {
            let op = if norm.ends_with("push_str") {
                CollectionOp::StringPushStr
            } else {
                CollectionOp::StringPush
            };
            return Some(make(
                op,
                EffectSummary::conditional(HeapEffects::ALLOCATE | HeapEffects::REALLOCATE),
                AllocationKind::Conditional,
                AbstractSize::Unknown,
                AbstractPredicate::CapacityExhausted,
                AbstractCount::Bounded { min: 0, max: 1 },
                ModelGuarantee::SemanticGuarantee,
                &["Vec::reserve", "RawVec::grow_one", "allocator::allocate"],
            ));
        }

        if matches!(
            norm,
            "alloc::string::String::reserve"
                | "alloc::string::String::reserve_exact"
                | "alloc::string::String::try_reserve"
                | "alloc::string::String::try_reserve_exact"
        ) {
            return Some(make(
                CollectionOp::StringReserve,
                EffectSummary::conditional(HeapEffects::ALLOCATE | HeapEffects::REALLOCATE),
                AllocationKind::Conditional,
                AbstractSize::Unknown,
                AbstractPredicate::CapacityExhausted,
                AbstractCount::Bounded { min: 0, max: 1 },
                ModelGuarantee::SemanticGuarantee,
                &["Vec::reserve", "allocator::allocate"],
            ));
        }

        if norm == "alloc::string::String::clear" || norm == "alloc::string::String::truncate" {
            return Some(make(
                CollectionOp::StringClear,
                EffectSummary::bottom(),
                AllocationKind::Direct,
                AbstractSize::Zero,
                AbstractPredicate::Never,
                AbstractCount::Zero,
                ModelGuarantee::SemanticGuarantee,
                &[],
            ));
        }

        if matches!(
            norm,
            "alloc::str::repeat" | "str::repeat" | "alloc::str::replace" | "str::replace"
        ) {
            return Some(make(
                CollectionOp::StringRepeat,
                EffectSummary::conditional(HeapEffects::ALLOCATE),
                AllocationKind::Conditional,
                AbstractSize::Unknown,
                AbstractPredicate::InputDependent,
                AbstractCount::Bounded { min: 0, max: 1 },
                ModelGuarantee::SemanticGuarantee,
                &["String::with_capacity", "allocator::allocate"],
            ));
        }

        if matches!(
            norm,
            "alloc::string::String::clone"
                | "alloc::string::String::from"
                | "str::to_owned"
                | "alloc::str::to_owned"
                | "alloc::str::ToOwned::to_owned"
        ) {
            return Some(make(
                CollectionOp::StringClone,
                EffectSummary::conditional(HeapEffects::ALLOCATE),
                AllocationKind::Conditional,
                AbstractSize::Unknown,
                AbstractPredicate::NonEmptyInput,
                AbstractCount::Bounded { min: 0, max: 1 },
                ModelGuarantee::SemanticGuarantee,
                &["Vec::clone", "allocator::allocate"],
            ));
        }

        if matches!(
            norm,
            "alloc::fmt::format" | "alloc::fmt::format_inner" | "std::fmt::format"
        ) {
            return Some(make(
                CollectionOp::Format,
                EffectSummary::conditional(HeapEffects::ALLOCATE),
                AllocationKind::Conditional,
                AbstractSize::Unknown,
                AbstractPredicate::InputDependent,
                AbstractCount::Bounded { min: 0, max: 1 },
                ModelGuarantee::ImplementationSpecific,
                &["alloc::fmt::format", "String::push_str", "allocator::allocate"],
            ));
        }

        if norm.ends_with("::to_string") && (norm.contains("ToString") || norm.contains("str::")) {
            return Some(make(
                CollectionOp::ToString,
                EffectSummary::conditional(HeapEffects::ALLOCATE),
                AllocationKind::Conditional,
                AbstractSize::Unknown,
                AbstractPredicate::InputDependent,
                AbstractCount::Bounded { min: 0, max: 1 },
                ModelGuarantee::ImplementationSpecific,
                &["String::from", "allocator::allocate"],
            ));
        }

        // --- Arc<T> / Rc<T> ---
        if matches!(
            norm,
            "alloc::sync::Arc::clone" | "alloc::rc::Rc::clone"
        ) {
            let op = if norm.contains("Arc") {
                CollectionOp::ArcClone
            } else {
                CollectionOp::RcClone
            };
            return Some(make(
                op,
                EffectSummary::bottom(),
                AllocationKind::Direct,
                AbstractSize::Zero,
                AbstractPredicate::Never,
                AbstractCount::Zero,
                ModelGuarantee::SemanticGuarantee,
                &[],
            ));
        }

        if matches!(
            norm,
            "alloc::sync::Arc::new" | "alloc::rc::Rc::new"
        ) {
            let op = if norm.contains("Arc") {
                CollectionOp::ArcNew
            } else {
                CollectionOp::RcNew
            };
            // ArcInner/RcBox always has strong+weak refcounts (2 * usize = 16 bytes on 64-bit) + T
            let size = match ctx.elem_size {
                Some(bytes) => AbstractSize::Exact(bytes.saturating_add(16)),
                None => AbstractSize::Symbolic("2 * sizeof(usize) + sizeof(T)".into()),
            };
            return Some(make(
                op,
                EffectSummary::definite(HeapEffects::ALLOCATE),
                AllocationKind::Direct,
                size,
                AbstractPredicate::Always,
                AbstractCount::One,
                ModelGuarantee::SemanticGuarantee,
                &["alloc::boxed::Box::new", "allocator::allocate"],
            ));
        }

        if matches!(
            norm,
            "alloc::sync::Arc::make_mut" | "alloc::rc::Rc::make_mut"
        ) {
            return Some(make(
                CollectionOp::ArcMakeMut,
                EffectSummary::conditional(HeapEffects::ALLOCATE),
                AllocationKind::Conditional,
                elem_size(),
                AbstractPredicate::InputDependent,
                AbstractCount::Bounded { min: 0, max: 1 },
                ModelGuarantee::SemanticGuarantee,
                &["alloc::boxed::Box::new", "allocator::allocate"],
            ));
        }

        // --- VecDeque / BTreeMap / BTreeSet / HashSet / std::io::Error::new / fs::read ---
        if matches!(
            norm,
            "alloc::collections::vec_deque::VecDeque::new"
                | "alloc::collections::vec_deque::VecDeque::default"
                | "alloc::collections::btree::map::BTreeMap::new"
                | "alloc::collections::btree::map::BTreeMap::default"
                | "alloc::collections::btree::set::BTreeSet::new"
                | "alloc::collections::btree::set::BTreeSet::default"
                | "alloc::collections::binary_heap::BinaryHeap::new"
                | "alloc::collections::binary_heap::BinaryHeap::default"
        ) {
            let op = if norm.contains("VecDeque") {
                CollectionOp::VecDequeNew
            } else {
                CollectionOp::BTreeNew
            };
            return Some(make(
                op,
                EffectSummary::bottom(),
                AllocationKind::Direct,
                AbstractSize::Zero,
                AbstractPredicate::Never,
                AbstractCount::Zero,
                ModelGuarantee::SemanticGuarantee,
                &[],
            ));
        }

        if matches!(
            norm,
            "alloc::collections::vec_deque::VecDeque::with_capacity"
                | "alloc::collections::vec_deque::VecDeque::with_capacity_in"
        ) {
            if zst || ctx.const_capacity_arg == Some(0) {
                return Some(make(
                    CollectionOp::VecDequeWithCapacity,
                    EffectSummary::bottom(),
                    AllocationKind::Direct,
                    AbstractSize::Zero,
                    AbstractPredicate::Never,
                    AbstractCount::Zero,
                    ModelGuarantee::SemanticGuarantee,
                    &[],
                ));
            }
            return Some(make(
                CollectionOp::VecDequeWithCapacity,
                EffectSummary::conditional(HeapEffects::ALLOCATE),
                AllocationKind::Conditional,
                elem_size(),
                AbstractPredicate::NonZeroCapacity,
                AbstractCount::Bounded { min: 0, max: 1 },
                ModelGuarantee::SemanticGuarantee,
                &["RawVec::with_capacity_in", "allocator::allocate"],
            ));
        }

        if matches!(
            norm,
            "alloc::collections::vec_deque::VecDeque::push_back"
                | "alloc::collections::vec_deque::VecDeque::push_front"
                | "alloc::collections::vec_deque::VecDeque::reserve"
        ) {
            if zst {
                return Some(make(
                    CollectionOp::VecDequePush,
                    EffectSummary::bottom(),
                    AllocationKind::Direct,
                    AbstractSize::Zero,
                    AbstractPredicate::Never,
                    AbstractCount::Zero,
                    ModelGuarantee::SemanticGuarantee,
                    &[],
                ));
            }
            return Some(make(
                CollectionOp::VecDequePush,
                EffectSummary::conditional(HeapEffects::ALLOCATE | HeapEffects::REALLOCATE),
                AllocationKind::Conditional,
                elem_size(),
                AbstractPredicate::CapacityExhausted,
                AbstractCount::Bounded { min: 0, max: 1 },
                ModelGuarantee::SemanticGuarantee,
                &["VecDeque::grow", "allocator::allocate"],
            ));
        }

        if matches!(
            norm,
            "alloc::collections::btree::map::BTreeMap::insert"
                | "alloc::collections::btree::set::BTreeSet::insert"
        ) {
            return Some(make(
                CollectionOp::BTreeInsert,
                EffectSummary::conditional(HeapEffects::ALLOCATE | HeapEffects::REALLOCATE),
                AllocationKind::Conditional,
                AbstractSize::Unknown,
                AbstractPredicate::CapacityExhausted,
                AbstractCount::Bounded { min: 0, max: 1 },
                ModelGuarantee::ImplementationSpecific,
                &["allocator::allocate"],
            ));
        }

        // --- str / String / Wtf8 / CStr allocating transformations ---
        if matches!(
            norm,
            "alloc::str::to_lowercase"
                | "alloc::str::to_uppercase"
                | "alloc::str::to_ascii_lowercase"
                | "alloc::str::to_ascii_uppercase"
                | "alloc::str::replace"
                | "alloc::str::replacen"
                | "alloc::str::repeat"
                | "alloc::string::String::from_utf8_lossy"
                | "alloc::string::String::from_utf8_lossy_owned"
                | "alloc::string::String::from_utf16"
                | "alloc::string::String::from_utf16_lossy"
                | "alloc::wtf8::to_string_lossy"
                | "alloc::wtf8::to_owned"
                | "alloc::wtf8::into_arc"
                | "alloc::wtf8::into_rc"
                | "alloc::wtf8::clone_into"
                | "alloc::ffi::c_str::to_string_lossy"
                | "std::ffi::c_str::to_string_lossy"
                | "std::ffi::OsStr::to_owned"
                | "std::ffi::OsStr::to_string_lossy"
        ) {
            return Some(make(
                CollectionOp::ToString,
                EffectSummary::conditional(HeapEffects::ALLOCATE | HeapEffects::REALLOCATE),
                AllocationKind::Conditional,
                AbstractSize::Unknown,
                AbstractPredicate::InputDependent,
                AbstractCount::Bounded { min: 0, max: 1 },
                ModelGuarantee::SemanticGuarantee,
                &["String::with_capacity", "allocator::allocate"],
            ));
        }

        if matches!(
            norm,
            "std::io::error::Error::new"
                | "std::io::Error::new"
                | "alloc::io::error::custom_owner_from_box"
                | "std::io::error::custom_owner_from_box"
                | "std::fs::read"
                | "std::fs::read_to_string"
                | "std::fs::read_dir"
                | "std::fs::write::inner"
                | "std::fs::canonicalize"
                | "std::fs::DirEntry::path"
                | "std::fs::DirBuilder::_create"
                | "std::fs::OpenOptions::_open"
                | "std::sys::fs::metadata"
                | "std::sys::fs::symlink_metadata"
                | "std::sys::fs::rename"
                | "std::sys::fs::read_dir"
                | "std::sys::fs::canonicalize"
                | "std::sys::fs::remove_dir_all"
                | "std::sys::fs::remove_dir"
                | "std::sys::fs::remove_file"
                | "std::sys::fs::read_link"
                | "std::sys::fs::set_times"
                | "std::sys::fs::windows::symlink_inner"
                | "std::sys::path::windows::absolute"
                | "std::sys::path::unix::absolute"
                | "std::path::absolute"
                | "std::path::PathBuf::from"
                | "std::path::PathBuf::push"
                | "std::path::PathBuf::_set_extension"
                | "std::path::PathBuf::_set_file_name"
                | "std::path::Path::to_path_buf"
                | "std::path::Path::into_path_buf"
                | "std::path::Path::join"
                | "std::path::Path::_with_extension"
                | "std::path::Path::_with_file_name"
                | "std::path::Path::is_file"
                | "std::path::Path::is_dir"
                | "std::path::Path::exists"
                | "std::path::Path::try_exists"
                | "std::path::Path::metadata"
                | "std::env::current_exe"
                | "std::env::current_dir"
                | "std::env::temp_dir"
                | "std::env::home_dir"
                | "std::env::var"
                | "std::env::var_os"
                | "std::env::args"
                | "std::env::args_os"
                | "std::backtrace::Backtrace::capture"
                | "std::backtrace::Backtrace::force_capture"
                | "std::process::Command::spawn"
                | "std::process::Command::output"
                | "std::process::Command::status"
                | "std::process::Child::wait_with_output"
                | "std::thread::Builder::name"
                | "std::sys::process::windows::Command::new"
                | "std::sys::process::windows::Command::arg"
                | "std::sys::process::windows::Command::cwd"
                | "std::sys::process::windows::Command::stdin"
                | "std::sys::process::windows::Command::stdout"
                | "std::sys::process::windows::Command::stderr"
                | "std::sys::process::env::CommandEnv::set"
                | "std::sys::process::env::CommandEnv::remove"
                | "std::fs::DirEntry::file_name"
                | "std::sys::fs::copy"
                | "std::sys::env::windows::getenv"
                | "std::sys::env::windows::setenv"
                | "std::sys::env::windows::unsetenv"
                | "std::sys::net::connection::socket::UdpSocket::bind::inner"
                | "std::sys::thread_local::destructors::list::register"
                | "std::ffi::OsString::push"
                | "std::ffi::OsString::into_boxed_os_str"
                | "std::ffi::OsStr::to_os_string"
                | "std::io::_print"
                | "std::io::_eprint"
                | "std::io::stdio::_print"
                | "std::io::stdio::_eprint"
                | "std::ffi::CString::new"
                | "alloc::ffi::c_str::CString::new"
        ) || (def_path.starts_with("<std::fs::ReadDir as ") && def_path.ends_with("::next"))
            || ((def_path.starts_with("<std::io::Stdout as ")
                || def_path.starts_with("<std::io::Stderr as "))
                && def_path.ends_with("::write_fmt"))
            || (norm == "alloc::boxed::convert::from" && def_path.contains("Box<dyn "))
        {
            return Some(make(
                CollectionOp::IoAlloc,
                EffectSummary::conditional(HeapEffects::ALLOCATE | HeapEffects::REALLOCATE),
                AllocationKind::Conditional,
                AbstractSize::Unknown,
                AbstractPredicate::InputDependent,
                AbstractCount::Bounded { min: 0, max: 1 },
                ModelGuarantee::ImplementationSpecific,
                &["allocator::allocate"],
            ));
        }

        if matches!(
            norm,
            "std::path::PathBuf::new"
                | "std::path::PathBuf::default"
                | "std::ffi::OsString::new"
                | "std::ffi::OsString::default"
        ) {
            return Some(make(
                CollectionOp::StringNew,
                EffectSummary::bottom(),
                AllocationKind::Direct,
                AbstractSize::Zero,
                AbstractPredicate::Never,
                AbstractCount::Zero,
                ModelGuarantee::SemanticGuarantee,
                &[],
            ));
        }

        // --- Cow<B> ---
        if matches!(
            norm,
            "alloc::borrow::Cow::to_mut" | "alloc::borrow::Cow::into_owned"
        ) {
            let op = if norm.ends_with("to_mut") {
                CollectionOp::CowToMut
            } else {
                CollectionOp::CowIntoOwned
            };
            return Some(make(
                op,
                EffectSummary::conditional(HeapEffects::ALLOCATE),
                AllocationKind::Conditional,
                AbstractSize::Unknown,
                AbstractPredicate::BorrowedVariant,
                AbstractCount::Bounded { min: 0, max: 1 },
                ModelGuarantee::SemanticGuarantee,
                &["ToOwned::to_owned", "allocator::allocate"],
            ));
        }

        // --- HashMap<K, V> & HashSet<T> ---
        if matches!(
            norm,
            "std::collections::hash::map::HashMap::new"
                | "std::collections::hash::map::HashMap::default"
                | "std::collections::hash::map::HashMap::with_hasher"
                | "std::collections::HashMap::new"
                | "std::collections::HashMap::default"
                | "std::collections::HashMap::with_hasher"
                | "std::collections::hash::set::HashSet::new"
                | "std::collections::hash::set::HashSet::default"
                | "std::collections::hash::set::HashSet::with_hasher"
                | "std::collections::HashSet::new"
                | "std::collections::HashSet::default"
                | "std::collections::HashSet::with_hasher"
        ) {
            return Some(make(
                CollectionOp::HashMapNew,
                EffectSummary::bottom(),
                AllocationKind::Direct,
                AbstractSize::Zero,
                AbstractPredicate::Never,
                AbstractCount::Zero,
                ModelGuarantee::SemanticGuarantee,
                &[],
            ));
        }

        if matches!(
            norm,
            "std::collections::hash::map::HashMap::with_capacity"
                | "std::collections::hash::map::HashMap::with_capacity_and_hasher"
                | "std::collections::HashMap::with_capacity"
                | "std::collections::HashMap::with_capacity_and_hasher"
                | "std::collections::hash::set::HashSet::with_capacity"
                | "std::collections::hash::set::HashSet::with_capacity_and_hasher"
                | "std::collections::HashSet::with_capacity"
                | "std::collections::HashSet::with_capacity_and_hasher"
        ) {
            if ctx.const_capacity_arg == Some(0) {
                return Some(make(
                    CollectionOp::HashMapWithCapacity,
                    EffectSummary::bottom(),
                    AllocationKind::Direct,
                    AbstractSize::Zero,
                    AbstractPredicate::Never,
                    AbstractCount::Zero,
                    ModelGuarantee::SemanticGuarantee,
                    &[],
                ));
            }
            return Some(make(
                CollectionOp::HashMapWithCapacity,
                EffectSummary::conditional(HeapEffects::ALLOCATE),
                AllocationKind::Conditional,
                AbstractSize::Unknown,
                AbstractPredicate::NonZeroCapacity,
                AbstractCount::Bounded { min: 0, max: 1 },
                ModelGuarantee::ImplementationSpecific,
                &["hashbrown::RawTable::with_capacity", "allocator::allocate"],
            ));
        }

        if matches!(
            norm,
            "std::collections::hash::map::HashMap::insert"
                | "std::collections::HashMap::insert"
                | "std::collections::hash::map::HashMap::reserve"
                | "std::collections::HashMap::reserve"
                | "std::collections::hash::set::HashSet::insert"
                | "std::collections::HashSet::insert"
                | "std::collections::hash::set::HashSet::reserve"
                | "std::collections::HashSet::reserve"
        ) {
            let op = if norm.ends_with("reserve") {
                CollectionOp::HashMapReserve
            } else {
                CollectionOp::HashMapInsert
            };
            return Some(make(
                op,
                EffectSummary::conditional(HeapEffects::ALLOCATE | HeapEffects::REALLOCATE),
                AllocationKind::Conditional,
                AbstractSize::Unknown,
                AbstractPredicate::CapacityExhausted,
                AbstractCount::Bounded { min: 0, max: 1 },
                ModelGuarantee::ImplementationSpecific,
                &["hashbrown::RawTable::reserve_rehash", "allocator::allocate"],
            ));
        }

        if matches!(
            norm,
            "std::collections::hash::map::HashMap::clear"
                | "std::collections::HashMap::clear"
                | "std::collections::hash::set::HashSet::clear"
                | "std::collections::HashSet::clear"
        ) {
            return Some(make(
                CollectionOp::VecClear,
                EffectSummary::bottom(),
                AllocationKind::Direct,
                AbstractSize::Zero,
                AbstractPredicate::Never,
                AbstractCount::Zero,
                ModelGuarantee::SemanticGuarantee,
                &[],
            ));
        }

        // --- Iterator::collect / FromIterator ---
        if matches!(
            norm,
            "core::iter::traits::iterator::Iterator::collect"
                | "alloc::vec::Vec::from_iter"
                | "alloc::string::String::from_iter"
                | "std::collections::hash::map::HashMap::from_iter"
        ) {
            if zst && norm.contains("Vec") {
                return Some(make(
                    CollectionOp::IterCollect,
                    EffectSummary::bottom(),
                    AllocationKind::Direct,
                    AbstractSize::Zero,
                    AbstractPredicate::Never,
                    AbstractCount::Zero,
                    ModelGuarantee::SemanticGuarantee,
                    &[],
                ));
            }
            return Some(make(
                CollectionOp::IterCollect,
                EffectSummary::conditional(HeapEffects::ALLOCATE | HeapEffects::REALLOCATE),
                AllocationKind::Conditional,
                AbstractSize::Unknown,
                AbstractPredicate::IteratorDependent,
                AbstractCount::Unbounded,
                ModelGuarantee::ImplementationSpecific,
                &["FromIterator::from_iter", "RawVec::grow_one", "allocator::allocate"],
            ));
        }

        // --- Slice::to_vec / to_owned ---
        if matches!(
            norm,
            "alloc::slice::to_vec" | "alloc::slice::to_owned" | "slice::to_vec"
        ) {
            if zst {
                return Some(make(
                    CollectionOp::SliceToVec,
                    EffectSummary::bottom(),
                    AllocationKind::Direct,
                    AbstractSize::Zero,
                    AbstractPredicate::Never,
                    AbstractCount::Zero,
                    ModelGuarantee::SemanticGuarantee,
                    &[],
                ));
            }
            return Some(make(
                CollectionOp::SliceToVec,
                EffectSummary::conditional(HeapEffects::ALLOCATE),
                AllocationKind::Conditional,
                elem_size(),
                AbstractPredicate::NonEmptyInput,
                AbstractCount::Bounded { min: 0, max: 1 },
                ModelGuarantee::SemanticGuarantee,
                &["RawVec::with_capacity_in", "allocator::allocate"],
            ));
        }

        None
    }
}
