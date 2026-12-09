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
            return Some(self.model(
                CollectionOp::StringNew,
                EffectSummary::bottom(),
                AllocationKind::Direct,
                AbstractSize::Zero,
                AbstractPredicate::Never,
                AbstractCount::Zero,
            ));
        }

        if self.norm == "alloc::string::String::with_capacity" {
            if self.ctx.const_capacity_arg == Some(0) {
                return Some(self.model(
                    CollectionOp::StringWithCapacity,
                    EffectSummary::bottom(),
                    AllocationKind::Direct,
                    AbstractSize::Zero,
                    AbstractPredicate::Never,
                    AbstractCount::Zero,
                ));
            }
            if let Some(cap) = self.ctx.const_capacity_arg {
                return Some(
                    self.model(
                        CollectionOp::StringWithCapacity,
                        EffectSummary::definite(HeapEffects::ALLOCATE),
                        AllocationKind::Direct,
                        AbstractSize::from_bytes(cap),
                        AbstractPredicate::Always,
                        AbstractCount::One,
                    )
                    .via(&["Vec::with_capacity", "allocator::allocate"]),
                );
            }
            return Some(
                self.model(
                    CollectionOp::StringWithCapacity,
                    EffectSummary::conditional(HeapEffects::ALLOCATE),
                    AllocationKind::Conditional,
                    AbstractSize::Unknown,
                    AbstractPredicate::NonZeroCapacity,
                    AbstractCount::Bounded { min: 0, max: 1 },
                )
                .via(&["Vec::with_capacity", "allocator::allocate"]),
            );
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
                self.model(
                    op,
                    EffectSummary::conditional(HeapEffects::ALLOCATE | HeapEffects::REALLOCATE),
                    AllocationKind::Conditional,
                    AbstractSize::Unknown,
                    AbstractPredicate::CapacityExhausted,
                    AbstractCount::Bounded { min: 0, max: 1 },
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
            return Some(
                self.model(
                    CollectionOp::StringReserve,
                    EffectSummary::conditional(HeapEffects::ALLOCATE | HeapEffects::REALLOCATE),
                    AllocationKind::Conditional,
                    AbstractSize::Unknown,
                    AbstractPredicate::CapacityExhausted,
                    AbstractCount::Bounded { min: 0, max: 1 },
                )
                .via(&["Vec::reserve", "allocator::allocate"]),
            );
        }

        if self.norm == "alloc::string::String::clear"
            || self.norm == "alloc::string::String::truncate"
        {
            return Some(self.model(
                CollectionOp::StringClear,
                EffectSummary::bottom(),
                AllocationKind::Direct,
                AbstractSize::Zero,
                AbstractPredicate::Never,
                AbstractCount::Zero,
            ));
        }

        if matches!(
            self.norm,
            "alloc::str::repeat" | "str::repeat" | "alloc::str::replace" | "str::replace"
        ) {
            return Some(
                self.model(
                    CollectionOp::StringRepeat,
                    EffectSummary::conditional(HeapEffects::ALLOCATE),
                    AllocationKind::Conditional,
                    AbstractSize::Unknown,
                    AbstractPredicate::InputDependent,
                    AbstractCount::Bounded { min: 0, max: 1 },
                )
                .via(&["String::with_capacity", "allocator::allocate"]),
            );
        }

        if matches!(
            self.norm,
            "alloc::string::String::clone"
                | "alloc::string::String::from"
                | "str::to_owned"
                | "alloc::str::to_owned"
                | "alloc::str::ToOwned::to_owned"
        ) {
            if self.norm == "alloc::string::String::from" && self.ctx.zero_alloc_buffer_move {
                return Some(self.model(
                    CollectionOp::StringClone,
                    EffectSummary::bottom(),
                    AllocationKind::Direct,
                    AbstractSize::Zero,
                    AbstractPredicate::Never,
                    AbstractCount::Zero,
                ));
            }
            return Some(
                self.model(
                    CollectionOp::StringClone,
                    EffectSummary::conditional(HeapEffects::ALLOCATE),
                    AllocationKind::Conditional,
                    AbstractSize::Unknown,
                    AbstractPredicate::NonEmptyInput,
                    AbstractCount::Bounded { min: 0, max: 1 },
                )
                .via(&["Vec::clone", "allocator::allocate"]),
            );
        }

        if matches!(
            self.norm,
            "alloc::fmt::format" | "alloc::fmt::format_inner" | "std::fmt::format"
        ) {
            return Some(
                self.model(
                    CollectionOp::Format,
                    EffectSummary::conditional(HeapEffects::ALLOCATE),
                    AllocationKind::Conditional,
                    AbstractSize::Unknown,
                    AbstractPredicate::InputDependent,
                    AbstractCount::Bounded { min: 0, max: 1 },
                )
                .implementation_specific()
                .via(&[
                    "alloc::fmt::format",
                    "String::push_str",
                    "allocator::allocate",
                ]),
            );
        }

        if self.norm.ends_with("::to_string")
            && (self.norm.contains("ToString") || self.norm.contains("str::"))
        {
            return Some(
                self.model(
                    CollectionOp::ToString,
                    EffectSummary::conditional(HeapEffects::ALLOCATE),
                    AllocationKind::Conditional,
                    AbstractSize::Unknown,
                    AbstractPredicate::InputDependent,
                    AbstractCount::Bounded { min: 0, max: 1 },
                )
                .implementation_specific()
                .via(&["String::from", "allocator::allocate"]),
            );
        }

        None
    }

    /// Allocating `str`, `String`, `Wtf8` and `CStr` transformations, and the allocating I/O, path, environment and process calls.
    pub(super) fn text(&self) -> Option<SemanticModelSummary> {
        if matches!(
            self.norm,
            "alloc::str::to_lowercase"
                | "alloc::str::to_uppercase"
                | "alloc::str::to_ascii_lowercase"
                | "alloc::str::to_ascii_uppercase"
                | "alloc::str::replace"
                | "alloc::str::replacen"
                | "alloc::str::repeat"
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
                | "std::ffi::c_str::to_string_lossy"
                | "std::ffi::OsStr::to_owned"
                | "std::ffi::OsStr::to_string_lossy"
        ) {
            return Some(
                self.model(
                    CollectionOp::ToString,
                    EffectSummary::conditional(HeapEffects::ALLOCATE | HeapEffects::REALLOCATE),
                    AllocationKind::Conditional,
                    AbstractSize::Unknown,
                    AbstractPredicate::InputDependent,
                    AbstractCount::Bounded { min: 0, max: 1 },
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
                | "std::sys::fs::windows::symlink_inner"
                | "std::sys::path::windows::absolute"
                | "std::sys::path::unix::absolute"
                | "std::path::absolute"
                | "std::path::PathBuf::from"
                | "std::path::PathBuf::push"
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
                | "std::sys::process::env::CommandEnv::set"
                | "std::sys::process::env::CommandEnv::remove"
                | "std::fs::DirEntry::file_name"
                | "std::sys::fs::copy"
                | "std::sys::env::windows::getenv"
                | "std::sys::env::windows::setenv"
                | "std::sys::env::windows::unsetenv"
                | "std::sys::net::connection::socket::UdpSocket::bind::inner"
                | "std::sys::thread_local::destructors::list::register"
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
                || self.def_path.starts_with("<std::io::Stderr as "))
                && self.def_path.ends_with("::write_fmt"))
            || (self.norm == "alloc::boxed::convert::from" && self.def_path.contains("Box<dyn "))
        {
            return Some(
                self.model(
                    CollectionOp::IoAlloc,
                    EffectSummary::conditional(HeapEffects::ALLOCATE | HeapEffects::REALLOCATE),
                    AllocationKind::Conditional,
                    AbstractSize::Unknown,
                    AbstractPredicate::InputDependent,
                    AbstractCount::Bounded { min: 0, max: 1 },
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
            return Some(self.model(
                CollectionOp::StringNew,
                EffectSummary::bottom(),
                AllocationKind::Direct,
                AbstractSize::Zero,
                AbstractPredicate::Never,
                AbstractCount::Zero,
            ));
        }

        None
    }
}
