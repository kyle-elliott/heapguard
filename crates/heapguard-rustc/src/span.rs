//! The projection of compiler spans to the source locations that users wrote.

use heapguard_analysis::SourceSpan;
use rustc_middle::ty::TyCtxt;
use rustc_span::{ExpnKind, MacroKind, Span};

/// Project a span out of macro expansions to its originating source callsite in user code.
///
/// For example, an allocation deep inside `format!("value: {}", n)` or `vec![1, 2, 3]`
/// projects back to the `format!(...)` or `vec![...]` invocation span.
#[must_use]
pub fn project_to_user_span(span: Span) -> Span {
    if span.from_expansion() {
        span.source_callsite()
    } else {
        span
    }
}

/// Returns true if `span` originates inside a `#[derive(...)]` or attribute macro expansion
/// (as opposed to user-written code or bang macros like `format!()` / `vec![]`).
#[must_use]
pub fn is_from_derive_macro(span: Span) -> bool {
    if !span.from_expansion() {
        return false;
    }
    let expn = span.ctxt().outer_expn_data();
    matches!(
        expn.kind,
        ExpnKind::Macro(MacroKind::Derive | MacroKind::Attr, _)
    )
}

/// Convert a `rustc_span::Span` into a compiler-independent `SourceSpan`.
///
/// The byte offsets count from the start of the file as it is on disk, as those of rustc's JSON
/// diagnostics do: the source map places each loaded file after the previous ones and drops a
/// byte order mark and the `\r` of each `\r\n`, so its positions are not offsets in the file.
#[must_use]
pub fn to_source_span(tcx: TyCtxt<'_>, span: Span) -> SourceSpan {
    let projected = project_to_user_span(span);
    if projected.is_dummy() {
        return SourceSpan::default();
    }
    let sm = tcx.sess.source_map();
    let loc = sm.lookup_char_pos(projected.lo());
    let file = sm.filename_for_diagnostics(&loc.file.name).to_string();
    SourceSpan {
        file,
        line: u32::try_from(loc.line).unwrap_or(u32::MAX),
        col: u32::try_from(loc.col_display + 1).unwrap_or(u32::MAX),
        byte_start: loc.file.original_relative_byte_pos(projected.lo()).0,
        byte_end: loc.file.original_relative_byte_pos(projected.hi()).0,
    }
}
