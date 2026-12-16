use molt_backend::json_boundary::{expect_object, optional_bool, optional_string};
use molt_ir::backend_environment::BackendEnvironment;
use serde_json::Value as JsonValue;

use std::sync::Arc;

use super::env::daemon_request_environment;
use super::model::{DaemonJobRequest, DaemonRequest};

impl DaemonRequest {
    pub(crate) fn from_json_bytes(
        service: &BackendEnvironment,
        bytes: &[u8],
    ) -> Result<Self, String> {
        let value: JsonValue =
            serde_json::from_slice(bytes).map_err(|err| format!("invalid request JSON: {err}"))?;
        let obj = expect_object(&value, "request")?;
        let version = daemon_request_version(obj)?;
        let jobs = daemon_request_jobs(obj)?;
        let environment = Arc::new(daemon_request_environment(service, obj)?);
        Ok(Self {
            version,
            ping: optional_bool(obj, "ping", "request")?,
            retire: optional_bool(obj, "retire", "request")?,
            include_health: optional_bool(obj, "include_health", "request")?,
            config_digest: optional_string(obj, "config_digest", "request")?,
            jobs,
            syntax_facts: match obj.get("syntax_facts") {
                None | Some(JsonValue::Null) => None,
                Some(value) => Some(
                    serde_json::from_value(value.clone())
                        .map_err(|err| format!("request.syntax_facts: {err}"))?,
                ),
            },
            program_revision: obj
                .get("program_revision")
                .filter(|v| !v.is_null())
                .map(|value| {
                    serde_json::from_value(value.clone())
                        .map_err(|err| format!("request.program_revision: {err}"))
                })
                .transpose()?,
            image: obj
                .get("image")
                .filter(|v| !v.is_null())
                .map(|value| {
                    serde_json::from_value(value.clone())
                        .map_err(|err| format!("request.image: {err}"))
                })
                .transpose()?,
            link_prepare: obj
                .get("link_prepare")
                .filter(|v| !v.is_null())
                .map(|value| {
                    serde_json::from_value(value.clone())
                        .map_err(|err| format!("request.link_prepare: {err}"))
                })
                .transpose()?,
            link_release: obj
                .get("link_release")
                .filter(|v| !v.is_null())
                .map(|value| {
                    serde_json::from_value(value.clone())
                        .map_err(|err| format!("request.link_release: {err}"))
                })
                .transpose()?,
            owner_scans: obj
                .get("owner_scans")
                .filter(|v| !v.is_null())
                .map(|value| {
                    serde_json::from_value(value.clone())
                        .map_err(|err| format!("request.owner_scans: {err}"))
                })
                .transpose()?,
            environment,
        })
    }
}

fn daemon_request_version(obj: &serde_json::Map<String, JsonValue>) -> Result<Option<u32>, String> {
    match obj.get("version") {
        None | Some(JsonValue::Null) => Ok(None),
        Some(value) => {
            let Some(raw) = value.as_u64() else {
                return Err("request.version must be a non-negative integer".to_string());
            };
            Ok(Some(u32::try_from(raw).map_err(|_| {
                "request.version is out of range for u32".to_string()
            })?))
        }
    }
}

fn daemon_request_jobs(
    obj: &serde_json::Map<String, JsonValue>,
) -> Result<Option<Vec<DaemonJobRequest>>, String> {
    match obj.get("jobs") {
        None | Some(JsonValue::Null) => Ok(None),
        Some(value) => {
            let array = value
                .as_array()
                .ok_or_else(|| "request.jobs must be an array".to_string())?;
            let mut out = Vec::with_capacity(array.len());
            for (idx, item) in array.iter().enumerate() {
                out.push(DaemonJobRequest::from_json_value(
                    item,
                    &format!("request.jobs[{idx}]"),
                )?);
            }
            Ok(Some(out))
        }
    }
}
