//! The identity of the items of the loaded crates for people and for the models: the label of a
//! crate ([`CrateNames`]), the public path of an item in its own crate ([`PublicPaths`]), the
//! `std::` spelling of `core` and `alloc` ([`StdSpelling`]), and the resolution of a written path
//! to the items it names ([`PathResolver`]).

mod crate_names;
mod public_paths;
mod resolve;
mod std_spelling;

pub(crate) use crate_names::{CrateNames, distinct_end, root_file};
pub(crate) use public_paths::PublicPaths;
pub(crate) use resolve::{PathResolver, Resolved};
pub(crate) use std_spelling::check_std_spelling;
