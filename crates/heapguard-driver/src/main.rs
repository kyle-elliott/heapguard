//! The `main` of the Dylint driver, as Dylint's driver builder generates it.

// `rustc_private` changes how `dylib`s link and allows linking to `rustc_driver`
// (rust-lang/rust#122362).
#![feature(rustc_private)]

fn main() -> anyhow::Result<()> {
    env_logger::init();
    let args: Vec<_> = std::env::args_os().collect();
    dylint_driver::dylint_driver(&args)
}
