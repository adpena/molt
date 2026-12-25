//! What names one source of the program solve.
//!
//! A module has the name an import resolves. A text has no name: no import
//! reaches it, and its bytes are its identity.

use crate::closed_world::evaluated_text::TextMode;

/// The bytes that `eval` or `exec` compiles, and how it parses them. Two sites
/// that evaluate equal bytes in one mode share the body.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TextId {
    pub mode: TextMode,
    /// SHA-256 of the UTF-8 text.
    pub digest: [u8; 32],
}

/// The identity of an admitted source. `N` holds a module name.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum SourceIdentity<N> {
    /// Canonical name in the source catalog, including for script entries.
    Module(N),
    Text(TextId),
}

/// An identity that outlives its catalog.
pub type OwnedSourceIdentity = SourceIdentity<Box<str>>;

impl<N> SourceIdentity<N> {
    /// The name an import resolves. A text has none.
    pub fn module(self) -> Option<N> {
        match self {
            Self::Module(name) => Some(name),
            Self::Text(_) => None,
        }
    }
}

impl SourceIdentity<&str> {
    pub fn to_owned(self) -> OwnedSourceIdentity {
        match self {
            Self::Module(name) => SourceIdentity::Module(name.into()),
            Self::Text(text) => SourceIdentity::Text(text),
        }
    }
}

impl OwnedSourceIdentity {
    pub fn borrowed(&self) -> SourceIdentity<&str> {
        match self {
            Self::Module(name) => SourceIdentity::Module(name),
            Self::Text(text) => SourceIdentity::Text(*text),
        }
    }
}
