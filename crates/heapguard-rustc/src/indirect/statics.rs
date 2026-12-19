//! The statics that an operand refers to: a constant `&STATIC`, or a local whose values point to
//! statics, joined over every value assigned to it (an `if` that picks `&A` or `&B` refers to
//! both).

use super::extract_static_def_id;
use rustc_hash::FxHashMap;
use rustc_hir::def_id::DefId;
use rustc_middle::mir::{self, Operand};
use rustc_middle::ty::{Instance, TyCtxt, TypingEnv};
use rustc_span::Span;

/// The statics that a local may refer to, joined over every value assigned to it.
#[derive(Debug, Default)]
pub(crate) struct StaticRefs {
    /// The statics.
    statics: Vec<DefId>,
    /// The local may also refer to memory other than these statics.
    other: bool,
}

impl StaticRefs {
    /// Every static that the local may refer to.
    pub(super) fn may(&self) -> &[DefId] {
        &self.statics
    }

    /// The statics that the local refers to, when it refers to nothing else.
    pub(super) fn only(&self) -> Option<&[DefId]> {
        (!self.other && !self.statics.is_empty()).then_some(self.statics.as_slice())
    }

    /// `local` of `refs` may refer to the static `sdid`.
    pub(super) fn refer_static(
        refs: &mut FxHashMap<mir::Local, Self>,
        local: mir::Local,
        sdid: DefId,
    ) {
        let entry = refs.entry(local).or_default();
        if !entry.statics.contains(&sdid) {
            entry.statics.push(sdid);
        }
    }

    /// `local` of `refs` may refer to the statics that `src` may refer to, or to other memory.
    pub(super) fn refer_local(
        refs: &mut FxHashMap<mir::Local, Self>,
        local: mir::Local,
        src: mir::Local,
    ) {
        if local == src {
            return;
        }
        let Some(src_refs) = refs.get(&src) else {
            Self::refer_other(refs, local);
            return;
        };
        let (count, other) = (src_refs.statics.len(), src_refs.other);
        for pos in 0..count {
            let sdid = refs[&src].statics[pos];
            Self::refer_static(refs, local, sdid);
        }
        refs.entry(local).or_default().other |= other;
    }

    /// `local` of `refs` may refer to memory other than a static. Only a local that may refer to
    /// a static keeps the fact: the second pass of the facts of a body records it for an
    /// assignment that comes before the first reference to a static.
    pub(super) fn refer_other(refs: &mut FxHashMap<mir::Local, Self>, local: mir::Local) {
        if let Some(entry) = refs.get_mut(&local) {
            entry.other = true;
        }
    }
}

/// The statics that an operand refers to.
pub(super) enum OperandStatics<'a> {
    /// The static of a constant.
    One(DefId),
    /// The statics of a local.
    Several(&'a [DefId]),
}

impl OperandStatics<'_> {
    /// The statics.
    pub(super) fn as_slice(&self) -> &[DefId] {
        match self {
            Self::One(def_id) => std::slice::from_ref(def_id),
            Self::Several(def_ids) => def_ids,
        }
    }
}

/// Which statics of a local count.
#[derive(Clone, Copy)]
pub(super) enum Refers {
    /// The statics of a local that refers to nothing else: a read of the operand reads one of
    /// them.
    Only,
    /// Every static that a local may refer to: a write through the operand may write any of them.
    May,
}

/// The statics that `op` of the body of `instance` refers to, as `refers` counts them.
pub(super) fn operand_statics<'a, 'tcx>(
    tcx: TyCtxt<'tcx>,
    (instance, typing_env): (Instance<'tcx>, TypingEnv<'tcx>),
    op: &Operand<'tcx>,
    static_refs: &'a FxHashMap<mir::Local, StaticRefs>,
    span: Span,
    refers: Refers,
) -> Option<OperandStatics<'a>> {
    match op {
        Operand::Copy(place) | Operand::Move(place) => {
            let refs = static_refs.get(&place.local)?;
            let statics = match refers {
                Refers::Only => refs.only()?,
                Refers::May => refs.may(),
            };
            (!statics.is_empty()).then_some(OperandStatics::Several(statics))
        }
        Operand::Constant(c) => extract_static_def_id(tcx, instance, typing_env, c.const_, span)
            .map(OperandStatics::One),
        Operand::RuntimeChecks(_) => None,
    }
}
