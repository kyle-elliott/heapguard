//! The diagnostics of allocation sites: their lint, headline and witness tree.

use heapguard_analysis::{AllocationSite, Witness, WitnessStore};
use heapguard_models::{AbstractPredicate, AbstractSize, AllocationKind};
use serde::{Deserialize, Serialize};

/// The six Dylint lint categories proposed in Section 9.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LintCategory {
    /// `heap_allocation`: a direct allocation.
    HeapAllocation,
    /// `heap_reallocation`: buffer growth.
    HeapReallocation,
    /// `heap_deallocation`: a release or heap-owning drop.
    HeapDeallocation,
    /// `heap_conditional_allocation`: an allocation under a condition.
    HeapConditionalAllocation,
    /// `heap_transitive_allocation`: an allocation in a callee.
    HeapTransitiveAllocation,
    /// `heap_unknown_effect`: an unresolved callee.
    HeapUnknownEffect,
}

impl LintCategory {
    #[must_use]
    /// The name of the lint.
    pub const fn lint_name(self) -> &'static str {
        match self {
            Self::HeapAllocation => "heap_allocation",
            Self::HeapReallocation => "heap_reallocation",
            Self::HeapDeallocation => "heap_deallocation",
            Self::HeapConditionalAllocation => "heap_conditional_allocation",
            Self::HeapTransitiveAllocation => "heap_transitive_allocation",
            Self::HeapUnknownEffect => "heap_unknown_effect",
        }
    }
}

/// Projected diagnostic ready for emission via rustc/Dylint or an IDE extension.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectedDiagnostic {
    /// The lint of the diagnostic.
    pub category: LintCategory,
    /// The first line, such as `Heap allocation · 8 bytes`.
    pub headline: String,
    /// The witness as an indented tree.
    pub witness_tree: String,
    /// The condition of the allocation, when it has one.
    pub condition_note: Option<String>,
    /// The size of the allocation, when it is known.
    pub size_note: Option<String>,
    /// The call edges between the site and the allocation.
    pub call_edges: usize,
    /// True if the site runs only on the way to a panic or an `Err` return, or calls a `#[cold]`
    /// function.
    #[serde(default)]
    pub cold: bool,
}

/// Format a witness as an indented Unicode tree matching Section 1:
///
/// ```text
/// decode_instruction()
///   └─ decode_operands()
///        └─ Vec<Operand>::push()
///             └─ RawVec::grow_one()
///                  └─ allocator::allocate()
/// ```
#[must_use]
pub fn render_witness_tree(witness: &Witness) -> String {
    let mut out = String::with_capacity(witness.frames.len() * 32);
    for (idx, frame) in witness.frames.iter().enumerate() {
        if idx > 0 {
            out.push('\n');
            for _ in 0..(2 + (idx - 1) * 5) {
                out.push(' ');
            }
            out.push_str("└─ ");
        }
        let name = &frame.function_name;
        if name.ends_with(')') {
            out.push_str(name);
        } else {
            out.push_str(name);
            out.push_str("()");
        }
        if let Some(note) = &frame.note {
            out.push_str(" [");
            out.push_str(note);
            out.push(']');
        }
    }
    out
}

/// Project an `AllocationSite` into a user-facing diagnostic headline, lint category,
/// and formatted call-stack witness.
#[must_use]
pub fn project_site(site: &AllocationSite, witnesses: &WitnessStore) -> ProjectedDiagnostic {
    let witness = witnesses.get(site.witness);
    let witness_tree = render_witness_tree(witness);

    let (category, headline) = match site.kind {
        AllocationKind::Direct => {
            let msg = match &site.size {
                AbstractSize::Exact(_) | AbstractSize::Interval { .. } => {
                    format!("Heap allocation · {}", site.size)
                }
                AbstractSize::Symbolic(expr) => format!("Heap allocation · {expr}"),
                AbstractSize::Zero => "Allocation-free".to_owned(),
                AbstractSize::Unknown => "Heap allocation".to_owned(),
            };
            (LintCategory::HeapAllocation, msg)
        }
        AllocationKind::Conditional => {
            let msg = match &site.condition {
                AbstractPredicate::CapacityExhausted => match &site.detail {
                    Some(detail) => format!("Conditional allocation · {detail}"),
                    None => "Conditional allocation · capacity exhausted".to_owned(),
                },
                AbstractPredicate::IteratorDependent => {
                    "Potential allocation · iterator-dependent".to_owned()
                }
                AbstractPredicate::InputDependent | AbstractPredicate::NonEmptyInput => {
                    "Potential allocation · input-dependent".to_owned()
                }
                AbstractPredicate::BorrowedVariant => {
                    "Conditional allocation · borrowed variant".to_owned()
                }
                AbstractPredicate::NonZeroCapacity => {
                    "Conditional allocation · capacity > 0".to_owned()
                }
                other => format!("Conditional allocation · {}", other.short_label()),
            };
            (LintCategory::HeapConditionalAllocation, msg)
        }
        AllocationKind::Transitive => {
            let edges = site.call_edges.max(1);
            let plural = if edges == 1 { "edge" } else { "edges" };
            (
                LintCategory::HeapTransitiveAllocation,
                format!("Transitive allocation · {edges} call {plural}"),
            )
        }
        AllocationKind::Reallocation => {
            let msg = match &site.condition {
                AbstractPredicate::CapacityExhausted => {
                    "Heap reallocation · capacity exhausted".to_owned()
                }
                _ => "Heap reallocation".to_owned(),
            };
            (LintCategory::HeapReallocation, msg)
        }
        AllocationKind::Deallocation => (
            LintCategory::HeapDeallocation,
            format!("Heap deallocation · {}", site.target_name),
        ),
        AllocationKind::Unknown => (
            LintCategory::HeapUnknownEffect,
            format!("Unknown · {}", site.condition.short_label()),
        ),
    };

    let condition_note = match &site.condition {
        AbstractPredicate::Always | AbstractPredicate::Never => None,
        other => Some(format!("condition: {}", other.short_label())),
    };

    let size_note = match &site.size {
        AbstractSize::Unknown | AbstractSize::Zero => None,
        other => Some(format!("allocation size: {other}")),
    };

    ProjectedDiagnostic {
        category,
        headline,
        witness_tree,
        condition_note,
        size_note,
        call_edges: site.call_edges,
        cold: site.cold,
    }
}
