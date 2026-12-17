use super::*;

fn probe_job() -> serde_json::Value {
    serde_json::json!({
        "id": "job", "output": "output", "cache_key": "same",
        "skip_module_output_if_synced": false, "skip_function_output_if_synced": false,
        "source": {"kind": "probe", "function_digests": ""},
    })
}

#[cfg(feature = "native-backend")]
#[test]
fn native_artifact_job_contract_defaults_and_rejects_unknown_kinds() {
    use crate::backend_process::{NativeArtifactKind, NativeTargetOptions};
    let mut value = probe_job();
    let mut job = DaemonJobRequest::admit_json(&value).expect("default object job");
    assert_eq!(
        job.target,
        DaemonJobTarget::Native(NativeTargetOptions {
            target_triple: None,
            output_kind: NativeArtifactKind::Object,
        })
    );
    let object_key = job
        .take_artifact_cache_keys(&Default::default())
        .module
        .unwrap();
    value["native_output_kind"] = "archive".into();
    let mut job = DaemonJobRequest::admit_json(&value).expect("archive job");
    assert_ne!(
        object_key,
        job.take_artifact_cache_keys(&Default::default())
            .module
            .unwrap()
    );
    for invalid in [
        serde_json::json!("unknown"),
        serde_json::json!(3),
        serde_json::json!(false),
    ] {
        value["native_output_kind"] = invalid;
        assert!(DaemonJobRequest::admit_json(&value).is_err());
    }
}

#[test]
fn a_lease_path_is_nonempty_and_a_probe_parses_its_digests() {
    use molt_ir::addressed_program::FunctionDigest;
    let mut value = probe_job();
    value["source"] = serde_json::json!({"kind": "lease", "ir_path": ""});
    let error = DaemonJobRequest::admit_json(&value).unwrap_err();
    assert!(error.contains("nonempty ir_path"), "{error}");
    value["source"]["ir_path"] = "fixture.msgpack".into();
    assert_eq!(
        DaemonJobRequest::admit_json(&value).unwrap().ir_source,
        DaemonIrSource::Lease("fixture.msgpack".to_owned())
    );

    let digests = [FunctionDigest::of_body(b"a"), FunctionDigest::of_body(b"b")];
    let mut value = probe_job();
    value["source"]["function_digests"] = digests
        .iter()
        .map(ToString::to_string)
        .collect::<String>()
        .into();
    assert_eq!(
        DaemonJobRequest::admit_json(&value).unwrap().ir_source,
        DaemonIrSource::Probe(digests.to_vec())
    );
    for malformed in ["0", "zz", &"A".repeat(64)] {
        value["source"]["function_digests"] = malformed.into();
        let error = DaemonJobRequest::admit_json(&value).unwrap_err();
        assert!(error.contains("function_digests"), "{error}");
    }
}
