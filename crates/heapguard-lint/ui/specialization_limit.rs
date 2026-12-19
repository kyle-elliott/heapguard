// rustc-env:DYLINT_TOML=heapguard_lint = { max_specializations = 1 }
//! With `max_specializations = 1`, `apply` has one specialization for the function that a caller
//! passes: `first` gets it, and `second`, past the limit, calls the unspecialized `apply`, whose
//! function pointer is unknown.

fn apply(f: fn(u32) -> u32, x: u32) -> u32 {
    f(x)
}

fn double(x: u32) -> u32 {
    x * 2
}

fn triple(x: u32) -> u32 {
    x * 3
}

fn first() -> u32 {
    apply(double, 1)
}

fn second() -> u32 {
    apply(triple, 1)
}

fn main() {
    let _ = first() + second();
}
