//! The call chain on which the walk first reaches an instance, and the recursion limit that
//! bounds the walk.
//!
//! A crate has finitely many functions and types, so a chain of distinct instances can only go
//! on without end when one function recurs on it with generic arguments that grow without bound:
//! a polymorphic recursion (`f::<T>` calling `f::<Vec<T>>`), which `cargo check` compiles as it
//! never monomorphizes. The walk counts, for each instance, how often its function recurs on the
//! chain with larger arguments than at each instance before, and enters no instance past the
//! recursion limit. Any other chain, however deep, is walked to its end: a recursion down a type
//! (`<Wrap<T> as Walk>::walk` calling `T::walk`) and a function that recurs with arguments no
//! larger than before count nothing. Arguments that grow without end set a new largest size
//! again and again, so the count bounds every chain.

use rustc_middle::ty::{GenericArgs, Instance};
use std::cell::OnceCell;
use std::iter;
use std::rc::Rc;

/// An instance on the call chain on which the walk first reached it, with the chain of its
/// caller, which the chains of the other callees of that caller share.
pub(super) struct CallChain<'tcx> {
    instance: Instance<'tcx>,
    /// How often the function of `instance` recurs on the chain up to `instance` with larger
    /// generic arguments than at each instance before.
    recursion: usize,
    /// The largest [`generic_args_size`] of the instances of the function of `instance` on the
    /// chain up to `instance`, computed when a later instance of the function compares with it.
    largest: OnceCell<usize>,
    /// The chain of the caller; none at a root of the walk.
    caller: Option<Rc<CallChain<'tcx>>>,
}

impl<'tcx> CallChain<'tcx> {
    /// The chain of a root of the walk.
    pub(super) fn root(instance: Instance<'tcx>) -> Rc<Self> {
        Rc::new(Self {
            instance,
            recursion: 0,
            largest: OnceCell::new(),
            caller: None,
        })
    }

    /// The chain of `instance`, called at the end of `caller`. The nearest instance of the same
    /// function on `caller` holds the count and the largest size of those before.
    pub(super) fn call(caller: &Rc<Self>, instance: Instance<'tcx>) -> Rc<Self> {
        let def_id = instance.def_id();
        let previous = iter::successors(Some(caller), |chain| chain.caller.as_ref())
            .find(|chain| chain.instance.def_id() == def_id);
        let (recursion, largest) = previous.map_or((0, OnceCell::new()), |previous| {
            let size = generic_args_size(instance.args);
            let before = previous.largest();
            (
                previous.recursion + usize::from(size > before),
                OnceCell::from(size.max(before)),
            )
        });
        Rc::new(Self {
            instance,
            recursion,
            largest,
            caller: Some(Rc::clone(caller)),
        })
    }

    /// How often the function of the instance recurs on the chain with larger generic arguments
    /// than at each instance before.
    pub(super) const fn recursion(&self) -> usize {
        self.recursion
    }

    /// The largest size of the generic arguments of the function of the instance on the chain up
    /// to the instance.
    fn largest(&self) -> usize {
        *self
            .largest
            .get_or_init(|| generic_args_size(self.instance.args))
    }
}

/// The size of generic arguments: the number of distinct types, constants and regions of each
/// argument, summed. Finitely many arguments have one size, so arguments that grow without end
/// grow in size without bound.
fn generic_args_size(args: GenericArgs<'_>) -> usize {
    args.iter().map(|arg| arg.walk().count()).sum()
}
