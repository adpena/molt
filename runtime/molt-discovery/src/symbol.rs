//! Identifier symbols in two typed domains (`docs/design/rust_compiler_pipeline.md`,
//! "Names resolved once, and one class catalog").
//!
//! A module table is built per source and stays resident across builds, so
//! its ids must not depend on what else a build interned. `LocalSymbol`
//! names a spelling in one module's table; `Symbol` names it in one build.
//! The two types do not compare. The one conversion is a module's
//! [`Relocation`], built once when the module joins a build.
//!
//! Both domains pre-seed the generated catalog (`sym::`) at ids `[0, K)`,
//! so a catalog spelling has the same number in every table and build. A
//! change of the catalog changes the compiler fingerprint.

use indexmap::IndexSet;

pub use crate::catalog_generated::sym;

/// A spelling in one build's domain.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Symbol(u32);

impl Symbol {
    /// The catalog symbol with this id. Only the generated `sym` module
    /// names catalog ids.
    pub(crate) const fn catalog(index: u32) -> Self {
        Self(index)
    }

    pub const fn index(self) -> usize {
        self.0 as usize
    }

    /// The spelling of a catalog symbol; `None` for a program spelling,
    /// which only its build's [`Symbols`] can spell.
    pub fn catalog_spelling(self) -> Option<&'static str> {
        sym::SPELLINGS.get(self.index()).copied()
    }

    /// The builtin this symbol names, with the `builtins` member that
    /// guards it: one array load, no spelling.
    pub fn builtin(
        self,
    ) -> Option<(
        molt_python_identity::PythonIdentity,
        molt_python_identity::PythonMember,
    )> {
        sym::BUILTINS.get(self.index()).copied().flatten()
    }
}

/// A spelling in one module table's domain.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LocalSymbol(u32);

impl LocalSymbol {
    /// Catalog slots are seeded in the same order in every local table.
    pub(crate) const fn from_catalog(symbol: Symbol) -> Self {
        assert!(symbol.index() < sym::SPELLINGS.len());
        Self(symbol.0)
    }

    pub fn index(self) -> usize {
        self.0 as usize
    }

    #[cfg(test)]
    pub(crate) fn from_index(index: u32) -> Self {
        Self(index)
    }

    /// The catalog symbol this id names, with no relocation: catalog ids
    /// are the same in every domain.
    pub fn catalog(self) -> Option<Symbol> {
        (self.index() < sym::SPELLINGS.len()).then_some(Symbol(self.0))
    }
}

fn seeded() -> IndexSet<Box<str>> {
    sym::SPELLINGS
        .iter()
        .map(|&spelling| spelling.into())
        .collect()
}

fn id(index: usize) -> u32 {
    u32::try_from(index).expect("fewer than 2**32 symbols")
}

/// One module's symbol table. It is filled while the module's table is
/// built and is immutable afterwards.
#[derive(Clone, Debug)]
pub struct LocalSymbols {
    spellings: IndexSet<Box<str>>,
    /// The catalog ids this module admitted; every table holds them all.
    admitted: [bool; sym::COUNT],
    /// Interner calls: one per identifier occurrence the table admits.
    interned: u64,
}

/// Two tables are equal when they spell the same symbols at the same ids.
impl PartialEq for LocalSymbols {
    fn eq(&self, other: &Self) -> bool {
        self.admitted == other.admitted && self.spellings.iter().eq(other.spellings.iter())
    }
}
impl Eq for LocalSymbols {}

impl Default for LocalSymbols {
    fn default() -> Self {
        Self {
            spellings: seeded(),
            admitted: [false; sym::COUNT],
            interned: 0,
        }
    }
}

impl LocalSymbols {
    pub fn intern(&mut self, spelling: Box<str>) -> LocalSymbol {
        let index = self.spellings.insert_full(spelling).0;
        self.admit(index)
    }

    fn admit(&mut self, index: usize) -> LocalSymbol {
        self.interned += 1;
        if let Some(admitted) = self.admitted.get_mut(index) {
            *admitted = true;
        }
        LocalSymbol(id(index))
    }

    pub fn intern_str(&mut self, spelling: &str) -> LocalSymbol {
        match self.spellings.get_index_of(spelling) {
            Some(index) => self.admit(index),
            None => self.intern(spelling.into()),
        }
    }

    pub fn get(&self, symbol: LocalSymbol) -> &str {
        &self.spellings[symbol.index()]
    }

    /// The id of a spelling this table holds. Lookups by spelling are for
    /// spelled inputs at a boundary (a wire premise, a test).
    pub fn find(&self, spelling: &str) -> Option<LocalSymbol> {
        self.spellings
            .get_index_of(spelling)
            .map(|index| LocalSymbol(id(index)))
    }

    /// The symbols this module admitted, with their spellings, in id
    /// order: catalog symbols it spells, then its own.
    pub fn spelled(&self) -> impl Iterator<Item = (LocalSymbol, &str)> {
        self.spellings
            .iter()
            .enumerate()
            .filter(|&(index, _)| self.admitted.get(index).copied().unwrap_or(true))
            .map(|(index, spelling)| (LocalSymbol(id(index)), &**spelling))
    }

    pub fn len(&self) -> usize {
        self.spellings.len()
    }

    pub fn is_empty(&self) -> bool {
        self.spellings.is_empty()
    }

    /// The interner calls that filled this table (`tree_intern`).
    pub fn interned(&self) -> u64 {
        self.interned
    }
}

/// One build's symbol domain.
#[derive(Debug)]
pub struct Symbols {
    spellings: IndexSet<Box<str>>,
    /// Interner calls (`build_join`): one per distinct spelling of each
    /// joined module, and one per spelled input at a boundary.
    joined: u64,
}

impl Default for Symbols {
    fn default() -> Self {
        Self {
            spellings: seeded(),
            joined: 0,
        }
    }
}

impl Symbols {
    /// The build's symbol for a spelled input.
    pub fn intern(&mut self, spelling: &str) -> Symbol {
        self.joined += 1;
        match self.spellings.get_index_of(spelling) {
            Some(index) => Symbol(id(index)),
            None => Symbol(id(self.spellings.insert_full(spelling.into()).0)),
        }
    }

    pub fn find(&self, spelling: &str) -> Option<Symbol> {
        self.spellings
            .get_index_of(spelling)
            .map(|index| Symbol(id(index)))
    }

    pub fn get(&self, symbol: Symbol) -> &str {
        &self.spellings[symbol.index()]
    }

    /// Join one module table to this build: one interner call per
    /// distinct spelling the module holds beyond the catalog.
    pub fn join(&mut self, table: &LocalSymbols) -> Relocation {
        let catalog = sym::SPELLINGS.len();
        let symbols = (0..catalog)
            .map(|index| Symbol(id(index)))
            .chain(
                table
                    .spellings
                    .iter()
                    .skip(catalog)
                    .map(|spelling| self.intern(spelling)),
            )
            .collect();
        Relocation { symbols }
    }

    /// The interner calls this build made (`build_join`).
    pub fn joined(&self) -> u64 {
        self.joined
    }
}

/// One module's map from its table into a build: one array load per use.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Relocation {
    symbols: Vec<Symbol>,
}

impl Relocation {
    pub fn symbol(&self, local: LocalSymbol) -> Symbol {
        self.symbols[local.index()]
    }

    /// The build symbol of each local id, in local id order.
    pub fn symbols(&self) -> impl Iterator<Item = Symbol> + '_ {
        self.symbols.iter().copied()
    }
}
