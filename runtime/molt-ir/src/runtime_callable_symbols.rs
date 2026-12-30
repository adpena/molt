//! Runtime callable-symbol admission from the exact bytes selected by the CLI.

use crate::content_digest::bytes_to_lower_hex;
use sha2::{Digest, Sha256};
use std::borrow::Cow;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::backend_environment::{BackendEnv, BackendEnvironment};
use crate::runtime_fn_generated::RuntimeFn;

const RUNTIME_CALLABLE_SYMBOLS_ENV: &str = BackendEnv::MOLT_RUNTIME_CALLABLE_SYMBOLS.name();
const RUNTIME_CALLABLE_SYMBOLS_SHA256_ENV: &str =
    BackendEnv::MOLT_RUNTIME_CALLABLE_SYMBOLS_SHA256.name();

#[derive(Debug)]
pub enum RuntimeCallableAdmissionError {
    IncompleteSelection,
    InvalidDigest,
    DigestMismatch {
        expected: String,
        actual: String,
    },
    Read {
        path: PathBuf,
        source: std::io::Error,
    },
    Utf8(std::str::Utf8Error),
    Empty,
}

impl std::fmt::Display for RuntimeCallableAdmissionError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::IncompleteSelection => write!(
                formatter,
                "{RUNTIME_CALLABLE_SYMBOLS_ENV} and {RUNTIME_CALLABLE_SYMBOLS_SHA256_ENV} must both be supplied for native callable admission"
            ),
            Self::InvalidDigest => write!(
                formatter,
                "{RUNTIME_CALLABLE_SYMBOLS_SHA256_ENV} must be a lowercase SHA256 digest"
            ),
            Self::DigestMismatch { expected, actual } => write!(
                formatter,
                "runtime callable input SHA256 mismatch: expected {expected}, got {actual}"
            ),
            Self::Read { path, source } => write!(
                formatter,
                "cannot read runtime callable input {}: {source}",
                path.display()
            ),
            Self::Utf8(source) => {
                write!(formatter, "runtime callable input is not UTF-8: {source}")
            }
            Self::Empty => formatter.write_str("runtime callable input is empty"),
        }
    }
}

impl std::error::Error for RuntimeCallableAdmissionError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Read { source, .. } => Some(source),
            Self::Utf8(source) => Some(source),
            _ => None,
        }
    }
}

fn parse_admitted_callable_symbols(
    contents: &[u8],
    expected_sha256: &str,
) -> Result<RuntimeFnSet, RuntimeCallableAdmissionError> {
    if expected_sha256.len() != 64
        || !expected_sha256
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(RuntimeCallableAdmissionError::InvalidDigest);
    }
    let actual = bytes_to_lower_hex(Sha256::digest(contents).as_ref());
    if actual != expected_sha256 {
        return Err(RuntimeCallableAdmissionError::DigestMismatch {
            expected: expected_sha256.to_owned(),
            actual,
        });
    }
    // Decode precisely the admitted buffer. Do not reopen a mutable path after
    // verification, or infer the expected digest from the file's name.
    let contents = std::str::from_utf8(contents).map_err(RuntimeCallableAdmissionError::Utf8)?;
    let mut symbols = contents
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .peekable();
    if symbols.peek().is_none() {
        return Err(RuntimeCallableAdmissionError::Empty);
    }
    // The archive projection also enumerates raw runtime exports. Only
    // entries with the compiler's generated call contract can be emitted
    // through the typed runtime-call path.
    Ok(symbols.filter_map(RuntimeFn::from_symbol).collect())
}

/// The selected input's exact bytes with the entries they admit, or `None`
/// when the pair is absent. The one verification both admission and failure
/// preservation use.
fn read_admitted_input(
    path: Option<&OsStr>,
    expected_sha256: Option<&OsStr>,
) -> Result<Option<(AdmittedCallableInput, RuntimeFnSet)>, RuntimeCallableAdmissionError> {
    let (path, expected_sha256) = match (path, expected_sha256) {
        (None, None) => return Ok(None),
        (Some(path), Some(digest)) => (Path::new(path), digest),
        _ => return Err(RuntimeCallableAdmissionError::IncompleteSelection),
    };
    let digest = expected_sha256
        .to_str()
        .ok_or(RuntimeCallableAdmissionError::InvalidDigest)?;
    let contents = std::fs::read(path).map_err(|source| RuntimeCallableAdmissionError::Read {
        path: path.to_owned(),
        source,
    })?;
    let entries = parse_admitted_callable_symbols(&contents, digest)?;
    Ok(Some((
        AdmittedCallableInput {
            bytes: contents,
            sha256: digest.to_owned(),
        },
        entries,
    )))
}

/// The exact callable input a request admitted: its verified bytes and their
/// SHA-256. A failed native batch preserves it so the batch's replay admits
/// the same set without the build's transient input path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdmittedCallableInput {
    pub bytes: Vec<u8>,
    pub sha256: String,
}

/// Read and verify the current request's selected callable input again.
/// `None` when the request selects none (standalone codegen).
pub fn read_selected_callable_input(
    environment: &BackendEnvironment,
) -> Result<Option<AdmittedCallableInput>, RuntimeCallableAdmissionError> {
    let path = environment.var_os(BackendEnv::MOLT_RUNTIME_CALLABLE_SYMBOLS);
    let digest = environment.var_os(BackendEnv::MOLT_RUNTIME_CALLABLE_SYMBOLS_SHA256);
    Ok(read_admitted_input(path.as_deref(), digest.as_deref())?.map(|(input, _)| input))
}

/// One immutable admission of the exact CLI-selected callable buffer.
///
/// A request shares this snapshot across modules and carried worker scopes.
/// Another request must admit its own input; unscoped one-shot callers retain
/// their original fresh-read behavior. This promises no final-link locality.
pub struct RuntimeCallableSymbols {
    entries: Option<RuntimeFnSet>,
}

impl std::fmt::Debug for RuntimeCallableSymbols {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("RuntimeCallableSymbols")
            .field(
                "symbol_count",
                &self.entries.as_ref().map(RuntimeFnSet::len),
            )
            .finish()
    }
}

impl RuntimeCallableSymbols {
    pub(crate) fn load(
        mut lookup: impl FnMut(BackendEnv) -> Option<OsString>,
    ) -> Result<Self, RuntimeCallableAdmissionError> {
        let path = lookup(BackendEnv::MOLT_RUNTIME_CALLABLE_SYMBOLS);
        let digest = lookup(BackendEnv::MOLT_RUNTIME_CALLABLE_SYMBOLS_SHA256);
        let entries =
            read_admitted_input(path.as_deref(), digest.as_deref())?.map(|(_, entries)| entries);
        Ok(Self { entries })
    }

    /// Invalid selected input is a contract violation, including for optional
    /// consumers. Only a completely absent pair denotes standalone codegen.
    pub fn capture(environment: &BackendEnvironment) -> Arc<Self> {
        Self::try_capture(environment)
            .unwrap_or_else(|err| panic!("native runtime callable admission failed: {err}"))
    }

    /// The first outcome, including a refusal, belongs to this request.
    /// No worker may admit repaired or replaced bytes mid-request.
    pub fn try_capture(
        environment: &BackendEnvironment,
    ) -> Result<Arc<Self>, &RuntimeCallableAdmissionError> {
        environment.runtime_callable_symbols()
    }

    pub fn admitted(&self) -> Option<&RuntimeFnSet> {
        self.entries.as_ref()
    }

    /// Each request decodes its provider set once.
    pub fn runtime_fn_set(&self) -> RuntimeFnSet {
        self.entries.clone().unwrap_or_default()
    }

    /// Resolver emission requires the selected callable set. The existing
    /// carve-out remains confined to molt-ir's own unit-test configuration;
    /// dependencies and production consumers fail closed without admission.
    pub fn required_entries(&self) -> Cow<'_, RuntimeFnSet> {
        if let Some(entries) = self.admitted() {
            return Cow::Borrowed(entries);
        }
        #[cfg(test)]
        {
            Cow::Owned(RuntimeFnSet::default())
        }
        #[cfg(not(test))]
        {
            panic!(
                "native backend cannot emit the per-app callable resolver without the linked runtime staticlib's callable-symbol set; the CLI must supply {} and {} before codegen",
                RUNTIME_CALLABLE_SYMBOLS_ENV, RUNTIME_CALLABLE_SYMBOLS_SHA256_ENV
            )
        }
    }
}

#[cfg(test)]
mod tests;

/// A set of runtime entries as a dense bitset over `RuntimeFn` indices.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuntimeFnSet {
    bits: Box<[u64]>,
}

impl Default for RuntimeFnSet {
    fn default() -> Self {
        Self {
            bits: vec![0; RuntimeFn::COUNT.div_ceil(64)].into_boxed_slice(),
        }
    }
}

impl FromIterator<RuntimeFn> for RuntimeFnSet {
    fn from_iter<T: IntoIterator<Item = RuntimeFn>>(entries: T) -> Self {
        let mut set = Self::default();
        for entry in entries {
            set.insert(entry);
        }
        set
    }
}

impl RuntimeFnSet {
    pub fn len(&self) -> usize {
        self.bits
            .iter()
            .map(|word| word.count_ones() as usize)
            .sum()
    }

    pub fn is_empty(&self) -> bool {
        self.bits.iter().all(|&word| word == 0)
    }

    pub fn insert(&mut self, function: RuntimeFn) {
        let index = function.index();
        self.bits[index / 64] |= 1 << (index % 64);
    }

    pub fn remove(&mut self, function: RuntimeFn) {
        let index = function.index();
        self.bits[index / 64] &= !(1 << (index % 64));
    }

    pub fn contains(&self, function: RuntimeFn) -> bool {
        let index = function.index();
        self.bits[index / 64] & (1 << (index % 64)) != 0
    }
}
