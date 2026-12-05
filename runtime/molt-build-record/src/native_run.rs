//! Private native launch facts captured by the same build-ledger producer.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::schema_generated::StatToken;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct NativeRunPlan {
    pub version: NativeRunVersion,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build_certificate: Option<PublishedBuildCertificate>,
    pub cwd: PathBuf,
    /// Suffix of the already keyed invocation. Guest arguments are kept live.
    pub guest_arguments_from: usize,
    /// Canonical suffix of the guest import path after the caller's live path.
    #[serde(default)]
    pub python_paths: Vec<PathBuf>,
    pub compiler_root: PathBuf,
    pub guard_state_root: PathBuf,
    pub scratch_root: PathBuf,
    pub scratch_reserve_bytes: u64,
    pub artifact_paths: Vec<PathBuf>,
    #[serde(default)]
    pub runtime_policy: NativePolicyProjection,
    pub checkout_use: CheckoutUsePlan,
    pub repo_scope: GuardRepoSelection,
    pub presentation: NativePresentation,
}

/// Exact compiler input attestation selected by the cold build producer.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PublishedBuildCertificate {
    pub record_path: PathBuf,
    pub key: [u8; 32],
    pub sha256: [u8; 32],
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub enum NativeRunVersion {
    #[serde(rename = "v1")]
    V1,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct NativePolicyProjection {
    pub grants: String,
    pub tier: String,
    pub digest: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CheckoutUsePlan {
    pub locks: Vec<PathBuf>,
    pub resources: Vec<CheckoutResource>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CheckoutResource {
    pub root: PathBuf,
    pub owner: PathBuf,
    pub owner_token: StatToken,
    pub stamp: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct GuardRepoSelection {
    pub roots: Vec<String>,
    pub entrypoints: Vec<String>,
    pub tool_products: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct NativePresentation {
    pub json: bool,
    pub timing: bool,
    pub verbose: bool,
}

#[derive(Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct NativeRunHit {
    pub plan: NativeRunPlan,
    pub products: Vec<(PathBuf, StatToken)>,
}
