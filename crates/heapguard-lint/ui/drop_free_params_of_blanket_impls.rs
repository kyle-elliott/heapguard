//! A call whose argument is a projection of a parameter of its caller
//! (`<impl Override as Override>::Behavior`) into a function bounded on it: the bounds of the
//! callee instantiated with that argument do not normalize without the bounds of the caller,
//! beside the blanket impl `impl<B: Behavior> Override for B`. The analysis judges what the callee
//! knows of the drop of its arguments in the callee's own environment, so the crate compiles, and
//! each function is unknown only through the trait methods of its type parameters.
#![crate_type = "lib"]

/// A behavior of an operation.
pub trait Behavior: Copy {
    /// The behavior after rounding.
    type Rounded: Behavior;

    /// The flags of the behavior.
    fn env(self) -> u32;
}

/// A change of the behavior.
pub trait Override {
    /// The behavior that the change gives.
    type Behavior: Behavior;

    /// Applies the change to the mode `M`.
    fn apply<M: Copy>(self) -> Self::Behavior;
}

impl<B: Behavior> Override for B {
    type Behavior = B;

    fn apply<M: Copy>(self) -> B {
        self
    }
}

/// A format.
pub trait Standard<const W: usize> {
    /// The larger operand.
    fn max<B: Behavior>(left: u64, behavior: B) -> u64;
}

/// A binary format.
pub struct Binary<const E: u32>;

impl<const E: u32, const W: usize> Standard<W> for Binary<E> {
    fn max<B: Behavior>(left: u64, behavior: B) -> u64 {
        left + u64::from(behavior.env())
    }
}

/// A pair of halves in the mode `M`.
#[derive(Clone, Copy)]
pub struct DoubleDouble<M: Copy> {
    hi: u64,
    mode: M,
}

impl<M: Copy> DoubleDouble<M> {
    fn max<B: Behavior>(self, behavior: B) -> u64 {
        <Binary<11> as Standard<64>>::max(self.hi, behavior)
    }

    /// The larger operand under `behavior`.
    pub fn max_with(self, behavior: impl Override) -> u64 {
        self.max(behavior.apply::<M>())
    }
}
