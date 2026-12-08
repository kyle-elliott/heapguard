use crate::graph::{SourceSpan, WitnessId};
use serde::{Deserialize, Serialize};

/// A single frame in an allocation witness call stack.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct WitnessFrame {
    pub function_name: String,
    pub span: Option<SourceSpan>,
    pub note: Option<String>,
}

impl WitnessFrame {
    #[must_use]
    pub fn named(name: impl Into<String>) -> Self {
        Self {
            function_name: name.into(),
            span: None,
            note: None,
        }
    }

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
    pub id: WitnessId,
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
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&mut self, frames: Vec<WitnessFrame>, call_edges: usize) -> WitnessId {
        let id = WitnessId(self.witnesses.len() as u32);
        self.witnesses.push(Witness {
            id,
            frames,
            call_edges,
        });
        id
    }

    #[must_use]
    pub fn get(&self, id: WitnessId) -> &Witness {
        &self.witnesses[id.0 as usize]
    }

    #[must_use]
    pub fn all(&self) -> &[Witness] {
        &self.witnesses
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
            // Avoid duplicating adjacent identical frame names
            if frames
                .last()
                .is_none_or(|prev| prev.function_name != frame.function_name)
            {
                frames.push(frame.clone());
            }
        }
        let call_edges = existing.call_edges + usize::from(increment_edge);
        self.insert(frames, call_edges)
    }
}
