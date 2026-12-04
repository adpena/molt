use std::io;

use molt_backend::module_registry::ApplicationRegistryPacker;
use molt_ir::addressed_program::AddressedProgram;

use super::source::{invalid_ir, open_ir_file};
use crate::backend_process::io_limits::{RequestBoundedRead, stdin_request_limit_bytes};

pub(super) fn decode(reader: &mut impl io::Read) -> io::Result<molt_backend::BackendIrDocument> {
    AddressedProgram::from_msgpack_reader_with_registry::<ApplicationRegistryPacker>(reader, false)
        .and_then(AddressedProgram::into_complete_document)
        .map_err(|err| invalid_ir("msgpack IR", err))
}

pub(super) fn read_msgpack_backend_ir_document(
    ir_file_path: Option<&str>,
) -> io::Result<molt_backend::BackendIrDocument> {
    if let Some(ir_path) = ir_file_path {
        return decode(&mut io::BufReader::with_capacity(
            8192,
            open_ir_file(ir_path)?,
        ));
    }
    let stdin = io::stdin();
    let bounded = RequestBoundedRead::new(
        stdin.lock(),
        stdin_request_limit_bytes(),
        "backend stdin request",
    );
    decode(&mut io::BufReader::with_capacity(1 << 20, bounded))
}

/// Admit one addressed input with held compiler bodies. The lease observation
/// retains the actual received bytes, and the body digest sequence binds the
/// full input to code generation after the held bodies have been admitted.
#[cfg(feature = "native-backend")]
pub(crate) fn read_captured_mixed_msgpack(
    ir_file_path: Option<&str>,
    fragments: impl FnOnce(&AddressedProgram) -> Result<Vec<AddressedProgram>, String>,
) -> io::Result<(
    molt_backend::BackendIrDocument,
    super::content::AddressedInputIdentity,
)> {
    fn observed(
        reader: impl io::Read,
        fragments: impl FnOnce(&AddressedProgram) -> Result<Vec<AddressedProgram>, String>,
    ) -> io::Result<(
        molt_backend::BackendIrDocument,
        super::content::AddressedInputIdentity,
    )> {
        let mut reader = super::content::ContentReader::new(reader);
        let mut program = AddressedProgram::from_msgpack_reader_with_registry::<
            ApplicationRegistryPacker,
        >(&mut reader, false)
        .map_err(|error| invalid_ir("msgpack IR", error))?;
        let fragments = fragments(&program).map_err(|error| invalid_ir("msgpack IR", error))?;
        program
            .supply_fragments(fragments)
            .map_err(|error| invalid_ir("msgpack IR", error))?;
        let function_digests = program.digests().iter().map(ToString::to_string).collect();
        let document = program
            .into_complete_document()
            .map_err(|error| invalid_ir("msgpack IR", error))?;
        Ok((
            document,
            super::content::AddressedInputIdentity::new(reader.identity(), function_digests),
        ))
    }
    if let Some(path) = ir_file_path {
        return observed(
            io::BufReader::with_capacity(8192, open_ir_file(path)?),
            fragments,
        );
    }
    let stdin = io::stdin();
    let bounded = RequestBoundedRead::new(
        stdin.lock(),
        stdin_request_limit_bytes(),
        "backend stdin request",
    );
    observed(io::BufReader::with_capacity(1 << 20, bounded), fragments)
}
