//! Original producing observations, never execution or release admission.
//! A scope correlates with a supervisor policy only after its closed journal is
//! independently verified. Retained entries keep their original scope and PID.
use crate::backend_process::input::ContentIdentity;
use crate::backend_process::input::content::AddressedInputIdentity;
use std::io;
#[cfg(all(test, molt_backend_daemon))]
use std::sync::Arc;

/// Validated wire identity of one producer command.
#[derive(Default)]
pub(crate) struct EmissionScope(Option<Box<str>>);

impl EmissionScope {
    pub(crate) fn parse(scope: Option<&str>) -> io::Result<Self> {
        if scope.is_some_and(|text| !super::syntax_facts::is_sha256(text)) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "emission scope must be 64 lowercase hexadecimal characters",
            ));
        }
        Ok(Self(scope.map(Box::from)))
    }

    pub(crate) fn wire(&self) -> Option<&str> {
        self.0.as_deref()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum ProducerKind {
    OneShot,
    #[cfg(molt_backend_daemon)]
    Daemon,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct EmissionProducer {
    pub(crate) kind: ProducerKind,
    pub(crate) process_id: u32,
    pub(crate) scope: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
pub(crate) enum CodegenOrigin {
    InProcess {
        process_id: u32,
    },
    CachedObject {
        cache_key: String,
    },
    #[cfg(feature = "native-backend")]
    NativeWorkers {
        workers: Vec<crate::backend_process::native_batch::NativeWorkerOrigin>,
    },
}
impl CodegenOrigin {
    pub(crate) fn in_process() -> Self {
        Self::InProcess {
            process_id: std::process::id(),
        }
    }
    #[cfg(molt_backend_daemon)]
    fn retained_bytes(&self) -> usize {
        match self {
            Self::InProcess { .. } => 0,
            Self::CachedObject { cache_key } => cache_key.capacity(),
            #[cfg(feature = "native-backend")]
            Self::NativeWorkers { workers } => {
                workers.capacity()
                    * std::mem::size_of::<crate::backend_process::native_batch::NativeWorkerOrigin>(
                    )
                    + workers
                        .iter()
                        .map(|w| w.retained_bytes() - std::mem::size_of_val(w))
                        .sum::<usize>()
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct EmissionOrigin {
    schema: String,
    pub(crate) producer: EmissionProducer,
    pub(crate) input: AddressedInputIdentity,
    pub(crate) output: ContentIdentity,
    pub(crate) codegen: CodegenOrigin,
}
impl EmissionOrigin {
    pub(crate) fn new(
        scope: &EmissionScope,
        kind: ProducerKind,
        input: AddressedInputIdentity,
        output: ContentIdentity,
        codegen: CodegenOrigin,
    ) -> Self {
        Self {
            schema: "molt.backend-emission-origin.v1".into(),
            producer: EmissionProducer {
                kind,
                process_id: std::process::id(),
                scope: scope.wire().map(str::to_owned),
            },
            input,
            output,
            codegen,
        }
    }
    #[cfg(molt_backend_daemon)]
    pub(crate) fn daemon(
        scope: &EmissionScope,
        input: AddressedInputIdentity,
        output: ContentIdentity,
        codegen: CodegenOrigin,
    ) -> Self {
        Self::new(scope, ProducerKind::Daemon, input, output, codegen)
    }
    #[cfg(molt_backend_daemon)]
    pub(crate) fn retained_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.schema.capacity()
            + self.producer.scope.as_ref().map_or(0, String::capacity)
            + self.input.retained_bytes()
            + self.output.sha256.capacity()
            + self.codegen.retained_bytes()
    }
}

/// A cache generation owns both output and its original producing observation.
#[cfg(molt_backend_daemon)]
#[derive(Debug)]
pub(crate) struct DaemonCacheEntry {
    pub(crate) bytes: Box<[u8]>,
    pub(crate) origin: EmissionOrigin,
}
#[cfg(molt_backend_daemon)]
impl DaemonCacheEntry {
    pub(crate) fn new(bytes: Box<[u8]>, origin: EmissionOrigin) -> Self {
        Self { bytes, origin }
    }
    pub(crate) fn retained_bytes(&self) -> usize {
        std::mem::size_of::<Self>() + self.origin.retained_bytes()
            - std::mem::size_of::<EmissionOrigin>()
            + self.bytes.len()
            + 2 * std::mem::size_of::<usize>() // shared cache generation header
    }
    #[cfg(test)]
    pub(crate) fn fixture(bytes: impl AsRef<[u8]>) -> Arc<Self> {
        let bytes = Box::<[u8]>::from(bytes.as_ref());
        let origin = EmissionOrigin::daemon(
            &EmissionScope::default(),
            AddressedInputIdentity::fixture(),
            ContentIdentity::of_bytes(&bytes),
            CodegenOrigin::in_process(),
        );
        Arc::new(Self::new(bytes, origin))
    }
}

/// Result at the existing output publication boundary, before process admission.
pub(crate) struct EmittedArtifact {
    pub(crate) output: ContentIdentity,
    pub(crate) codegen: CodegenOrigin,
}
