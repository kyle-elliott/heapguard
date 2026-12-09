//! The witnesses: the call chains that explain where an allocation comes from.

use crate::graph::{SourceSpan, WitnessId};
use serde::{Deserialize, Serialize};

/// A single frame in an allocation witness call stack.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct WitnessFrame {
    /// The name of the function.
    pub function_name: String,
    /// The location of the call in this function, when it is known.
    pub span: Option<SourceSpan>,
    /// A remark that the frame shows, such as a refinement.
    pub note: Option<String>,
}

impl WitnessFrame {
    /// A frame without a location.
    #[must_use]
    pub fn named(name: impl Into<String>) -> Self {
        Self {
            function_name: name.into(),
            span: None,
            note: None,
        }
    }

    /// A frame at `span`, or without a location when `span` names none.
    #[must_use]
    pub fn with_span(name: impl Into<String>, span: SourceSpan) -> Self {
        Self {
            function_name: name.into(),
            span: if span.is_dummy() { None } else { Some(span) },
            note: None,
        }
    }
}

/// Complete call-chain witness explaining where an allocation originates.
///
/// Example:
/// ```text
/// decode_instruction()
///   └─ decode_operands()
///        └─ Vec<Operand>::push()
///             └─ RawVec::grow_one()
///                  └─ allocator::allocate()
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Witness {
    /// The identity of the witness.
    pub id: WitnessId,
    /// The frames, from the caller to the allocation.
    pub frames: Vec<WitnessFrame>,
    /// Number of real user/library call edges traversed before reaching the allocation model/terminal.
    pub call_edges: usize,
}

/// Arena storing all witnesses produced during analysis.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WitnessStore {
    witnesses: Vec<Witness>,
}

impl WitnessStore {
    /// An empty store.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Stores a witness.
    ///
    /// # Panics
    ///
    /// When the store holds `u32::MAX` witnesses.
    pub fn insert(&mut self, frames: Vec<WitnessFrame>, call_edges: usize) -> WitnessId {
        let id = WitnessId(
            u32::try_from(self.witnesses.len()).expect("WitnessStore index exceeds u32::MAX"),
        );
        self.witnesses.push(Witness {
            id,
            frames,
            call_edges,
        });
        id
    }

    /// One witness.
    #[must_use]
    pub fn get(&self, id: WitnessId) -> &Witness {
        &self.witnesses[id.0 as usize]
    }

    /// Every witness, in the order of their identities.
    #[must_use]
    pub fn all(&self) -> &[Witness] {
        &self.witnesses
    }

    /// Appends `frame` to `frames` unless the previous frame already has the same function name.
    pub(crate) fn push_frame_dedup(frames: &mut Vec<WitnessFrame>, frame: WitnessFrame) {
        if frames
            .last()
            .is_none_or(|prev| prev.function_name != frame.function_name)
        {
            frames.push(frame);
        }
    }

    /// Create a new witness by prepending a caller frame to an existing callee witness.
    pub fn prepend_frame(
        &mut self,
        caller_frame: WitnessFrame,
        callee_witness: WitnessId,
        increment_edge: bool,
        max_depth: usize,
    ) -> WitnessId {
        let existing = &self.witnesses[callee_witness.0 as usize];
        let mut frames = Vec::with_capacity((existing.frames.len() + 1).min(max_depth + 1));
        frames.push(caller_frame);
        for frame in existing.frames.iter().take(max_depth) {
            Self::push_frame_dedup(&mut frames, frame.clone());
        }
        let call_edges = existing.call_edges + usize::from(increment_edge);
        self.insert(frames, call_edges)
    }
}
