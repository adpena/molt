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
    #[cfg(all(test, feature = "native-backend"))]
    pub(crate) fn batches(&self) -> usize {
        match self {
            Self::NativeWorkers { workers } => workers.len(),
            Self::InProcess { .. } | Self::CachedObject { .. } => 1,
        }
    }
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

/// The emitted program's late-TIR facts. On the wire: the digest in hex and
/// the fired passes by registry spelling, in registry order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(try_from = "LateTirWire", into = "LateTirWire")]
pub(crate) struct LateTirOrigin(pub(crate) molt_backend::tir::pipeline_cache::LateTirFacts);

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct LateTirWire {
    digest: String,
    passes_fired: Vec<String>,
}

impl From<LateTirOrigin> for LateTirWire {
    fn from(LateTirOrigin(facts): LateTirOrigin) -> Self {
        Self {
            digest: molt_ir::content_digest::bytes_to_lower_hex(&facts.digest),
            passes_fired: facts
                .passes_fired
                .iter()
                .map(|pass| pass.as_str().to_owned())
                .collect(),
        }
    }
}

impl TryFrom<LateTirWire> for LateTirOrigin {
    type Error = String;

    fn try_from(wire: LateTirWire) -> Result<Self, String> {
        let mut digest = [0; 32];
        if !super::syntax_facts::is_sha256(&wire.digest) {
            return Err("late TIR digest must be 64 lowercase hexadecimal characters".into());
        }
        for (byte, pair) in digest
            .iter_mut()
            .zip(wire.digest.as_bytes().as_chunks::<2>().0)
        {
            let pair = std::str::from_utf8(pair).map_err(|error| error.to_string())?;
            *byte = u8::from_str_radix(pair, 16).map_err(|error| error.to_string())?;
        }
        let mut passes_fired = molt_backend::tir::PassSet::default();
        for name in &wire.passes_fired {
            let pass = molt_backend::tir::PassId::from_name(name)
                .ok_or_else(|| format!("unknown fired pass {name:?}"))?;
            passes_fired = passes_fired.with(pass);
        }
        Ok(Self(molt_backend::tir::pipeline_cache::LateTirFacts {
            digest,
            passes_fired,
        }))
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
    pub(crate) late_tir: LateTirOrigin,
}
impl EmissionOrigin {
    pub(crate) fn new(
        scope: &EmissionScope,
        kind: ProducerKind,
        input: AddressedInputIdentity,
        artifact: EmittedArtifact,
    ) -> Self {
        let EmittedArtifact {
            output,
            codegen,
            late_tir,
            standalone_key: _,
        } = artifact;
        Self {
            schema: "molt.backend-emission-origin.v2".into(),
            producer: EmissionProducer {
                kind,
                process_id: std::process::id(),
                scope: scope.wire().map(str::to_owned),
            },
            input,
            output,
            codegen,
            late_tir: LateTirOrigin(late_tir),
        }
    }
    #[cfg(molt_backend_daemon)]
    pub(crate) fn daemon(
        scope: &EmissionScope,
        input: AddressedInputIdentity,
        artifact: EmittedArtifact,
    ) -> Self {
        Self::new(scope, ProducerKind::Daemon, input, artifact)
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
            EmittedArtifact::fixture(&bytes),
        );
        Arc::new(Self::new(bytes, origin))
    }
}

/// Result at the existing output publication boundary, before process admission.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct EmittedArtifact {
    /// Canonical cache address, including a cold write. Only codegen names a hit.
    pub(crate) standalone_key: Option<[u8; 32]>,
    pub(crate) output: ContentIdentity,
    pub(crate) codegen: CodegenOrigin,
    pub(crate) late_tir: molt_backend::tir::pipeline_cache::LateTirFacts,
}

impl EmittedArtifact {
    #[cfg(feature = "native-backend")]
    pub(crate) fn write_object(
        output_path: &std::path::Path,
        obj_output: molt_backend::CompileOutput,
        standalone_key: Option<[u8; 32]>,
    ) -> std::io::Result<Self> {
        super::io_limits::write_output_path(output_path, &obj_output.bytes)?;
        let output = ContentIdentity::of_bytes(&obj_output.bytes);
        Ok(EmittedArtifact {
            standalone_key,
            codegen: match obj_output.reused_object_key {
                Some(cache_key) => CodegenOrigin::CachedObject { cache_key },
                None => CodegenOrigin::in_process(),
            },
            output,
            late_tir: obj_output
                .late_tir
                .expect("a whole-application compile reports its late TIR"),
        })
    }

    #[cfg(test)]
    pub(crate) fn fixture(bytes: &[u8]) -> Self {
        Self {
            standalone_key: None,
            output: ContentIdentity::of_bytes(bytes),
            codegen: CodegenOrigin::in_process(),
            late_tir: molt_backend::tir::pipeline_cache::LateTirFacts {
                digest: [0; 32],
                passes_fired: Default::default(),
            },
        }
    }
}
