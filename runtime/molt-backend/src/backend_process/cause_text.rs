//! The text of each cause in a reply. The closed type of the cause owns it as
//! `Display`, so a variant without a text does not compile.

use std::fmt::Display;

use serde::{Serialize, Serializer};

/// Each cause as its key, its facts and its text. A caller prints the text and
/// needs no table of the keys.
pub(super) fn with_text<T: Serialize + Display, S: Serializer>(
    causes: &[T],
    encoder: S,
) -> Result<S::Ok, S::Error> {
    #[derive(Serialize)]
    struct Told<'a, T> {
        #[serde(flatten)]
        cause: &'a T,
        text: String,
    }
    encoder.collect_seq(causes.iter().map(|cause| Told {
        cause,
        text: cause.to_string(),
    }))
}

/// A cause whose type has no wire form of its own.
pub(super) fn as_text<T: Display, S: Serializer>(cause: &T, encoder: S) -> Result<S::Ok, S::Error> {
    encoder.collect_str(cause)
}

/// The word that a unit variant has on the wire.
pub(super) fn word(value: impl Serialize) -> String {
    match serde_json::to_value(value) {
        Ok(serde_json::Value::String(word)) => word,
        other => unreachable!("a unit variant is one word: {other:?}"),
    }
}
