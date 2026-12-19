//! The conditions of polymorphic bodies as summaries carry them to other crates
//! ([`ConditionExpr`]): the expression of a condition over the generic parameters of the
//! summarized function, built from its compiler types with a bound on its size
//! ([`condition_expr`]), and the compiler types that an instance of another crate's function
//! makes of it ([`instantiate_condition`]).

use super::CrateNames;
use super::ids::item_id;
use heapguard_analysis::{
    ArgExpr, ConditionExpr, ConditionKind, ConstExpr, FloatWidth, IntWidth, ItemId, TyExpr,
    UintWidth,
};
use rustc_abi::ExternAbi;
use rustc_hashes::Hash64;
use rustc_hir::Safety;
use rustc_hir::def::{CtorKind, DefKind};
use rustc_hir::def_id::DefId;
use rustc_middle::ty::{
    self, AliasTyKind, FloatTy, GenericArg, GenericArgKind, GenericArgs, IntTy, IsRigid, ScalarInt,
    Ty, TyCtxt, TyKind, TypingEnv, UintTy, ValTree,
};
use rustc_span::def_id::DefPathHash;
use std::str::FromStr;

/// The most type nodes of the expression of one condition (a closure counts by the arguments of
/// its parent, as [`TyExpr::Closure`] holds them). A call whose condition has more is a
/// `condition limit reached` unknown instead: such types are the nested closures of tuple
/// combinators (`itertools`' `TupleNCombination::fold`, up to 949,640 characters of text), whose
/// conditions would grow the graph, the reports and the summaries without bound. The conditions
/// of the 411 crates of a large workspace have a median of 2 nodes, and 56 of 53,766 have 65-256.
pub(crate) const MAX_CONDITION_TYPE_NODES: usize = 256;

/// Why a condition has no [`ConditionExpr`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NoExpr {
    /// A type of it is outside [`TyExpr`]: a `dyn` type, a function pointer with late-bound
    /// lifetimes, an inherent or free alias, a constant that is not a value. It stays a
    /// condition, which an instance in another crate cannot instantiate.
    Outside,
    /// Its types have more than [`MAX_CONDITION_TYPE_NODES`] nodes: it is no condition.
    TooLarge,
}

/// The expression of the condition of `kind` with the generic arguments `args` (the arguments of
/// the trait method, the self type first, or the dropped type), over the generic parameters in
/// scope: [`TyExpr::Param`] `i` is the parameter of index `i`, argument `i` of the identity
/// arguments of the function whose walk made the condition.
pub(crate) fn condition_expr<'tcx>(
    tcx: TyCtxt<'tcx>,
    kind: ConditionKind,
    args: impl IntoIterator<Item = GenericArg<'tcx>>,
) -> Result<ConditionExpr, NoExpr> {
    let mut builder = ExprBuilder { tcx, nodes: 0 };
    Ok(ConditionExpr {
        kind,
        args: builder.args(args)?,
        values: Vec::new(),
    })
}

/// The builder of an expression, which counts its type nodes.
struct ExprBuilder<'tcx> {
    tcx: TyCtxt<'tcx>,
    /// The type nodes so far.
    nodes: usize,
}

impl<'tcx> ExprBuilder<'tcx> {
    /// The expressions of `args`.
    fn args(
        &mut self,
        args: impl IntoIterator<Item = GenericArg<'tcx>>,
    ) -> Result<Vec<ArgExpr>, NoExpr> {
        args.into_iter().map(|arg| self.arg(arg)).collect()
    }

    /// The expression of `arg`.
    fn arg(&mut self, arg: GenericArg<'tcx>) -> Result<ArgExpr, NoExpr> {
        Ok(match arg.kind() {
            GenericArgKind::Lifetime(_) => ArgExpr::Lifetime,
            GenericArgKind::Type(ty) => ArgExpr::Type(self.ty(ty)?),
            GenericArgKind::Const(ct) => ArgExpr::Const(self.konst(ct)?),
        })
    }

    /// The expressions of `tys`.
    fn tys(&mut self, tys: impl IntoIterator<Item = Ty<'tcx>>) -> Result<Vec<TyExpr>, NoExpr> {
        tys.into_iter().map(|ty| self.ty(ty)).collect()
    }

    /// The expression of `ty`.
    fn ty(&mut self, ty: Ty<'tcx>) -> Result<TyExpr, NoExpr> {
        self.nodes += 1;
        if self.nodes > MAX_CONDITION_TYPE_NODES {
            return Err(NoExpr::TooLarge);
        }
        let tcx = self.tcx;
        Ok(match *ty.kind() {
            TyKind::Param(param) => TyExpr::Param(param.index),
            TyKind::Bool => TyExpr::Bool,
            TyKind::Char => TyExpr::Char,
            TyKind::Str => TyExpr::Str,
            TyKind::Never => TyExpr::Never,
            TyKind::Int(int) => TyExpr::Int(int_width(int)),
            TyKind::Uint(uint) => TyExpr::Uint(uint_width(uint)),
            TyKind::Float(float) => TyExpr::Float(float_width(float)),
            TyKind::Adt(adt, args) => TyExpr::Adt(item_id(tcx, adt.did()), self.args(args)?),
            TyKind::Foreign(def_id) => TyExpr::Foreign(item_id(tcx, def_id)),
            TyKind::Ref(_, to, mutability) => TyExpr::Ref {
                mutable: mutability.is_mut(),
                to: Box::new(self.ty(to)?),
            },
            TyKind::RawPtr(to, mutability) => TyExpr::RawPtr {
                mutable: mutability.is_mut(),
                to: Box::new(self.ty(to)?),
            },
            TyKind::Slice(elem) => TyExpr::Slice(Box::new(self.ty(elem)?)),
            TyKind::Array(elem, len) => TyExpr::Array(Box::new(self.ty(elem)?), self.konst(len)?),
            TyKind::Tuple(elems) => TyExpr::Tuple(self.tys(elems)?),
            TyKind::Alias(_, alias) => match alias.kind {
                AliasTyKind::Projection { def_id } => {
                    TyExpr::Projection(item_id(tcx, def_id), self.args(alias.args)?)
                }
                AliasTyKind::Opaque { def_id } => {
                    TyExpr::Opaque(item_id(tcx, def_id), self.args(alias.args)?)
                }
                AliasTyKind::Inherent { .. } | AliasTyKind::Free { .. } => {
                    return Err(NoExpr::Outside);
                }
            },
            TyKind::FnDef(def_id, args) => {
                TyExpr::FnDef(item_id(tcx, def_id), self.args(args.skip_binder())?)
            }
            TyKind::Closure(def_id, args) => TyExpr::Closure(
                item_id(tcx, def_id),
                self.args(args.as_closure().parent_args().iter().copied())?,
            ),
            TyKind::CoroutineClosure(def_id, args) => TyExpr::CoroutineClosure(
                item_id(tcx, def_id),
                self.args(args.as_coroutine_closure().parent_args().iter().copied())?,
            ),
            TyKind::Coroutine(def_id, args) => TyExpr::Coroutine(
                item_id(tcx, def_id),
                self.args(args.as_coroutine().parent_args().iter().copied())?,
            ),
            TyKind::FnPtr(sig_tys, header)
                if sig_tys.bound_vars().is_empty()
                    && !header.c_variadic()
                    && header.splatted().is_none() =>
            {
                let sig_tys = sig_tys.skip_binder();
                TyExpr::FnPtr {
                    inputs: self.tys(sig_tys.inputs().iter().copied())?,
                    output: Box::new(self.ty(sig_tys.output())?),
                    safe: header.safety().is_safe(),
                    abi: header.abi().name().to_owned(),
                }
            }
            TyKind::FnPtr(..)
            | TyKind::Dynamic(..)
            | TyKind::Pat(..)
            | TyKind::View(..)
            | TyKind::UnsafeBinder(_)
            | TyKind::CoroutineWitness(..)
            | TyKind::Bound(..)
            | TyKind::Placeholder(_)
            | TyKind::Infer(_)
            | TyKind::Error(_) => return Err(NoExpr::Outside),
        })
    }

    /// The expression of `ct`: a const parameter or a scalar value.
    fn konst(&mut self, ct: ty::Const<'tcx>) -> Result<ConstExpr, NoExpr> {
        match ct.kind() {
            ty::ConstKind::Param(param) => Ok(ConstExpr::Param(param.index)),
            ty::ConstKind::Value(value) => {
                let bits = value
                    .try_to_bits(self.tcx, TypingEnv::fully_monomorphized())
                    .ok_or(NoExpr::Outside)?;
                Ok(ConstExpr::Value {
                    bits,
                    ty: Box::new(self.ty(value.ty)?),
                })
            }
            _ => Err(NoExpr::Outside),
        }
    }
}

/// The width of a signed integer type.
const fn int_width(int: IntTy) -> IntWidth {
    match int {
        IntTy::Isize => IntWidth::Isize,
        IntTy::I8 => IntWidth::I8,
        IntTy::I16 => IntWidth::I16,
        IntTy::I32 => IntWidth::I32,
        IntTy::I64 => IntWidth::I64,
        IntTy::I128 => IntWidth::I128,
    }
}

/// The width of an unsigned integer type.
const fn uint_width(uint: UintTy) -> UintWidth {
    match uint {
        UintTy::Usize => UintWidth::Usize,
        UintTy::U8 => UintWidth::U8,
        UintTy::U16 => UintWidth::U16,
        UintTy::U32 => UintWidth::U32,
        UintTy::U64 => UintWidth::U64,
        UintTy::U128 => UintWidth::U128,
    }
}

/// The width of a floating-point type.
const fn float_width(float: FloatTy) -> FloatWidth {
    match float {
        FloatTy::F16 => FloatWidth::F16,
        FloatTy::F32 => FloatWidth::F32,
        FloatTy::F64 => FloatWidth::F64,
        FloatTy::F128 => FloatWidth::F128,
    }
}

/// A condition of another crate's summary instantiated with the arguments of an instance.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Instantiated<'tcx> {
    /// The call of the trait method with these arguments.
    TraitMethod(DefId, GenericArgs<'tcx>),
    /// The drop of a value of this type.
    Drop(Ty<'tcx>),
}

/// The condition `expr` of the summary of a function of another crate, with its parameters
/// replaced by `args`, the arguments of an instance of that function (regions erased). `None`
/// when it does not make a type: an item of a crate that this crate does not load, of another
/// kind or with other generic parameters than the summary saw (a summary of another version), or
/// a parameter out of `args`.
pub(crate) fn instantiate_condition<'tcx>(
    tcx: TyCtxt<'tcx>,
    crates: &CrateNames,
    expr: &ConditionExpr,
    args: GenericArgs<'tcx>,
) -> Option<Instantiated<'tcx>> {
    let builder = TyBuilder { tcx, crates, args };
    match expr.kind {
        ConditionKind::TraitMethod(method) => {
            let def_id = builder.def_id(method, |kind| kind == DefKind::AssocFn)?;
            let args = builder.args_of(def_id, &expr.args)?;
            Some(Instantiated::TraitMethod(def_id, args))
        }
        ConditionKind::Drop => match expr.args.as_slice() {
            [ArgExpr::Type(ty)] => Some(Instantiated::Drop(builder.ty(ty)?)),
            _ => None,
        },
        // The values of the call settle it, not the arguments of the instance.
        ConditionKind::Argument(_) => None,
    }
}

/// The builder of the compiler types of an expression, with the arguments of its parameters.
struct TyBuilder<'a, 'tcx> {
    tcx: TyCtxt<'tcx>,
    crates: &'a CrateNames,
    /// The argument of each parameter, by its index.
    args: GenericArgs<'tcx>,
}

impl<'tcx> TyBuilder<'_, 'tcx> {
    /// The item `item` when its crate is loaded and its kind passes `kind`. Only a loaded crate:
    /// the compiler aborts on the path hash of another.
    fn def_id(&self, item: ItemId, kind: impl FnOnce(DefKind) -> bool) -> Option<DefId> {
        let krate = self.crates.by_stable_id(item.crate_id())?;
        let hash = DefPathHash::new(self.tcx.stable_crate_id(krate), Hash64::new(item.0[1]));
        let def_id = self.tcx.def_path_hash_to_def_id(hash)?;
        kind(self.tcx.def_kind(def_id)).then_some(def_id)
    }

    /// The arguments of `def_id` from `args`, when they are as many as its generic parameters.
    fn args_of(&self, def_id: DefId, args: &[ArgExpr]) -> Option<GenericArgs<'tcx>> {
        (self.tcx.generics_of(def_id).count() == args.len()).then_some(())?;
        self.args(args)
    }

    /// The arguments of `args`.
    fn args(&self, args: &[ArgExpr]) -> Option<GenericArgs<'tcx>> {
        let mut out = Vec::with_capacity(args.len());
        for arg in args {
            out.push(self.arg(arg)?);
        }
        Some(self.tcx.mk_args(&out))
    }

    /// The argument of `arg`.
    fn arg(&self, arg: &ArgExpr) -> Option<GenericArg<'tcx>> {
        Some(match arg {
            ArgExpr::Lifetime => self.tcx.lifetimes.re_erased.into(),
            ArgExpr::Type(ty) => self.ty(ty)?.into(),
            ArgExpr::Const(ct) => self.konst(ct)?.into(),
        })
    }

    /// The type of `ty`.
    fn ty(&self, ty: &TyExpr) -> Option<Ty<'tcx>> {
        let tcx = self.tcx;
        Some(match ty {
            &TyExpr::Param(index) => self.args.get(index as usize)?.as_type()?,
            TyExpr::Bool => tcx.types.bool,
            TyExpr::Char => tcx.types.char,
            TyExpr::Str => tcx.types.str_,
            TyExpr::Never => tcx.types.never,
            &TyExpr::Int(width) => Ty::new_int(tcx, int_ty(width)),
            &TyExpr::Uint(width) => Ty::new_uint(tcx, uint_ty(width)),
            &TyExpr::Float(width) => Ty::new_float(tcx, float_ty(width)),
            TyExpr::Adt(item, args) => {
                let def_id = self.def_id(*item, |kind| {
                    matches!(kind, DefKind::Struct | DefKind::Enum | DefKind::Union)
                })?;
                Ty::new_adt(tcx, tcx.adt_def(def_id), self.args_of(def_id, args)?)
            }
            &TyExpr::Foreign(item) => {
                Ty::new_foreign(tcx, self.def_id(item, |kind| kind == DefKind::ForeignTy)?)
            }
            TyExpr::Ref { mutable, to } => Ty::new_ref(
                tcx,
                tcx.lifetimes.re_erased,
                self.ty(to)?,
                mutability(*mutable),
            ),
            TyExpr::RawPtr { mutable, to } => Ty::new_ptr(tcx, self.ty(to)?, mutability(*mutable)),
            TyExpr::Slice(elem) => Ty::new_slice(tcx, self.ty(elem)?),
            TyExpr::Array(elem, len) => {
                Ty::new_array_with_const_len(tcx, self.ty(elem)?, self.konst(len)?)
            }
            TyExpr::Tuple(elems) => {
                let elems: Option<Vec<Ty<'tcx>>> = elems.iter().map(|elem| self.ty(elem)).collect();
                Ty::new_tup(tcx, &elems?)
            }
            TyExpr::Projection(item, args) => {
                let def_id = self.def_id(*item, |kind| kind == DefKind::AssocTy)?;
                Ty::new_projection_from_args(tcx, IsRigid::No, def_id, self.args_of(def_id, args)?)
            }
            TyExpr::Opaque(item, args) => {
                let def_id = self.def_id(*item, |kind| kind == DefKind::OpaqueTy)?;
                Ty::new_opaque(tcx, IsRigid::No, def_id, self.args_of(def_id, args)?)
            }
            TyExpr::FnDef(item, args) => {
                let def_id = self.def_id(*item, |kind| {
                    matches!(
                        kind,
                        DefKind::Fn | DefKind::AssocFn | DefKind::Ctor(_, CtorKind::Fn)
                    )
                })?;
                Ty::new_fn_def(tcx, def_id, ty::Binder::dummy(self.args_of(def_id, args)?))
            }
            TyExpr::Closure(item, parent_args)
            | TyExpr::CoroutineClosure(item, parent_args)
            | TyExpr::Coroutine(item, parent_args) => {
                let def_id = self.def_id(*item, |kind| kind == DefKind::Closure)?;
                // The type of a closure-like is generic over the parameters of the item whose
                // body defines it, which its parent arguments give.
                let root = tcx.typeck_root_def_id(def_id);
                (tcx.generics_of(root).count() == parent_args.len()).then_some(())?;
                let parent_args = self.args(parent_args)?;
                tcx.type_of(def_id)
                    .instantiate(tcx, parent_args)
                    .skip_normalization()
            }
            TyExpr::FnPtr {
                inputs,
                output,
                safe,
                abi,
            } => {
                let inputs: Option<Vec<Ty<'tcx>>> =
                    inputs.iter().map(|input| self.ty(input)).collect();
                let kind = ty::FnSigKind::default()
                    .set_abi(ExternAbi::from_str(abi).ok()?)
                    .set_safety(if *safe { Safety::Safe } else { Safety::Unsafe });
                let sig = tcx.mk_fn_sig(inputs?, self.ty(output)?, kind);
                Ty::new_fn_ptr(tcx, ty::Binder::dummy(sig))
            }
        })
    }

    /// The constant of `ct`.
    fn konst(&self, ct: &ConstExpr) -> Option<ty::Const<'tcx>> {
        match ct {
            &ConstExpr::Param(index) => self.args.get(index as usize)?.as_const(),
            ConstExpr::Value { bits, ty } => {
                let tcx = self.tcx;
                let ty = self.ty(ty)?;
                let size = tcx
                    .layout_of(TypingEnv::fully_monomorphized().as_query_input(ty))
                    .ok()?
                    .size;
                let scalar = ScalarInt::try_from_uint(*bits, size)?;
                Some(ty::Const::new_value(
                    tcx,
                    ValTree::from_scalar_int(tcx, scalar),
                    ty,
                ))
            }
        }
    }
}

/// The mutability of `&mut` when `mutable`, else of `&`.
const fn mutability(mutable: bool) -> ty::Mutability {
    if mutable {
        ty::Mutability::Mut
    } else {
        ty::Mutability::Not
    }
}

/// The signed integer type of `width`.
const fn int_ty(width: IntWidth) -> IntTy {
    match width {
        IntWidth::Isize => IntTy::Isize,
        IntWidth::I8 => IntTy::I8,
        IntWidth::I16 => IntTy::I16,
        IntWidth::I32 => IntTy::I32,
        IntWidth::I64 => IntTy::I64,
        IntWidth::I128 => IntTy::I128,
    }
}

/// The unsigned integer type of `width`.
const fn uint_ty(width: UintWidth) -> UintTy {
    match width {
        UintWidth::Usize => UintTy::Usize,
        UintWidth::U8 => UintTy::U8,
        UintWidth::U16 => UintTy::U16,
        UintWidth::U32 => UintTy::U32,
        UintWidth::U64 => UintTy::U64,
        UintWidth::U128 => UintTy::U128,
    }
}

/// The floating-point type of `width`.
const fn float_ty(width: FloatWidth) -> FloatTy {
    match width {
        FloatWidth::F16 => FloatTy::F16,
        FloatWidth::F32 => FloatTy::F32,
        FloatWidth::F64 => FloatTy::F64,
        FloatWidth::F128 => FloatTy::F128,
    }
}
