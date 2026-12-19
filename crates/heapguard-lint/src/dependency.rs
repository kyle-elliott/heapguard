//! The pass of a crate that the workspace depends on (`--mode cached`): it writes the summaries of
//! the crate beside its build artifacts, where the crates that use it read them, and emits
//! nothing.

use crate::crate_id::local_package;
use crate::{error_chain, extractor_config};
use heapguard_analysis::NameRenderer;
use heapguard_report::{CrateId, CrateSummaryCache, LintRunConfig, TargetKind};
use heapguard_rustc::{CrateAnalysis, dependency_summary_path};
use rustc_hir::def_id::LOCAL_CRATE;
use rustc_lint::{LateContext, LateLintPass};

/// The late pass of a dependency. It declares no lints: rustc runs a pass without lints also under
/// the `--cap-lints allow` that Cargo gives the packages of a registry, which leaves out a pass
/// whose lints are all allowed.
pub(crate) struct DependencyPass {
    config: LintRunConfig,
}

impl DependencyPass {
    /// The pass of a dependency under the configuration of the run.
    pub(crate) const fn new(config: LintRunConfig) -> Self {
        Self { config }
    }
}

dylint_linting::impl_lint_pass!(DependencyPass => []);

impl<'tcx> LateLintPass<'tcx> for DependencyPass {
    fn check_crate(&mut self, cx: &LateContext<'tcx>) {
        let tcx = cx.tcx;
        let Some(path) = dependency_summary_path(tcx) else {
            return;
        };
        let analysis = CrateAnalysis::analyze_crate(tcx, &extractor_config(&self.config, true));
        let crate_name = tcx.crate_name(LOCAL_CRATE);
        let id = CrateId {
            crate_name: crate_name.as_str(),
            package: &local_package(crate_name.as_str()),
            target_kind: TargetKind::Lib,
        };
        let exported = analysis.exported_names();
        let mut cache = CrateSummaryCache::from_analysis(
            id,
            tcx.stable_crate_id(LOCAL_CRATE).as_u64(),
            &analysis.graph,
            &analysis.result,
            &NameRenderer::new(&analysis.graph.names, &exported),
        );
        cache.rule_matches = analysis.rule_matches_by_crate;
        if let Err(err) = cache.save_json(&path) {
            tcx.dcx().warn(format!(
                "heapguard: failed to write the summaries of a dependency: {}",
                error_chain(&err)
            ));
        }
    }
}
