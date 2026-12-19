//! The canonical path of an item, an instance or a type: what keys, witnesses and diagnostics
//! show. An item of the analyzed crate prints by its definition path without the crate; an item
//! of another crate by the label of its crate ([`CrateNames`]) and its public path in that crate
//! ([`PublicPaths`], `std::` for `core` and `alloc` per [`StdSpelling`]), else its definition
//! path. Methods print by their self type (`<Ty as Trait>::m`, `Ty::<A>::m`, `<[T]>::m`), never by
//! their impl; closures by the path of their parent instance (`f::<u8>::{closure#0}`), never by
//! their span. Arguments are types and constants: lifetimes and trailing default arguments
//! (`std::alloc::Global`) never print. Paths of values take their arguments in turbofish
//! (`f::<u8>`), types in type syntax (`Vec<u8>`). A constant prints its value when it has one
//! (`Uint<2>`, `[u8; 32]`), never the text that the source or a macro writes
//! (`{ nlimbs($bits) }`); an anonymous constant that depends on generic parameters prints its
//! expression after macro expansion (`{ N * 2 }`).
//!
//! A segment that shares its name with earlier items of its parent in its namespace ends in `#N`
//! (`_#1`, the second `const _`). In a test target, the items that the test harness adds (the
//! `static` of each `#[test]` and the harness `main`) end in `#test` instead and do not count, so
//! the test function `t` and the `main` of a binary keep their names. The methods of impls of one
//! trait whose headers print alike end in `#N` too: the first impl has no mark, the others `#1`,
//! `#2` by their depth in the specialization graph (the most general impl first), then by their
//! definition. Such impls specialize one another, or coherence accepts them for types that differ
//! in what does not print (`fn(&u8)` and `for<'a> fn(&'a u8)`).
//!
//! For a summary that other crates read ([`CanonicalPrinter::exporting`]), every path prints as
//! another crate sees it: an item of the analyzed crate by its public path in it, else its
//! definition path, after the label of the crate; and each label as the mark of its crate
//! ([`write_crate_mark`]), which the reading crate replaces by its own label of that crate.

use super::std_spelling::StdSpelling;
use super::{CrateNames, PublicPaths};
use heapguard_analysis::{CrateMark, write_crate_mark};
use heapguard_report::spell_type_text;
use rustc_abi::ExternAbi;
use rustc_hash::FxHashMap;
use rustc_hir::def::DefKind;
use rustc_hir::def_id::{CrateNum, DefId};
use rustc_hir::definitions::{DefPathData, DisambiguatedDefPathData};
use rustc_middle::ty::fast_reject::{TreatParams, simplify_type};
use rustc_middle::ty::{
    self, GenericArg, GenericArgKind, GenericArgs, Ty, TyCtxt, TyKind, TypeVisitableExt as _,
    TypingEnv, Unnormalized,
};
use rustc_span::hygiene::{AstPass, ExpnKind, MacroKind};
use rustc_span::sym;
use smallvec::SmallVec;
use std::cell::{Cell, OnceCell, RefCell};
use std::fmt::Write as _;
use std::rc::Rc;

/// The printer of the canonical paths of one crate analysis.
pub(crate) struct CanonicalPrinter<'tcx> {
    tcx: TyCtxt<'tcx>,
    /// The labels of the loaded crates.
    crates: CrateNames,
    /// The public paths of the items of the loaded crates.
    paths: PublicPaths<'tcx>,
    /// Which items of `core` and `alloc` print as `std::`.
    spelling: StdSpelling,
    /// The path of each item printed so far, without arguments.
    items: RefCell<FxHashMap<DefId, Rc<str>>>,
    /// The path of each item printed so far for other crates ([`Self::exporting`]).
    exported_items: RefCell<FxHashMap<DefId, Rc<str>>>,
    /// The printer prints for a summary that other crates read now ([`Self::exporting`]).
    exporting: Cell<bool>,
    /// In a test target, the disambiguators of the items of the test harness, by their parent and
    /// their segment without its disambiguator; found on first need.
    harness: OnceCell<HarnessItems>,
    /// The mark of each trait impl whose header prints like that of another impl of its trait
    /// ([`Self::impl_mark`]): its place among them (`#N`), none for the first; found for all
    /// impls of a trait and a simplified self type at once.
    impl_marks: RefCell<FxHashMap<DefId, Option<usize>>>,
    /// The printer prints definition paths now ([`Self::write_definition_path`]).
    by_definition: Cell<bool>,
}

/// The disambiguators of the items of the test harness, by their parent and their segment.
type HarnessItems = FxHashMap<(DefId, DefPathData), SmallVec<[u32; 2]>>;

/// Where the path of an item comes from.
enum Shape {
    /// The crate root.
    Root,
    /// A closure, coroutine body, anonymous constant or opaque type: its parent, then
    /// `{kind#N}`.
    Anon {
        parent: DefId,
        kind: &'static str,
        index: u32,
    },
    /// A constructor: the path of its struct or variant.
    Ctor(DefId),
    /// An associated item of an impl.
    ImplItem { impl_id: DefId, of_trait: bool },
    /// An associated item of a trait.
    TraitItem(DefId),
    /// Any other item: the path of its parent and its name.
    Plain(DefId),
}

impl<'tcx> CanonicalPrinter<'tcx> {
    /// The printer of the items that `tcx` sees.
    pub(crate) fn new(tcx: TyCtxt<'tcx>) -> Self {
        Self {
            tcx,
            crates: CrateNames::new(tcx),
            paths: PublicPaths::new(tcx),
            spelling: StdSpelling::new(tcx),
            items: RefCell::default(),
            exported_items: RefCell::default(),
            exporting: Cell::new(false),
            harness: OnceCell::new(),
            impl_marks: RefCell::default(),
            by_definition: Cell::new(false),
        }
    }

    /// The labels of the crates that the printer knows.
    pub(crate) fn crates(&self) -> &CrateNames {
        &self.crates
    }

    /// Runs `print` with the paths printed as another crate sees them, for a summary that other
    /// crates read: the items of the analyzed crate by their public path in it, else their
    /// definition path, and every crate label as the mark of its crate.
    pub(crate) fn exporting<R>(&self, print: impl FnOnce() -> R) -> R {
        let was = self.exporting.replace(true);
        let printed = print();
        self.exporting.set(was);
        printed
    }

    /// Appends the path of `def_id` without arguments (`std::ops::FnMut::call_mut`).
    pub(crate) fn write_item(&self, def_id: DefId, out: &mut String) {
        let memo = !self.by_definition.get();
        let items = if self.exporting.get() {
            &self.exported_items
        } else {
            &self.items
        };
        if memo && let Some(path) = items.borrow().get(&def_id) {
            out.push_str(path);
            return;
        }
        let from = out.len();
        match self.shape(def_id) {
            Shape::Plain(parent) => self.print_plain(def_id, parent, out),
            _ => self.print_path(def_id, None, out),
        }
        if memo {
            let path: Rc<str> = Rc::from(&out[from..]);
            items.borrow_mut().insert(def_id, path);
        }
    }

    /// Appends the label of `krate`, nothing for the local crate; its mark when exporting.
    fn write_label(&self, krate: CrateNum, out: &mut String) {
        if self.exporting.get() {
            let name = self.tcx.crate_name(krate);
            let id = self.tcx.stable_crate_id(krate).as_u64();
            write_crate_mark(
                CrateMark::Crate {
                    id,
                    name: name.as_str(),
                },
                out,
            );
        } else if let Some(label) = self.crates.label(krate) {
            out.push_str(label);
        }
    }

    /// Appends the label of `std`; its mark when exporting.
    fn write_std_label(&self, out: &mut String) {
        if self.exporting.get() {
            write_crate_mark(CrateMark::Std, out);
        } else {
            out.push_str(self.crates.std_label());
        }
    }

    /// Appends the definition path of `def_id` without arguments: the path of the modules that
    /// define the items that it names, never a public path elsewhere (`dep::inner::Foo::make`
    /// where `dep` re-exports `inner::Foo`).
    pub(crate) fn write_definition_path(&self, def_id: DefId, out: &mut String) {
        self.by_definition.set(true);
        self.write_item(def_id, out);
        self.by_definition.set(false);
    }

    /// Appends the path of the instance of `def_id` with `args` (`std::vec::Vec::<u8>::push`).
    pub(crate) fn write_instance(&self, def_id: DefId, args: GenericArgs<'tcx>, out: &mut String) {
        self.print_path(def_id, Some(args), out);
    }

    /// Appends `ty` (`std::vec::Vec<u8>`, `&[u8]`, `{closure@f::<u8>::{closure#0}}`).
    pub(crate) fn write_ty(&self, ty: Ty<'tcx>, out: &mut String) {
        let tcx = self.tcx;
        match *ty.kind() {
            TyKind::Bool => out.push_str("bool"),
            TyKind::Char => out.push_str("char"),
            TyKind::Str => out.push_str("str"),
            TyKind::Never => out.push('!'),
            TyKind::Int(int) => out.push_str(int.name_str()),
            TyKind::Uint(uint) => out.push_str(uint.name_str()),
            TyKind::Float(float) => out.push_str(float.name_str()),
            TyKind::Adt(adt, args) => {
                self.write_item(adt.did(), out);
                self.write_args(adt.did(), args.as_slice(), false, out);
            }
            TyKind::Foreign(def_id) => self.write_item(def_id, out),
            TyKind::Array(elem, len) => {
                out.push('[');
                self.write_ty(elem, out);
                out.push_str("; ");
                self.write_const(len, out);
                out.push(']');
            }
            TyKind::Slice(elem) => {
                out.push('[');
                self.write_ty(elem, out);
                out.push(']');
            }
            TyKind::RawPtr(inner, mutability) => {
                out.push_str(if mutability.is_mut() {
                    "*mut "
                } else {
                    "*const "
                });
                self.write_ty(inner, out);
            }
            TyKind::Ref(_, inner, mutability) => {
                out.push_str(if mutability.is_mut() { "&mut " } else { "&" });
                self.write_ty(inner, out);
            }
            TyKind::FnPtr(sig_tys, header) => {
                let sig_tys = sig_tys.skip_binder();
                self.write_fn_sig(
                    header.safety().is_unsafe(),
                    header.abi(),
                    header.c_variadic(),
                    sig_tys.inputs(),
                    sig_tys.output(),
                    out,
                );
            }
            TyKind::FnDef(def_id, args) => {
                let args = args.skip_binder();
                let sig = tcx
                    .fn_sig(def_id)
                    .instantiate(tcx, args)
                    .skip_normalization()
                    .skip_binder();
                self.write_fn_sig(
                    sig.safety().is_unsafe(),
                    sig.abi(),
                    sig.c_variadic(),
                    sig.inputs(),
                    sig.output(),
                    out,
                );
                out.push_str(" {");
                self.print_path(def_id, Some(args), out);
                out.push('}');
            }
            TyKind::Dynamic(predicates, _) => self.write_dyn(predicates, out),
            TyKind::Closure(def_id, args) | TyKind::CoroutineClosure(def_id, args) => {
                self.write_anon_ty("closure", def_id, args, out);
            }
            TyKind::Coroutine(def_id, args) => self.write_anon_ty("coroutine", def_id, args, out),
            TyKind::CoroutineWitness(def_id, args) => {
                self.write_anon_ty("witness", def_id, args, out);
            }
            TyKind::Tuple(types) => {
                out.push('(');
                for (index, ty) in types.iter().enumerate() {
                    if index > 0 {
                        out.push_str(", ");
                    }
                    self.write_ty(ty, out);
                }
                if types.len() == 1 {
                    out.push(',');
                }
                out.push(')');
            }
            TyKind::Alias(_, alias) => match alias.kind {
                ty::AliasTyKind::Projection { def_id } => {
                    let trait_id = tcx.parent(def_id);
                    out.push('<');
                    self.write_ty(alias.args.type_at(0), out);
                    out.push_str(" as ");
                    self.write_item(trait_id, out);
                    self.write_args(trait_id, alias.args.as_slice(), false, out);
                    out.push_str(">::");
                    self.write_segment(def_id, out);
                    self.write_args(def_id, alias.args.as_slice(), false, out);
                }
                ty::AliasTyKind::Inherent { def_id } => {
                    self.print_path(def_id, Some(alias.args), out);
                }
                ty::AliasTyKind::Opaque { def_id } => {
                    out.push_str("{opaque@");
                    self.print_path(def_id, None, out);
                    out.push('}');
                }
                ty::AliasTyKind::Free { def_id } => {
                    self.write_item(def_id, out);
                    self.write_args(def_id, alias.args.as_slice(), false, out);
                }
            },
            TyKind::Param(param) => {
                let name = param.name.as_str();
                // The parameter of an `impl Trait` argument is named by its bounds as the source
                // writes them (`impl IntoIterator<Item = &'a u8>`).
                if name.starts_with("impl ") {
                    out.push_str(&spell_type_text(name));
                } else {
                    out.push_str(name);
                }
            }
            TyKind::Pat(..)
            | TyKind::View(..)
            | TyKind::UnsafeBinder(_)
            | TyKind::Bound(..)
            | TyKind::Placeholder(_)
            | TyKind::Infer(_)
            | TyKind::Error(_) => {
                let _ = write!(out, "{ty}");
            }
        }
    }

    /// Where the path of `def_id` comes from.
    fn shape(&self, def_id: DefId) -> Shape {
        let tcx = self.tcx;
        let key = tcx.def_key(def_id);
        let Some(index) = key.parent else {
            return Shape::Root;
        };
        let parent = DefId {
            krate: def_id.krate,
            index,
        };
        let kind = match key.disambiguated_data.data {
            DefPathData::Closure => "closure",
            DefPathData::SyntheticCoroutineBody => "synthetic",
            DefPathData::AnonConst => "constant",
            DefPathData::OpaqueTy => "opaque",
            DefPathData::Ctor => return Shape::Ctor(parent),
            _ => {
                return match tcx.def_kind(parent) {
                    DefKind::Impl { of_trait } => Shape::ImplItem {
                        impl_id: parent,
                        of_trait,
                    },
                    DefKind::Trait => Shape::TraitItem(parent),
                    _ => Shape::Plain(parent),
                };
            }
        };
        Shape::Anon {
            parent,
            kind,
            index: key.disambiguated_data.disambiguator,
        }
    }

    /// Appends the path of `def_id`, with `args` when they are known.
    fn print_path(&self, def_id: DefId, args: Option<GenericArgs<'tcx>>, out: &mut String) {
        match self.shape(def_id) {
            Shape::Root => self.write_crate(def_id, out),
            Shape::Anon {
                parent,
                kind,
                index,
            } => {
                self.print_path(parent, args, out);
                let _ = write!(out, "::{{{kind}#{index}}}");
            }
            Shape::Ctor(parent) if self.tcx.def_kind(parent) == DefKind::Variant => {
                // The constructor of a variant takes the arguments of its enum.
                let adt = self.tcx.parent(parent);
                self.write_item(adt, out);
                if let Some(args) = args {
                    self.write_args(adt, args.as_slice(), true, out);
                }
                out.push_str("::");
                self.write_segment(parent, out);
            }
            Shape::Ctor(parent) => self.print_path(parent, args, out),
            Shape::ImplItem { impl_id, of_trait } => {
                self.print_impl_item(def_id, impl_id, of_trait, args, out);
            }
            Shape::TraitItem(trait_id) => self.print_trait_item(def_id, trait_id, args, out),
            Shape::Plain(_) => {
                self.write_item(def_id, out);
                if let Some(args) = args {
                    self.write_args(def_id, args.as_slice(), true, out);
                }
            }
        }
    }

    /// Appends the path of `def_id`, a child of `parent` that is no associated item: its public
    /// path when it is an item of another crate that has one, else the path of its parent and its
    /// name. The path of a module is its definition path.
    fn print_plain(&self, def_id: DefId, mut parent: DefId, out: &mut String) {
        let tcx = self.tcx;
        if tcx.def_kind(parent) == DefKind::ForeignMod {
            parent = tcx.parent(parent);
        }
        let in_module = tcx.def_kind(parent) == DefKind::Mod;
        if in_module
            && (!def_id.is_local() || self.exporting.get())
            && !self.by_definition.get()
            && let Some((segments, hidden)) = self.paths.path(def_id)
        {
            if !hidden && self.spelling.spells_std(def_id.krate, &segments) {
                self.write_std_label(out);
            } else {
                self.write_label(def_id.krate, out);
            }
            for segment in segments {
                out.push_str("::");
                out.push_str(segment.as_str());
            }
            return;
        }
        let from = out.len();
        if in_module {
            self.write_module(parent, out);
        } else {
            self.print_path(parent, None, out);
        }
        if out.len() > from {
            out.push_str("::");
        }
        self.write_segment(def_id, out);
    }

    /// Appends the definition path of `module`: the label of its crate and the names of the
    /// modules down to it, or, for a module in the body of a function, the path of that function
    /// and the names of the modules below it.
    fn write_module(&self, module: DefId, out: &mut String) {
        let tcx = self.tcx;
        let mut modules: SmallVec<[DefId; 8]> = SmallVec::new();
        let mut current = module;
        let from = out.len();
        loop {
            let Some(parent) = tcx.opt_parent(current) else {
                self.write_crate(current, out);
                break;
            };
            modules.push(current);
            if tcx.def_kind(parent) != DefKind::Mod {
                self.print_path(parent, None, out);
                break;
            }
            current = parent;
        }
        for &module in modules.iter().rev() {
            if out.len() > from {
                out.push_str("::");
            }
            self.write_segment(module, out);
        }
    }

    /// Appends the label of the crate of `root`, nothing for the local crate unless exporting.
    fn write_crate(&self, root: DefId, out: &mut String) {
        self.write_label(root.krate, out);
    }

    /// Appends the name of `def_id` in its parent, and `#N` for the `N`th item of that name there
    /// (`#test` for an item of the test harness).
    fn write_segment(&self, def_id: DefId, out: &mut String) {
        let key = self.tcx.def_key(def_id);
        let data = key.disambiguated_data;
        match data.data.get_opt_name() {
            Some(name) => out.push_str(name.as_str()),
            None => {
                let _ = write!(out, "{}", data.data);
            }
        }
        let mut index = data.disambiguator;
        if def_id.is_local()
            && self.tcx.sess.is_test_crate()
            && let Some(parent) = key.parent
        {
            let parent = DefId {
                krate: def_id.krate,
                index: parent,
            };
            if let Some(harness) = self.harness_items().get(&(parent, data.data)) {
                if harness.contains(&index) {
                    out.push_str("#test");
                    return;
                }
                let earlier = harness.iter().filter(|&&other| other < index).count();
                index -= u32::try_from(earlier).unwrap_or(index);
            }
        }
        if index > 0 {
            let _ = write!(out, "#{index}");
        }
    }

    /// The items of the test harness of the local crate: the `static` of each test that
    /// `#[test]`, `#[bench]` or `#[test_case]` adds, and the harness `main`.
    fn harness_items(&self) -> &HarnessItems {
        self.harness.get_or_init(|| {
            let tcx = self.tcx;
            let mut items = HarnessItems::default();
            for local in tcx.hir_crate_items(()).definitions() {
                let def_id = local.to_def_id();
                if !matches!(tcx.def_kind(def_id), DefKind::Static { .. } | DefKind::Fn) {
                    continue;
                }
                let is_harness = match tcx.def_span(def_id).ctxt().outer_expn_data().kind {
                    ExpnKind::Macro(MacroKind::Attr, name) => {
                        matches!(name, sym::test | sym::bench | sym::test_case)
                    }
                    ExpnKind::AstPass(AstPass::TestHarness) => true,
                    _ => false,
                };
                let key = tcx.def_key(def_id);
                if is_harness && let Some(parent) = key.parent {
                    let DisambiguatedDefPathData {
                        data,
                        disambiguator,
                    } = key.disambiguated_data;
                    let parent = DefId {
                        krate: def_id.krate,
                        index: parent,
                    };
                    items.entry((parent, data)).or_default().push(disambiguator);
                }
            }
            items
        })
    }

    /// Appends the path of the associated item `def_id` of `impl_id`: `<Ty as Trait<A>>::m` for
    /// a trait impl, `Ty::<A>::m`, `str::m` or `<[T]>::m` for an inherent one; with the arguments
    /// of `def_id` itself when `args` are known.
    fn print_impl_item(
        &self,
        def_id: DefId,
        impl_id: DefId,
        of_trait: bool,
        args: Option<GenericArgs<'tcx>>,
        out: &mut String,
    ) {
        let tcx = self.tcx;
        let count = tcx.generics_of(impl_id).count();
        let identity;
        let impl_args = match &args {
            Some(args) if args.len() >= count => &args.as_slice()[..count],
            _ => {
                identity = GenericArgs::identity_for_item(tcx, impl_id);
                identity.as_slice()
            }
        };
        let mut mark = None;
        if of_trait {
            let trait_ref = tcx
                .impl_trait_ref(impl_id)
                .instantiate(tcx, impl_args)
                .skip_normalization();
            self.write_trait_header(trait_ref, out);
            mark = self.impl_mark(impl_id, trait_ref.def_id);
        } else {
            let self_ty = tcx
                .type_of(impl_id)
                .instantiate(tcx, impl_args)
                .skip_normalization();
            self.write_self_ty(self_ty, out);
        }
        out.push_str("::");
        self.write_segment(def_id, out);
        if let Some(mark) = mark {
            let _ = write!(out, "#{mark}");
        }
        if let Some(args) = args {
            self.write_args(def_id, args.as_slice(), true, out);
        }
    }

    /// Appends `<Ty as Trait<A>>`, the header of the trait impl of `trait_ref`.
    fn write_trait_header(&self, trait_ref: ty::TraitRef<'tcx>, out: &mut String) {
        out.push('<');
        self.write_ty(trait_ref.self_ty(), out);
        out.push_str(" as ");
        self.write_item(trait_ref.def_id, out);
        self.write_args(trait_ref.def_id, trait_ref.args.as_slice(), false, out);
        out.push('>');
    }

    /// The mark of the methods of `impl_id`, an impl of `trait_id`, when its header prints like
    /// that of another impl of `trait_id`: its place among them by their depth in the
    /// specialization graph, then by their definition; none for the first. Such impls specialize
    /// one another, or coherence accepts them for types that differ in what does not print
    /// (`fn(&u8)` and `for<'a> fn(&'a u8)`). Headers that print alike have one simplified self
    /// type, so the printer prints the headers of the impls of that type only, and marks them all
    /// at once.
    fn impl_mark(&self, impl_id: DefId, trait_id: DefId) -> Option<usize> {
        if let Some(&mark) = self.impl_marks.borrow().get(&impl_id) {
            return mark;
        }
        let tcx = self.tcx;
        let header = |impl_id: DefId| {
            tcx.impl_trait_ref(impl_id)
                .instantiate_identity()
                .skip_normalization()
        };
        let impls = tcx.trait_impls_of(trait_id);
        // The bucket of `trait_impls_of`, which simplifies the self type of each impl like this.
        let simplified = simplify_type(
            tcx,
            header(impl_id).self_ty(),
            TreatParams::InstantiateWithInfer,
        );
        let candidates = match simplified {
            Some(simplified) => impls
                .non_blanket_impls()
                .get(&simplified)
                .map_or(&[][..], Vec::as_slice),
            None => impls.blanket_impls(),
        };
        let mut headers: Vec<(String, DefId)> = Vec::new();
        if candidates.len() > 1 {
            headers.reserve_exact(candidates.len());
            for &other in candidates {
                let mut text = String::new();
                self.write_trait_header(header(other), &mut text);
                headers.push((text, other));
            }
            headers.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        }
        let mut marks = self.impl_marks.borrow_mut();
        marks.insert(impl_id, None);
        for alike in headers.chunk_by(|a, b| a.0 == b.0) {
            if let [(_, other)] = alike {
                marks.insert(*other, None);
                continue;
            }
            // The impls above `impl_id` in the specialization graph. The graph of a crate holds no
            // parent for most impls of other crates; their ancestors read it from the metadata of
            // their crate, so every crate finds the depth that the crate of the impl finds.
            let trait_def = tcx.trait_def(trait_id);
            let depth = |impl_id: DefId| {
                trait_def.ancestors(tcx, impl_id).map_or(0, |ancestors| {
                    ancestors
                        .skip(1)
                        .take_while(|node| !node.is_from_trait())
                        .count()
                })
            };
            let mut places: Vec<(usize, DefId)> = alike
                .iter()
                .map(|&(_, other)| (depth(other), other))
                .collect();
            places.sort_unstable_by_key(|&(depth, other)| (depth, other.krate, other.index));
            for (place, &(_, other)) in places.iter().enumerate() {
                marks.insert(other, (place > 0).then_some(place));
            }
        }
        marks[&impl_id]
    }

    /// Appends the self type of an inherent impl as the start of a path: an ADT or a foreign type
    /// by its path and its arguments in turbofish, a primitive by its name, any other type in
    /// angle brackets.
    fn write_self_ty(&self, self_ty: Ty<'tcx>, out: &mut String) {
        match *self_ty.kind() {
            TyKind::Adt(adt, args) => {
                self.write_item(adt.did(), out);
                self.write_args(adt.did(), args.as_slice(), true, out);
            }
            TyKind::Foreign(def_id) => self.write_item(def_id, out),
            TyKind::Bool
            | TyKind::Char
            | TyKind::Str
            | TyKind::Int(_)
            | TyKind::Uint(_)
            | TyKind::Float(_) => self.write_ty(self_ty, out),
            _ => {
                out.push('<');
                self.write_ty(self_ty, out);
                out.push('>');
            }
        }
    }

    /// Appends the path of the associated item `def_id` of `trait_id`: `Trait::m`, or with
    /// `args` `<Self as Trait<A>>::m` and the arguments of `def_id` itself.
    fn print_trait_item(
        &self,
        def_id: DefId,
        trait_id: DefId,
        args: Option<GenericArgs<'tcx>>,
        out: &mut String,
    ) {
        let self_ty = args
            .filter(|args| args.len() >= self.tcx.generics_of(trait_id).count())
            .and_then(|args| Some((args, args.first()?.as_type()?)));
        let Some((args, self_ty)) = self_ty else {
            self.write_item(trait_id, out);
            out.push_str("::");
            self.write_segment(def_id, out);
            return;
        };
        out.push('<');
        self.write_ty(self_ty, out);
        out.push_str(" as ");
        self.write_item(trait_id, out);
        self.write_args(trait_id, args.as_slice(), false, out);
        out.push_str(">::");
        self.write_segment(def_id, out);
        self.write_args(def_id, args.as_slice(), true, out);
    }

    /// Appends the own arguments of `def_id` from `args` (those of its parents first), without
    /// lifetimes and the trailing ones equal to their default, in turbofish (`::<A>`) or in type
    /// syntax (`<A>`); nothing when none is left.
    fn write_args(
        &self,
        def_id: DefId,
        args: &[GenericArg<'tcx>],
        turbofish: bool,
        out: &mut String,
    ) {
        let tcx = self.tcx;
        let generics = tcx.generics_of(def_id);
        if args.len() < generics.count() {
            return;
        }
        let mut open = false;
        for arg in generics.own_args_no_defaults(tcx, args) {
            if matches!(arg.kind(), GenericArgKind::Lifetime(_)) {
                continue;
            }
            if open {
                out.push_str(", ");
            } else {
                out.push_str(if turbofish { "::<" } else { "<" });
                open = true;
            }
            self.write_arg(*arg, out);
        }
        if open {
            out.push('>');
        }
    }

    /// Appends a type or constant argument.
    fn write_arg(&self, arg: GenericArg<'tcx>, out: &mut String) {
        match arg.kind() {
            GenericArgKind::Type(ty) => self.write_ty(ty, out),
            GenericArgKind::Const(constant) => self.write_const(constant, out),
            GenericArgKind::Lifetime(_) => {}
        }
    }

    /// Appends a constant: its value when it has one ([`Self::evaluated`]), a `usize` by its
    /// number; an anonymous constant of the analyzed crate that depends on generic parameters by
    /// the expression that its HIR holds, on one line; any other by the compiler's printing.
    fn write_const(&self, constant: ty::Const<'tcx>, out: &mut String) {
        let constant = self.evaluated(constant);
        if let Some(value) = constant.try_to_target_usize(self.tcx) {
            let _ = write!(out, "{value}");
        } else if let ty::ConstKind::Alias(_, alias) = constant.kind()
            && let ty::AliasConstKind::Anon { def_id } = alias.kind
            && let Some(def_id) = def_id.as_local()
        {
            // The compiler prints the source text of the constant, which holds the metavariables
            // of the macro that writes it (`{ N * $k }`); the HIR holds what the macro expands to.
            let hir_id = self.tcx.local_def_id_to_hir_id(def_id);
            let text = rustc_hir_pretty::id_to_string(&self.tcx, hir_id);
            for (index, word) in text.split_whitespace().enumerate() {
                if index > 0 {
                    out.push(' ');
                }
                out.push_str(word);
            }
        } else {
            let _ = write!(out, "{constant}");
        }
    }

    /// `constant` evaluated as the compiler normalizes it when it is an alias with a value: an
    /// anonymous constant (`{ nlimbs(128) }`, the array length `sizes::U32::USIZE`) or a named one.
    /// One without generic parameters evaluates without where-clauses; an anonymous constant with
    /// them under the where-clauses of the item that holds it, which declares them. Any other stays
    /// as it is: a projection of a parameter has no value.
    fn evaluated(&self, constant: ty::Const<'tcx>) -> ty::Const<'tcx> {
        let ty::ConstKind::Alias(_, alias) = constant.kind() else {
            return constant;
        };
        let typing_env = if !constant.has_param() {
            TypingEnv::fully_monomorphized()
        } else if let ty::AliasConstKind::Anon { def_id } = alias.kind {
            TypingEnv::non_body_analysis(self.tcx, def_id)
        } else {
            return constant;
        };
        self.tcx
            .try_normalize_erasing_regions(typing_env, Unnormalized::new(constant))
            .unwrap_or(constant)
    }

    /// Appends `{kind@path}` for the closure-like type of `def_id` with `args`.
    fn write_anon_ty(&self, kind: &str, def_id: DefId, args: GenericArgs<'tcx>, out: &mut String) {
        out.push('{');
        out.push_str(kind);
        out.push('@');
        self.print_path(def_id, Some(args), out);
        out.push('}');
    }

    /// Appends `unsafe extern "C" fn(A, B, ...) -> R`, with what applies.
    fn write_fn_sig(
        &self,
        is_unsafe: bool,
        abi: ExternAbi,
        c_variadic: bool,
        inputs: &[Ty<'tcx>],
        output: Ty<'tcx>,
        out: &mut String,
    ) {
        if is_unsafe {
            out.push_str("unsafe ");
        }
        if abi != ExternAbi::Rust {
            let _ = write!(out, "extern \"{}\" ", abi.as_str());
        }
        out.push_str("fn");
        self.write_signature(inputs, c_variadic, Some(output), out);
    }

    /// Appends `(A, B, ...) -> R`, without `-> R` where `output` is `()` or unknown.
    fn write_signature(
        &self,
        inputs: &[Ty<'tcx>],
        c_variadic: bool,
        output: Option<Ty<'tcx>>,
        out: &mut String,
    ) {
        out.push('(');
        for (index, input) in inputs.iter().enumerate() {
            if index > 0 {
                out.push_str(", ");
            }
            self.write_ty(*input, out);
        }
        if c_variadic {
            out.push_str(if inputs.is_empty() { "..." } else { ", ..." });
        }
        out.push(')');
        if let Some(output) = output
            && !output.is_unit()
        {
            out.push_str(" -> ");
            self.write_ty(output, out);
        }
    }

    /// Appends `dyn Trait<A, Assoc = T> + Auto`: the principal trait with its arguments and
    /// associated types, or with its arguments in parentheses and its output for the traits of
    /// closures (`Fn`, `FnMut`, `FnOnce` and their async forms) as the source writes them
    /// (`dyn Fn(A, B) -> R`, `dyn FnMut(u8)`), then the auto traits by their paths, bytewise.
    fn write_dyn(
        &self,
        predicates: &'tcx ty::List<ty::PolyExistentialPredicate<'tcx>>,
        out: &mut String,
    ) {
        let tcx = self.tcx;
        out.push_str("dyn ");
        let mut wrote = false;
        if let Some(principal) = predicates.principal() {
            let trait_ref = tcx
                .instantiate_bound_regions_with_erased(principal)
                .with_self_ty(tcx, tcx.types.trait_object_dummy_self);
            self.write_item(trait_ref.def_id, out);
            let projections: SmallVec<[_; 1]> = predicates
                .projection_bounds()
                .map(|projection| tcx.instantiate_bound_regions_with_erased(projection))
                .collect();
            let closure_inputs = (tcx.fn_trait_kind_from_def_id(trait_ref.def_id).is_some()
                || tcx
                    .async_fn_trait_kind_from_def_id(trait_ref.def_id)
                    .is_some())
            .then(|| trait_ref.args.types().nth(1))
            .flatten()
            .and_then(|inputs| match *inputs.kind() {
                TyKind::Tuple(inputs) => Some(inputs),
                _ => None,
            })
            .filter(|_| {
                projections
                    .iter()
                    .all(|projection| tcx.item_name(projection.def_id) == sym::Output)
            });
            if let Some(inputs) = closure_inputs {
                let output = projections
                    .first()
                    .and_then(|projection| projection.term.as_type());
                self.write_signature(inputs, false, output, out);
            } else {
                let mut open = false;
                let mut separate = |out: &mut String| {
                    out.push_str(if open { ", " } else { "<" });
                    open = true;
                };
                let generics = tcx.generics_of(trait_ref.def_id);
                for arg in generics.own_args_no_defaults(tcx, trait_ref.args.as_slice()) {
                    if !matches!(arg.kind(), GenericArgKind::Lifetime(_)) {
                        separate(out);
                        self.write_arg(*arg, out);
                    }
                }
                for projection in &projections {
                    separate(out);
                    out.push_str(tcx.item_name(projection.def_id).as_str());
                    out.push_str(" = ");
                    if let Some(ty) = projection.term.as_type() {
                        self.write_ty(ty, out);
                    } else if let Some(constant) = projection.term.as_const() {
                        self.write_const(constant, out);
                    }
                }
                if open {
                    out.push('>');
                }
            }
            wrote = true;
        }
        let mut auto_traits: SmallVec<[String; 2]> = predicates
            .auto_traits()
            .map(|def_id| {
                let mut path = String::new();
                self.write_item(def_id, &mut path);
                path
            })
            .collect();
        auto_traits.sort_unstable();
        for path in auto_traits {
            if wrote {
                out.push_str(" + ");
            }
            out.push_str(&path);
            wrote = true;
        }
    }

    /// Appends `<impl Trait<A> for Ty>`, the name of the impl `impl_id` of a trait whose self type
    /// is a type parameter (an open blanket impl).
    pub(crate) fn write_impl(&self, impl_id: DefId, out: &mut String) {
        let trait_ref = self
            .tcx
            .impl_trait_ref(impl_id)
            .instantiate_identity()
            .skip_normalization();
        out.push_str("<impl ");
        self.write_item(trait_ref.def_id, out);
        self.write_args(trait_ref.def_id, trait_ref.args.as_slice(), false, out);
        out.push_str(" for ");
        self.write_ty(trait_ref.self_ty(), out);
        out.push('>');
    }
}
