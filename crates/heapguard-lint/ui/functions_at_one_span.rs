//! Functions that a macro writes from the same tokens, as a derive writes two methods from one
//! field: each has its own diagnostic at the span of the tokens, and an `#[allow]` in one of them
//! silences only its own.
#![expect(dead_code, reason = "the fixture keeps items that only the analysis reads")]

/// Writes two functions that return the same expression.
macro_rules! twice {
    ($first:ident, $second:ident, $value:expr) => {
        fn $first() -> String {
            $value
        }

        fn $second() -> String {
            $value
        }
    };
}

/// Writes two functions that return the same expression, the first allowing its allocation.
macro_rules! twice_first_allowed {
    ($first:ident, $second:ident, $value:expr) => {
        fn $first() -> String {
            #[allow(heap_conditional_allocation)]
            let value = $value;
            value
        }

        fn $second() -> String {
            $value
        }
    };
}

twice!(make, remake, String::from("one"));

twice_first_allowed!(make_allowed, remake_warned, String::from("two"));

fn main() {}
