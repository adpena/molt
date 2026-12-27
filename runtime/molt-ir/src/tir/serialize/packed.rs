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

pub(super) fn serialize<S: Serializer>(ops: &[TirOpArtifact], s: S) -> Result<S::Ok, S::Error> {
    if s.is_human_readable() {
        ops.serialize(s)
    } else {
        s.collect_seq(ops.iter().map(Packed))
    }
}

pub(super) fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<TirOpArtifact>, D::Error> {
    if d.is_human_readable() {
        Vec::deserialize(d)
    } else {
        let ops = Vec::<Packed<TirOpArtifact>>::deserialize(d)?;
        Ok(ops.into_iter().map(|record| record.0).collect())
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

macro_rules! write_record {
    ($ty:ty; $($bit:literal => $field:ident.$absent:ident),*) => {
        impl Serialize for Packed<&$ty> {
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
    };
}

// A new field must be accounted for by the exhaustive initializer below.
// The borrowed writer, owned writer and reader share all bit assignments.
macro_rules! operation_fields {
    ($($bit:literal => $field:ident.$absent:ident),+ $(,)?) => {
        write_record!(TirOpArtifactRef<'_>; $($bit => $field.$absent),*);
        write_record!(TirOpArtifact; $($bit => $field.$absent),*);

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
