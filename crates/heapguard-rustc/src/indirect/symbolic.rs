//! The symbolic values of a walk under argument placeholders: the function pointers that the
//! caller of a function passes in an argument ([`argument_placeholder`]), and the value that a call
//! of a condition returns ([`SymbolicReturns`]). The walk of a function whose summary other crates
//! read gives each argument that may hold a function pointer such a placeholder; a call through
//! it, or a condition that gets it, is a condition that each caller settles with what it passes.

use super::{CrateIndirectIndex, LocalIndirectFacts, SpecContext, is_const_table_accessor};
use crate::indirect::ParamSpec;
use crate::rustc_util::instantiated_fn_sig;
use heapguard_analysis::{ConditionExpr, ValueExpr};
use rustc_hash::{FxHashMap, FxHashSet};
use rustc_middle::mir::{Mutability, TerminatorKind};
use rustc_middle::ty::{Instance, InstanceKind, Ty, TyCtxt, TyKind, TypingEnv};
use std::cell::RefCell;

/// The first index of the virtual instance of an argument placeholder
/// ([`argument_placeholder`]): the index of an entry of the vtable of a trait, which the compiler
/// gives the virtual instances of its methods, never reaches it.
const ARGUMENT_PLACEHOLDER_BASE: usize = 1 << 29;

/// The first index of the virtual instance of a return placeholder ([`SymbolicReturns`]), past
/// those of the argument placeholders of a function of up to 2^29 parameters.
const RETURN_PLACEHOLDER_BASE: usize = 1 << 30;

/// The most calls of conditions that make a value ([`ConditionExpr::values`]): the item that the
/// `next` of the iterator that `into_iter` makes of an argument returns is made by two. A
/// condition whose return value more calls would make returns none that its caller settles.
const MAX_VALUE_DEPTH: usize = 8;

/// What a placeholder of the walk stands for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SymbolicValue {
    /// The function pointers that the caller passes in parameter `param` (the index of its MIR
    /// local) of the function whose summary the walk makes.
    Argument(usize),
    /// The value that a call of a condition returns: entry `index` of [`SymbolicReturns`].
    Return(usize),
}

/// The value of parameter `param` (the index of its MIR local) of `owner` as an obligation: the
/// placeholder of the function pointers that a caller passes there, which a call through it
/// makes a condition of `owner` ([`ConditionKind::Argument`]): a virtual instance past the
/// indices of any vtable.
///
/// [`ConditionKind::Argument`]: heapguard_analysis::ConditionKind::Argument
fn argument_placeholder(owner: Instance<'_>, param: usize) -> Instance<'_> {
    Instance {
        def: InstanceKind::Virtual(owner.def_id(), ARGUMENT_PLACEHOLDER_BASE + param),
        args: owner.args,
    }
}

/// What the placeholder `inst` stands for; none for a function.
pub(crate) fn symbolic_value(inst: Instance<'_>) -> Option<SymbolicValue> {
    let InstanceKind::Virtual(_, index) = inst.def else {
        return None;
    };
    match index.checked_sub(RETURN_PLACEHOLDER_BASE) {
        Some(entry) => Some(SymbolicValue::Return(entry)),
        None => index
            .checked_sub(ARGUMENT_PLACEHOLDER_BASE)
            .map(SymbolicValue::Argument),
    }
}

/// The calls of conditions whose return values a walk under argument placeholders keeps: the
/// condition with the values of its arguments, and how many calls of conditions made the value.
/// A caller that settles the conditions computes the value from the instance that it settles
/// the condition with ([`ValueExpr::Return`]).
#[derive(Debug, Default)]
pub(crate) struct SymbolicReturns {
    entries: RefCell<Vec<(ConditionExpr, usize)>>,
    indices: RefCell<FxHashMap<ConditionExpr, usize>>,
}

impl SymbolicReturns {
    /// The placeholder of the value that the call of the trait method `method` returns, the
    /// condition `expr` whose values are made by `depth` calls; none past [`MAX_VALUE_DEPTH`].
    pub(crate) fn placeholder<'tcx>(
        &self,
        method: Instance<'tcx>,
        expr: ConditionExpr,
        depth: usize,
    ) -> Option<Instance<'tcx>> {
        if depth > MAX_VALUE_DEPTH {
            return None;
        }
        let known = self.indices.borrow().get(&expr).copied();
        let index = known.unwrap_or_else(|| {
            let mut entries = self.entries.borrow_mut();
            let index = entries.len();
            entries.push((expr.clone(), depth));
            self.indices.borrow_mut().insert(expr, index);
            index
        });
        Some(Instance {
            def: InstanceKind::Virtual(method.def_id(), RETURN_PLACEHOLDER_BASE + index),
            args: method.args,
        })
    }

    /// The value that the placeholder `inst` stands for, with the number of calls of conditions
    /// that made it.
    pub(crate) fn value_expr(&self, inst: Instance<'_>) -> Option<(ValueExpr, usize)> {
        match symbolic_value(inst)? {
            SymbolicValue::Argument(param) => Some((
                ValueExpr::Argument(u32::try_from(param.checked_sub(1)?).ok()?),
                0,
            )),
            SymbolicValue::Return(index) => {
                let (expr, depth) = self.entries.borrow().get(index)?.clone();
                Some((ValueExpr::Return(Box::new(expr)), depth))
            }
        }
    }
}

/// Whether some value of `spec` is a placeholder.
pub(crate) fn has_symbolic_values(spec: &[(usize, ParamSpec<'_>)]) -> bool {
    spec.iter().any(|(_, value)| match value {
        ParamSpec::ConstFns(fns) => fns.iter().any(|&inst| symbolic_value(inst).is_some()),
        ParamSpec::UnsizeConcrete(_) => false,
    })
}

/// The placeholders of the arguments of `owner` (a function under its own declaration) in the
/// walk that makes the summary that other crates read: for an argument that holds a function
/// pointer that its caller chooses ([`opens_fn_ptr`]), and for a value of a type parameter
/// (`iter: I`, `&mut F`), which an instance may make one or a value that holds one, when a call
/// of the body gets it: a marker (`token: T` that only names a type) gives no condition a value.
pub(crate) fn argument_placeholders<'tcx>(
    tcx: TyCtxt<'tcx>,
    owner: Instance<'tcx>,
    typing_env: TypingEnv<'tcx>,
    index: &CrateIndirectIndex<'tcx>,
) -> SpecContext<'tcx> {
    let inputs = instantiated_fn_sig(tcx, owner).inputs();
    let mut opens = FxHashSet::default();
    let mut spec: SpecContext<'tcx> = Vec::new();
    for (arg, &ty) in inputs.iter().enumerate() {
        let param = arg + 1;
        let open = opens_fn_ptr(tcx, typing_env, ty, index);
        if open || matches!(ty.peel_refs().kind(), TyKind::Param(_)) {
            if open {
                opens.insert(param);
            }
            spec.push((
                param,
                ParamSpec::ConstFns(vec![argument_placeholder(owner, param)]),
            ));
        }
    }
    if opens.len() == spec.len() || !tcx.is_mir_available(owner.def_id()) {
        return spec;
    }
    let body = tcx.optimized_mir(owner.def_id());
    let facts = LocalIndirectFacts::compute(body, tcx, owner, typing_env, &spec, index);
    let mut passed = FxHashSet::default();
    for block in body.basic_blocks.iter() {
        let TerminatorKind::Call { args, .. } = &block.terminator.kind else {
            continue;
        };
        for fns in args
            .iter()
            .filter_map(|arg| facts.get_fn_targets(&arg.node.place()?))
        {
            passed.extend(fns.iter().filter_map(|&inst| match symbolic_value(inst) {
                Some(SymbolicValue::Argument(param)) => Some(param),
                _ => None,
            }));
        }
    }
    spec.retain(|(param, _)| passed.contains(param) || opens.contains(param));
    spec
}

/// Whether an argument of type `ty` holds a function pointer that its caller chooses: one by its
/// type alone ([`holds_open_fn_ptr`]), or one in the memory of a shared `'static` reference
/// (`key: &'static LocalKey<T>`), a static or a constant of the caller, whose functions the
/// caller sees, private fields of another crate's type included (the `inner` accessor that
/// `thread_local!` puts in a `LocalKey`).
fn opens_fn_ptr<'tcx>(
    tcx: TyCtxt<'tcx>,
    typing_env: TypingEnv<'tcx>,
    ty: Ty<'tcx>,
    index: &CrateIndirectIndex<'tcx>,
) -> bool {
    match *ty.kind() {
        TyKind::Ref(region, pointee, Mutability::Not) if region.is_static() => {
            holds_open_fn_ptr(tcx, typing_env, pointee, index, true)
        }
        _ => holds_open_fn_ptr(tcx, typing_env, ty, index, false),
    }
}

/// Whether a value of `ty`, or the memory that it points to, holds a function pointer by its type
/// alone that its holder chooses: unlike [`may_hold_fn_ptr`](super::spec::may_hold_fn_ptr), a
/// type parameter, a type that this cannot tell or a `dyn` value does not, nor a field of a local
/// struct that holds only the functions that the crate writes into it
/// ([`CrateIndirectIndex::closes_local_field`]), nor, unless `foreign_private`, a private field
/// of a type of another crate, which only that crate's functions write and read (the vtable of a
/// `Waker`).
fn holds_open_fn_ptr<'tcx>(
    tcx: TyCtxt<'tcx>,
    typing_env: TypingEnv<'tcx>,
    ty: Ty<'tcx>,
    index: &CrateIndirectIndex<'tcx>,
    foreign_private: bool,
) -> bool {
    let mut seen = FxHashSet::default();
    let mut pending = vec![ty];
    while let Some(ty) = pending.pop() {
        if !seen.insert(ty) {
            continue;
        }
        match ty.kind() {
            TyKind::FnPtr(..) => return true,
            TyKind::Ref(_, inner, _)
            | TyKind::RawPtr(inner, _)
            | TyKind::Slice(inner)
            | TyKind::Array(inner, _)
            | TyKind::Pat(inner, _) => pending.push(*inner),
            TyKind::Tuple(tys) => pending.extend(tys.iter()),
            TyKind::Adt(adt, args) => {
                for (field_idx, field) in adt.all_fields().enumerate() {
                    if (adt.is_struct() && index.closes_local_field(adt.did(), field_idx))
                        || (!foreign_private && !adt.did().is_local() && !field.vis.is_public())
                    {
                        continue;
                    }
                    if let Ok(field_ty) =
                        tcx.try_normalize_erasing_regions(typing_env, field.ty(tcx, *args))
                    {
                        pending.push(field_ty);
                    }
                }
            }
            _ => {}
        }
    }
    false
}

/// Whether `callee`, the instance that settles a condition, writes no other function behind its
/// argument `arg` (0-based), of the type `input` in the signature of the trait method (that of a
/// closure has its arguments in a tuple): the value that the caller of the summary computes for an argument
/// that the body borrowed for the condition ([`FactsBuilder::keep_borrows`]) holds then for each
/// use of the borrowed value. A value moves into the callee, a shared borrow of memory without
/// interior mutability cannot be written, and a mutable one is kept as the facts of a body keep
/// it: the receiver of a standard accessor, or an argument whose functions a safe generic callee
/// sees only as values of its type parameters
/// ([`CrateIndirectIndex::keeps_parametric_argument`]).
///
/// [`FactsBuilder::keep_borrows`]: super::local::FactsBuilder::keep_borrows
pub(crate) fn keeps_condition_argument<'tcx>(
    tcx: TyCtxt<'tcx>,
    crate_index: &CrateIndirectIndex<'tcx>,
    (callee, env): (Instance<'tcx>, TypingEnv<'tcx>),
    input: Ty<'tcx>,
    arg: usize,
) -> bool {
    match *input.kind() {
        TyKind::Ref(_, pointee, Mutability::Not) | TyKind::RawPtr(pointee, Mutability::Not)
            if pointee.is_freeze(tcx, env) =>
        {
            true
        }
        TyKind::Ref(..) | TyKind::RawPtr(..) => {
            (arg == 0 && is_const_table_accessor(tcx, callee))
                || crate_index.keeps_parametric_argument(tcx, env, callee, arg)
        }
        _ => true,
    }
}
