//! Identifier symbols in two typed domains (`docs/design/rust_compiler_pipeline.md`,
//! "Names resolved once, and one class catalog").
//!
//! A module table is built per source and stays resident across builds, so
//! its ids must not depend on what else a build interned. `LocalSymbol`
//! names a spelling in one module's table; `Symbol` names it in one build.
//! The two types do not compare. The one conversion is a module's
//! [`Relocation`], built once when the module joins a build.
//!
//! Both domains share the generated catalog (`sym::`) at ids `[0, K)`,
//! so a catalog spelling has the same number in every table and build. A
//! change of the catalog changes the compiler fingerprint.

use indexmap::IndexSet;
use std::sync::LazyLock;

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

/// The immutable prefix belongs to the compiler, never to an individual
/// module. The local suffix has the same insertion order as a seeded table.
static CATALOG: LazyLock<IndexSet<&'static str>> =
    LazyLock::new(|| sym::SPELLINGS.into_iter().collect());

#[derive(Clone, Debug, Default)]
struct Spellings {
    dynamic: IndexSet<Box<str>>,
}

impl Spellings {
    fn find(&self, spelling: &str) -> Option<usize> {
        self.dynamic
            .get_index_of(spelling)
            .map(|at| sym::COUNT + at)
            .or_else(|| CATALOG.get_index_of(spelling))
    }

    fn intern(&mut self, spelling: impl AsRef<str> + Into<Box<str>>) -> usize {
        self.find(spelling.as_ref())
            .unwrap_or_else(|| sym::COUNT + self.dynamic.insert_full(spelling.into()).0)
    }

    fn get(&self, index: usize) -> &str {
        if index < sym::COUNT {
            sym::SPELLINGS[index]
        } else {
            &self.dynamic[index - sym::COUNT]
        }
    }
}

fn id(index: usize) -> u32 {
    u32::try_from(index).expect("fewer than 2**32 symbols")
}

/// One module's symbol table. It is filled while the module's table is
/// built and is immutable afterwards.
#[derive(Clone, Debug)]
pub struct LocalSymbols {
    spellings: Spellings,
    /// The catalog ids this module admitted; every table holds them all.
    admitted: [bool; sym::COUNT],
    /// Interner calls: one per identifier occurrence the table admits.
    interned: u64,
}

/// Two tables are equal when they spell the same symbols at the same ids.
impl PartialEq for LocalSymbols {
    fn eq(&self, other: &Self) -> bool {
        self.admitted == other.admitted
            && self
                .spellings
                .dynamic
                .iter()
                .eq(other.spellings.dynamic.iter())
    }
}
impl Eq for LocalSymbols {}

impl Default for LocalSymbols {
    fn default() -> Self {
        Self {
            spellings: Spellings::default(),
            admitted: [false; sym::COUNT],
            interned: 0,
        }
    }
}

impl LocalSymbols {
    pub fn intern(&mut self, spelling: Box<str>) -> LocalSymbol {
        let index = self.spellings.intern(spelling);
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
        let index = self.spellings.intern(spelling);
        self.admit(index)
    }

    pub fn get(&self, symbol: LocalSymbol) -> &str {
        self.spellings.get(symbol.index())
    }

    /// The id of a spelling this table holds. Lookups by spelling are for
    /// spelled inputs at a boundary (a wire premise, a test).
    pub fn find(&self, spelling: &str) -> Option<LocalSymbol> {
        self.spellings
            .find(spelling)
            .map(|index| LocalSymbol(id(index)))
    }

    /// The symbols this module admitted, with their spellings, in id
    /// order: catalog symbols it spells, then its own.
    pub fn spelled(&self) -> impl Iterator<Item = (LocalSymbol, &str)> {
        self.admitted
            .iter()
            .enumerate()
            .filter(|&(_, admitted)| *admitted)
            .map(|(i, _)| (LocalSymbol(id(i)), sym::SPELLINGS[i]))
            .chain(
                self.spellings
                    .dynamic
                    .iter()
                    .enumerate()
                    .map(|(i, text)| (LocalSymbol(id(sym::COUNT + i)), text.as_ref())),
            )
    }

    pub fn len(&self) -> usize {
        sym::COUNT + self.spellings.dynamic.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The interner calls that filled this table (`tree_intern`).
    pub fn interned(&self) -> u64 {
        self.interned
    }
}

/// One build's symbol domain.
#[derive(Debug, Default)]
pub struct Symbols {
    spellings: Spellings,
    /// Interner calls (`build_join`): one per distinct spelling of each
    /// joined module, and one per spelled input at a boundary.
    joined: u64,
}

impl Symbols {
    /// The build's symbol for a spelled input.
    pub fn intern(&mut self, spelling: &str) -> Symbol {
        self.joined += 1;
        Symbol(id(self.spellings.intern(spelling)))
    }

    pub fn find(&self, spelling: &str) -> Option<Symbol> {
        self.spellings.find(spelling).map(|index| Symbol(id(index)))
    }

    pub fn get(&self, symbol: Symbol) -> &str {
        self.spellings.get(symbol.index())
    }

    /// Join one module table to this build: one interner call per
    /// distinct spelling the module holds beyond the catalog.
    pub fn join(&mut self, table: &LocalSymbols) -> Relocation {
        let symbols = table
            .spellings
            .dynamic
            .iter()
            .map(|name| self.intern(name))
            .collect();
        Relocation { symbols }
    }

    /// The interner calls this build made (`build_join`).
    pub fn joined(&self) -> u64 {
        self.joined
    }
}

/// Only the module's own spellings need a relocation slot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Relocation {
    symbols: Vec<Symbol>,
}

impl Relocation {
    pub fn symbol(&self, local: LocalSymbol) -> Symbol {
        local
            .catalog()
            .unwrap_or_else(|| self.symbols[local.index() - sym::COUNT])
    }

    /// The build symbol of each local id, in local id order.
    pub fn symbols(&self) -> impl Iterator<Item = Symbol> + '_ {
        (0..sym::COUNT)
            .map(|i| Symbol::catalog(id(i)))
            .chain(self.symbols.iter().copied())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_lookup_does_not_admit_a_builtin_or_shift_module_names() {
        let mut build = Symbols::default();
        let mut left = LocalSymbols::default();
        let mut right = LocalSymbols::default();
        let builtin = "len";
        let lookup = left.find(builtin).unwrap();
        assert!(lookup.catalog().unwrap().builtin().is_some());
        assert_eq!(left.get(lookup), builtin);
        assert_eq!(left.spelled().count(), 0);
        let empty = build.join(&left);
        assert_eq!(
            empty.symbols().map(|s| build.get(s)).collect::<Vec<_>>(),
            sym::SPELLINGS
        );
        left.intern_str("first");
        left.intern_str(builtin);
        left.intern(builtin.into());
        left.intern("second".into());
        right.intern_str("second");
        right.intern_str("first");
        assert_eq!(
            left.spelled().map(|(_, s)| s).collect::<Vec<_>>(),
            [builtin, "first", "second"]
        );
        assert_eq!(
            right.spelled().map(|(_, s)| s).collect::<Vec<_>>(),
            ["second", "first"]
        );
        for table in [&left, &right] {
            let map = build.join(table);
            assert_eq!(map.symbols().count(), table.len());
            for (local, spelling) in table.spelled() {
                let global = map.symbol(local);
                assert_eq!(build.get(global), spelling);
                assert_eq!(build.find(spelling), Some(global));
                assert_eq!(map.symbols().nth(local.index()), Some(global));
            }
        }
        assert_eq!(build.joined(), 4);
    }
}
