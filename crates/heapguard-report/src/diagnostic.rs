//! The diagnostics of allocation sites: their lint, headline and witness tree.

use heapguard_analysis::{AllocationSite, Witness, WitnessStore};
use heapguard_models::{AbstractPredicate, AbstractSize, AllocationKind};
use serde::{Deserialize, Serialize};

/// Explanatory note attached to diagnostics that execute only on cold paths.
pub const COLD_PATH_NOTE: &str =
    "cold path: runs only on the way to a panic or an `Err` return, or in a `#[cold]` function";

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
    /// Every lint category in canonical declaration order.
    pub const ALL: [Self; 6] = [
        Self::HeapAllocation,
        Self::HeapReallocation,
        Self::HeapDeallocation,
        Self::HeapConditionalAllocation,
        Self::HeapTransitiveAllocation,
        Self::HeapUnknownEffect,
    ];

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

    #[must_use]
    /// Short title for SARIF rule metadata and documentation.
    pub const fn short_description(self) -> &'static str {
        match self {
            Self::HeapAllocation => "Direct heap allocation",
            Self::HeapReallocation => "Heap reallocation",
            Self::HeapDeallocation => "Heap deallocation",
            Self::HeapConditionalAllocation => "Conditional heap allocation",
            Self::HeapTransitiveAllocation => "Transitive heap allocation",
            Self::HeapUnknownEffect => "Unknown heap allocation effect",
        }
    }

    #[must_use]
    /// Full description for SARIF rule metadata.
    pub const fn full_description(self) -> &'static str {
        match self {
            Self::HeapAllocation => "Expression performs a direct heap allocation.",
            Self::HeapReallocation => "Expression may reallocate heap memory.",
            Self::HeapDeallocation => "Expression or drop deallocates heap memory.",
            Self::HeapConditionalAllocation => "Expression may conditionally allocate heap memory.",
            Self::HeapTransitiveAllocation => {
                "Expression transitively allocates heap memory through callees."
            }
            Self::HeapUnknownEffect => {
                "Expression calls an unresolved dynamic dispatch, function pointer, or opaque callee."
            }
        }
    }

    #[must_use]
    /// SARIF severity level (`"note"` for deallocations, `"warning"` for all others).
    pub const fn sarif_level(self) -> &'static str {
        match self {
            Self::HeapDeallocation => "note",
            Self::HeapAllocation
            | Self::HeapReallocation
            | Self::HeapConditionalAllocation
            | Self::HeapTransitiveAllocation
            | Self::HeapUnknownEffect => "warning",
        }
    }

    #[must_use]
    /// True for concrete allocation/reallocation diagnostics (excludes deallocations and unknowns).
    pub const fn is_allocation(self) -> bool {
        match self {
            Self::HeapAllocation
            | Self::HeapReallocation
            | Self::HeapConditionalAllocation
            | Self::HeapTransitiveAllocation => true,
            Self::HeapDeallocation | Self::HeapUnknownEffect => false,
        }
    }

    #[must_use]
    /// True for direct or conditional allocation sites originating in the current function.
    pub const fn is_direct_or_conditional(self) -> bool {
        match self {
            Self::HeapAllocation | Self::HeapConditionalAllocation => true,
            Self::HeapReallocation
            | Self::HeapTransitiveAllocation
            | Self::HeapDeallocation
            | Self::HeapUnknownEffect => false,
        }
    }

    #[must_use]
    /// True for unresolved/unknown effect diagnostics.
    pub const fn is_unknown(self) -> bool {
        matches!(self, Self::HeapUnknownEffect)
    }

    #[must_use]
    /// True for deallocation-only diagnostics.
    pub const fn is_deallocation(self) -> bool {
        matches!(self, Self::HeapDeallocation)
    }

    #[must_use]
    /// True if this diagnostic fails `--deny-alloc` (all allocation and unknown diagnostics;
    /// `--no-unknown` is applied beforehand by [`crate::DiagnosticFilter`]).
    pub const fn blocks_deny_alloc(self) -> bool {
        self.is_allocation() || self.is_unknown()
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

/// Format witness frames into `out` as an indented Unicode tree, shared by both
/// [`render_witness_tree`] and [`crate::render_effect_card`].
pub(crate) fn write_witness_tree_lines<'a>(
    out: &mut String,
    base_indent: usize,
    trailing_newline: bool,
    frames: impl IntoIterator<Item = (&'a str, Option<&'a str>, Option<&'a str>)>,
) {
    for (idx, (name, note, location)) in frames.into_iter().enumerate() {
        if idx > 0 {
            if !trailing_newline {
                out.push('\n');
            }
            for _ in 0..(base_indent + 2 + (idx - 1) * 5) {
                out.push(' ');
            }
            out.push_str("└─ ");
        } else {
            for _ in 0..base_indent {
                out.push(' ');
            }
        }
        out.push_str(name);
        if !name.ends_with(')') {
            out.push_str("()");
        }
        if let Some(note) = note {
            out.push_str(" [");
            out.push_str(note);
            out.push(']');
        }
        if let Some(loc) = location {
            out.push_str("  at ");
            out.push_str(loc);
        }
        if trailing_newline {
            out.push('\n');
        }
    }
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
    write_witness_tree_lines(
        &mut out,
        0,
        false,
        witness
            .frames
            .iter()
            .map(|f| (f.function_name.as_str(), f.note.as_deref(), None)),
    );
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
