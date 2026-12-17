use std::io;

pub(crate) fn open_ir_file(ir_path: &str) -> io::Result<std::fs::File> {
    molt_artifact_publish::open_regular_artifact(std::path::Path::new(ir_path))
        .map_err(|err| io::Error::other(format!("failed to open IR file '{ir_path}': {err}")))
}

pub(super) fn invalid_ir(context: &str, err: impl std::fmt::Display) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("invalid {context}: {err}"),
    )
}
