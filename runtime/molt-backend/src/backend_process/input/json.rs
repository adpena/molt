use molt_backend::module_registry::ApplicationRegistryPacker;
use std::io;

use super::source::{invalid_ir, open_ir_file};
use crate::backend_process::io_limits::{read_bounded_request_bytes, stdin_request_limit_bytes};

pub(crate) fn decode(reader: impl io::Read) -> io::Result<molt_backend::BackendIrDocument> {
    let mut decoder = serde_json::Deserializer::from_reader(reader);
    let document = molt_backend::BackendIrDocument::deserialize_with_registry::<
        ApplicationRegistryPacker,
        _,
    >(&mut decoder)
    .map_err(|err| invalid_ir("IR JSON", err))?;
    decoder.end().map_err(|err| invalid_ir("IR JSON", err))?;
    Ok(document)
}

pub(super) fn read_json_backend_ir_document(
    ir_file_path: Option<&str>,
) -> io::Result<molt_backend::BackendIrDocument> {
    if let Some(ir_path) = ir_file_path {
        let file = open_ir_file(ir_path)?;
        let reader = io::BufReader::with_capacity(1 << 20, file);
        return decode(reader);
    }

    let raw_bytes = read_bounded_request_bytes(
        io::stdin().lock(),
        stdin_request_limit_bytes(),
        "backend stdin request",
    )?;
    let buffer = String::from_utf8(raw_bytes).map_err(|err| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("backend stdin request is not UTF-8: {err}"),
        )
    })?;
    decode(buffer.as_bytes())
}
