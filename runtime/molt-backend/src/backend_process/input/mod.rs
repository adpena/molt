//! The backend's one program input: the content-addressed MessagePack lease
//! the compiler sends (`molt_ir::addressed_program`).
#[cfg(feature = "native-backend")]
pub(crate) mod content;
#[cfg(feature = "native-backend")]
pub(crate) use content::ContentIdentity;
mod msgpack;
pub(crate) use msgpack::read_backend_ir_document;
#[cfg(feature = "native-backend")]
pub(crate) use msgpack::read_captured_mixed_msgpack;
mod source;

pub(crate) use source::open_ir_file;

#[cfg(test)]
mod tests;
