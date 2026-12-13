//! The models of the one-time initialization of `std::sync`: `Once` and `LazyLock`.

use super::{CollectionOp, CompanionKind, Query, SemanticModelSummary};

impl Query<'_> {
    /// `Once::call_once`, `Once::call_once_force`, `LazyLock::force` and `LazyLock::deref` run
    /// their initializer at most once and allocate nothing themselves. Their companion is the
    /// initializer: the walk would otherwise stop at the `&mut dyn FnMut` callback of
    /// `std::sys::sync::once::Once::call`, which has no MIR.
    pub(super) fn once(&self) -> Option<SemanticModelSummary> {
        if matches!(
            self.norm,
            "std::sync::Once::call_once"
                | "std::sync::Once::call_once_force"
                | "std::sync::once::Once::call_once"
                | "std::sync::once::Once::call_once_force"
        ) {
            return Some(
                self.free(CollectionOp::OnceInit)
                    .with_companion(CompanionKind::FnOnceArg { arg_idx: 1 }),
            );
        }

        let lazy_deref = (self.def_path.starts_with("<std::sync::LazyLock<")
            || self
                .def_path
                .starts_with("<std::sync::lazy_lock::LazyLock<"))
            && self.def_path.ends_with(" as std::ops::Deref>::deref");
        if lazy_deref
            || matches!(
                self.norm,
                "std::sync::LazyLock::force" | "std::sync::lazy_lock::LazyLock::force"
            )
        {
            return Some(
                self.free(CollectionOp::OnceInit)
                    .with_companion(CompanionKind::LazyInit),
            );
        }

        None
    }
}
