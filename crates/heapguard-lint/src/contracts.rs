//! The violations of the trait contracts of the run (`--contract`): the impls of contracted
//! trait methods that the analysis of a crate checked and that break their contract, as
//! diagnostics where the crate defines them, as entries of its report, and in its summaries.

use heapguard_analysis::NameRenderer;
use heapguard_report::{
    ContractViolation, DiagnosticFilter, FunctionEffects, ProjectedDiagnostic,
    project_extended_site, project_site, project_unknown_site,
};
use heapguard_rustc::CrateAnalysis;
use rustc_hir::def_id::LocalDefId;

/// The violation of a contract by an impl method that the analyzed crate defines, as its
/// diagnostic shows it.
pub(crate) struct LocalViolation {
    /// The impl method.
    pub(crate) owner: LocalDefId,
    /// The diagnostic.
    pub(crate) projected: ProjectedDiagnostic,
}

/// The violations of contracts that `filter` keeps: the diagnostics of those of the crate that
/// the analysis checked, whose names `names` renders, and the entries of the report: those that
/// the analysis checked and those of the summaries that it read.
pub(crate) fn checked_violations(
    analysis: &CrateAnalysis<'_>,
    names: &NameRenderer<'_>,
    filter: DiagnosticFilter,
) -> (Vec<LocalViolation>, Vec<ContractViolation>) {
    let mut local = Vec::new();
    let mut entries = Vec::new();
    for breach in analysis.contract_violations(names) {
        if !breach.violation.is_kept_by(filter) {
            continue;
        }
        if let Some(owner) = breach.local
            && let Some(function) =
                FunctionEffects::of(&analysis.result, breach.node, &analysis.async_bodies)
        {
            let witnesses = &analysis.result.witnesses;
            let site = if breach.violation.unknown {
                function
                    .unknown_site
                    .map(|unknown| project_unknown_site(unknown, witnesses, names))
            } else if breach.violation.foreign_alloc {
                function
                    .extended_sites
                    .iter()
                    .find(|site| filter.denies(site.effect))
                    .map(|site| project_extended_site(site, witnesses, names))
            } else {
                function
                    .primary_site
                    .map(|site| project_site(site, witnesses, names))
            };
            if let Some(mut projected) = site {
                projected.headline = format!(
                    "Contract violation in `{}` · {} · {}",
                    breach.violation.function, breach.violation.contract, projected.headline
                );
                local.push(LocalViolation { owner, projected });
            }
        }
        entries.push(breach.violation);
    }
    entries.extend(
        analysis
            .dependency_contract_violations
            .values()
            .flatten()
            .filter(|violation| violation.is_kept_by(filter))
            .cloned(),
    );
    (local, entries)
}
