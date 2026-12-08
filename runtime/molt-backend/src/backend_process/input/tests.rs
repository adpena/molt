use super::*;
use crate::backend_process::io_limits::RequestBoundedRead;
use std::io::{BufReader, Cursor};

// Literal wire bytes, independent of Molt's encoders: the empty program. JSON
// and CBOR carry a `functions` array; the MessagePack lease carries an empty
// body array and an empty `bin` digest list (protocol 4).
const JSON: &[u8] = br#"{"functions":[]}"#;
const MSGPACK: &[u8] = b"\x82\xaffunction_bodies\x90\xb0function_digests\xc4\x00";
#[cfg(feature = "cbor")]
const CBOR: &[u8] = b"\xa1\x69functions\x80";
const NDJSON: &[u8] = b"{\"kind\":\"ir_stream_start\"}\n{\"kind\":\"ir_stream_end\"}";

struct InputFile(std::path::PathBuf);
impl InputFile {
    fn new(bytes: &[u8]) -> Self {
        let path = molt_ir::debug_artifacts::prepare_unique_debug_artifact_path("input-frame-test")
            .expect("prepare unique input fixture");
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .unwrap();
        let input = Self(path);
        std::io::Write::write_all(&mut file, bytes).unwrap();
        input
    }
    fn path(&self) -> &str {
        self.0.to_str().unwrap()
    }
}
impl Drop for InputFile {
    fn drop(&mut self) {
        std::fs::remove_file(&self.0).expect("remove input fixture");
    }
}

#[test]
fn file_receivers_reject_a_second_frame_and_accept_one_complete_frame() {
    for (format, bytes) in [
        (IrFormat::Json, JSON),
        (IrFormat::MessagePack, MSGPACK),
        (IrFormat::Ndjson, NDJSON),
        #[cfg(feature = "cbor")]
        (IrFormat::Cbor, CBOR),
    ] {
        let valid = InputFile::new(bytes);
        assert!(
            read_backend_ir_document(format, Some(valid.path()))
                .unwrap()
                .ir
                .functions
                .is_empty()
        );
        let mut repeated = bytes.to_vec();
        if format == IrFormat::Ndjson {
            repeated.push(b'\n');
        }
        repeated.extend_from_slice(bytes);
        let invalid = InputFile::new(&repeated);
        assert_eq!(
            read_backend_ir_document(format, Some(invalid.path()))
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData,
            "{format:?}"
        );
        let mut truncated = bytes.to_vec();
        truncated.pop();
        let invalid = InputFile::new(&truncated);
        assert!(
            read_backend_ir_document(format, Some(invalid.path())).is_err(),
            "{format:?}"
        );
    }
}

fn registry_header_lease(key: &str, registry: &serde_json::Value) -> Vec<u8> {
    let mut lease = vec![0x83];
    rmp_serde::encode::write_named(&mut lease, key).unwrap();
    rmp_serde::encode::write_named(&mut lease, registry).unwrap();
    lease
}

#[test]
fn addressed_registry_admission_precedes_function_body_input() {
    let mut catalog = serde_json::json!({
        "schema": 8,
        "registry_digest": "b".repeat(64),
        "roots_fingerprint": 1,
        "manifest_fingerprint": 2,
        "catalog_rows": [[
            "pkg", "pyinit.pkg", null, null, 0, 4, null, "/test/pkg.py", [], ["value"], 1
        ]]
    });
    let mut lease = registry_header_lease("module_catalog", &catalog);
    lease.extend_from_slice(&MSGPACK[1..]);
    let document = msgpack::decode(&mut lease.as_slice()).unwrap();
    let registry = document.module_registry.as_ref().unwrap();
    let roots: Vec<_> = registry.init_rows().collect();
    assert_eq!(roots, [(registry.module_id("pkg").unwrap(), "pyinit.pkg")]);
    assert_eq!(
        registry.static_cells(registry.module_id("pkg").unwrap()),
        Some(1)
    );
    let image = molt_codegen_abi::module_registry::RegistryImage::parse(&registry.blob).unwrap();
    assert_eq!(image.global_names(0).unwrap().index("value"), Some(0));

    // Old packed records keep their direct decoder and exact storage.
    let mut packed = serde_json::to_value(registry).unwrap();
    assert!(packed.get("init_symbols").is_none());
    packed["init_symbols"] = serde_json::json!(["pyinit.pkg"]);
    let mut legacy = registry_header_lease("module_registry", &packed);
    legacy.extend_from_slice(&MSGPACK[1..]);
    let restored = msgpack::decode(&mut legacy.as_slice())
        .unwrap()
        .module_registry
        .unwrap();
    assert_eq!(restored.blob, registry.blob);
    assert_eq!(restored.relocs, registry.relocs);

    // A legacy root claim cannot hide the loss of the actual relocation.
    let mut lost_relocation = packed.clone();
    lost_relocation["relocs"] = serde_json::json!([]);
    let mut invalid = registry_header_lease("module_registry", &lost_relocation);
    invalid.extend_from_slice(&MSGPACK[1..]);
    let error = msgpack::decode(&mut invalid.as_slice()).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("relocations disagree on dispatch roots")
    );

    // The two shapes are alternatives, never competing owners of one blob.
    lease[0] = 0x84;
    let prior = registry_header_lease("module_registry", &packed);
    lease.extend_from_slice(&prior[1..]);
    let error = msgpack::decode(&mut lease.as_slice()).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("both module_registry and module_catalog")
    );

    struct HeaderOnly(Cursor<Vec<u8>>);
    impl io::Read for HeaderOnly {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            let read = self.0.read(buffer)?;
            assert_ne!(read, 0, "invalid header read the function-body area");
            Ok(read)
        }
    }
    catalog["catalog_rows"][0][4] = 2.into();
    catalog["catalog_rows"][0][3] = 0.into();
    let mut invalid = HeaderOnly(Cursor::new(registry_header_lease(
        "module_catalog",
        &catalog,
    )));
    let error = msgpack::decode(&mut invalid).unwrap_err();
    assert!(error.to_string().contains("invalid ownership"));
}

#[test]
fn json_whitespace_is_not_a_second_frame() {
    let mut bytes = JSON.to_vec();
    bytes.extend_from_slice(b" \n\t\r");
    let input = InputFile::new(&bytes);
    assert!(read_backend_ir_document(IrFormat::Json, Some(input.path())).is_ok());
}

#[test]
fn unknown_explicit_format_is_rejected_before_opening_input() {
    for format in ["", "JSON", "unknown"] {
        let error = IrFormat::parse(format).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        assert!(error.to_string().contains("unknown IR format"));
    }
}

#[cfg(not(feature = "cbor"))]
#[test]
fn disabled_cbor_is_rejected_before_opening_input() {
    let error = read_backend_ir_document(
        IrFormat::Cbor,
        Some("missing-input-that-must-not-be-opened"),
    )
    .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::Unsupported);
    assert!(error.to_string().contains("'cbor' feature"));
}

#[test]
fn binary_eof_checks_observe_buffered_suffixes_and_input_limit() {
    for format in [
        IrFormat::MessagePack,
        #[cfg(feature = "cbor")]
        IrFormat::Cbor,
    ] {
        let bytes = match format {
            IrFormat::MessagePack => MSGPACK,
            #[cfg(feature = "cbor")]
            IrFormat::Cbor => CBOR,
            _ => unreachable!(),
        };
        for capacity in [1, 8, 1 << 20] {
            for suffix in [None, Some(0), Some(b' '), Some(0xc1)] {
                let mut input = bytes.to_vec();
                if let Some(byte) = suffix {
                    input.push(byte);
                }
                for limit in [bytes.len(), bytes.len() + 1] {
                    let bounded = RequestBoundedRead::new(Cursor::new(&input), limit, "test frame");
                    let mut reader = BufReader::with_capacity(capacity, bounded);
                    let result = match format {
                        IrFormat::MessagePack => msgpack::decode(&mut reader),
                        #[cfg(feature = "cbor")]
                        IrFormat::Cbor => cbor::decode(&mut reader),
                        _ => unreachable!(),
                    };
                    assert_eq!(
                        result.is_ok(),
                        suffix.is_none(),
                        "{format:?}, capacity={capacity}, limit={limit}, suffix={suffix:?}"
                    );
                    if suffix.is_some() && limit == bytes.len() {
                        assert!(result.unwrap_err().to_string().contains("byte limit"));
                    }
                }
            }
        }
    }
}

#[test]
fn binary_decoders_handle_short_reads_and_do_not_mask_eof_errors() {
    struct TailReader {
        bytes: Cursor<&'static [u8]>,
        interrupted: bool,
        fail: bool,
    }
    impl io::Read for TailReader {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            if buffer.is_empty() {
                return Ok(0);
            }
            // Force real one-byte reads even if BufReader bypasses its small buffer.
            let count = io::Read::read(&mut self.bytes, &mut buffer[..1])?;
            if count != 0 {
                return Ok(count);
            }
            if std::mem::take(&mut self.interrupted) {
                return Err(io::Error::from(io::ErrorKind::Interrupted));
            }
            if self.fail {
                return Err(io::Error::other("independent EOF failure"));
            }
            Ok(0)
        }
    }
    for format in [
        IrFormat::MessagePack,
        #[cfg(feature = "cbor")]
        IrFormat::Cbor,
    ] {
        let bytes = match format {
            IrFormat::MessagePack => MSGPACK,
            #[cfg(feature = "cbor")]
            IrFormat::Cbor => CBOR,
            _ => unreachable!(),
        };
        for fail in [false, true] {
            let mut reader = BufReader::new(TailReader {
                bytes: Cursor::new(bytes),
                interrupted: true,
                fail,
            });
            let result = match format {
                IrFormat::MessagePack => msgpack::decode(&mut reader),
                #[cfg(feature = "cbor")]
                IrFormat::Cbor => cbor::decode(&mut reader),
                _ => unreachable!(),
            };
            if fail {
                assert!(
                    result
                        .unwrap_err()
                        .to_string()
                        .contains("independent EOF failure")
                );
            } else {
                assert!(result.unwrap().ir.functions.is_empty());
            }
        }
    }
}

#[cfg(any(unix, windows))]
#[test]
fn ir_file_receivers_reject_directories_before_decoding() {
    let path = molt_ir::debug_artifacts::prepare_unique_debug_artifact_path("ir-directory-test")
        .expect("unique directory fixture");
    std::fs::create_dir(&path).unwrap();
    for format in [
        IrFormat::Json,
        IrFormat::MessagePack,
        IrFormat::Ndjson,
        #[cfg(feature = "cbor")]
        IrFormat::Cbor,
    ] {
        assert!(
            read_backend_ir_document(format, Some(path.to_str().unwrap())).is_err(),
            "{format:?}"
        );
    }
    std::fs::remove_dir(path).unwrap();
}

#[cfg(unix)]
#[test]
fn ir_file_receivers_reject_no_writer_fifos_before_reading() {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let input = InputFile::new(&[]);
    std::fs::remove_file(&input.0).unwrap();
    let name = CString::new(input.0.as_os_str().as_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
    for format in [
        IrFormat::Json,
        IrFormat::MessagePack,
        IrFormat::Ndjson,
        #[cfg(feature = "cbor")]
        IrFormat::Cbor,
    ] {
        let error = read_backend_ir_document(format, Some(input.path())).unwrap_err();
        assert!(
            error.to_string().contains("regular file"),
            "{format:?}: {error}"
        );
    }
}

#[cfg(windows)]
#[test]
fn ir_file_receivers_reject_character_devices_before_reading() {
    for format in [
        IrFormat::Json,
        IrFormat::MessagePack,
        IrFormat::Ndjson,
        #[cfg(feature = "cbor")]
        IrFormat::Cbor,
    ] {
        let error = read_backend_ir_document(format, Some("NUL")).unwrap_err();
        assert!(
            error.to_string().contains("regular disk file"),
            "{format:?}: {error}"
        );
    }
}

#[test]
fn messagepack_file_receiver_preserves_literal_float_payload_bits() {
    // Named MessagePack maps assembled independently of Molt's encoders. Only
    // the f64 payload changes; no JSON value can erase NaN signs or payloads.
    for bits in [
        0x7ff8_0000_0000_0001_u64,
        0xfff8_0000_0000_0042,
        0x7ff0_0000_0000_0001,
        0xfff0_0000_0000_0042,
        0x7ff0_0000_0000_0000,
        0xfff0_0000_0000_0000,
        0,
        0x8000_0000_0000_0000,
        1,
        0x8000_0000_0000_0001,
    ] {
        let mut body = Vec::new();
        body.extend_from_slice(b"\x84\xaareturn_abi\xa4void\xa4name\xa5float\xa6params\x90\xa3ops\x92\x83\xa4kind\xabconst_float\xa7f_value\xcb");
        body.extend_from_slice(&bits.to_be_bytes());
        body.extend_from_slice(b"\xa3out\xa1v\x81\xa4kind\xa8ret_void");
        // One-body lease: {function_bodies: [bin(body)], function_digests: bin(digest)}.
        let mut bytes = b"\x82\xaffunction_bodies\x91\xc4".to_vec();
        bytes.push(u8::try_from(body.len()).unwrap());
        bytes.extend_from_slice(&body);
        bytes.extend_from_slice(b"\xb0function_digests\xc4\x20");
        bytes.extend_from_slice(
            molt_ir::addressed_program::FunctionDigest::of_body(&body).as_bytes(),
        );
        let input = InputFile::new(&bytes);
        let document = read_backend_ir_document(IrFormat::MessagePack, Some(input.path())).unwrap();
        assert_eq!(
            document.ir.functions[0].ops[0]
                .cold()
                .f_value
                .unwrap()
                .to_bits(),
            bits
        );
    }
}

#[cfg(feature = "native-backend")]
#[test]
fn captured_one_shot_observes_exact_frame_and_refuses_suffix() {
    let valid = InputFile::new(MSGPACK);
    let (document, identity) =
        read_captured_mixed_msgpack(Some(valid.path()), |_| Ok(Vec::new())).unwrap();
    assert!(document.ir.functions.is_empty());
    assert!(identity.function_digests.is_empty());
    assert_eq!(identity.lease.size, 37);
    assert_eq!(
        identity.lease.sha256,
        "34b6abb7d6c673da2c027b4727588df7e32b41cdcd938914e023bed019ef686a"
    );
    for suffix in [0, b' ', 0xc1] {
        let mut bytes = MSGPACK.to_vec();
        bytes.push(suffix);
        let invalid = InputFile::new(&bytes);
        assert!(read_captured_mixed_msgpack(Some(invalid.path()), |_| Ok(Vec::new())).is_err());
    }
    // One digest with no body cannot borrow another process's resident state.
    let mut missing = MSGPACK[..MSGPACK.len() - 1].to_vec();
    missing.push(32);
    missing.extend([1; 32]);
    let missing = InputFile::new(&missing);
    assert!(read_captured_mixed_msgpack(Some(missing.path()), |_| Ok(Vec::new())).is_err());
}

#[cfg(feature = "native-backend")]
#[test]
fn captured_mixed_input_binds_the_received_lease_and_the_held_functions() {
    use molt_ir::addressed_program::{AddressedProgram, encode_lease};
    use molt_ir::ir::{BackendIrDocument, FunctionIR, SimpleIR};
    use molt_ir::{FunctionReturnAbi, OpIR, OpKind};

    let source = BackendIrDocument {
        ir: SimpleIR {
            functions: vec![FunctionIR {
                name: "module_init".to_owned(),
                return_abi: FunctionReturnAbi::Void,
                ops: vec![OpIR::new(OpKind::RetVoid)],
                ..FunctionIR::default()
            }],
            profile: None,
        },
        module_registry: None,
        code_slots: Default::default(),
    };
    let encoded = encode_lease(&source, |_| false).unwrap();
    let file = InputFile::new(&encoded);
    assert!(read_captured_mixed_msgpack(Some(file.path()), |_| Ok(Vec::new())).is_err());

    let fragment = AddressedProgram::from_compiler_document(source).unwrap();
    let digest = fragment.digests()[0].to_string();
    let (output, identity) =
        msgpack::read_captured_mixed_msgpack(Some(file.path()), |_| Ok(vec![fragment])).unwrap();
    assert_eq!(identity.lease, ContentIdentity::of_bytes(&encoded));
    assert_eq!(identity.function_digests, digest);
    assert_eq!(output.ir.functions[0].name, "module_init");
}
