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

mod contracts;
mod crate_id;
mod dependency;

use contracts::LocalViolation;
use crate_id::{local_package, local_target_kind};
use dependency::DependencyPass;
use heapguard_analysis::{ConditionKind, NameRenderer, NodeId, WitnessStore};
use heapguard_report::{
    CrateId, CrateReport, CrateSummaryCache, DiagnosticFilter, FunctionEffects, LintCategory,
    LintRunConfig, ProjectedDiagnostic, ReportNodes, SELF_CHECK_ENV, SUMMARY_OPTIONS_ENV,
    WorkspaceChaIndex, project_extended_site, project_site, project_unknown_site,
    select_diagnostic_sites,
};
use heapguard_rustc::{CrateAnalysis, ExtractorConfig, SummarySources, project_to_user_span};
use rustc_errors::{Diag, DiagCtxtHandle, Diagnostic};
use rustc_hash::{FxHashMap, FxHashSet};
use rustc_hir::{Expr, HirId, def_id::LocalDefId};
use rustc_lint::{LateContext, LateLintPass, Lint, LintStore};
use rustc_session::Session;
use rustc_span::{BytePos, Span, Symbol};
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
    "expression transitively allocates heap memory through callees"
}

dylint_linting::declare_lint! {
    /// Unknown allocation effect (e.g. unresolved dynamic dispatch, function pointer, or opaque callee).
    pub HEAP_UNKNOWN_EFFECT,
    Warn,
    "expression has an unknown heap allocation effect"
}

dylint_linting::declare_lint! {
    /// Function marked allocation-free (`#[doc(alias = "heapguard::alloc_free")]` or `/// @heapguard:alloc_free`)
    /// may allocate or has unresolved heap effects. A generic function that is allocation-free
    /// under its conditions (the calls through its type parameters) holds when each of its
    /// instances in the crate is allocation-free, as `--assert-alloc-free` checks those of the
    /// workspace.
    pub HEAP_ALLOC_FREE_VIOLATION,
    Deny,
    "function marked allocation-free may allocate or has unknown heap effects"
}

dylint_linting::declare_lint! {
    /// Method of a trait impl that breaks the contract of its trait method (`--contract`,
    /// `[contracts]` of `heapguard.toml`): under `alloc-free`, it may allocate or has unresolved
    /// heap effects. A `dyn` call of the method assumes the contract.
    pub HEAP_CONTRACT_VIOLATION,
    Deny,
    "method breaks the allocation contract of its trait method"
}

dylint_linting::impl_lint_pass!(HeapGuardPass => [
    HEAP_ALLOCATION,
    HEAP_REALLOCATION,
    HEAP_DEALLOCATION,
    HEAP_CONDITIONAL_ALLOCATION,
    HEAP_TRANSITIVE_ALLOCATION,
    HEAP_UNKNOWN_EFFECT,
    HEAP_ALLOC_FREE_VIOLATION,
    HEAP_CONTRACT_VIOLATION,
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
    lint_store.register_lints(&HeapGuardPass::lint_vec());
    // Cargo checks a crate again when a variable of its dep-info changes: a dependency that
    // Cargo holds fresh keeps summaries made with the options of the run.
    let summary_options = std::env::var(SUMMARY_OPTIONS_ENV).ok();
    sess.env_depinfo.lock().insert((
        Symbol::intern(SUMMARY_OPTIONS_ENV),
        summary_options.as_deref().map(Symbol::intern),
    ));
    let mut config = LintRunConfig::of_run().unwrap_or_else(|| {
        dylint_linting::init_config(sess);
        dylint_linting::config_or_default(env!("CARGO_PKG_NAME"))
    });
    config.overlay_env();
    if config.is_dependency() {
        lint_store.register_late_lint_pass(Box::new(move |_| {
            Box::new(DependencyPass::new(config.clone()))
        }));
    } else {
        lint_store.register_late_lint_pass(Box::new(move |_| {
            Box::new(HeapGuardPass::new(config.clone()))
        }));
    }
}

/// The user span of an expression and the local function whose body holds it: `check_expr` emits
/// the diagnostic of that function at that span at the expression.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct AnchorKey {
    owner: LocalDefId,
    lo: BytePos,
    hi: BytePos,
}

impl AnchorKey {
    fn of(owner: LocalDefId, span: Span) -> Self {
        Self {
            owner,
            lo: span.lo(),
            hi: span.hi(),
        }
    }
}

/// An expression diagnostic that waits for its expression or the end of the crate.
struct PendingDiagnostic {
    /// The local function whose body holds the call.
    owner: LocalDefId,
    /// The user span of the call; dummy for a call without a location.
    span: Span,
    projected: ProjectedDiagnostic,
    emitted: bool,
}

/// The late lint pass that analyzes the crate and emits the diagnostics.
struct HeapGuardPass {
    config: LintRunConfig,
    /// The expression diagnostics ([`select_diagnostic_sites`]), in source order.
    pending: Vec<PendingDiagnostic>,
    /// The index in `pending` of the diagnostic of each function at each user span: there is one
    /// per function and span, so a macro expansion (`format!()`, `vec![]`) reports once at its
    /// invocation in each function that it expands into.
    pending_at: FxHashMap<AnchorKey, usize>,
    /// Violations of in-source `alloc_free` markers to emit in `check_crate_post`, each with the
    /// note of the conditions of a generic function ([`conditions_note`]).
    alloc_free_violations: Vec<(LocalDefId, Span, ProjectedDiagnostic, Option<String>)>,
    /// Violations of trait contracts by the impl methods of the crate, to emit in
    /// `check_crate_post`.
    contract_violations: Vec<LocalViolation>,
    /// Structured JSON report prepared in `check_crate` and written to its file in
    /// `check_crate_post`.
    report: Option<(PathBuf, CrateReport)>,
    /// Cross-crate summary cache prepared in `check_crate` and written to its file in
    /// `check_crate_post`.
    summary_cache: Option<(PathBuf, CrateSummaryCache)>,
    /// The file of the self-check of `cargo heapguard doctor` ([`SELF_CHECK_ENV`]), which the
    /// pass runs in place of the analysis.
    self_check: Option<PathBuf>,
}

impl HeapGuardPass {
    /// The pass of a workspace member under the configuration of the run (`dylint.toml`,
    /// `HEAPGUARD_CONFIG_PATH` and the legacy `HEAPGUARD_*` variables).
    fn new(config: LintRunConfig) -> Self {
        Self {
            config,
            pending: Vec::new(),
            pending_at: FxHashMap::default(),
            alloc_free_violations: Vec::new(),
            contract_violations: Vec::new(),
            report: None,
            summary_cache: None,
            self_check: std::env::var_os(SELF_CHECK_ENV).map(PathBuf::from),
        }
    }
}

/// The configuration of the analysis of the crate under compilation, a workspace member or a
/// `dependency` ([`ExtractorConfig::dependency`]), from the configuration of the run.
fn extractor_config(
    config: &LintRunConfig,
    dependency: bool,
    exports_summaries: bool,
) -> ExtractorConfig {
    let cha_index = config
        .cha_index_path
        .as_ref()
        .filter(|_| !dependency)
        .and_then(|p| WorkspaceChaIndex::load_json(p).ok());
    ExtractorConfig {
        max_recursion: config.max_recursion,
        max_fn_targets: config.max_fn_targets,
        max_conditions: config.max_conditions,
        max_specializations: config.max_specializations,
        include_unwind_paths: config.include_unwind_paths,
        include_drops: config.include_drops,
        custom_allocators: config.custom_allocators.clone(),
        assume_alloc_free: config.assume_alloc_free.clone(),
        contracts: config.contracts.clone(),
        summaries: SummarySources {
            cache_dir: config.cache_dir.clone(),
            files: config.summary_cache_paths.clone(),
            dependencies: !config.workspace_members.is_empty(),
        },
        dependency,
        exports_summaries,
        cha_index,
    }
}

impl<'tcx> LateLintPass<'tcx> for HeapGuardPass {
    fn check_crate(&mut self, cx: &LateContext<'tcx>) {
        let tcx = cx.tcx;
        if let Some(path) = &self.self_check {
            if let Err(err) = heapguard_rustc::self_check(tcx).save_json(path) {
                tcx.dcx().warn(format!(
                    "heapguard: failed to write the self-check: {}",
                    error_chain(&err)
                ));
            }
            return;
        }
        let crate_sym = tcx.crate_name(rustc_hir::def_id::LOCAL_CRATE);
        let crate_name = crate_sym.as_str();
        // Skip Cargo `build.rs` scripts so workspace reports focus on target library/binary crates.
        if crate_name == "build_script_build" {
            return;
        }
        let is_bin = tcx.entry_fn(()).is_some();
        let package = local_package(crate_name);
        let crate_id = CrateId {
            crate_name,
            package: &package,
            target_kind: local_target_kind(tcx.sess, is_bin, &self.config.target_kinds),
        };
        let stable_crate_id = tcx.stable_crate_id(rustc_hir::def_id::LOCAL_CRATE).as_u64();
        let report_path = self.config.report_destination(crate_id);
        let cache_path = self.config.cache_destination(crate_id, stable_crate_id);
        // The other members read the summaries without MIR when the run summarizes the
        // dependencies.
        let exports_summaries = cache_path.is_some() && !self.config.workspace_members.is_empty();
        let extractor_cfg = extractor_config(&self.config, false, exports_summaries);
        let analysis = CrateAnalysis::analyze_crate(tcx, &extractor_cfg);
        let names = analysis.renderer();
        let filter = self.config.filter();
        let report_wanted = report_path.is_some();

        let skip_nodes: FxHashSet<NodeId> = if self.config.skip_derive_macros {
            analysis
                .derive_owners
                .iter()
                .filter_map(|owner| analysis.local_nodes.get(owner).copied())
                .collect()
        } else {
            FxHashSet::default()
        };
        // The terminal and the report show the calls of the root body of each local function;
        // an instance of a generic one reports its effects at the call that reaches it.
        let diagnostic_sites = if self.config.quiet && !report_wanted {
            Vec::new()
        } else {
            select_diagnostic_sites(&analysis.graph, &analysis.result, filter, |edge| {
                analysis.edge_owners.contains_key(&edge.id) && !skip_nodes.contains(&edge.caller)
            })
        };
        if !self.config.quiet {
            self.pending = diagnostic_sites
                .iter()
                .map(|&(edge, site)| PendingDiagnostic {
                    owner: analysis.edge_owners[&edge.id],
                    span: analysis.edge_spans[&edge.id],
                    projected: project_site(site, &analysis.result.witnesses, &names),
                    emitted: false,
                })
                .collect();
            self.pending
                .sort_by_key(|entry| (entry.span.lo(), entry.span.hi()));
            self.pending_at = self
                .pending
                .iter()
                .enumerate()
                .filter(|(_, entry)| !entry.span.is_dummy())
                .map(|(index, entry)| (AnchorKey::of(entry.owner, entry.span), index))
                .collect();
        }

        let alloc_free_nodes: FxHashSet<NodeId> = analysis
            .alloc_free_owners
            .iter()
            .filter_map(|owner| analysis.local_nodes.get(owner).copied())
            .collect();

        if !self.config.quiet {
            for &owner in &analysis.alloc_free_owners {
                let Some(&node_id) = analysis.local_nodes.get(&owner) else {
                    continue;
                };
                let Some(function) =
                    FunctionEffects::of(&analysis.result, node_id, &analysis.async_bodies)
                else {
                    continue;
                };
                // An allocation of a foreign allocator fails the check under
                // `--deny-foreign-alloc`.
                let denied =
                    |function: &FunctionEffects<'_>| filter.denies(function.extended_effects);
                let free = function.is_allocation_free(filter.ignore_cold) && !denied(&function);
                let free_if_conditions = !free
                    && function.is_allocation_free_if_conditions(filter.ignore_cold)
                    && !denied(&function);
                // A generic function that is allocation-free under its conditions fails through
                // the first instance in the crate that is not allocation-free.
                let failing_instance = if free_if_conditions {
                    crate_instances(&analysis, node_id).find(|(_, instance)| {
                        !instance.is_allocation_free(filter.ignore_cold) || denied(instance)
                    })
                } else {
                    None
                };
                if !free && (!free_if_conditions || failing_instance.is_some()) {
                    let span = tcx.def_span(owner.to_def_id());
                    let mut name = names.name(analysis.graph.node(node_id).name).to_string();
                    let note = conditions_note(
                        &analysis,
                        &names,
                        &name,
                        &function,
                        filter.ignore_cold,
                        free_if_conditions,
                    );
                    let function = match failing_instance {
                        Some((instance_node, instance)) => {
                            name = format!(
                                "{name}` · instance `{}",
                                names.name(analysis.graph.node(instance_node).name)
                            );
                            instance
                        }
                        None => function,
                    };
                    let site =
                        violation_site(&function, filter, &analysis.result.witnesses, &names);
                    let projected = if let Some(mut p) = site {
                        p.headline =
                            format!("Allocation-free violation in `{name}` · {}", p.headline);
                        p
                    } else {
                        ProjectedDiagnostic {
                            category: LintCategory::HeapUnknownEffect,
                            headline: format!(
                                "Allocation-free violation in `{name}` · unresolved or allocating effect"
                            ),
                            witness_tree: String::new(),
                            condition: None,
                            size: None,
                            call_edges: 0,
                            cold: false,
                        }
                    };
                    self.alloc_free_violations
                        .push((owner, span, projected, note));
                }
            }
        }

        let (local_violations, contract_violations) = if self.config.contracts.is_empty() {
            (Vec::new(), Vec::new())
        } else {
            contracts::checked_violations(&analysis, &names, filter)
        };
        if !self.config.quiet {
            self.contract_violations = local_violations;
        }

        if let Some(path) = report_path {
            let mut report = CrateReport::build(
                crate_id,
                is_bin,
                &analysis.graph,
                &analysis.result,
                ReportNodes {
                    skip: &skip_nodes,
                    asserted_alloc_free: &alloc_free_nodes,
                    async_bodies: &analysis.async_bodies,
                    conditional_instances: &analysis.conditional_instances,
                },
                &diagnostic_sites,
                &names,
                &analysis,
            );
            report.rule_matches.clone_from(&analysis.rule_matches);
            report.contract_violations = contract_violations;
            self.report = Some((path, report));
        }
        if let Some(path) = cache_path {
            // Other crates read the cache: its names print as they see them.
            let exported = analysis.exported_names();
            let exported = NameRenderer::new(&analysis.graph.names, &exported);
            let mut cache = CrateSummaryCache::from_analysis(
                crate_id,
                stable_crate_id,
                &analysis.graph,
                &analysis.result,
                &exported,
            );
            cache.trait_impls = analysis.local_trait_impls(&exported);
            cache
                .unresolved_virtual_methods
                .clone_from(&analysis.unresolved_virtual_methods);
            self.summary_cache = Some((path, cache));
        }
    }

    fn check_expr(&mut self, cx: &LateContext<'tcx>, expr: &'tcx Expr<'tcx>) {
        if self.config.quiet {
            return;
        }
        let proj = project_to_user_span(expr.span);
        if proj.is_dummy() {
            return;
        }
        if let Some(&index) = self
            .pending_at
            .get(&AnchorKey::of(expr.hir_id.owner.def_id, proj))
            && let entry = &mut self.pending[index]
            && !entry.emitted
        {
            entry.emitted = true;
            emit_diagnostic(cx, expr.hir_id, entry.span, &entry.projected);
        }
    }

    fn check_crate_post(&mut self, cx: &LateContext<'tcx>) {
        if !self.config.quiet {
            for entry in self.pending.iter_mut().filter(|entry| !entry.emitted) {
                entry.emitted = true;
                let owner_hir_id = cx.tcx.local_def_id_to_hir_id(entry.owner);
                // A call without a location reports at its function.
                let span = if entry.span.is_dummy() {
                    cx.tcx.def_span(entry.owner)
                } else {
                    entry.span
                };
                emit_diagnostic(cx, owner_hir_id, span, &entry.projected);
            }

            for (owner, span, projected, note) in &self.alloc_free_violations {
                let owner_hir_id = cx.tcx.local_def_id_to_hir_id(*owner);
                cx.tcx.emit_node_span_lint(
                    HEAP_ALLOC_FREE_VIOLATION,
                    owner_hir_id,
                    *span,
                    HeapGuardDiag(projected, note.as_deref()),
                );
            }
            for violation in &self.contract_violations {
                cx.tcx.emit_node_span_lint(
                    HEAP_CONTRACT_VIOLATION,
                    cx.tcx.local_def_id_to_hir_id(violation.owner),
                    cx.tcx.def_span(violation.owner),
                    HeapGuardDiag(&violation.projected, None),
                );
            }
        }

        if let Some((path, report)) = &self.report
            && let Err(err) = report.save_json(path)
        {
            cx.tcx.dcx().warn(format!(
                "heapguard: failed to write the JSON report: {}",
                error_chain(&err)
            ));
        }
        // Each compilation of a crate writes a cache file of its own, so it exports its trait impls
        // for `--closed-world` without overwriting the cache of another crate of its name.
        if let Some((path, cache)) = &self.summary_cache
            && let Err(err) = cache.save_json(path)
        {
            cx.tcx.dcx().warn(format!(
                "heapguard: failed to write the summary cache: {}",
                error_chain(&err)
            ));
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

/// A diagnostic with the notes of its site, then an extra note.
struct HeapGuardDiag<'b>(&'b ProjectedDiagnostic, Option<&'b str>);

impl<'a> Diagnostic<'a> for HeapGuardDiag<'_> {
    fn into_diag(self, dcx: DiagCtxtHandle<'a>, level: rustc_errors::Level) -> Diag<'a> {
        let mut diag = Diag::new(dcx, level, self.0.headline.clone());
        for note in self.0.notes() {
            diag.note(note.into_owned());
        }
        if let Some(note) = self.1 {
            diag.note(note.to_owned());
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
        .emit_node_span_lint(lint, hir_id, span, HeapGuardDiag(projected, None));
}

/// The site that the allocation-free violation of `function` shows under `filter`, its names in
/// `names`: the path to an allocation of a foreign allocator that `filter` denies when that alone
/// fails the check; where cold paths are left out, a hot unknown behind a cold allocation, as a
/// cold allocation does not fail the check; else the primary site; else the unknown, for a
/// function without a site (more conditions than it keeps).
fn violation_site(
    function: &FunctionEffects<'_>,
    filter: DiagnosticFilter,
    witnesses: &WitnessStore,
    names: &NameRenderer<'_>,
) -> Option<ProjectedDiagnostic> {
    if function.is_allocation_free(filter.ignore_cold)
        && let Some(site) = function
            .extended_sites
            .iter()
            .find(|site| filter.denies(site.effect))
    {
        return Some(project_extended_site(site, witnesses, names));
    }
    let hot_unknown = function.unknown_site.filter(|unknown| {
        filter.ignore_cold && !unknown.cold && function.primary_site.is_some_and(|site| site.cold)
    });
    match (hot_unknown, function.primary_site) {
        (Some(unknown), _) => Some(project_unknown_site(unknown, witnesses, names)),
        (None, Some(site)) => Some(project_site(site, witnesses, names)),
        (None, None) => function
            .unknown_site
            .map(|unknown| project_unknown_site(unknown, witnesses, names)),
    }
}

/// The note of the violation of the marker of the generic function `name`, whose effects are
/// `function`, that has conditions (those outside cold paths under `ignore_cold`), in the order of
/// the report: hot first, trait methods before drops, fewer call edges, text. When it is
/// allocation-free under them (`free_if_conditions`, so an instance fails), what it is
/// allocation-free if; else the conditions. None without conditions.
fn conditions_note(
    analysis: &CrateAnalysis<'_>,
    names: &NameRenderer<'_>,
    name: &str,
    function: &FunctionEffects<'_>,
    ignore_cold: bool,
    free_if_conditions: bool,
) -> Option<String> {
    let mut conditions: Vec<_> = function
        .conditions
        .iter()
        .filter(|(_, site)| !(ignore_cold && site.cold))
        .map(|(_, site)| {
            let condition = analysis.graph.conditions.get(site.condition);
            (
                site.cold,
                condition.kind == ConditionKind::Drop,
                site.call_edges,
                names.name(condition.name),
            )
        })
        .collect();
    if conditions.is_empty() {
        return None;
    }
    conditions.sort();
    let mut list = String::new();
    for (index, (.., text)) in conditions.iter().enumerate() {
        if index > 0 {
            list.push_str(if index + 1 == conditions.len() {
                " and "
            } else {
                ", "
            });
        }
        list.push('`');
        list.push_str(text);
        list.push('`');
    }
    Some(if free_if_conditions {
        let verb = if conditions.len() == 1 { "is" } else { "are" };
        format!("`{name}` is allocation-free if {list} {verb}")
    } else {
        format!("conditions of `{name}`: {list}")
    })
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

/// The analyzed monomorphic instances in this crate of the generic local function of `body`,
/// with their nodes, as `WorkspaceReport::instances_of` lists them across the workspace: the
/// local monomorphic nodes of its definition without conditions of their own.
fn crate_instances<'a>(
    analysis: &'a CrateAnalysis<'_>,
    body: NodeId,
) -> impl Iterator<Item = (NodeId, FunctionEffects<'a>)> {
    let definition = analysis.graph.node(body).item;
    analysis
        .graph
        .nodes()
        .iter()
        .filter(move |node| {
            node.is_local && node.is_generic && !node.is_polymorphic && node.item == definition
        })
        .filter_map(|node| {
            let instance = FunctionEffects::of(&analysis.result, node.id, &analysis.async_bodies)?;
            instance
                .conditions
                .is_empty()
                .then_some((node.id, instance))
        })
}

#[cfg(test)]
mod tests {
    use heapguard_analysis::{ArgExpr, ConditionKind, TyExpr};
    use heapguard_report::{CrateReport, CrateSummaryCache, LintCategory};
    use std::fs;
    use std::path::Path;
    use std::process::Command;
    use std::sync::Once;

    /// Points Dylint at the workspace's `heapguard-driver`, the driver that `cargo-heapguard`
    /// runs, instead of one that Dylint's driver builder would build from the crates.io release
    /// of `dylint_driver`: Dylint takes a driver that is already in
    /// `$DYLINT_HOME/drivers/<toolchain>/`. That directory is under the target directory, so the
    /// tests leave `~/.dylint_drivers` alone.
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
            r"//! A function that allocates, one that does not, one that only frees, and a generic one.

fn alloc_u64() -> Box<u64> {
    Box::new(42u64)
}

fn free_fn(x: u64) -> u64 {
    x + 1
}

fn drop_vec(v: Vec<u64>) -> usize {
    v.len()
}

fn dup<T: Clone>(x: &T) -> T {
    x.clone()
}

fn main() {
    let _ = alloc_u64();
    let _ = free_fn(1);
    let _ = drop_vec(Vec::new());
    let _ = dup(&String::new());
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
  --> $DIR/sample.rs:20:13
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

warning: Transitive allocation · 1 call edge
  --> $DIR/sample.rs:23:13
   |
LL |     let _ = dup(&String::new());
   |             ^^^^^^^^^^^^^^^^^^^
   |
   = note: allocation witness:
           main()
             └─ dup::<std::string::String>()
                  └─ <std::string::String as std::clone::Clone>::clone()
                       └─ Vec::clone()
                            └─ allocator::allocate()
   = note: condition: input-dependent

warning: 3 warnings emitted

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
        assert!(
            report
                .functions
                .iter()
                .any(|f| f.key == "alloc_u64" && f.effects.may_allocate())
        );
        assert!(
            report
                .functions
                .iter()
                .any(|f| f.key == "free_fn" && f.allocation_free)
        );
        // A deallocation does not make a function allocating, as for `--deny-alloc`.
        assert!(
            report
                .functions
                .iter()
                .any(|f| f.key == "drop_vec" && f.effects.may_deallocate() && f.allocation_free)
        );
        // The JSON diagnostics are the ones of the terminal: the call of the body of `dup` through
        // its type parameter is a condition, which no diagnostic reports, and the `String::clone`
        // of its instance `dup::<String>` reports at the call of the instance. The terminal hides
        // deallocations (`heap_deallocation` is allowed by default).
        let mut shown: Vec<(u32, u32, &str)> = report
            .diagnostics
            .iter()
            .filter(|d| d.diagnostic.category != LintCategory::HeapDeallocation)
            .map(|d| (d.span.line, d.span.col, d.diagnostic.headline.as_str()))
            .collect();
        shown.sort_unstable();
        assert_eq!(
            shown,
            [
                (4, 5, "Heap allocation · 8 bytes"),
                (20, 13, "Transitive allocation · 1 call edge"),
                (23, 13, "Transitive allocation · 1 call edge"),
            ]
        );

        let cache = CrateSummaryCache::load_json(&cache_path).expect("load CrateSummaryCache");
        // The cache names the items of its crate as another crate does: after the mark of the
        // crate, which a reader replaces by its label (here, the name).
        let as_read = |frame: &str| {
            let mut out = String::new();
            heapguard_analysis::write_resolved_marks(frame, &mut out, |crate_mark, out| {
                if let heapguard_analysis::CrateMark::Crate { name, .. } = crate_mark {
                    out.push_str(name);
                }
                true
            });
            out
        };
        let alloc_u64 = cache
            .summaries
            .values()
            .find(|summary| {
                summary
                    .witness_frames
                    .first()
                    .is_some_and(|f| as_read(f) == "sample::alloc_u64")
            })
            .expect("a summary whose witness starts at `sample::alloc_u64`");
        assert!(alloc_u64.effects.may_allocate());
        // The body of `dup` has no effect of its own: it is allocation-free if the clone of its
        // type parameter is.
        let dup = report
            .functions
            .iter()
            .find(|f| f.key == "dup::<T>")
            .expect("the body of `dup`");
        assert!(
            !dup.allocation_free && dup.is_allocation_free_if_conditions(false),
            "{dup:?}"
        );
        let conditions: Vec<&str> = dup.conditions.iter().map(|c| c.text.as_str()).collect();
        assert_eq!(conditions, ["<T as std::clone::Clone>::clone"]);
        // `free_fn` and the body of `dup` have no heap effect: the summaries agree with the
        // report, and the summary of `dup` carries its condition.
        let without_effects: Vec<&str> = report
            .functions
            .iter()
            .filter(|f| f.effects.is_allocation_free())
            .map(|f| f.key.as_str())
            .collect();
        assert_eq!(without_effects, ["free_fn", "dup::<T>"]);
        assert_eq!(
            cache
                .summaries
                .values()
                .filter(|summary| summary.effects.is_allocation_free())
                .count(),
            2,
            "the summaries of `free_fn` and `dup` are those without heap effects"
        );
        let with_conditions: Vec<usize> = cache
            .summaries
            .values()
            .map(|summary| summary.conditions.len())
            .filter(|&count| count > 0)
            .collect();
        assert_eq!(
            with_conditions,
            [1],
            "only the summary of `dup` has a condition"
        );
        assert_eq!(cache.conditions.len(), 1);
        assert!(
            cache.conditions[0].text.ends_with("::clone::Clone>::clone"),
            "{:?}",
            cache.conditions[0]
        );
        // Over the parameter `T` of `dup`, which a caller in another crate instantiates.
        let expr = cache.conditions[0]
            .expr
            .as_ref()
            .expect("the condition has an expression");
        assert!(
            matches!(expr.kind, ConditionKind::TraitMethod(_))
                && expr.args == [ArgExpr::Type(TyExpr::Param(0))],
            "{expr:?}"
        );
    }
}
