//! Generates the tables of the C library functions that HeapGuard knows from the data files of
//! `data/c-libraries`, one per library: `c_libraries.rs` in `OUT_DIR`, which `src/foreign.rs`
//! includes. A file that does not parse, an unknown key or effect, an entry without a review, a
//! symbol or a `requires-declared` symbol that is no C identifier, an entry that requires the
//! declaration of one of its own symbols, or a symbol that two entries name for one target stops
//! the build.

use serde::Deserialize;
use std::fmt::Write as _;
use std::path::Path;
use std::{env, fs};

/// The directory of the data files, relative to the manifest.
const DATA_DIR: &str = "data/c-libraries";

/// The name of the generated file in `OUT_DIR`.
const OUT_FILE: &str = "c_libraries.rs";

/// The placeholder of the version of a library in its `symbol-prefix`.
const VERSION_PLACEHOLDER: &str = "{version}";

/// A data file: one C library.
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
struct Library {
    /// The name of the library.
    name: String,
    /// The crates that bind the library.
    crates: Vec<String>,
    /// The targets where its symbols name its functions.
    targets: Targets,
    /// The prefix of the symbol versions of the library (`GLIBC_`).
    #[serde(default)]
    symbol_versions: Option<String>,
    /// The prefix of the symbols of the library, around the placeholder of its version
    /// (`aws_lc_{version}_`).
    #[serde(default)]
    symbol_prefix: Option<String>,
    /// The source that the entries were reviewed against.
    source: String,
    /// The entries.
    functions: Vec<Entry>,
}

/// `targets` of a library.
#[derive(Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
enum Targets {
    /// Every target.
    Any,
    /// Linux with glibc or musl.
    GlibcOrMusl,
}

/// Functions of one effect, with the review that holds for each.
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
struct Entry {
    /// The symbols of the functions.
    symbols: Vec<String>,
    /// What the functions do with the heap.
    effect: Effect,
    /// The foreign allocator of a `foreign-allocator` effect.
    #[serde(default)]
    allocator: Option<String>,
    /// The symbol that the crate that declares a function must also declare for the entry to
    /// apply (one that the library added in the version from which the effect holds).
    #[serde(default)]
    requires_declared: Option<String>,
    /// Where the functions were checked: the file and the function in the source.
    reviewed: String,
}

/// `effect` of an entry.
#[derive(Deserialize, Clone, Copy)]
#[serde(rename_all = "kebab-case")]
enum Effect {
    /// Uses no heap.
    HeapFree,
    /// May allocate from the heap, and free.
    Allocates,
    /// May free to the heap.
    Frees,
    /// Allocates from a foreign allocator.
    ForeignAllocator,
}

/// One function of the generated table.
struct Function<'a> {
    /// Its symbol.
    symbol: &'a str,
    /// The index of its library.
    library: usize,
    /// The Rust expression of its effect.
    effect: String,
    /// The symbol that its declaring crate must declare too.
    requires_declared: Option<&'a str>,
}

fn main() {
    println!("cargo::rerun-if-changed={DATA_DIR}");
    let manifest = env::var("CARGO_MANIFEST_DIR").expect("Cargo sets CARGO_MANIFEST_DIR");
    let dir = Path::new(&manifest).join(DATA_DIR);
    let mut paths: Vec<_> = fs::read_dir(&dir)
        .unwrap_or_else(|err| panic!("read {}: {err}", dir.display()))
        .map(|entry| entry.expect("a directory entry").path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "toml"))
        .collect();
    paths.sort();
    let libraries: Vec<Library> = paths
        .iter()
        .map(|path| {
            let text = fs::read_to_string(path)
                .unwrap_or_else(|err| panic!("read {}: {err}", path.display()));
            let library: Library =
                toml::from_str(&text).unwrap_or_else(|err| panic!("{}: {err}", path.display()));
            validate(&library, path);
            library
        })
        .collect();
    let mut functions = Vec::new();
    for (index, library) in libraries.iter().enumerate() {
        for entry in &library.functions {
            let effect = match entry.effect {
                Effect::HeapFree => "CEffect::HeapFree".to_owned(),
                Effect::Allocates => "CEffect::Allocates".to_owned(),
                Effect::Frees => "CEffect::Frees".to_owned(),
                Effect::ForeignAllocator => format!(
                    "CEffect::ForeignAllocator({:?})",
                    entry.allocator.as_deref().unwrap_or_default()
                ),
            };
            functions.extend(entry.symbols.iter().map(|symbol| Function {
                symbol,
                library: index,
                effect: effect.clone(),
                requires_declared: entry.requires_declared.as_deref(),
            }));
        }
    }
    functions.sort_by(|a, b| a.symbol.cmp(b.symbol));
    for (at, function) in functions.iter().enumerate() {
        let a = &libraries[function.library];
        for other in functions[at + 1..]
            .iter()
            .take_while(|other| other.symbol == function.symbol)
        {
            let b = &libraries[other.library];
            assert!(
                a.symbol_prefix != b.symbol_prefix
                    || (a.targets != b.targets
                        && a.targets != Targets::Any
                        && b.targets != Targets::Any),
                "`{}` is in {} and in {} for one target",
                function.symbol,
                a.name,
                b.name
            );
        }
    }
    let out = Path::new(&env::var("OUT_DIR").expect("Cargo sets OUT_DIR")).join(OUT_FILE);
    fs::write(&out, generate(&libraries, &functions))
        .unwrap_or_else(|err| panic!("write {}: {err}", out.display()));
}

/// Stops the build on a library of `path` whose data is incomplete.
fn validate(library: &Library, path: &Path) {
    let at = path.display();
    assert!(!library.name.trim().is_empty(), "{at}: `name` is empty");
    assert!(!library.crates.is_empty(), "{at}: `crates` is empty");
    assert!(!library.source.trim().is_empty(), "{at}: `source` is empty");
    assert!(!library.functions.is_empty(), "{at}: no `functions`");
    if let Some(prefix) = &library.symbol_prefix {
        let parts: Vec<&str> = prefix.split(VERSION_PLACEHOLDER).collect();
        assert!(
            parts.len() == 2
                && parts.iter().all(|part| {
                    part.bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
                }),
            "{at}: `symbol-prefix` `{prefix}` is no C symbol with one `{VERSION_PLACEHOLDER}`"
        );
    }
    for entry in &library.functions {
        assert!(
            !entry.reviewed.trim().is_empty(),
            "{at}: an entry of {:?} has no review",
            entry.symbols
        );
        assert!(!entry.symbols.is_empty(), "{at}: an entry has no symbols");
        for symbol in entry.symbols.iter().chain(&entry.requires_declared) {
            assert!(is_c_symbol(symbol), "{at}: `{symbol}` is no C symbol");
        }
        if let Some(gate) = &entry.requires_declared {
            assert!(
                !entry.symbols.contains(gate),
                "{at}: an entry of {:?} requires the declaration of its own `{gate}`",
                entry.symbols
            );
        }
        let names_allocator = entry
            .allocator
            .as_deref()
            .is_some_and(|name| !name.trim().is_empty());
        assert!(
            names_allocator == matches!(entry.effect, Effect::ForeignAllocator),
            "{at}: an entry of {:?} names an `allocator` exactly when its effect is \
             `foreign-allocator`",
            entry.symbols
        );
    }
}

/// Whether `symbol` is a C identifier, as a symbol of the data must be.
fn is_c_symbol(symbol: &str) -> bool {
    !symbol.is_empty()
        && symbol
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

/// The Rust source of the tables of `libraries`, whose `functions` ascend by symbol.
fn generate(libraries: &[Library], functions: &[Function<'_>]) -> String {
    let mut out = String::new();
    for (index, library) in libraries.iter().enumerate() {
        let targets = match library.targets {
            Targets::Any => "CLibraryTargets::Any",
            Targets::GlibcOrMusl => "CLibraryTargets::GlibcOrMusl",
        };
        let symbol_prefix = library.symbol_prefix.as_deref().map_or_else(
            || "None".to_owned(),
            |prefix| {
                let (head, tail) = prefix
                    .split_once(VERSION_PLACEHOLDER)
                    .expect("a validated prefix");
                format!("Some(CSymbolPrefix {{ head: {head:?}, tail: {tail:?} }})")
            },
        );
        let _ = writeln!(
            out,
            "const LIBRARY_{index}: CLibrary = CLibrary {{ name: {:?}, crates: &{:?}, \
             targets: {targets}, symbol_versions: {:?}, symbol_prefix: {symbol_prefix} }};",
            library.name, library.crates, library.symbol_versions,
        );
    }
    out.push_str(
        "// The libraries, in the order of their files.\nconst LIBRARIES: &[&CLibrary] = &[",
    );
    for index in 0..libraries.len() {
        let _ = write!(out, "&LIBRARY_{index}, ");
    }
    out.push_str(
        "];\n// The functions, ascending by symbol.\nconst FUNCTIONS: &[CFunction] = &[\n",
    );
    for function in functions {
        let _ = writeln!(
            out,
            "    CFunction {{ symbol: {:?}, library: &LIBRARY_{}, effect: {}, \
             requires_declared: {:?} }},",
            function.symbol, function.library, function.effect, function.requires_declared
        );
    }
    out.push_str("];\n");
    out
}
