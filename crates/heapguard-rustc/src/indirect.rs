//! Sound static resolution of indirect function pointers (`const`/`static` tables,
//! `std::thread::LocalKey`, `ReifyFnPointer`) and 1-CFA call-site argument specialization
//! for `&dyn Trait` / `&mut dyn FnMut` / `fn(...)` parameters.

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
use rustc_span::Span;

/// Maximum number of concrete function targets extracted from a single `const`/`static` allocation.
const MAX_CONST_FN_TARGETS: usize = 64;
/// Maximum number of concrete unsized types tracked for a single private struct field or local.
const MAX_UNSIZE_TARGETS: usize = 16;
/// Maximum pointer-chasing depth when walking `GlobalAlloc::Memory` / `Static` provenances.
const MAX_ALLOC_WALK_DEPTH: usize = 4;
/// Maximum 1-CFA specialization nesting depth.
pub const MAX_SPEC_DEPTH: usize = 4;
/// Maximum number of specialized variants per base call-graph node key.
pub const MAX_SPECS_PER_NODE: usize = 32;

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
    fn join_known(&mut self, incoming: &[Instance<'tcx>]) {
        match self {
            Self::Unknown => {}
            Self::Known(existing) => {
                for &inst in incoming {
                    if !existing.contains(&inst) {
                        if existing.len() >= MAX_CONST_FN_TARGETS {
                            *self = Self::Unknown;
                            return;
                        }
                        existing.push(inst);
                    }
                }
            }
        }
    }

    fn join_lattice(&mut self, other: &Self) {
        match other {
            Self::Unknown => *self = Self::Unknown,
            Self::Known(fns) => self.join_known(fns),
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
#[derive(Debug, Default)]
pub struct ConstProvenanceFacts<'tcx> {
    pub fn_targets: Vec<Instance<'tcx>>,
    pub vtable_tys: Vec<Ty<'tcx>>,
}

/// Extract `GlobalAlloc::Function` instances and `GlobalAlloc::VTable` concrete types
/// reachable from a `mir::Const`.
#[must_use]
pub fn extract_const_provenance_facts<'tcx>(
    tcx: TyCtxt<'tcx>,
    caller_instance: Instance<'tcx>,
    typing_env: TypingEnv<'tcx>,
    raw_const: mir::Const<'tcx>,
    span: Span,
) -> ConstProvenanceFacts<'tcx> {
    let mut facts = ConstProvenanceFacts::default();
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
        return facts;
    }

    let Ok(val) = instantiated.eval(tcx, typing_env, span) else {
        return facts;
    };

    let mut visited = FxHashSet::default();
    match val {
        ConstValue::Scalar(Scalar::Ptr(ptr, _)) => {
            walk_alloc(tcx, ptr.provenance.alloc_id(), 0, &mut visited, &mut facts);
        }
        ConstValue::Slice { alloc_id, .. } | ConstValue::Indirect { alloc_id, .. } => {
            walk_alloc(tcx, alloc_id, 0, &mut visited, &mut facts);
        }
        ConstValue::Scalar(Scalar::Int(_)) | ConstValue::ZeroSized => {}
    }

    facts
}

fn walk_alloc<'tcx>(
    tcx: TyCtxt<'tcx>,
    alloc_id: AllocId,
    depth: usize,
    visited: &mut FxHashSet<AllocId>,
    facts: &mut ConstProvenanceFacts<'tcx>,
) {
    if depth > MAX_ALLOC_WALK_DEPTH
        || !visited.insert(alloc_id)
        || facts.fn_targets.len() >= MAX_CONST_FN_TARGETS
    {
        return;
    }

    match tcx.global_alloc(alloc_id) {
        GlobalAlloc::Function { instance } => {
            if !facts.fn_targets.contains(&instance) {
                facts.fn_targets.push(instance);
            }
        }
        GlobalAlloc::VTable(ty, _) => {
            if facts.vtable_tys.len() < 8 && !facts.vtable_tys.contains(&ty) {
                facts.vtable_tys.push(ty);
            }
        }
        GlobalAlloc::Memory(mem) => {
            for (_, prov) in mem.inner().provenance().ptrs().iter() {
                walk_alloc(tcx, prov.alloc_id(), depth + 1, visited, facts);
            }
        }
        GlobalAlloc::Static(def_id) => {
            if !tcx.is_foreign_item(def_id)
                && !tcx.is_thread_local_static(def_id)
                && let Ok(mem) = tcx.eval_static_initializer(def_id)
            {
                for (_, prov) in mem.inner().provenance().ptrs().iter() {
                    walk_alloc(tcx, prov.alloc_id(), depth + 1, visited, facts);
                }
            }
        }
        GlobalAlloc::TypeId { .. } => {}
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
        Operand::Constant(c) => {
            let f =
                extract_const_provenance_facts(tcx, caller_instance, caller_env, c.const_, span);
            if f.vtable_tys.len() == 1 {
                Some(f.vtable_tys[0])
            } else {
                None
            }
        }
        _ => None,
    }
}

fn operand_const_fns<'tcx>(
    tcx: TyCtxt<'tcx>,
    caller_instance: Instance<'tcx>,
    caller_env: TypingEnv<'tcx>,
    op: &Operand<'tcx>,
    fn_targets: &FxHashMap<mir::Local, FnPtrLattice<'tcx>>,
    span: Span,
) -> Option<Vec<Instance<'tcx>>> {
    match op {
        Operand::Copy(p) | Operand::Move(p) => match fn_targets.get(&p.local) {
            Some(FnPtrLattice::Known(fns)) if !fns.is_empty() => Some(fns.clone()),
            _ => None,
        },
        Operand::Constant(c) => {
            let f =
                extract_const_provenance_facts(tcx, caller_instance, caller_env, c.const_, span);
            if f.fn_targets.is_empty() {
                None
            } else {
                Some(f.fn_targets)
            }
        }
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
) {
    map.entry(key)
        .and_modify(|e| e.join_known(fns))
        .or_insert_with(|| FnPtrLattice::Known(fns.to_vec()));
}

fn join_fn_lattice<'tcx, K: Eq + std::hash::Hash>(
    map: &mut FxHashMap<K, FnPtrLattice<'tcx>>,
    key: K,
    other: &FnPtrLattice<'tcx>,
) {
    map.entry(key)
        .and_modify(|e| e.join_lattice(other))
        .or_insert_with(|| other.clone());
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
        TyKind::Adt(adt, args) if tcx.def_path_str(adt.did()).ends_with("::Option") => args
            .types()
            .next()
            .is_some_and(|t| matches!(t.peel_refs().kind(), TyKind::FnPtr(..))),
        _ => false,
    }
}

fn is_dyn_value_ty<'tcx>(tcx: TyCtxt<'tcx>, ty: Ty<'tcx>) -> bool {
    let inner = ty.peel_refs();
    match inner.kind() {
        TyKind::Dynamic(..) => true,
        TyKind::Adt(adt, args) => {
            if adt.is_box() {
                return args
                    .types()
                    .next()
                    .is_some_and(|t| matches!(t.kind(), TyKind::Dynamic(..)));
            }
            if tcx.def_path_str(adt.did()).ends_with("::Option") {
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
