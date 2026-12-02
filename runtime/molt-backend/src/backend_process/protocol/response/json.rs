use serde_json::Value as JsonValue;

use super::model::{DaemonHealthResponse, DaemonJobResponse, DaemonResponse};

impl DaemonJobResponse {
    pub(crate) fn to_json_value(&self) -> JsonValue {
        let mut obj = serde_json::Map::new();
        obj.insert("id".to_string(), JsonValue::String(self.id.clone()));
        if let Some(origin) = &self.origin {
            obj.insert(
                "origin".into(),
                serde_json::to_value(origin).expect("fixed origin serialization"),
            );
        }
        obj.insert("ok".to_string(), JsonValue::Bool(self.ok));
        obj.insert("cached".to_string(), JsonValue::Bool(self.cached));
        if let Some(cache_tier) = &self.cache_tier {
            obj.insert(
                "cache_tier".to_string(),
                JsonValue::String(cache_tier.clone()),
            );
        }
        obj.insert(
            "output_written".to_string(),
            JsonValue::Bool(self.output_written),
        );
        if let Some(missing) = &self.missing_functions {
            obj.insert("needs_ir".to_string(), JsonValue::Bool(true));
            obj.insert(
                "missing_functions".to_string(),
                JsonValue::Array(missing.iter().map(|&position| position.into()).collect()),
            );
        }
        if let Some(message) = &self.message {
            obj.insert("message".to_string(), JsonValue::String(message.clone()));
        }
        if !self.warnings.is_empty() {
            obj.insert(
                "warnings".to_string(),
                JsonValue::Array(
                    self.warnings
                        .iter()
                        .map(|w| JsonValue::String(w.clone()))
                        .collect(),
                ),
            );
        }
        JsonValue::Object(obj)
    }
}

impl DaemonHealthResponse {
    pub(crate) fn to_json_value(&self) -> JsonValue {
        let mut obj = serde_json::Map::new();
        obj.insert(
            "protocol_version".to_string(),
            JsonValue::from(self.protocol_version),
        );
        obj.insert("pid".to_string(), JsonValue::from(self.pid));
        if let Some(spawn_config_digest) = &self.spawn_config_digest {
            obj.insert(
                "spawn_config_digest".to_string(),
                JsonValue::String(spawn_config_digest.clone()),
            );
        }
        if let Some(active_config_digest) = &self.active_config_digest {
            obj.insert(
                "active_config_digest".to_string(),
                JsonValue::String(active_config_digest.clone()),
            );
        }
        obj.insert("uptime_ms".to_string(), JsonValue::from(self.uptime_ms));
        obj.insert(
            "cache_entries".to_string(),
            JsonValue::from(self.cache_entries),
        );
        obj.insert(
            "resident_functions".to_string(),
            JsonValue::from(self.resident_functions),
        );
        obj.insert("cache_bytes".to_string(), JsonValue::from(self.cache_bytes));
        if let Some(cache_max_bytes) = self.cache_max_bytes {
            obj.insert(
                "cache_max_bytes".to_string(),
                JsonValue::from(cache_max_bytes),
            );
        }
        if let Some(request_limit_bytes) = self.request_limit_bytes {
            obj.insert(
                "request_limit_bytes".to_string(),
                JsonValue::from(request_limit_bytes),
            );
        }
        if let Some(max_jobs) = self.max_jobs {
            obj.insert("max_jobs".to_string(), JsonValue::from(max_jobs));
        }
        obj.insert(
            "requests_total".to_string(),
            JsonValue::from(self.requests_total),
        );
        obj.insert("jobs_total".to_string(), JsonValue::from(self.jobs_total));
        obj.insert("cache_hits".to_string(), JsonValue::from(self.cache_hits));
        obj.insert(
            "cache_misses".to_string(),
            JsonValue::from(self.cache_misses),
        );
        obj.insert("active_jobs".to_string(), JsonValue::from(self.active_jobs));
        obj.insert("retiring".to_string(), JsonValue::Bool(self.retiring));
        JsonValue::Object(obj)
    }
}

impl DaemonResponse {
    pub(crate) fn to_json_value(&self) -> JsonValue {
        let mut obj = serde_json::Map::new();
        obj.insert("ok".to_string(), JsonValue::Bool(self.ok));
        obj.insert("pong".to_string(), JsonValue::Bool(self.pong));
        obj.insert(
            "jobs".to_string(),
            JsonValue::Array(
                self.jobs
                    .iter()
                    .map(DaemonJobResponse::to_json_value)
                    .collect(),
            ),
        );
        if self.held_link {
            obj.insert("held_link".into(), JsonValue::Bool(true));
        }
        if let Some(error) = &self.error {
            obj.insert("error".to_string(), JsonValue::String(error.clone()));
        }
        if let Some(health) = &self.health {
            obj.insert("health".to_string(), health.to_json_value());
        }
        if let Some(facts) = &self.syntax_facts {
            obj.insert(
                "syntax_facts".to_string(),
                serde_json::to_value(facts).expect("generated protocol types serialize"),
            );
        }
        if self.source_body_write_errors > 0 {
            obj.insert(
                "source_body_write_errors".into(),
                JsonValue::from(self.source_body_write_errors),
            );
        }
        if !self.source_body_records.is_empty() {
            obj.insert(
                "source_body_records".into(),
                serde_json::to_value(&self.source_body_records)
                    .expect("generated protocol types serialize"),
            );
        }
        if let Some(report) = &self.link_prepare {
            obj.insert(
                "link_prepare".into(),
                serde_json::to_value(report).expect("generated protocol types serialize"),
            );
        }
        if let Some(batch) = &self.program_revision {
            obj.insert(
                "program_revision".into(),
                serde_json::to_value(batch).expect("generated protocol types serialize"),
            );
        }
        if let Some(batch) = &self.owner_scans {
            obj.insert(
                "owner_scans".into(),
                serde_json::to_value(batch).expect("generated protocol types serialize"),
            );
        }
        JsonValue::Object(obj)
    }
}
