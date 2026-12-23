use molt_backend::module_registry::ApplicationRegistryPacker;
use molt_ir::addressed_program::{
    AddressedProgram, FunctionDigest, ProgramAssemblyError, ResolvedProgram,
};

use super::super::DaemonIrSource;
use super::super::cache::DaemonCache;
use crate::backend_process::input::content::{AddressedInputIdentity, ContentReader};
use crate::backend_process::input::open_ir_file;
use crate::backend_process::owner_scans::OwnerSession;

/// Only a complete, validated assembly can carry a codegen input observation.
pub(super) enum DaemonJobDocument {
    Ready(Box<ResolvedProgram>, AddressedInputIdentity),
    MissingFunctions(Vec<usize>),
}

/// Capture the exact lease bytes, admit its shipped bodies, and fill missing
/// positions from the one resident store. Shipped bytes enter the store before
/// assembly (resident handles are pinned first, so admission cannot evict
/// them). Current validation and links read the same facts a complete lease
/// supplies. Resident bodies are opened only when a later stage needs them.
pub(super) fn read_daemon_job_document(
    source: &DaemonIrSource,
    cache: &DaemonCache,
    owners: Option<&mut OwnerSession>,
    before_body_admission: impl FnOnce(&[FunctionDigest]),
) -> Result<DaemonJobDocument, String> {
    let DaemonIrSource::Lease(path) = source else {
        return Err("missing ir for cache miss".to_string());
    };
    let lease_error =
        |error: String| format!("failed to read MessagePack ir_path {path:?}: {error}");
    let file = open_ir_file(path).map_err(|error| lease_error(error.to_string()))?;
    let mut captured = ContentReader::new(file);
    let mut program = AddressedProgram::from_msgpack_reader_with_registry::<
        ApplicationRegistryPacker,
    >(&mut captured, true)
    .map_err(|error| lease_error(format!("invalid msgpack IR: {error}")))?;
    let lease = captured.identity();
    before_body_admission(program.digests());
    let (pinned, held) = match cache.admit_program(&program, |digest| {
        owners
            .as_ref()
            .is_some_and(|owner| owner.holds_initializer(digest))
    }) {
        Ok(bodies) => bodies,
        Err(positions) => return Ok(DaemonJobDocument::MissingFunctions(positions)),
    };
    let function_digests: String = program
        .digests()
        .iter()
        .map(|digest| digest.to_string())
        .collect();
    // A missing input leaves the connection's typed bodies available for the
    // next request. Move them only after every wire body has been admitted.
    if let Some(owners) = owners {
        let fragments = owners.take_initializers(held).map_err(lease_error)?;
        program.supply_fragments(fragments).map_err(lease_error)?;
    }
    // Both admission and assembly visit the remaining unshipped positions in
    // program order.
    let mut resident = pinned.into_iter();
    let assembled = program.resolve(|_, _| resident.next());
    match assembled {
        Ok(document) => Ok(DaemonJobDocument::Ready(
            Box::new(document),
            AddressedInputIdentity::new(lease, function_digests),
        )),
        Err(ProgramAssemblyError::MissingFunctions(positions)) => {
            Ok(DaemonJobDocument::MissingFunctions(positions))
        }
        Err(ProgramAssemblyError::Invalid(reason)) => Err(lease_error(reason)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend_process::input::content::ContentIdentity;
    use crate::backend_process::protocol::schema_generated as wire;
    use crate::backend_process::syntax_facts::text_key;
    use molt_ir::addressed_program::{
        FunctionDigest, encode_complete_lease, lease_function_digests,
    };
    use molt_ir::ir::{BackendIrDocument, SimpleIR};
    use molt_ir::{FunctionIR, FunctionReturnAbi, OpIR, OpKind};
    use std::io::Write;

    fn read_lease(
        bytes: &[u8],
        cache: &DaemonCache,
        owners: Option<&mut OwnerSession>,
    ) -> Result<DaemonJobDocument, String> {
        let path = molt_ir::backend_environment::BackendEnvironment::default()
            .debug_artifacts()
            .reserve_file("daemon-compiler-input-test")
            .expect("prepare unique input fixture");
        let mut file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        file.write_all(bytes).unwrap();
        drop(file);
        let source = DaemonIrSource::Lease(path.to_str().unwrap().to_owned());
        let result = read_daemon_job_document(&source, cache, owners, |_| {});
        std::fs::remove_file(&path).expect("remove owned input fixture");
        result
    }

    #[test]
    fn captured_msgpack_identity_describes_only_successful_consumed_frame() {
        // Independent literal addressed lease; no production encoder or hasher
        // supplies the expected frame, length or digest.
        let bytes = b"\x82\xaffunction_bodies\x90\xb0function_digests\xc4\x00";
        let cache = DaemonCache::new(None);
        for suffix in [false, true] {
            let mut frame = bytes.to_vec();
            if suffix {
                frame.push(0);
            }
            let result = read_lease(&frame, &cache, None);
            if suffix {
                assert!(matches!(result, Err(error) if error.contains("trailing bytes")));
                continue;
            }
            let DaemonJobDocument::Ready(document, identity) = result.unwrap() else {
                panic!("empty lease must assemble without missing functions");
            };
            assert!(document.declarations().is_empty());
            assert!(identity.function_digests.is_empty());
            assert_eq!(identity.lease.size, 37);
            assert_eq!(
                identity.lease.sha256,
                "34b6abb7d6c673da2c027b4727588df7e32b41cdcd938914e023bed019ef686a"
            );
        }
    }

    #[test]
    fn daemon_fills_omissions_from_the_connection_and_the_bounded_wire_cache() {
        let mut owners = OwnerSession::default();
        let cache = DaemonCache::new(None);
        let text = "value = 7\ndef read(argument=3):\n    return value\n";
        let answer = owners
            .settle_program(&wire::ProgramRevisionRequest {
                filesystem: None,
                callables: None,
                operation: 1,
                revision: 1,
                previous: None,
                target_minor: 15,
                target_sys_platform: None,
                application_entries: None,
                initializers: Some(wire::ProgramInitializers {
                    fixed_imports: Vec::new(),
                    store: std::env::temp_dir().to_str().unwrap().to_owned(),
                    modules: vec![wire::ProgramInitializer {
                        source: wire::SyntaxFactsSource {
                            key: text_key(text),
                            path: None,
                            text: Some(text.to_owned()),
                            package: None,
                            support_roots: Vec::new(),
                        },
                        context: wire::ProgramInitializerContext {
                            module: "provider".to_owned(),
                            symbol: "pyinit.provider".to_owned(),
                            function_prefix: "py.provider.".to_owned(),
                            filename: "provider.py".to_owned(),
                            mode: wire::ProgramInitializerMode::Imported,
                            requires_app_bindings: false,
                            package_directory: None,
                            global_layout: Vec::new(),
                            import_hook: wire::ProgramImportHook::ObserveFrame,
                            frame_locals: wire::ProgramFrameLocals::MayWrite,
                            own_namespace_deletes: Vec::new(),
                        },
                    }],
                    hold_for_link: true,
                    materialize: None,
                }),
            })
            .unwrap();
        let [record] = answer.initializers.as_slice() else {
            panic!("the provider must publish one initializer");
        };
        assert_eq!(record.bodies.len(), 2);
        assert!(record.bodies[0].wire_size.is_none());
        let held = FunctionDigest::parse_concatenated_hex(&record.bodies[0].digest).unwrap()[0];
        let declared = FunctionDigest::parse_concatenated_hex(&record.bodies[1].digest).unwrap()[0];
        assert!(owners.holds_initializer(&declared));
        let wire_document = BackendIrDocument {
            ir: SimpleIR {
                functions: vec![FunctionIR {
                    name: "wire_body".to_owned(),
                    return_abi: FunctionReturnAbi::Void,
                    ops: vec![OpIR::new(OpKind::RetVoid)],
                    ..FunctionIR::default()
                }],
                profile: None,
            },
            module_registry: None,
            code_slots: Default::default(),
        };
        let wire_digest = lease_function_digests(&wire_document).unwrap()[0];
        // The lease header owns program-wide metadata, as a real build's
        // lease does: held fragments may not carry the module registry.
        let mut mixed = vec![0x84];
        rmp_serde::encode::write_named(&mut mixed, "module_catalog").unwrap();
        rmp_serde::encode::write_named(
            &mut mixed,
            &serde_json::json!({
                "schema": 8,
                "registry_digest": "b".repeat(64),
                "roots_fingerprint": 1,
                "manifest_fingerprint": 2,
                "catalog_rows": [[
                    "provider", "pyinit.provider", null, null, 0, 4, null,
                    "provider.py", [], [], null
                ]]
            }),
        )
        .unwrap();
        mixed.extend_from_slice(b"\xaacode_slots\x82\xafpyinit.provider\x00\xb0py.provider.read\x01\xaffunction_bodies\x90\xb0function_digests\xc4\x60");
        mixed.extend_from_slice(held.as_bytes());
        mixed.extend_from_slice(declared.as_bytes());
        mixed.extend_from_slice(wire_digest.as_bytes());

        let first = read_lease(&mixed, &cache, Some(&mut owners)).unwrap();
        assert!(
            matches!(first, DaemonJobDocument::MissingFunctions(positions) if positions == [2])
        );
        assert!(owners.holds_initializer(&held));

        let shipped = encode_complete_lease(&wire_document).unwrap();
        assert!(matches!(
            read_lease(&shipped, &cache, None).unwrap(),
            DaemonJobDocument::Ready(..)
        ));
        let foreign = read_lease(&mixed, &cache, Some(&mut OwnerSession::default())).unwrap();
        assert!(
            matches!(foreign, DaemonJobDocument::MissingFunctions(positions) if positions == [0, 1])
        );

        let DaemonJobDocument::Ready(document, identity) =
            read_lease(&mixed, &cache, Some(&mut owners)).unwrap()
        else {
            panic!("both body owners must assemble one program");
        };
        assert_eq!(identity.lease, ContentIdentity::of_bytes(&mixed));
        assert_eq!(
            identity.function_digests,
            format!("{held}{declared}{wire_digest}")
        );
        let names: Vec<_> = document
            .declarations()
            .iter()
            .map(|function| function.symbol())
            .collect();
        assert_eq!(names, ["pyinit.provider", "py.provider.read", "wire_body"]);
        assert!(!owners.holds_initializer(&held));
        assert!(!owners.holds_initializer(&declared));
        assert_eq!(
            cache.missing_functions(&[held, declared, wire_digest]),
            [0, 1]
        );
    }
}
