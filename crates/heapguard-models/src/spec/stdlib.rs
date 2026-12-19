//! The specs of the Layer 2 models ([`SemanticModel`]): the collections, the text types, the
//! shared owners, the one-time initializations and threads, and the allocating calls of the I/O,
//! path, environment and process modules, of `proc_macro` and of the header maps of `http` and
//! `tonic`.

use super::TyPattern::{Adt, AdtOf, Any, Array, Dyn, Param, Ref, Slice, Str};
use super::{
    Model, ModelSpec, ModelTarget, NamePattern, Platform, impl_of, impl_with, inherent, item,
};
use crate::stdlib::{
    CollectionModel as C, SemanticModel, SharedModel as S, SyncModel as Y, TextModel as T,
    VecModel as V,
};

/// The model `model`.
const fn semantic(model: SemanticModel) -> Model {
    Model::Semantic(model)
}

/// The model of `Vec`, `RawVec` or `Box` `model`.
const fn vec(model: V) -> Model {
    semantic(SemanticModel::Vec(model))
}

/// The model of another collection `model`.
const fn collection(model: C) -> Model {
    semantic(SemanticModel::Collection(model))
}

/// The model of a text type or an allocating call `model`.
const fn text(model: T) -> Model {
    semantic(SemanticModel::Text(model))
}

/// The model of a shared owner `model`.
const fn shared(model: S) -> Model {
    semantic(SemanticModel::Shared(model))
}

/// The model of a one-time initialization or of a thread `model`.
const fn sync(model: Y) -> Model {
    semantic(SemanticModel::Sync(model))
}

/// The specs of the semantic models.
pub(super) const SEMANTIC_SPECS: &[ModelSpec] = &[
    item("std::vec::Vec::new", vec(V::New)),
    item("std::vec::Vec::new_in", vec(V::New)),
    impl_of(
        "std::default::Default",
        "default",
        Adt("std::vec::Vec"),
        vec(V::New),
    ),
    item("std::vec::Vec::with_capacity", vec(V::WithCapacity)),
    item("std::vec::Vec::with_capacity_in", vec(V::WithCapacity)),
    item(
        "std::vec::Vec::push_within_capacity",
        vec(V::PushWithinCapacity),
    ),
    item("std::vec::Vec::push", vec(V::Push)),
    item("std::vec::Vec::push_mut", vec(V::Push)),
    item("std::vec::Vec::insert", vec(V::Push)),
    item("std::vec::Vec::reserve", vec(V::Reserve)),
    item("std::vec::Vec::reserve_exact", vec(V::Reserve)),
    item("std::vec::Vec::clear", vec(V::Clear)),
    item("std::vec::Vec::truncate", vec(V::Truncate)),
    item("std::vec::Vec::pop", vec(V::Pop)),
    item("std::vec::Vec::swap_remove", vec(V::Pop)),
    item("std::vec::Vec::remove", vec(V::Pop)),
    item("std::vec::Vec::extend_from_slice", vec(V::ExtendFromSlice)),
    impl_of(
        "std::iter::Extend",
        "extend",
        Adt("std::vec::Vec"),
        vec(V::Extend),
    ),
    item("std::vec::Vec::append", vec(V::Append)),
    item("std::vec::Vec::resize", vec(V::Resize)),
    item("std::vec::Vec::resize_with", vec(V::ResizeWith)),
    item("std::vec::Vec::shrink_to_fit", vec(V::Shrink)),
    item("std::vec::Vec::shrink_to", vec(V::Shrink)),
    impl_of(
        "std::clone::Clone",
        "clone",
        Adt("std::vec::Vec"),
        vec(V::Clone),
    ),
    inherent(Slice(&Any), "into_vec", vec(V::BoxedSliceIntoVec)),
    item("alloc::vec::from_elem", vec(V::FromElem)),
    item(
        "alloc::raw_vec::RawVec::with_capacity_in",
        vec(V::RawVecGrow),
    ),
    item("alloc::raw_vec::RawVec::grow_one", vec(V::RawVecGrow)),
    item("alloc::raw_vec::RawVec::reserve", vec(V::RawVecGrow)),
    item("alloc::raw_vec::RawVec::reserve_exact", vec(V::RawVecGrow)),
    item(
        "alloc::raw_vec::RawVecInner::with_capacity_in",
        vec(V::RawVecInnerGrow),
    ),
    item(
        "alloc::raw_vec::RawVecInner::grow_one",
        vec(V::RawVecInnerGrow),
    ),
    item(
        "alloc::raw_vec::RawVecInner::grow_amortized",
        vec(V::RawVecInnerGrow),
    ),
    item(
        "alloc::raw_vec::RawVecInner::grow_exact",
        vec(V::RawVecInnerGrow),
    ),
    item(
        "alloc::raw_vec::RawVecInner::reserve",
        vec(V::RawVecInnerGrow),
    ),
    item(
        "alloc::raw_vec::RawVecInner::reserve_exact",
        vec(V::RawVecInnerGrow),
    ),
    item("std::boxed::Box::new", vec(V::BoxNew)),
    item("std::boxed::Box::new_in", vec(V::BoxNew)),
    item("std::boxed::Box::new_uninit", vec(V::BoxNew)),
    item("std::boxed::Box::new_uninit_in", vec(V::BoxNew)),
    item("std::boxed::Box::new_zeroed", vec(V::BoxNew)),
    item("std::boxed::Box::new_zeroed_in", vec(V::BoxNew)),
    item("std::boxed::Box::try_new", vec(V::BoxNew)),
    item("std::boxed::Box::try_new_uninit_in", vec(V::BoxNew)),
    // The clones of a box of a sized element or of a slice, whose first type argument is the
    // element; a box of `str`, `OsStr`, `Path` or `CStr` copies its bytes in its body.
    impl_of(
        "std::clone::Clone",
        "clone",
        AdtOf("std::boxed::Box", &Param),
        vec(V::BoxClone),
    ),
    impl_of(
        "std::clone::Clone",
        "clone",
        AdtOf("std::boxed::Box", &Slice(&Param)),
        vec(V::BoxClone),
    ),
    item("std::string::String::new", text(T::StringNew)),
    impl_of(
        "std::default::Default",
        "default",
        Adt("std::string::String"),
        text(T::StringNew),
    ),
    item(
        "std::string::String::with_capacity",
        text(T::StringWithCapacity),
    ),
    item("std::string::String::push", text(T::StringPush)),
    item("std::string::String::push_str", text(T::StringPushStr)),
    item("std::string::String::reserve", text(T::StringReserve)),
    item("std::string::String::reserve_exact", text(T::StringReserve)),
    item("std::string::String::try_reserve", text(T::StringReserve)),
    item(
        "std::string::String::try_reserve_exact",
        text(T::StringReserve),
    ),
    item("std::string::String::clear", vec(V::Clear)),
    item("std::string::String::truncate", vec(V::Truncate)),
    inherent(Str, "repeat", text(T::Repeat)),
    inherent(Str, "replace", text(T::Repeat)),
    impl_of(
        "std::clone::Clone",
        "clone",
        Adt("std::string::String"),
        text(T::StringClone),
    ),
    impl_of(
        "std::clone::Clone",
        "clone_from",
        Adt("std::string::String"),
        text(T::StringClone),
    ),
    impl_of(
        "std::borrow::ToOwned",
        "to_owned",
        Str,
        text(T::StringClone),
    ),
    impl_of(
        "std::convert::From",
        "from",
        Adt("std::string::String"),
        text(T::StringFrom),
    ),
    item("std::fmt::format", text(T::Format)),
    item("std::fmt::format::format_inner", text(T::Format)),
    item("std::string::ToString::to_string", text(T::ToString)),
    impl_of("std::string::ToString", "to_string", Str, text(T::ToString)),
    impl_of(
        "std::clone::Clone",
        "clone",
        Adt("std::sync::Arc"),
        shared(S::ArcClone),
    ),
    impl_of(
        "std::clone::Clone",
        "clone",
        Adt("std::rc::Rc"),
        shared(S::RcClone),
    ),
    item("std::sync::Arc::new", shared(S::ArcNew)),
    item("std::rc::Rc::new", shared(S::RcNew)),
    item("std::sync::Arc::make_mut", shared(S::MakeMut)),
    item("std::rc::Rc::make_mut", shared(S::MakeMut)),
    item("std::borrow::Cow::to_mut", shared(S::CowToMut)),
    item("std::borrow::Cow::into_owned", shared(S::CowIntoOwned)),
    item("std::sync::Once::call_once", sync(Y::OnceCall)),
    item("std::sync::Once::call_once_force", sync(Y::OnceCall)),
    item("std::sync::LazyLock::force", sync(Y::LazyForce)),
    impl_of(
        "std::ops::Deref",
        "deref",
        Adt("std::sync::LazyLock"),
        sync(Y::LazyForce),
    ),
    item("std::thread::Thread::new", sync(Y::ThreadHandle)),
    item(
        "std::sync::mpmc::context::Context::new",
        sync(Y::ThreadHandle),
    ),
    item(
        "std::thread::spawnhook::run_spawn_hooks",
        sync(Y::SpawnHooks),
    ),
    item(
        "std::sys::thread::unix::Thread::new",
        sync(Y::PthreadCreate),
    )
    .on(Platform::Unix),
    item("std::collections::VecDeque::new", collection(C::DequeNew)),
    impl_of(
        "std::default::Default",
        "default",
        Adt("std::collections::VecDeque"),
        collection(C::DequeNew),
    ),
    item(
        "std::collections::VecDeque::with_capacity",
        collection(C::DequeWithCapacity),
    ),
    item(
        "std::collections::VecDeque::with_capacity_in",
        collection(C::DequeWithCapacity),
    ),
    item(
        "std::collections::VecDeque::push_back",
        collection(C::DequePush),
    ),
    item(
        "std::collections::VecDeque::push_front",
        collection(C::DequePush),
    ),
    item(
        "std::collections::VecDeque::reserve",
        collection(C::DequeReserve),
    ),
    item(
        "std::collections::VecDeque::reserve_exact",
        collection(C::DequeReserve),
    ),
    item("std::collections::VecDeque::clear", vec(V::Clear)),
    item("std::collections::VecDeque::truncate", vec(V::Truncate)),
    item("std::collections::VecDeque::pop_front", vec(V::Pop)),
    item("std::collections::VecDeque::pop_back", vec(V::Pop)),
    item("std::collections::VecDeque::shrink_to_fit", vec(V::Shrink)),
    item("std::collections::VecDeque::shrink_to", vec(V::Shrink)),
    item("std::collections::BTreeMap::new", collection(C::BTreeNew)),
    impl_of(
        "std::default::Default",
        "default",
        Adt("std::collections::BTreeMap"),
        collection(C::BTreeNew),
    ),
    item("std::collections::BTreeSet::new", collection(C::BTreeNew)),
    impl_of(
        "std::default::Default",
        "default",
        Adt("std::collections::BTreeSet"),
        collection(C::BTreeNew),
    ),
    item("std::collections::BinaryHeap::new", collection(C::BTreeNew)),
    impl_of(
        "std::default::Default",
        "default",
        Adt("std::collections::BinaryHeap"),
        collection(C::BTreeNew),
    ),
    item(
        "std::collections::BTreeMap::insert",
        collection(C::BTreeInsert),
    ),
    item(
        "std::collections::BTreeSet::insert",
        collection(C::BTreeInsert),
    ),
    item("std::collections::HashMap::new", collection(C::HashMapNew)),
    impl_of(
        "std::default::Default",
        "default",
        Adt("std::collections::HashMap"),
        collection(C::HashMapNew),
    ),
    item(
        "std::collections::HashMap::with_hasher",
        collection(C::HashMapNew),
    ),
    item(
        "std::collections::HashMap::with_capacity",
        collection(C::HashMapWithCapacity),
    ),
    item(
        "std::collections::HashMap::with_capacity_and_hasher",
        collection(C::HashMapWithCapacity),
    ),
    item(
        "std::collections::HashMap::reserve",
        collection(C::HashMapReserve),
    ),
    item(
        "std::collections::HashMap::insert",
        collection(C::HashMapInsert),
    ),
    item("std::collections::HashMap::clear", vec(V::Clear)),
    item("std::collections::HashSet::new", collection(C::HashMapNew)),
    impl_of(
        "std::default::Default",
        "default",
        Adt("std::collections::HashSet"),
        collection(C::HashMapNew),
    ),
    item(
        "std::collections::HashSet::with_hasher",
        collection(C::HashMapNew),
    ),
    item(
        "std::collections::HashSet::with_capacity",
        collection(C::HashMapWithCapacity),
    ),
    item(
        "std::collections::HashSet::with_capacity_and_hasher",
        collection(C::HashMapWithCapacity),
    ),
    item(
        "std::collections::HashSet::reserve",
        collection(C::HashMapReserve),
    ),
    item(
        "std::collections::HashSet::insert",
        collection(C::HashMapInsert),
    ),
    item("std::collections::HashSet::clear", vec(V::Clear)),
    item(
        "hashbrown::raw::RawTableInner::find_inner",
        collection(C::HashTableProbe),
    ),
    item(
        "hashbrown::raw::RawTableInner::find_or_find_insert_index_inner",
        collection(C::HashTableProbe),
    ),
    // `hashbrown` before 0.15.
    item(
        "hashbrown::raw::RawTableInner::find_or_find_insert_slot_inner",
        collection(C::HashTableProbe),
    )
    .optional(),
    item(
        "hashbrown::raw::Fallibility::capacity_overflow",
        collection(C::HashTableError),
    ),
    item(
        "hashbrown::raw::Fallibility::alloc_err",
        collection(C::HashTableError),
    ),
    item(
        "hashbrown::raw::RawTableInner::reserve_rehash_inner",
        collection(C::HashTableReserveRehash),
    ),
    item(
        "hashbrown::raw::RawTableInner::resize_inner",
        collection(C::HashTableResize),
    ),
    item(
        "hashbrown::raw::RawTableInner::rehash_in_place",
        collection(C::HashTableRehashInPlace),
    ),
    impl_of(
        "std::iter::Iterator",
        "collect",
        Any,
        collection(C::IterCollect),
    ),
    impl_of(
        "std::iter::FromIterator",
        "from_iter",
        Adt("std::vec::Vec"),
        collection(C::VecFromIter),
    ),
    impl_of(
        "std::iter::FromIterator",
        "from_iter",
        Adt("std::string::String"),
        collection(C::FromIter),
    ),
    impl_of(
        "std::iter::FromIterator",
        "from_iter",
        Adt("std::collections::HashMap"),
        collection(C::FromIter),
    ),
    inherent(Slice(&Any), "to_vec", collection(C::SliceToVec)),
    impl_of(
        "std::borrow::ToOwned",
        "to_owned",
        Slice(&Any),
        collection(C::SliceToVec),
    ),
    item(
        "http::HeaderMap::with_capacity",
        semantic(SemanticModel::HeaderMapWithCapacity),
    ),
    item(
        "tonic::metadata::MetadataMap::with_capacity",
        semantic(SemanticModel::HeaderMapWithCapacity),
    ),
    inherent(Str, "to_lowercase", text(T::Transform)),
    inherent(Str, "to_uppercase", text(T::Transform)),
    inherent(Str, "to_ascii_lowercase", text(T::Transform)),
    inherent(Str, "to_ascii_uppercase", text(T::Transform)),
    inherent(Str, "replacen", text(T::Transform)),
    item("std::string::String::from_utf8_lossy", text(T::Transform)),
    item(
        "std::string::String::from_utf8_lossy_owned",
        text(T::Transform),
    ),
    item("std::string::String::from_utf16", text(T::Transform)),
    item("std::string::String::from_utf16_lossy", text(T::Transform)),
    inherent(
        Adt("core::wtf8::Wtf8"),
        "to_string_lossy",
        text(T::Transform),
    ),
    inherent(Adt("core::wtf8::Wtf8"), "into_arc", text(T::Transform)),
    inherent(Adt("core::wtf8::Wtf8"), "into_rc", text(T::Transform)),
    inherent(Adt("std::ffi::CStr"), "to_string_lossy", text(T::Transform)),
    impl_of(
        "std::borrow::ToOwned",
        "to_owned",
        Adt("std::ffi::CStr"),
        text(T::Transform),
    ),
    impl_of(
        "std::borrow::ToOwned",
        "to_owned",
        Adt("std::ffi::OsStr"),
        text(T::Transform),
    ),
    item("std::ffi::OsStr::to_string_lossy", text(T::Transform)),
    inherent(Adt("core::wtf8::Wtf8"), "to_owned", text(T::Transform)),
    inherent(Adt("core::wtf8::Wtf8"), "clone_into", text(T::Transform)),
    item("alloc::io::error::custom_owner_from_box", text(T::IoAlloc)),
    item("std::fs::read", text(T::IoAlloc)),
    item("std::fs::read_to_string", text(T::IoAlloc)),
    item("std::fs::read_dir", text(T::IoAlloc)),
    item("std::fs::write::inner", text(T::IoAlloc)),
    item("std::fs::canonicalize", text(T::IoAlloc)),
    item("std::fs::DirEntry::path", text(T::IoAlloc)),
    item("std::fs::DirBuilder::_create", text(T::IoAlloc)),
    item("std::fs::OpenOptions::_open", text(T::IoAlloc)),
    item("std::sys::fs::metadata", text(T::IoAlloc)),
    item("std::sys::fs::symlink_metadata", text(T::IoAlloc)),
    item("std::sys::fs::rename", text(T::IoAlloc)),
    item("std::sys::fs::read_dir", text(T::IoAlloc)),
    item("std::sys::fs::canonicalize", text(T::IoAlloc)),
    item("std::sys::fs::remove_dir_all", text(T::IoAlloc)),
    item("std::sys::fs::remove_dir", text(T::IoAlloc)),
    item("std::sys::fs::remove_file", text(T::IoAlloc)),
    item("std::sys::fs::read_link", text(T::IoAlloc)),
    item("std::sys::fs::set_times", text(T::IoAlloc)),
    item("std::sys::fs::set_times_nofollow", text(T::IoAlloc)),
    item("std::sys::fs::windows::symlink_inner", text(T::IoAlloc)).on(Platform::Windows),
    item("std::sys::path::windows::absolute", text(T::IoAlloc)).on(Platform::Windows),
    item("std::sys::path::unix_like::absolute", text(T::IoAlloc)).on(Platform::Unix),
    item("std::path::absolute", text(T::IoAlloc)),
    impl_of(
        "std::convert::From",
        "from",
        Adt("std::path::PathBuf"),
        text(T::IoAlloc),
    ),
    item("std::path::PathBuf::push", text(T::IoAlloc)),
    item("std::path::PathBuf::_add_extension", text(T::IoAlloc)),
    item("std::path::PathBuf::_set_extension", text(T::IoAlloc)),
    item("std::path::PathBuf::_set_file_name", text(T::IoAlloc)),
    item("std::path::Path::to_path_buf", text(T::IoAlloc)),
    item("std::path::Path::into_path_buf", text(T::IoAlloc)),
    item("std::path::Path::join", text(T::IoAlloc)),
    item("std::path::Path::_with_extension", text(T::IoAlloc)),
    item("std::path::Path::_with_file_name", text(T::IoAlloc)),
    item("std::path::Path::is_file", text(T::IoAlloc)),
    item("std::path::Path::is_dir", text(T::IoAlloc)),
    item("std::path::Path::exists", text(T::IoAlloc)),
    item("std::path::Path::try_exists", text(T::IoAlloc)),
    item("std::path::Path::metadata", text(T::IoAlloc)),
    item("std::env::current_exe", text(T::IoAlloc)),
    item("std::env::current_dir", text(T::IoAlloc)),
    item("std::env::temp_dir", text(T::IoAlloc)),
    item("std::env::home_dir", text(T::IoAlloc)),
    item("std::env::var", text(T::IoAlloc)),
    item("std::env::var_os", text(T::IoAlloc)),
    item("std::env::args", text(T::IoAlloc)),
    item("std::env::args_os", text(T::IoAlloc)),
    item("std::env::vars", text(T::IoAlloc)),
    item("std::env::vars_os", text(T::IoAlloc)),
    item("std::backtrace::Backtrace::capture", text(T::IoAlloc)),
    item("std::backtrace::Backtrace::force_capture", text(T::IoAlloc)),
    item("std::process::Command::spawn", text(T::IoAlloc)),
    item("std::process::Command::output", text(T::IoAlloc)),
    item("std::process::Command::status", text(T::IoAlloc)),
    item("std::process::Child::wait_with_output", text(T::IoAlloc)),
    item("std::thread::Builder::name", text(T::IoAlloc)),
    item("std::sys::process::windows::Command::new", text(T::IoAlloc)).on(Platform::Windows),
    item("std::sys::process::windows::Command::arg", text(T::IoAlloc)).on(Platform::Windows),
    item("std::sys::process::windows::Command::cwd", text(T::IoAlloc)).on(Platform::Windows),
    item(
        "std::sys::process::unix::common::Command::new",
        text(T::IoAlloc),
    )
    .on(Platform::Unix),
    item(
        "std::sys::process::unix::common::Command::arg",
        text(T::IoAlloc),
    )
    .on(Platform::Unix),
    item(
        "std::sys::process::unix::common::Command::cwd",
        text(T::IoAlloc),
    )
    .on(Platform::Unix),
    item("std::sys::process::env::CommandEnv::set", text(T::IoAlloc)),
    item(
        "std::sys::process::env::CommandEnv::remove",
        text(T::IoAlloc),
    ),
    item("std::fs::DirEntry::file_name", text(T::IoAlloc)),
    item("std::sys::fs::copy", text(T::IoAlloc)),
    item("std::sys::env::windows::getenv", text(T::IoAlloc)).on(Platform::Windows),
    item("std::sys::env::windows::setenv", text(T::IoAlloc)).on(Platform::Windows),
    item("std::sys::env::windows::unsetenv", text(T::IoAlloc)).on(Platform::Windows),
    item("std::sys::env::unix::setenv", text(T::IoAlloc)).on(Platform::Unix),
    item("std::sys::env::unix::unsetenv", text(T::IoAlloc)).on(Platform::Unix),
    item("std::sys::fs::symlink", text(T::IoAlloc)),
    item("std::sys::fs::hard_link", text(T::IoAlloc)),
    item("std::sys::fs::set_permissions", text(T::IoAlloc)),
    item("std::thread::available_parallelism", text(T::IoAlloc)),
    item(
        "std::sys::process::unix::common::Command::pre_exec",
        text(T::IoAlloc),
    )
    .on(Platform::Unix),
    item("std::io::Stdin::read_line", text(T::IoAlloc)),
    item(
        "std::sys::net::connection::socket::TcpStream::connect::inner",
        text(T::IoAlloc),
    )
    .on(Platform::NotWasm),
    item(
        "std::sys::net::connection::socket::UdpSocket::bind::inner",
        text(T::IoAlloc),
    )
    .on(Platform::NotWasm),
    item(
        "std::sys::thread_local::destructors::list::register",
        text(T::IoAlloc),
    )
    .on(Platform::NotWasm),
    item(
        "std::sys::thread_local::destructors::linux_like::register",
        text(T::IoAlloc),
    )
    .on(Platform::Linux),
    item("std::ffi::OsString::push", text(T::IoAlloc)),
    item("std::ffi::OsString::into_boxed_os_str", text(T::IoAlloc)),
    item("std::ffi::OsStr::to_os_string", text(T::IoAlloc)),
    item("std::io::_print", text(T::IoAlloc)),
    item("std::io::_eprint", text(T::IoAlloc)),
    item("std::ffi::CString::new", text(T::IoAlloc)),
    impl_of(
        "std::default::Default",
        "default",
        Adt("std::ffi::CString"),
        text(T::IoAlloc),
    ),
    item("std::ffi::CString::from_vec_unchecked", text(T::IoAlloc)),
    item(
        "std::ffi::CString::from_vec_with_nul_unchecked",
        text(T::IoAlloc),
    ),
    item("std::io::stdin", text(T::StdioBuffer)),
    item("std::io::stdout", text(T::StdioBuffer)),
    item("std::path::PathBuf::new", text(T::EmptyOwned)),
    impl_of(
        "std::default::Default",
        "default",
        Adt("std::path::PathBuf"),
        text(T::EmptyOwned),
    ),
    item("std::ffi::OsString::new", text(T::EmptyOwned)),
    impl_of(
        "std::default::Default",
        "default",
        Adt("std::ffi::OsString"),
        text(T::EmptyOwned),
    ),
    item("proc_macro::is_available", text(T::ProcMacroValue)),
    item("proc_macro::Punct::new", text(T::ProcMacroValue)),
    item("proc_macro::Punct::as_char", text(T::ProcMacroValue)),
    item("proc_macro::Punct::spacing", text(T::ProcMacroValue)),
    item("proc_macro::Punct::span", text(T::ProcMacroValue)),
    item("proc_macro::Punct::set_span", text(T::ProcMacroValue)),
    item("proc_macro::Group::delimiter", text(T::ProcMacroValue)),
    item("proc_macro::Group::span", text(T::ProcMacroValue)),
    item("proc_macro::Group::span_open", text(T::ProcMacroValue)),
    item("proc_macro::Group::span_close", text(T::ProcMacroValue)),
    item("proc_macro::Group::set_span", text(T::ProcMacroValue)),
    item("proc_macro::Ident::span", text(T::ProcMacroValue)),
    item("proc_macro::Ident::set_span", text(T::ProcMacroValue)),
    item("proc_macro::Literal::span", text(T::ProcMacroValue)),
    item("proc_macro::Literal::set_span", text(T::ProcMacroValue)),
    item("proc_macro::TokenStream::new", text(T::ProcMacroValue)),
    item("proc_macro::TokenStream::is_empty", text(T::ProcMacroValue)),
    ModelSpec::new(
        ModelTarget::Named {
            scope: "proc_macro",
            name: NamePattern::Exact("drop"),
        },
        text(T::ProcMacroDrop),
    ),
    ModelSpec::new(ModelTarget::Crate("proc_macro"), text(T::ProcMacroBridge)),
    impl_of(
        "std::iter::Iterator",
        "next",
        Adt("std::fs::ReadDir"),
        text(T::IoAlloc),
    ),
    impl_of(
        "std::iter::Iterator",
        "next",
        Adt("std::env::SplitPaths"),
        text(T::IoAlloc),
    ),
    impl_of(
        "std::io::Write",
        "write_fmt",
        Adt("std::io::Stdout"),
        text(T::IoAlloc),
    ),
    impl_of(
        "std::io::Write",
        "write",
        Adt("std::io::Stdout"),
        text(T::IoAlloc),
    ),
    impl_of(
        "std::io::Write",
        "write_all",
        Adt("std::io::Stdout"),
        text(T::IoAlloc),
    ),
    impl_of(
        "std::io::Write",
        "write_fmt",
        Adt("std::io::Stderr"),
        text(T::IoAlloc),
    ),
    impl_of(
        "std::io::Write",
        "write",
        Adt("std::io::Stderr"),
        text(T::IoAlloc),
    ),
    impl_of(
        "std::io::Write",
        "write_all",
        Adt("std::io::Stderr"),
        text(T::IoAlloc),
    ),
    impl_of(
        "std::io::Write",
        "write_fmt",
        Adt("std::io::StdoutLock"),
        text(T::IoAlloc),
    ),
    impl_of(
        "std::io::Write",
        "write",
        Adt("std::io::StdoutLock"),
        text(T::IoAlloc),
    ),
    impl_of(
        "std::io::Write",
        "write_all",
        Adt("std::io::StdoutLock"),
        text(T::IoAlloc),
    ),
    impl_of(
        "std::io::Write",
        "write_fmt",
        Adt("std::io::StderrLock"),
        text(T::IoAlloc),
    ),
    impl_of(
        "std::io::Write",
        "write",
        Adt("std::io::StderrLock"),
        text(T::IoAlloc),
    ),
    impl_of(
        "std::io::Write",
        "write_all",
        Adt("std::io::StderrLock"),
        text(T::IoAlloc),
    ),
    impl_of(
        "std::io::Write",
        "write_fmt",
        Adt("std::sys::stdio::windows::Stdout"),
        text(T::IoAlloc),
    )
    .on(Platform::Windows),
    impl_of(
        "std::io::Write",
        "write",
        Adt("std::sys::stdio::windows::Stdout"),
        text(T::IoAlloc),
    )
    .on(Platform::Windows),
    impl_of(
        "std::io::Write",
        "write_all",
        Adt("std::sys::stdio::windows::Stdout"),
        text(T::IoAlloc),
    )
    .on(Platform::Windows),
    impl_of(
        "std::io::Write",
        "write_fmt",
        Adt("std::sys::stdio::windows::Stderr"),
        text(T::IoAlloc),
    )
    .on(Platform::Windows),
    impl_of(
        "std::io::Write",
        "write",
        Adt("std::sys::stdio::windows::Stderr"),
        text(T::IoAlloc),
    )
    .on(Platform::Windows),
    impl_of(
        "std::io::Write",
        "write_all",
        Adt("std::sys::stdio::windows::Stderr"),
        text(T::IoAlloc),
    )
    .on(Platform::Windows),
    impl_of(
        "std::io::Read",
        "read_to_end",
        Adt("std::fs::File"),
        text(T::IoAlloc),
    ),
    impl_of(
        "std::io::Read",
        "read_to_string",
        Adt("std::fs::File"),
        text(T::IoAlloc),
    ),
    impl_of(
        "std::io::Read",
        "read_to_end",
        Ref(&Adt("std::fs::File")),
        text(T::IoAlloc),
    ),
    impl_of(
        "std::io::Read",
        "read_to_string",
        Ref(&Adt("std::fs::File")),
        text(T::IoAlloc),
    ),
    impl_of(
        "std::io::Read",
        "read_to_end",
        Adt("std::io::Stdin"),
        text(T::IoAlloc),
    ),
    impl_of(
        "std::io::Read",
        "read_to_string",
        Adt("std::io::Stdin"),
        text(T::IoAlloc),
    ),
    impl_of(
        "std::io::Read",
        "read_to_end",
        Ref(&Adt("std::io::Stdin")),
        text(T::IoAlloc),
    ),
    impl_of(
        "std::io::Read",
        "read_to_string",
        Ref(&Adt("std::io::Stdin")),
        text(T::IoAlloc),
    ),
    impl_of(
        "std::fmt::Debug",
        "fmt",
        Adt("std::fs::File"),
        text(T::IoAlloc),
    ),
    impl_with(
        "std::convert::From",
        "from",
        Adt("std::ffi::CString"),
        &[Ref(&Any)],
        text(T::IoAlloc),
    ),
    impl_of(
        "std::os::windows::ffi::OsStringExt",
        "from_wide",
        Adt("std::ffi::OsString"),
        text(T::IoAlloc),
    )
    .on(Platform::Windows),
    impl_of(
        "std::iter::Iterator",
        "next",
        Adt("std::env::Args"),
        text(T::IoAlloc),
    ),
    impl_of(
        "std::iter::Iterator",
        "next",
        Adt("std::env::ArgsOs"),
        text(T::IoAlloc),
    ),
    impl_of(
        "std::net::ToSocketAddrs",
        "to_socket_addrs",
        Any,
        text(T::IoAlloc),
    ),
    impl_of(
        "std::ffi::CString::new::SpecNewImpl",
        "spec_new_impl",
        Any,
        text(T::IoAlloc),
    ),
    impl_with(
        "std::convert::From",
        "from",
        Adt("std::vec::Vec"),
        &[Ref(&Str)],
        text(T::IoAlloc),
    ),
    impl_with(
        "std::convert::From",
        "from",
        Adt("std::vec::Vec"),
        &[Ref(&Slice(&Any))],
        text(T::IoAlloc),
    ),
    impl_with(
        "std::convert::From",
        "from",
        Adt("std::vec::Vec"),
        &[Ref(&Array(&Any))],
        text(T::IoAlloc),
    ),
    impl_of(
        "std::convert::From",
        "from",
        AdtOf("std::boxed::Box", &Dyn("std::error::Error")),
        text(T::IoAlloc),
    ),
    impl_of(
        "std::convert::From",
        "from",
        AdtOf("std::boxed::Box", &Adt("std::path::Path")),
        text(T::IoAlloc),
    ),
    impl_with(
        "std::convert::From",
        "from",
        AdtOf("std::boxed::Box", &Str),
        &[Adt("std::string::String")],
        text(T::IoAlloc),
    ),
];
