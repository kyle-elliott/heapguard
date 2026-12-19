//! The public path of an item of a crate in that crate's own module tree, the crate name
//! excluded: the walk of the public modules, enums and traits of the crate from its root, level by
//! level and only as deep as a lookup needs. A re-export by another crate never counts, so a
//! dependency's `pub use std::sync::Condvar;` leaves `std::sync::Condvar` as it is. The analyzed
//! crate asks for its own items only for the summaries that other crates read.

use rustc_hash::FxHashMap;
use rustc_hir::def::{DefKind, Res};
use rustc_hir::def_id::{CRATE_DEF_INDEX, CrateNum, DefId, DefIndex};
use rustc_middle::ty::TyCtxt;
use rustc_span::{Symbol, kw};
use smallvec::SmallVec;
use std::cell::RefCell;
use std::cmp::Ordering;

/// The segments of a path, the crate excluded. Paths of more segments are rare.
pub(crate) type Segments = SmallVec<[Symbol; 8]>;

/// The public paths of the items of each loaded crate in its own module tree, walked level by
/// level from the crate root on first need, as far as needed (one walk per crate per analysis).
pub(crate) struct PublicPaths<'tcx> {
    tcx: TyCtxt<'tcx>,
    /// The walk of each crate that a lookup needed.
    crates: RefCell<FxHashMap<CrateNum, CrateWalk>>,
    /// The result of each lookup.
    found: RefCell<FxHashMap<DefId, Option<(Segments, bool)>>>,
}

/// The walk of one crate so far.
struct CrateWalk {
    /// Each item of the crate reached so far, with its best step.
    steps: FxHashMap<DefIndex, Step>,
    /// The modules, enums and traits of the deepest expanded level, whose children form the next
    /// level, with whether their path is hidden.
    frontier: Vec<(DefIndex, bool)>,
    /// The depth of the deepest expanded level.
    depth: u16,
    /// No module is left to expand.
    done: bool,
}

/// The last step of the best path of an item found so far.
#[derive(Clone, Copy)]
struct Step {
    /// The module, enum or trait that names the item.
    parent: DefIndex,
    /// The name that it gives the item.
    name: Symbol,
    /// The number of segments of the path.
    depth: u16,
    /// Whether a `#[doc(hidden)]` module or re-export, or a `_` name, is on the path.
    hidden: bool,
}

impl<'tcx> PublicPaths<'tcx> {
    /// No walk yet.
    pub(crate) fn new(tcx: TyCtxt<'tcx>) -> Self {
        Self {
            tcx,
            crates: RefCell::default(),
            found: RefCell::default(),
        }
    }

    /// The public path of `item` in its own crate, the crate name excluded, and whether only a
    /// hidden path reaches it; `None` when it has none (the definition path names it then). The
    /// path is the shortest; a visible one beats a hidden one; of two of one length, the one whose
    /// last step defines the item, else the bytewise first. Asked for the items that can be module
    /// children: modules, functions, ADTs, traits, aliases, constants, statics, foreign items.
    pub(crate) fn path(&self, item: DefId) -> Option<(Segments, bool)> {
        if let Some(found) = self.found.borrow().get(&item) {
            return found.clone();
        }
        let found = self.look_up(item);
        self.found.borrow_mut().insert(item, found.clone());
        found
    }

    /// Each item of `krate` with a visible public path, with that path: the whole walk.
    pub(crate) fn visible_items(&self, krate: CrateNum) -> Vec<(DefId, Segments)> {
        let mut crates = self.crates.borrow_mut();
        let walk = crates.entry(krate).or_insert_with(CrateWalk::new);
        while !walk.done {
            walk.expand(self.tcx, krate);
        }
        walk.steps
            .iter()
            .filter(|(_, step)| !step.hidden)
            .filter_map(|(&index, _)| Some((DefId { krate, index }, walk.segments(index)?)))
            .collect()
    }

    /// [`Self::path`] without the memo: expands whole levels until a visible path reaches `item`
    /// (the level that finds it is complete, so its choice is exact), or until no path shorter
    /// than the definition path can be left when that one is visible and public, or until the
    /// walk is done.
    fn look_up(&self, item: DefId) -> Option<(Segments, bool)> {
        let tcx = self.tcx;
        // A `pub use` cannot export an item that is not `pub`.
        if !tcx.visibility(item).is_public() {
            return None;
        }
        let mut bound = self.definition_length(item);
        let mut crates = self.crates.borrow_mut();
        let walk = crates.entry(item.krate).or_insert_with(CrateWalk::new);
        loop {
            if let Some(step) = walk.steps.get(&item.index)
                && !step.hidden
            {
                return Some((walk.segments(item.index)?, false));
            }
            if let Some(len) = bound
                && walk.depth + 1 >= len
            {
                // No visible path shorter than the definition path exists, and of those of its
                // length, the one whose last step defines the item wins: the path of its module,
                // which the expanded levels hold, and its name.
                if let Some(mut path) = walk.segments(tcx.parent(item).index) {
                    path.push(tcx.item_name(item));
                    return Some((path, false));
                }
                bound = None;
            }
            if walk.done {
                return walk
                    .steps
                    .contains_key(&item.index)
                    .then(|| Some((walk.segments(item.index)?, true)))
                    .flatten();
            }
            walk.expand(tcx, item.krate);
        }
    }

    /// The number of segments of the definition path of `item` when that path is a visible public
    /// path: every module on it is `pub` and none is `#[doc(hidden)]`.
    fn definition_length(&self, item: DefId) -> Option<u16> {
        let tcx = self.tcx;
        if tcx.opt_item_name(item)? == kw::Underscore {
            return None;
        }
        let mut len = 1;
        let mut module = tcx.opt_parent(item)?;
        while !module.is_crate_root() {
            if tcx.def_kind(module) != DefKind::Mod
                || !tcx.visibility(module).is_public()
                || tcx.is_doc_hidden(module)
            {
                return None;
            }
            len += 1;
            module = tcx.opt_parent(module)?;
        }
        Some(len)
    }
}

impl CrateWalk {
    /// The walk before its first level: the crate root.
    fn new() -> Self {
        Self {
            steps: FxHashMap::default(),
            frontier: vec![(CRATE_DEF_INDEX, false)],
            depth: 0,
            done: false,
        }
    }

    /// Reaches the public children of the modules, enums and traits of the deepest level that are
    /// items of `krate` (a re-export of another crate's item or module counts for that crate
    /// alone), except macros.
    fn expand(&mut self, tcx: TyCtxt<'_>, krate: CrateNum) {
        let depth = self.depth + 1;
        let mut next = Vec::new();
        for (module, module_hidden) in std::mem::take(&mut self.frontier) {
            let module_id = DefId {
                krate,
                index: module,
            };
            let children = match module_id.as_local() {
                Some(local) => tcx.module_children_local(local),
                None => tcx.module_children(module_id),
            };
            for child in children {
                if !child.vis.is_public() {
                    continue;
                }
                let Res::Def(kind, def_id) = child.res else {
                    continue;
                };
                if def_id.krate != krate || matches!(kind, DefKind::Macro(_)) {
                    continue;
                }
                // `is_doc_hidden` on modules and re-exports only: on every item it costs more
                // than the walk.
                let hidden = module_hidden
                    || child.ident.name == kw::Underscore
                    || child
                        .reexport_chain
                        .first()
                        .and_then(|reexport| reexport.id())
                        .is_some_and(|id| tcx.is_doc_hidden(id))
                    || (kind == DefKind::Mod && tcx.is_doc_hidden(def_id));
                let candidate = Step {
                    parent: module,
                    name: child.ident.name,
                    depth,
                    hidden,
                };
                let expands = kind.is_module_like();
                match self.steps.get(&def_id.index).copied() {
                    None => {
                        self.steps.insert(def_id.index, candidate);
                        if expands {
                            next.push((def_id.index, hidden));
                        }
                    }
                    Some(old) => {
                        let better = match (old.hidden, hidden) {
                            (true, false) => true,
                            (false, true) => false,
                            _ => {
                                old.depth == depth
                                    && self.breaks_tie(tcx, def_id, candidate, old)
                                        == Ordering::Less
                            }
                        };
                        if better {
                            self.steps.insert(def_id.index, candidate);
                            // Its children were reached through a hidden path only.
                            if expands && old.hidden {
                                next.push((def_id.index, false));
                            }
                        }
                    }
                }
            }
        }
        self.frontier = next;
        self.depth = depth;
        self.done = self.frontier.is_empty();
    }

    /// The order of two last steps `a` and `b` of one length and visibility to `item`: the one
    /// that defines the item first, else the one whose path is bytewise first.
    fn breaks_tie(&self, tcx: TyCtxt<'_>, item: DefId, a: Step, b: Step) -> Ordering {
        let defines = |step: Step| {
            tcx.opt_parent(item).map(|parent| parent.index) == Some(step.parent)
                && tcx.opt_item_name(item) == Some(step.name)
        };
        match (defines(a), defines(b)) {
            (true, false) => return Ordering::Less,
            (false, true) => return Ordering::Greater,
            _ => {}
        }
        let render = |step: Step| {
            let mut text = String::new();
            for segment in self.segments(step.parent).unwrap_or_default() {
                text.push_str(segment.as_str());
                text.push_str("::");
            }
            text.push_str(step.name.as_str());
            text
        };
        render(a).cmp(&render(b))
    }

    /// The segments of the best path of `index` found so far: empty for the crate root, `None`
    /// when the walk has not reached it.
    fn segments(&self, index: DefIndex) -> Option<Segments> {
        let mut segments = Segments::new();
        let mut current = index;
        while current != CRATE_DEF_INDEX {
            // A path holds each item once.
            if segments.len() > self.steps.len() {
                return None;
            }
            let step = self.steps.get(&current)?;
            segments.push(step.name);
            current = step.parent;
        }
        segments.reverse();
        Some(segments)
    }
}
