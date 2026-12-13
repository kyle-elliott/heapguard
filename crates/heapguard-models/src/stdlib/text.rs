//! The models of `String`, `str` and the allocating calls of the I/O, path, environment and process modules.

use super::{CollectionOp, Query, SemanticModelSummary};
use crate::effects::{EffectSummary, HeapEffects};
use crate::types::{AbstractCount, AbstractPredicate, AbstractSize, AllocationKind};

impl Query<'_> {
    /// `String` constructors, growth and conversions.
    pub(super) fn string(&self) -> Option<SemanticModelSummary> {
        if matches!(
            self.norm,
            "alloc::string::String::new" | "alloc::string::String::default"
        ) {
            return Some(self.free(CollectionOp::StringNew));
        }

        if self.norm == "alloc::string::String::with_capacity" {
            return Some(self.with_capacity(
                CollectionOp::StringWithCapacity,
                false,
                Some(AbstractSize::Exact(1)),
                &["Vec::with_capacity", "allocator::allocate"],
            ));
        }

        if matches!(
            self.norm,
            "alloc::string::String::push" | "alloc::string::String::push_str"
        ) {
            let op = if self.norm.ends_with("push_str") {
                CollectionOp::StringPushStr
            } else {
                CollectionOp::StringPush
            };
            return Some(
                self.conditional_grow(
                    op,
                    AbstractSize::Unknown,
                    AbstractPredicate::CapacityExhausted,
                )
                .via(&["Vec::reserve", "RawVec::grow_one", "allocator::allocate"]),
            );
        }

        if matches!(
            self.norm,
            "alloc::string::String::reserve"
                | "alloc::string::String::reserve_exact"
                | "alloc::string::String::try_reserve"
                | "alloc::string::String::try_reserve_exact"
        ) {
            return Some(self.reserve(
                CollectionOp::StringReserve,
                false,
                Some(AbstractSize::Unknown),
                &["Vec::reserve", "allocator::allocate"],
            ));
        }

        if self.norm == "alloc::string::String::clear"
            || self.norm == "alloc::string::String::truncate"
        {
            return Some(self.free(CollectionOp::StringClear));
        }

        if matches!(
            self.norm,
            "alloc::str::repeat" | "str::repeat" | "alloc::str::replace" | "str::replace"
        ) {
            return Some(
                self.conditional_alloc(
                    CollectionOp::StringRepeat,
                    AbstractSize::Unknown,
                    AbstractPredicate::InputDependent,
                )
                .via(&["String::with_capacity", "allocator::allocate"]),
            );
        }

        if matches!(
            self.norm,
            "alloc::string::String::clone"
                | "alloc::string::String::clone_from"
                | "alloc::string::String::from"
                | "str::to_owned"
                | "alloc::str::to_owned"
                | "alloc::str::ToOwned::to_owned"
        ) {
            if self.norm == "alloc::string::String::from" && self.ctx.zero_alloc_buffer_move {
                return Some(self.free(CollectionOp::StringClone));
            }
            return Some(
                self.conditional_alloc(
                    CollectionOp::StringClone,
                    AbstractSize::Unknown,
                    AbstractPredicate::NonEmptyInput,
                )
                .via(&["Vec::clone", "allocator::allocate"]),
            );
        }

        if matches!(self.norm, "alloc::fmt::format" | "alloc::fmt::format_inner") {
            return Some(
                self.conditional_alloc(
                    CollectionOp::Format,
                    AbstractSize::Unknown,
                    AbstractPredicate::InputDependent,
                )
                .implementation_specific()
                .via(&[
                    "alloc::fmt::format",
                    "String::push_str",
                    "allocator::allocate",
                ]),
            );
        }

        if self.ctx.str_to_string
            || (self.norm.ends_with("::to_string")
                && (self.norm.contains("ToString") || self.norm.contains("str::")))
        {
            return Some(
                self.conditional_alloc(
                    CollectionOp::ToString,
                    AbstractSize::Unknown,
                    AbstractPredicate::InputDependent,
                )
                .implementation_specific()
                .via(&["String::from", "allocator::allocate"]),
            );
        }

        None
    }

    /// Allocating `str`, `String`, `Wtf8` and `CStr` transformations, and the allocating I/O,
    /// path, environment and process calls.
    pub(super) fn text(&self) -> Option<SemanticModelSummary> {
        if matches!(
            self.norm,
            "alloc::str::to_lowercase"
                | "alloc::str::to_uppercase"
                | "alloc::str::to_ascii_lowercase"
                | "alloc::str::to_ascii_uppercase"
                | "alloc::str::replacen"
                | "alloc::string::String::from_utf8_lossy"
                | "alloc::string::String::from_utf8_lossy_owned"
                | "alloc::string::String::from_utf16"
                | "alloc::string::String::from_utf16_lossy"
                | "alloc::wtf8::to_string_lossy"
                | "alloc::wtf8::to_owned"
                | "alloc::wtf8::into_arc"
                | "alloc::wtf8::into_rc"
                | "alloc::wtf8::clone_into"
                | "alloc::ffi::c_str::to_string_lossy"
                | "alloc::ffi::c_str::to_owned"
                | "std::ffi::OsStr::to_owned"
                | "std::ffi::OsStr::to_string_lossy"
        ) {
            return Some(
                self.conditional_grow(
                    CollectionOp::ToString,
                    AbstractSize::Unknown,
                    AbstractPredicate::InputDependent,
                )
                .via(&["String::with_capacity", "allocator::allocate"]),
            );
        }

        if matches!(
            self.norm,
            "std::io::error::Error::new"
                | "std::io::Error::new"
                | "alloc::io::error::custom_owner_from_box"
                | "std::io::error::custom_owner_from_box"
                | "std::fs::read"
                | "std::fs::read_to_string"
                | "std::fs::read_dir"
                | "std::fs::write::inner"
                | "std::fs::canonicalize"
                | "std::fs::DirEntry::path"
                | "std::fs::DirBuilder::_create"
                | "std::fs::OpenOptions::_open"
                | "std::sys::fs::metadata"
                | "std::sys::fs::symlink_metadata"
                | "std::sys::fs::rename"
                | "std::sys::fs::read_dir"
                | "std::sys::fs::canonicalize"
                | "std::sys::fs::remove_dir_all"
                | "std::sys::fs::remove_dir"
                | "std::sys::fs::remove_file"
                | "std::sys::fs::read_link"
                | "std::sys::fs::set_times"
                | "std::sys::fs::set_times_nofollow"
                | "std::sys::fs::windows::symlink_inner"
                | "std::sys::path::windows::absolute"
                | "std::sys::path::unix::absolute"
                | "std::path::absolute"
                | "std::path::PathBuf::from"
                | "std::path::PathBuf::push"
                | "std::path::PathBuf::_add_extension"
                | "std::path::PathBuf::_set_extension"
                | "std::path::PathBuf::_set_file_name"
                | "std::path::Path::to_path_buf"
                | "std::path::Path::into_path_buf"
                | "std::path::Path::join"
                | "std::path::Path::_with_extension"
                | "std::path::Path::_with_file_name"
                | "std::path::Path::is_file"
                | "std::path::Path::is_dir"
                | "std::path::Path::exists"
                | "std::path::Path::try_exists"
                | "std::path::Path::metadata"
                | "std::env::current_exe"
                | "std::env::current_dir"
                | "std::env::temp_dir"
                | "std::env::home_dir"
                | "std::env::var"
                | "std::env::var_os"
                | "std::env::args"
                | "std::env::args_os"
                | "std::env::vars_os"
                | "std::backtrace::Backtrace::capture"
                | "std::backtrace::Backtrace::force_capture"
                | "std::process::Command::spawn"
                | "std::process::Command::output"
                | "std::process::Command::status"
                | "std::process::Child::wait_with_output"
                | "std::thread::Builder::name"
                | "std::sys::process::windows::Command::new"
                | "std::sys::process::windows::Command::arg"
                | "std::sys::process::windows::Command::cwd"
                | "std::sys::process::windows::Command::stdin"
                | "std::sys::process::windows::Command::stdout"
                | "std::sys::process::windows::Command::stderr"
                | "std::sys::process::unix::common::Command::new"
                | "std::sys::process::unix::common::Command::arg"
                | "std::sys::process::unix::common::Command::cwd"
                | "std::sys::process::env::CommandEnv::set"
                | "std::sys::process::env::CommandEnv::remove"
                | "std::fs::DirEntry::file_name"
                | "std::sys::fs::copy"
                | "std::sys::env::windows::getenv"
                | "std::sys::env::windows::setenv"
                | "std::sys::env::windows::unsetenv"
                | "std::sys::net::connection::socket::TcpStream::connect::inner"
                | "std::sys::net::connection::socket::UdpSocket::bind::inner"
                | "std::sys::thread_local::destructors::list::register"
                | "std::sys::thread_local::destructors::linux_like::register"
                | "std::ffi::OsString::push"
                | "std::ffi::OsString::into_boxed_os_str"
                | "std::ffi::OsStr::to_os_string"
                | "std::io::_print"
                | "std::io::_eprint"
                | "std::io::stdio::_print"
                | "std::io::stdio::_eprint"
                | "std::ffi::CString::new"
                | "alloc::ffi::c_str::CString::new"
        ) || (self.def_path.starts_with("<std::fs::ReadDir as ")
            && self.def_path.ends_with("::next"))
            || ((self.def_path.starts_with("<std::io::Stdout as ")
                || self.def_path.starts_with("<std::io::Stderr as ")
                || self.def_path.starts_with("<std::io::StdoutLock<")
                || self.def_path.starts_with("<std::io::StderrLock<")
                || self
                    .def_path
                    .starts_with("<std::sys::stdio::windows::Stdout as ")
                || self
                    .def_path
                    .starts_with("<std::sys::stdio::windows::Stderr as "))
                && (self.def_path.ends_with("::write_fmt")
                    || self.def_path.ends_with("::write")
                    || self.def_path.ends_with("::write_all")))
            || ((self.def_path.starts_with("<std::fs::File as ")
                || self.def_path.starts_with("<&std::fs::File as "))
                && (self.def_path.ends_with("::read_to_end")
                    || self.def_path.ends_with("::read_to_string")))
            || (self.def_path.starts_with("<std::ffi::OsString as ")
                && self.def_path.ends_with("::from_wide"))
            || ((self.def_path.starts_with("<std::env::Args as ")
                || self.def_path.starts_with("<std::env::ArgsOs as "))
                && self.def_path.ends_with("::next"))
            || (self.def_path.contains("ToSocketAddrs>::to_socket_addrs"))
            || (self.def_path.contains("CString::new::SpecNewImpl")
                && self.def_path.ends_with("::spec_new_impl"))
            || (self.norm == "alloc::vec::Vec::from"
                && (self.def_path.contains("From<&str>") || self.def_path.contains("From<&[")))
            || (self.norm == "alloc::boxed::convert::from"
                && (self.def_path.contains("Box<dyn ") || self.def_path.contains("Box<(dyn ")))
            || (matches!(self.norm, "std::path::from" | "alloc::string::from")
                && self.def_path.contains("Box<"))
        {
            return Some(
                self.conditional_grow(
                    CollectionOp::IoAlloc,
                    AbstractSize::Unknown,
                    AbstractPredicate::InputDependent,
                )
                .implementation_specific()
                .via(&["allocator::allocate"]),
            );
        }

        if matches!(
            self.norm,
            "std::path::PathBuf::new"
                | "std::path::PathBuf::default"
                | "std::ffi::OsString::new"
                | "std::ffi::OsString::default"
        ) {
            return Some(self.free(CollectionOp::ZeroAllocMove));
        }

        None
    }

    /// `proc_macro` compiler-bridge calls (the sysroot `proc_macro` crate ships without encoded
    /// MIR; client-side value getters are pure, `TokenStream::drop` frees a bridge handle, and
    /// RPC bridge operations allocate/reallocate on the client/server bridge).
    pub(super) fn proc_macro(&self) -> Option<SemanticModelSummary> {
        if !(self.norm.starts_with("proc_macro::")
            || self.def_path.starts_with("proc_macro::")
            || self.def_path.starts_with("<proc_macro::"))
        {
            return None;
        }
        if matches!(
            self.norm,
            "proc_macro::is_available"
                | "proc_macro::Punct::new"
                | "proc_macro::Punct::as_char"
                | "proc_macro::Punct::spacing"
                | "proc_macro::Punct::span"
                | "proc_macro::Punct::set_span"
                | "proc_macro::Group::delimiter"
                | "proc_macro::Group::span"
                | "proc_macro::Group::span_open"
                | "proc_macro::Group::span_close"
                | "proc_macro::Group::set_span"
                | "proc_macro::Ident::span"
                | "proc_macro::Ident::set_span"
                | "proc_macro::Literal::span"
                | "proc_macro::Literal::set_span"
                | "proc_macro::TokenStream::new"
                | "proc_macro::TokenStream::is_empty"
        ) {
            return Some(self.free(CollectionOp::ZeroAllocMove));
        }
        if self.norm == "proc_macro::bridge::client::TokenStream::drop"
            || (self.def_path.starts_with("<proc_macro::") && self.def_path.ends_with("::drop"))
        {
            return Some(
                self.model(
                    CollectionOp::IoAlloc,
                    EffectSummary::definite(HeapEffects::DEALLOCATE),
                    AllocationKind::Deallocation,
                    AbstractSize::Unknown,
                    AbstractPredicate::Always,
                    AbstractCount::One,
                )
                .implementation_specific()
                .via(&["proc_macro::bridge", "allocator::deallocate"]),
            );
        }
        Some(
            self.conditional_grow(
                CollectionOp::IoAlloc,
                AbstractSize::Unknown,
                AbstractPredicate::InputDependent,
            )
            .implementation_specific()
            .via(&["proc_macro::bridge", "allocator::allocate"]),
        )
    }
}
