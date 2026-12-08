//! Thin Dylint integration and diagnostics frontend for HeapGuard.
//!
//! Treats HIR as the diagnostic presentation layer (respecting `#[allow(...)]` scopes
//! and macro invocation spans) and MIR (`heapguard-rustc` + `heapguard-analysis`) as the
//! interprocedural analysis engine.

#![feature(rustc_private)]
#![feature(default_field_values)]
#![warn(unused_extern_crates)]

dylint_linting::dylint_library!();

extern crate rustc_errors;
extern crate rustc_hir;
extern crate rustc_lint;
extern crate rustc_session;
extern crate rustc_span;

use heapguard_analysis::EdgeId;
use heapguard_models::AllocationKind;
use heapguard_report::{
    CrateReport, CrateSummaryCache, LintCategory, ProjectedDiagnostic, WorkspaceChaIndex,
    project_site,
};
use heapguard_rustc::{CrateAnalysis, ExtractorConfig, project_to_user_span};
use rustc_errors::{Diag, DiagCtxtHandle, Diagnostic};
use rustc_hash::{FxHashMap, FxHashSet};
use rustc_hir::{Expr, HirId, def_id::LocalDefId};
use rustc_lint::{LateContext, LateLintPass, Lint, LintStore};
use rustc_session::Session;
use rustc_span::{BytePos, Span};
use serde::Deserialize;
use std::path::PathBuf;

dylint_linting::declare_lint! {
    /// Direct heap allocation (e.g. `Box::new`, `Vec::with_capacity(N)`, `alloc::alloc::alloc`).
    pub HEAP_ALLOCATION,
    Warn,
    "expression performs a direct heap allocation"
}

dylint_linting::declare_lint! {
    /// Heap reallocation / buffer growth.
    pub HEAP_REALLOCATION,
    Warn,
    "expression may reallocate heap memory"
}

dylint_linting::declare_lint! {
    /// Heap deallocation (e.g. `alloc::alloc::dealloc` or heap-owning drop glue).
    pub HEAP_DEALLOCATION,
    Allow,
    "expression or drop deallocates heap memory"
}

dylint_linting::declare_lint! {
    /// Conditional heap allocation (e.g. `Vec::push` when capacity exhausted, `String::clone`, `format!`).
    pub HEAP_CONDITIONAL_ALLOCATION,
    Warn,
    "expression may conditionally allocate heap memory"
}

dylint_linting::declare_lint! {
    /// Transitive heap allocation inherited across one or more callee edges.
    pub HEAP_TRANSITIVE_ALLOCATION,
    Warn,
    "expression transitively performs a heap allocation through callees"
}

dylint_linting::declare_lint! {
    /// Unknown allocation effect (e.g. unresolved dynamic dispatch, function pointer, or opaque callee).
    pub HEAP_UNKNOWN_EFFECT,
    Warn,
    "expression has an unknown heap allocation effect"
}

dylint_linting::declare_lint! {
    /// Function marked allocation-free (`#[doc(alias = "heapguard::alloc_free")]` or `/// @heapguard:alloc_free`)
    /// may allocate or has unresolved heap effects.
    pub HEAP_ALLOC_FREE_VIOLATION,
    Deny,
    "function marked allocation-free may allocate or has unknown heap effects"
}

dylint_linting::impl_lint_pass!(HeapGuardPass => [
    HEAP_ALLOCATION,
    HEAP_REALLOCATION,
    HEAP_DEALLOCATION,
    HEAP_CONDITIONAL_ALLOCATION,
    HEAP_TRANSITIVE_ALLOCATION,
    HEAP_UNKNOWN_EFFECT,
    HEAP_ALLOC_FREE_VIOLATION,
]);

/// Registers the lints and the pass; Dylint's driver finds the library through this symbol.
// SAFETY: the symbol is unique in the library, and Dylint's driver of the same toolchain calls it
// with the signature that it declares.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Dylint's driver looks the function up by its unmangled name"
)]
#[expect(
    clippy::no_mangle_with_rust_abi,
    reason = "Dylint's driver of the same toolchain calls it with the Rust ABI"
)]
pub fn register_lints(sess: &Session, lint_store: &mut LintStore) {
    dylint_linting::init_config(sess);
    lint_store.register_lints(&[
        HEAP_ALLOCATION,
        HEAP_REALLOCATION,
        HEAP_DEALLOCATION,
        HEAP_CONDITIONAL_ALLOCATION,
        HEAP_TRANSITIVE_ALLOCATION,
        HEAP_UNKNOWN_EFFECT,
        HEAP_ALLOC_FREE_VIOLATION,
    ]);
    lint_store.register_late_lint_pass(Box::new(|_| Box::new(HeapGuardPass::new())));
}

/// Configuration loaded from `[heapguard_lint]` in `dylint.toml` and `HEAPGUARD_*` env vars.
#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
struct HeapGuardConfig {
    /// The deepest call chain that the walk enters (`HEAPGUARD_MAX_DEPTH`).
    max_call_depth: usize,
    /// The number of functions that one value may point to (`HEAPGUARD_MAX_FN_TARGETS`).
    max_fn_targets: usize,
    /// Count the calls that run only while unwinding (`HEAPGUARD_INCLUDE_UNWIND`).
    include_unwind_paths: bool,
    /// Count heap-owning drop glue.
    include_drops: bool,
    /// Leave out the functions of `#[derive(..)]` (`HEAPGUARD_INCLUDE_DERIVES` turns it off).
    skip_derive_macros: bool,
    /// The user's allocator functions (`HEAPGUARD_CUSTOM_ALLOCATORS`, comma-separated).
    custom_allocators: Vec<String>,
    /// The rules of `--assume-alloc-free` (`HEAPGUARD_ASSUME_ALLOC_FREE`, one per line).
    assume_alloc_free: Vec<String>,
    /// The file of the JSON report (`HEAPGUARD_REPORT_PATH`).
    report_path: Option<PathBuf>,
    /// The directory of the JSON reports of every crate (`HEAPGUARD_REPORT_DIR`).
    report_dir: Option<PathBuf>,
    /// The file of the summary cache (`HEAPGUARD_CACHE_OUT`).
    cache_out_path: Option<PathBuf>,
    /// The directory of the summary caches of every crate (`HEAPGUARD_CACHE_DIR`).
    cache_dir: Option<PathBuf>,
    /// The summary caches of other crates to read.
    summary_cache_paths: Vec<PathBuf>,
    /// The workspace index of trait implementations of `--closed-world`.
    cha_index_path: Option<PathBuf>,
}

impl Default for HeapGuardConfig {
    fn default() -> Self {
        Self {
            max_call_depth: 32,
            max_fn_targets: ExtractorConfig::default().max_fn_targets,
            include_unwind_paths: false,
            include_drops: true,
            skip_derive_macros: true,
            custom_allocators: Vec::new(),
            assume_alloc_free: Vec::new(),
            report_path: None,
            report_dir: None,
            cache_out_path: None,
            cache_dir: None,
            summary_cache_paths: Vec::new(),
            cha_index_path: None,
        }
    }
}

/// Key uniquely identifying a deduplicated diagnostic anchor in source code.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct AnchorKey {
    lo: BytePos,
    hi: BytePos,
}

struct PendingDiagnostic {
    owner: LocalDefId,
    span: Span,
    kind: AllocationKind,
    projected: ProjectedDiagnostic,
    emitted: bool,
}

/// The late lint pass that analyzes the crate and emits the diagnostics.
struct HeapGuardPass {
    config: HeapGuardConfig,
    quiet: bool,
    /// Deduplicated diagnostics keyed by `(enclosing_fn, projected_span)` so macro expansions
    /// (e.g. `format!()`, `vec![]`) emit a single diagnostic at the macro invocation site.
    pending: FxHashMap<AnchorKey, PendingDiagnostic>,
    /// Deterministic emission order matching MIR / source order.
    order: Vec<AnchorKey>,
    /// Violations of in-source `alloc_free` markers to emit in `check_crate_post`.
    alloc_free_violations: Vec<(LocalDefId, Span, ProjectedDiagnostic)>,
    /// Structured JSON report prepared in `check_crate` and written in `check_crate_post`.
    report: Option<CrateReport>,
    /// Cross-crate summary cache prepared in `check_crate` and written in `check_crate_post`.
    summary_cache: Option<CrateSummaryCache>,
}

impl HeapGuardPass {
    /// The pass with the configuration of `dylint.toml` and the `HEAPGUARD_*` variables.
    fn new() -> Self {
        let mut config: HeapGuardConfig = dylint_linting::config_or_default(env!("CARGO_PKG_NAME"));
        if let Ok(v) = std::env::var("HEAPGUARD_MAX_DEPTH")
            && let Ok(n) = v.parse::<usize>()
        {
            config.max_call_depth = n;
        }
        if let Ok(v) = std::env::var("HEAPGUARD_MAX_FN_TARGETS")
            && let Ok(n) = v.parse::<usize>()
        {
            config.max_fn_targets = n;
        }
        if std::env::var_os("HEAPGUARD_INCLUDE_UNWIND").is_some_and(|v| v == "1") {
            config.include_unwind_paths = true;
        }
        if std::env::var_os("HEAPGUARD_INCLUDE_DERIVES").is_some_and(|v| v == "1") {
            config.skip_derive_macros = false;
        }
        if let Ok(v) = std::env::var("HEAPGUARD_CUSTOM_ALLOCATORS") {
            for item in v.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                config.custom_allocators.push(item.to_owned());
            }
        }
        if let Ok(v) = std::env::var("HEAPGUARD_ASSUME_ALLOC_FREE") {
            for item in v.lines().map(str::trim).filter(|s| !s.is_empty()) {
                config.assume_alloc_free.push(item.to_owned());
            }
        }
        if let Some(dir) = std::env::var_os("HEAPGUARD_REPORT_DIR") {
            config.report_dir = Some(PathBuf::from(dir));
        }
        if config.report_path.is_none()
            && let Some(path) = std::env::var_os("HEAPGUARD_REPORT_PATH")
        {
            config.report_path = Some(PathBuf::from(path));
        }
        if let Some(dir) = std::env::var_os("HEAPGUARD_CACHE_DIR") {
            config.cache_dir = Some(PathBuf::from(dir));
        }
        if config.cache_out_path.is_none()
            && let Some(path) = std::env::var_os("HEAPGUARD_CACHE_OUT")
        {
            config.cache_out_path = Some(PathBuf::from(path));
        }
        if let Some(path) = std::env::var_os("HEAPGUARD_CHA_INDEX") {
            config.cha_index_path = Some(PathBuf::from(path));
        }
        let quiet = std::env::var_os("HEAPGUARD_QUIET").is_some_and(|v| v == "1");
        Self {
            config,
            quiet,
            pending: FxHashMap::default(),
            order: Vec::new(),
            alloc_free_violations: Vec::new(),
            report: None,
            summary_cache: None,
        }
    }

    fn extractor_config(&self) -> ExtractorConfig {
        let mut external_caches = Vec::new();
        for path in &self.config.summary_cache_paths {
            if let Ok(cache) = CrateSummaryCache::load_json(path) {
                external_caches.push(cache);
            }
        }
        if let Some(cache_dir) = &self.config.cache_dir
            && let Ok(entries) = std::fs::read_dir(cache_dir)
        {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|e| e.to_str()) == Some("json")
                    && let Ok(cache) = CrateSummaryCache::load_json(&path)
                {
                    external_caches.push(cache);
                }
            }
        }
        let cha_index = self
            .config
            .cha_index_path
            .as_ref()
            .and_then(|p| WorkspaceChaIndex::load_json(p).ok());
        ExtractorConfig {
            max_call_depth: self.config.max_call_depth,
            max_fn_targets: self.config.max_fn_targets,
            include_unwind_paths: self.config.include_unwind_paths,
            include_drops: self.config.include_drops,
            custom_allocators: self.config.custom_allocators.clone(),
            assume_alloc_free: self.config.assume_alloc_free.clone(),
            external_caches,
            cha_index,
        }
    }
}

impl Default for HeapGuardPass {
    fn default() -> Self {
        Self::new()
    }
}

impl<'tcx> LateLintPass<'tcx> for HeapGuardPass {
    fn check_crate(&mut self, cx: &LateContext<'tcx>) {
        let tcx = cx.tcx;
        let crate_sym = tcx.crate_name(rustc_hir::def_id::LOCAL_CRATE);
        let crate_name = crate_sym.as_str();
        // Skip Cargo `build.rs` scripts so workspace reports focus on target library/binary crates.
        if crate_name == "build_script_build" {
            return;
        }
        let extractor_cfg = self.extractor_config();
        let analysis = CrateAnalysis::analyze_crate(tcx, &extractor_cfg);

        // Index all non-free edges by `(owner, projected_span)` and deduplicate macro expansions
        // only when terminal diagnostics are enabled.
        if !self.quiet {
            let mut edges: Vec<EdgeId> = analysis.edge_owners.keys().copied().collect();
            edges.sort_by_key(|edge_id| {
                let span = analysis.edge_spans[edge_id];
                (span.lo(), span.hi(), edge_id.0)
            });

            for edge_id in edges {
                let Some(site) = analysis.result.edge_sites.get(&edge_id) else {
                    continue;
                };
                let owner = analysis.edge_owners[&edge_id];
                if self.config.skip_derive_macros && analysis.derive_owners.contains(&owner) {
                    continue;
                }
                let span = analysis.edge_spans[&edge_id];
                if span.is_dummy() {
                    continue;
                }
                let key = AnchorKey {
                    lo: span.lo(),
                    hi: span.hi(),
                };
                match self.pending.get_mut(&key) {
                    None => {
                        let projected = project_site(site, &analysis.result.witnesses);
                        self.order.push(key);
                        self.pending.insert(
                            key,
                            PendingDiagnostic {
                                owner,
                                span,
                                kind: site.kind,
                                projected,
                                emitted: false,
                            },
                        );
                    }
                    Some(existing) => {
                        // Macro expansion deduplication: keep the highest-signal allocation diagnostic
                        // (e.g. Direct / Conditional over Unknown / Deallocation).
                        if kind_priority(site.kind) < kind_priority(existing.kind) {
                            existing.owner = owner;
                            existing.kind = site.kind;
                            existing.projected = project_site(site, &analysis.result.witnesses);
                        }
                    }
                }
            }
        }

        let skip_nodes: FxHashSet<heapguard_analysis::NodeId> = if self.config.skip_derive_macros {
            analysis
                .derive_owners
                .iter()
                .filter_map(|owner| analysis.local_nodes.get(owner).copied())
                .collect()
        } else {
            FxHashSet::default()
        };
        let alloc_free_nodes: FxHashSet<heapguard_analysis::NodeId> = analysis
            .alloc_free_owners
            .iter()
            .filter_map(|owner| analysis.local_nodes.get(owner).copied())
            .collect();

        if !self.quiet {
            for &owner in &analysis.alloc_free_owners {
                let Some(&node_id) = analysis.local_nodes.get(&owner) else {
                    continue;
                };
                let Some(summary) = analysis.result.summaries.get(&node_id) else {
                    continue;
                };
                if !summary.effects.is_allocation_free() {
                    let span = tcx.def_span(owner.to_def_id());
                    let projected = if let Some(site) = &summary.primary_site {
                        let mut p = project_site(site, &analysis.result.witnesses);
                        p.headline = format!(
                            "Allocation-free violation in `{}` · {}",
                            summary.display_name, p.headline
                        );
                        p
                    } else {
                        ProjectedDiagnostic {
                            category: LintCategory::HeapUnknownEffect,
                            headline: format!(
                                "Allocation-free violation in `{}` · unresolved or allocating effect",
                                summary.display_name
                            ),
                            witness_tree: String::new(),
                            condition_note: None,
                            size_note: None,
                            call_edges: 0,
                            cold: false,
                        }
                    };
                    self.alloc_free_violations.push((owner, span, projected));
                }
            }
        }

        if self.config.report_path.is_some() || self.config.report_dir.is_some() {
            self.report = Some(CrateReport::build_with_options(
                crate_name,
                &analysis.graph,
                &analysis.result,
                &skip_nodes,
                &alloc_free_nodes,
            ));
        }
        if self.config.cache_out_path.is_some() || self.config.cache_dir.is_some() {
            let mut cache =
                CrateSummaryCache::from_analysis(crate_name, &analysis.graph, &analysis.result);
            cache.trait_impls = analysis.local_trait_impls;
            cache.unresolved_virtual_methods = analysis.unresolved_virtual_methods;
            self.summary_cache = Some(cache);
        }
    }

    fn check_expr(&mut self, cx: &LateContext<'tcx>, expr: &'tcx Expr<'tcx>) {
        if self.quiet {
            return;
        }
        let proj = project_to_user_span(expr.span);
        if proj.is_dummy() {
            return;
        }
        let key = AnchorKey {
            lo: proj.lo(),
            hi: proj.hi(),
        };
        if let Some(entry) = self.pending.get_mut(&key)
            && !entry.emitted
            && entry.owner == expr.hir_id.owner.def_id
        {
            entry.emitted = true;
            emit_diagnostic(cx, expr.hir_id, entry.span, &entry.projected);
        }
    }

    fn check_crate_post(&mut self, cx: &LateContext<'tcx>) {
        if !self.quiet {
            let mut emitted_spans: FxHashSet<(BytePos, BytePos)> = FxHashSet::default();
            for key in &self.order {
                if let Some(entry) = self.pending.get_mut(key)
                    && entry.emitted
                {
                    emitted_spans.insert((entry.span.lo(), entry.span.hi()));
                }
            }

            for key in &self.order {
                if let Some(entry) = self.pending.get_mut(key) {
                    if entry.emitted {
                        continue;
                    }
                    if !emitted_spans.insert((entry.span.lo(), entry.span.hi())) {
                        entry.emitted = true;
                        continue;
                    }
                    entry.emitted = true;
                    let owner_hir_id = cx.tcx.local_def_id_to_hir_id(entry.owner);
                    emit_diagnostic(cx, owner_hir_id, entry.span, &entry.projected);
                }
            }

            for (owner, span, projected) in &self.alloc_free_violations {
                let owner_hir_id = cx.tcx.local_def_id_to_hir_id(*owner);
                cx.tcx.emit_node_span_lint(
                    HEAP_ALLOC_FREE_VIOLATION,
                    owner_hir_id,
                    *span,
                    HeapGuardDiag(projected),
                );
            }
        }

        if self.report.is_none() && self.summary_cache.is_none() {
            return;
        }

        // Write optional structured JSON report
        let crate_sym = cx.tcx.crate_name(rustc_hir::def_id::LOCAL_CRATE);
        let crate_name = crate_sym.as_str();
        let is_bin = cx.tcx.entry_fn(()).is_some();

        if let Some(report) = &self.report {
            let report_path = self.config.report_path.clone().or_else(|| {
                self.config.report_dir.as_ref().map(|dir| {
                    if is_bin {
                        dir.join(format!("{crate_name}.bin.report.json"))
                    } else {
                        dir.join(format!("{crate_name}.report.json"))
                    }
                })
            });
            if let Some(path) = report_path
                && let Err(err) = report.write_json(&path)
            {
                cx.tcx.dcx().warn(format!(
                    "heapguard: failed to write the JSON report: {}",
                    error_chain(&err)
                ));
            }
        }

        // Write optional cross-crate summary cache (use `.bin.cache.json` for binaries so
        // binary crates export their trait impls for `--closed-world` without clobbering a
        // library crate of the same name).
        if let Some(cache) = &self.summary_cache {
            let cache_path = self.config.cache_out_path.clone().or_else(|| {
                self.config.cache_dir.as_ref().map(|dir| {
                    if is_bin {
                        dir.join(format!("{crate_name}.bin.cache.json"))
                    } else {
                        dir.join(format!("{crate_name}.cache.json"))
                    }
                })
            });
            if let Some(path) = cache_path
                && let Err(err) = cache.save_json(&path)
            {
                cx.tcx.dcx().warn(format!(
                    "heapguard: failed to write the summary cache: {}",
                    error_chain(&err)
                ));
            }
        }
    }
}

fn lint_for_category(category: LintCategory) -> &'static Lint {
    match category {
        LintCategory::HeapAllocation => HEAP_ALLOCATION,
        LintCategory::HeapReallocation => HEAP_REALLOCATION,
        LintCategory::HeapDeallocation => HEAP_DEALLOCATION,
        LintCategory::HeapConditionalAllocation => HEAP_CONDITIONAL_ALLOCATION,
        LintCategory::HeapTransitiveAllocation => HEAP_TRANSITIVE_ALLOCATION,
        LintCategory::HeapUnknownEffect => HEAP_UNKNOWN_EFFECT,
    }
}

struct HeapGuardDiag<'b>(&'b ProjectedDiagnostic);

impl<'a> Diagnostic<'a> for HeapGuardDiag<'_> {
    fn into_diag(self, dcx: DiagCtxtHandle<'a>, level: rustc_errors::Level) -> Diag<'a> {
        let mut diag = Diag::new(dcx, level, self.0.headline.clone());
        if !self.0.witness_tree.is_empty() {
            diag.note(format!("allocation witness:\n{}", self.0.witness_tree));
        }
        if let Some(cond) = &self.0.condition_note {
            diag.note(cond.clone());
        }
        if let Some(size) = &self.0.size_note {
            diag.note(size.clone());
        }
        if self.0.cold {
            diag.note(
                "cold path: runs only on the way to a panic or an `Err` return, or in a `#[cold]` function",
            );
        }
        diag
    }
}

fn emit_diagnostic(
    cx: &LateContext<'_>,
    hir_id: HirId,
    span: Span,
    projected: &ProjectedDiagnostic,
) {
    let lint = lint_for_category(projected.category);
    cx.tcx
        .emit_node_span_lint(lint, hir_id, span, HeapGuardDiag(projected));
}

fn kind_priority(kind: AllocationKind) -> u8 {
    match kind {
        AllocationKind::Direct => 0,
        AllocationKind::Conditional => 1,
        AllocationKind::Transitive => 2,
        AllocationKind::Reallocation => 3,
        AllocationKind::Unknown => 4,
        AllocationKind::Deallocation => 5,
    }
}

/// `err` and each of its sources, joined by `: `.
fn error_chain(err: &dyn std::error::Error) -> String {
    let mut out = err.to_string();
    let mut source = err.source();
    while let Some(cause) = source {
        out.push_str(": ");
        out.push_str(&cause.to_string());
        source = cause.source();
    }
    out
}

#[cfg(test)]
mod tests {
    use heapguard_report::{CrateReport, CrateSummaryCache};
    use std::fs;
    use std::path::Path;
    use std::process::Command;
    use std::sync::Once;

    /// Points Dylint at the workspace's `heapguard-driver`. Dylint's driver builder would build
    /// `dylint_driver` from crates.io, which does not compile on the pinned nightly; it takes a
    /// driver that is already in `$DYLINT_HOME/drivers/<toolchain>/` instead. That directory is
    /// under the target directory, so the tests leave `~/.dylint_drivers` alone.
    fn use_workspace_driver() {
        static DRIVER: Once = Once::new();
        DRIVER.call_once(|| {
            // `<target>/<profile>/deps/<test>`
            let exe = std::env::current_exe().expect("test executable path");
            let target = exe.ancestors().nth(3).expect("target directory");
            let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
            let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
            let status = Command::new(cargo)
                .args(["build", "-p", "heapguard-driver", "--target-dir"])
                .arg(target)
                .current_dir(&workspace)
                .status()
                .expect("run `cargo build -p heapguard-driver`");
            assert!(status.success(), "`cargo build -p heapguard-driver` failed");

            let built = target
                .join("debug")
                .join(format!("dylint-driver{}", std::env::consts::EXE_SUFFIX));
            let home = target.join("dylint");
            let dir = home.join("drivers").join(env!("RUSTUP_TOOLCHAIN"));
            fs::create_dir_all(&dir).expect("create the driver directory");
            // Dylint runs `dylint-driver`; Windows needs the `.exe` name as well.
            for name in ["dylint-driver", "dylint-driver.exe"] {
                fs::copy(&built, dir.join(name)).expect("copy dylint-driver");
            }
            #[expect(
                unsafe_code,
                reason = "the tests point Dylint at the driver of this build through the environment"
            )]
            // SAFETY: set once, before any test of this binary starts Dylint, which reads it.
            unsafe {
                std::env::set_var("DYLINT_HOME", &home);
            }
        });
    }

    #[test]
    fn ui_tests() {
        use_workspace_driver();
        dylint_testing::ui::Test::src_base(env!("CARGO_PKG_NAME"), "ui")
            .rustc_flags(["--edition=2024"])
            .run();
    }

    #[test]
    fn structured_json_report_and_summary_cache() {
        use_workspace_driver();
        let dir = tempfile::tempdir().expect("create tempdir");
        let report_path = dir.path().join("report.json");
        let cache_path = dir.path().join("summary_cache.json");
        let ui_dir = dir.path().join("ui_report");
        fs::create_dir_all(&ui_dir).expect("create ui_report dir");

        fs::write(
            ui_dir.join("sample.rs"),
            r"//! A function that allocates and one that does not.

fn alloc_u64() -> Box<u64> {
    Box::new(42u64)
}

fn free_fn(x: u64) -> u64 {
    x + 1
}

fn main() {
    let _ = alloc_u64();
    let _ = free_fn(1);
}
",
        )
        .expect("write sample.rs");

        fs::write(
            ui_dir.join("sample.stderr"),
            r"warning: Heap allocation · 8 bytes
  --> $DIR/sample.rs:4:5
   |
LL |     Box::new(42u64)
   |     ^^^^^^^^^^^^^^^
   |
   = note: allocation witness:
           alloc_u64()
             └─ std::boxed::Box::<u64>::new()
                  └─ alloc::alloc::exchange_malloc()
                       └─ allocator::allocate()
   = note: allocation size: 8 bytes
   = note: `#[warn(heap_allocation)]` on by default

warning: Transitive allocation · 1 call edge
  --> $DIR/sample.rs:12:13
   |
LL |     let _ = alloc_u64();
   |             ^^^^^^^^^^^
   |
   = note: allocation witness:
           main()
             └─ alloc_u64()
                  └─ std::boxed::Box::<u64>::new()
                       └─ alloc::alloc::exchange_malloc()
                            └─ allocator::allocate()
   = note: allocation size: 8 bytes
   = note: `#[warn(heap_transitive_allocation)]` on by default

warning: 2 warnings emitted

",
        )
        .expect("write sample.stderr");

        let toml_cfg = format!(
            "[heapguard_lint]\nreport_path = {:?}\ncache_out_path = {:?}\n",
            report_path.to_string_lossy(),
            cache_path.to_string_lossy()
        );

        dylint_testing::ui::Test::src_base(env!("CARGO_PKG_NAME"), &ui_dir)
            .dylint_toml(toml_cfg)
            .run();

        let report_raw = fs::read_to_string(&report_path).expect("read generated JSON report");
        let report: CrateReport =
            serde_json::from_str(&report_raw).expect("deserialize CrateReport");
        assert_eq!(report.schema_version, 1);
        assert!(
            report
                .functions
                .iter()
                .any(|f| f.display_name == "alloc_u64" && f.effects.may_allocate())
        );
        assert!(
            report
                .functions
                .iter()
                .any(|f| f.display_name == "free_fn" && f.allocation_free)
        );
        assert!(
            report
                .diagnostics
                .iter()
                .any(|d| d.headline == "Heap allocation · 8 bytes")
        );

        let cache = CrateSummaryCache::load_json(&cache_path).expect("load CrateSummaryCache");
        assert_eq!(cache.schema_version, 1);
        assert!(cache.summaries.contains_key("alloc_u64"));
        assert!(cache.summaries["alloc_u64"].effects.may_allocate());
        assert!(cache.summaries["free_fn"].effects.is_allocation_free());
    }
}
