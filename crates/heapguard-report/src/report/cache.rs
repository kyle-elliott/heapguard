//! The summary cache of a crate, which the cross-crate modes read and write, and the workspace
//! index of trait implementations of `--closed-world`.

use super::{RuleMatches, normalize_path_text, parse_location, witness_entries};
use crate::config::SCHEMA_VERSION;
use crate::contract::ContractViolation;
use crate::crate_id::{CrateId, cache_file_crate_id};
use crate::json;
use heapguard_analysis::{
    AnalysisResult, CallGraph, ConditionExpr, ConditionId, Contract, ContractId, ContractTable,
    FrameName, FunctionSummary, InstanceId, ItemId, NameRenderer, NameStore, NodeId, SourceSpan,
    WitnessFrame,
};
use heapguard_models::{AbstractPredicate, EffectSummary, ExtendedEffects, UnresolvedReason};
use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

/// The most impls of one trait method over which [`WorkspaceChaIndex::closes`] closes a call:
/// each impl joins the call graph of the crate under analysis as a target of every call of the
/// method, so a trait with more impls stays open to keep the graph bounded.
pub const MAX_WORKSPACE_CHA_TARGETS: usize = 256;

/// The most frames of the path of a summary to one of its conditions that the summary keeps
/// ([`CachedConditionPath`]): the function with the location of its call, and its callee with
/// the location of its own call. The frames of these paths are the bulk of the conditions in a
/// summary file: measured on a workspace of 411 crates, 2 frames grow its summaries by 14% and
/// every frame by 21%.
pub const MAX_CACHED_CONDITION_FRAMES: usize = 2;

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
    /// The summary of each local function, by its instance: an instance of a generic function by
    /// its own, the polymorphic body of a function by [`InstanceId::of_item`].
    pub summaries: FxHashMap<InstanceId, CachedFunctionSummary>,
    /// The conditions that the summaries refer to, by their index
    /// ([`CachedConditionSite::condition`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conditions: Vec<CachedCondition>,
    /// The impls that this crate defines of each trait method, by the trait method.
    #[serde(default)]
    pub trait_impls: BTreeMap<ItemId, Vec<TraitImplSummary>>,
    /// The trait methods of the `dyn Trait` and type-parameter calls that this crate leaves
    /// unresolved: `--closed-world` Pass 2 checks a crate again only when the workspace index
    /// closes one of them ([`WorkspaceChaIndex::closes`]).
    #[serde(default)]
    pub unresolved_virtual_methods: Vec<UnresolvedTraitMethod>,
    /// The matches of the rules of the user in the analyses that the summaries of a dependency
    /// rest on, by the stable crate id of each analyzed crate: the dependency and the dependencies
    /// whose summaries it read. A crate that reads summaries counts each analyzed crate once (the
    /// report of a workspace member counts its own matches).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub rule_matches: BTreeMap<u64, Vec<RuleMatches>>,
    /// The impls of trait methods with a contract that break it in the analyses that the
    /// summaries of a dependency rest on, by the stable crate id of each analyzed crate, as
    /// [`Self::rule_matches`] holds the matches of the rules.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub contract_violations: BTreeMap<u64, Vec<ContractViolation>>,
}

/// A trait method of a call that a crate leaves unresolved, with the path that the patterns of
/// `--open-trait` match ([`WorkspaceChaIndex::closes`]).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct UnresolvedTraitMethod {
    /// The trait method.
    pub method: ItemId,
    /// The canonical path of the trait method (`codec::Codec::encode`, `std::io::Read::read`).
    pub path: String,
}

/// A single concrete (or blanket) implementation of a trait method exported for workspace CHA.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraitImplSummary {
    /// The impl.
    pub impl_block: ItemId,
    /// The method of the impl that implements the trait method: the method that it defines, its
    /// inherited default method, or the impl itself for an open blanket impl.
    pub method: InstanceId,
    /// The name of the method in witnesses (e.g. `<PeModule as Module>::load_base`).
    pub name: String,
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
    /// The impls across the workspace of each trait method, by the trait method.
    pub trait_impls: BTreeMap<ItemId, Vec<TraitImplSummary>>,
    /// The patterns of `--open-trait` as the keys spell them ([`crate::normalize_path_text`]),
    /// which keep traits open ([`Self::is_trait_open`]).
    #[serde(default)]
    pub open_traits: Vec<String>,
}

impl WorkspaceChaIndex {
    /// Merge `trait_impls` from all crate caches in the workspace into a CHA index that lists each
    /// impl method once.
    #[must_use]
    pub fn merge_from_caches(caches: &[CrateSummaryCache], open_traits: &[String]) -> Self {
        let mut merged: BTreeMap<ItemId, BTreeMap<InstanceId, &TraitImplSummary>> = BTreeMap::new();
        let mut workspace_crates = BTreeSet::new();
        for cache in caches {
            workspace_crates.insert(cache.stable_crate_id);
            for (&trait_method, entries) in &cache.trait_impls {
                let bucket = merged.entry(trait_method).or_default();
                for entry in entries {
                    bucket.insert(entry.method, entry);
                }
            }
        }
        let trait_impls = merged
            .into_iter()
            .map(|(k, map)| (k, map.into_values().cloned().collect()))
            .collect();
        Self {
            schema_version: SCHEMA_VERSION,
            workspace_crates,
            trait_impls,
            open_traits: open_traits
                .iter()
                .map(|pattern| normalize_path_text(pattern))
                .filter(|pattern| !pattern.is_empty())
                .collect(),
        }
    }

    /// Returns true if an `--open-trait` pattern keeps open the trait of the trait method at the
    /// canonical path `trait_method_path`: the path holds the pattern as whole `::` segments,
    /// anywhere in it (not only as a prefix). `Codec` and `lib::Codec` both keep
    /// `lib::Codec::encode` open, but not `lib::CodecExtra::encode`.
    #[must_use]
    pub fn is_trait_open(&self, trait_method_path: &str) -> bool {
        self.open_traits
            .iter()
            .any(|pattern| path_matches_segment(trait_method_path, pattern))
    }

    /// The impls over which `--closed-world` closes a call of the trait method `method` at the
    /// canonical path `trait_method_path`, both for the extractor and for the choice of the crates
    /// that Pass 2 checks again. `None` if an `--open-trait` pattern keeps the trait open, a crate
    /// outside the workspace defines it (its impls in other crates are unknown), or it has no
    /// known impl, an open blanket impl, or more than [`MAX_WORKSPACE_CHA_TARGETS`] impls.
    #[must_use]
    pub fn closes<'a>(
        &'a self,
        method: ItemId,
        trait_method_path: &str,
    ) -> Option<impl Iterator<Item = &'a TraitImplSummary> + Clone + use<'a>> {
        if !self.workspace_crates.contains(&method.crate_id())
            || self.is_trait_open(trait_method_path)
        {
            return None;
        }
        let impls = self.trait_impls.get(&method)?.iter();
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
        ItemId,
        Vec<(
            InstanceId,
            EffectSummary,
            Option<EffectSummary>,
            ExtendedEffects,
            AbstractPredicate,
        )>,
    > {
        self.trait_impls
            .iter()
            .map(|(&k, entries)| {
                let sig = entries
                    .iter()
                    .map(|e| {
                        (
                            e.method,
                            e.summary.effects,
                            e.summary.hot_effects,
                            e.summary.extended_effects,
                            e.summary.predicate.clone(),
                        )
                    })
                    .collect();
                (k, sig)
            })
            .collect()
    }
}

/// Whether the pattern `pattern` of `--open-trait` keeps open the trait of the trait method at the
/// canonical path `trait_method_path` ([`WorkspaceChaIndex::is_trait_open`]).
#[must_use]
pub fn open_trait_matches(pattern: &str, trait_method_path: &str) -> bool {
    let pattern = normalize_path_text(pattern);
    !pattern.is_empty() && path_matches_segment(trait_method_path, &pattern)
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
    /// The shortest path to a call whose effects are unknown, when the primary witness leads
    /// elsewhere (to a known allocation); `None` when the primary witness is that path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unknown: Option<CachedUnknown>,
    /// The shortest path to a call of each witnessed effect of `extended_effects` (an allocation
    /// of a foreign allocator), which a crate that calls the function continues.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extended_witnesses: Vec<CachedExtendedWitness>,
    /// The conditions of a polymorphic body (a summary under [`InstanceId::of_item`]), over the
    /// generic parameters of its function: a caller instantiates them with the arguments of its
    /// instance. `effects` are the effects of the function when none of them allocates or is
    /// unknown.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conditions: Vec<CachedConditionSite>,
    /// The paths of the summary to its conditions, each once: the conditions of a function share
    /// a few calls ([`CachedConditionSite::path`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub condition_paths: Vec<CachedConditionPath>,
    /// The trait contracts that `effects` rest on ([`FunctionSummary::contracts`]), each by its
    /// key and its effect, so a crate that reads the summary under other contracts still names
    /// them ([`Self::contract_ids`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub contracts: Vec<Contract>,
}

/// A condition that the summaries of a crate refer to ([`CrateSummaryCache::conditions`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CachedCondition {
    /// The condition over the generic parameters of the function whose summary refers to it;
    /// none when a type of it is outside what a summary expresses: an instance is unknown
    /// through it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expr: Option<ConditionExpr>,
    /// The text of the call, with the marks of its crates (`<T as std::clone::Clone>::clone`).
    pub text: String,
}

/// A condition of a summary ([`CachedFunctionSummary::conditions`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CachedConditionSite {
    /// The index of the condition in [`CrateSummaryCache::conditions`] of the same file.
    pub condition: u32,
    /// The index of the path of the summary to the condition in
    /// [`CachedFunctionSummary::condition_paths`].
    pub path: u32,
    /// The call edges between the function and the condition.
    pub call_edges: usize,
    /// Every path to the condition runs only on the way to a panic or an `Err` return, or in a
    /// `#[cold]` function.
    #[serde(default, skip_serializing_if = "is_false")]
    pub cold: bool,
    /// Every normal execution of the function reaches the condition.
    #[serde(default, skip_serializing_if = "is_false")]
    pub must: bool,
    /// A path reaches the condition, a drop, through a `drop_in_place` of its type: an instance
    /// settles it by the drop glue of its type in full.
    #[serde(default, skip_serializing_if = "is_false")]
    pub drop_glue: bool,
}

/// The first frames of the path of a summary to a condition, at most
/// [`MAX_CACHED_CONDITION_FRAMES`] with the function; the condition follows them
/// ([`CachedFunctionSummary::condition_paths`]). The function itself is the frame of the caller
/// that splices the path, so only the location of its call is kept.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CachedConditionPath {
    /// The source location (`file:line:col`) where the function makes the call of the path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<String>,
    /// The frames after the function, when its call does not call the condition itself.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub frames: Vec<String>,
    /// The source location of each frame of `frames`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub locations: Vec<Option<String>>,
}

/// Whether `value` is false: a flag that a JSON document leaves out then.
#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "the signature of `skip_serializing_if`"
)]
const fn is_false(value: &bool) -> bool {
    !*value
}

/// The conditions of the summaries of one crate as its cache holds them, each once.
#[derive(Debug, Default)]
pub struct CachedConditions {
    /// The conditions, by their index.
    table: Vec<CachedCondition>,
    /// The index of each condition of the crate analysis.
    index: FxHashMap<ConditionId, u32>,
}

impl CachedConditions {
    /// The index of `condition` of `graph`, whose names `names` renders.
    fn index_of(
        &mut self,
        graph: &CallGraph,
        names: &NameRenderer<'_>,
        condition: ConditionId,
    ) -> u32 {
        *self.index.entry(condition).or_insert_with(|| {
            let index = u32::try_from(self.table.len()).unwrap_or(u32::MAX);
            let entry = graph.conditions.get(condition);
            self.table.push(CachedCondition {
                expr: entry.expr.clone(),
                text: names.name(entry.name).as_ref().to_owned(),
            });
            index
        })
    }
}

/// The shortest path of a summary to a call whose effects are unknown
/// ([`CachedFunctionSummary::unknown`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CachedUnknown {
    /// Why the effects of the call are unknown, such as unresolved dynamic dispatch.
    pub condition: AbstractPredicate,
    /// The frames of the path.
    pub witness_frames: Vec<String>,
    /// The source location (`file:line:col`) of each frame of `witness_frames`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub witness_locations: Vec<Option<String>>,
    /// The call edges between the function and the unknown call.
    pub call_edges: usize,
    /// True if the path runs only on the way to a panic or an `Err` return, or in a `#[cold]`
    /// function.
    pub cold: bool,
}

impl CachedUnknown {
    /// The path to splice below the frame of the function in a crate that calls it, its names in
    /// `names` (see [`CachedFunctionSummary::witness_tail`]).
    pub fn witness_tail(&self, names: &mut NameStore) -> (Option<SourceSpan>, Vec<WitnessFrame>) {
        witness_tail(&self.witness_frames, &self.witness_locations, names)
    }
}

/// The shortest path of a summary to a call of one of its witnessed extended effects
/// ([`CachedFunctionSummary::extended_witnesses`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CachedExtendedWitness {
    /// The effect, one flag (`FOREIGN_ALLOC`).
    pub effect: ExtendedEffects,
    /// The frames of the path.
    pub witness_frames: Vec<String>,
    /// The source location (`file:line:col`) of each frame of `witness_frames`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub witness_locations: Vec<Option<String>>,
    /// The call edges between the function and the call.
    pub call_edges: usize,
    /// True if the path runs only on the way to a panic or an `Err` return, or in a `#[cold]`
    /// function.
    pub cold: bool,
}

impl CachedExtendedWitness {
    /// The path to splice below the frame of the function in a crate that calls it, its names in
    /// `names` (see [`CachedFunctionSummary::witness_tail`]).
    pub fn witness_tail(&self, names: &mut NameStore) -> (Option<SourceSpan>, Vec<WitnessFrame>) {
        witness_tail(&self.witness_frames, &self.witness_locations, names)
    }
}

impl CachedFunctionSummary {
    /// The ids of the contracts that the summary rests on in the graph of the reading crate,
    /// whose contracts are `table`: those of its run, else added to it.
    pub fn contract_ids(&self, table: &mut ContractTable) -> Box<[ContractId]> {
        self.contracts
            .iter()
            .map(|contract| table.intern(contract))
            .collect()
    }

    /// The cached summary of the function of `node`, whose witnesses are in `result` and whose
    /// names `names` renders. Its conditions refer to `conditions`; without them (the summary of
    /// an impl that a `dyn` call reaches without type arguments) they are an unknown of the
    /// summary.
    #[must_use]
    pub fn from_node_summary(
        node: NodeId,
        graph: &CallGraph,
        result: &AnalysisResult,
        names: &NameRenderer<'_>,
        conditions: Option<&mut CachedConditions>,
    ) -> Self {
        let sum = &result.summaries[&node];
        let witnesses = &result.witnesses;
        let ((witness_frames, witness_locations), call_edges, predicate) = match &sum.primary_site {
            Some(site) => (
                witness_entries(witnesses.get(site.witness), names),
                site.call_edges,
                site.condition.clone(),
            ),
            None => ((Vec::new(), Vec::new()), 0, AbstractPredicate::Unknown),
        };
        let unknown = sum
            .unknown_site
            .as_ref()
            .filter(|unknown| {
                sum.primary_site
                    .as_ref()
                    .is_none_or(|site| site.witness != unknown.witness)
            })
            .map(|unknown| {
                let (witness_frames, witness_locations) =
                    witness_entries(witnesses.get(unknown.witness), names);
                CachedUnknown {
                    condition: unknown.condition.clone(),
                    witness_frames,
                    witness_locations,
                    call_edges: unknown.call_edges,
                    cold: unknown.cold,
                }
            });
        let extended_witnesses = sum
            .extended_sites
            .iter()
            .map(|site| {
                let (witness_frames, witness_locations) =
                    witness_entries(witnesses.get(site.witness), names);
                CachedExtendedWitness {
                    effect: site.effect,
                    witness_frames,
                    witness_locations,
                    call_edges: site.call_edges,
                    cold: site.cold,
                }
            })
            .collect();
        let mut cached = Self {
            effects: sum.effects,
            hot_effects: Some(sum.hot_effects),
            extended_effects: sum.extended_effects,
            witness_frames,
            witness_locations,
            call_edges,
            predicate,
            unknown,
            extended_witnesses,
            conditions: Vec::new(),
            condition_paths: Vec::new(),
            contracts: sum
                .contracts
                .iter()
                .map(|&id| graph.contracts.get(id).clone())
                .collect(),
        };
        match conditions {
            Some(table) => cached.add_conditions(node, graph, result, sum, names, table),
            None => cached.fold_conditions(node, graph, result, sum, names),
        }
        cached
    }

    /// Adds the conditions of `sum`, the summary of `node`, each with its index in `table` and its
    /// path, which the conditions that share it share.
    fn add_conditions(
        &mut self,
        node: NodeId,
        graph: &CallGraph,
        result: &AnalysisResult,
        sum: &FunctionSummary,
        names: &NameRenderer<'_>,
        table: &mut CachedConditions,
    ) {
        let mut paths: FxHashMap<CachedConditionPath, u32> = FxHashMap::default();
        self.conditions = sum
            .conditions
            .iter()
            .map(|site| {
                let mut frames = result.condition_witness(graph, node, site);
                // The last frame is the condition, which the table names.
                frames.pop();
                frames.truncate(MAX_CACHED_CONDITION_FRAMES);
                let (frame_names, mut locations) = super::frame_entries(&frames, names);
                let location = if locations.is_empty() {
                    None
                } else {
                    locations.remove(0)
                };
                let path = CachedConditionPath {
                    location,
                    frames: frame_names.into_iter().skip(1).collect(),
                    locations,
                };
                let next = u32::try_from(paths.len()).unwrap_or(u32::MAX);
                let path = *paths.entry(path).or_insert(next);
                CachedConditionSite {
                    condition: table.index_of(graph, names, site.condition),
                    path,
                    call_edges: site.call_edges as usize,
                    cold: site.cold,
                    must: site.must,
                    drop_glue: site.drop_glue,
                }
            })
            .collect();
        let mut condition_paths: Vec<_> = paths.into_iter().collect();
        condition_paths.sort_unstable_by_key(|&(_, index)| index);
        self.condition_paths = condition_paths.into_iter().map(|(path, _)| path).collect();
    }

    /// The path of the summary to its condition `site` to splice below the frame of the function
    /// in a crate that calls it, its names in `names` (see [`Self::witness_tail`]): the location
    /// of the call of the function, and the frames after it.
    pub fn condition_witness_tail(
        &self,
        site: &CachedConditionSite,
        names: &mut NameStore,
    ) -> (Option<SourceSpan>, Vec<WitnessFrame>) {
        let Some(path) = self.condition_paths.get(site.path as usize) else {
            return (None, Vec::new());
        };
        let location = |location: Option<&String>| location.and_then(|l| parse_location(l));
        let tail = path
            .frames
            .iter()
            .enumerate()
            .map(|(idx, name)| WitnessFrame {
                name: FrameName::Fn(names.intern_owned(name)),
                span: location(path.locations.get(idx).and_then(Option::as_ref)),
                note: None,
            })
            .collect();
        (location(path.location.as_ref()), tail)
    }

    /// Makes the conditions of `sum`, the summary of `node`, an unknown of the summary: a caller
    /// that does not give the type arguments of the function cannot settle them.
    fn fold_conditions(
        &mut self,
        node: NodeId,
        graph: &CallGraph,
        result: &AnalysisResult,
        sum: &FunctionSummary,
        names: &NameRenderer<'_>,
    ) {
        let Some(site) = sum
            .conditions
            .iter()
            .min_by_key(|site| (site.cold, site.call_edges))
        else {
            return;
        };
        self.effects.incomplete = true;
        if let Some(hot) = &mut self.hot_effects
            && sum.conditions.iter().any(|site| !site.cold)
        {
            hot.incomplete = true;
        }
        let mut frames = result.condition_witness(graph, node, site);
        if let Some(last) = frames.last_mut() {
            last.name =
                FrameName::Unresolved(last.name.name(), UnresolvedReason::GenericIndirectTarget);
        }
        let (witness_frames, witness_locations) = super::frame_entries(&frames, names);
        let call_edges = site.call_edges as usize;
        if sum.primary_site.is_none() {
            self.witness_frames = witness_frames;
            self.witness_locations = witness_locations;
            self.call_edges = call_edges;
            self.predicate = AbstractPredicate::UnresolvedGenericTarget;
        } else if self
            .unknown
            .as_ref()
            .is_none_or(|unknown| (site.cold, call_edges) < (unknown.cold, unknown.call_edges))
        {
            self.unknown = Some(CachedUnknown {
                condition: AbstractPredicate::UnresolvedGenericTarget,
                witness_frames,
                witness_locations,
                call_edges,
                cold: site.cold,
            });
        }
    }

    /// The witness to splice below the frame of the function in a crate that calls it, its names
    /// in `names`: the location of the first frame, where the function itself makes the next
    /// call, and the frames after it. The first frame names the function as its own crate does,
    /// so it is left out.
    pub fn witness_tail(&self, names: &mut NameStore) -> (Option<SourceSpan>, Vec<WitnessFrame>) {
        witness_tail(&self.witness_frames, &self.witness_locations, names)
    }
}

/// The location of the first of `frames` and the frames after it, with the `locations` of
/// [`witness_entries`], their names in `names`.
fn witness_tail(
    frames: &[String],
    locations: &[Option<String>],
    names: &mut NameStore,
) -> (Option<SourceSpan>, Vec<WitnessFrame>) {
    let location = |idx: usize| {
        locations
            .get(idx)
            .and_then(Option::as_deref)
            .and_then(parse_location)
    };
    let tail = frames
        .iter()
        .enumerate()
        .skip(1)
        .map(|(idx, name)| WitnessFrame {
            name: FrameName::Fn(names.intern_owned(name)),
            span: location(idx),
            note: None,
        })
        .collect();
    (location(0), tail)
}

impl CrateSummaryCache {
    #[must_use]
    /// The cache of the local functions of `graph` in the crate `id` with the stable crate id
    /// `stable_crate_id`, whose names `names` renders.
    pub fn from_analysis(
        id: CrateId<'_>,
        stable_crate_id: u64,
        graph: &CallGraph,
        result: &AnalysisResult,
        names: &NameRenderer<'_>,
    ) -> Self {
        let mut summaries = FxHashMap::default();
        let mut conditions = CachedConditions::default();
        for node in graph.nodes() {
            // A polymorphic instance other than the definition has the type parameters of its
            // caller: no other crate instantiates its conditions.
            if !node.is_local
                || (node.is_polymorphic
                    && node
                        .item
                        .is_some_and(|item| node.instance != InstanceId::of_item(item)))
            {
                continue;
            }
            // Other crates read the summary under the functions of the arguments of each call.
            let source = node.argument_node.unwrap_or(node.id);
            if result.summaries.contains_key(&source) {
                let entry = CachedFunctionSummary::from_node_summary(
                    source,
                    graph,
                    result,
                    names,
                    Some(&mut conditions),
                );
                summaries.insert(node.instance, entry);
            }
        }
        Self {
            schema_version: SCHEMA_VERSION,
            crate_name: id.crate_name.to_owned(),
            package: id.package.to_owned(),
            stable_crate_id,
            summaries,
            conditions: conditions.table,
            trait_impls: BTreeMap::new(),
            unresolved_virtual_methods: Vec::new(),
            rule_matches: BTreeMap::new(),
            contract_violations: BTreeMap::new(),
        }
    }

    /// Loads every readable `*.json` summary cache in `dir`.
    #[must_use]
    pub fn load_dir(dir: &Path) -> Vec<Self> {
        json::load_dir_best_effort(dir)
    }

    /// The summary cache of each compilation of a crate in `dir`, by the stable crate id in its
    /// file name (`<package>.<crate>.<kind>.<stable crate id>.cache.json`), without reading the
    /// files.
    #[must_use]
    pub fn files_by_crate(dir: &Path) -> FxHashMap<u64, PathBuf> {
        let Ok(entries) = fs::read_dir(dir) else {
            return FxHashMap::default();
        };
        entries
            .flatten()
            .filter_map(|entry| {
                let crate_id = entry.file_name().to_str().and_then(cache_file_crate_id)?;
                Some((crate_id, entry.path()))
            })
            .collect()
    }
}

json::json_file_methods!(compact: CrateSummaryCache);
json::json_file_methods!(WorkspaceChaIndex);

#[cfg(test)]
mod tests {
    use super::CachedFunctionSummary;
    use heapguard_analysis::{
        CallGraph, CallTarget, CompilerNames, Contract, ContractEffect, ContractTable, FrameName,
        InstanceId, NameRenderer, SolverConfig, SourceSpan, solve,
    };

    /// The names of a graph whose names are all static.
    struct NoCompilerNames;

    impl CompilerNames for NoCompilerNames {
        fn write_name(&self, _: u32, _: &mut String) {
            unreachable!("the test names every node with a static text");
        }
    }

    /// kyle-elliott/heapguard#90: a summary names the contracts that its effects rest on by their
    /// key and effect, so a crate that reads it under other contracts names the same ones: the
    /// one of its run, at whatever index, else one that it adds.
    #[test]
    fn a_summary_names_its_contracts_under_the_contracts_of_any_reader() {
        let contract = |text: &str| Contract::parse(text).unwrap();
        let log = contract("log::Log::log=alloc-free");
        let subscriber = contract("tracing_core::Subscriber=alloc-free");
        let other = contract("other::Trait=may-allocate");
        let mut graph = CallGraph::new();
        graph.contracts = ContractTable::new(vec![log.clone(), subscriber.clone()]);
        let name = graph.names.intern_static("emit");
        let emit = graph.get_or_insert_node(InstanceId([1, 1]), name, None, true);
        let event = graph.names.intern_static("tracing_core::Subscriber::event");
        let id = graph.contracts.intern(&subscriber);
        graph.add_edge(
            emit,
            CallTarget::Contract(id, ContractEffect::AllocFree),
            SourceSpan::default(),
            FrameName::Contract(event, ContractEffect::AllocFree),
            false,
            false,
        );
        let result = solve(&graph, &SolverConfig::default());
        let names = NameRenderer::new(&graph.names, &NoCompilerNames);
        let written = CachedFunctionSummary::from_node_summary(emit, &graph, &result, &names, None);
        let read: CachedFunctionSummary =
            serde_json::from_str(&serde_json::to_string(&written).unwrap()).unwrap();
        for (reader, contracts) in [
            (
                "states it at another index",
                vec![subscriber.clone(), other.clone()],
            ),
            ("does not state it", vec![log.clone(), other.clone()]),
        ] {
            let mut table = ContractTable::new(contracts);
            let ids = read.contract_ids(&mut table);
            assert_eq!(
                ids.iter().map(|&id| table.get(id)).collect::<Vec<_>>(),
                [&subscriber],
                "a reader that {reader}"
            );
        }
    }
}
