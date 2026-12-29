//! Function cache operation records. JSON keeps the named struct. The binary
//! record has a required prefix followed by present fields in bit order.
//! Both readers produce the same artifact for relocation and verification.

use super::{TirOpArtifact, TirOpArtifactRef};
use serde::de::{DeserializeOwned, Error, SeqAccess, Visitor, value::StrDeserializer};
use serde::ser::SerializeTuple;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::fmt;
use std::marker::PhantomData;

pub(super) struct Packed<T>(pub(super) T);

/// Only the relocation prefix is needed to refuse a withdrawn provider.
/// As for per-block operations, the binary header carries just its length.
pub(super) fn symbols<S: Serializer>(symbols: &[&str], s: S) -> Result<S::Ok, S::Error> {
    if s.is_human_readable() {
        symbols.serialize(s)
    } else {
        symbols.len().serialize(s)
    }
}

/// The header is independent of field order. No operation is requested from
/// the reader until the current document has admitted every callee.
pub(super) struct Function<'a> {
    pub(super) resolve: &'a dyn Fn(&str) -> Option<crate::FunctionId>,
    pub(super) payload_bytes: usize,
}

impl<'de> Visitor<'de> for Function<'_> {
    type Value = super::TirFunction;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a TIR header followed by packed operations")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        let symbols: Vec<String> = next(&mut seq)?;
        let callees = symbols
            .into_iter()
            .map(|symbol| {
                (self.resolve)(&symbol).ok_or_else(|| A::Error::custom("unresolved callee"))
            })
            .collect::<Result<Vec<_>, _>>()?;
        let header: super::TirFunctionArtifact<usize, usize> = next(&mut seq)?;
        if header.callee_symbols != callees.len() {
            return Err(A::Error::custom("inconsistent TIR relocation count"));
        }
        // rmp-serde reports the exact remaining array length. No allocation
        // may use an unchecked count from either the array or a block.
        let count = header
            .blocks
            .iter()
            .try_fold(0usize, |n, (_, block)| n.checked_add(block.ops))
            .ok_or_else(|| A::Error::custom("TIR operation count overflow"))?;
        if seq.size_hint() != Some(count) || count > self.payload_bytes {
            return Err(A::Error::custom("inconsistent TIR operation count"));
        }
        header
            .bind(callees, |len, binder| {
                // Bound speculative reservation on truncated arrays as serde does.
                let mut ops = Vec::with_capacity(len.min((1 << 20) / size_of::<super::TirOp>()));
                for _ in 0..len {
                    let Packed(record) = seq.next_element().ok()??;
                    ops.push(binder.bind(record)?);
                }
                Some(ops)
            })
            .map_err(A::Error::custom)
    }
}

// Serde also accepts numeric enum ordinals. These identities must survive
// reordering the Rust definitions, so admit only their spelling on the wire.
struct Spelling<T>(PhantomData<T>);

impl<T: DeserializeOwned> Visitor<'_> for Spelling<T> {
    type Value = T;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("an operation or dialect name")
    }

    fn visit_str<E: Error>(self, value: &str) -> Result<T, E> {
        T::deserialize(StrDeserializer::new(value))
    }
}

impl<'de, T: DeserializeOwned> serde::de::DeserializeSeed<'de> for Spelling<T> {
    type Value = T;

    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<T, D::Error> {
        d.deserialize_str(self)
    }
}

fn spelling<'de, T: DeserializeOwned, A: SeqAccess<'de>>(seq: &mut A) -> Result<T, A::Error> {
    seq.next_element_seed(Spelling(PhantomData))?
        .ok_or_else(|| A::Error::custom("missing TIR operation identity"))
}

fn next<'de, T: Deserialize<'de>, A: SeqAccess<'de>>(seq: &mut A) -> Result<T, A::Error> {
    seq.next_element()?
        .ok_or_else(|| A::Error::custom("short TIR operation"))
}

struct Operation;

impl<'de> Deserialize<'de> for Packed<TirOpArtifact> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        d.deserialize_seq(Operation).map(Packed)
    }
}

// An exhaustive initializer keeps the reader and writer on one bit assignment.
macro_rules! operation_fields {
    ($($bit:literal => $field:ident.$absent:ident),+ $(,)?) => {
        impl Serialize for Packed<&TirOpArtifactRef<'_>> {
            fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                let op = self.0;
                let mask = 0u32 $(| (u32::from(!op.$field.$absent()) << $bit))*;
                let mut record = s.serialize_tuple(5 + mask.count_ones() as usize)?;
                record.serialize_element(&mask)?;
                record.serialize_element(&op.dialect)?;
                record.serialize_element(&op.opcode)?;
                record.serialize_element(&op.operands)?;
                record.serialize_element(&op.results)?;
                $(if mask & (1 << $bit) != 0 {
                    record.serialize_element(&op.$field)?;
                })*
                record.end()
            }
        }

        impl<'de> Visitor<'de> for Operation {
            type Value = TirOpArtifact;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a packed TIR operation")
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                const KNOWN: u32 = 0 $(| (1 << $bit))*;
                const _: () = assert!(KNOWN.count_ones() as usize == [$($bit),*].len());
                let mask: u32 = next(&mut seq)?;
                if mask & !KNOWN != 0 || seq.size_hint() != Some(4 + mask.count_ones() as usize) {
                    return Err(A::Error::custom("invalid TIR field mask or length"));
                }
                let op = TirOpArtifact {
                    dialect: spelling(&mut seq)?,
                    opcode: spelling(&mut seq)?,
                    operands: next(&mut seq)?,
                    results: next(&mut seq)?,
                    $($field: if mask & (1 << $bit) != 0 {
                        next(&mut seq)?
                    } else {
                        Default::default()
                    },)*
                };
                $(if mask & (1 << $bit) != 0 && op.$field.$absent() {
                    return Err(A::Error::custom("redundant TIR field"));
                })*
                Ok(op)
            }
        }
    };
}

operation_fields! {
    0 => origin.is_none,
    1 => runtime.is_none,
    2 => callee.is_none,
    3 => definition_facts.is_none,
    4 => flags.is_empty,
    5 => exact_result.is_none,
    6 => argument_custody.is_empty,
    7 => routing.is_none,
    8 => exception_frame.is_none,
    9 => name.is_none,
    10 => simple_ir_var.is_none,
    11 => simple_ir_out.is_none,
    12 => simple_ir_results.is_empty,
    13 => payload.is_none,
    14 => source_span.is_none,
    15 => source_site.is_none,
    16 => source_op_index.is_none,
}
