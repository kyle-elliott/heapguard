//! The function of a C library that a foreign item links to ([`linked_c_function`]), by the data
//! of `heapguard-models`, before the gate of its entry
//! ([`ModelIndex::c_library_function`](super::ModelIndex::c_library_function)).

use heapguard_models::{CFunction, TargetLibc};
use rustc_hir::def_id::DefId;
use rustc_middle::ty::TyCtxt;
use rustc_target::spec::{Arch, Env, Os};

/// The function of a C library of the data that the foreign item `def_id` links to, by the symbol
/// of its declaration, its `#[link_name]` or else its name, whichever crate declares it
/// ([`heapguard_models::c_library_function`]). Two declarations of one symbol link to one
/// function, as `errno` declares `__errno_location` as `errno_location`; a declaration of a Rust
/// ABI (`extern "Rust"`) links to a Rust function of another crate, no function of a C library.
/// Any other ABI is one of the library (`psm` declares its functions `extern "sysv64"` on x86-64).
/// A link name that starts with `\u{1}` is the symbol of the linker as it is
/// (`\u{1}aws_lc_0_48_0_AES_ecb_encrypt`), which on a target whose C symbols carry a leading `_`
/// (Apple, 32-bit Windows) has that `_` before the C name.
pub(super) fn linked_c_function(tcx: TyCtxt<'_>, def_id: DefId) -> Option<&'static CFunction> {
    let symbol = tcx.codegen_fn_attrs(def_id).symbol_name?;
    if tcx.fn_sig(def_id).skip_binder().abi().is_rustic_abi() {
        return None;
    }
    let symbol = symbol.as_str();
    let symbol = match symbol.strip_prefix('\u{1}') {
        Some(raw) if has_c_symbol_prefix(tcx) => raw.strip_prefix('_')?,
        Some(raw) => raw,
        None => symbol,
    };
    heapguard_models::c_library_function(symbol, target_libc(tcx))
}

/// Whether the C symbols of the target carry a leading `_`: Apple's, and those of 32-bit Windows.
fn has_c_symbol_prefix(tcx: TyCtxt<'_>) -> bool {
    let target = &tcx.sess.target;
    target.is_like_darwin || (target.is_like_windows && target.arch == Arch::X86)
}

/// The C library of the target, which decides whether the functions of the C library of Linux
/// hold ([`TargetLibc`]). It is [`TargetLibc::Other`] on WebAssembly, where the symbol of a
/// foreign function of an import module is not its name.
pub(super) fn target_libc(tcx: TyCtxt<'_>) -> TargetLibc {
    let target = &tcx.sess.target;
    if target.os == Os::Linux && matches!(target.env, Env::Gnu | Env::Musl) {
        TargetLibc::GlibcOrMusl
    } else {
        TargetLibc::Other
    }
}
