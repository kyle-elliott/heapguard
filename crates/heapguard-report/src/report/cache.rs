//! The summary cache of a crate, which the cross-crate modes read and write, and the workspace
//! index of trait implementations of `--closed-world`.

use super::{parse_location, witness_entries};
use crate::config::SCHEMA_VERSION;
use crate::crate_id::CrateId;
use crate::json;
use heapguard_analysis::{AnalysisResult, CallGraph, IncompleteReason, SourceSpan, WitnessFrame};
use heapguard_models::{AbstractPredicate, EffectSummary, ExtendedEffects};
use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// The most impls of one trait method over which [`WorkspaceChaIndex::closes`] closes a call:
/// each impl joins the call graph of the crate under analysis as a target of every call of the
/// method, so a trait with more impls stays open to keep the graph bounded.
pub const MAX_WORKSPACE_CHA_TARGETS: usize = 256;

/// Serializable cross-crate summary cache used by `--mode cached` and `--closed-world`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CrateSummaryCache {
    /// The version of the cache format.
    pub schema_version: u32,
    /// The crate.
    pub crate_name: String,
    /// The package of the crate, which `--closed-world` checks again when the workspace index
    /// closes a call that the crate leaves unresolved.
    #[serde(default)]
    pub package: String,
    /// The stable crate id of the crate (`StableCrateId`), which tells it from another crate of
    /// the same name.
    #[serde(default)]
    pub stable_crate_id: u64,
    /// The summary of each function by its cache key.
    pub summaries: FxHashMap<String, CachedFunctionSummary>,
    /// Map from canonical trait-method key (`<trait_crate>::...::Trait::method`)
    /// to concrete trait-impl method summaries defined in this crate.
    #[serde(default)]
    pub trait_impls: BTreeMap<String, Vec<TraitImplSummary>>,
    /// The trait methods of the `dyn Trait` and type-parameter calls that this crate leaves
    /// unresolved: `--closed-world` Pass 2 checks a crate again only when the workspace index
    /// closes one of them ([`WorkspaceChaIndex::closes`]).
    #[serde(default)]
    pub unresolved_virtual_methods: Vec<UnresolvedTraitMethod>,
}

/// A trait method of a call that a crate leaves unresolved, by both names that the patterns of
/// `--open-trait` match ([`WorkspaceChaIndex::closes`]).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct UnresolvedTraitMethod {
    /// The canonical cache key of the trait method (`<trait_crate>::...::Trait::method`).
    pub cache_key: String,
    /// The path of the trait method as the models name it, through its visible re-export.
    pub def_path: String,
    /// The stable crate id of the crate that defines the trait, which tells it from a trait at
    /// the same path in another crate of the same name.
    #[serde(default)]
    pub trait_crate: u64,
}

/// A single concrete (or blanket) implementation of a trait method exported for workspace CHA.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraitImplSummary {
    /// Compiler-canonical cache key of the implementing method (deduplication key).
    pub impl_cache_key: String,
    /// Human-readable display name (e.g. `<PeModule as Module>::load_base`).
    pub impl_display_name: String,
    /// The stable crate id of the crate that defines the trait.
    #[serde(default)]
    pub trait_crate: u64,
    /// The stable crate id of the crate that defines the impl.
    #[serde(default)]
    pub impl_crate: u64,
    /// True if this impl is an open blanket impl (`impl<T: ...> Trait for T`): any type may
    /// implement the trait through it, so the index cannot close the trait.
    #[serde(default)]
    pub is_open_blanket: bool,
    /// The summary of the method.
    pub summary: CachedFunctionSummary,
}

/// Merged workspace-wide Class Hierarchy Analysis (CHA) index used by `--closed-world`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceChaIndex {
    /// The version of the index format.
    pub schema_version: u32,
    /// The stable crate ids of the crates whose caches the index merges: the crates of the
    /// workspace. Only a trait that one of them defines is closed; a trait of another crate may
    /// have impls in any crate.
    #[serde(default)]
    pub workspace_crates: BTreeSet<u64>,
    /// Map from canonical trait-method key to all concrete impls across the workspace.
    pub trait_impls: BTreeMap<String, Vec<TraitImplSummary>>,
    /// The patterns of `--open-trait`, which keep traits open ([`Self::is_trait_open`]).
    #[serde(default)]
    pub open_traits: Vec<String>,
}

impl WorkspaceChaIndex {
    /// Merge `trait_impls` from all crate caches in the workspace into a CHA index that lists each
    /// impl once: by its crate and its cache key, since two crates of one name (two workspace
    /// members with one `[lib] name`) give their impls the same keys.
    #[must_use]
    pub fn merge_from_caches(caches: &[CrateSummaryCache], open_traits: Vec<String>) -> Self {
        let mut merged: BTreeMap<&str, BTreeMap<(u64, &str), &TraitImplSummary>> = BTreeMap::new();
        let mut workspace_crates = BTreeSet::new();
        for cache in caches {
            workspace_crates.insert(cache.stable_crate_id);
            for (trait_method_key, entries) in &cache.trait_impls {
                let bucket = merged.entry(trait_method_key.as_str()).or_default();
                for entry in entries {
                    bucket.insert((entry.impl_crate, entry.impl_cache_key.as_str()), entry);
                }
            }
        }
        let trait_impls = merged
            .into_iter()
            .map(|(k, map)| (k.to_owned(), map.into_values().cloned().collect()))
            .collect();
        Self {
            schema_version: SCHEMA_VERSION,
            workspace_crates,
            trait_impls,
            open_traits,
        }
    }

    /// Returns true if an `--open-trait` pattern keeps the trait open: the trait-method key or the
    /// path of the trait holds the pattern as whole `::` segments, anywhere in it (not only as a
    /// prefix). `Codec` and `lib::Codec` both keep `lib::Codec::encode` open, but not
    /// `lib::CodecExtra::encode`.
    #[must_use]
    pub fn is_trait_open(&self, trait_method_cache_key: &str, trait_def_path: &str) -> bool {
        self.open_traits.iter().any(|pat| {
            let p = pat.trim();
            !p.is_empty()
                && (path_matches_segment(trait_method_cache_key, p)
                    || path_matches_segment(trait_def_path, p))
        })
    }

    /// The impls over which `--closed-world` closes a call of the trait method with the cache key
    /// `trait_method_cache_key` and the path `trait_def_path` of a trait of the crate with the
    /// stable id `trait_crate`, both for the extractor and for the choice of the crates that Pass
    /// 2 checks again: those of the trait of that crate, not those of a trait at the same path in
    /// another crate of the same name. `None` if an `--open-trait` pattern keeps the trait open, a
    /// crate outside the workspace defines it (its impls in other crates are unknown), or it has
    /// no known impl, an open blanket impl, or more than [`MAX_WORKSPACE_CHA_TARGETS`] impls.
    #[must_use]
    pub fn closes<'a>(
        &'a self,
        trait_crate: u64,
        trait_method_cache_key: &str,
        trait_def_path: &str,
    ) -> Option<impl Iterator<Item = &'a TraitImplSummary> + Clone + use<'a>> {
        if !self.workspace_crates.contains(&trait_crate)
            || self.is_trait_open(trait_method_cache_key, trait_def_path)
        {
            return None;
        }
        let impls = self
            .trait_impls
            .get(trait_method_cache_key)?
            .iter()
            .filter(move |e| e.trait_crate == trait_crate);
        let mut count = 0;
        for entry in impls.clone() {
            count += 1;
            if entry.is_open_blanket || count > MAX_WORKSPACE_CHA_TARGETS {
                return None;
            }
        }
        (count > 0).then_some(impls)
    }

    /// Effect-only fingerprint used to detect fixed-point convergence across Pass 2 iterations.
    #[must_use]
    #[expect(
        clippy::type_complexity,
        reason = "internal fixed-point comparison tuple over impl cache key, effects, hot effects, extended effects, and predicate"
    )]
    pub fn effect_fingerprint(
        &self,
    ) -> BTreeMap<
        String,
        Vec<(
            String,
            EffectSummary,
            Option<EffectSummary>,
            ExtendedEffects,
            AbstractPredicate,
        )>,
    > {
        self.trait_impls
            .iter()
            .map(|(k, entries)| {
                let sig = entries
                    .iter()
                    .map(|e| {
                        (
                            e.impl_cache_key.clone(),
                            e.summary.effects,
                            e.summary.hot_effects,
                            e.summary.extended_effects,
                            e.summary.predicate.clone(),
                        )
                    })
                    .collect();
                (k.clone(), sig)
            })
            .collect()
    }
}

/// Returns true if `needle` matches one or more complete `::`-delimited segments inside `path`.
fn path_matches_segment(path: &str, needle: &str) -> bool {
    let mut start = 0;
    while let Some(rel) = path[start..].find(needle) {
        let idx = start + rel;
        let end = idx + needle.len();
        let left_ok = idx == 0 || path[..idx].ends_with("::");
        let right_ok = end == path.len() || path[end..].starts_with("::");
        if left_ok && right_ok {
            return true;
        }
        start = idx + 1;
    }
    false
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
/// The summary of one function of another crate, as a cache holds it.
pub struct CachedFunctionSummary {
    /// The name of the function in diagnostics.
    pub display_name: String,
    #[serde(default)]
    /// The uninstantiated path of the function.
    pub def_path: String,
    /// The heap effects of the function.
    pub effects: EffectSummary,
    /// `effects` outside cold paths (`None` in caches that predate it: all hot).
    #[serde(default)]
    pub hot_effects: Option<EffectSummary>,
    #[serde(default)]
    /// The auxiliary effects of the function.
    pub extended_effects: ExtendedEffects,
    /// The frames of the primary witness.
    pub witness_frames: Vec<String>,
    /// The source location (`file:line:col`) of each frame of `witness_frames` (see
    /// `ExprReportEntry::witness_locations`); empty in caches that predate it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub witness_locations: Vec<Option<String>>,
    /// The call edges between the function and the allocation.
    pub call_edges: usize,
    /// The predicate of the primary site (`Unknown` in caches that predate this field).
    #[serde(default)]
    pub predicate: AbstractPredicate,
    /// Why `effects` are incomplete (`None` when they are complete, and in caches that predate
    /// this field).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub incomplete_reason: Option<IncompleteReason>,
}

impl CachedFunctionSummary {
    /// Builds a cached summary entry from an analyzed node summary.
    #[must_use]
    pub fn from_node_summary(
        def_path: String,
        sum: &heapguard_analysis::FunctionSummary,
        witnesses: &heapguard_analysis::WitnessStore,
    ) -> Self {
        let ((witness_frames, witness_locations), call_edges, predicate) = match &sum.primary_site {
            Some(site) => (
                witness_entries(witnesses.get(site.witness)),
                site.call_edges,
                site.condition.clone(),
            ),
            None => ((Vec::new(), Vec::new()), 0, AbstractPredicate::Unknown),
        };
        Self {
            display_name: sum.display_name.clone(),
            def_path,
            effects: sum.effects,
            hot_effects: Some(sum.hot_effects),
            extended_effects: sum.extended_effects,
            witness_frames,
            witness_locations,
            call_edges,
            predicate,
            incomplete_reason: sum.incomplete_reason,
        }
    }

    /// The witness to splice below the frame of the function in a crate that calls it: the
    /// location of the first frame, where the function itself makes the next call, and the frames
    /// after it. The first frame names the function as its own crate does, so it is left out.
    #[must_use]
    pub fn witness_tail(&self) -> (Option<SourceSpan>, Vec<WitnessFrame>) {
        let location = |idx: usize| {
            self.witness_locations
                .get(idx)
                .and_then(Option::as_deref)
                .and_then(parse_location)
        };
        let tail = self
            .witness_frames
            .iter()
            .enumerate()
            .skip(1)
            .map(|(idx, name)| WitnessFrame {
                function_name: name.clone(),
                span: location(idx),
                note: None,
            })
            .collect();
        (location(0), tail)
    }
}

impl CrateSummaryCache {
    #[must_use]
    /// The cache of the local functions of `graph` in the crate `id` with the stable crate id
    /// `stable_crate_id`.
    pub fn from_analysis(
        id: CrateId<'_>,
        stable_crate_id: u64,
        graph: &CallGraph,
        result: &AnalysisResult,
    ) -> Self {
        let crate_name = id.crate_name;
        let mut summaries = FxHashMap::default();
        for node in graph.nodes() {
            if !node.is_local {
                continue;
            }
            if let Some(sum) = result.summaries.get(&node.id) {
                let entry = CachedFunctionSummary::from_node_summary(
                    node.def_path.clone(),
                    sum,
                    &result.witnesses,
                );
                // Store under canonical DefPath cache_key (invariant across `pub use` re-exports),
                // local key, and crate-qualified key for reliable cross-crate resolution!
                let already_qualified = sum
                    .key
                    .strip_prefix(crate_name)
                    .is_some_and(|rest| rest.starts_with("::"));
                // The canonical path of a generic function names its polymorphic body, not one of
                // its instances: the walk registers each local function with its own parameters
                // before any instance, so the first node of a path holds it.
                let need_cache_key = !node.cache_key.is_empty() && node.cache_key != sum.key;
                if need_cache_key {
                    summaries
                        .entry(node.cache_key.clone())
                        .or_insert_with(|| entry.clone());
                }
                if already_qualified {
                    summaries.insert(sum.key.clone(), entry);
                } else {
                    summaries.insert(sum.key.clone(), entry.clone());
                    let mut qualified = String::with_capacity(crate_name.len() + 2 + sum.key.len());
                    qualified.push_str(crate_name);
                    qualified.push_str("::");
                    qualified.push_str(&sum.key);
                    summaries.insert(qualified, entry);
                }
            }
        }
        Self {
            schema_version: SCHEMA_VERSION,
            crate_name: crate_name.to_owned(),
            package: id.package.to_owned(),
            stable_crate_id,
            summaries,
            trait_impls: BTreeMap::new(),
            unresolved_virtual_methods: Vec::new(),
        }
    }

    /// Loads every readable `*.json` summary cache in `dir`.
    #[must_use]
    pub fn load_dir(dir: &Path) -> Vec<Self> {
        json::load_dir_best_effort(dir)
    }
}

json::json_file_methods!(CrateSummaryCache, WorkspaceChaIndex);
