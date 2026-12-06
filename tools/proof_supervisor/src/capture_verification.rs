//! Fresh projection and file hashing for terminal toolchain custody.

use molt_proof_supervisor::{budget::BoundedBuffer, evidence, sha256_bytes, sha256_reader};
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use std::collections::{BTreeMap, btree_map::Entry};
use std::ffi::OsString;
use std::fmt::Write;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Instant;

#[cfg(windows)]
use crate::path_batch_windows::Batch;

const SCHEMA: &str = "molt.proof-toolchain-verification-request.v1";
const PROJECTION_SCHEMA: &str = "molt.proof-toolchain-projection.v1";
const MAX_BYTES: usize = molt_proof_supervisor::BUDGET_RETAINED_OBSERVATION_PAYLOAD_BYTES;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    schema: String,
    nonce: String,
    python: (i64, i64),
    capture_semantic_sha256: String,
    workers: usize,
    files: Vec<FrozenFile>,
    frozen: Vec<FrozenFile>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProjectionRequest {
    schema: String,
    nonce: String,
    python: (i64, i64),
    files: Vec<FrozenFile>,
    published_file_count: usize,
    coordinates: Vec<Vec<Box<RawValue>>>,
    specs: Vec<WatchSpec>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WatchSpec {
    root: Box<RawValue>,
    paths: Option<Vec<Box<RawValue>>>,
}

struct WatchCoverage {
    coordinates: Vec<Vec<Box<RawValue>>>,
    specs: Vec<(Vec<u16>, Option<Vec<Vec<u16>>>)>,
}

impl WatchCoverage {
    fn from_request(
        coordinates: Vec<Vec<Box<RawValue>>>,
        specs: Vec<WatchSpec>,
    ) -> io::Result<Self> {
        let key = |raw: &RawValue| {
            let path = native_path(raw)?;
            if !path.is_absolute() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "watch key is not absolute",
                ));
            }
            Ok(path_utf16(&path))
        };
        let specs = specs
            .into_iter()
            .map(|spec| {
                let paths = spec
                    .paths
                    .map(|paths| {
                        paths
                            .iter()
                            .map(|path| key(path))
                            .collect::<io::Result<_>>()
                    })
                    .transpose()?;
                Ok((key(&spec.root)?, paths))
            })
            .collect::<io::Result<_>>()?;
        Ok(Self { coordinates, specs })
    }

    fn owns(&self, path: &Path) -> bool {
        let key = path_utf16(path);
        self.specs.iter().any(|(root, paths)| {
            same_or_below(root, &key)
                && paths
                    .as_ref()
                    .is_none_or(|paths| paths.iter().any(|member| same_or_below(&key, member)))
        })
    }
}

fn same_or_below(root: &[u16], key: &[u16]) -> bool {
    let separator = std::path::MAIN_SEPARATOR as u16;
    let end = root
        .iter()
        .rposition(|unit| *unit != separator)
        .map_or(0, |index| index + 1);
    key == root
        || key
            .strip_prefix(&root[..end])
            .is_some_and(|tail| tail.first() == Some(&separator))
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct FrozenFile {
    path: Box<RawValue>,
    sha256: String,
    size: Option<Box<RawValue>>,
}

impl FrozenFile {
    fn same_content(&self, other: &Self) -> bool {
        self.sha256 == other.sha256
            && self.size.as_deref().map(RawValue::get) == other.size.as_deref().map(RawValue::get)
    }

    fn size_matches(&self, actual: u64) -> bool {
        self.size.as_deref().is_none_or(|size| match size.get() {
            "true" => actual == 1,
            "false" => actual == 0,
            raw => raw.parse::<u64>() == Ok(actual),
        })
    }
}

#[derive(Serialize)]
pub(crate) struct Verification {
    #[serde(flatten)]
    material: Material,
    schema: &'static str,
    stable: bool,
    verification_s: f64,
    identity_sha256: String,
}

// Field order is the existing Python compact, key-sorted identity encoding.
#[derive(Serialize)]
struct Material {
    bytes_hashed: u64,
    capture_semantic_sha256: String,
    mismatches: Vec<Mismatch>,
    verified_file_count: usize,
}

#[derive(Serialize)]
struct Mismatch {
    actual_sha256: Option<String>,
    actual_size: Option<u64>,
    error: Option<&'static str>,
    expected_sha256: String,
    expected_size: Option<Box<RawValue>>,
    path: Box<RawValue>,
}

pub(crate) fn verify(path: &Path, nonce: Option<&str>) -> Result<Verification, String> {
    let started = Instant::now();
    let request_bytes = evidence::read_bounded_file(path, MAX_BYTES)?;
    let request: Request =
        serde_json::from_slice(&request_bytes).map_err(|error| error.to_string())?;
    if request.schema != SCHEMA
        || nonce.is_some_and(|nonce| nonce != request.nonce)
        || !valid_sha256(&request.nonce)
        || !valid_sha256(&request.capture_semantic_sha256)
        || !(1..=32).contains(&request.workers)
    {
        return Err("invalid frozen capture verification request".to_owned());
    }
    let mut projected = project_rows(request.python, request.files.len(), request.files, None)?;
    let mut files = Vec::with_capacity(request.frozen.len());
    let mut previous = None;
    for row in request.frozen {
        let order = python_path_order(&row.path).map_err(|error| error.to_string())?;
        if previous.as_ref().is_some_and(|previous| previous >= &order) {
            return Err("proof toolchain frozen manifest order is invalid".to_owned());
        }
        previous = Some(order);
        let spelling = native_path(&row.path).map_err(|error| error.to_string())?;
        let projected_row = projected.remove(spelling.as_os_str());
        if !projected_row.is_some_and(|projected| projected.same_content(&row)) {
            return Err("proof toolchain frozen files differ from its full capture".to_owned());
        }
        files.push((spelling, row));
    }
    if !projected.is_empty() {
        return Err("proof toolchain frozen files differ from its full capture".to_owned());
    }

    let observations = hash_files(&files, request.workers).map_err(|error| error.to_string())?;
    let mut bytes_hashed = 0_u64;
    let mut mismatches = Vec::new();
    for ((_, row), observed) in files.iter().zip(observations) {
        let (digest, size, error) = match observed {
            Ok((digest, size)) => {
                bytes_hashed = bytes_hashed.checked_add(size).ok_or_else(|| {
                    "frozen file bytes overflow the verification report".to_owned()
                })?;
                if row.sha256 == digest && row.size_matches(size) {
                    continue;
                }
                (Some(digest), Some(size), None)
            }
            Err(error) => (None, None, Some(file_error_name(error.kind()))),
        };
        mismatches.push(Mismatch {
            path: row.path.clone(),
            expected_sha256: row.sha256.clone(),
            actual_sha256: digest,
            expected_size: row.size.clone(),
            actual_size: size,
            error,
        });
    }
    let stable = mismatches.is_empty();
    let material = Material {
        capture_semantic_sha256: request.capture_semantic_sha256,
        verified_file_count: files.len(),
        bytes_hashed,
        mismatches,
    };
    let canonical = serde_json::to_vec(&material).map_err(|error| error.to_string())?;
    Ok(Verification {
        material,
        schema: "molt.proof-toolchain-verification.v1",
        stable,
        verification_s: started.elapsed().as_secs_f64(),
        identity_sha256: sha256_bytes(&canonical),
    })
}

pub(crate) fn publish(path: &Path, nonce: &str) -> Result<(), String> {
    #[derive(Serialize)]
    #[serde(untagged)]
    enum Observation {
        Verified(Verification),
        Refused { error: String },
    }
    let observed = match verify(path, Some(nonce)) {
        Ok(verification) => Observation::Verified(verification),
        Err(error) => Observation::Refused { error },
    };
    let mut output = BoundedBuffer::new(MAX_BYTES);
    serde_json::to_writer(&mut output, &observed).map_err(|error| error.to_string())?;
    evidence::durable_atomic_write(&path.with_extension("result.json"), output.as_slice())
}

pub(crate) fn publish_projection(path: &Path) -> Result<(), String> {
    #[derive(Serialize)]
    struct Projection {
        schema: &'static str,
        nonce: String,
        files: Vec<FrozenFile>,
    }

    let request_bytes = evidence::read_bounded_file(path, MAX_BYTES)?;
    let request: ProjectionRequest =
        serde_json::from_slice(&request_bytes).map_err(|error| error.to_string())?;
    if request.schema != PROJECTION_SCHEMA
        || !valid_sha256(&request.nonce)
        || request.published_file_count > request.files.len()
        || request.coordinates.len() != request.files.len()
        || request.coordinates.iter().any(Vec::is_empty)
    {
        return Err("invalid frozen capture projection request".to_owned());
    }
    let watch = WatchCoverage::from_request(request.coordinates, request.specs)
        .map_err(|error| error.to_string())?;
    let projected = project_rows(
        request.python,
        request.published_file_count,
        request.files,
        Some(watch),
    )?;
    let mut records = Vec::with_capacity(projected.len());
    for (path, mut row) in projected {
        row.path = raw_path(Path::new(&path)).map_err(|error| error.to_string())?;
        let order = python_path_order(&row.path).map_err(|error| error.to_string())?;
        records.push((order, row));
    }
    records.sort_by(|left, right| left.0.cmp(&right.0));
    let mut output = BoundedBuffer::new(MAX_BYTES);
    serde_json::to_writer(
        &mut output,
        &Projection {
            schema: PROJECTION_SCHEMA,
            nonce: request.nonce,
            files: records.into_iter().map(|(_, row)| row).collect(),
        },
    )
    .map_err(|error| error.to_string())?;
    evidence::durable_atomic_write(&path.with_extension("result.json"), output.as_slice())
}

fn project_rows(
    python: (i64, i64),
    published: usize,
    rows: Vec<FrozenFile>,
    watch: Option<WatchCoverage>,
) -> Result<BTreeMap<OsString, FrozenFile>, String> {
    let mut paths = Batch::new(python).map_err(|error| error.to_string())?;
    let mut projected: BTreeMap<OsString, (FrozenFile, bool)> = BTreeMap::new();
    let mut covered = BTreeMap::new();
    let mut gaps = Vec::new();
    for (index, row) in rows.into_iter().enumerate() {
        let spelling = native_path(&row.path)
            .and_then(|path| paths.lexical(&path))
            .map_err(|error| format!("cannot project frozen toolchain file: {error}"))?;
        if let Some(watch) = &watch {
            let mut covered_row = true;
            for coordinate in &watch.coordinates[index] {
                let coordinate = native_path(coordinate).map_err(|error| error.to_string())?;
                let owns = match covered.entry(coordinate.into_os_string()) {
                    Entry::Occupied(entry) => *entry.get(),
                    Entry::Vacant(entry) => {
                        let key = paths
                            .event(Path::new(entry.key()))
                            .map_err(|error| error.to_string())?;
                        *entry.insert(watch.owns(&key))
                    }
                };
                covered_row &= owns;
            }
            if !covered_row && gaps.len() < 3 {
                gaps.push(spelling.display().to_string());
            }
        }
        match projected.entry(spelling.into_os_string()) {
            Entry::Occupied(mut entry) => {
                let prior = &mut entry.get_mut().0;
                if prior.sha256 != row.sha256 {
                    return Err(format!(
                        "captured file has conflicting identities: {}",
                        Path::new(entry.key()).display()
                    ));
                }
                if index < published && prior.size.is_none() {
                    *prior = row;
                }
            }
            Entry::Vacant(entry) => {
                entry.insert((row, index < published));
            }
        }
    }
    paths.verify().map_err(|error| error.to_string())?;
    if !gaps.is_empty() {
        return Err(format!(
            "toolchain capture contains paths outside armed custody: {}",
            gaps.join(", ")
        ));
    }
    Ok(projected
        .into_iter()
        .filter_map(|(path, (row, published))| published.then_some((path, row)))
        .collect())
}

fn raw_path(path: &Path) -> serde_json::Result<Box<RawValue>> {
    let mut output = String::from("\"");
    for unit in path_utf16(path) {
        match unit {
            0x22 => output.push_str("\\\""),
            0x5c => output.push_str("\\\\"),
            8 => output.push_str("\\b"),
            9 => output.push_str("\\t"),
            10 => output.push_str("\\n"),
            12 => output.push_str("\\f"),
            13 => output.push_str("\\r"),
            0x20..=0x7e => output.push(char::from_u32(u32::from(unit)).expect("ASCII")),
            _ => write!(output, "\\u{unit:04x}").expect("write to String"),
        }
    }
    output.push('"');
    RawValue::from_string(output)
}

#[cfg(windows)]
fn path_utf16(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    path.as_os_str().encode_wide().collect()
}

#[cfg(unix)]
fn path_utf16(path: &Path) -> Vec<u16> {
    use std::os::unix::ffi::OsStrExt;
    let mut units = Vec::new();
    for chunk in path.as_os_str().as_bytes().utf8_chunks() {
        units.extend(chunk.valid().encode_utf16());
        units.extend(chunk.invalid().iter().map(|byte| 0xdc00 + u16::from(*byte)));
    }
    units
}

fn valid_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
}

type FileObservation = io::Result<(String, u64)>;

fn hash_files(files: &[(PathBuf, FrozenFile)], workers: usize) -> io::Result<Vec<FileObservation>> {
    let chunk_size = files.len().div_ceil(workers).max(1);
    std::thread::scope(|scope| {
        let workers = files
            .chunks(chunk_size)
            .map(|chunk| {
                std::thread::Builder::new().spawn_scoped(scope, move || {
                    chunk
                        .iter()
                        .map(|(path, _)| hash_file(path))
                        .collect::<Vec<_>>()
                })
            })
            .collect::<io::Result<Vec<_>>>()?;
        let mut observations = Vec::with_capacity(files.len());
        for worker in workers {
            observations.extend(
                worker
                    .join()
                    .map_err(|_| io::Error::other("frozen file hash worker panicked"))?,
            );
        }
        Ok(observations)
    })
}

fn hash_file(path: &Path) -> FileObservation {
    let mut file = File::open(path)?;
    let size = file.metadata()?.len();
    Ok((sha256_reader(&mut file)?, size))
}

fn file_error_name(kind: io::ErrorKind) -> &'static str {
    match kind {
        io::ErrorKind::NotFound => "FileNotFoundError",
        io::ErrorKind::PermissionDenied => "PermissionError",
        io::ErrorKind::NotADirectory => "NotADirectoryError",
        io::ErrorKind::IsADirectory => "IsADirectoryError",
        io::ErrorKind::Interrupted => "InterruptedError",
        _ => "OSError",
    }
}

#[cfg(unix)]
struct Batch;

#[cfg(unix)]
impl Batch {
    fn new(_python: (i64, i64)) -> io::Result<Self> {
        Ok(Self)
    }

    fn lexical(&mut self, path: &Path) -> io::Result<PathBuf> {
        if !path.is_absolute()
            || path
                .components()
                .any(|part| part == std::path::Component::ParentDir)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "unsupported frozen toolchain coordinate",
            ));
        }
        Ok(path.to_path_buf())
    }

    fn event(&mut self, path: &Path) -> io::Result<PathBuf> {
        self.lexical(path)
    }

    fn verify(&self) -> io::Result<()> {
        Ok(())
    }
}

fn native_path(raw: &RawValue) -> io::Result<PathBuf> {
    if let Ok(value) = serde_json::from_str::<String>(raw.get()) {
        return Ok(PathBuf::from(value));
    }
    native_path_from_wide(&wide_json_path(raw)?)
}

fn python_path_order(raw: &RawValue) -> io::Result<Vec<u32>> {
    if let Ok(value) = serde_json::from_str::<String>(raw.get()) {
        return Ok(value.chars().map(u32::from).collect());
    }
    Ok(char::decode_utf16(wide_json_path(raw)?)
        .map(|unit| {
            unit.map(u32::from)
                .unwrap_or_else(|error| u32::from(error.unpaired_surrogate()))
        })
        .collect())
}

fn wide_json_path(raw: &RawValue) -> io::Result<Vec<u16>> {
    // CPython's ASCII JSON may name an OS path with unpaired UTF-16 units.
    // RawValue already checked JSON grammar and retained those escapes.
    let bytes = raw.get().as_bytes();
    let invalid = || io::Error::new(io::ErrorKind::InvalidInput, "invalid captured pathname");
    if bytes.first() != Some(&b'"') || bytes.last() != Some(&b'"') {
        return Err(invalid());
    }
    let mut units = Vec::new();
    let mut index = 1;
    while index < bytes.len() - 1 {
        let byte = bytes[index];
        index += 1;
        if byte == b'\\' {
            let escape = bytes[index];
            index += 1;
            let unit = match escape {
                b'u' => {
                    let encoded = &raw.get()[index..index + 4];
                    index += 4;
                    u16::from_str_radix(encoded, 16).map_err(|_| invalid())?
                }
                b'b' => 8,
                b'f' => 12,
                b'n' => 10,
                b'r' => 13,
                b't' => 9,
                b'"' | b'\\' | b'/' => u16::from(escape),
                _ => return Err(invalid()),
            };
            units.push(unit);
        } else if byte.is_ascii() {
            units.push(u16::from(byte));
        } else {
            return Err(invalid());
        }
    }
    Ok(units)
}

#[cfg(windows)]
fn native_path_from_wide(units: &[u16]) -> io::Result<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    Ok(PathBuf::from(std::ffi::OsString::from_wide(units)))
}

#[cfg(unix)]
fn native_path_from_wide(units: &[u16]) -> io::Result<PathBuf> {
    use std::os::unix::ffi::OsStringExt;
    let mut bytes = Vec::new();
    for unit in char::decode_utf16(units.iter().copied()) {
        match unit {
            Ok(value) => bytes.extend(value.encode_utf8(&mut [0; 4]).as_bytes()),
            Err(error) if (0xdc80..=0xdcff).contains(&error.unpaired_surrogate()) => {
                bytes.push((error.unpaired_surrogate() - 0xdc00) as u8);
            }
            Err(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "invalid Unix pathname",
                ));
            }
        }
    }
    Ok(PathBuf::from(std::ffi::OsString::from_vec(bytes)))
}
