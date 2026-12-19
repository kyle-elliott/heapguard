//! The compiler side of the names of a crate analysis: what each compiler name prints (an
//! instance, an item, a drop), interned once per crate analysis, and printed only when a report,
//! a cache or a diagnostic renders it ([`heapguard_analysis::NameRenderer`]).

use super::CanonicalPrinter;
use heapguard_analysis::{CompilerNames, NameId, NameStore};
use rustc_hash::FxHashMap;
use rustc_hir::def_id::DefId;
use rustc_middle::ty::{Instance, Ty};

/// What a compiler name prints.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(crate) enum NameSource<'tcx> {
    /// An instance with its arguments (`std::vec::Vec::<u8>::push`).
    Instance(Instance<'tcx>),
    /// An item without arguments (`std::ops::FnMut::call_mut` of a `dyn` call).
    Item(DefId),
    /// `drop_in_place<T>`.
    DropInPlace(Ty<'tcx>),
    /// `drop(T)` of a type parameter.
    DropOf(Ty<'tcx>),
    /// A type (`T`, `<I as std::iter::IntoIterator>::IntoIter`): what a condition is on.
    Type(Ty<'tcx>),
}

/// The compiler names of one crate analysis.
#[derive(Debug, Default)]
pub(crate) struct NameTable<'tcx> {
    /// What each name prints, by its index.
    sources: Vec<NameSource<'tcx>>,
    /// The name of each source interned so far.
    ids: FxHashMap<NameSource<'tcx>, NameId>,
}

impl<'tcx> NameTable<'tcx> {
    /// The name of `source` in `store`, the same for each call with that source.
    pub(crate) fn intern(&mut self, store: &mut NameStore, source: NameSource<'tcx>) -> NameId {
        if let Some(&id) = self.ids.get(&source) {
            return id;
        }
        let index = u32::try_from(self.sources.len()).expect("NameTable exceeds u32::MAX");
        self.sources.push(source);
        let id = store.push_compiler(index);
        self.ids.insert(source, id);
        id
    }

    /// What the name of `index` prints.
    pub(crate) fn source(&self, index: u32) -> NameSource<'tcx> {
        self.sources[index as usize]
    }
}

/// [`CompilerNames`] over the table and the printer of a crate analysis.
pub(crate) struct PrintedNames<'a, 'tcx> {
    table: &'a NameTable<'tcx>,
    printer: &'a CanonicalPrinter<'tcx>,
}

impl<'a, 'tcx> PrintedNames<'a, 'tcx> {
    /// The names of `table`, which `printer` prints.
    pub(crate) fn new(table: &'a NameTable<'tcx>, printer: &'a CanonicalPrinter<'tcx>) -> Self {
        Self { table, printer }
    }
}

impl CompilerNames for PrintedNames<'_, '_> {
    fn write_name(&self, index: u32, out: &mut String) {
        match self.table.source(index) {
            NameSource::Instance(instance) => {
                self.printer
                    .write_instance(instance.def_id(), instance.args, out);
            }
            NameSource::Item(def_id) => self.printer.write_item(def_id, out),
            NameSource::DropInPlace(ty) => {
                out.push_str("drop_in_place<");
                self.printer.write_ty(ty, out);
                out.push('>');
            }
            NameSource::DropOf(ty) => {
                out.push_str("drop(");
                self.printer.write_ty(ty, out);
                out.push(')');
            }
            NameSource::Type(ty) => self.printer.write_ty(ty, out),
        }
    }
}
