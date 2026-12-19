//! Two functions at one path, each in a `const _` block (as derive and pin macros generate them),
//! are two functions: `Loud::run` allocates through its own `helper`, `Quiet::run` does not.
#![crate_type = "lib"]

/// A type whose method only counts.
pub struct Quiet;

/// A type whose method allocates.
pub struct Loud;

const _: () = {
    fn helper() -> usize {
        1
    }

    impl Quiet {
        /// @heapguard:alloc_free
        pub fn run(&self) -> usize {
            helper()
        }
    }
};

const _: () = {
    fn helper() -> usize {
        *Box::new(1usize) + 1
    }

    impl Loud {
        /// @heapguard:alloc_free
        pub fn run(&self) -> usize {
            helper()
        }
    }
};
