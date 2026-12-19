//! The models of the callees of a crate analysis: the specs of `heapguard-models` resolved to the
//! items of the loaded crates ([`ModelIndex`]), the signature guard of the purity rules
//! ([`guard`]), the facts of a call that a semantic model reads ([`call_type_context`]), the
//! function of a C library that a foreign item links to ([`c_library_function`]), the
//! self-checks of the specs and of the data of the C libraries ([`check_specs`],
//! [`check_c_library_data`]), and the allocators that the user names (`--custom-allocator`,
//! [`UserAllocators`]).

mod check;
mod context;
mod foreign;
mod guard;
mod index;

pub(crate) use check::{check_c_library_data, check_signature_guard, check_specs};
pub(crate) use context::call_type_context;
pub(crate) use foreign::c_library_function;
pub(crate) use index::{ModelIndex, is_pure_core_type};

use crate::identity::CanonicalPrinter;
use crate::rules::{CalleeNames, RuleBuckets, RuleCallee, RulePath};
use heapguard_models::{AllocatorTerminal, custom_allocator_terminal};
use heapguard_report::{RuleFlag, RuleMatches};
use rustc_middle::ty::TyCtxt;
use std::cell::Cell;

/// The functions that the user names as allocators (`--custom-allocator`), matched like the rules of
/// `--assume-alloc-free` ([`crate::rules`]). Each counts the callees that it names.
#[derive(Debug, Default)]
pub(crate) struct UserAllocators {
    /// Each rule as the user wrote it, its path and its matches, in the order of the
    /// configuration.
    rules: Vec<(String, RulePath, Cell<u32>)>,
    /// The rules by the name of the item that each ends in.
    buckets: RuleBuckets,
}

impl UserAllocators {
    /// The allocators of the rules `paths`; blank rules are left out.
    pub(crate) fn new(paths: &[String]) -> Self {
        let mut allocators = Self::default();
        for text in paths
            .iter()
            .map(|path| path.trim())
            .filter(|path| !path.is_empty())
        {
            let path = RulePath::parse(text);
            allocators
                .buckets
                .insert(path.name(), allocators.rules.len());
            allocators.rules.push((text.to_owned(), path, Cell::new(0)));
        }
        allocators
    }

    /// The terminal of `callee` when a rule names it as an allocator: its effect comes from the
    /// name of its item, its witness frame is its canonical path.
    pub(crate) fn terminal<'tcx>(
        &self,
        tcx: TyCtxt<'tcx>,
        printer: &CanonicalPrinter<'tcx>,
        callee: RuleCallee<'tcx>,
    ) -> Option<AllocatorTerminal> {
        let mut names: Option<CalleeNames<'_, 'tcx>> = None;
        let mut is_allocator = false;
        for index in self.buckets.of(tcx, callee.def_id, callee.link_symbol) {
            let (_, path, matches) = &self.rules[index];
            let names = names.get_or_insert_with(|| CalleeNames::new(tcx, printer, callee));
            if path.matches(names) {
                matches.set(matches.get().saturating_add(1));
                is_allocator = true;
            }
        }
        if !is_allocator {
            return None;
        }
        let mut path = String::new();
        printer.write_item(callee.def_id, &mut path);
        let item_name = tcx.opt_item_name(callee.def_id);
        Some(custom_allocator_terminal(
            path,
            item_name.as_ref().map_or("", |name| name.as_str()),
        ))
    }

    /// How often each rule matched, in the order of the configuration.
    pub(crate) fn match_counts(&self) -> impl Iterator<Item = RuleMatches> {
        self.rules.iter().map(|(text, _, matches)| RuleMatches {
            flag: RuleFlag::Allocator,
            rule: text.clone(),
            matches: matches.get(),
        })
    }
}
