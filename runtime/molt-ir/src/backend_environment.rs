//! One environment catalog for frontend identities, daemon request custody,
//! native worker inputs and diagnostic cache bypass. No cache-local knob list.
//!
//! Admit settings once at the command or request boundary. Every compiler
//! stage receives the selected environment explicitly, including work sent
//! to a worker thread and options forwarded to child backend processes.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::{self, Write};
use std::process::Command;
use std::sync::{Arc, Mutex, OnceLock};

use crate::content_digest::CompilationCacheKey;
use crate::debug_artifacts::DebugArtifacts;
use crate::runtime_callable_symbols::{RuntimeCallableAdmissionError, RuntimeCallableSymbols};
use crate::stage_audit::AuditStage;

include!(concat!(env!("OUT_DIR"), "/backend_environment_keys.rs"));

impl BackendSemanticTarget {
    /// Whether the code generator reads the group (every job is a native job;
    /// a wasm32 program names its target triple).
    fn is_semantic(self) -> bool {
        matches!(self, Self::Native)
    }
}

/// Fixed-width identity computed from the actual selected backend settings.
/// Raw settings remain owned by the active request, never by resident entries.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SemanticBackendIdentity([u8; 32]);

/// Which settings an identity names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SemanticProjection {
    /// Everything a whole requested artifact depends on, including the reuse
    /// entry it embeds (the shared stdlib archive key and manifest).
    Request,
    /// What a code generator reads while compiling one function. Reuse-only
    /// transport selects an artifact but never changes how a body compiles;
    /// it also carries compiler provenance, which a refresh renames. Python's
    /// `codegen_environment_inputs` is the same projection.
    Codegen,
}

impl SemanticBackendIdentity {
    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    fn from_request_settings(
        projection: SemanticProjection,
        environment: &BackendEnvironment,
    ) -> Self {
        let mut digest = CompilationCacheKey::new(match projection {
            SemanticProjection::Request => b"molt-backend-semantic-environment-v1".as_slice(),
            SemanticProjection::Codegen => b"molt-backend-codegen-environment-v1".as_slice(),
        });
        // The one code generator target; kept in the digest so native cache
        // identities stay stable.
        digest.field(b"target", b"native");
        for key in daemon_request_env_keys().filter(|key| {
            let group = key.group();
            group.semantic_target().is_semantic()
                && (projection == SemanticProjection::Request || !group.request_reuse_only())
        }) {
            if let Some(value) = environment.get(key) {
                digest.field(b"name", key.name().as_bytes());
                match key.group().projection() {
                    BackendIdentityProjection::Raw => digest.field(b"raw", value.as_bytes()),
                    BackendIdentityProjection::Presence => digest.field(b"present", b""),
                }
            }
        }
        Self(digest.finish_bytes())
    }
}

/// The variables a daemon request carries.
pub fn daemon_request_env_keys() -> impl Iterator<Item = BackendEnv> {
    BackendEnv::ALL
        .iter()
        .copied()
        .filter(|key| key.group().request_scoped())
}

/// One invocation owns the stream. Worker copies share its writer and first
/// error so a failed diagnostic write cannot publish a successful profile.
#[derive(Clone)]
pub struct ProfileStream(Arc<Mutex<io::Result<io::BufWriter<std::fs::File>>>>);

impl ProfileStream {
    pub fn record(&self, value: &impl serde::Serialize) {
        let mut state = self.0.lock().expect("compiler profile writer");
        if let Ok(writer) = &mut *state {
            let result = serde_json::to_writer(&mut *writer, value)
                .map_err(io::Error::from)
                .and_then(|()| writer.write_all(b"\n"));
            if let Err(error) = result {
                *state = Err(error);
            }
        }
    }

    pub fn finish(&self) -> io::Result<()> {
        match &mut *self.0.lock().expect("compiler profile writer") {
            Ok(writer) => writer.flush(),
            Err(error) => Err(io::Error::new(error.kind(), error.to_string())),
        }
    }
}

/// One admitted compiler environment. An absent setting and an empty value
/// are distinct. Read-only facts are shared by all of the request's workers.
#[derive(Default)]
pub struct BackendEnvironment {
    values: BTreeMap<BackendEnv, String>,
    transport: EnvironmentTransport,
    semantics: OnceLock<SemanticBackendIdentity>,
    codegen: OnceLock<SemanticBackendIdentity>,
    runtime_callable_symbols:
        OnceLock<Result<Arc<RuntimeCallableSymbols>, RuntimeCallableAdmissionError>>,
    debug_artifacts: OnceLock<DebugArtifacts>,
    profile: OnceLock<ProfileStream>,
    audit_stage: OnceLock<Option<AuditStage>>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum EnvironmentTransport {
    #[default]
    Process,
    Request,
}

#[derive(Debug)]
pub enum BackendEnvironmentRefusal {
    UnknownKey(String),
    FixedForService(BackendEnv),
    ExpectedString(BackendEnv),
    NonUnicode(BackendEnv),
}

impl std::fmt::Display for BackendEnvironmentRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnknownKey(name) => write!(f, "unknown backend environment variable {name}"),
            Self::FixedForService(key) => write!(
                f,
                "{} is fixed for the daemon's lifetime and cannot vary per request",
                key.name()
            ),
            Self::ExpectedString(key) => write!(
                f,
                "backend environment variable {} must be a string",
                key.name()
            ),
            Self::NonUnicode(key) => {
                write!(
                    f,
                    "backend environment variable {} must be UTF-8",
                    key.name()
                )
            }
        }
    }
}

impl std::error::Error for BackendEnvironmentRefusal {}

impl std::fmt::Debug for BackendEnvironment {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BackendEnvironment")
            .field("transport", &self.transport)
            .field("settings", &self.values.keys().collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}

impl PartialEq for BackendEnvironment {
    fn eq(&self, other: &Self) -> bool {
        self.values == other.values && self.transport == other.transport
    }
}
impl Eq for BackendEnvironment {}

impl BackendEnvironment {
    pub fn begin_profile(&self, path: &std::path::Path) -> io::Result<()> {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)?;
        }
        let file = std::fs::File::create_new(path)?;
        self.profile
            .set(ProfileStream(Arc::new(Mutex::new(Ok(io::BufWriter::new(
                file,
            ))))))
            .map_err(|_| io::Error::other("compiler profile already active"))
    }

    pub fn profile(&self) -> Option<&ProfileStream> {
        self.profile.get()
    }

    /// Capture a standalone command's settings and paths before compilation.
    pub fn capture() -> Result<Self, BackendEnvironmentRefusal> {
        Self::from_process_settings(std::env::vars_os())
    }

    /// Admit an explicit process snapshot for an embedded compiler. Request
    /// overlays must still pass through `from_request`.
    pub fn from_process_settings(
        settings: impl IntoIterator<Item = (OsString, OsString)>,
    ) -> Result<Self, BackendEnvironmentRefusal> {
        Ok(Self {
            values: settings
                .into_iter()
                .filter_map(|(name, value)| Some((BackendEnv::from_name(name.to_str()?)?, value)))
                .map(|(key, value)| {
                    value
                        .into_string()
                        .map(|value| (key, value))
                        .map_err(|_| BackendEnvironmentRefusal::NonUnicode(key))
                })
                .collect::<Result<_, _>>()?,
            ..Self::default()
        })
    }

    /// Set one input that a typed request names. It replaces an ambient value,
    /// and it comes before the first observation of the environment.
    pub fn bind(&mut self, key: BackendEnv, value: String) {
        self.values.insert(key, value);
    }

    /// The same settings with those that a build chose. No observation of the
    /// first environment stays.
    pub fn with(&self, chosen: impl IntoIterator<Item = (BackendEnv, String)>) -> Self {
        let mut values = self.values.clone();
        values.extend(chosen);
        Self {
            values,
            transport: self.transport,
            ..Self::default()
        }
    }

    /// The settings with the runtime that a build chose for its program.
    pub fn with_runtime(&self, callable_symbols: String, sha256: String) -> Self {
        self.with([
            (BackendEnv::MOLT_RUNTIME_CALLABLE_SYMBOLS, callable_symbols),
            (BackendEnv::MOLT_RUNTIME_CALLABLE_SYMBOLS_SHA256, sha256),
        ])
    }

    /// Repeat the same standalone invocation with fresh observations. A callable
    /// manifest can disappear or be repaired between builds. Neither a successful
    /// admission nor a refusal may outlive the request that observed it.
    pub fn begin_invocation(&mut self) {
        *self = Self {
            values: std::mem::take(&mut self.values),
            transport: self.transport,
            ..Self::default()
        };
    }

    /// Only service-owned settings are inherited on a request carrier.
    pub fn empty_request(&self) -> Self {
        let values = self
            .values
            .iter()
            .filter(|(key, _)| !key.group().request_scoped())
            .map(|(&key, value)| (key, value.clone()))
            .collect();
        Self {
            values,
            transport: EnvironmentTransport::Request,
            ..Self::default()
        }
    }

    /// Consume the request's wire keys and values at the carrier boundary.
    pub fn from_request(
        &self,
        object: &serde_json::Map<String, serde_json::Value>,
    ) -> Result<Self, BackendEnvironmentRefusal> {
        let mut environment = self.empty_request();
        for (name, value) in object {
            let key = BackendEnv::from_name(name)
                .ok_or_else(|| BackendEnvironmentRefusal::UnknownKey(name.clone()))?;
            if !key.group().request_scoped() {
                return Err(BackendEnvironmentRefusal::FixedForService(key));
            }
            let value = value
                .as_str()
                .ok_or(BackendEnvironmentRefusal::ExpectedString(key))?;
            environment.values.insert(key, value.into());
        }
        Ok(environment)
    }

    #[cfg(test)]
    fn from_values<'a>(values: impl IntoIterator<Item = (BackendEnv, &'a str)>) -> Self {
        Self {
            values: values
                .into_iter()
                .map(|(key, value)| (key, value.into()))
                .collect(),
            transport: EnvironmentTransport::Request,
            ..Self::default()
        }
    }

    pub fn get(&self, key: BackendEnv) -> Option<&str> {
        self.values.get(&key).map(String::as_str)
    }

    pub fn enabled(&self, key: BackendEnv) -> bool {
        self.get(key) == Some("1")
    }

    pub fn var(&self, key: BackendEnv) -> Result<String, std::env::VarError> {
        self.get(key)
            .map(str::to_owned)
            .ok_or(std::env::VarError::NotPresent)
    }

    pub fn var_os(&self, key: BackendEnv) -> Option<OsString> {
        self.get(key).map(OsString::from)
    }

    pub fn is_set(&self, key: BackendEnv) -> bool {
        self.values.contains_key(&key)
    }

    pub fn semantic_identity(&self) -> SemanticBackendIdentity {
        *self.semantics.get_or_init(|| {
            SemanticBackendIdentity::from_request_settings(SemanticProjection::Request, self)
        })
    }

    pub fn codegen_identity(&self) -> SemanticBackendIdentity {
        *self.codegen.get_or_init(|| {
            SemanticBackendIdentity::from_request_settings(SemanticProjection::Codegen, self)
        })
    }

    pub(crate) fn runtime_callable_symbols(
        &self,
    ) -> Result<Arc<RuntimeCallableSymbols>, &RuntimeCallableAdmissionError> {
        self.runtime_callable_symbols
            .get_or_init(|| RuntimeCallableSymbols::load(|key| self.var_os(key)).map(Arc::new))
            .as_ref()
            .cloned()
    }

    /// Request settings never leak from the process that serves the carrier.
    pub fn configure_child(&self, command: &mut Command) {
        if self.transport != EnvironmentTransport::Request {
            return;
        }
        for key in daemon_request_env_keys() {
            match self.values.get(&key) {
                Some(value) => command.env(key.name(), value),
                None => command.env_remove(key.name()),
            };
        }
    }

    pub fn compilation_diagnostics_requested(&self) -> bool {
        BackendEnv::ALL
            .iter()
            .filter(|key| key.group().diagnostic_bypass())
            .any(|key| self.is_set(*key))
    }

    pub fn debug_artifacts(&self) -> &DebugArtifacts {
        self.debug_artifacts
            .get_or_init(|| DebugArtifacts::for_environment(self))
    }

    pub fn stage_audit_enabled(&self, stage: AuditStage) -> bool {
        self.audit_stage
            .get_or_init(|| crate::stage_audit::select(self))
            .is_some_and(|selected| stage <= selected)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NativeCodegenEnvironment {
    schema: u32,
    /// Raw child-process values also form the independently replayable failure manifest.
    pub values: BTreeMap<BackendEnv, Option<String>>,
}

const NATIVE_CODEGEN_ENVIRONMENT_SCHEMA: u32 = 2;

impl NativeCodegenEnvironment {
    pub fn capture(environment: &BackendEnvironment) -> io::Result<Self> {
        Self::from_lookup(|key| Ok(environment.get(key).map(str::to_owned)))
    }

    pub fn from_lookup(
        mut lookup: impl FnMut(BackendEnv) -> io::Result<Option<String>>,
    ) -> io::Result<Self> {
        let values = BackendEnv::ALL
            .iter()
            .filter(|key| key.group().native_codegen_identity())
            .map(|key| lookup(*key).map(|value| (*key, value)))
            .collect::<io::Result<_>>()?;
        Ok(Self {
            schema: NATIVE_CODEGEN_ENVIRONMENT_SCHEMA,
            values,
        })
    }

    /// The serialized job binds exactly the environment inherited by its worker.
    /// Replay rejects drift instead of silently compiling a different contract.
    pub fn validate_current(&self, environment: &BackendEnvironment) -> io::Result<()> {
        let current = Self::capture(environment)?;
        if self == &current {
            return Ok(());
        }
        let changed: Vec<_> = current
            .values
            .keys()
            .filter(|name| self.values.get(*name) != current.values.get(*name))
            .collect();
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "native worker codegen environment differs from serialized job (schema {} vs {}): {changed:?}",
                self.schema, current.schema,
            ),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presence_and_emitter_controls_are_distinct_serialized_inputs() {
        let absent = NativeCodegenEnvironment::from_lookup(|_| Ok(None)).unwrap();
        for (key, value) in [
            (BackendEnv::MOLT_DISABLE_SPLIT_FIELD_DEFOREST, ""),
            (BackendEnv::MOLT_BACKEND_ENABLE_VERIFIER, "1"),
            (BackendEnv::MOLT_LLVM_OPT_LEVEL, "O1"),
        ] {
            let changed = NativeCodegenEnvironment::from_lookup(|probe| {
                Ok((probe == key).then(|| value.to_string()))
            })
            .unwrap();
            assert_ne!(absent, changed);
            assert!(daemon_request_env_keys().any(|request_key| request_key == key));
        }
        assert_eq!(
            BackendEnv::from_name("MOLT_DISABLE_SPLIT_FIELD_DEFORESTING"),
            None
        );
    }

    #[test]
    fn names_round_trip_through_the_closed_key_set() {
        for key in BackendEnv::ALL {
            assert_eq!(BackendEnv::from_name(key.name()), Some(*key));
        }
    }

    #[test]
    fn requests_admit_only_request_scoped_catalog_strings() {
        let parse = |value: serde_json::Value| {
            BackendEnvironment::capture()
                .unwrap()
                .from_request(value.as_object().expect("object"))
        };
        let env =
            parse(serde_json::json!({"MOLT_ENTRY_MODULE": "app", "MOLT_DISABLE_SPLIT_FIELD_DEFOREST": ""}))
                .expect("catalog strings");
        assert_eq!(env.get(BackendEnv::MOLT_ENTRY_MODULE), Some("app"));
        assert_eq!(
            env.get(BackendEnv::MOLT_DISABLE_SPLIT_FIELD_DEFOREST),
            Some("")
        );
        assert_eq!(env.get(BackendEnv::MOLT_BACKEND_OPT_LEVEL), None);
        assert!(parse(serde_json::json!({"MOLT_NOT_A_SETTING": "1"})).is_err());
        assert!(parse(serde_json::json!({"MOLT_ENTRY_MODULE": 1})).is_err());
        assert!(parse(serde_json::json!({"MOLT_BACKEND_COMPILER_FINGERPRINT": "x"})).is_err());
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn process_capture_refuses_non_unicode_settings_before_daemon_or_cache_admission() {
        #[cfg(unix)]
        let invalid = {
            use std::os::unix::ffi::OsStringExt;
            std::ffi::OsString::from_vec(vec![0xff])
        };
        #[cfg(windows)]
        let invalid = {
            use std::os::windows::ffi::OsStringExt;
            std::ffi::OsString::from_wide(&[0xd800])
        };

        for key in [
            BackendEnv::MOLT_DUMP_REWRITTEN_FUNC,
            BackendEnv::MOLT_STDLIB_OBJ,
            BackendEnv::MOLT_BACKEND_BATCH_SIZE,
        ] {
            let error =
                BackendEnvironment::from_process_settings([(key.name().into(), invalid.clone())])
                    .unwrap_err();
            assert!(
                matches!(&error, BackendEnvironmentRefusal::NonUnicode(actual) if *actual == key)
            );
            assert!(error.to_string().contains(key.name()));
        }
    }

    #[test]
    fn request_settings_remain_independent_across_threads_and_workers() {
        let barrier = Arc::new(std::sync::Barrier::new(2));
        let run = |value: &'static str| {
            let environment = Arc::new(BackendEnvironment::from_values([(
                BackendEnv::MOLT_ENTRY_MODULE,
                value,
            )]));
            let barrier = Arc::clone(&barrier);
            std::thread::spawn(move || {
                barrier.wait();
                assert_eq!(
                    environment.var(BackendEnv::MOLT_ENTRY_MODULE).as_deref(),
                    Ok(value)
                );
                std::thread::spawn(move || environment.var(BackendEnv::MOLT_ENTRY_MODULE).ok())
                    .join()
                    .expect("worker")
            })
        };
        let (left, right) = (run("a"), run("b"));
        assert_eq!(left.join().expect("a").as_deref(), Some("a"));
        assert_eq!(right.join().expect("b").as_deref(), Some("b"));
    }

    #[test]
    fn a_child_process_gets_exactly_its_request_settings() {
        let envs = |command: &Command| -> BTreeMap<String, Option<String>> {
            command
                .get_envs()
                .map(|(name, value)| {
                    (
                        name.to_string_lossy().into_owned(),
                        value.map(|value| value.to_string_lossy().into_owned()),
                    )
                })
                .collect()
        };
        // Outside a request the child inherits this process's settings.
        let mut command = Command::new("molt-backend");
        BackendEnvironment::capture()
            .unwrap()
            .configure_child(&mut command);
        assert!(envs(&command).is_empty());

        let environment = BackendEnvironment::from_values([(BackendEnv::MOLT_ENTRY_MODULE, "app")]);
        let mut command = Command::new("molt-backend");
        environment.configure_child(&mut command);
        let envs = envs(&command);
        assert_eq!(
            envs.get("MOLT_ENTRY_MODULE"),
            Some(&Some("app".to_string()))
        );
        assert_eq!(
            envs.get("MOLT_STDLIB_OBJ"),
            Some(&None),
            "absent settings are removed"
        );
        assert!(
            !envs.contains_key("MOLT_BACKEND_COMPILER_FINGERPRINT"),
            "build identity stays with the process"
        );
        assert_eq!(envs.len(), daemon_request_env_keys().count());
    }

    #[test]
    fn process_snapshot_does_not_inherit_another_request() {
        let process = BackendEnvironment::capture().unwrap();
        let original = process.var(BackendEnv::MOLT_ENTRY_MODULE);
        let other = BackendEnvironment::from_values([(BackendEnv::MOLT_ENTRY_MODULE, "other")]);
        assert_eq!(
            other.var(BackendEnv::MOLT_ENTRY_MODULE).as_deref(),
            Ok("other")
        );
        assert_eq!(process.var(BackendEnv::MOLT_ENTRY_MODULE), original);
    }

    #[test]
    fn an_absent_request_key_stays_absent() {
        let request = BackendEnvironment::capture().unwrap().empty_request();
        assert!(!request.is_set(BackendEnv::MOLT_ENTRY_MODULE));
        assert!(request.var(BackendEnv::MOLT_ENTRY_MODULE).is_err());
    }
}

#[cfg(test)]
#[path = "backend_environment/semantic_tests.rs"]
mod semantic_tests;
