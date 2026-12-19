//! The conditions of generic functions: the calls through their type parameters that only an
//! instance resolves, a trait method of a type that a type parameter decides
//! (`<T as Clone>::clone`) or the drop of such a type (`drop(T)`). The verdict of a generic
//! function is its known effects under its conditions; an instance settles each condition with
//! its type arguments.
//!
//! A condition holds its type arguments as a [`ConditionExpr`], compiler-independent, so that the
//! summary of a generic function in one crate carries its conditions to a caller in another
//! crate, which instantiates them with the arguments of its instance.

use crate::identity::{InstanceId, ItemId};
use crate::names::NameId;
use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};

/// The index of a condition in the [`ConditionStore`] of a crate analysis.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ConditionId(pub u32);

/// What a condition obliges an instance to resolve.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConditionKind {
    /// The implementation of the trait method (the item of the trait's method) for the types of
    /// the instance: `<T as Clone>::clone`.
    TraitMethod(ItemId),
    /// The destructors of a type: `drop(T)`.
    Drop,
    /// The calls through the function pointers that argument `i` of the function holds, in
    /// itself or in the memory that it reaches (`f(x)`, `(rule.check)(x)`): each call settles
    /// it with the functions of the value that it passes.
    Argument(u32),
}

/// A condition of a crate analysis.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Condition {
    /// The identity of the condition during the run: the id of the instance of the trait method
    /// with the arguments of the call, or of the drop glue of the dropped type.
    pub id: InstanceId,
    /// What the condition obliges an instance to resolve.
    pub kind: ConditionKind,
    /// The text of the condition: `<T as std::clone::Clone>::clone`, `drop(T)`.
    pub name: NameId,
    /// The canonical path of the trait method (`std::clone::Clone::clone`); none for a drop.
    pub trait_method: Option<NameId>,
    /// The type that the condition is on: the self type of the trait method, or the dropped type
    /// (`T`, `<I as std::iter::IntoIterator>::IntoIter`).
    pub on: NameId,
    /// The condition over the generic parameters in scope, which a summary carries to the
    /// callers in other crates; none when a type of it is outside [`TyExpr`].
    pub expr: Option<ConditionExpr>,
}

/// The conditions of a crate analysis, each once by its [`Condition::id`].
#[derive(Debug, Clone, Default)]
pub struct ConditionStore {
    /// The conditions, by their index.
    conditions: Vec<Condition>,
    /// The index of each condition, by its identity.
    ids: FxHashMap<InstanceId, ConditionId>,
}

impl ConditionStore {
    /// The condition of identity `id`, made by `make` when the store does not hold it yet.
    ///
    /// # Panics
    ///
    /// When the store holds `u32::MAX` conditions.
    pub fn intern(&mut self, id: InstanceId, make: impl FnOnce() -> Condition) -> ConditionId {
        if let Some(&existing) = self.ids.get(&id) {
            return existing;
        }
        let index = ConditionId(
            u32::try_from(self.conditions.len()).expect("ConditionStore index exceeds u32::MAX"),
        );
        let condition = make();
        debug_assert_eq!(
            condition.id, id,
            "a condition is interned by its own identity"
        );
        self.conditions.push(condition);
        self.ids.insert(id, index);
        index
    }

    /// The condition of identity `id`, when the store holds it.
    #[must_use]
    pub fn id_of(&self, id: InstanceId) -> Option<ConditionId> {
        self.ids.get(&id).copied()
    }

    /// The condition `id`.
    #[must_use]
    pub fn get(&self, id: ConditionId) -> &Condition {
        &self.conditions[id.0 as usize]
    }

    /// Every condition, in the order of their ids.
    #[must_use]
    pub fn all(&self) -> &[Condition] {
        &self.conditions
    }
}

/// A condition as a summary carries it to another crate: its kind and its generic arguments (the
/// self type first for a trait method, the dropped type for a drop), over the generic parameters
/// of the function whose summary holds it: [`TyExpr::Param`] `i` is argument `i` of the identity
/// arguments of that function.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ConditionExpr {
    /// What the condition obliges an instance to resolve.
    pub kind: ConditionKind,
    /// The generic arguments.
    pub args: Vec<ArgExpr>,
    /// The function pointers that the call passes in its arguments, when they are values that the
    /// caller of the function settles: those of an argument of the function, or of the value that
    /// a call of another condition returns (`<I as Iterator>::next` of the iterator that
    /// `<I as IntoIterator>::into_iter` makes of argument 1).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub values: Vec<ArgValue>,
}

impl ConditionExpr {
    /// The arguments of the function whose values the condition reads: the one of an
    /// [`ConditionKind::Argument`] condition and those of its [`ConditionExpr::values`].
    pub fn argument_indices(&self) -> impl Iterator<Item = u32> + '_ {
        let own = match self.kind {
            ConditionKind::Argument(index) => Some(index),
            ConditionKind::TraitMethod(_) | ConditionKind::Drop => None,
        };
        own.into_iter().chain(self.values.iter().flat_map(|value| {
            let nested: Box<dyn Iterator<Item = u32> + '_> = match &value.value {
                ValueExpr::Argument(index) => Box::new(std::iter::once(*index)),
                ValueExpr::Return(expr) => Box::new(expr.argument_indices()),
            };
            nested
        }))
    }
}

/// The function pointers that a call of a condition passes in its argument `param` (the index of
/// its MIR local in the callee).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ArgValue {
    /// The argument of the call, by the index of its MIR local in the callee.
    pub param: u32,
    /// The value.
    pub value: ValueExpr,
}

/// A value that the caller of a function settles: the function pointers that it holds.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ValueExpr {
    /// Argument `i` of the function, as the caller passes it.
    Argument(u32),
    /// The value that a call of the condition returns, with the values of its own arguments.
    Return(Box<ConditionExpr>),
}

/// A generic argument of a [`ConditionExpr`].
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArgExpr {
    /// A lifetime, which an instance erases.
    Lifetime,
    /// A type.
    Type(TyExpr),
    /// A constant.
    Const(ConstExpr),
}

/// A type of a [`ConditionExpr`]: the types that a summary can carry to another crate.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TyExpr {
    /// The generic parameter of this index.
    Param(u32),
    /// `bool`.
    Bool,
    /// `char`.
    Char,
    /// A signed integer.
    Int(IntWidth),
    /// An unsigned integer.
    Uint(UintWidth),
    /// A floating-point number.
    Float(FloatWidth),
    /// `str`.
    Str,
    /// `!`.
    Never,
    /// A struct, enum or union with its generic arguments.
    Adt(ItemId, Vec<ArgExpr>),
    /// A foreign type (`extern { type T; }`).
    Foreign(ItemId),
    /// A reference.
    Ref {
        /// `&mut`.
        mutable: bool,
        /// The referenced type.
        to: Box<Self>,
    },
    /// A raw pointer.
    RawPtr {
        /// `*mut`.
        mutable: bool,
        /// The pointee.
        to: Box<Self>,
    },
    /// A slice.
    Slice(Box<Self>),
    /// An array with its length.
    Array(Box<Self>, ConstExpr),
    /// A tuple.
    Tuple(Vec<Self>),
    /// An associated type of a trait (`<Self as Trait>::Assoc`): the item of the associated type
    /// and its generic arguments, the self type first.
    Projection(ItemId, Vec<ArgExpr>),
    /// An opaque type (`impl Trait` in return position) with its generic arguments, which an
    /// instance of concrete types reveals.
    Opaque(ItemId, Vec<ArgExpr>),
    /// The type of a function item with its generic arguments.
    FnDef(ItemId, Vec<ArgExpr>),
    /// A closure by its definition and the arguments of its parent, which determine its
    /// signature and captures.
    Closure(ItemId, Vec<ArgExpr>),
    /// A coroutine closure (`async ||`) by its definition and the arguments of its parent.
    CoroutineClosure(ItemId, Vec<ArgExpr>),
    /// A coroutine by its definition and the arguments of its parent.
    Coroutine(ItemId, Vec<ArgExpr>),
    /// A function pointer without late-bound lifetimes.
    FnPtr {
        /// The parameter types.
        inputs: Vec<Self>,
        /// The return type.
        output: Box<Self>,
        /// The function is safe to call.
        safe: bool,
        /// The ABI, as Rust spells it (`Rust`, `C`).
        abi: String,
    },
}

/// The width of a signed integer type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IntWidth {
    /// `isize`.
    Isize,
    /// `i8`.
    I8,
    /// `i16`.
    I16,
    /// `i32`.
    I32,
    /// `i64`.
    I64,
    /// `i128`.
    I128,
}

/// The width of an unsigned integer type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UintWidth {
    /// `usize`.
    Usize,
    /// `u8`.
    U8,
    /// `u16`.
    U16,
    /// `u32`.
    U32,
    /// `u64`.
    U64,
    /// `u128`.
    U128,
}

/// The width of a floating-point type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FloatWidth {
    /// `f16`.
    F16,
    /// `f32`.
    F32,
    /// `f64`.
    F64,
    /// `f128`.
    F128,
}

/// A constant of a [`ConditionExpr`].
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConstExpr {
    /// The const generic parameter of this index.
    Param(u32),
    /// A value of a scalar type: its bits.
    Value {
        /// The bits of the value.
        bits: u128,
        /// The type of the value.
        ty: Box<TyExpr>,
    },
}
