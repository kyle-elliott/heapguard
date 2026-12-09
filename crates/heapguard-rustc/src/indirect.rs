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
mod seed;
mod spec;

pub(crate) use index::CrateIndirectIndex;
pub(crate) use local::LocalIndirectFacts;
pub(crate) use spec::{SpecCall, build_call_spec_context, format_spec_suffix};

use crate::rustc_util::{
    call_fn_def_id, instantiate_ty, is_formatter_adt, is_lazy_cell_adt, is_smart_ptr_adt,
    resolve_env,
};
use rustc_hash::{FxHashMap, FxHashSet};
use rustc_hir::def::DefKind;
use rustc_hir::def_id::DefId;
use rustc_middle::mir::interpret::{AllocId, ConstAllocation, GlobalAlloc, Scalar};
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

/// Generic bounded-set lattice for tracking concrete function instances or concrete unsized
/// types up to a finite bound before widening to `Unknown`.
#[derive(Debug, Clone)]
pub enum BoundedSetLattice<T> {
    Known(Vec<T>),
    Unknown,
}

impl<T: PartialEq + Copy> BoundedSetLattice<T> {
    /// The known items, when known and non-empty.
    fn known(&self) -> Option<&[T]> {
        match self {
            Self::Known(items) if !items.is_empty() => Some(items.as_slice()),
            _ => None,
        }
    }

    fn join_one(&mut self, incoming: T, limit: usize) {
        match self {
            Self::Unknown => {}
            Self::Known(existing) => {
                if !existing.contains(&incoming) {
                    if existing.len() >= limit {
                        *self = Self::Unknown;
                        return;
                    }
                    existing.push(incoming);
                }
            }
        }
    }

    fn join_known(&mut self, incoming: &[T], limit: usize) {
        for &item in incoming {
            self.join_one(item, limit);
            if matches!(self, Self::Unknown) {
                return;
            }
        }
    }

    fn join_lattice(&mut self, other: &Self, limit: usize) {
        match other {
            Self::Unknown => *self = Self::Unknown,
            Self::Known(items) => self.join_known(items, limit),
        }
    }
}

/// Lattice value for known concrete function targets stored in a MIR local.
pub type FnPtrLattice<'tcx> = BoundedSetLattice<Instance<'tcx>>;
/// Lattice value for known concrete unsized receiver/argument types stored in a MIR local.
pub type UnsizeLattice<'tcx> = BoundedSetLattice<Ty<'tcx>>;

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
        // `Instance::ty(tcx, TypingEnv::fully_monomorphized())` calls panicking
        // `normalize_erasing_regions` and ICEs if `cand` still carries generic/const parameters
        // (e.g. polymorphic closures in `sqlx-core`). Extract the unnormalized closure/fn type
        // directly in that case.
        let (cand_ty_opt, closure_args_opt) = if cand.args.has_param()
            || cand.args.has_infer()
            || cand.args.has_placeholders()
            || cand.args.has_escaping_bound_vars()
        {
            if tcx.is_closure_like(cand.def_id()) {
                (None, Some(cand.args))
            } else if let Some(cargs) = cand.args.types().next().and_then(|t| match t.kind() {
                TyKind::Closure(_, cargs) => Some(*cargs),
                _ => None,
            }) {
                (None, Some(cargs))
            } else if cand.args.len() == tcx.generics_of(cand.def_id()).count() {
                (
                    Some(
                        tcx.type_of(cand.def_id())
                            .instantiate(tcx, cand.args)
                            .skip_normalization(),
                    ),
                    None,
                )
            } else {
                // Polymorphic shim whose args cannot be safely instantiated: keep conservatively.
                matched.push(cand);
                continue;
            }
        } else {
            let cand_ty = cand.ty(tcx, TypingEnv::fully_monomorphized());
            // Closure-to-fn-ptr coercions are represented in `GlobalAlloc::Function` as
            // `Shim(ClosureOnce { call_once, closure })` whose `cand_ty` is `FnOnce::call_once`
            // with `args[0] = TyKind::Closure(_, cargs)`. Check the closure's own unpacked signature!
            let closure_args = match cand_ty.kind() {
                TyKind::Closure(_, cargs) => Some(*cargs),
                TyKind::FnDef(_, _) => cand.args.types().next().and_then(|t| match t.kind() {
                    TyKind::Closure(_, cargs) => Some(*cargs),
                    _ => None,
                }),
                _ => None,
            };
            (Some(cand_ty), closure_args)
        };

        let sig_match = if let Some(cargs) = closure_args_opt {
            if !matches!(
                cargs.as_closure().sig_as_fn_ptr_ty().kind(),
                TyKind::FnPtr(..)
            ) {
                matched.push(cand);
                continue;
            }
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
        } else if let Some(cand_ty) = cand_ty_opt
            && cand_ty.is_fn()
        {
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
            let (env, _) = resolve_env(args, typing_env);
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

/// Walks all provenance pointers inside `alloc` into `ConstProvenanceFacts`.
fn walk_const_allocation<'tcx>(
    tcx: TyCtxt<'tcx>,
    alloc: ConstAllocation<'tcx>,
    max_fns: usize,
) -> ConstProvenanceFacts<'tcx> {
    let mut facts = ConstProvenanceFacts::new();
    let roots = alloc
        .inner()
        .provenance()
        .ptrs()
        .iter()
        .map(|(_, prov)| prov.alloc_id())
        .collect();
    walk_allocs(tcx, roots, max_fns, &mut facts);
    facts
}

/// Returns `(is_atomic_ptr, is_once_cell)` for a callee def-path.
fn classify_static_cell_path(callee_path: &str) -> (bool, bool) {
    let is_atomic_ptr = callee_path.contains("AtomicPtr") || callee_path.contains("atomic::Atomic");
    let is_once_cell = callee_path.contains("OnceLock") || callee_path.contains("OnceCell");
    (is_atomic_ptr, is_once_cell)
}

/// Flags describing which provenance-forwarding rules apply to a direct call.
#[expect(
    clippy::struct_excessive_bools,
    reason = "four independent provenance-forwarding channels on one direct call"
)]
#[derive(Default, Clone, Copy)]
struct ForwardingFlags {
    /// Load from a closed `static AtomicPtr` / `OnceLock` / `OnceCell` / `LazyLock` / `LazyCell`.
    static_cell_load: bool,
    /// `core::fmt::Formatter::new` / `new_v1` forwarding `&mut dyn fmt::Write`.
    formatter_ctor: bool,
    /// Slice/array/Option accessor or `transmute` forwarding constant fn-pointer provenance.
    const_table_fn: bool,
    /// Reference/Option/smart-pointer forwarding of `dyn` concrete receiver types.
    unsize_forward: bool,
}

/// Returns true if `name` is one of the slice/array/Option accessor methods that preserve
/// constant-table function-pointer provenance without mutating element functions.
pub(super) fn is_const_table_method_name(name: &str) -> bool {
    matches!(
        name,
        "into_iter"
            | "iter"
            | "next"
            | "get"
            | "first"
            | "last"
            | "index"
            | "as_slice"
            | "deref"
            | "copied"
            | "cloned"
    )
}

/// Single source of truth for indirect-call provenance forwarding.
///
/// Dispatches on the interned item name first so non-matching calls never format `def_path_str`.
fn classify_forwarding_call<'tcx>(
    tcx: TyCtxt<'tcx>,
    func: &Operand<'tcx>,
    receiver_ty: impl FnOnce() -> Ty<'tcx>,
) -> ForwardingFlags {
    let Some(def_id) = call_fn_def_id(func) else {
        return ForwardingFlags::default();
    };
    let Some(name_sym) = tcx.opt_item_name(def_id) else {
        return ForwardingFlags::default();
    };
    let name = name_sym.as_str();
    let mut flags = ForwardingFlags::default();

    if is_const_table_method_name(name) || name == "transmute" {
        flags.const_table_fn = true;
    }

    match name {
        // Static-cell reads & lazy deref/force
        "load" | "swap" => {
            let path = tcx.def_path_str(def_id);
            let (is_atomic, _) = classify_static_cell_path(&path);
            flags.static_cell_load = is_atomic;
        }
        "get" | "get_or_init" | "get_or_try_init" => {
            let path = tcx.def_path_str(def_id);
            let (_, is_once) = classify_static_cell_path(&path);
            flags.static_cell_load = is_once;
        }
        "force" => {
            flags.static_cell_load = matches!(
                receiver_ty().peel_refs().kind(),
                TyKind::Adt(adt, _) if is_lazy_cell_adt(tcx, adt.did())
            );
        }
        "deref" => {
            flags.static_cell_load = matches!(
                receiver_ty().peel_refs().kind(),
                TyKind::Adt(adt, _) if is_lazy_cell_adt(tcx, adt.did())
            );
            flags.unsize_forward = true;
        }
        "new" | "new_v1" => {
            let path = tcx.def_path_str(def_id);
            flags.formatter_ctor = (path.ends_with("::Formatter::new")
                || path.ends_with("::Formatter::new_v1"))
                && crate::rustc_util::is_core_or_std_crate(tcx, def_id);
        }
        "deref_mut" | "as_ref" | "as_mut" | "as_deref" | "as_deref_mut" | "unwrap"
        | "unwrap_unchecked" | "expect" => {
            flags.unsize_forward = true;
        }
        "clone" => {
            flags.unsize_forward = matches!(
                receiver_ty().peel_refs().kind(),
                TyKind::Adt(adt, _) if is_smart_ptr_adt(tcx, *adt)
            );
        }
        _ => {}
    }

    flags
}

fn join_map_slice<K: Eq + std::hash::Hash, T: PartialEq + Copy>(
    map: &mut FxHashMap<K, BoundedSetLattice<T>>,
    key: K,
    items: &[T],
    limit: usize,
) {
    map.entry(key)
        .or_insert_with(|| BoundedSetLattice::Known(Vec::new()))
        .join_known(items, limit);
}

fn join_map_lattice<K: Eq + std::hash::Hash, T: PartialEq + Copy>(
    map: &mut FxHashMap<K, BoundedSetLattice<T>>,
    key: K,
    other: &BoundedSetLattice<T>,
    limit: usize,
) {
    map.entry(key)
        .or_insert_with(|| BoundedSetLattice::Known(Vec::new()))
        .join_lattice(other, limit);
}

fn join_fn_known<'tcx, K: Eq + std::hash::Hash>(
    map: &mut FxHashMap<K, FnPtrLattice<'tcx>>,
    key: K,
    fns: &[Instance<'tcx>],
    max_fns: usize,
) {
    join_map_slice(map, key, fns, max_fns);
}

fn join_fn_lattice<'tcx, K: Eq + std::hash::Hash>(
    map: &mut FxHashMap<K, FnPtrLattice<'tcx>>,
    key: K,
    other: &FnPtrLattice<'tcx>,
    max_fns: usize,
) {
    join_map_lattice(map, key, other, max_fns);
}

fn join_unsize_known<'tcx, K: Eq + std::hash::Hash>(
    map: &mut FxHashMap<K, UnsizeLattice<'tcx>>,
    key: K,
    ty: Ty<'tcx>,
) {
    join_map_slice(map, key, std::slice::from_ref(&ty), MAX_UNSIZE_TARGETS);
}

fn join_unsize_known_slice<'tcx, K: Eq + std::hash::Hash>(
    map: &mut FxHashMap<K, UnsizeLattice<'tcx>>,
    key: K,
    tys: &[Ty<'tcx>],
) {
    join_map_slice(map, key, tys, MAX_UNSIZE_TARGETS);
}

fn join_unsize_lattice<'tcx, K: Eq + std::hash::Hash>(
    map: &mut FxHashMap<K, UnsizeLattice<'tcx>>,
    key: K,
    other: &UnsizeLattice<'tcx>,
) {
    join_map_lattice(map, key, other, MAX_UNSIZE_TARGETS);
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

fn is_dyn_or_formatter_ty<'tcx>(tcx: TyCtxt<'tcx>, ty: Ty<'tcx>) -> bool {
    if is_dyn_value_ty(tcx, ty) {
        return true;
    }
    matches!(
        ty.peel_refs().kind(),
        TyKind::Adt(adt, _) if is_formatter_adt(tcx, adt.did())
    )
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
    let base_ty = instantiate_ty(tcx, instance, typing_env, cur_ty).unwrap_or(cur_ty);
    let field_ty = instantiate_ty(tcx, instance, typing_env, raw_field_ty).unwrap_or(raw_field_ty);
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
