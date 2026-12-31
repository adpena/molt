use molt_backend::BackendIrDocument;
use std::io;

use super::cli_args::BackendTarget;
use super::io_limits::ensure_output_parent_dir;

#[cfg(feature = "native-backend")]
mod native;

#[cfg(feature = "native-backend")]
use native::emit_native_target;

/// One admitted document to compile for one target; see
/// `BackendTarget::admit_document`.
pub(crate) struct BackendTargetEmitRequest<'a> {
    pub(crate) document: BackendIrDocument,
    /// What the bodies of the whole program ask of the runtime, if the caller
    /// links bodies that the document does not have.
    pub(crate) callables: Option<molt_backend::passes::AppCallableManifest>,
    pub(crate) output_path: Option<&'a str>,
    pub(crate) target: BackendTarget,
    /// The library that the artifact is linked with, and the file that takes
    /// its final TIR.
    pub(crate) final_program: molt_ir::tir::final_program::FinalDestination,
}

pub(crate) fn emit_backend_target(
    request: BackendTargetEmitRequest<'_>,
    resources: &super::BackendResources,
) -> io::Result<super::origin::EmittedArtifact> {
    let BackendTargetEmitRequest {
        document,
        callables,
        output_path,
        target,
        final_program,
    } = request;
    let output_file = output_path.unwrap_or(target.default_output_path());
    ensure_output_parent_dir(output_file).map_err(|err| {
        io::Error::new(
            err.kind(),
            format!("failed to create backend output parent for '{output_file}': {err}"),
        )
    })?;

    match target {
        #[cfg(feature = "native-backend")]
        BackendTarget::Native(options) => emit_native_target(
            document.ir,
            callables,
            document.module_registry,
            document.code_slots,
            output_file,
            options.target_triple.as_deref(),
            options.output_kind,
            final_program,
            resources,
        ),
    }
}
