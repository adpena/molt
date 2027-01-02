//! Publication custody names (`molt.artifact_publication`), from the schema.

use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use molt_source_capture::host;

use super::schema_generated::{
    PUBLICATION_JOURNAL_PREFIX, PUBLICATION_JOURNAL_STAGE, PUBLICATION_JOURNAL_SUFFIX,
    PUBLICATION_JOURNAL_VERSION, PUBLICATION_STAGE_SUFFIX,
};

fn hex32(bytes: &[u8]) -> Option<&[u8]> {
    let (id, rest) = (bytes.get(..32)?, bytes.get(32..)?);
    id.iter()
        .all(|&byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        .then_some(rest)
}

/// Whether `name` (casefolded) is a publication journal or journal stage:
/// `<prefix>[v3-]<32 hex>.json` or that followed by `.stage-<32 hex>.tmp`.
pub fn is_residue_name(name: &[u8]) -> bool {
    let Some((prefix, rest)) = name.split_at_checked(PUBLICATION_JOURNAL_PREFIX.len()) else {
        return false;
    };
    if !prefix.eq_ignore_ascii_case(PUBLICATION_JOURNAL_PREFIX.as_bytes()) {
        return false;
    }
    let rest = rest.to_ascii_lowercase();
    let rest = rest
        .strip_prefix(PUBLICATION_JOURNAL_VERSION.as_bytes())
        .filter(|versioned| hex32(versioned).is_some())
        .unwrap_or(&rest);
    let Some(rest) =
        hex32(rest).and_then(|tail| tail.strip_prefix(PUBLICATION_JOURNAL_SUFFIX.as_bytes()))
    else {
        return false;
    };
    if rest.is_empty() {
        return true;
    }
    rest.strip_prefix(PUBLICATION_JOURNAL_STAGE.as_bytes())
        .and_then(hex32)
        .is_some_and(|tail| tail == PUBLICATION_STAGE_SUFFIX.as_bytes())
}

/// A publication journal or journal stage left beside a product.
pub fn publication_residue(directory: &Path) -> io::Result<Option<PathBuf>> {
    let mut first = None;
    for entry in host::entries(directory).required(directory)? {
        if is_residue_name(entry.name.as_bytes()) {
            let path = directory.join(entry.name);
            if first.as_ref().is_none_or(|previous| &path < previous) {
                first = Some(path);
            }
        }
    }
    Ok(first)
}

#[cfg(test)]
mod tests {
    use super::is_residue_name;

    #[test]
    fn journal_and_stage_names_are_residue_and_nothing_else_is() {
        let id = "0123456789abcdef0123456789abcdef";
        assert!(is_residue_name(
            format!(".molt-artifact-publication-v3-{id}.json").as_bytes()
        ));
        assert!(is_residue_name(
            format!(".molt-artifact-publication-{id}.json").as_bytes()
        ));
        assert!(is_residue_name(
            format!(".molt-artifact-publication-{id}.json.stage-{id}.tmp").as_bytes()
        ));
        assert!(is_residue_name(
            format!(".MOLT-ARTIFACT-PUBLICATION-{id}.JSON").as_bytes()
        ));
        assert!(!is_residue_name(b".molt-artifact-publication.lock"));
        assert!(!is_residue_name(
            format!(".molt-artifact-publication-v4-{id}.json").as_bytes()
        ));
        assert!(!is_residue_name(
            format!(".molt-artifact-publication-{id}.jsonx").as_bytes()
        ));
        assert!(!is_residue_name(b"app"));
    }
}
