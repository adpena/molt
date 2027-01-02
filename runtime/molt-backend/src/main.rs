// Tests save, set and restore process settings around fixtures; production
// code reads them through `molt_ir::backend_environment` (clippy.toml).
#![cfg_attr(test, allow(clippy::disallowed_methods))]

const _: Option<&str> = option_env!("MOLT_CARGO_INPUT_MOLT_BACKEND");

#[cfg(not(feature = "native-backend"))]
compile_error!("molt-backend needs its backend: enable native-backend");

use molt_ir::backend_environment::BackendEnvironment;
use std::env;
use std::io;
use std::path::Path;

mod backend_process;
mod fact_graph_emit;
mod native_artifact_facts;
use backend_process::*;
use fact_graph_emit::{FactGraphEmitRequest, emit_fact_graph_for_ir};

fn main() -> io::Result<()> {
    let args: Vec<String> = env::args().collect();
    // The caller of a build reads one reply for each fault, this one included.
    let start = |error: io::Error| {
        if args.get(1).map(String::as_str) == Some("--build") {
            std::process::exit(fail_build(&error).status());
        }
        if args.get(1).map(String::as_str) == Some("--library") {
            eprintln!("{error}");
            std::process::exit(Ended::Fault.status());
        }
        error
    };
    // TIR optimization is mandatory. Invalid roundtrips are fatal compiler
    // bugs and must be debugged through dumps/verifier evidence, not by
    // bypassing typed IR.
    let environment = std::sync::Arc::new(
        BackendEnvironment::capture()
            .map_err(|error| start(io::Error::new(io::ErrorKind::InvalidInput, error)))?,
    );
    install_process_memory_guard(&environment);

    if args.get(1).map(String::as_str) == Some("--scan-native-artifact-facts") {
        return native_artifact_facts::emit_cli(&args[2..]);
    }

    if args.get(1).map(String::as_str) == Some("--native-codegen-identity") {
        #[cfg(feature = "native-backend")]
        {
            if args.len() != 3 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "--native-codegen-identity requires exactly one target triple",
                ));
            }
            let identity = molt_backend::SimpleBackend::object_codegen_identity(
                std::sync::Arc::clone(&environment),
                Some(&args[2]),
            );
            serde_json::to_writer(
                io::stdout().lock(),
                &serde_json::json!({
                    "schema": "molt.native-codegen-identity.v1",
                    "requested_target": args[2],
                    "identity": identity,
                }),
            )?;
            println!();
            return Ok(());
        }
        #[cfg(not(feature = "native-backend"))]
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "molt-backend was built without native codegen identity support",
        ));
    }
    match BackendCommand::parse(args.get(1..).unwrap_or_default()).map_err(start)? {
        BackendCommand::Features => {
            let features: &[&str] = &[
                #[cfg(feature = "native-backend")]
                "native-backend",
            ];
            println!("molt-backend features: {}", features.join(", "));
            Ok(())
        }
        BackendCommand::Corpus => run_corpus(&environment),
        BackendCommand::Build => {
            // SAFETY: this command creates its sole compiler owner at process entry.
            let resources =
                unsafe { BackendResources::at_process_entry(Default::default(), environment) };
            std::process::exit(run_build(resources).status())
        }
        BackendCommand::Library => {
            // SAFETY: this command creates its sole compiler owner at process entry.
            let resources =
                unsafe { BackendResources::at_process_entry(Default::default(), environment) };
            std::process::exit(run_library(resources).status())
        }
        BackendCommand::Image(input) => {
            // SAFETY: this command creates its sole compiler owner at process entry.
            let resources =
                unsafe { BackendResources::at_process_entry(Default::default(), environment) };
            run_image(resources, input)
        }
        BackendCommand::Stdio => {
            // SAFETY: this is the command entry and creates its only compiler owner.
            let resources =
                unsafe { BackendResources::at_process_entry(Default::default(), environment) };
            run_stdio(resources)
        }
        #[cfg(molt_backend_daemon)]
        BackendCommand::Daemon {
            socket_path,
            emission_scope,
        } => {
            let scope = backend_process::origin::EmissionScope::parse(emission_scope)?;
            // SAFETY: this is the service entry and creates its only compiler owner.
            let resources = unsafe { BackendResources::at_process_entry(scope, environment) };
            run_daemon(socket_path, resources)
        }
        #[cfg(feature = "native-backend")]
        BackendCommand::NativeBatchJob {
            job_file,
            expected_image,
            output_path,
            emission_scope,
        } => {
            let scope = backend_process::origin::EmissionScope::parse(emission_scope)?;
            let verify_image = || {
                if let Some(expected) = expected_image
                    && molt_ir::backend_product::loaded_image_observation().is_none_or(|actual| {
                        molt_ir::content_digest::bytes_to_lower_hex(&actual) != expected
                    })
                {
                    return Err(io::Error::other(
                        "native batch worker loaded a different host image",
                    ));
                }
                Ok(())
            };
            verify_image()?;
            use molt_ir::backend_product::{BackendProductContext, ConstituentCacheOwnership};
            let cache_ownership = if expected_image.is_some() {
                ConstituentCacheOwnership::Parent
            } else {
                ConstituentCacheOwnership::Backend
            };
            // SAFETY: this is the worker entry and creates its only compiler owner.
            let mut resources = unsafe { BackendResources::at_process_entry(scope, environment) };
            resources.product = std::sync::Arc::new(BackendProductContext::new(cache_ownership));
            let origin = compile_native_batch_object_job_file(
                Path::new(job_file),
                Path::new(output_path),
                &resources,
            )?;
            verify_image()?;
            serde_json::to_writer(io::stdout().lock(), &NativeWorkerReceipt::of(origin))
                .map_err(io::Error::other)
        }
        BackendCommand::Compile(request) => compile_ir_document(request, environment),
    }
}

fn compile_ir_document(
    request: BackendCompileArgs<'_>,
    environment: std::sync::Arc<BackendEnvironment>,
) -> io::Result<()> {
    let fact_graph = request
        .fact_graph
        .map(|fact_graph| {
            let target_info = request.target.fact_graph_target_info(&environment)?;
            Ok::<_, io::Error>((fact_graph, target_info))
        })
        .transpose()?;
    #[cfg(feature = "native-backend")]
    let resources = {
        let scope = backend_process::origin::EmissionScope::parse(request.emission_scope)?;
        // SAFETY: the standalone command owns this process's only compiler.
        unsafe { BackendResources::at_process_entry(scope, environment) }
    };
    let (document, capture) = if let Some(path) = request.capture_origin {
        let (document, input) =
            read_captured_mixed_msgpack(request.ir_file_path, |_| Ok(Vec::new()))?;
        (document, Some((path, input)))
    } else {
        (read_backend_ir_document(request.ir_file_path)?, None)
    };
    let document = request.target.admit_document(document)?;

    if let Some((fact_graph, target_info)) = fact_graph {
        emit_fact_graph_for_ir(
            &document.ir,
            &resources.environment,
            FactGraphEmitRequest {
                output_path: Path::new(fact_graph.output_path),
                function_name: fact_graph.function_name,
                target_info: &target_info,
            },
        )?;
        eprintln!(
            "Wrote TIR fact graph for '{}' to {}",
            fact_graph.function_name, fact_graph.output_path
        );
        return Ok(());
    }

    #[cfg(feature = "native-backend")]
    if let Some(directory) = request.prepare_jit {
        let BackendTarget::Native(options) = request.target;
        return backend_process::prepare_jit::prepare(
            document,
            options,
            Path::new(request.output_path.expect("JIT application output")),
            &Path::new(directory).join("program_storage.o"),
            &resources,
        );
    }
    let emission = BackendTargetEmitRequest {
        document,
        callables: None,
        output_path: request.output_path,
        target: request.target,
        final_program: Default::default(),
    };
    let emitted = emit_backend_target(emission, &resources)?;
    if let Some((path, input)) = capture {
        let origin = backend_process::origin::EmissionOrigin::new(
            &resources.emission_scope,
            backend_process::origin::ProducerKind::OneShot,
            input,
            emitted,
        );
        let bytes = serde_json::to_vec(&origin).map_err(io::Error::other)?;
        molt_artifact_publish::write_bytes_atomically(Path::new(path), &bytes)?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "main_tests/mod.rs"]
mod tests;
