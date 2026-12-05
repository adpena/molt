//! Where build records live: the compile-cache location of
//! `molt.default_paths.user_state_location("compile-cache")`, projected (5.3).
//!
//! A launcher hit needs a live admission of the selected cache. Python still
//! validates a miss and writes a record only when its own selection agrees.

use std::ffi::{CString, OsStr, OsString};
use std::fs::{self, Metadata};
use std::io::{self, Read};
use std::marker::PhantomData;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

use serde::de::{self, Deserialize, Deserializer, MapAccess, Visitor};

use crate::selection_generated::{
    ARTIFACT_BINDING_LEGACY_NAME, ARTIFACT_BINDING_MAX_BYTES, ARTIFACT_BINDING_NAME,
    ARTIFACT_BINDING_SCHEMA, ARTIFACT_FREE_DEFAULT_BYTES, ARTIFACT_FREE_ENV, ARTIFACT_ROOT_ENV,
    COMPILE_CACHE_RELATIVE, GIB_BYTES, GIT_PATH_BYTES, VOLUME_RESPONSE_DEADLINE_NS,
};

mod identity;
#[cfg(test)]
mod tests;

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

fn invalid(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason)
}

fn invalid_git() -> io::Error {
    invalid("Git family metadata is malformed")
}

fn read_git_path(path: &Path) -> io::Result<Vec<u8>> {
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(invalid_git());
    }
    let mut raw = Vec::new();
    file.take(GIT_PATH_BYTES + 1).read_to_end(&mut raw)?;
    if raw.len() as u64 > GIT_PATH_BYTES {
        return Err(invalid_git());
    }
    if raw.last() == Some(&b'\n') {
        raw.pop();
    }
    if raw.last() == Some(&b'\r') {
        raw.pop();
    }
    Ok(raw)
}

#[derive(PartialEq, Eq)]
struct GitFamily {
    git_dir: PathBuf,
    common_dir: PathBuf,
}

/// `custody_layout.git_directories(root)`: the directories selected by this checkout.
fn git_directories(root: &Path) -> io::Result<Option<GitFamily>> {
    let dot_git = root.join(".git");
    let metadata = match fs::symlink_metadata(&dot_git) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let git_dir = if metadata.is_dir() {
        dot_git
    } else if fs::metadata(&dot_git)?.is_dir() {
        fs::canonicalize(&dot_git)?
    } else {
        let pointer = read_git_path(&dot_git)?;
        let target = pointer.strip_prefix(b"gitdir: ").ok_or_else(invalid_git)?;
        if target.is_empty() {
            return Err(invalid_git());
        }
        fs::canonicalize(root.join(OsStr::from_bytes(target)))?
    };
    if !fs::metadata(&git_dir)?.is_dir() || !fs::metadata(git_dir.join("HEAD"))?.is_file() {
        return Err(invalid_git());
    }
    let commondir = git_dir.join("commondir");
    match fs::symlink_metadata(&commondir) {
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(Some(GitFamily {
                common_dir: git_dir.clone(),
                git_dir,
            }));
        }
        Err(error) => return Err(error),
    }
    let target = read_git_path(&commondir)?;
    if target.is_empty() {
        return Err(invalid_git());
    }
    let common = fs::canonicalize(git_dir.join(OsStr::from_bytes(&target)))?;
    if !fs::metadata(&common)?.is_dir() {
        return Err(invalid_git());
    }
    Ok(Some(GitFamily {
        git_dir,
        common_dir: common,
    }))
}

#[derive(PartialEq, Eq)]
struct GitCheckout {
    worktree: PathBuf,
    family: GitFamily,
}

/// The nearest enclosing Git checkout and the Git/common directories it chose.
fn enclosing_git_checkout(path: &Path) -> io::Result<Option<GitCheckout>> {
    let root = resolve(path);
    let mut selected = None;
    for ancestor in root.ancestors() {
        let family = git_directories(ancestor)?;
        if selected.is_none()
            && let Some(family) = family
        {
            selected = Some(GitCheckout {
                worktree: ancestor.to_path_buf(),
                family,
            });
        }
    }
    Ok(selected)
}

struct GitSelector {
    path: PathBuf,
    checkout: Option<GitCheckout>,
}

impl GitSelector {
    fn observe(path: &Path) -> io::Result<Self> {
        Ok(Self {
            path: path.to_path_buf(),
            checkout: enclosing_git_checkout(path)?,
        })
    }

    fn still_current(&self) -> io::Result<bool> {
        Ok(enclosing_git_checkout(&self.path)? == self.checkout)
    }
}

/// Decode JSON objects only, preserving Serde's duplicate-key rejection.
#[derive(Debug)]
struct JsonObject<T>(T);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for JsonObject<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct ObjectVisitor<T>(PhantomData<fn() -> T>);

        impl<'de, T: Deserialize<'de>> Visitor<'de> for ObjectVisitor<T> {
            type Value = JsonObject<T>;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a JSON object")
            }

            fn visit_map<M: MapAccess<'de>>(self, map: M) -> Result<Self::Value, M::Error> {
                T::deserialize(de::value::MapAccessDeserializer::new(map)).map(JsonObject)
            }
        }

        deserializer.deserialize_map(ObjectVisitor(PhantomData))
    }
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct BindingFile {
    schema: String,
    root: PathBuf,
    identity: JsonObject<identity::DirectoryIdentity>,
}

fn same_binding(before: &Metadata, after: &Metadata) -> bool {
    before.is_file()
        && after.is_file()
        && before.dev() == after.dev()
        && before.ino() == after.ino()
        && before.mode() == after.mode()
        && before.len() == after.len()
        && before.mtime() == after.mtime()
        && before.mtime_nsec() == after.mtime_nsec()
        && before.ctime() == after.ctime()
        && before.ctime_nsec() == after.ctime_nsec()
}

fn absent(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(false),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(true),
        Err(error) => Err(error),
    }
}

enum FamilyObservation {
    Absent { record: PathBuf, legacy: PathBuf },
    Bound(Box<BoundFamily>),
}

struct BoundFamily {
    record: PathBuf,
    generation: Metadata,
    root: PathBuf,
    directory: Metadata,
}

impl FamilyObservation {
    fn still_current(&self) -> io::Result<bool> {
        match self {
            Self::Absent { record, legacy } => Ok(absent(record)? && absent(legacy)?),
            Self::Bound(bound) => Ok(same_binding(
                &bound.generation,
                &fs::symlink_metadata(&bound.record)?,
            ) && identity::same_directory(
                &bound.directory,
                &fs::symlink_metadata(&bound.root)?,
            )),
        }
    }
}

fn required_capacity(inputs: &RootInputs<'_>) -> Result<u64, &'static str> {
    const INVALID: &str = "the family root's free-space setting could not be admitted";
    let Some(raw) = inputs.value(ARTIFACT_FREE_ENV) else {
        return Ok(ARTIFACT_FREE_DEFAULT_BYTES);
    };
    let raw = raw.to_str().ok_or(INVALID)?.trim();
    if raw.is_empty() {
        return Ok(ARTIFACT_FREE_DEFAULT_BYTES);
    }
    let gib = raw.parse::<f64>().map_err(|_| INVALID)?;
    let bytes = gib * GIB_BYTES as f64;
    if !bytes.is_finite() || bytes < 0.0 || bytes >= (1_u64 << 63) as f64 {
        return Err(INVALID);
    }
    Ok(bytes.ceil() as u64)
}

pub(crate) fn admit_capacity(root: &Path, required: u64) -> io::Result<()> {
    let name = CString::new(root.as_os_str().as_bytes())?;
    // SAFETY: name is a live C string. access reads the filesystem using the
    // real credentials, as the DX admission's os.access does.
    if unsafe { libc::access(name.as_ptr(), libc::W_OK) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the output is valid storage for libc::statvfs and is only read on success.
    let mut space = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    let status = unsafe { libc::statvfs(name.as_ptr(), space.as_mut_ptr()) };
    if status != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a successful statvfs initialized the result.
    let space = unsafe { space.assume_init() };
    let available = u128::from(space.f_bavail) * u128::from(space.f_frsize);
    if space.f_frsize == 0 || available < u128::from(required) {
        // A Darwin important-usage estimate belongs to the canonical DX miss path.
        return Err(invalid(
            "raw free space could not prove the configured capacity",
        ));
    }
    fs::read_dir(root)?.next().transpose()?;
    Ok(())
}

fn family_binding(
    common: &Path,
    required: Result<u64, &'static str>,
) -> io::Result<FamilyObservation> {
    let record = common.join("molt").join(ARTIFACT_BINDING_NAME);
    let legacy = record.with_file_name(ARTIFACT_BINDING_LEGACY_NAME);
    let invalid_binding = || invalid("invalid artifact-root binding");
    let file = match fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
        .open(&record)
    {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound && absent(&legacy)? => {
            return Ok(FamilyObservation::Absent { record, legacy });
        }
        Err(error) => return Err(error),
    };
    let generation = file.metadata()?;
    if !generation.is_file() || generation.len() > ARTIFACT_BINDING_MAX_BYTES {
        return Err(invalid_binding());
    }
    let mut bytes = Vec::with_capacity(generation.len() as usize);
    (&file)
        .take(ARTIFACT_BINDING_MAX_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 != generation.len() || !same_binding(&generation, &file.metadata()?) {
        return Err(invalid_binding());
    }
    let JsonObject(binding): JsonObject<BindingFile> = serde_json::from_slice(&bytes)?;
    let root = binding.root;
    if binding.schema != ARTIFACT_BINDING_SCHEMA
        || !root.is_absolute()
        || root.parent().is_none()
        || root.components().any(|part| part == Component::ParentDir)
    {
        return Err(invalid_binding());
    }
    let directory = fs::symlink_metadata(&root)?;
    if !directory.is_dir() || binding.identity.0 != identity::directory(&root, &directory)? {
        return Err(invalid("bound artifact root identity changed"));
    }
    admit_capacity(&root, required.map_err(invalid)?)?;
    let observation = FamilyObservation::Bound(Box::new(BoundFamily {
        record,
        generation,
        root,
        directory,
    }));
    if observation.still_current()? {
        Ok(observation)
    } else {
        Err(invalid("artifact-root binding changed during admission"))
    }
}

fn family_observations(
    selectors: &[GitSelector],
    required: Result<u64, &'static str>,
) -> Result<Vec<FamilyObservation>, &'static str> {
    let families: Vec<_> = selectors
        .iter()
        .filter_map(|selector| selector.checkout.as_ref())
        .map(|checkout| checkout.family.common_dir.clone())
        .collect();
    if families.is_empty() {
        return Ok(Vec::new());
    }
    // Capacity matters only when the lookup selects a binding. Retain a refusal
    // until the worker knows whether a binding calls for this input.
    let (sender, receiver) = mpsc::sync_channel(1);
    std::thread::Builder::new()
        .spawn(move || {
            let admit = || {
                let mut observations = Vec::with_capacity(families.len());
                for common in families {
                    let observation = family_binding(&common, required).map_err(|_| {
                        required
                            .err()
                            .unwrap_or("the Git family artifact-root binding is not healthy")
                    })?;
                    let bound = matches!(observation, FamilyObservation::Bound(_));
                    observations.push(observation);
                    if bound {
                        break;
                    }
                }
                Ok(observations)
            };
            let _ = sender.send(admit());
        })
        .map_err(|_| "the Git family artifact-root admission could not start")?;
    receiver
        .recv_timeout(Duration::from_nanos(VOLUME_RESPONSE_DEADLINE_NS))
        .map_err(|_| "the Git family artifact root did not answer in time")?
}

pub struct CacheSelection {
    path: PathBuf,
    git_selectors: Vec<GitSelector>,
    families: Vec<FamilyObservation>,
}

impl CacheSelection {
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// A successful record check still needs the same family selector and root.
    pub fn verify_current(&self) -> Result<(), &'static str> {
        for selector in &self.git_selectors {
            if !selector.still_current().unwrap_or(false) {
                return Err("the Git checkout selection changed during replay");
            }
        }
        for observation in &self.families {
            if !observation.still_current().unwrap_or(false) {
                return Err("the Git family artifact-root selection changed during replay");
            }
        }
        Ok(())
    }
}

/// The compile-cache directory and the live Git-family observations used to select it.
pub fn compile_cache(inputs: &RootInputs<'_>) -> Result<CacheSelection, &'static str> {
    const PATH: &str = "the compile-cache path could not be resolved";
    if let Some(selected) = inputs.value("MOLT_CACHE") {
        return Ok(CacheSelection {
            path: inputs.anchored(inputs.expand(selected).ok_or(PATH)?),
            git_selectors: Vec::new(),
            families: Vec::new(),
        });
    }
    let explicit = inputs
        .value(ARTIFACT_ROOT_ENV)
        .map(|raw| OsStr::from_bytes(raw.as_bytes().trim_ascii()))
        .filter(|raw| !raw.is_empty());
    let under_artifact_root = |root: &Path| {
        COMPILE_CACHE_RELATIVE
            .iter()
            .fold(root.to_path_buf(), |path, part| path.join(part))
    };
    if let Some(raw) = explicit {
        let root = inputs.anchored(inputs.expand(raw).ok_or(PATH)?);
        return Ok(CacheSelection {
            path: under_artifact_root(&root),
            git_selectors: Vec::new(),
            families: Vec::new(),
        });
    }
    let git_selectors = std::iter::once(inputs.cwd)
        .chain(inputs.compiler_checkout)
        .map(GitSelector::observe)
        .collect::<io::Result<Vec<_>>>()
        .map_err(|_| "Git family metadata could not be admitted")?;
    let families = family_observations(&git_selectors, required_capacity(inputs))?;
    let path = if let Some(FamilyObservation::Bound(bound)) = families.last() {
        under_artifact_root(&bound.root)
    } else if let Some(base) = inputs.value("XDG_CACHE_HOME") {
        inputs.anchored(inputs.expand(base).ok_or(PATH)?.join("molt"))
    } else if let Some(home) = inputs.value("HOME") {
        PathBuf::from(home).join(".cache").join("molt")
    } else {
        under_artifact_root(inputs.cwd)
    };
    Ok(CacheSelection {
        path,
        git_selectors,
        families,
    })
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
