//! Interned names carried by named TIR operations.

use std::sync::Arc;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::deterministic_hash::HashSet;

/// Identity of a Python spelling. Most handles share storage within a body.
/// Equality also holds across bodies, whose names can meet during inlining,
/// and across cache loads, whose serialized identity is the spelling.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct TirNameId(Arc<str>);

impl TirNameId {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl From<&str> for TirNameId {
    fn from(name: &str) -> Self {
        Self(Arc::from(name))
    }
}

impl Serialize for TirNameId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for TirNameId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let name = String::deserialize(deserializer)?;
        Ok(Self(Arc::from(name)))
    }
}

/// Construction-time interning; operations keep their handles after the
/// builder releases the lookup table.
#[derive(Default)]
pub(super) struct TirNameInterner(HashSet<Arc<str>>);

impl TirNameInterner {
    pub(super) fn intern(&mut self, name: &str) -> TirNameId {
        let text = self.0.get(name).cloned().unwrap_or_else(|| {
            let text: Arc<str> = Arc::from(name);
            self.0.insert(text.clone());
            text
        });
        TirNameId(text)
    }
}
