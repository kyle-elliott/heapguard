//! The summaries of other crates that the analysis of a crate reads: the caches that the workspace
//! members of the run wrote, the summaries that `--mode cached` has each dependency write beside
//! its build artifacts, and explicit cache files. The file of a crate is read at the first call
//! into it, so a crate reads only the summaries of the crates that it calls.

use crate::rustc_util::is_sysroot_crate;
use heapguard_analysis::InstanceId;
use heapguard_report::{CachedFunctionSummary, ContractViolation, CrateSummaryCache, RuleMatches};
use rustc_hash::{FxHashMap, FxHashSet};
use rustc_hir::def_id::CrateNum;
use rustc_middle::ty::TyCtxt;
use rustc_session::config::OutFileName;
use rustc_session::output::filename_for_metadata;
use rustc_structures::CrateType;
use std::cell::OnceCell;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// The extension that replaces that of the metadata of a dependency (`.rmeta`, `.rlib`) in the
/// name of its summaries: `libfoo-1a2b.rmeta` has them in `libfoo-1a2b.heapguard.json`.
const SUMMARY_EXTENSION: &str = "heapguard.json";

/// Where the analysis of a crate finds the summaries of other crates.
#[derive(Debug, Clone, Default)]
pub struct SummarySources {
    /// The directory of the caches of the workspace members of the run
    /// (`<package>.<crate>.<kind>.<stable crate id>.cache.json`).
    pub cache_dir: Option<PathBuf>,
    /// Cache files to read for the crates that they name, besides those of `cache_dir`.
    pub files: Vec<PathBuf>,
    /// The dependencies wrote their summaries beside their build artifacts
    /// ([`dependency_summary_path`]).
    pub dependencies: bool,
}

/// The file beside the metadata of the local crate that receives its summaries as a dependency
/// (`--mode cached`), where the crates that link to that metadata find them. `None` for a crate
/// whose functions no other crate calls, a build script or a procedural macro; for the standard
/// library that `-Zbuild-std` compiles (`-Zforce-unstable-if-unmarked`), which the models
/// describe; and when rustc writes the metadata to standard output.
#[must_use]
pub fn dependency_summary_path(tcx: TyCtxt<'_>) -> Option<PathBuf> {
    let is_library = tcx
        .crate_types()
        .iter()
        .any(|kind| matches!(kind, CrateType::Rlib | CrateType::Dylib));
    if !is_library || tcx.sess.opts.unstable_opts.force_unstable_if_unmarked {
        return None;
    }
    match filename_for_metadata(tcx.sess, tcx.output_filenames(())) {
        OutFileName::Real(path) => Some(path.with_extension(SUMMARY_EXTENSION)),
        OutFileName::Stdout => None,
    }
}

/// The summaries of another crate, read at the first lookup.
struct CrateSlot {
    krate: CrateNum,
    /// The crate belongs to the workspace: its summaries are those of a workspace member or of
    /// an explicit file, not of a dependency.
    in_workspace: bool,
    summaries: OnceCell<Option<CrateSummaryCache>>,
    /// The nodes whose summaries have conditions on the function pointers of their arguments
    /// ([`ConditionKind::Argument`]), found at the first lookup.
    argument_nodes: OnceCell<FxHashSet<InstanceId>>,
}

/// The summaries of the crates that the local crate depends on, by the stable crate id of each.
pub(crate) struct CrateSummaries<'tcx> {
    tcx: TyCtxt<'tcx>,
    /// The cache of each workspace member in the cache directory, by its stable crate id.
    member_files: FxHashMap<u64, PathBuf>,
    /// The dependencies wrote their summaries beside their build artifacts.
    dependencies: bool,
    /// Some crate of the workspace has summaries.
    has_workspace_summaries: bool,
    /// Each crate outside the sysroot that the local crate loads.
    crates: FxHashMap<u64, CrateSlot>,
}

impl<'tcx> CrateSummaries<'tcx> {
    /// The summaries of `sources` for the crates that the local crate loads: the explicit files
    /// now, the others at the first lookup.
    pub(crate) fn new(tcx: TyCtxt<'tcx>, sources: &SummarySources) -> Self {
        let member_files = sources
            .cache_dir
            .as_deref()
            .map_or_else(FxHashMap::default, CrateSummaryCache::files_by_crate);
        let mut crates: FxHashMap<u64, CrateSlot> = tcx
            .crates(())
            .iter()
            .filter(|&&krate| !is_sysroot_crate(tcx, krate))
            .map(|&krate| {
                let crate_id = tcx.stable_crate_id(krate).as_u64();
                let slot = CrateSlot {
                    krate,
                    in_workspace: member_files.contains_key(&crate_id),
                    summaries: OnceCell::new(),
                    argument_nodes: OnceCell::new(),
                };
                (crate_id, slot)
            })
            .collect();
        for cache in sources
            .files
            .iter()
            .filter_map(|path| CrateSummaryCache::load_json(path).ok())
        {
            if let Some(slot) = crates.get_mut(&cache.stable_crate_id)
                && !slot.in_workspace
            {
                // The first file of a crate stands for it.
                slot.in_workspace = true;
                let _ = slot.summaries.set(Some(cache));
            }
        }
        Self {
            tcx,
            member_files,
            dependencies: sources.dependencies,
            has_workspace_summaries: crates.values().any(|slot| slot.in_workspace),
            crates,
        }
    }

    /// True if some crate of the workspace has summaries, whose polymorphic bodies the reports
    /// check through the instances that the local crate walks.
    pub(crate) fn has_workspace_summaries(&self) -> bool {
        self.has_workspace_summaries
    }

    /// The summary of the node `id` of a crate of the workspace with the stable crate id
    /// `crate_id`; none for a dependency.
    pub(crate) fn workspace_summary(
        &self,
        crate_id: u64,
        id: InstanceId,
    ) -> Option<&CachedFunctionSummary> {
        self.crates
            .get(&crate_id)
            .filter(|slot| slot.in_workspace)?;
        self.get(crate_id, id)
    }

    /// True if `krate` is a crate of the workspace: its summaries are those of a workspace member
    /// or of an explicit file.
    pub(crate) fn is_workspace_crate(&self, krate: CrateNum) -> bool {
        self.crates
            .get(&self.tcx.stable_crate_id(krate).as_u64())
            .is_some_and(|slot| slot.in_workspace)
    }

    /// The summaries of the crate with the stable crate id `crate_id`, read now if they were not.
    pub(crate) fn of_crate(&self, crate_id: u64) -> Option<&CrateSummaryCache> {
        let slot = self.crates.get(&crate_id)?;
        slot.summaries
            .get_or_init(|| match self.member_files.get(&crate_id) {
                Some(path) => CrateSummaryCache::load_json(path).ok(),
                None if self.dependencies => {
                    CrateSummaryCache::load_json(&self.dependency_file(slot.krate)?).ok()
                }
                None => None,
            })
            .as_ref()
    }

    /// The nodes of the crate with the stable crate id `crate_id` whose summaries have conditions
    /// that read the function pointers of their arguments (a
    /// [`ConditionKind::Argument`](heapguard_analysis::ConditionKind::Argument), or a
    /// condition that gets the value of an argument), which each call settles with the functions
    /// that it passes; none when it has none, so a call into the crate looks no further.
    pub(crate) fn argument_nodes(&self, crate_id: u64) -> Option<&FxHashSet<InstanceId>> {
        let slot = self.crates.get(&crate_id)?;
        let nodes = slot.argument_nodes.get_or_init(|| {
            let Some(cache) = self.of_crate(crate_id) else {
                return FxHashSet::default();
            };
            let is_argument = |site: &heapguard_report::CachedConditionSite| {
                cache
                    .conditions
                    .get(site.condition as usize)
                    .and_then(|condition| condition.expr.as_ref())
                    .is_some_and(|expr| expr.argument_indices().next().is_some())
            };
            cache
                .summaries
                .iter()
                .filter(|(_, summary)| summary.conditions.iter().any(is_argument))
                .map(|(&id, _)| id)
                .collect()
        });
        (!nodes.is_empty()).then_some(nodes)
    }

    /// The summary of the node `id` in the summaries of the crate with the stable crate id
    /// `crate_id`.
    pub(crate) fn get(&self, crate_id: u64, id: InstanceId) -> Option<&CachedFunctionSummary> {
        self.of_crate(crate_id)?.summaries.get(&id)
    }

    /// The file of the summaries that the dependency `krate` wrote beside the metadata that the
    /// local crate links to.
    fn dependency_file(&self, krate: CrateNum) -> Option<PathBuf> {
        let source = self.tcx.used_crate_source(krate);
        let metadata: &Path = source.rmeta.as_deref().or(source.rlib.as_deref())?;
        Some(metadata.with_extension(SUMMARY_EXTENSION))
    }

    /// The matches of the rules of the user in the analyses that the summaries read so far rest
    /// on, by the stable crate id of each analyzed crate, each crate once: a rule that changes the
    /// summary of a dependency changes the results of the crates that read it.
    pub(crate) fn dependency_rule_matches(&self) -> BTreeMap<u64, &[RuleMatches]> {
        self.by_analyzed_crate(|cache| &cache.rule_matches)
    }

    /// The impls of trait methods with a contract that break it in the analyses that the
    /// summaries read so far rest on, by the stable crate id of each analyzed crate, each crate
    /// once.
    pub(crate) fn dependency_contract_violations(&self) -> BTreeMap<u64, &[ContractViolation]> {
        self.by_analyzed_crate(|cache| &cache.contract_violations)
    }

    /// The entries of `field` of the summaries read so far, by the stable crate id of each
    /// analyzed crate, each crate once.
    fn by_analyzed_crate<T>(
        &self,
        field: impl Fn(&CrateSummaryCache) -> &BTreeMap<u64, Vec<T>>,
    ) -> BTreeMap<u64, &[T]> {
        let mut entries = BTreeMap::new();
        for cache in self
            .crates
            .values()
            .filter_map(|slot| slot.summaries.get()?.as_ref())
        {
            for (&crate_id, crate_entries) in field(cache) {
                entries.entry(crate_id).or_insert(crate_entries.as_slice());
            }
        }
        entries
    }
}
