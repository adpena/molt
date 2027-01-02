//! What identifies a request, and where its record is. The launcher and the
//! compiler each have a request of their own form, and both use these rules.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

use serde_bytes::ByteBuf;

use super::PUBLICATION_VARIABLE;
use super::environment_generated::{OUTPUT_NEUTRAL_NAMES, SESSION_NAMES, TRUE_VALUES};
use super::schema_generated::EnvEntry;

/// The variable by which the launcher gives its key and path to the build that
/// it starts.
pub const HANDOFF_VARIABLE: &str = "MOLT_BUILD_RECORD_HANDOFF";

fn bytes(value: &OsStr) -> ByteBuf {
    ByteBuf::from(value.as_encoded_bytes().to_vec())
}

/// `dx.generated_session_id`: the session id is a routing label, not a choice.
fn generated_session_id(environment: &[(OsString, OsString)]) -> bool {
    environment.iter().any(|(name, value)| {
        name == "MOLT_SESSION_ID_GENERATED"
            && value
                .to_str()
                .is_some_and(|text| TRUE_VALUES.contains(&text.trim().to_lowercase().as_str()))
    })
}

/// The keyed environment: sorted by name bytes, without terminal-session
/// names, output-neutral registry names and the launcher's own handoff.
pub fn keyed_environment(environment: &[(OsString, OsString)]) -> Vec<EnvEntry> {
    let generated = generated_session_id(environment);
    let mut entries: Vec<EnvEntry> = environment
        .iter()
        .filter(|(name, _)| {
            let Some(name) = name.to_str() else {
                return true;
            };
            name != HANDOFF_VARIABLE
                && name != PUBLICATION_VARIABLE
                && SESSION_NAMES.binary_search(&name).is_err()
                && !(name.starts_with("MOLT_") && OUTPUT_NEUTRAL_NAMES.binary_search(&name).is_ok())
                && !(generated && name == "MOLT_SESSION_ID")
        })
        .map(|(name, value)| EnvEntry {
            name: bytes(name),
            value: bytes(value),
        })
        .collect();
    entries.sort_by(|left, right| left.name.cmp(&right.name));
    entries
}

/// `build_record.record_path`: `<cache>/build_records/v19/<xx>/<key>.rec`.
pub fn record_path(compile_cache: &Path, key: &[u8; 32]) -> PathBuf {
    let hex: String = key.iter().map(|byte| format!("{byte:02x}")).collect();
    compile_cache
        .join("build_records")
        .join("v19")
        .join(&hex[..2])
        .join(format!("{hex}.rec"))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::ffi::OsStringExt;

    #[test]
    fn keyed_environment_preserves_byte_identity_and_excludes_only_declared_noise() {
        let environment = |pairs: &[(&str, &str)]| {
            pairs
                .iter()
                .map(|(name, value)| (OsString::from(name), OsString::from(value)))
                .collect::<Vec<_>>()
        };
        let base = keyed_environment(&environment(&[("MOLT_BACKEND", "llvm")]));
        for (name, value) in [
            ("TERM_SESSION_ID", "new-session"),
            ("CODEX_TOOL_CALL_ID", "new-call"),
            (HANDOFF_VARIABLE, "inherited"),
            ("MOLT_MEMORY_GUARD_TOKEN", "guard"),
            ("MOLT_BACKEND_MEMORY_AVAILABLE_GB", "30"),
        ] {
            assert_eq!(
                base,
                keyed_environment(&environment(&[("MOLT_BACKEND", "llvm"), (name, value)])),
                "{name}"
            );
        }
        assert_ne!(
            base,
            keyed_environment(&environment(&[
                ("MOLT_BACKEND", "llvm"),
                ("CODEX_PRODUCT_MODE", "changed")
            ]))
        );
        let generated = |session| {
            keyed_environment(&environment(&[
                ("MOLT_SESSION_ID_GENERATED", "1"),
                ("MOLT_SESSION_ID", session),
            ]))
        };
        assert_eq!(generated("left"), generated("right"));
        assert_ne!(
            keyed_environment(&environment(&[("MOLT_SESSION_ID", "left")])),
            keyed_environment(&environment(&[("MOLT_SESSION_ID", "right")]))
        );
        let raw = |byte| {
            vec![(
                OsString::from_vec(vec![b'N', 0xff]),
                OsString::from_vec(vec![byte]),
            )]
        };
        assert_ne!(keyed_environment(&raw(0xfe)), keyed_environment(&raw(0xff)));
    }
}
