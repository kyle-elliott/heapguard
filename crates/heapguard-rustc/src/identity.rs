//! The identity of the items of the loaded crates for people and for the models: the label of a
//! crate ([`CrateNames`]), the public path of an item in its own crate ([`PublicPaths`]), the
//! `std::` spelling of `core` and `alloc` ([`StdSpelling`]), the resolution of a written path to
//! the items it names ([`PathResolver`]), the run-local ids of items and nodes ([`ids`]), the
//! canonical paths of items, instances and types ([`CanonicalPrinter`]), the names that the
//! compiler side prints on demand ([`NameTable`]), and the conditions as summaries carry them to
//! other crates ([`expr`]).
//!
//! [`StdSpelling`]: std_spelling::StdSpelling

mod crate_names;
pub(crate) mod expr;
pub(crate) mod ids;
mod names;
mod printer;
mod public_paths;
mod resolve;
mod std_spelling;

pub(crate) use crate_names::CrateNames;
pub(crate) use names::{NameSource, NameTable, PrintedNames};
pub(crate) use printer::CanonicalPrinter;
pub(crate) use public_paths::PublicPaths;
pub(crate) use resolve::{PathResolver, Resolved, primitive};
pub(crate) use std_spelling::check_std_spelling;
