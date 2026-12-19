//! The models of `String`, `str`, formatting, the allocating calls of the I/O, path, environment
//! and process modules, and the compiler bridge of `proc_macro`.

use super::{Call, CollectionOp, ContextNeeds, SemanticModelSummary};
use crate::effects::{EffectSummary, HeapEffects};
use crate::types::{AbstractPredicate, AbstractSize};

/// The condition of the allocation of `std::io::stdin` and `std::io::stdout`.
const FIRST_CALL_BUFFER: &str = "first call initializes the buffer";

/// The models of the text types and of the calls that allocate their result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TextModel {
    /// `String::new` and `default`: never allocate.
    StringNew,
    /// `String::with_capacity(n)`: allocates unless `n` is zero.
    StringWithCapacity,
    /// `String::push`: grows when the capacity is exhausted.
    StringPush,
    /// `String::push_str`: grows by the input length.
    StringPushStr,
    /// `reserve`, `reserve_exact`, `try_reserve` and `try_reserve_exact` of a `String`: grow when
    /// the spare capacity is short.
    StringReserve,
    /// `str::repeat` and `str::replace`: allocate the new string.
    Repeat,
    /// A copy of a string: `<String as Clone>::clone` and `clone_from`, `<str as
    /// ToOwned>::to_owned`.
    StringClone,
    /// `<String as From<_>>::from`: a copy of the input, or none when it moves the buffer of a
    /// `String` or a `Box<str>`.
    StringFrom,
    /// `alloc::fmt::format`: allocates the output string.
    Format,
    /// `ToString::to_string` of a `str`: allocates the string. The `to_string` of another type
    /// formats it through its `Display` impl, which the walk enters.
    ToString,
    /// The allocating `str`, `String`, `Wtf8`, `CStr` and `OsStr` transformations
    /// (`to_lowercase`, `from_utf8_lossy`, `to_string_lossy`).
    Transform,
    /// An I/O, path, environment or process call that allocates its result.
    IoAlloc,
    /// `std::io::stdin` and `std::io::stdout` build their buffered handle in a `OnceLock` on the
    /// first call (a `BufReader` and a `LineWriter`); `stderr()` is unbuffered.
    StdioBuffer,
    /// `PathBuf::new`, `OsString::new` and their `default`: never allocate.
    EmptyOwned,
    /// A value getter or constructor of `proc_macro` that never allocates (`Punct::new`,
    /// `Ident::span`). The sysroot `proc_macro` crate ships without encoded MIR.
    ProcMacroValue,
    /// The `drop` of a handle of `proc_macro`, which frees a handle of the bridge.
    ProcMacroDrop,
    /// Any other call of `proc_macro`: an operation over the bridge between the client and the
    /// server, which allocates and reallocates.
    ProcMacroBridge,
}

impl TextModel {
    /// The summary of the call of [`Call`].
    pub(super) fn evaluate(self, call: &Call<'_>) -> SemanticModelSummary {
        match self {
            Self::StringNew => SemanticModelSummary::free(CollectionOp::StringNew),
            Self::StringWithCapacity => call.with_capacity(
                CollectionOp::StringWithCapacity,
                &["Vec::with_capacity", "allocator::allocate"],
            ),
            Self::StringPush => string_push(call, CollectionOp::StringPush),
            Self::StringPushStr => string_push(call, CollectionOp::StringPushStr),
            Self::StringReserve => call.reserve(
                CollectionOp::StringReserve,
                &["Vec::reserve", "allocator::allocate"],
            ),
            Self::Repeat => SemanticModelSummary::conditional_alloc(
                CollectionOp::StringRepeat,
                AbstractSize::Unknown,
                AbstractPredicate::InputDependent,
            )
            .via(&["String::with_capacity", "allocator::allocate"]),
            Self::StringFrom if call.ctx.zero_alloc_buffer_move => {
                SemanticModelSummary::free(CollectionOp::StringClone)
            }
            Self::StringClone | Self::StringFrom => SemanticModelSummary::conditional_alloc(
                CollectionOp::StringClone,
                AbstractSize::Unknown,
                AbstractPredicate::NonEmptyInput,
            )
            .via(&["Vec::clone", "allocator::allocate"]),
            Self::Format => SemanticModelSummary::conditional_alloc(
                CollectionOp::Format,
                AbstractSize::Unknown,
                AbstractPredicate::InputDependent,
            )
            .via(&[
                "alloc::fmt::format",
                "String::push_str",
                "allocator::allocate",
            ]),
            Self::ToString => SemanticModelSummary::conditional_alloc(
                CollectionOp::ToString,
                AbstractSize::Unknown,
                AbstractPredicate::InputDependent,
            )
            .via(&["String::from", "allocator::allocate"]),
            Self::Transform => SemanticModelSummary::conditional_grow(
                CollectionOp::ToString,
                AbstractSize::Unknown,
                AbstractPredicate::InputDependent,
            )
            .via(&["String::with_capacity", "allocator::allocate"]),
            Self::IoAlloc => SemanticModelSummary::conditional_grow(
                CollectionOp::IoAlloc,
                AbstractSize::Unknown,
                AbstractPredicate::InputDependent,
            )
            .via(&["allocator::allocate"]),
            Self::StdioBuffer => SemanticModelSummary::conditional_alloc(
                CollectionOp::IoAlloc,
                AbstractSize::Unknown,
                AbstractPredicate::Custom(FIRST_CALL_BUFFER.to_owned()),
            )
            .via(&["std::sync::OnceLock::get_or_init", "allocator::allocate"]),
            Self::EmptyOwned | Self::ProcMacroValue => {
                SemanticModelSummary::free(CollectionOp::ZeroAllocMove)
            }
            Self::ProcMacroDrop => SemanticModelSummary::new(
                CollectionOp::IoAlloc,
                EffectSummary::definite(HeapEffects::DEALLOCATE),
                AbstractSize::Unknown,
                AbstractPredicate::Always,
            )
            .via(&["proc_macro::bridge", "allocator::deallocate"]),
            Self::ProcMacroBridge => SemanticModelSummary::conditional_grow(
                CollectionOp::IoAlloc,
                AbstractSize::Unknown,
                AbstractPredicate::InputDependent,
            )
            .via(&["proc_macro::bridge", "allocator::allocate"]),
        }
    }

    /// The facts of the call that [`TextModel::evaluate`] and the walk read.
    pub(super) const fn context_needs(self) -> ContextNeeds {
        match self {
            // The operations of a `String` fix the size of an element (one byte,
            // [`CollectionOp::fixed_elem_size`]); a `to_string` copies a `str` or formats through a
            // `dyn Display`; `proc_macro` is no crate of the standard library, whose walk builds no
            // facts.
            Self::StringNew
            | Self::StringWithCapacity
            | Self::StringPush
            | Self::StringPushStr
            | Self::StringReserve
            | Self::ToString
            | Self::ProcMacroValue
            | Self::ProcMacroDrop
            | Self::ProcMacroBridge => ContextNeeds::empty(),
            Self::StringFrom => ContextNeeds::ELEM_LAYOUT.union(ContextNeeds::BUFFER_MOVE),
            Self::Repeat
            | Self::StringClone
            | Self::Format
            | Self::Transform
            | Self::IoAlloc
            | Self::StdioBuffer
            | Self::EmptyOwned => ContextNeeds::ELEM_LAYOUT,
        }
    }
}

/// `String::push` or `push_str`, `op`: grows when the capacity is exhausted.
fn string_push(call: &Call<'_>, op: CollectionOp) -> SemanticModelSummary {
    SemanticModelSummary::conditional_grow(
        op,
        call.ctx.op_elem_size(op),
        AbstractPredicate::CapacityExhausted,
    )
    .via(&["Vec::reserve", "RawVec::grow_one", "allocator::allocate"])
}
