//! The structured result of a build: `molt build --json`.
//!
//! The compiler makes the text once, for its reply and for the record. The
//! reader admits the same form, so a hit prints what the build printed.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::native_run::NativeRunPlan;

type ReportMetadata = serde_json::Map<String, Value>;

#[derive(Deserialize, Serialize)]
pub(crate) enum ReportVersion {
    #[serde(rename = "1.0")]
    V1,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "command", rename_all = "snake_case")]
pub(crate) enum RecordedCommand {
    Build(BuildReport),
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub(crate) enum BuildReport {
    Ok {
        schema_version: ReportVersion,
        errors: [String; 0],
        data: BuildReportData,
        #[serde(flatten)]
        metadata: ReportMetadata,
    },
}

#[derive(Deserialize, Serialize)]
pub(crate) struct BuildReportData {
    pub(crate) output: PathBuf,
    pub(crate) consumer_output: PathBuf,
    pub(crate) artifacts: BTreeMap<String, PathBuf>,
    pub(crate) cache: BuildReportCache,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) link: Option<BuildReportLink>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) native_run: Option<NativeRunPlan>,
    #[serde(flatten)]
    pub(crate) metadata: ReportMetadata,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct BuildReportCache {
    pub(crate) hit: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) hit_tier: Option<BuildCacheTier>,
    #[serde(flatten)]
    pub(crate) metadata: ReportMetadata,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum BuildCacheTier {
    Module,
    Function,
    BuildRecord,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct BuildReportLink {
    pub(crate) skipped: bool,
    #[serde(flatten)]
    pub(crate) metadata: ReportMetadata,
}

impl RecordedCommand {
    /// The line that the command prints.
    pub(crate) fn encode(&self) -> serde_json::Result<String> {
        // Python's command readers split on these Unicode line separators.
        Ok(serde_json::to_string(self)?
            .replace('\u{85}', r"\u0085")
            .replace('\u{2028}', r"\u2028")
            .replace('\u{2029}', r"\u2029"))
    }
}

/// The report of a build that made these files. It names no other path as an
/// artifact: the reader takes only what the record publishes.
pub fn built(
    executable: Option<&Path>,
    rows: Option<&Path>,
    warnings: Vec<String>,
    toolchain: &impl Serialize,
) -> Result<String, String> {
    let output = executable.or(rows).ok_or("the build has no product")?;
    let artifacts = [("binary", executable), ("rows", rows)];
    let artifacts = artifacts.into_iter();
    let toolchain = serde_json::to_value(toolchain).map_err(|error| error.to_string())?;
    let report = RecordedCommand::Build(BuildReport::Ok {
        schema_version: ReportVersion::V1,
        errors: [],
        data: BuildReportData {
            output: output.to_owned(),
            consumer_output: output.to_owned(),
            artifacts: artifacts
                .filter_map(|(name, path)| Some((name.to_owned(), path?.to_owned())))
                .collect(),
            cache: BuildReportCache {
                hit: false,
                hit_tier: None,
                metadata: ReportMetadata::new(),
            },
            link: executable.map(|_| BuildReportLink {
                skipped: false,
                metadata: ReportMetadata::new(),
            }),
            native_run: None,
            metadata: ReportMetadata::from_iter([
                (
                    "messages".to_owned(),
                    json!([format!("Successfully built {}", output.display())]),
                ),
                ("toolchain".to_owned(), toolchain),
            ]),
        },
        metadata: ReportMetadata::from_iter([("warnings".to_owned(), json!(warnings))]),
    });
    report.encode().map_err(|error| error.to_string())
}
