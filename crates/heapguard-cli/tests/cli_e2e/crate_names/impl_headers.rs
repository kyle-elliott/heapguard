//! The keys of the methods of impls whose headers hold constant arguments that a macro writes, and
//! of impls whose headers print alike: each method has a key of its own.

use super::{app_allocation_free, write_lib};

/// kyle-elliott/heapguard#100: the impls that a macro generates for each value of a constant
/// argument print the value of the argument, as a const generic (`Uint<2>`, `Slot<-3>`) or as the
/// length of an array (`[u8; 16]`), never the text of the macro (`{ nlimbs($bits) }`), so each
/// method has a key of its own with its own effects. The impls of one trait for `fn(&u8)` and
/// `for<'a> fn(&'a u8)`, which coherence accepts and whose headers print alike, are `name` and
/// `name#1`.
#[test]
fn cli_methods_of_impls_that_a_macro_generates_for_constants_have_keys_of_their_own() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    write_lib(
        &root.join("app"),
        "app",
        "0.1.0",
        "[workspace]",
        "pub struct Uint<const LIMBS: usize>(pub [u64; LIMBS]);\n\n\
         pub const fn nlimbs(bits: usize) -> usize {\n    bits / 64\n}\n\n\
         pub trait Encode {\n    fn first(&self) -> usize;\n}\n\n\
         macro_rules! impl_encode {\n    ($($bits:expr => $first:expr),+) => {\n        $(\n            \
         impl Encode for Uint<{ nlimbs($bits) }> {\n                \
         fn first(&self) -> usize {\n                    $first\n                }\n            \
         }\n        )+\n    };\n}\n\n\
         impl_encode!(128 => 1, 256 => vec![1u8].len());\n\n\
         pub mod ffi {\n    pub const ALLOC: i32 = 47;\n    pub const FREE: i32 = -3;\n}\n\n\
         pub struct Slot<const S: i32>;\n\n\
         pub trait Get {\n    fn get(&self) -> i32;\n}\n\n\
         macro_rules! slots {\n    ($($slot:ident),+) => {\n        $(\n            \
         impl Get for Slot<{ ffi::$slot }> {\n                \
         fn get(&self) -> i32 {\n                    ffi::$slot\n                }\n            \
         }\n        )+\n    };\n}\n\n\
         slots!(ALLOC, FREE);\n\n\
         pub trait Size {\n    const USIZE: usize;\n}\n\n\
         pub struct U16;\n\npub struct U32;\n\n\
         impl Size for U16 {\n    const USIZE: usize = 16;\n}\n\n\
         impl Size for U32 {\n    const USIZE: usize = 32;\n}\n\n\
         pub trait State {\n    fn first(&self) -> u8;\n}\n\n\
         macro_rules! states {\n    ($($n:ident),+) => {\n        $(\n            \
         impl State for [u8; <$n as Size>::USIZE] {\n                \
         fn first(&self) -> u8 {\n                    self[0]\n                }\n            \
         }\n        )+\n    };\n}\n\n\
         states!(U16, U32);\n\n\
         pub trait Name {\n    fn name(&self) -> usize;\n}\n\n\
         impl Name for fn(&u8) {\n    fn name(&self) -> usize {\n        1\n    }\n}\n\n\
         #[allow(coherence_leak_check)]\n\
         impl<'a> Name for fn(&'a u8) {\n    fn name(&self) -> usize {\n        \
         vec![2u8].len()\n    }\n}\n",
    );
    let (functions, report) = app_allocation_free(&root.join("app/Cargo.toml"), "deep");
    assert_eq!(
        functions,
        [
            ("<Slot<-3> as Get>::get".to_owned(), true),
            ("<Slot<47> as Get>::get".to_owned(), true),
            ("<Uint<2> as Encode>::first".to_owned(), true),
            ("<Uint<4> as Encode>::first".to_owned(), false),
            ("<[u8; 16] as State>::first".to_owned(), true),
            ("<[u8; 32] as State>::first".to_owned(), true),
            ("<fn(&u8) as Name>::name".to_owned(), true),
            ("<fn(&u8) as Name>::name#1".to_owned(), false),
            ("nlimbs".to_owned(), true),
        ],
        "{report}"
    );
}

/// A constant argument that depends on a generic parameter prints its expression as the macro
/// expands it (`{ N * 2 }`), never with the metavariables of the macro (`{ N * $k }`); an instance
/// prints the value (`Pair<3, 6>`).
#[test]
fn cli_constants_that_depend_on_parameters_print_their_expanded_expression() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    write_lib(
        &root.join("app"),
        "app",
        "0.1.0",
        "[workspace]",
        "#![feature(generic_const_exprs)]\n#![allow(incomplete_features)]\n\n\
         pub struct Pair<const A: usize, const B: usize>;\n\n\
         pub trait Len {\n    fn len(&self) -> usize;\n}\n\n\
         macro_rules! scaled {\n    ($k:expr) => {\n        \
         impl<const N: usize> Len for Pair<N, { N * $k }> {\n            \
         fn len(&self) -> usize {\n                N\n            }\n        }\n    };\n}\n\n\
         scaled!(2);\n\n\
         pub fn three() -> usize {\n    Pair::<3, 6>.len()\n}\n",
    );
    let (functions, report) = app_allocation_free(&root.join("app/Cargo.toml"), "deep");
    let keys: Vec<&str> = functions.iter().map(|(key, _)| key.as_str()).collect();
    assert_eq!(
        keys,
        [
            "<Pair<3, 6> as Len>::len",
            "<Pair<N, { N * 2 }> as Len>::len",
            "three"
        ],
        "{report}"
    );
}
