//! The rules of 0.1.4 that map the path that the compiler prints for a function to a
//! [`SemanticModel`]: the normalized path ([`normalize_def_path`](crate::normalize_def_path)), and
//! for some trait methods the printed path. [`ModelRegistry`](super::ModelRegistry) reads them; the
//! specs ([`model_specs`](crate::model_specs)) name the same functions by their items.

use super::{
    CallTypeContext, CollectionModel as C, SemanticModel, SharedModel as S, SyncModel as Y,
    TextModel as T, VecModel as V,
};
use crate::pure::precedes;

/// The model of `Vec`, `RawVec` or `Box` `model`.
const fn vec(model: V) -> SemanticModel {
    SemanticModel::Vec(model)
}

/// The model of another collection `model`.
const fn collection(model: C) -> SemanticModel {
    SemanticModel::Collection(model)
}

/// The model of a text type or an allocating call `model`.
const fn text(model: T) -> SemanticModel {
    SemanticModel::Text(model)
}

/// The model of a shared owner `model`.
const fn shared(model: S) -> SemanticModel {
    SemanticModel::Shared(model)
}

/// The model of a one-time initialization or of a thread `model`.
const fn sync(model: Y) -> SemanticModel {
    SemanticModel::Sync(model)
}

/// The models of `Vec`, `Box` and `String` by the normalized path of the function, which 0.1.4
/// matched before the rule of `ToString`, sorted by bytes for the binary search of
/// [`semantic_model`].
pub(crate) const EARLY_PATHS: &[(&str, SemanticModel)] = &[
    ("alloc::boxed::Box::clone", vec(V::BoxClone)),
    ("alloc::boxed::Box::new", vec(V::BoxNew)),
    ("alloc::boxed::Box::new_in", vec(V::BoxNew)),
    ("alloc::boxed::Box::new_uninit", vec(V::BoxNew)),
    ("alloc::boxed::Box::new_uninit_in", vec(V::BoxNew)),
    ("alloc::boxed::Box::new_zeroed", vec(V::BoxNew)),
    ("alloc::boxed::Box::new_zeroed_in", vec(V::BoxNew)),
    ("alloc::boxed::Box::try_new", vec(V::BoxNew)),
    ("alloc::boxed::Box::try_new_uninit_in", vec(V::BoxNew)),
    ("alloc::fmt::format", text(T::Format)),
    ("alloc::fmt::format_inner", text(T::Format)),
    ("alloc::slice::hack::into_vec", vec(V::BoxedSliceIntoVec)),
    ("alloc::slice::into_vec", vec(V::BoxedSliceIntoVec)),
    ("alloc::str::ToOwned::to_owned", text(T::StringClone)),
    ("alloc::str::repeat", text(T::Repeat)),
    ("alloc::str::replace", text(T::Repeat)),
    ("alloc::str::to_owned", text(T::StringClone)),
    ("alloc::string::String::clear", vec(V::Clear)),
    ("alloc::string::String::clone", text(T::StringClone)),
    ("alloc::string::String::clone_from", text(T::StringClone)),
    ("alloc::string::String::default", text(T::StringNew)),
    ("alloc::string::String::from", text(T::StringFrom)),
    ("alloc::string::String::new", text(T::StringNew)),
    ("alloc::string::String::push", text(T::StringPush)),
    ("alloc::string::String::push_str", text(T::StringPushStr)),
    ("alloc::string::String::reserve", text(T::StringReserve)),
    (
        "alloc::string::String::reserve_exact",
        text(T::StringReserve),
    ),
    ("alloc::string::String::truncate", vec(V::Truncate)),
    ("alloc::string::String::try_reserve", text(T::StringReserve)),
    (
        "alloc::string::String::try_reserve_exact",
        text(T::StringReserve),
    ),
    (
        "alloc::string::String::with_capacity",
        text(T::StringWithCapacity),
    ),
    ("alloc::vec::Vec::append", vec(V::Append)),
    ("alloc::vec::Vec::clear", vec(V::Clear)),
    ("alloc::vec::Vec::clone", vec(V::Clone)),
    ("alloc::vec::Vec::default", vec(V::New)),
    ("alloc::vec::Vec::extend", vec(V::Extend)),
    (
        "alloc::vec::Vec::extend_from_slice",
        vec(V::ExtendFromSlice),
    ),
    ("alloc::vec::Vec::insert", vec(V::Push)),
    ("alloc::vec::Vec::new", vec(V::New)),
    ("alloc::vec::Vec::new_in", vec(V::New)),
    ("alloc::vec::Vec::pop", vec(V::Pop)),
    ("alloc::vec::Vec::push", vec(V::Push)),
    ("alloc::vec::Vec::push_mut", vec(V::Push)),
    (
        "alloc::vec::Vec::push_within_capacity",
        vec(V::PushWithinCapacity),
    ),
    ("alloc::vec::Vec::remove", vec(V::Pop)),
    ("alloc::vec::Vec::reserve", vec(V::Reserve)),
    ("alloc::vec::Vec::reserve_exact", vec(V::Reserve)),
    ("alloc::vec::Vec::resize", vec(V::Resize)),
    ("alloc::vec::Vec::resize_with", vec(V::ResizeWith)),
    ("alloc::vec::Vec::shrink_to", vec(V::Shrink)),
    ("alloc::vec::Vec::shrink_to_fit", vec(V::Shrink)),
    ("alloc::vec::Vec::swap_remove", vec(V::Pop)),
    ("alloc::vec::Vec::truncate", vec(V::Truncate)),
    ("alloc::vec::Vec::with_capacity", vec(V::WithCapacity)),
    ("alloc::vec::Vec::with_capacity_in", vec(V::WithCapacity)),
    ("alloc::vec::from_elem", vec(V::FromElem)),
    ("str::repeat", text(T::Repeat)),
    ("str::replace", text(T::Repeat)),
    ("str::to_owned", text(T::StringClone)),
];

/// The other models by the normalized path of the function, sorted by bytes for the binary
/// search of [`semantic_model`]. No path of the two tables matches a rule of
/// [`printed_path_model`] that 0.1.4 checked before it.
pub(crate) const SEMANTIC_PATHS: &[(&str, SemanticModel)] = &[
    ("alloc::borrow::Cow::into_owned", shared(S::CowIntoOwned)),
    ("alloc::borrow::Cow::to_mut", shared(S::CowToMut)),
    (
        "alloc::collections::binary_heap::BinaryHeap::default",
        collection(C::BTreeNew),
    ),
    (
        "alloc::collections::binary_heap::BinaryHeap::new",
        collection(C::BTreeNew),
    ),
    (
        "alloc::collections::btree::map::BTreeMap::default",
        collection(C::BTreeNew),
    ),
    (
        "alloc::collections::btree::map::BTreeMap::insert",
        collection(C::BTreeInsert),
    ),
    (
        "alloc::collections::btree::map::BTreeMap::new",
        collection(C::BTreeNew),
    ),
    (
        "alloc::collections::btree::set::BTreeSet::default",
        collection(C::BTreeNew),
    ),
    (
        "alloc::collections::btree::set::BTreeSet::insert",
        collection(C::BTreeInsert),
    ),
    (
        "alloc::collections::btree::set::BTreeSet::new",
        collection(C::BTreeNew),
    ),
    (
        "alloc::collections::vec_deque::VecDeque::clear",
        vec(V::Clear),
    ),
    (
        "alloc::collections::vec_deque::VecDeque::default",
        collection(C::DequeNew),
    ),
    (
        "alloc::collections::vec_deque::VecDeque::new",
        collection(C::DequeNew),
    ),
    (
        "alloc::collections::vec_deque::VecDeque::pop_back",
        vec(V::Pop),
    ),
    (
        "alloc::collections::vec_deque::VecDeque::pop_front",
        vec(V::Pop),
    ),
    (
        "alloc::collections::vec_deque::VecDeque::push_back",
        collection(C::DequePush),
    ),
    (
        "alloc::collections::vec_deque::VecDeque::push_front",
        collection(C::DequePush),
    ),
    (
        "alloc::collections::vec_deque::VecDeque::reserve",
        collection(C::DequeReserve),
    ),
    (
        "alloc::collections::vec_deque::VecDeque::reserve_exact",
        collection(C::DequeReserve),
    ),
    (
        "alloc::collections::vec_deque::VecDeque::shrink_to",
        vec(V::Shrink),
    ),
    (
        "alloc::collections::vec_deque::VecDeque::shrink_to_fit",
        vec(V::Shrink),
    ),
    (
        "alloc::collections::vec_deque::VecDeque::truncate",
        vec(V::Truncate),
    ),
    (
        "alloc::collections::vec_deque::VecDeque::with_capacity",
        collection(C::DequeWithCapacity),
    ),
    (
        "alloc::collections::vec_deque::VecDeque::with_capacity_in",
        collection(C::DequeWithCapacity),
    ),
    ("alloc::ffi::c_str::CString::default", text(T::IoAlloc)),
    (
        "alloc::ffi::c_str::CString::from_vec_unchecked",
        text(T::IoAlloc),
    ),
    (
        "alloc::ffi::c_str::CString::from_vec_with_nul_unchecked",
        text(T::IoAlloc),
    ),
    ("alloc::ffi::c_str::CString::new", text(T::IoAlloc)),
    ("alloc::ffi::c_str::to_owned", text(T::Transform)),
    ("alloc::ffi::c_str::to_string_lossy", text(T::Transform)),
    ("alloc::io::error::custom_owner_from_box", text(T::IoAlloc)),
    ("alloc::rc::Rc::clone", shared(S::RcClone)),
    ("alloc::rc::Rc::make_mut", shared(S::MakeMut)),
    ("alloc::rc::Rc::new", shared(S::RcNew)),
    ("alloc::slice::to_owned", collection(C::SliceToVec)),
    ("alloc::slice::to_vec", collection(C::SliceToVec)),
    ("alloc::str::replacen", text(T::Transform)),
    ("alloc::str::to_ascii_lowercase", text(T::Transform)),
    ("alloc::str::to_ascii_uppercase", text(T::Transform)),
    ("alloc::str::to_lowercase", text(T::Transform)),
    ("alloc::str::to_uppercase", text(T::Transform)),
    ("alloc::string::String::from_iter", collection(C::FromIter)),
    ("alloc::string::String::from_utf16", text(T::Transform)),
    (
        "alloc::string::String::from_utf16_lossy",
        text(T::Transform),
    ),
    ("alloc::string::String::from_utf8_lossy", text(T::Transform)),
    (
        "alloc::string::String::from_utf8_lossy_owned",
        text(T::Transform),
    ),
    ("alloc::sync::Arc::clone", shared(S::ArcClone)),
    ("alloc::sync::Arc::make_mut", shared(S::MakeMut)),
    ("alloc::sync::Arc::new", shared(S::ArcNew)),
    ("alloc::vec::Vec::from_iter", collection(C::VecFromIter)),
    ("alloc::wtf8::clone_into", text(T::Transform)),
    ("alloc::wtf8::into_arc", text(T::Transform)),
    ("alloc::wtf8::into_rc", text(T::Transform)),
    ("alloc::wtf8::to_owned", text(T::Transform)),
    ("alloc::wtf8::to_string_lossy", text(T::Transform)),
    (
        "core::iter::traits::iterator::Iterator::collect",
        collection(C::IterCollect),
    ),
    (
        "hashbrown::raw::Fallibility::alloc_err",
        collection(C::HashTableError),
    ),
    (
        "hashbrown::raw::Fallibility::capacity_overflow",
        collection(C::HashTableError),
    ),
    (
        "hashbrown::raw::RawTableInner::find_inner",
        collection(C::HashTableProbe),
    ),
    (
        "hashbrown::raw::RawTableInner::find_or_find_insert_index_inner",
        collection(C::HashTableProbe),
    ),
    (
        "hashbrown::raw::RawTableInner::find_or_find_insert_slot_inner",
        collection(C::HashTableProbe),
    ),
    (
        "hashbrown::raw::RawTableInner::rehash_in_place",
        collection(C::HashTableRehashInPlace),
    ),
    (
        "hashbrown::raw::RawTableInner::reserve_rehash_inner",
        collection(C::HashTableReserveRehash),
    ),
    (
        "hashbrown::raw::RawTableInner::resize_inner",
        collection(C::HashTableResize),
    ),
    (
        "http::HeaderMap::with_capacity",
        SemanticModel::HeaderMapWithCapacity,
    ),
    (
        "http::header::HeaderMap::with_capacity",
        SemanticModel::HeaderMapWithCapacity,
    ),
    (
        "http::header::map::HeaderMap::with_capacity",
        SemanticModel::HeaderMapWithCapacity,
    ),
    ("proc_macro::Group::delimiter", text(T::ProcMacroValue)),
    ("proc_macro::Group::set_span", text(T::ProcMacroValue)),
    ("proc_macro::Group::span", text(T::ProcMacroValue)),
    ("proc_macro::Group::span_close", text(T::ProcMacroValue)),
    ("proc_macro::Group::span_open", text(T::ProcMacroValue)),
    ("proc_macro::Ident::set_span", text(T::ProcMacroValue)),
    ("proc_macro::Ident::span", text(T::ProcMacroValue)),
    ("proc_macro::Literal::set_span", text(T::ProcMacroValue)),
    ("proc_macro::Literal::span", text(T::ProcMacroValue)),
    ("proc_macro::Punct::as_char", text(T::ProcMacroValue)),
    ("proc_macro::Punct::new", text(T::ProcMacroValue)),
    ("proc_macro::Punct::set_span", text(T::ProcMacroValue)),
    ("proc_macro::Punct::spacing", text(T::ProcMacroValue)),
    ("proc_macro::Punct::span", text(T::ProcMacroValue)),
    ("proc_macro::TokenStream::is_empty", text(T::ProcMacroValue)),
    ("proc_macro::TokenStream::new", text(T::ProcMacroValue)),
    ("proc_macro::is_available", text(T::ProcMacroValue)),
    ("slice::to_vec", collection(C::SliceToVec)),
    ("std::backtrace::Backtrace::capture", text(T::IoAlloc)),
    ("std::backtrace::Backtrace::force_capture", text(T::IoAlloc)),
    ("std::collections::hash::map::HashMap::clear", vec(V::Clear)),
    (
        "std::collections::hash::map::HashMap::default",
        collection(C::HashMapNew),
    ),
    (
        "std::collections::hash::map::HashMap::from_iter",
        collection(C::FromIter),
    ),
    (
        "std::collections::hash::map::HashMap::insert",
        collection(C::HashMapInsert),
    ),
    (
        "std::collections::hash::map::HashMap::new",
        collection(C::HashMapNew),
    ),
    (
        "std::collections::hash::map::HashMap::reserve",
        collection(C::HashMapReserve),
    ),
    (
        "std::collections::hash::map::HashMap::with_capacity",
        collection(C::HashMapWithCapacity),
    ),
    (
        "std::collections::hash::map::HashMap::with_capacity_and_hasher",
        collection(C::HashMapWithCapacity),
    ),
    (
        "std::collections::hash::map::HashMap::with_hasher",
        collection(C::HashMapNew),
    ),
    ("std::collections::hash::set::HashSet::clear", vec(V::Clear)),
    (
        "std::collections::hash::set::HashSet::default",
        collection(C::HashMapNew),
    ),
    (
        "std::collections::hash::set::HashSet::insert",
        collection(C::HashMapInsert),
    ),
    (
        "std::collections::hash::set::HashSet::new",
        collection(C::HashMapNew),
    ),
    (
        "std::collections::hash::set::HashSet::reserve",
        collection(C::HashMapReserve),
    ),
    (
        "std::collections::hash::set::HashSet::with_capacity",
        collection(C::HashMapWithCapacity),
    ),
    (
        "std::collections::hash::set::HashSet::with_capacity_and_hasher",
        collection(C::HashMapWithCapacity),
    ),
    (
        "std::collections::hash::set::HashSet::with_hasher",
        collection(C::HashMapNew),
    ),
    ("std::env::args", text(T::IoAlloc)),
    ("std::env::args_os", text(T::IoAlloc)),
    ("std::env::current_dir", text(T::IoAlloc)),
    ("std::env::current_exe", text(T::IoAlloc)),
    ("std::env::home_dir", text(T::IoAlloc)),
    ("std::env::temp_dir", text(T::IoAlloc)),
    ("std::env::var", text(T::IoAlloc)),
    ("std::env::var_os", text(T::IoAlloc)),
    ("std::env::vars", text(T::IoAlloc)),
    ("std::env::vars_os", text(T::IoAlloc)),
    ("std::ffi::OsStr::to_os_string", text(T::IoAlloc)),
    ("std::ffi::OsStr::to_owned", text(T::Transform)),
    ("std::ffi::OsStr::to_string_lossy", text(T::Transform)),
    ("std::ffi::OsString::default", text(T::EmptyOwned)),
    ("std::ffi::OsString::into_boxed_os_str", text(T::IoAlloc)),
    ("std::ffi::OsString::new", text(T::EmptyOwned)),
    ("std::ffi::OsString::push", text(T::IoAlloc)),
    ("std::fs::DirBuilder::_create", text(T::IoAlloc)),
    ("std::fs::DirEntry::file_name", text(T::IoAlloc)),
    ("std::fs::DirEntry::path", text(T::IoAlloc)),
    ("std::fs::OpenOptions::_open", text(T::IoAlloc)),
    ("std::fs::canonicalize", text(T::IoAlloc)),
    ("std::fs::read", text(T::IoAlloc)),
    ("std::fs::read_dir", text(T::IoAlloc)),
    ("std::fs::read_to_string", text(T::IoAlloc)),
    ("std::fs::write::inner", text(T::IoAlloc)),
    ("std::io::Stdin::read_line", text(T::IoAlloc)),
    ("std::io::_eprint", text(T::IoAlloc)),
    ("std::io::_print", text(T::IoAlloc)),
    ("std::io::stdin", text(T::StdioBuffer)),
    ("std::io::stdout", text(T::StdioBuffer)),
    ("std::path::Path::_with_extension", text(T::IoAlloc)),
    ("std::path::Path::_with_file_name", text(T::IoAlloc)),
    ("std::path::Path::exists", text(T::IoAlloc)),
    ("std::path::Path::into_path_buf", text(T::IoAlloc)),
    ("std::path::Path::is_dir", text(T::IoAlloc)),
    ("std::path::Path::is_file", text(T::IoAlloc)),
    ("std::path::Path::join", text(T::IoAlloc)),
    ("std::path::Path::metadata", text(T::IoAlloc)),
    ("std::path::Path::to_path_buf", text(T::IoAlloc)),
    ("std::path::Path::try_exists", text(T::IoAlloc)),
    ("std::path::PathBuf::_add_extension", text(T::IoAlloc)),
    ("std::path::PathBuf::_set_extension", text(T::IoAlloc)),
    ("std::path::PathBuf::_set_file_name", text(T::IoAlloc)),
    ("std::path::PathBuf::default", text(T::EmptyOwned)),
    ("std::path::PathBuf::from", text(T::IoAlloc)),
    ("std::path::PathBuf::new", text(T::EmptyOwned)),
    ("std::path::PathBuf::push", text(T::IoAlloc)),
    ("std::path::absolute", text(T::IoAlloc)),
    ("std::process::Child::wait_with_output", text(T::IoAlloc)),
    ("std::process::Command::output", text(T::IoAlloc)),
    ("std::process::Command::spawn", text(T::IoAlloc)),
    ("std::process::Command::status", text(T::IoAlloc)),
    ("std::sync::LazyLock::force", sync(Y::LazyForce)),
    ("std::sync::Once::call_once", sync(Y::OnceCall)),
    ("std::sync::Once::call_once_force", sync(Y::OnceCall)),
    ("std::sync::lazy_lock::LazyLock::force", sync(Y::LazyForce)),
    (
        "std::sync::mpmc::context::Context::new",
        sync(Y::ThreadHandle),
    ),
    ("std::sync::once::Once::call_once", sync(Y::OnceCall)),
    ("std::sync::once::Once::call_once_force", sync(Y::OnceCall)),
    ("std::sys::env::unix::setenv", text(T::IoAlloc)),
    ("std::sys::env::unix::unsetenv", text(T::IoAlloc)),
    ("std::sys::env::windows::getenv", text(T::IoAlloc)),
    ("std::sys::env::windows::setenv", text(T::IoAlloc)),
    ("std::sys::env::windows::unsetenv", text(T::IoAlloc)),
    ("std::sys::fs::canonicalize", text(T::IoAlloc)),
    ("std::sys::fs::copy", text(T::IoAlloc)),
    ("std::sys::fs::hard_link", text(T::IoAlloc)),
    ("std::sys::fs::metadata", text(T::IoAlloc)),
    ("std::sys::fs::read_dir", text(T::IoAlloc)),
    ("std::sys::fs::read_link", text(T::IoAlloc)),
    ("std::sys::fs::remove_dir", text(T::IoAlloc)),
    ("std::sys::fs::remove_dir_all", text(T::IoAlloc)),
    ("std::sys::fs::remove_file", text(T::IoAlloc)),
    ("std::sys::fs::rename", text(T::IoAlloc)),
    ("std::sys::fs::set_permissions", text(T::IoAlloc)),
    ("std::sys::fs::set_times", text(T::IoAlloc)),
    ("std::sys::fs::set_times_nofollow", text(T::IoAlloc)),
    ("std::sys::fs::symlink", text(T::IoAlloc)),
    ("std::sys::fs::symlink_metadata", text(T::IoAlloc)),
    ("std::sys::fs::windows::symlink_inner", text(T::IoAlloc)),
    (
        "std::sys::net::connection::socket::TcpStream::connect::inner",
        text(T::IoAlloc),
    ),
    (
        "std::sys::net::connection::socket::UdpSocket::bind::inner",
        text(T::IoAlloc),
    ),
    ("std::sys::path::unix::absolute", text(T::IoAlloc)),
    ("std::sys::path::windows::absolute", text(T::IoAlloc)),
    (
        "std::sys::process::env::CommandEnv::remove",
        text(T::IoAlloc),
    ),
    ("std::sys::process::env::CommandEnv::set", text(T::IoAlloc)),
    (
        "std::sys::process::unix::common::Command::arg",
        text(T::IoAlloc),
    ),
    (
        "std::sys::process::unix::common::Command::cwd",
        text(T::IoAlloc),
    ),
    (
        "std::sys::process::unix::common::Command::new",
        text(T::IoAlloc),
    ),
    (
        "std::sys::process::unix::common::Command::pre_exec",
        text(T::IoAlloc),
    ),
    ("std::sys::process::windows::Command::arg", text(T::IoAlloc)),
    ("std::sys::process::windows::Command::cwd", text(T::IoAlloc)),
    ("std::sys::process::windows::Command::new", text(T::IoAlloc)),
    (
        "std::sys::thread::unix::Thread::new",
        sync(Y::PthreadCreate),
    ),
    (
        "std::sys::thread_local::destructors::linux_like::register",
        text(T::IoAlloc),
    ),
    (
        "std::sys::thread_local::destructors::list::register",
        text(T::IoAlloc),
    ),
    ("std::thread::Builder::name", text(T::IoAlloc)),
    ("std::thread::Thread::new", sync(Y::ThreadHandle)),
    ("std::thread::available_parallelism", text(T::IoAlloc)),
    (
        "std::thread::spawnhook::run_spawn_hooks",
        sync(Y::SpawnHooks),
    ),
    (
        "tonic::metadata::MetadataMap::with_capacity",
        SemanticModel::HeaderMapWithCapacity,
    ),
    (
        "tonic::metadata::map::MetadataMap::with_capacity",
        SemanticModel::HeaderMapWithCapacity,
    ),
];

const _: () = assert!(
    is_sorted_by_path(EARLY_PATHS) && is_sorted_by_path(SEMANTIC_PATHS),
    "the tables of paths must stay sorted by bytes, without duplicates"
);

/// Whether the paths of `table` ascend strictly by bytes.
const fn is_sorted_by_path(table: &[(&str, SemanticModel)]) -> bool {
    let mut idx = 1;
    while idx < table.len() {
        if !precedes(table[idx - 1].0.as_bytes(), table[idx].0.as_bytes()) {
            return false;
        }
        idx += 1;
    }
    true
}

/// The model of the function that the compiler prints as `def_path`, whose normalized path is
/// `norm`, under the facts `ctx`.
pub(crate) fn semantic_model(
    def_path: &str,
    norm: &str,
    ctx: &CallTypeContext,
) -> Option<SemanticModel> {
    if let Some(model) = lookup(EARLY_PATHS, norm) {
        return Some(model);
    }
    if let Some(model) = raw_vec(norm) {
        return Some(SemanticModel::Vec(model));
    }
    if ctx.str_to_string
        || (norm.ends_with("::to_string") && (norm.contains("ToString") || norm.contains("str::")))
    {
        return Some(SemanticModel::Text(T::ToString));
    }
    if let Some(model) = lookup(SEMANTIC_PATHS, norm) {
        return Some(model);
    }
    printed_path_model(def_path, norm)
}

/// The model of `norm` in `table`.
fn lookup(table: &[(&str, SemanticModel)], norm: &str) -> Option<SemanticModel> {
    let idx = table
        .binary_search_by(|(path, _)| path.as_bytes().cmp(norm.as_bytes()))
        .ok()?;
    Some(table[idx].1)
}

/// The models that the rules of 0.1.4 match by a part of the printed path, in their order.
fn printed_path_model(def_path: &str, norm: &str) -> Option<SemanticModel> {
    let lazy_deref = (def_path.starts_with("<std::sync::LazyLock<")
        || def_path.starts_with("<std::sync::lazy_lock::LazyLock<"))
        && def_path.ends_with(" as std::ops::Deref>::deref");
    if lazy_deref {
        return Some(SemanticModel::Sync(Y::LazyForce));
    }
    if is_allocating_io(def_path, norm) {
        return Some(SemanticModel::Text(T::IoAlloc));
    }
    proc_macro(def_path, norm).map(SemanticModel::Text)
}

/// The growth of a `RawVec` or a `RawVecInner`, when the walk enters it.
fn raw_vec(norm: &str) -> Option<V> {
    let rest = norm.strip_prefix("alloc::raw_vec::RawVec")?;
    let grows = [
        "::grow_one",
        "::grow_amortized",
        "::grow_exact",
        "::reserve",
        "::reserve_exact",
        "::reserve_for_push",
        "::with_capacity_in",
        "::allocate_in",
    ]
    .iter()
    .any(|method| norm.ends_with(method));
    grows.then_some(if rest.starts_with("Inner") {
        V::RawVecInnerGrow
    } else {
        V::RawVecGrow
    })
}

/// The allocating I/O and conversion calls that the rules of 0.1.4 match by the printed path of a
/// trait method or the trait arguments of an impl.
fn is_allocating_io(def_path: &str, norm: &str) -> bool {
    ((def_path.starts_with("<std::fs::ReadDir as ")
        || def_path.starts_with("<std::env::SplitPaths<"))
        && def_path.ends_with("::next"))
        || ((def_path.starts_with("<std::io::Stdout as ")
            || def_path.starts_with("<std::io::Stderr as ")
            || def_path.starts_with("<std::io::StdoutLock<")
            || def_path.starts_with("<std::io::StderrLock<")
            || def_path.starts_with("<std::sys::stdio::windows::Stdout as ")
            || def_path.starts_with("<std::sys::stdio::windows::Stderr as "))
            && (def_path.ends_with("::write_fmt")
                || def_path.ends_with("::write")
                || def_path.ends_with("::write_all")))
        || ((def_path.starts_with("<std::fs::File as ")
            || def_path.starts_with("<&std::fs::File as ")
            || def_path.starts_with("<std::io::Stdin as ")
            || def_path.starts_with("<&std::io::Stdin as "))
            && (def_path.ends_with("::read_to_end") || def_path.ends_with("::read_to_string")))
        // The `Debug` of a `File` reads the path of its descriptor into a `PathBuf`.
        || (def_path.starts_with("<std::fs::File as ") && def_path.ends_with("::fmt"))
        || (norm == "alloc::ffi::c_str::CString::from" && def_path.contains("From<&"))
        || (def_path.starts_with("<std::ffi::OsString as ") && def_path.ends_with("::from_wide"))
        || ((def_path.starts_with("<std::env::Args as ")
            || def_path.starts_with("<std::env::ArgsOs as "))
            && def_path.ends_with("::next"))
        || def_path.contains("ToSocketAddrs>::to_socket_addrs")
        || (def_path.contains("CString::new::SpecNewImpl")
            && def_path.ends_with("::spec_new_impl"))
        || (norm == "alloc::vec::Vec::from"
            && (def_path.contains("From<&str>") || def_path.contains("From<&[")))
        || (norm == "alloc::boxed::convert::from"
            && (def_path.contains("Box<dyn ") || def_path.contains("Box<(dyn ")))
        || (matches!(norm, "std::path::from" | "alloc::string::from") && def_path.contains("Box<"))
}

/// The `proc_macro` compiler-bridge calls other than the value getters of
/// [`SEMANTIC_PATHS`]: the sysroot `proc_macro` crate ships without encoded MIR, `TokenStream::drop`
/// frees a bridge handle, and the other operations allocate and reallocate on the bridge.
fn proc_macro(def_path: &str, norm: &str) -> Option<T> {
    if !(norm.starts_with("proc_macro::")
        || def_path.starts_with("proc_macro::")
        || def_path.starts_with("<proc_macro::"))
    {
        return None;
    }
    Some(
        if norm == "proc_macro::bridge::client::TokenStream::drop"
            || (def_path.starts_with("<proc_macro::") && def_path.ends_with("::drop"))
        {
            T::ProcMacroDrop
        } else {
            T::ProcMacroBridge
        },
    )
}
