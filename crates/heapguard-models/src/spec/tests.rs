//! The specs against the path rules of 0.1.4 that they replace: every entry of a path table maps to
//! specs of its model, every rule that reads a part of the printed path has its spec, and no two
//! specs of one kind name the same target.

use super::{Model, ModelSpec, ModelTarget, NamePattern, Platform, PureCondition, TyPattern};
use crate::effects::ExtendedEffects;
use crate::foreign::PURE_FOREIGN_FUNCTIONS;
use crate::pure::{CORE_BODY_DECIDES_SUFFIXES, CORE_LEAF_MODULES, PURE_FUNCTIONS, PURE_PREFIXES};
use crate::stdlib::MODELED_DEPENDENCIES;
use crate::stdlib::legacy::{EARLY_PATHS, SEMANTIC_PATHS, semantic_model};
use crate::terminals::{LINK_SYMBOLS, TERMINAL_PATHS};
use crate::{
    CallTypeContext, CorePurity, SemanticModel, TextModel, classify_extended_effects, core_purity,
    is_stdlib_panic_path, model_specs, normalize_def_path,
};

/// The traits whose impl methods 0.1.4 named by their self type (`alloc::vec::Vec::clone`); the
/// methods of the other traits it named by the trait (`std::ops::Deref::deref`).
const SELF_TYPE_TRAITS: [&str; 10] = [
    "Clone",
    "Default",
    "ToString",
    "ToOwned",
    "FromIterator",
    "Extend",
    "From",
    "Drop",
    "Allocator",
    "GlobalAlloc",
];

/// The modules where a crate other than the one of a type implements methods for it, which 0.1.4
/// named by the module of the impl (`alloc::ffi::c_str::to_owned` for `<CStr as ToOwned>`).
const IMPL_MODULES: [(&str, &str); 2] = [
    ("core::wtf8::Wtf8", "alloc::wtf8"),
    ("std::ffi::CStr", "alloc::ffi::c_str"),
];

/// The entries of 0.1.4 that name an item by another printing than a spec's, with that printing:
/// re-exports and inner modules that a crate printed, the `unix` module of the `libc` of the
/// standard library, and paths of earlier versions of the standard library.
const OTHER_PRINTINGS: [(&str, &str); 16] = [
    (
        "alloc::fmt::format_inner",
        "alloc::fmt::format::format_inner",
    ),
    ("alloc::slice::hack::into_vec", "alloc::slice::into_vec"),
    ("alloc::str::ToOwned::to_owned", "alloc::str::to_owned"),
    (
        "http::header::HeaderMap::with_capacity",
        "http::HeaderMap::with_capacity",
    ),
    (
        "http::header::map::HeaderMap::with_capacity",
        "http::HeaderMap::with_capacity",
    ),
    ("libc::unix::aligned_alloc", "libc::aligned_alloc"),
    ("libc::unix::calloc", "libc::calloc"),
    ("libc::unix::free", "libc::free"),
    ("libc::unix::malloc", "libc::malloc"),
    ("libc::unix::posix_memalign", "libc::posix_memalign"),
    ("libc::unix::realloc", "libc::realloc"),
    (
        "std::sync::lazy_lock::LazyLock::force",
        "std::sync::LazyLock::force",
    ),
    (
        "std::sync::mpmc::RecvTimeoutError::fmt",
        "std::sync::mpsc::RecvTimeoutError::fmt",
    ),
    (
        "std::sync::once::Once::call_once",
        "std::sync::Once::call_once",
    ),
    (
        "std::sync::once::Once::call_once_force",
        "std::sync::Once::call_once_force",
    ),
    (
        "tonic::metadata::map::MetadataMap::with_capacity",
        "tonic::metadata::MetadataMap::with_capacity",
    ),
];

/// The paths that 0.1.4 compared for a call of the items of `spec`: the normalized path of an
/// item, an impl method by its self type or its trait ([`SELF_TYPE_TRAITS`]), and with
/// `by_self_type` every impl method by its self type, as the pure functions named them.
fn legacy_paths(spec: &ModelSpec, by_self_type: bool) -> Vec<String> {
    let mut out = Vec::new();
    match spec.target {
        ModelTarget::Item(path) => push_path(&mut out, path),
        ModelTarget::ImplMethod {
            trait_,
            method,
            self_ty,
            ..
        } => {
            let trait_name = trait_.rsplit("::").next().unwrap_or(trait_);
            if by_self_type || SELF_TYPE_TRAITS.contains(&trait_name) {
                push_self_type_method(&mut out, self_ty, method);
            } else {
                push_path(&mut out, &format!("{trait_}::{method}"));
            }
        }
        ModelTarget::InherentMethod { self_ty, method } => {
            push_self_type_method(&mut out, self_ty, method);
        }
        ModelTarget::Foreign { krate, name } => out.push(format!("{krate}::{name}")),
        ModelTarget::LinkSymbol(symbol) => out.push(symbol.to_owned()),
        ModelTarget::Module { .. }
        | ModelTarget::TypeMethods { .. }
        | ModelTarget::Named { .. }
        | ModelTarget::Crate(_) => {}
    }
    out
}

/// `path` normalized, and for a path of `std` also as a path of `alloc` and of `core`, the
/// printings of a `no_std` crate.
fn push_path(out: &mut Vec<String>, path: &str) {
    out.push(normalize_def_path(path));
    if let Some(rest) = path.strip_prefix("std::") {
        out.push(normalize_def_path(&format!("alloc::{rest}")));
        out.push(normalize_def_path(&format!("core::{rest}")));
    }
}

/// The method `method` named by the self type `self_ty`.
fn push_self_type_method(out: &mut Vec<String>, self_ty: TyPattern, method: &str) {
    match self_ty {
        TyPattern::Adt(path) | TyPattern::AdtOf(path, _) => {
            push_path(out, &format!("{path}::{method}"));
            if let Some(&(_, module)) = IMPL_MODULES.iter().find(|(ty, _)| *ty == path) {
                out.push(format!("{module}::{method}"));
            }
        }
        TyPattern::Ref(TyPattern::Adt(path)) => {
            out.push(format!(
                "&{}",
                normalize_def_path(&format!("{path}::{method}"))
            ));
        }
        TyPattern::Str => {
            out.push(format!("alloc::str::{method}"));
            out.push(format!("str::{method}"));
        }
        TyPattern::Slice(_) => {
            out.push(format!("alloc::slice::{method}"));
            out.push(format!("slice::{method}"));
        }
        TyPattern::Any
        | TyPattern::Ref(_)
        | TyPattern::Dyn(_)
        | TyPattern::Array(_)
        | TyPattern::Prim(_) => {}
    }
}

/// The specs whose paths of 0.1.4 ([`legacy_paths`]) include `entry`, or the printing of
/// [`OTHER_PRINTINGS`] that `entry` stands for, among the specs that `keep` keeps.
fn specs_for(
    entry: &str,
    by_self_type: bool,
    keep: impl Fn(&ModelSpec) -> bool,
) -> Vec<&'static ModelSpec> {
    let entry = OTHER_PRINTINGS
        .iter()
        .find(|(other, _)| *other == entry)
        .map_or(entry, |&(_, printing)| printing);
    model_specs()
        .filter(|spec| keep(spec))
        .filter(|spec| {
            legacy_paths(spec, by_self_type)
                .iter()
                .any(|path| path == entry)
        })
        .collect()
}

/// Whether `spec` gives a model (a terminal, a semantic model or no edge).
const fn is_model(spec: &ModelSpec) -> bool {
    matches!(
        spec.model,
        Model::Terminal { .. } | Model::Semantic(_) | Model::Omitted
    )
}

/// Each path of the model tables of 0.1.4 maps to specs, and each of them gives the model of the
/// table: the semantic models by their normalized path, the allocator terminals by their path
/// (the same kind and effect; the same witness frame unless the entry is another printing of the
/// item) and by their link symbol.
#[test]
fn model_tables_map_to_specs_of_the_same_model() {
    for &(entry, model) in EARLY_PATHS.iter().chain(SEMANTIC_PATHS) {
        let specs = specs_for(entry, false, is_model);
        assert!(!specs.is_empty(), "`{entry}` has no spec");
        for spec in specs {
            assert_eq!(
                spec.model,
                Model::Semantic(model),
                "`{entry}`: {:?}",
                spec.target
            );
        }
    }
    for &(entry, kind, name, effect) in TERMINAL_PATHS.iter().chain(LINK_SYMBOLS) {
        let specs = specs_for(entry, false, is_model);
        assert!(!specs.is_empty(), "`{entry}` has no spec");
        let other_printing = OTHER_PRINTINGS.iter().any(|(other, _)| *other == entry);
        for spec in specs {
            let Model::Terminal {
                kind: spec_kind,
                name: spec_name,
                effect: spec_effect,
            } = spec.model
            else {
                panic!("`{entry}`: {:?} is no terminal", spec.target);
            };
            assert_eq!((spec_kind, spec_effect), (kind, effect), "`{entry}`");
            assert!(
                other_printing || spec_name == name,
                "`{entry}`: `{spec_name}`"
            );
        }
    }
}

/// Each pure function and pure prefix of `alloc` and `std`, each pure foreign function and each
/// crate outside the sysroot with models in 0.1.4 has a spec: the functions by their path (a
/// trait method by its self type), a prefix of a module by the module, of a type by the methods of
/// the type.
#[test]
fn pure_tables_map_to_specs() {
    let is_pure = |spec: &ModelSpec| spec.model == Model::Pure(PureCondition::Always);
    for &entry in PURE_FUNCTIONS {
        assert!(
            !specs_for(entry, true, is_pure).is_empty(),
            "`{entry}` has no pure spec"
        );
    }
    for prefix in PURE_PREFIXES {
        let covered = model_specs()
            .filter(|spec| is_pure(spec))
            .any(|spec| match spec.target {
                ModelTarget::Module { path, except: [] }
                | ModelTarget::TypeMethods {
                    self_ty: TyPattern::Adt(path),
                } => format!("{path}::") == prefix,
                _ => false,
            });
        assert!(covered, "`{prefix}` has no pure spec");
    }
    for (krate, name) in PURE_FOREIGN_FUNCTIONS {
        let target = ModelTarget::Foreign { krate, name };
        assert!(
            model_specs().any(|spec| spec.target == target && is_pure(spec)),
            "`{krate}::{name}` has no pure spec"
        );
    }
    for krate in MODELED_DEPENDENCIES {
        assert!(
            model_specs()
                .filter(|spec| is_model(spec))
                .flat_map(|spec| legacy_paths(spec, false))
                .any(|path| path.split("::").next() == Some(krate)),
            "no model names the crate `{krate}`"
        );
    }
}

/// Each leaf module and each suffix that decides by the body in the rules of `core` of 0.1.4 has
/// a spec: a leaf module is pure, and a suffix (a method name or a trait method) lets the body
/// decide.
#[test]
fn core_rules_map_to_specs() {
    for module in CORE_LEAF_MODULES {
        let module = format!("core::{}", module.trim_end_matches("::"));
        assert!(
            model_specs().any(|spec| matches!(
                spec.target,
                ModelTarget::Module { path, .. } if path == module
            ) && spec.model == Model::Pure(PureCondition::Always)),
            "`{module}` has no pure spec"
        );
    }
    for suffix in CORE_BODY_DECIDES_SUFFIXES {
        let covered = model_specs()
            .filter(|spec| spec.model == Model::BodyDecides)
            .any(|spec| match spec.target {
                ModelTarget::Named {
                    scope: "core",
                    name: NamePattern::Exact(name),
                } => suffix == format!("::{name}"),
                ModelTarget::Item(path) => path.strip_prefix("std").is_some_and(|p| p == suffix),
                _ => false,
            });
        assert!(covered, "`{suffix}` has no spec that lets the body decide");
    }
}

/// What a rule of 0.1.4 that reads a part of a printed path gave for a call, and what a spec
/// gives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Rule {
    /// A semantic model, under facts where the call is `<str as ToString>::to_string` when
    /// `str_to_string`.
    Semantic(SemanticModel, bool),
    /// A panic helper.
    Panic,
    /// An extended effect.
    Extended(ExtendedEffects),
    /// A function of `core` whose body decides.
    BodyDecides,
}

/// Each rule of 0.1.4 that reads a part of the printed path has a spec of the same model for an
/// example of the calls that it matched: the rule gives the model for the printed path, and a spec
/// with the target gives it too.
#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one table of the rules and their examples"
)]
fn printed_path_rules_have_specs() {
    use super::NamePattern::{Exact, Prefix};
    use super::TyPattern::{Adt, AdtOf, Any, Array, Dyn, Ref, Slice, Str};
    use ModelTarget::{Crate, ImplMethod, Item, Module, Named};

    const fn io(target: ModelTarget) -> (ModelTarget, Rule) {
        (
            target,
            Rule::Semantic(SemanticModel::Text(TextModel::IoAlloc), false),
        )
    }
    const fn impl_method(
        trait_: &'static str,
        method: &'static str,
        self_ty: TyPattern,
        trait_args: &'static [TyPattern],
    ) -> ModelTarget {
        ImplMethod {
            trait_,
            method,
            self_ty,
            trait_args,
        }
    }
    let read = "std::io::Read";
    let write = "std::io::Write";
    let from = "std::convert::From";
    let next = "std::iter::Iterator";
    for (name, printed, (target, rule)) in [
        (
            "raw vec growth",
            "alloc::raw_vec::RawVec::<T, A>::grow_one",
            (
                Item("alloc::raw_vec::RawVec::grow_one"),
                Rule::Semantic(SemanticModel::Vec(crate::VecModel::RawVecGrow), false),
            ),
        ),
        (
            "raw vec inner growth",
            "alloc::raw_vec::RawVecInner::<A>::reserve",
            (
                Item("alloc::raw_vec::RawVecInner::reserve"),
                Rule::Semantic(SemanticModel::Vec(crate::VecModel::RawVecInnerGrow), false),
            ),
        ),
        (
            "to_string through the trait",
            "std::string::ToString::to_string",
            (
                Item("std::string::ToString::to_string"),
                Rule::Semantic(SemanticModel::Text(TextModel::ToString), false),
            ),
        ),
        (
            "to_string of a str",
            "<T as std::string::ToString>::to_string",
            (
                impl_method("std::string::ToString", "to_string", Str, &[]),
                Rule::Semantic(SemanticModel::Text(TextModel::ToString), true),
            ),
        ),
        (
            "lazy lock deref",
            "<std::sync::LazyLock<T, F> as std::ops::Deref>::deref",
            (
                impl_method("std::ops::Deref", "deref", Adt("std::sync::LazyLock"), &[]),
                Rule::Semantic(SemanticModel::Sync(crate::SyncModel::LazyForce), false),
            ),
        ),
        (
            "directory iteration",
            "<std::fs::ReadDir as std::iter::Iterator>::next",
            io(impl_method(next, "next", Adt("std::fs::ReadDir"), &[])),
        ),
        (
            "split paths",
            "<std::env::SplitPaths<'_> as std::iter::Iterator>::next",
            io(impl_method(next, "next", Adt("std::env::SplitPaths"), &[])),
        ),
        (
            "arguments",
            "<std::env::ArgsOs as std::iter::Iterator>::next",
            io(impl_method(next, "next", Adt("std::env::ArgsOs"), &[])),
        ),
        (
            "stdout",
            "<std::io::Stdout as std::io::Write>::write_fmt",
            io(impl_method(write, "write_fmt", Adt("std::io::Stdout"), &[])),
        ),
        (
            "stderr lock",
            "<std::io::StderrLock<'_> as std::io::Write>::write_all",
            io(impl_method(
                write,
                "write_all",
                Adt("std::io::StderrLock"),
                &[],
            )),
        ),
        (
            "file read to end",
            "<&std::fs::File as std::io::Read>::read_to_string",
            io(impl_method(
                read,
                "read_to_string",
                Ref(&Adt("std::fs::File")),
                &[],
            )),
        ),
        (
            "stdin read to end",
            "<std::io::Stdin as std::io::Read>::read_to_end",
            io(impl_method(read, "read_to_end", Adt("std::io::Stdin"), &[])),
        ),
        (
            "file debug",
            "<std::fs::File as std::fmt::Debug>::fmt",
            io(impl_method(
                "std::fmt::Debug",
                "fmt",
                Adt("std::fs::File"),
                &[],
            )),
        ),
        (
            "c string from a reference",
            "<std::ffi::CString as std::convert::From<&std::ffi::CStr>>::from",
            io(impl_method(
                from,
                "from",
                Adt("std::ffi::CString"),
                &[Ref(&Any)],
            )),
        ),
        (
            "socket addresses",
            "<(&str, u16) as std::net::ToSocketAddrs>::to_socket_addrs",
            io(impl_method(
                "std::net::ToSocketAddrs",
                "to_socket_addrs",
                Any,
                &[],
            )),
        ),
        (
            "c string specialization",
            "<&[u8] as std::ffi::CString::new::SpecNewImpl>::spec_new_impl",
            io(impl_method(
                "std::ffi::CString::new::SpecNewImpl",
                "spec_new_impl",
                Any,
                &[],
            )),
        ),
        (
            "vec from str",
            "<std::vec::Vec<u8> as std::convert::From<&str>>::from",
            io(impl_method(
                from,
                "from",
                Adt("std::vec::Vec"),
                &[Ref(&Str)],
            )),
        ),
        (
            "vec from slice",
            "<std::vec::Vec<T> as std::convert::From<&[T]>>::from",
            io(impl_method(
                from,
                "from",
                Adt("std::vec::Vec"),
                &[Ref(&Slice(&Any))],
            )),
        ),
        (
            "vec from array",
            "<std::vec::Vec<T> as std::convert::From<&[T; N]>>::from",
            io(impl_method(
                from,
                "from",
                Adt("std::vec::Vec"),
                &[Ref(&Array(&Any))],
            )),
        ),
        (
            "boxed error",
            "std::boxed::convert::<impl std::convert::From<&str> for std::boxed::Box<dyn std::error::Error>>::from",
            io(impl_method(
                from,
                "from",
                AdtOf("std::boxed::Box", &Dyn("std::error::Error")),
                &[],
            )),
        ),
        (
            "boxed path",
            "std::path::<impl std::convert::From<&std::path::Path> for std::boxed::Box<std::path::Path>>::from",
            io(impl_method(
                from,
                "from",
                AdtOf("std::boxed::Box", &Adt("std::path::Path")),
                &[],
            )),
        ),
        (
            "boxed str",
            "std::string::<impl std::convert::From<std::string::String> for std::boxed::Box<str>>::from",
            io(impl_method(
                from,
                "from",
                AdtOf("std::boxed::Box", &Str),
                &[Adt("std::string::String")],
            )),
        ),
        (
            "proc macro drop",
            "<proc_macro::bridge::client::TokenStream as std::ops::Drop>::drop",
            (
                Named {
                    scope: "proc_macro",
                    name: Exact("drop"),
                },
                Rule::Semantic(SemanticModel::Text(TextModel::ProcMacroDrop), false),
            ),
        ),
        (
            "proc macro bridge",
            "<proc_macro::Ident as std::fmt::Display>::fmt",
            (
                Crate("proc_macro"),
                Rule::Semantic(SemanticModel::Text(TextModel::ProcMacroBridge), false),
            ),
        ),
        (
            "panicking module",
            "core::panicking::panic_fmt",
            (
                Module {
                    path: "core::panicking",
                    except: &[],
                },
                Rule::Panic,
            ),
        ),
        (
            "runtime panic",
            "std::rt::panic_fmt",
            (
                Module {
                    path: "core::panicking",
                    except: &[],
                },
                Rule::Panic,
            ),
        ),
        (
            "panic helper",
            "core::cell::panic_already_borrowed",
            (
                Named {
                    scope: "core",
                    name: Prefix("panic_"),
                },
                Rule::Panic,
            ),
        ),
        (
            "unwrap failure",
            "core::option::unwrap_failed",
            (
                Named {
                    scope: "core",
                    name: Exact("unwrap_failed"),
                },
                Rule::Panic,
            ),
        ),
        (
            "allocation failure",
            "alloc::alloc::handle_alloc_error",
            (Item("std::alloc::handle_alloc_error"), Rule::Panic),
        ),
        (
            "resume unwind",
            "std::panic::resume_unwind",
            (Item("std::panic::resume_unwind"), Rule::Panic),
        ),
        (
            "atomic",
            "core::sync::atomic::AtomicUsize::load",
            (
                Module {
                    path: "core::sync::atomic",
                    except: &[],
                },
                Rule::Extended(ExtendedEffects::ATOMIC),
            ),
        ),
        (
            "atomic intrinsic",
            "core::intrinsics::atomic_load",
            (
                Named {
                    scope: "core::intrinsics",
                    name: Prefix("atomic_"),
                },
                Rule::Extended(ExtendedEffects::ATOMIC),
            ),
        ),
        (
            "condvar",
            "std::sync::Condvar::wait_timeout",
            (
                Item("std::sync::Condvar::wait_timeout"),
                Rule::Extended(ExtendedEffects::BLOCKING),
            ),
        ),
        (
            "sleep",
            "std::thread::sleep",
            (
                Item("std::thread::sleep"),
                Rule::Extended(ExtendedEffects::BLOCKING),
            ),
        ),
        (
            "unwrap",
            "std::option::Option::<T>::unwrap",
            (
                Item("std::option::Option::unwrap"),
                Rule::Extended(ExtendedEffects::PANIC),
            ),
        ),
        (
            "file system",
            "std::fs::read_link",
            (
                Module {
                    path: "std::fs",
                    except: &[],
                },
                Rule::Extended(ExtendedEffects::IO.union(ExtendedEffects::BLOCKING)),
            ),
        ),
        (
            "write through the trait",
            "std::io::Write::write_all",
            (
                Item("std::io::Write::write_all"),
                Rule::Extended(ExtendedEffects::IO.union(ExtendedEffects::BLOCKING)),
            ),
        ),
        (
            "core allocator",
            "core::alloc::Layout::new",
            (
                Module {
                    path: "core::alloc",
                    except: &[],
                },
                Rule::BodyDecides,
            ),
        ),
        (
            "future poll",
            "std::future::Future::poll",
            (Item("std::future::Future::poll"), Rule::BodyDecides),
        ),
        (
            "io error display",
            "<std::io::Error as std::fmt::Display>::fmt",
            (
                impl_method("std::fmt::Display", "fmt", Adt("std::io::Error"), &[]),
                Rule::BodyDecides,
            ),
        ),
        (
            "fmt write",
            "std::fmt::write",
            (Item("std::fmt::write"), Rule::BodyDecides),
        ),
        (
            "formatter",
            "core::fmt::Formatter::<'a>::new",
            (Item("std::fmt::Formatter::new"), Rule::BodyDecides),
        ),
    ] {
        let legacy = match rule {
            Rule::Semantic(model, str_to_string) => {
                let ctx = CallTypeContext {
                    str_to_string,
                    ..CallTypeContext::default()
                };
                semantic_model(printed, &normalize_def_path(printed), &ctx)
                    .is_some_and(|legacy| legacy == model)
            }
            Rule::Panic => is_stdlib_panic_path(printed),
            Rule::Extended(effects) => classify_extended_effects(printed, false).contains(effects),
            Rule::BodyDecides => core_purity(printed) == CorePurity::BodyDecides,
        };
        assert!(
            legacy,
            "{name}: 0.1.4 does not give {rule:?} for `{printed}`"
        );
        let model = match rule {
            Rule::Semantic(model, _) => Model::Semantic(model),
            Rule::Panic => Model::Panic,
            Rule::Extended(effects) => Model::Extended(effects),
            Rule::BodyDecides => Model::BodyDecides,
        };
        assert!(
            model_specs().any(|spec| spec.target == target && spec.model == model),
            "{name}: no spec of {model:?} for {target:?}"
        );
    }
}

/// The kind of result that a model gives: specs of different kinds of one target combine (a
/// purity and an extended effect), two of one kind conflict.
fn kind(model: Model) -> u8 {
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
