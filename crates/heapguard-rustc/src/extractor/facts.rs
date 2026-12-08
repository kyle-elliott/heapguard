//! The facts of types and functions that the walk asks: layouts, drop glue that frees heap
//! memory, allocation-free markers and the functions of the standard library that never
//! allocate.

use super::names::Names;
use heapguard_models::CallTypeContext;
use rustc_hir::def_id::DefId;
use rustc_middle::ty::{self, EarlyBinder, GenericArgs, Instance, Ty, TyCtxt, TyKind, TypingEnv};

pub(super) fn peel_refs_and_box(ty: Ty<'_>) -> Ty<'_> {
    let mut cur = ty.peel_refs();
    while let TyKind::Adt(adt, args) = cur.kind() {
        if adt.is_box()
            && let Some(inner) = args.types().next()
        {
            cur = inner.peel_refs();
            continue;
        }
        break;
    }
    cur
}

pub(super) fn instantiate_ty<'tcx>(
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

/// Safely query `tcx.layout_of` only when the type contains no generic params,
/// escaping bound vars, inference vars, placeholders, opaque `impl Trait` types,
/// un-normalized aliases, or type errors — preventing `rustc_ty_utils::layout`
/// from emitting a delayed ICE on un-revealed async/RPIT opaque types
/// (e.g. `rmcp::ServerHandler::handle_request::{opaque#0}`).
pub(super) fn safe_layout_of<'tcx>(
    tcx: TyCtxt<'tcx>,
    typing_env: TypingEnv<'tcx>,
    ty: Ty<'tcx>,
) -> Option<ty::layout::TyAndLayout<'tcx>> {
    use ty::TypeVisitableExt;
    if ty.has_param()
        || ty.has_escaping_bound_vars()
        || ty.has_non_region_infer()
        || ty.has_placeholders()
        || ty.has_opaque_types()
        || ty.has_aliases()
        || ty.references_error()
    {
        return None;
    }
    tcx.layout_of(typing_env.as_query_input(ty)).ok()
}

pub(super) fn build_call_type_context<'tcx>(
    tcx: TyCtxt<'tcx>,
    names: &Names<'tcx>,
    typing_env: TypingEnv<'tcx>,
    instance: Instance<'tcx>,
) -> CallTypeContext {
    let mut ctx = CallTypeContext::default();
    let Some(first_ty) = instance.args.types().next() else {
        return ctx;
    };
    ctx.elem_type_name = Some(names.ty(first_ty));

    if let Some(layout) = safe_layout_of(tcx, typing_env, first_ty)
        && layout.is_sized()
    {
        let bytes = layout.size.bytes();
        ctx.elem_size = Some(bytes);
        ctx.is_elem_zst = Some(layout.is_zst());
    }

    ctx
}

pub(super) fn has_alloc_free_marker(tcx: TyCtxt<'_>, def_id: DefId) -> bool {
    #[expect(
        deprecated,
        reason = "`get_all_attrs` is the query that returns the parsed doc comments and aliases"
    )]
    for attr in tcx.get_all_attrs(def_id) {
        match attr {
            rustc_attr_ir::Attribute::Parsed(rustc_attr_ir::AttributeKind::DocComment {
                comment,
                ..
            }) => {
                let s = comment.as_str();
                if s.contains("@heapguard:alloc_free") || s.contains("heapguard::alloc_free") {
                    return true;
                }
            }
            rustc_attr_ir::Attribute::Parsed(rustc_attr_ir::AttributeKind::Doc(doc))
                if doc.aliases.keys().any(|sym| {
                    matches!(
                        sym.as_str(),
                        "heapguard::alloc_free" | "heapguard:alloc_free"
                    )
                }) =>
            {
                return true;
            }
            _ => {}
        }
    }
    false
}

pub(super) fn is_heap_owning_drop_ty<'tcx>(tcx: TyCtxt<'tcx>, ty: Ty<'tcx>) -> bool {
    match ty.kind() {
        TyKind::Adt(adt_def, args) => {
            let path = heapguard_models::normalize_def_path(&tcx.def_path_str(adt_def.did()));
            if matches!(
                path.as_str(),
                "alloc::vec::Vec"
                    | "alloc::string::String"
                    | "alloc::boxed::Box"
                    | "alloc::sync::Arc"
                    | "alloc::rc::Rc"
                    | "alloc::collections::vec_deque::VecDeque"
                    | "alloc::collections::btree::map::BTreeMap"
                    | "std::collections::hash::map::HashMap"
                    | "std::collections::hash::set::HashSet"
            ) {
                if matches!(path.as_str(), "alloc::vec::Vec" | "alloc::boxed::Box")
                    && let Some(elem_ty) = args.types().next()
                    && let Some(layout) =
                        safe_layout_of(tcx, TypingEnv::fully_monomorphized(), elem_ty)
                    && layout.is_sized()
                    && layout.is_zst()
                {
                    return false;
                }
                return true;
            }
            false
        }
        _ => false,
    }
}

pub(super) fn is_known_pure_stdlib<'tcx>(
    tcx: TyCtxt<'tcx>,
    def_id: DefId,
    def_path: &str,
    args: Option<GenericArgs<'tcx>>,
) -> bool {
    // Cold panic/abort helpers and OS synchronization wait/wake primitives do not heap-allocate.
    let krate = tcx.crate_name(def_id.krate);
    if def_path.contains("::panicking::")
        || def_path.starts_with("std::rt::panic")
        || def_path.ends_with("::panic_fmt")
        || def_path.ends_with("::handle_alloc_error")
        || def_path.starts_with("std::sys::sync::")
        || def_path.starts_with("std::sys::pal::")
        || def_path.starts_with("std::sys::io::error::")
        || (matches!(krate.as_str(), "std" | "alloc" | "core")
            && (def_path.contains("::panic_")
                || def_path.ends_with("::assert_failed")
                || def_path.ends_with("::unwrap_failed")
                || def_path.ends_with("::expect_failed")
                || def_path == "std::panic::resume_unwind"))
    {
        return true;
    }

    // `const`-initialized thread-local `EagerStorage<T>` never allocates or registers a
    // destructor when `!mem::needs_drop::<T>()` (guarded by `if const { mem::needs_drop::<T>() }`).
    if krate.as_str() == "std"
        && def_path.contains("::thread::local_impl::EagerStorage::")
        && let Some(generic_args) = args
        && let Some(first_ty) = generic_args.types().next()
        && !ty::TypeVisitableExt::has_param(&first_ty)
        && !ty::TypeVisitableExt::has_escaping_bound_vars(&first_ty)
        && !ty::TypeVisitableExt::has_opaque_types(&first_ty)
        && !ty::TypeVisitableExt::has_aliases(&first_ty)
        && !first_ty.needs_drop(tcx, TypingEnv::fully_monomorphized())
    {
        return true;
    }

    // Pure std::time::Instant / SystemTime / Path slice inspection / Condvar wake / stdio handles
    if krate.as_str() == "std"
        && (def_path.starts_with("std::time::Instant::")
            || def_path.starts_with("<std::time::Instant as ")
            || def_path.starts_with("std::time::SystemTime::")
            || def_path.starts_with("<std::time::SystemTime as ")
            || def_path.starts_with("<std::path::Components")
            || def_path.starts_with("std::path::Components::")
            || def_path.starts_with("<std::path::Display")
            || ((def_path.starts_with("<std::io::Stdout as ")
                || def_path.starts_with("<std::io::Stderr as ")
                || def_path.starts_with("<std::io::Stdin as "))
                && (def_path.ends_with("::as_raw_handle") || def_path.ends_with("::as_raw_fd")))
            || ((def_path.starts_with("<std::fs::File as ")
                || def_path.starts_with("<&std::fs::File as "))
                && def_path.ends_with("::seek"))
            || matches!(
                def_path,
                "std::sync::Condvar::notify_all"
                    | "std::sync::Condvar::notify_one"
                    | "std::sync::condvar::Condvar::notify_all"
                    | "std::sync::condvar::Condvar::notify_one"
                    | "std::thread::sleep"
                    | "std::thread::current"
                    | "std::thread::park_timeout"
                    | "std::thread::available_parallelism"
                    | "std::thread::Thread::name"
                    | "std::sys::thread::windows::Thread::join"
                    | "std::os::windows::io::OwnedHandle::try_clone"
                    | "std::io::stdout"
                    | "std::io::stderr"
                    | "std::io::stdin"
                    | "std::io::stdio::stdout"
                    | "std::io::stdio::stderr"
                    | "std::io::stdio::stdin"
                    | "std::io::Stdout::lock"
                    | "std::io::Stderr::lock"
                    | "std::io::Stdin::lock"
                    | "std::io::stdio::Stdout::lock"
                    | "std::io::stdio::Stderr::lock"
                    | "std::io::stdio::Stdin::lock"
                    | "std::path::compare_components"
                    | "std::path::Components::as_path"
                    | "std::path::PathBuf::pop"
                    | "std::sys::path::windows_prefix::parse_prefix"
                    | "std::process::id"
                    | "std::process::exit"
                    | "std::process::Command::env_clear"
                    | "std::process::Child::wait"
                    | "std::sys::random::hashmap_random_keys"
                    | "std::sys::alloc::windows::get_process_heap"
                    | "std::sys::io::is_terminal::windows::handle_is_console"
                    | "std::fs::File::sync_all"
                    | "std::fs::File::metadata"
                    | "std::fs::File::set_len"
                    | "std::fs::File::set_permissions"
                    | "std::sys::fs::set_permissions"
                    | "std::sys::fs::hard_link"
                    | "std::sys::fs::windows::File::read"
                    | "std::net::TcpListener::set_nonblocking"
                    | "std::net::TcpStream::set_nodelay"
                    | "std::panic::set_backtrace_style"
                    | "std::panic::take_hook"
            ))
    {
        return true;
    }

    if krate.as_str() == "alloc"
        && matches!(
            def_path,
            "alloc::ffi::c_str::CString::_from_vec_unchecked"
                | "alloc::ffi::CString::_from_vec_unchecked"
                | "alloc::ffi::c_str::CString::into_bytes"
                | "alloc::ffi::CString::into_bytes"
                | "alloc::wtf8::Wtf8Buf::into_string"
                | "alloc::raw_vec::handle_error"
        )
    {
        return true;
    }

    // NEVER treat a higher-order combinator as pure when instantiated with a closure, fn item,
    // coroutine, or function pointer — traverse into its MIR so allocations inside the callback
    // (e.g. `opt.map(|x| Box::new(x))`) are soundly discovered!
    if let Some(generic_args) = args {
        let has_callable_arg = generic_args.types().any(|t| {
            matches!(
                t.peel_refs().kind(),
                TyKind::Closure(..)
                    | TyKind::Coroutine(..)
                    | TyKind::CoroutineClosure(..)
                    | TyKind::FnDef(..)
                    | TyKind::FnPtr(..)
            )
        });
        if has_callable_arg {
            return false;
        }
    }

    if krate.as_str() == "std_detect" {
        return true;
    }
    if krate.as_str() == "core" {
        if def_path.contains("::alloc::") {
            return false;
        }
        if def_path.ends_with("::collect") || def_path.ends_with("::from_iter") {
            return false;
        }
        if def_path.ends_with("::clone") || def_path.ends_with("::drop_in_place") {
            return false;
        }
        if def_path.contains("::ops::function::")
            || def_path.ends_with("::fmt::Display::fmt")
            || def_path.ends_with("::fmt::Debug::fmt")
            || def_path.contains("::future::Future::poll")
        {
            return false;
        }
        return true;
    }

    let norm = heapguard_models::normalize_def_path(def_path);
    matches!(
        norm.as_str(),
        "alloc::vec::Vec::len"
            | "alloc::vec::Vec::capacity"
            | "alloc::vec::Vec::is_empty"
            | "alloc::vec::Vec::as_slice"
            | "alloc::vec::Vec::as_mut_slice"
            | "alloc::vec::Vec::as_ptr"
            | "alloc::vec::Vec::as_mut_ptr"
            | "alloc::vec::Vec::deref"
            | "alloc::vec::Vec::deref_mut"
            | "alloc::string::String::len"
            | "alloc::string::String::capacity"
            | "alloc::string::String::is_empty"
            | "alloc::string::String::as_str"
            | "alloc::string::String::as_bytes"
            | "alloc::string::String::deref"
            | "alloc::boxed::Box::deref"
            | "alloc::boxed::Box::deref_mut"
            | "alloc::sync::Arc::deref"
            | "alloc::rc::Rc::deref"
            | "std::path::Components::as_path"
            | "std::io::BufWriter::flush_buf::BufGuard::remaining"
            | "std::hint::black_box"
            | "std::thread::park"
            | "std::thread::yield_now"
            | "std::thread::Thread::unpark"
            | "std::path::Path::new"
            | "std::path::Path::parent"
            | "std::path::Path::file_name"
            | "std::path::Path::file_stem"
            | "std::path::Path::extension"
            | "std::path::Path::as_os_str"
            | "std::path::Path::display"
            | "std::path::Path::is_absolute"
            | "std::path::Path::is_relative"
            | "std::path::Path::has_root"
            | "std::path::Path::components"
            | "std::path::Path::ancestors"
            | "std::path::Path::iter"
            | "std::path::Path::_starts_with"
            | "std::path::Path::_ends_with"
            | "std::path::Path::_strip_prefix"
            | "std::path::PathBuf::as_path"
            | "std::path::PathBuf::deref"
            | "std::ffi::OsStr::to_str"
            | "std::ffi::OsStr::is_empty"
            | "std::ffi::OsStr::len"
            | "std::ffi::OsString::as_os_str"
            | "std::ffi::OsString::deref"
    )
}
