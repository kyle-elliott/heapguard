//! Sound static resolution of indirect function pointers (`const`/`static` tables,
//! `std::thread::LocalKey`, `ReifyFnPointer`) and 1-CFA call-site argument specialization
//! for `&dyn Trait` / `&mut dyn FnMut` / `fn(...)` parameters.
//!
//! The functions that a value may point to are the functions of the immutable memory that it
//! reaches: a table in an immutable `static` or a `const` resolves to the functions of its
//! initializer, and memory that a program can write (`static mut`, interior mutability) to
//! none.

mod index;
mod local;
mod spec;

pub(crate) use index::CrateIndirectIndex;
pub(crate) use local::LocalIndirectFacts;
pub(crate) use spec::{SpecCall, build_call_spec_context, format_spec_suffix};

use rustc_hash::{FxHashMap, FxHashSet};
use rustc_hir::def::DefKind;
use rustc_hir::def_id::DefId;
use rustc_middle::mir::interpret::{AllocId, GlobalAlloc, Scalar};
use rustc_middle::mir::{self, Body, ConstValue, Operand, Place, ProjectionElem};
use rustc_middle::ty::{
    self, EarlyBinder, Instance, PolyFnSig, Ty, TyCtxt, TyKind, TypeVisitableExt, TypingEnv,
};
use rustc_span::{Span, sym};

/// The number of functions that one value may point to, unless the configuration sets another:
/// a table of more functions resolves to none.
pub const DEFAULT_MAX_FN_TARGETS: usize = 64;
/// Maximum number of concrete unsized types tracked for a single private struct field or local.
const MAX_UNSIZE_TARGETS: usize = 16;
/// Maximum 1-CFA specialization nesting depth.
pub const MAX_SPEC_DEPTH: usize = 16;
/// Maximum number of specialized variants per base call-graph node key.
pub const MAX_SPECS_PER_NODE: usize = 32;
/// The deepest chain of calls whose returned function pointers a body reads.
const MAX_RETURN_DEPTH: usize = 8;

/// Parameter specialization passed from a callsite into a callee (1-CFA).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ParamSpec<'tcx> {
    /// Parameter carries a known concrete type unsized to a `dyn Trait` reference/pointer/Box.
    UnsizeConcrete(Ty<'tcx>),
    /// Parameter carries a closed set of concrete callable instances (e.g., `ReifyFnPointer`
    /// argument or `&'static LocalKey<T>` / `&'static ConstTable` constant provenance).
    ConstFns(Vec<Instance<'tcx>>),
}

/// Ordered list of `(1-based MIR param local index, ParamSpec)`.
pub type SpecContext<'tcx> = Vec<(usize, ParamSpec<'tcx>)>;

/// Lattice value for known concrete function targets stored in a MIR local.
#[derive(Debug, Clone)]
pub enum FnPtrLattice<'tcx> {
    Known(Vec<Instance<'tcx>>),
    Unknown,
}

impl<'tcx> FnPtrLattice<'tcx> {
    /// The functions, when they are known and there are any.
    fn known(&self) -> Option<&[Instance<'tcx>]> {
        match self {
            Self::Known(fns) if !fns.is_empty() => Some(fns.as_slice()),
            _ => None,
        }
    }

    fn join_known(&mut self, incoming: &[Instance<'tcx>], max_fns: usize) {
        match self {
            Self::Unknown => {}
            Self::Known(existing) => {
                for &inst in incoming {
                    if !existing.contains(&inst) {
                        if existing.len() >= max_fns {
                            *self = Self::Unknown;
                            return;
                        }
                        existing.push(inst);
                    }
                }
            }
        }
    }

    fn join_lattice(&mut self, other: &Self, max_fns: usize) {
        match other {
            Self::Unknown => *self = Self::Unknown,
            Self::Known(fns) => self.join_known(fns, max_fns),
        }
    }
}

/// Lattice value for known concrete unsized receiver/argument types stored in a MIR local.
#[derive(Debug, Clone)]
pub enum UnsizeLattice<'tcx> {
    Known(Vec<Ty<'tcx>>),
    Unknown,
}

impl<'tcx> UnsizeLattice<'tcx> {
    fn join_known(&mut self, incoming: Ty<'tcx>) {
        match self {
            Self::Unknown => {}
            Self::Known(existing) => {
                if !existing.contains(&incoming) {
                    if existing.len() >= MAX_UNSIZE_TARGETS {
                        *self = Self::Unknown;
                        return;
                    }
                    existing.push(incoming);
                }
            }
        }
    }

    fn join_known_slice(&mut self, incoming: &[Ty<'tcx>]) {
        for &ty in incoming {
            self.join_known(ty);
        }
    }

    fn join_lattice(&mut self, other: &Self) {
        match other {
            Self::Unknown => *self = Self::Unknown,
            Self::Known(tys) => self.join_known_slice(tys),
        }
    }
}

/// Constant provenance facts extracted from evaluating a `mir::Const`.
#[derive(Debug)]
pub struct ConstProvenanceFacts<'tcx> {
    pub fn_targets: Vec<Instance<'tcx>>,
    pub vtable_tys: Vec<Ty<'tcx>>,
    /// The walk read all of the memory that the value reaches, and all of it is immutable: no
    /// other function or type can take the place of those it found.
    pub complete: bool,
}

impl<'tcx> ConstProvenanceFacts<'tcx> {
    /// The facts of a value that reaches no memory.
    fn new() -> Self {
        Self {
            fn_targets: Vec::new(),
            vtable_tys: Vec::new(),
            complete: true,
        }
    }

    /// The functions of a complete walk that found any.
    pub(crate) fn known_fns(&self) -> Option<&[Instance<'tcx>]> {
        (self.complete && !self.fn_targets.is_empty()).then_some(self.fn_targets.as_slice())
    }

    /// The one type of a complete walk that found one vtable.
    fn known_vtable(&self) -> Option<Ty<'tcx>> {
        match self.vtable_tys.as_slice() {
            [ty] if self.complete => Some(*ty),
            _ => None,
        }
    }

    /// The functions that the value may point to, moving them out without cloning.
    fn into_lattice(self) -> FnPtrLattice<'tcx> {
        if self.complete {
            FnPtrLattice::Known(self.fn_targets)
        } else {
            FnPtrLattice::Unknown
        }
    }
}

/// Extract `GlobalAlloc::Function` instances and `GlobalAlloc::VTable` concrete types
/// reachable from a `mir::Const`, up to `max_fns` functions.
#[must_use]
pub fn extract_const_provenance_facts<'tcx>(
    tcx: TyCtxt<'tcx>,
    caller_instance: Instance<'tcx>,
    typing_env: TypingEnv<'tcx>,
    raw_const: mir::Const<'tcx>,
    span: Span,
    max_fns: usize,
) -> ConstProvenanceFacts<'tcx> {
    let mut facts = ConstProvenanceFacts::new();
    let instantiated = caller_instance
        .try_instantiate_mir_and_normalize_erasing_regions(
            tcx,
            typing_env,
            EarlyBinder::bind(tcx, raw_const),
        )
        .unwrap_or(raw_const);

    if instantiated.has_param()
        || instantiated.has_escaping_bound_vars()
        || instantiated.has_placeholders()
        || instantiated.references_error()
    {
        facts.complete = false;
        return facts;
    }

    let Ok(val) = instantiated.eval(tcx, typing_env, span) else {
        facts.complete = false;
        return facts;
    };

    match val {
        ConstValue::Scalar(Scalar::Ptr(ptr, _)) => {
            walk_single_alloc(tcx, ptr.provenance.alloc_id(), max_fns, &mut facts);
        }
        ConstValue::Slice { alloc_id, .. } | ConstValue::Indirect { alloc_id, .. } => {
            walk_single_alloc(tcx, alloc_id, max_fns, &mut facts);
        }
        ConstValue::Scalar(Scalar::Int(_)) | ConstValue::ZeroSized => {}
    }

    facts
}

/// Fast path for a single root `AllocId` (avoids allocating `Vec` and `FxHashSet` for direct
/// function pointers, vtables, and `TypeId`s).
fn walk_single_alloc<'tcx>(
    tcx: TyCtxt<'tcx>,
    alloc_id: AllocId,
    max_fns: usize,
    facts: &mut ConstProvenanceFacts<'tcx>,
) {
    match tcx.global_alloc(alloc_id) {
        GlobalAlloc::Function { instance } => {
            if max_fns == 0 {
                facts.complete = false;
            } else {
                facts.fn_targets.push(instance);
            }
        }
        GlobalAlloc::VTable(ty, _) => {
            facts.vtable_tys.push(ty);
        }
        GlobalAlloc::TypeId { .. } => {}
        GlobalAlloc::Memory(_) | GlobalAlloc::Static(_) => {
            walk_allocs(tcx, vec![alloc_id], max_fns, facts);
        }
    }
}

/// Adds to `facts` the functions and vtables of the memory that `pending` reaches. The walk
/// stops incomplete at memory that the program can write (a `static mut`, a `static` with
/// interior mutability, a thread-local or foreign `static`), at a static that does not
/// evaluate, and past `max_fns` functions or [`MAX_UNSIZE_TARGETS`] vtables.
fn walk_allocs<'tcx>(
    tcx: TyCtxt<'tcx>,
    mut pending: Vec<AllocId>,
    max_fns: usize,
    facts: &mut ConstProvenanceFacts<'tcx>,
) {
    let mut visited = FxHashSet::default();
    while let Some(alloc_id) = pending.pop() {
        if !visited.insert(alloc_id) {
            continue;
        }
        let memory = match tcx.global_alloc(alloc_id) {
            GlobalAlloc::Function { instance } => {
                if !facts.fn_targets.contains(&instance) {
                    if facts.fn_targets.len() >= max_fns {
                        facts.complete = false;
                        return;
                    }
                    facts.fn_targets.push(instance);
                }
                continue;
            }
            GlobalAlloc::VTable(ty, _) => {
                if !facts.vtable_tys.contains(&ty) {
                    if facts.vtable_tys.len() >= MAX_UNSIZE_TARGETS {
                        facts.complete = false;
                        return;
                    }
                    facts.vtable_tys.push(ty);
                }
                continue;
            }
            GlobalAlloc::TypeId { .. } => continue,
            GlobalAlloc::Memory(mem) => mem,
            GlobalAlloc::Static(def_id) => {
                if tcx.is_foreign_item(def_id) || tcx.is_thread_local_static(def_id) {
                    facts.complete = false;
                    return;
                }
                let Ok(mem) = tcx.eval_static_initializer(def_id) else {
                    facts.complete = false;
                    return;
                };
                mem
            }
        };
        // The interning of a `static mut` or of a `static` that is not `Freeze` leaves its
        // memory mutable.
        if memory.inner().mutability.is_mut() {
            facts.complete = false;
            return;
        }
        pending.extend(
            memory
                .inner()
                .provenance()
                .ptrs()
                .iter()
                .map(|(_, prov)| prov.alloc_id()),
        );
    }
}

/// Filter candidate instances extracted from a `const` allocation so they structurally match
/// the `TyKind::FnPtr` call signature (arity + top-level input/output shape).
#[must_use]
pub fn filter_compatible_fn_targets<'tcx>(
    tcx: TyCtxt<'tcx>,
    candidates: &[Instance<'tcx>],
    call_sig: PolyFnSig<'tcx>,
) -> Vec<Instance<'tcx>> {
    let expected = call_sig.skip_binder();
    let expected_inputs = expected.inputs();
    let expected_output = expected.output();

    let mut matched = Vec::new();
    for &cand in candidates {
        if matches!(cand.def, ty::InstanceKind::Virtual(_, _)) {
            continue;
        }
        let cand_ty = cand.ty(tcx, TypingEnv::fully_monomorphized());
        // Closure-to-fn-ptr coercions are represented in `GlobalAlloc::Function` as
        // `Shim(ClosureOnce { call_once, closure })` whose `cand_ty` is `FnOnce::call_once`
        // with `args[0] = TyKind::Closure(_, cargs)`. Check the closure's own unpacked signature!
        let closure_args_opt = match cand_ty.kind() {
            TyKind::Closure(_, cargs) => Some(*cargs),
            TyKind::FnDef(_, _) => cand.args.types().next().and_then(|t| match t.kind() {
                TyKind::Closure(_, cargs) => Some(*cargs),
                _ => None,
            }),
            _ => None,
        };

        let sig_match = if let Some(cargs) = closure_args_opt {
            let csig = cargs.as_closure().sig().skip_binder();
            let inputs_match = match csig.inputs().first().map(|t| t.kind()) {
                Some(TyKind::Tuple(elems)) => {
                    elems.len() == expected_inputs.len()
                        && elems
                            .iter()
                            .zip(expected_inputs.iter())
                            .all(|(a, &b)| types_structurally_compatible(a, b))
                }
                _ => {
                    csig.inputs().len() == expected_inputs.len()
                        && csig
                            .inputs()
                            .iter()
                            .zip(expected_inputs.iter())
                            .all(|(&a, &b)| types_structurally_compatible(a, b))
                }
            };
            inputs_match && types_structurally_compatible(csig.output(), expected_output)
        } else if cand_ty.is_fn() {
            let cand_sig = cand_ty.fn_sig(tcx).skip_binder();
            cand_sig.inputs().len() == expected_inputs.len()
                && cand_sig
                    .inputs()
                    .iter()
                    .zip(expected_inputs.iter())
                    .all(|(&a, &b)| types_structurally_compatible(a, b))
                && types_structurally_compatible(cand_sig.output(), expected_output)
        } else {
            false
        };

        if sig_match {
            matched.push(cand);
        }
    }
    matched
}

fn types_structurally_compatible<'tcx>(a: Ty<'tcx>, b: Ty<'tcx>) -> bool {
    if a == b {
        return true;
    }
    match (a.kind(), b.kind()) {
        // Conservatively accept unresolved generic params / aliases / infer vars
        (TyKind::Param(_) | TyKind::Alias(..) | TyKind::Infer(_), _)
        | (_, TyKind::Param(_) | TyKind::Alias(..) | TyKind::Infer(_))
        | (TyKind::Bool, TyKind::Bool)
        | (TyKind::Char, TyKind::Char)
        | (TyKind::Str, TyKind::Str)
        | (TyKind::Never, TyKind::Never)
        | (TyKind::FnPtr(..), TyKind::FnPtr(..))
        | (TyKind::Dynamic(..), TyKind::Dynamic(..)) => true,
        (TyKind::Int(x), TyKind::Int(y)) => x == y,
        (TyKind::Uint(x), TyKind::Uint(y)) => x == y,
        (TyKind::Float(x), TyKind::Float(y)) => x == y,
        (TyKind::Ref(_, t1, m1), TyKind::Ref(_, t2, m2))
        | (TyKind::RawPtr(t1, m1), TyKind::RawPtr(t2, m2)) => {
            m1 == m2 && types_structurally_compatible(*t1, *t2)
        }
        (TyKind::Slice(t1), TyKind::Slice(t2)) | (TyKind::Array(t1, _), TyKind::Array(t2, _)) => {
            types_structurally_compatible(*t1, *t2)
        }
        (TyKind::Tuple(l1), TyKind::Tuple(l2)) => {
            l1.len() == l2.len()
                && l1
                    .iter()
                    .zip(l2.iter())
                    .all(|(x, y)| types_structurally_compatible(x, y))
        }
        (TyKind::Adt(d1, _), TyKind::Adt(d2, _)) => d1.did() == d2.did(),
        _ => false,
    }
}

fn operand_unsize_ty<'tcx>(
    tcx: TyCtxt<'tcx>,
    caller_instance: Instance<'tcx>,
    caller_env: TypingEnv<'tcx>,
    op: &Operand<'tcx>,
    facts: &LocalIndirectFacts<'tcx>,
    span: Span,
) -> Option<Ty<'tcx>> {
    match op {
        Operand::Copy(p) | Operand::Move(p) if p.projection.is_empty() => facts.get_unsize(p.local),
        Operand::Constant(c) => extract_const_provenance_facts(
            tcx,
            caller_instance,
            caller_env,
            c.const_,
            span,
            facts.max_fn_targets,
        )
        .known_vtable(),
        _ => None,
    }
}

/// The functions that `op` may point to, when they are known and there are any.
fn operand_const_fns<'tcx>(
    tcx: TyCtxt<'tcx>,
    caller_instance: Instance<'tcx>,
    caller_env: TypingEnv<'tcx>,
    op: &Operand<'tcx>,
    facts: &LocalIndirectFacts<'tcx>,
    span: Span,
) -> Option<Vec<Instance<'tcx>>> {
    match op {
        Operand::Copy(p) | Operand::Move(p) => facts
            .fn_targets
            .get(&p.local)
            .and_then(FnPtrLattice::known)
            .map(<[_]>::to_vec),
        Operand::Constant(c) => extract_const_provenance_facts(
            tcx,
            caller_instance,
            caller_env,
            c.const_,
            span,
            facts.max_fn_targets,
        )
        .known_fns()
        .map(<[_]>::to_vec),
        Operand::RuntimeChecks(_) => None,
    }
}

fn resolve_fn_def_instance<'tcx>(
    tcx: TyCtxt<'tcx>,
    typing_env: TypingEnv<'tcx>,
    ty: Ty<'tcx>,
) -> Option<Instance<'tcx>> {
    match ty.kind() {
        TyKind::FnDef(def_id, args_binder) => {
            let args = args_binder.skip_binder();
            let env = if args.has_param() {
                typing_env
            } else {
                TypingEnv::fully_monomorphized()
            };
            if let Ok(Some(inst)) = Instance::try_resolve(tcx, env, *def_id, args)
                && !matches!(inst.def, ty::InstanceKind::Virtual(_, _))
            {
                return Some(inst);
            }
        }
        TyKind::Closure(def_id, args) => {
            return Some(Instance::new_raw(*def_id, *args));
        }
        _ => {}
    }
    None
}

fn instantiate_ty_local<'tcx>(
    tcx: TyCtxt<'tcx>,
    instance: Instance<'tcx>,
    typing_env: TypingEnv<'tcx>,
    ty: Ty<'tcx>,
) -> Option<Ty<'tcx>> {
    instance
        .try_instantiate_mir_and_normalize_erasing_regions(
            tcx,
            typing_env,
            EarlyBinder::bind(tcx, ty),
        )
        .ok()
}

fn call_func_def_path<'tcx>(tcx: TyCtxt<'tcx>, func: &Operand<'tcx>) -> Option<String> {
    if let Operand::Constant(c) = func
        && let TyKind::FnDef(def_id, _) = c.const_.ty().kind()
    {
        return Some(tcx.def_path_str(*def_id));
    }
    None
}

fn is_const_table_forwarding_call(def_path: &str) -> bool {
    def_path.ends_with("::into_iter")
        || def_path.ends_with("::iter")
        || def_path.ends_with("::next")
        || def_path.ends_with("::get")
        || def_path.ends_with("::first")
        || def_path.ends_with("::last")
        || def_path.ends_with("::index")
        || def_path.ends_with("::as_slice")
        || def_path.ends_with("::deref")
        || def_path.ends_with("::copied")
        || def_path.ends_with("::cloned")
}

fn join_fn_known<'tcx, K: Eq + std::hash::Hash>(
    map: &mut FxHashMap<K, FnPtrLattice<'tcx>>,
    key: K,
    fns: &[Instance<'tcx>],
    max_fns: usize,
) {
    map.entry(key)
        .or_insert_with(|| FnPtrLattice::Known(Vec::new()))
        .join_known(fns, max_fns);
}

fn join_fn_lattice<'tcx, K: Eq + std::hash::Hash>(
    map: &mut FxHashMap<K, FnPtrLattice<'tcx>>,
    key: K,
    other: &FnPtrLattice<'tcx>,
    max_fns: usize,
) {
    map.entry(key)
        .or_insert_with(|| FnPtrLattice::Known(Vec::new()))
        .join_lattice(other, max_fns);
}

fn join_unsize_known<'tcx, K: Eq + std::hash::Hash>(
    map: &mut FxHashMap<K, UnsizeLattice<'tcx>>,
    key: K,
    ty: Ty<'tcx>,
) {
    map.entry(key)
        .and_modify(|e| e.join_known(ty))
        .or_insert_with(|| UnsizeLattice::Known(vec![ty]));
}

fn join_unsize_known_slice<'tcx, K: Eq + std::hash::Hash>(
    map: &mut FxHashMap<K, UnsizeLattice<'tcx>>,
    key: K,
    tys: &[Ty<'tcx>],
) {
    map.entry(key)
        .and_modify(|e| e.join_known_slice(tys))
        .or_insert_with(|| {
            if tys.len() > MAX_UNSIZE_TARGETS {
                UnsizeLattice::Unknown
            } else {
                UnsizeLattice::Known(tys.to_vec())
            }
        });
}

fn join_unsize_lattice<'tcx, K: Eq + std::hash::Hash>(
    map: &mut FxHashMap<K, UnsizeLattice<'tcx>>,
    key: K,
    other: &UnsizeLattice<'tcx>,
) {
    map.entry(key)
        .and_modify(|e| e.join_lattice(other))
        .or_insert_with(|| other.clone());
}

fn is_direct_fn_ptr_ty<'tcx>(tcx: TyCtxt<'tcx>, ty: Ty<'tcx>) -> bool {
    let inner = ty.peel_refs();
    match inner.kind() {
        TyKind::FnPtr(..) => true,
        TyKind::Adt(adt, args) if tcx.is_diagnostic_item(sym::Option, adt.did()) => args
            .types()
            .next()
            .is_some_and(|t| matches!(t.peel_refs().kind(), TyKind::FnPtr(..))),
        _ => false,
    }
}

pub(super) fn is_smart_ptr_adt(tcx: TyCtxt<'_>, adt: ty::AdtDef<'_>) -> bool {
    adt.is_box()
        || tcx.is_diagnostic_item(sym::Arc, adt.did())
        || tcx.is_diagnostic_item(sym::Rc, adt.did())
}

fn is_dyn_value_ty<'tcx>(tcx: TyCtxt<'tcx>, ty: Ty<'tcx>) -> bool {
    let inner = ty.peel_refs();
    match inner.kind() {
        TyKind::Dynamic(..) => true,
        TyKind::Adt(adt, args) => {
            if is_smart_ptr_adt(tcx, *adt) {
                return args
                    .types()
                    .next()
                    .is_some_and(|t| matches!(t.kind(), TyKind::Dynamic(..)));
            }
            if tcx.is_diagnostic_item(sym::Option, adt.did()) {
                return args.types().next().is_some_and(|t| is_dyn_value_ty(tcx, t));
            }
            false
        }
        _ => false,
    }
}

fn is_null_or_none_constant(op: &Operand<'_>) -> bool {
    match op {
        Operand::Constant(c) => match c.const_ {
            mir::Const::Val(ConstValue::Scalar(Scalar::Int(i)), _) => i.is_null(),
            mir::Const::Val(ConstValue::ZeroSized, _) => true,
            _ => false,
        },
        _ => false,
    }
}

fn place_field_target<'tcx>(
    body: &Body<'tcx>,
    tcx: TyCtxt<'tcx>,
    instance: Instance<'tcx>,
    typing_env: TypingEnv<'tcx>,
    place: &Place<'tcx>,
) -> Option<(DefId, usize, Ty<'tcx>)> {
    if place.projection.is_empty() {
        return None;
    }
    let last_field_pos = place
        .projection
        .iter()
        .rposition(|p| matches!(p, ProjectionElem::Field(..)))?;
    let ProjectionElem::Field(field_idx, raw_field_ty) = place.projection[last_field_pos] else {
        return None;
    };
    let mut cur_ty = body.local_decls[place.local].ty;
    for elem in &place.projection[..last_field_pos] {
        cur_ty = match *elem {
            ProjectionElem::Deref => cur_ty.builtin_deref(true)?,
            ProjectionElem::Field(_, fty) => fty,
            ProjectionElem::Index(_) | ProjectionElem::ConstantIndex { .. } => {
                cur_ty.builtin_index()?
            }
            ProjectionElem::Downcast(_, _) => cur_ty,
            _ => return None,
        };
    }
    let base_ty = instantiate_ty_local(tcx, instance, typing_env, cur_ty).unwrap_or(cur_ty);
    let field_ty =
        instantiate_ty_local(tcx, instance, typing_env, raw_field_ty).unwrap_or(raw_field_ty);
    match base_ty.peel_refs().kind() {
        TyKind::Adt(adt, _) if adt.is_struct() => Some((adt.did(), field_idx.as_usize(), field_ty)),
        _ => None,
    }
}

fn extract_static_def_id<'tcx>(
    tcx: TyCtxt<'tcx>,
    instance: Instance<'tcx>,
    typing_env: TypingEnv<'tcx>,
    raw_const: mir::Const<'tcx>,
    span: Span,
) -> Option<DefId> {
    if let mir::Const::Unevaluated(uv, _) = raw_const
        && matches!(tcx.def_kind(uv.def), DefKind::Static { .. })
    {
        return Some(uv.def);
    }
    let instantiated = instance
        .try_instantiate_mir_and_normalize_erasing_regions(
            tcx,
            typing_env,
            EarlyBinder::bind(tcx, raw_const),
        )
        .ok()?;
    let val = match instantiated {
        mir::Const::Val(v, _) => v,
        mir::Const::Unevaluated(uv, _) => {
            if matches!(tcx.def_kind(uv.def), DefKind::Static { .. }) {
                return Some(uv.def);
            }
            if uv.args.has_param() || uv.args.has_escaping_bound_vars() {
                return None;
            }
            tcx.const_eval_resolve(typing_env, uv, span).ok()?
        }
        mir::Const::Ty(_, _) => return None,
    };
    if let ConstValue::Scalar(Scalar::Ptr(ptr, _)) = val
        && let Some(GlobalAlloc::Static(sdid)) = tcx.try_get_global_alloc(ptr.provenance.alloc_id())
    {
        return Some(sdid);
    }
    None
}

fn operand_static_def_id<'tcx>(
    tcx: TyCtxt<'tcx>,
    instance: Instance<'tcx>,
    typing_env: TypingEnv<'tcx>,
    op: &Operand<'tcx>,
    static_refs: &FxHashMap<mir::Local, DefId>,
    span: Span,
) -> Option<DefId> {
    match op {
        Operand::Copy(p) | Operand::Move(p) => static_refs.get(&p.local).copied(),
        Operand::Constant(c) => extract_static_def_id(tcx, instance, typing_env, c.const_, span),
        Operand::RuntimeChecks(_) => None,
    }
}
