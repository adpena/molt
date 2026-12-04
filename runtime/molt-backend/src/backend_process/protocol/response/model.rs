use serde::{Serialize, Serializer, ser::SerializeStruct};

#[derive(Debug, Serialize)]
pub(crate) struct DaemonJobResponse {
    pub(crate) id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) origin: Option<crate::backend_process::origin::EmissionOrigin>,
    pub(crate) ok: bool,
    pub(crate) cached: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) cache_tier: Option<String>,
    pub(crate) output_written: bool,
    #[serde(flatten)]
    pub(crate) missing_functions: Option<FunctionBodyRequest>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) message: Option<String>,
    /// Function names that were replaced with trap stubs due to Cranelift
    /// compilation failures.  Propagated to the CLI for build warnings.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) warnings: Vec<String>,
}

/// A probe has no artifact even if every addressed body is resident. The
/// requested positions can therefore be empty. The wire request carries
/// the presence and positions as two fields that must appear together.
#[derive(Debug)]
pub(crate) struct FunctionBodyRequest(pub(crate) Vec<usize>);

impl Serialize for FunctionBodyRequest {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut request = serializer.serialize_struct("FunctionBodyRequest", 2)?;
        request.serialize_field("needs_ir", &true)?;
        request.serialize_field("missing_functions", &self.0)?;
        request.end()
    }
}

#[derive(Debug, Serialize)]
pub(crate) struct DaemonHealthResponse {
    pub(crate) protocol_version: u32,
    pub(crate) pid: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) spawn_config_digest: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) active_config_digest: Option<String>,
    pub(crate) uptime_ms: u64,
    /// Every resident entry: compiled artifacts and function bodies.
    pub(crate) cache_entries: usize,
    /// Resident function bodies of the content-addressed store (HF-516).
    pub(crate) resident_functions: usize,
    pub(crate) cache_bytes: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) cache_max_bytes: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) request_limit_bytes: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) max_jobs: Option<usize>,
    pub(crate) requests_total: u64,
    pub(crate) jobs_total: u64,
    pub(crate) cache_hits: u64,
    pub(crate) cache_misses: u64,
    /// Jobs admitted and not yet answered; zero means idle.
    pub(crate) active_jobs: usize,
    /// The daemon accepts no new connections and exits when drained.
    pub(crate) retiring: bool,
}

#[derive(Debug, Serialize)]
pub(crate) struct DaemonResponse {
    pub(crate) ok: bool,
    pub(crate) pong: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub(crate) held_link: bool,
    pub(crate) jobs: Vec<DaemonJobResponse>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) health: Option<DaemonHealthResponse>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) source_body_records: Vec<super::super::schema_generated::StoredSourceBody>,
    #[serde(skip_serializing_if = "is_zero")]
    pub(crate) source_body_write_errors: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) program_revision: Option<super::super::schema_generated::ProgramRevisionResponse>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) link_prepare: Option<super::super::schema_generated::LinkPrepareResponse>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) owner_scans: Option<super::super::schema_generated::OwnerScansResponse>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) syntax_facts: Option<super::super::schema_generated::SyntaxFactsResponse>,
}

fn is_zero(value: &usize) -> bool {
    *value == 0
}
