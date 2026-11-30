//! Where build records live: the compile-cache location of
//! `molt.default_paths.user_state_location("compile-cache")`, projected (5.3).
//!
//! This is a projection with an equality fence, not a second storage authority:
//! the launcher passes the path it selected in the handoff, and Python writes a
//! record only when its own selection names the same path. A disagreement can
//! only cost hits, never serve a stale record.

use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{self, Read};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Component, Path, PathBuf};

use crate::selection_generated::{
    ARTIFACT_BINDING_MAX_BYTES, ARTIFACT_BINDING_NAME, ARTIFACT_BINDING_SCHEMA,
    COMPILE_CACHE_RELATIVE, GIT_PATH_BYTES,
};

/// The inputs of the selection, read once by the caller.
pub struct RootInputs<'a> {
    pub environment: &'a [(OsString, OsString)],
    pub cwd: &'a Path,
    /// The checkout the running compiler comes from (an editable install's
    /// project), or None for an installed compiler.
    pub compiler_checkout: Option<&'a Path>,
}

impl RootInputs<'_> {
    fn value(&self, name: &str) -> Option<&OsStr> {
        self.environment
            .iter()
            .find(|(key, _)| key.as_bytes() == name.as_bytes())
            .map(|(_, value)| value.as_os_str())
            .filter(|value| !value.is_empty())
    }

    /// `expand_user_path` with the selected environment: `~` and `~/...` use
    /// HOME; a named user (`~user`) is refused, so no record is used.
    fn expand(&self, raw: &OsStr) -> Option<PathBuf> {
        let bytes = raw.as_bytes();
        if bytes.first() != Some(&b'~') {
            return Some(PathBuf::from(raw));
        }
        let end = bytes
            .iter()
            .position(|&byte| byte == b'/')
            .unwrap_or(bytes.len());
        if end != 1 {
            return None;
        }
        let home = self.value("HOME")?;
        let mut path = home.as_bytes().to_vec();
        path.extend_from_slice(&bytes[end..]);
        Some(PathBuf::from(OsStr::from_bytes(&path)))
    }

    fn anchored(&self, path: PathBuf) -> PathBuf {
        if path.is_absolute() {
            path
        } else {
            self.cwd.join(path)
        }
    }
}

/// `Path.resolve()` (non-strict) for a path whose prefix exists.
fn resolve(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn read_git_path(path: &Path) -> Option<Vec<u8>> {
    let metadata = fs::metadata(path).ok()?;
    if !metadata.is_file() || metadata.len() > GIT_PATH_BYTES {
        return None;
    }
    let mut raw = fs::read(path).ok()?;
    if raw.last() == Some(&b'\n') {
        raw.pop();
        if raw.last() == Some(&b'\r') {
            raw.pop();
        }
    }
    Some(raw)
}

/// `custody_layout.git_directories(root)[1]`: the Git common directory.
fn git_common_dir(root: &Path) -> Option<PathBuf> {
    let dot_git = root.join(".git");
    let metadata = fs::symlink_metadata(&dot_git).ok()?;
    let git_dir = if metadata.is_dir() {
        dot_git
    } else if fs::metadata(&dot_git).is_ok_and(|target| target.is_dir()) {
        resolve(&dot_git)
    } else {
        let pointer = read_git_path(&dot_git)?;
        let target = pointer.strip_prefix(b"gitdir: ")?;
        if target.is_empty() {
            return None;
        }
        resolve(&root.join(OsStr::from_bytes(target)))
    };
    if !git_dir.is_dir() || !git_dir.join("HEAD").is_file() {
        return None;
    }
    let commondir = git_dir.join("commondir");
    if fs::symlink_metadata(&commondir).is_err() {
        return Some(git_dir);
    }
    let target = read_git_path(&commondir)?;
    if target.is_empty() {
        return None;
    }
    let common = resolve(&git_dir.join(OsStr::from_bytes(&target)));
    common.is_dir().then_some(common)
}

/// The nearest enclosing Git checkout of `path`.
fn enclosing_git_common_dir(path: &Path) -> Option<PathBuf> {
    let root = resolve(path);
    root.ancestors().find_map(git_common_dir)
}

/// The family binding's root (`dx._configured_artifact_selection`): the
/// launcher reads `root` only; DX validates the binding on the writer's side.
fn family_binding(common: &Path) -> io::Result<Option<PathBuf>> {
    let record = common.join("molt").join(ARTIFACT_BINDING_NAME);
    let file = match fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
        .open(record)
    {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let invalid = || io::Error::new(io::ErrorKind::InvalidData, "invalid artifact-root binding");
    let mut bytes = Vec::new();
    if !file.metadata()?.is_file() {
        return Err(invalid());
    }
    file.take(ARTIFACT_BINDING_MAX_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > ARTIFACT_BINDING_MAX_BYTES {
        return Err(invalid());
    }
    let value: serde_json::Value = serde_json::from_slice(&bytes)?;
    let object = value.as_object().ok_or_else(invalid)?;
    if object.len() != 3
        || object.get("schema").and_then(serde_json::Value::as_str) != Some(ARTIFACT_BINDING_SCHEMA)
        || !object.contains_key("identity")
    {
        return Err(invalid());
    }
    let root = PathBuf::from(
        object
            .get("root")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(invalid)?,
    );
    let parents = root.components().any(|part| part == Component::ParentDir);
    if !root.is_absolute() || root.parent().is_none() || parents {
        return Err(invalid());
    }
    Ok(Some(root))
}

/// The compile-cache directory, or None when the launcher cannot select it
/// exactly as Python does (a named-user selector, an unreadable binding): the
/// launcher then neither reads nor hands off a record.
pub fn compile_cache(inputs: &RootInputs<'_>) -> Option<PathBuf> {
    if let Some(selected) = inputs.value("MOLT_CACHE") {
        return Some(inputs.anchored(inputs.expand(selected)?));
    }
    let explicit = inputs
        .value("MOLT_EXT_ROOT")
        .map(|raw| OsStr::from_bytes(raw.as_bytes().trim_ascii()))
        .filter(|raw| !raw.is_empty());
    let external = match explicit {
        Some(raw) => Some(inputs.anchored(inputs.expand(raw)?)),
        None => {
            let mut binding = None;
            for common in enclosing_git_common_dir(inputs.cwd)
                .into_iter()
                .chain(inputs.compiler_checkout.and_then(git_common_dir))
            {
                if let Some(root) = family_binding(&common).ok()? {
                    binding = Some(root);
                    break;
                }
            }
            binding
        }
    };
    if let Some(root) = external {
        return Some(
            COMPILE_CACHE_RELATIVE
                .iter()
                .fold(root, |path, part| path.join(part)),
        );
    }
    if let Some(base) = inputs.value("XDG_CACHE_HOME") {
        return Some(inputs.anchored(inputs.expand(base)?.join("molt")));
    }
    match inputs.value("HOME") {
        Some(home) => Some(PathBuf::from(home).join(".cache").join("molt")),
        None => Some(
            COMPILE_CACHE_RELATIVE
                .iter()
                .fold(inputs.cwd.to_path_buf(), |path, part| path.join(part)),
        ),
    }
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
