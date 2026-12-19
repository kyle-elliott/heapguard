//! The names of functions, types and model frames in witnesses, interned per crate analysis: the
//! analysis compares and stores ids, and the builders of reports, caches and diagnostics render
//! the text of a name once, through a [`NameRenderer`].

use heapguard_models::UnresolvedReason;
use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::fmt;
use std::rc::Rc;

/// The name of a function, a type or a model frame in witnesses, interned per crate analysis.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Serialize, Deserialize)]
pub struct NameId(pub u32);

/// How a witness frame shows a name.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Serialize, Deserialize)]
pub enum FrameName {
    /// The function: `{name}`.
    Fn(NameId),
    /// A call without a known callee: `{name} ({reason})`.
    Unresolved(NameId, UnresolvedReason),
    /// A foreign function without a rule: `{name} (FFI)`.
    Foreign(NameId),
}

impl FrameName {
    /// The name that the frame shows.
    #[must_use]
    pub const fn name(self) -> NameId {
        match self {
            Self::Fn(name) | Self::Unresolved(name, _) | Self::Foreign(name) => name,
        }
    }
}

/// The text behind a [`NameId`].
#[derive(Debug, Clone)]
pub enum NameText {
    /// Text of a model (`allocator::allocate`, `RawVec::grow_one`).
    Static(&'static str),
    /// Text of a summary cache or the closed-world index (another crate printed it).
    Owned(Rc<str>),
    /// A name that the compiler side prints on demand, by its index there.
    Compiler(u32),
}

/// The names of one crate analysis; the call graph owns it.
#[derive(Debug, Clone, Default)]
pub struct NameStore {
    /// The text of each name, by its id.
    entries: Vec<NameText>,
    /// The name of each static text.
    statics: FxHashMap<&'static str, NameId>,
    /// The name of each owned text.
    owned: FxHashMap<Rc<str>, NameId>,
}

impl NameStore {
    /// No name yet.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The name of the static `text`, the same for each call with that text.
    pub fn intern_static(&mut self, text: &'static str) -> NameId {
        if let Some(&id) = self.statics.get(text) {
            return id;
        }
        let id = self.push(NameText::Static(text));
        self.statics.insert(text, id);
        id
    }

    /// The name of `text`, the same for each call with that text.
    pub fn intern_owned(&mut self, text: &str) -> NameId {
        if let Some(&id) = self.owned.get(text) {
            return id;
        }
        let text: Rc<str> = Rc::from(text);
        let id = self.push(NameText::Owned(Rc::clone(&text)));
        self.owned.insert(text, id);
        id
    }

    /// The name that the compiler side prints as its entry `index`; the compiler side dedupes
    /// its own entries.
    pub fn push_compiler(&mut self, index: u32) -> NameId {
        self.push(NameText::Compiler(index))
    }

    /// The text behind `id`.
    #[must_use]
    pub fn text(&self, id: NameId) -> &NameText {
        &self.entries[id.0 as usize]
    }

    /// Stores `text` under a new id.
    fn push(&mut self, text: NameText) -> NameId {
        let id = NameId(u32::try_from(self.entries.len()).expect("NameStore exceeds u32::MAX"));
        self.entries.push(text);
        id
    }
}

/// The compiler side of the names: prints its entry `index` ([`NameText::Compiler`]).
pub trait CompilerNames {
    /// Appends the text of the entry `index` to `out`.
    fn write_name(&self, index: u32, out: &mut String);
}

/// Renders the names of one crate analysis, each at most once.
pub struct NameRenderer<'a> {
    store: &'a NameStore,
    compiler: &'a dyn CompilerNames,
    /// The text of each name rendered so far.
    memo: RefCell<FxHashMap<NameId, Rc<str>>>,
}

impl fmt::Debug for NameRenderer<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NameRenderer")
            .field("store", &self.store)
            .field("rendered", &self.memo.borrow().len())
            .finish_non_exhaustive()
    }
}

impl<'a> NameRenderer<'a> {
    /// The renderer of the names of `store`, whose compiler names `compiler` prints.
    #[must_use]
    pub fn new(store: &'a NameStore, compiler: &'a dyn CompilerNames) -> Self {
        Self {
            store,
            compiler,
            memo: RefCell::default(),
        }
    }

    /// The text of `id`.
    #[must_use]
    pub fn name(&self, id: NameId) -> Rc<str> {
        if let Some(text) = self.memo.borrow().get(&id) {
            return Rc::clone(text);
        }
        let text: Rc<str> = match self.store.text(id) {
            NameText::Static(text) => Rc::from(*text),
            NameText::Owned(text) => Rc::clone(text),
            &NameText::Compiler(index) => {
                let mut out = String::new();
                self.compiler.write_name(index, &mut out);
                Rc::from(out)
            }
        };
        self.memo.borrow_mut().insert(id, Rc::clone(&text));
        text
    }

    /// The text of a witness frame.
    #[must_use]
    pub fn frame(&self, frame: FrameName) -> String {
        let name = self.name(frame.name());
        match frame {
            FrameName::Fn(_) => name.as_ref().to_owned(),
            FrameName::Unresolved(_, reason) => format!("{name} ({reason})"),
            FrameName::Foreign(_) => format!("{name} (FFI)"),
        }
    }
}
