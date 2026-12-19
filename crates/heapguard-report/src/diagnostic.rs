//! The diagnostics of allocation sites: which sites become diagnostics, and their lint, headline
//! and witness tree.

use crate::config::DiagnosticFilter;
use heapguard_analysis::{
    AllocationSite, AnalysisResult, CallEdge, CallGraph, ExtendedSite, NameRenderer, NodeId,
    UnknownSite, Witness, WitnessStore, site_priority,
};
use heapguard_models::{AbstractPredicate, AbstractSize, AllocationKind};
use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::collections::hash_map::Entry;

/// Explanatory note attached to diagnostics that execute only on cold paths.
pub const COLD_PATH_NOTE: &str = concat!(
    "cold path: runs only on the way to a panic or an `Err` return, ",
    "or in a `#[cold]` function of the workspace"
);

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
    /// Maps a solver [`AllocationKind`] to its corresponding [`LintCategory`] without formatting
    /// a diagnostic or witness tree.
    #[must_use]
    pub const fn from_allocation_kind(kind: AllocationKind) -> Self {
        match kind {
            AllocationKind::Direct => Self::HeapAllocation,
            AllocationKind::Conditional => Self::HeapConditionalAllocation,
            AllocationKind::Transitive => Self::HeapTransitiveAllocation,
            AllocationKind::Reallocation => Self::HeapReallocation,
            AllocationKind::Deallocation => Self::HeapDeallocation,
            AllocationKind::Unknown => Self::HeapUnknownEffect,
        }
    }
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
                "Expression has an unknown heap allocation effect, such as a call through `dyn \
                 Trait`, a function pointer or a type parameter, or a callee without a model or a \
                 body."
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

    /// The column of the tables that counts a diagnostic of the lint.
    pub(crate) const fn bucket(self) -> CategoryBucket {
        match self {
            Self::HeapAllocation | Self::HeapReallocation => CategoryBucket::Direct,
            Self::HeapConditionalAllocation => CategoryBucket::Conditional,
            Self::HeapTransitiveAllocation => CategoryBucket::Transitive,
            Self::HeapUnknownEffect => CategoryBucket::Unknown,
            Self::HeapDeallocation => CategoryBucket::Deallocation,
        }
    }

    #[must_use]
    /// True for concrete allocation/reallocation diagnostics (excludes deallocations and unknowns).
    pub const fn is_allocation(self) -> bool {
        matches!(
            self.bucket(),
            CategoryBucket::Direct | CategoryBucket::Conditional | CategoryBucket::Transitive
        )
    }

    #[must_use]
    /// True for unresolved/unknown effect diagnostics.
    pub const fn is_unknown(self) -> bool {
        matches!(self.bucket(), CategoryBucket::Unknown)
    }

    #[must_use]
    /// True if this diagnostic fails `--deny-alloc` (all allocation and unknown diagnostics;
    /// `--no-unknown` is applied beforehand by [`crate::DiagnosticFilter`]).
    pub const fn blocks_deny_alloc(self) -> bool {
        self.is_allocation() || self.is_unknown()
    }
}

/// The column that counts a diagnostic in the tables of a workspace report: the summary, the
/// hotspots and the diff ([`LintCategory::bucket`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CategoryBucket {
    /// `Direct`: an allocation or a reallocation in the function itself.
    Direct,
    /// `Cond`: an allocation under a condition in the function itself.
    Conditional,
    /// `Trans`: an allocation in a callee.
    Transitive,
    /// `Unknown`: an effect that the analysis cannot resolve.
    Unknown,
    /// A deallocation, which no table counts.
    Deallocation,
}

/// The allocation sites that become the expression diagnostics of a crate, in the terminal and in
/// the reports alike: of the call edges that `in_scope` keeps, those whose site `filter` allows,
/// one per calling function and source span, in the order of the first edge of each in `graph`. A
/// call whose cold allocation `filter` leaves out reports the unknown that it reaches on a hot
/// path, if any ([`AnalysisResult::hot_unknown_sites`]).
///
/// The edges of a macro expansion share the span of its invocation (`format!`, `vec![]`); in each
/// function, the site that comes first by [`site_priority`] stands for the span, the first edge on
/// a tie. Functions that a macro expands from the same tokens (a derive that writes two methods
/// from one field) each keep a diagnostic at the span. A site without a location has no span to
/// share and stays a diagnostic of its own.
#[must_use]
pub fn select_diagnostic_sites<'a>(
    graph: &'a CallGraph,
    result: &'a AnalysisResult,
    filter: DiagnosticFilter,
    in_scope: impl Fn(&CallEdge) -> bool,
) -> Vec<(&'a CallEdge, &'a AllocationSite)> {
    // The slot in `selected` of each calling function at each span.
    let mut slot_of: FxHashMap<(NodeId, &str, u32, u32), usize> = FxHashMap::default();
    let mut selected: Vec<(&CallEdge, &AllocationSite)> = Vec::new();
    for edge in graph.edges() {
        if !in_scope(edge) {
            continue;
        }
        let Some(site) = result.edge_sites.get(&edge.id) else {
            continue;
        };
        let allows = |site: &AllocationSite| {
            filter.allows(LintCategory::from_allocation_kind(site.kind), site.cold)
        };
        let site = if allows(site) {
            site
        } else if let Some(unknown) = result
            .hot_unknown_sites
            .get(&edge.id)
            .filter(|unknown| allows(unknown))
        {
            unknown
        } else {
            continue;
        };
        if site.span.is_dummy() {
            selected.push((edge, site));
            continue;
        }
        let at = (
            edge.caller,
            site.span.file.as_str(),
            site.span.byte_start,
            site.span.byte_end,
        );
        match slot_of.entry(at) {
            Entry::Occupied(slot) => {
                let best = &mut selected[*slot.get()];
                if site_priority(site) < site_priority(best.1) {
                    *best = (edge, site);
                }
            }
            Entry::Vacant(slot) => {
                slot.insert(selected.len());
                selected.push((edge, site));
            }
        }
    }
    selected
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
    /// The note of the condition of the allocation (`condition: ...`), when it has one.
    pub condition: Option<String>,
    /// The note of the size of the allocation (`allocation size: ...`), when it is known.
    pub size: Option<String>,
    /// The call edges between the site and the allocation.
    pub call_edges: usize,
    /// True if the site is cold: it runs only on the way to a panic or an `Err` return, calls a
    /// `#[cold]` function or is in one, or allocates only through such paths (`--ignore-cold`
    /// leaves it out).
    #[serde(default)]
    pub cold: bool,
}

impl ProjectedDiagnostic {
    /// The notes below the headline, in the order that every output shows them: the witness tree
    /// after `allocation witness:`, the condition, the size, and [`COLD_PATH_NOTE`] for a cold
    /// site.
    pub fn notes(&self) -> impl Iterator<Item = Cow<'_, str>> {
        let witness = (!self.witness_tree.is_empty())
            .then(|| Cow::Owned(format!("allocation witness:\n{}", self.witness_tree)));
        witness
            .into_iter()
            .chain(self.condition.as_deref().map(Cow::Borrowed))
            .chain(self.size.as_deref().map(Cow::Borrowed))
            .chain(self.cold.then_some(Cow::Borrowed(COLD_PATH_NOTE)))
    }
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
///
/// `names` renders the names of the frames.
#[must_use]
pub fn render_witness_tree(witness: &Witness, names: &NameRenderer<'_>) -> String {
    let frames: Vec<String> = witness.frames.iter().map(|f| names.frame(f.name)).collect();
    let mut out = String::with_capacity(witness.frames.len() * 32);
    write_witness_tree_lines(
        &mut out,
        0,
        false,
        frames
            .iter()
            .zip(&witness.frames)
            .map(|(name, f)| (name.as_str(), f.note.as_deref(), None)),
    );
    out
}

/// Project an `AllocationSite` into a user-facing diagnostic headline, lint category,
/// and formatted call-stack witness, whose names `names` renders.
#[must_use]
pub fn project_site(
    site: &AllocationSite,
    witnesses: &WitnessStore,
    names: &NameRenderer<'_>,
) -> ProjectedDiagnostic {
    let witness = witnesses.get(site.witness);
    let witness_tree = render_witness_tree(witness, names);

    let category = LintCategory::from_allocation_kind(site.kind);
    let headline = match site.kind {
        AllocationKind::Direct => match &site.size {
            AbstractSize::Exact(_) | AbstractSize::Interval { .. } => {
                format!("Heap allocation · {}", site.size)
            }
            AbstractSize::Symbolic(expr) => format!("Heap allocation · {expr}"),
            AbstractSize::Zero => "Allocation-free".to_owned(),
            AbstractSize::Unknown => "Heap allocation".to_owned(),
        },
        AllocationKind::Conditional => {
            let prefix = match &site.condition {
                AbstractPredicate::IteratorDependent
                | AbstractPredicate::InputDependent
                | AbstractPredicate::NonEmptyInput
                | AbstractPredicate::TraitContract => "Potential allocation",
                _ => "Conditional allocation",
            };
            let label = match (&site.condition, site.detail.as_deref()) {
                (AbstractPredicate::CapacityExhausted, Some(detail)) => detail,
                (pred, _) => pred.short_label(),
            };
            format!("{prefix} · {label}")
        }
        AllocationKind::Transitive => {
            let edges = site.call_edges.max(1);
            let plural = if edges == 1 { "edge" } else { "edges" };
            format!("Transitive allocation · {edges} call {plural}")
        }
        AllocationKind::Reallocation => match &site.condition {
            AbstractPredicate::CapacityExhausted => {
                format!("Heap reallocation · {}", site.condition.short_label())
            }
            _ => "Heap reallocation".to_owned(),
        },
        AllocationKind::Deallocation => format!("Heap deallocation · {}", names.name(site.target)),
        AllocationKind::Unknown => format!("Unknown · {}", site.condition.short_label()),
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
        condition: condition_note,
        size: size_note,
        call_edges: site.call_edges,
        cold: site.cold,
    }
}

/// The diagnostic of `site`, the witness of an extended effect that an allocation-free
/// assertion denies (`--deny-foreign-alloc` and an allocation of a foreign allocator). Its lint is
/// the allocation-free assertion's, so its category stands for an allocation.
#[must_use]
pub fn project_extended_site(
    site: &ExtendedSite,
    witnesses: &WitnessStore,
    names: &NameRenderer<'_>,
) -> ProjectedDiagnostic {
    ProjectedDiagnostic {
        category: LintCategory::HeapAllocation,
        headline: "Foreign allocation".to_owned(),
        witness_tree: render_witness_tree(witnesses.get(site.witness), names),
        condition: None,
        size: None,
        call_edges: site.call_edges,
        cold: site.cold,
    }
}

/// Project the shortest path of a function to an unknown call into a `heap_unknown_effect`
/// diagnostic, as [`project_site`] projects an unknown site, whose names `names` renders.
#[must_use]
pub fn project_unknown_site(
    unknown: &UnknownSite,
    witnesses: &WitnessStore,
    names: &NameRenderer<'_>,
) -> ProjectedDiagnostic {
    let condition = unknown.condition.short_label();
    ProjectedDiagnostic {
        category: LintCategory::HeapUnknownEffect,
        headline: format!("Unknown · {condition}"),
        witness_tree: render_witness_tree(witnesses.get(unknown.witness), names),
        condition: Some(format!("condition: {condition}")),
        size: None,
        call_edges: unknown.call_edges,
        cold: unknown.cold,
    }
}
