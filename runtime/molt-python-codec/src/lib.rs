//! Python codec identity, byte decoding, and source-encoding declarations.

const _: Option<&str> = option_env!("MOLT_CARGO_INPUT_MOLT_PYTHON_CODEC");

pub mod charmap_codecs_generated;
pub mod codec_aliases_generated;
pub mod codec_errors;
pub mod codec_registry;
pub mod source_encoding;
