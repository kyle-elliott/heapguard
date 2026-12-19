//! The models as data. A [`ModelSpec`] names the items that it describes ([`ModelTarget`], by
//! path), what the walk takes for a call of one of them ([`Model`]) and the targets where it holds
//! ([`Platform`]). The compiler side resolves the paths to items once per crate analysis and
//! matches a callee by its item; `cargo heapguard doctor` reports a spec that resolves to nothing.
//!
//! Each family of specs is a `const` slice in a file of its own; [`model_specs`] chains them.

mod core_panics;
mod core_rules;
mod effects;
mod pure;
mod stdlib;
mod terminals;

use crate::effects::{ExtendedEffects, HeapEffects};
use crate::stdlib::SemanticModel;
use crate::terminals::AllocatorTerminalKind;

/// A model and the items that it describes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModelSpec {
    /// The items that the model describes.
    pub target: ModelTarget,
    /// What the walk takes for a call of one of them.
    pub model: Model,
    /// The targets where the items exist and the model holds.
    pub platform: Platform,
    /// The items exist in some versions or on some targets of their crate only (a function of an
    /// older `hashbrown`, a POSIX function of `libc`): the self-check of `doctor` leaves the spec
    /// out when its path resolves to nothing in the crate that the toolchain loads.
    pub optional: bool,
}

/// The items of a model, by path. An [`Item`](ModelTarget::Item), an
/// [`ImplMethod`](ModelTarget::ImplMethod) or an [`InherentMethod`](ModelTarget::InherentMethod)
/// names its items by their canonical path (`std::` for the public items of `core` and `alloc`),
/// which resolves through re-exports, or by their definition path. A
/// [`Module`](ModelTarget::Module), [`Named`](ModelTarget::Named) or
/// [`Crate`](ModelTarget::Crate) scope matches by definition ancestry, so it names the module that
/// defines the items (`core::mem`, `core::sync::atomic`), not a facade module of `std` that
/// re-exports them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelTarget {
    /// One item: a function, an inherent method (`std::vec::Vec::push`), a trait's own method
    /// (`std::io::Write::write_fmt`: the provided body, and a call that no instance resolves), a
    /// foreign function, or a private item by its definition path (`std::sys::fs::hard_link`,
    /// `std::sys::net::connection::socket::TcpStream::connect::inner`).
    Item(&'static str),
    /// An inherent method of the types that `self_ty` matches: a type without a path (`str`,
    /// `[T]`) or the methods that another crate adds to a type (`core::wtf8::Wtf8` in `alloc`).
    InherentMethod {
        /// The self type of the impl.
        self_ty: TyPattern,
        /// The name of the method.
        method: &'static str,
    },
    /// The method `method` of each impl of `trait_` whose self type matches `self_ty` and whose
    /// trait arguments match `trait_args` (empty = any), and the provided method of the trait
    /// called on such a self type.
    ImplMethod {
        /// The path of the trait.
        trait_: &'static str,
        /// The name of the method.
        method: &'static str,
        /// The self type of the impl.
        self_ty: TyPattern,
        /// The arguments of the trait after the self type, each matched in order; empty for any.
        trait_args: &'static [TyPattern],
    },
    /// Every function defined in the module or below, except the items at the paths of
    /// `except` and the methods of the trait impls that `trait_impls` leaves out.
    Module {
        /// The path of the module.
        path: &'static str,
        /// The items of the module that the spec leaves out.
        except: &'static [&'static str],
        /// The trait impls of the module whose methods the spec covers.
        trait_impls: TraitImpls,
    },
    /// Every inherent method whose self type matches `self_ty`, and the methods of the trait
    /// impls for it that `trait_impls` covers.
    TypeMethods {
        /// The self type of the impls.
        self_ty: TyPattern,
        /// The trait impls whose methods the spec covers.
        trait_impls: TraitImpls,
    },
    /// Every function defined in `scope` (a module, a crate or a function, for the items that a
    /// body defines) or below whose name matches.
    Named {
        /// The path of the module, crate or function.
        scope: &'static str,
        /// The names that the spec matches.
        name: NamePattern,
    },
    /// A foreign function of a crate by its name (`alloc`, `libc`). The functions of C libraries
    /// that match by their symbol are data ([`c_library_function`](crate::c_library_function)).
    Foreign {
        /// The name of the crate that declares the function.
        krate: &'static str,
        /// The name of the function.
        name: &'static str,
    },
    /// A function with this link symbol (`#[no_mangle]`, `#[export_name]`, a foreign function's
    /// `#[link_name]` or name), in any crate.
    LinkSymbol(&'static str),
    /// Every function of the crates of this name (`parking_lot`, `proc_macro`).
    Crate(&'static str),
}

/// A pattern of types in a [`ModelTarget`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TyPattern {
    /// Any type: a blanket impl (`impl<T: Display> ToString for T`).
    Any,
    /// The ADT of this path, any arguments.
    Adt(&'static str),
    /// The ADT of this path whose first type argument matches (`Box<dyn Error>`:
    /// `AdtOf("std::boxed::Box", &Dyn("std::error::Error"))`).
    AdtOf(&'static str, &'static TyPattern),
    /// A shared reference `&T`.
    Ref(&'static TyPattern),
    /// A trait object whose principal trait is the trait of this path, any auto traits.
    Dyn(&'static str),
    /// `str`.
    Str,
    /// A slice `[T]`.
    Slice(&'static TyPattern),
    /// An array `[T; N]`, any length.
    Array(&'static TyPattern),
    /// A primitive by name (`u8`).
    Prim(&'static str),
    /// A type parameter of the impl: the impls generic over the type, not those for one type
    /// (`impl<T: Clone, A> Clone for Box<T, A>`, not `impl<A> Clone for Box<OsStr, A>`).
    Param,
}

/// The trait impls whose methods a [`ModelTarget::Module`] or [`ModelTarget::TypeMethods`]
/// covers besides the functions and inherent methods.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TraitImpls {
    /// None. A leaf module of `core` leaves them out: a `Debug`, `Hash` or `PartialEq` impl of a
    /// generic type calls the impl of its type argument, and a formatting impl writes into the
    /// writer of its formatter.
    Excluded,
    /// Every one.
    All,
    /// The impls of the traits at these paths, for any self type (`File` and `&File`). The I/O
    /// of `std::fs` is in its `Read`, `Write` and `Seek` impls, not in its `Clone` or `Debug`.
    Only(&'static [&'static str]),
}

/// A pattern of function names in a [`ModelTarget::Named`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NamePattern {
    /// This name.
    Exact(&'static str),
    /// Every name that starts with this prefix.
    Prefix(&'static str),
    /// Every name that does not start with this prefix.
    NotPrefix(&'static str),
}

/// What the walk takes for a call of the items of a spec.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Model {
    /// A Layer 1 allocator entry point; `name` is its witness frame.
    Terminal {
        /// The kind of entry point.
        kind: AllocatorTerminalKind,
        /// The name that witnesses show for it.
        name: &'static str,
        /// Its heap effect.
        effect: HeapEffects,
    },
    /// A Layer 2 model, evaluated under the facts of the call.
    Semantic(SemanticModel),
    /// Never uses the heap under the condition.
    Pure(PureCondition),
    /// A narrower rule that keeps a broader `Pure` off: the walk reads the body.
    BodyDecides,
    /// A cold panic or abort helper: allocation-free, and the `PANIC` extended effect.
    Panic,
    /// Auxiliary effects of the call (unions with every other matching `Extended`).
    Extended(ExtendedEffects),
    /// The call needs no edge: it returns a compile-time constant (`Any::type_id`).
    Omitted,
}

/// When a [`Model::Pure`] function never uses the heap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PureCondition {
    /// Always.
    Always,
    /// When every type argument is a primitive or a pure `core` type: `core` cannot depend on
    /// `alloc` or `std`, so only a type argument can bring an allocating implementation.
    CoreTypeArgs,
    /// When the first type argument needs no drop (`EagerStorage<T>` registers no destructor).
    FirstArgNoDrop,
    /// On Linux with a C library other than musl (`DirEntry::metadata` and `file_type`: an
    /// `fstatat` of the entry name in the open directory, and the `d_type` of the entry; other
    /// targets build the path of the entry).
    LinuxGnu,
    /// When the first type argument is the ADT of this path (`io::Write::write_fmt` into the
    /// panic output, `std::sys::stdio::unix::Stderr`).
    FirstArgAdt(&'static str),
}

/// The targets where the items of a spec exist and its model holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    /// Every target.
    Any,
    /// The targets of the `unix` family.
    Unix,
    /// Linux and the targets that share its thread-local destructors (`linux_like`).
    Linux,
    /// Windows.
    Windows,
    /// WebAssembly.
    Wasm,
    /// Every target but WebAssembly.
    NotWasm,
    /// The targets with a C library: every target but WebAssembly without an operating system
    /// (`wasm32-unknown-unknown`, `wasm32v1-none`).
    CLibrary,
}

impl Model {
    /// The link-level Rust allocator shims (`__rust_alloc`, `__rust_dealloc`, …), whose witness
    /// frame is their symbol: the walk checks them before the allocators that the user names, as
    /// the link symbols that the compiler knows.
    #[must_use]
    pub fn is_allocator_shim(self) -> bool {
        matches!(self, Self::Terminal { name, .. } if name.starts_with("__rust_"))
    }
}

impl ModelSpec {
    /// The spec of `model` for `target` on every target.
    pub(crate) const fn new(target: ModelTarget, model: Model) -> Self {
        Self {
            target,
            model,
            platform: Platform::Any,
            optional: false,
        }
    }

    /// This spec on `platform` only.
    pub(crate) const fn on(self, platform: Platform) -> Self {
        Self { platform, ..self }
    }

    /// This spec, whose items only some versions of their crate have.
    pub(crate) const fn optional(self) -> Self {
        Self {
            optional: true,
            ..self
        }
    }
}

/// The spec of `model` for the item at `path`.
pub(crate) const fn item(path: &'static str, model: Model) -> ModelSpec {
    ModelSpec::new(ModelTarget::Item(path), model)
}

/// The spec of `model` for `method` of the impls of `trait_` for `self_ty`.
pub(crate) const fn impl_of(
    trait_: &'static str,
    method: &'static str,
    self_ty: TyPattern,
    model: Model,
) -> ModelSpec {
    impl_with(trait_, method, self_ty, &[], model)
}

/// The spec of `model` for `method` of the impls of `trait_` with the arguments `trait_args`
/// for `self_ty`.
pub(crate) const fn impl_with(
    trait_: &'static str,
    method: &'static str,
    self_ty: TyPattern,
    trait_args: &'static [TyPattern],
    model: Model,
) -> ModelSpec {
    ModelSpec::new(
        ModelTarget::ImplMethod {
            trait_,
            method,
            self_ty,
            trait_args,
        },
        model,
    )
}

/// The spec of `model` for the inherent method `method` of `self_ty`.
pub(crate) const fn inherent(self_ty: TyPattern, method: &'static str, model: Model) -> ModelSpec {
    ModelSpec::new(ModelTarget::InherentMethod { self_ty, method }, model)
}

/// Every spec, by family: the allocator terminals, the semantic models, the pure functions of
/// `alloc` and `std`, the rules of `core`, the panic helpers, the calls without an edge, the
/// extended effects and the panics of the pure functions.
pub fn model_specs() -> impl Iterator<Item = &'static ModelSpec> {
    [
        terminals::TERMINAL_SPECS,
        stdlib::SEMANTIC_SPECS,
        pure::PURE_SPECS,
        core_rules::CORE_SPECS,
        core_rules::PANIC_SPECS,
        core_rules::CONSTANT_SPECS,
        effects::EXTENDED_SPECS,
        core_panics::CORE_PANIC_SPECS,
        core_panics::INTEGER_PANIC_SPECS,
    ]
    .into_iter()
    .flatten()
}

#[cfg(test)]
mod tests {
    use super::{Model, ModelSpec, Platform, model_specs};

    /// The kind of result that a model gives: specs of different kinds of one target combine (a
    /// purity and an extended effect), two of one kind conflict.
    const fn kind(model: Model) -> u8 {
        match model {
            Model::Terminal { .. } | Model::Semantic(_) | Model::Omitted => 0,
            Model::Pure(_) | Model::BodyDecides | Model::Panic => 1,
            Model::Extended(_) => 2,
        }
    }

    /// Whether a spec of `a` and one of `b` can hold on one target.
    const fn overlap(a: Platform, b: Platform) -> bool {
        match (a, b) {
            (Platform::Any, _) | (_, Platform::Any) => true,
            (Platform::Wasm, other) | (other, Platform::Wasm) => matches!(other, Platform::Wasm),
            (Platform::Windows, other) | (other, Platform::Windows) => {
                matches!(other, Platform::Windows | Platform::NotWasm)
            }
            // `Unix`, `Linux` and `NotWasm` hold on Linux.
            _ => true,
        }
    }

    /// No two specs of one kind of result name the same target on a target that both hold on.
    #[test]
    fn no_two_specs_of_one_kind_share_a_target() {
        let specs: Vec<&ModelSpec> = model_specs().collect();
        for (idx, a) in specs.iter().enumerate() {
            for b in &specs[idx + 1..] {
                assert!(
                    a.target != b.target
                        || kind(a.model) != kind(b.model)
                        || !overlap(a.platform, b.platform),
                    "two specs of {:?}: {:?} and {:?}",
                    a.target,
                    a.model,
                    b.model
                );
            }
        }
    }
}
