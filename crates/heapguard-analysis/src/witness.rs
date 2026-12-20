//! The witnesses: the call chains that explain where an allocation comes from.

use crate::graph::{SourceSpan, WitnessId};
use crate::names::FrameName;
use serde::{Deserialize, Serialize};

/// A single frame in an allocation witness call stack.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct WitnessFrame {
    /// The name of the function.
    pub name: FrameName,
    /// The location of the call in this function, when it is known.
    pub span: Option<SourceSpan>,
    /// A remark that the frame shows, such as a refinement.
    pub note: Option<String>,
}

impl WitnessFrame {
    /// A frame without a location.
    #[must_use]
    pub const fn named(name: FrameName) -> Self {
        Self {
            name,
            span: None,
            note: None,
        }
    }

    /// A frame at `span`, or without a location when `span` names none.
    #[must_use]
    pub fn with_span(name: FrameName, span: SourceSpan) -> Self {
        Self {
            name,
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
    /// The witness of the callee whose frames follow the frames of the call, when this witness
    /// extends one ([`WitnessStore::prepend_frames`]).
    pub rest: Option<WitnessId>,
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
        self.push(frames, call_edges, None)
    }

    /// Stores a witness that extends `rest`, if any.
    fn push(
        &mut self,
        frames: Vec<WitnessFrame>,
        call_edges: usize,
        rest: Option<WitnessId>,
    ) -> WitnessId {
        let id = WitnessId(
            u32::try_from(self.witnesses.len()).expect("WitnessStore index exceeds u32::MAX"),
        );
        self.witnesses.push(Witness {
            id,
            frames,
            call_edges,
            rest,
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

    /// Appends `frame` to `frames` unless the previous frame already has the same name.
    pub(crate) fn push_frame_dedup(frames: &mut Vec<WitnessFrame>, frame: WitnessFrame) {
        if frames.last().is_none_or(|prev| prev.name != frame.name) {
            frames.push(frame);
        }
    }

    /// A witness of the call `call_frames` into a callee whose witness is `callee_witness`: the
    /// frames of the call (the caller, and the frames of a summary between the caller and the
    /// callee), then the first `max_depth` frames of the callee witness, with one more call edge
    /// when `increment_edge`. Each call keeps its frame, a recursive one too.
    pub fn prepend_frames(
        &mut self,
        call_frames: impl IntoIterator<Item = WitnessFrame>,
        callee_witness: WitnessId,
        increment_edge: bool,
        max_depth: usize,
    ) -> WitnessId {
        let existing = &self.witnesses[callee_witness.0 as usize];
        let iter = call_frames.into_iter();
        let tail = existing.frames.len().min(max_depth);
        let mut frames = Vec::with_capacity(iter.size_hint().0 + tail);
        frames.extend(iter);
        frames.extend(existing.frames.iter().take(max_depth).cloned());
        let call_edges = existing.call_edges + usize::from(increment_edge);
        self.push(frames, call_edges, Some(callee_witness))
    }

    /// The witness from one of the first `max_depth` frames of `witness` on whose first frame is
    /// the located call `call`: `witness` runs through that call, so a witness of the call that
    /// extended `witness` would show the call twice. None when `call` has no location, as then it
    /// tells no call apart from another of the same function.
    #[must_use]
    pub(crate) fn starting_with(
        &self,
        call: &WitnessFrame,
        witness: WitnessId,
        max_depth: usize,
    ) -> Option<WitnessId> {
        let span = call.span.as_ref()?;
        let mut next = Some(witness);
        for _ in 0..max_depth {
            let current = self.get(next?);
            if current.frames.first().is_some_and(|head| {
                head.span
                    .as_ref()
                    .is_some_and(|head_span| same_location(head_span, span))
                    && head.name == call.name
            }) {
                return Some(current.id);
            }
            next = current.rest;
        }
        None
    }
}

/// True if `a` and `b` locate the same call. A location that a report gives back, such as the
/// first frame of the summary of another crate, has no byte offsets: then its file, line and column
/// decide. Else the offsets tell apart the calls of a chain, which start at the same column.
fn same_location(a: &SourceSpan, b: &SourceSpan) -> bool {
    a.line == b.line
        && a.col == b.col
        && (a.byte_end == 0
            || b.byte_end == 0
            || (a.byte_start == b.byte_start && a.byte_end == b.byte_end))
        && a.file == b.file
}
