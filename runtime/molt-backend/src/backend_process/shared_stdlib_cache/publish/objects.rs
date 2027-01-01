//! Native object generations shared by application and stdlib archives. The input identity
//! binds the exact self-contained job, which carries its codegen settings, the
//! program-independent manifest fields, the executing compiler and the effective
//! code generation. One atomic envelope owns both output digest and object bytes;
//! there is no mixed object/sidecar generation.

use molt_ir::backend_environment::{BackendEnv, BackendEnvironment};
use std::ffi::OsString;
use std::fs::File;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use molt_ir::content_digest::bytes_to_lower_hex;
use serde::Serialize;
use sha2::{Digest, Sha256};

use super::files::{refresh_cache_entry_recency, sha256_file_hex};
use super::lock::{with_shared_stdlib_cache_producer_lock, with_shared_stdlib_cache_publish_lock};
use super::paths::{
    NATIVE_STDLIB_OBJECT_DIRECTORY, native_stdlib_archive_entry_path, resolved_archive_path,
    stdlib_archive_cache_root,
};
use crate::backend_process::native_batch::{
    MappedObject, NativeBatchObjectJob, NativeWorkerOrigin, validate_native_object_bytes,
};

const APPLICATION_PLAN_DOMAIN: &[u8] = b"native-application-archive-plan-v3\0";
const MAGIC: &[u8; 8] = b"MOLTNO02";
const HEADER_SIZE: usize = 8 + 32 + 32 + 8 + 8;
// The worker transport admits at most 16 KiB for its complete origin.
const MAX_ORIGIN_BYTES: usize = 16_384;

/// Both sources own their mapped bytes through archive assembly.
pub(crate) enum Constituent {
    Reused(MappedObject, NativeWorkerOrigin),
    Emitted(MappedObject, NativeWorkerOrigin),
}

impl Constituent {
    pub(crate) fn into_parts(self) -> (MappedObject, NativeWorkerOrigin) {
        match self {
            Self::Reused(object, origin) | Self::Emitted(object, origin) => (object, origin),
        }
    }

    /// On a cold key only the elected producer needs a compiler worker.
    /// Failed producers leave no promise for waiters. A follower re-admits
    /// the exact object and its origin or takes over if still missing.
    pub(crate) fn materialize(
        input: Option<(&NativeObjectCache, &[u8; 32])>,
        output: &Path,
        emit: impl FnOnce() -> io::Result<NativeWorkerOrigin>,
    ) -> io::Result<Self> {
        let build = || {
            let origin = emit()?;
            let object = MappedObject::file(output)?;
            let origin = match input {
                Some((cache, key)) => cache.publish(key, object.as_ref(), &origin)?,
                None => origin,
            };
            Ok(Self::Emitted(object, origin))
        };
        let Some((cache, key)) = input else {
            return build();
        };
        // A warm hit must not queue behind an unrelated cold stripe peer.
        if let Some((object, origin)) = cache.admit(key)? {
            return Ok(Self::Reused(object, origin));
        }
        with_shared_stdlib_cache_producer_lock(&cache.path(key), || match cache.admit(key)? {
            Some((object, origin)) => Ok(Self::Reused(object, origin)),
            None => build(),
        })
    }
}

pub(crate) struct NativeObjectCache {
    /// Only constituent objects can outlive the run that links them.
    object_root: PathBuf,
    /// Request-owned projections and application plans.
    cache_root: PathBuf,
    /// Refused emissions. An error names one, so they outlive the build and
    /// end with the workspace that holds the build.
    refused_root: PathBuf,
    authority: ObjectAuthority,
    /// The backend executable whose bytes the authority binds, and its file
    /// stamp when they were hashed. Workers run that path; a rebuild that
    /// replaces it mid-build would emit another binary's bytes under this
    /// key (HF-852), so publication re-checks the stamp first.
    executable: PathBuf,
    stamp: ExecutableStamp,
    product: Option<std::sync::Arc<molt_ir::backend_product::LoadedBackendProduct>>,
}

/// The admitted manifest and the exact wire prefix of its action fingerprint.
/// Open extension fields survive in both encodings, without exposing a second
/// manifest representation to the cache's consumers.
struct ObjectAuthority {
    manifest: String,
    tuple_prefix: Vec<u8>,
}

impl ObjectAuthority {
    fn from_manifest(value: &serde_json::Value) -> io::Result<Self> {
        let manifest = serde_json::to_string(value).map_err(io::Error::other)?;
        let mut tuple_prefix = Vec::new();
        // The existing key is the MessagePack tuple (authority, input). The
        // immutable first element is encoded once, including its exact framing.
        rmp::encode::write_array_len(&mut tuple_prefix, 2).map_err(io::Error::other)?;
        value
            .serialize(&mut rmp_serde::Serializer::new(&mut tuple_prefix).with_struct_map())
            .map_err(io::Error::other)?;
        Ok(Self {
            manifest,
            tuple_prefix,
        })
    }

    fn hash_input(&self, digest: &mut Sha256, input: &impl Serialize) -> io::Result<()> {
        digest.update(&self.tuple_prefix);
        input
            .serialize(&mut rmp_serde::Serializer::new(DigestWriter(digest)).with_struct_map())
            .map_err(io::Error::other)
    }
}

/// A file's identity cheap enough to compare on every publication: a rebuild
/// writes a new file (new inode) or new bytes (new length or mtime).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ExecutableStamp {
    len: u64,
    modified: Option<std::time::SystemTime>,
    #[cfg(unix)]
    inode: (u64, u64),
}

impl ExecutableStamp {
    fn of(path: &Path) -> io::Result<Self> {
        let metadata = std::fs::metadata(path)?;
        Ok(Self {
            len: metadata.len(),
            modified: metadata.modified().ok(),
            #[cfg(unix)]
            inode: {
                use std::os::unix::fs::MetadataExt;
                (metadata.dev(), metadata.ino())
            },
        })
    }
}

/// The SHA-256 of the backend executable, hashed once per file stamp: a
/// process serves many requests and the binary is large.
#[derive(Default)]
pub(crate) struct ExecutableIdentityCache(
    std::sync::Mutex<Option<(PathBuf, ExecutableStamp, String)>>,
);

impl ExecutableIdentityCache {
    fn admit(&self, path: &Path) -> io::Result<(String, ExecutableStamp)> {
        let stamp = ExecutableStamp::of(path)?;
        let mut cached = self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some((cached_path, cached_stamp, digest)) = cached.as_ref()
            && cached_path == path
            && *cached_stamp == stamp
        {
            return Ok((digest.clone(), stamp));
        }
        let digest = sha256_file_hex(path)?;
        // A rebuild during hashing leaves no trustworthy identity.
        if ExecutableStamp::of(path)? != stamp {
            return Err(io::Error::other(
                "backend executable changed while its identity was hashed",
            ));
        }
        *cached = Some((path.to_path_buf(), stamp, digest.clone()));
        Ok((digest, stamp))
    }
}

/// A content-addressed archive generation: the archive assembled from one
/// ordered list of constituent inputs. Its sidecars carry the content key and
/// the program-independent constituent manifest instead of a program's.
pub(crate) struct ContentArchive {
    pub(crate) path: PathBuf,
    pub(crate) key: String,
    pub(crate) manifest: String,
}

struct DigestWriter<'a>(&'a mut Sha256);

impl Write for DigestWriter<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.update(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Where constituent objects and refused emissions go. A private archive root
/// inside the run's workspace ends with its build, so neither may stay there.
/// The CLI names that root by its resolved path, so the comparison resolves too.
fn outliving_roots(
    cache_root: &Path,
    workspace: Option<OsString>,
    cache: Option<OsString>,
) -> io::Result<(PathBuf, PathBuf)> {
    let shared = || Ok((cache_root.to_path_buf(), cache_root.to_path_buf()));
    let Some(workspace) = workspace.filter(|root| !root.is_empty()) else {
        return shared();
    };
    let workspace = resolved_archive_path(Path::new(&workspace))?;
    if !resolved_archive_path(cache_root)?.starts_with(&workspace) {
        return shared();
    }
    let objects = cache.filter(|root| !root.is_empty()).map(PathBuf::from);
    Ok((
        objects.unwrap_or_else(|| cache_root.to_path_buf()),
        workspace,
    ))
}

impl NativeObjectCache {
    pub(crate) fn for_archive(
        environment: &std::sync::Arc<BackendEnvironment>,
        resources: &crate::backend_process::BackendResources,
        archive: &Path,
        cache_key: Option<&str>,
        manifest: Option<&str>,
        target: Option<&str>,
    ) -> io::Result<Option<Self>> {
        let Some(manifest) = manifest else {
            // Standalone backend invocations without the CLI's admitted build
            // authority still compile through the same path, without reuse.
            return Ok(None);
        };
        let _admitted_callables = molt_backend::RuntimeCallableSymbols::capture(environment);
        let mut authority: serde_json::Value = serde_json::from_str(manifest)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        let fields = authority
            .as_object_mut()
            .ok_or_else(|| invalid("stdlib compiler manifest must be an object"))?;
        if fields.get("schema").and_then(|v| v.as_str()) != Some("stdlib-manifest-v2-archive")
            || fields.get("artifact_kind").and_then(|v| v.as_str()) != Some("archive")
            || fields.get("cache_key").and_then(|v| v.as_str()) != cache_key
            || cache_key.is_none()
            || fields.get("target_triple") != Some(&serde_json::json!(target))
        {
            return Err(invalid(
                "stdlib constituent authority disagrees with archive request",
            ));
        }
        if fields
            .get("compiler_fingerprint")
            .and_then(|v| v.as_str())
            .is_none_or(str::is_empty)
        {
            return Err(invalid(
                "stdlib constituent authority is missing compiler_fingerprint",
            ));
        }
        if environment.compilation_diagnostics_requested() {
            eprintln!(
                "MOLT_BACKEND: stdlib object reuse disabled for requested compilation diagnostics"
            );
            return Ok(None);
        }
        // The request manifest still owns its provenance and full program
        // scope at link admission. Constituent inputs bind the complete job
        // and the verified code executing it. The job already carries its
        // codegen settings and the digest of the admitted runtime entries.
        // Unknown manifest fields remain part of the contract.
        fields.remove("cache_key");
        let executable = std::env::current_exe()?;
        let product = match resources.product.loaded() {
            Ok(product) => product,
            Err(revoked) => {
                eprintln!("MOLT_BACKEND: native object reuse disabled: {revoked}");
                return Ok(None);
            }
        };
        let stamp = if let Some(product) = &product {
            if !product.matches_executable(&executable) {
                eprintln!(
                    "MOLT_BACKEND: native object reuse disabled: the executable is not the loaded image"
                );
                return Ok(None);
            }
            fields.remove("compiler_fingerprint");
            fields.insert(
                "executing_backend_product".into(),
                serde_json::json!(bytes_to_lower_hex(product.identity())),
            );
            let stamp = ExecutableStamp::of(&executable)?;
            if !product.matches_executable(&executable) {
                eprintln!(
                    "MOLT_BACKEND: native object reuse disabled: the executable changed while its stamp was taken"
                );
                return Ok(None);
            }
            stamp
        } else {
            if let Some(reason) = resources.product.observation_refusal() {
                eprintln!("MOLT_BACKEND: native objects keyed by the executable digest: {reason}");
            }
            let (digest, stamp) = resources.executable_identity.admit(&executable)?;
            fields.insert("executing_backend_sha256".into(), serde_json::json!(digest));
            stamp
        };
        fields.insert(
            "effective_codegen".into(),
            serde_json::to_value(molt_backend::SimpleBackend::object_codegen_identity(
                std::sync::Arc::clone(environment),
                target,
            ))?,
        );
        // Every object key binds this identity, so two builds that print
        // different lines here share no object; the line makes such a miss
        // explainable instead of silent.
        let basis = match (
            fields.get("executing_backend_product"),
            fields.get("executing_backend_sha256"),
        ) {
            (Some(product), _) => format!("backend product {}", product.as_str().unwrap_or("?")),
            (None, Some(digest)) => format!("executable digest {}", digest.as_str().unwrap_or("?")),
            (None, None) => "no executable identity".to_owned(),
        };
        eprintln!("MOLT_BACKEND: native objects keyed by {basis}");
        let cache_root = stdlib_archive_cache_root(archive)?;
        let (object_root, refused_root) = outliving_roots(
            &cache_root,
            environment.var_os(BackendEnv::MOLT_RUN_WORKSPACE),
            environment.var_os(BackendEnv::MOLT_CACHE),
        )?;
        Ok(Some(Self {
            object_root,
            cache_root,
            refused_root,
            authority: ObjectAuthority::from_manifest(&authority)?,
            executable,
            stamp,
            product,
        }))
    }

    pub(crate) fn worker_observation(&self) -> Option<[u8; 32]> {
        self.product
            .as_ref()
            .and_then(|product| product.worker_observation())
    }

    /// Whether the backend executable is still the one the key binds. A
    /// build whose binary was replaced keeps its outputs but caches none.
    pub(crate) fn executable_unchanged(&self) -> io::Result<bool> {
        let unchanged = ExecutableStamp::of(&self.executable)? == self.stamp
            && self.product.as_ref().is_none_or(|product| {
                product.matches_executable(&self.executable) && product.still_current()
            });
        if !unchanged {
            eprintln!(
                "MOLT_BACKEND: backend executable {} changed during this build; its stdlib outputs are not cached",
                self.executable.display()
            );
        }
        Ok(unchanged)
    }

    /// The content identity of the archive assembled from constituents with
    /// these input keys, in member order. Each input key binds its complete
    /// job, the program-independent manifest, the executing backend bytes and
    /// the effective ISA, and the archive is a pure function of the ordered
    /// constituent outputs. So two programs with the same stdlib partition
    /// share one archive, as Go's build cache serves an unchanged package
    /// archive by its action ID.
    pub(crate) fn archive_key(inputs: &[[u8; 32]]) -> [u8; 32] {
        let mut digest = Sha256::new();
        digest.update(b"native-stdlib-archive-input-v1\0");
        digest.update((inputs.len() as u64).to_le_bytes());
        for input in inputs {
            digest.update(input);
        }
        digest.finalize().into()
    }

    pub(crate) fn content_archive(&self, key: &[u8; 32]) -> io::Result<ContentArchive> {
        let key = bytes_to_lower_hex(key);
        Ok(ContentArchive {
            path: native_stdlib_archive_entry_path(&self.cache_root, &key),
            key,
            manifest: self.authority.manifest.clone(),
        })
    }

    pub(crate) fn input_key(&self, job: &NativeBatchObjectJob) -> io::Result<[u8; 32]> {
        let mut digest = Sha256::new();
        digest.update(b"native-stdlib-object-input-v1\0");
        // Named MessagePack is bit-preserving, ordered and includes all job
        // fields automatically. No path substitutes for semantic job content.
        self.authority.hash_input(&mut digest, job)?;
        // Bind the existing FunctionIR contract's explicit version as well as
        // its entire ordered payload, never a hand-maintained field subset.
        let table = molt_ir::FunctionTable::of(job.ir.declarations());
        for function in job.ir.declarations() {
            let contract = molt_ir::ir::FunctionIrContractDigest::of(function, &table)
                .map_err(io::Error::other)?;
            digest.update(contract.as_bytes());
        }
        Ok(digest.finalize().into())
    }

    /// The preterminal application action can outlive a change to the stdlib
    /// archive. Its record names existing objects and never owns object bytes.
    pub(crate) fn application_plan_key(&self, input: &impl Serialize) -> io::Result<String> {
        self.application_action_key(APPLICATION_PLAN_DOMAIN, input)
            .map(|key| bytes_to_lower_hex(&key))
    }

    #[cfg(molt_backend_daemon)]
    pub(crate) fn terminal_application_batch_key(
        &self,
        input: &impl Serialize,
    ) -> io::Result<[u8; 32]> {
        self.application_action_key(b"native-application-terminal-batch-v1\0", input)
    }

    fn application_action_key(
        &self,
        domain: &[u8],
        input: &impl Serialize,
    ) -> io::Result<[u8; 32]> {
        let mut digest = Sha256::new();
        digest.update(domain);
        self.authority.hash_input(&mut digest, input)?;
        Ok(digest.finalize().into())
    }

    pub(crate) fn application_plan_store(
        &self,
        environment: &BackendEnvironment,
        product: &molt_ir::backend_product::BackendProductContext,
    ) -> molt_backend::tir::cache::CompilationCache {
        molt_backend::tir::cache::CompilationCache::open_backend_namespace_under(
            environment,
            product,
            self.cache_root.clone(),
        )
    }

    fn path(&self, key: &[u8; 32]) -> PathBuf {
        let hex = bytes_to_lower_hex(key);
        self.object_root
            .join(NATIVE_STDLIB_OBJECT_DIRECTORY)
            .join(hex)
            .join("object.entry")
    }

    /// Where publication keeps an emission it refused because the entry for
    /// the same input holds different bytes. Outside every entry directory, so
    /// keeping it is not a use of the entry; eviction owns no name here.
    fn refused_object_path(&self, key: &[u8; 32], digest: &[u8; 32]) -> PathBuf {
        self.refused_root
            .join("native-stdlib-refused")
            .join(format!(
                "{}-{}.o",
                bytes_to_lower_hex(key),
                bytes_to_lower_hex(digest)
            ))
    }

    /// Admit an immutable generation as a mapping of its object bytes.
    ///
    /// Publication replaces files atomically and never edits a generation in
    /// place, and the lock excludes a competing publisher while the bytes are
    /// verified. The mapping then owns that generation's bytes until archive
    /// assembly drops it, even if retention unlinks the entry meanwhile. No
    /// private copy is written: a warm entry costs a mapping and a digest.
    pub(crate) fn admit(
        &self,
        key: &[u8; 32],
    ) -> io::Result<Option<(MappedObject, NativeWorkerOrigin)>> {
        let path = self.path(key);
        with_shared_stdlib_cache_publish_lock(&path, || {
            let file = match File::open(&path) {
                Ok(file) => file,
                Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
                Err(error) => return Err(error),
            };
            let bytes = unsafe { memmap2::MmapOptions::new().map(&file) }?;
            // Older envelopes have no emission origin. They are unadmitted
            // generations, never adapted or relabeled as a current emission.
            if !bytes.starts_with(MAGIC) {
                return Ok(None);
            }
            let (offset, origin) = admitted_object(&bytes, key)?;
            refresh_cache_entry_recency(path.parent().expect("entry owner"));
            Ok(Some((MappedObject::within(bytes, offset)?, origin)))
        })
    }

    fn publish(
        &self,
        key: &[u8; 32],
        object: &[u8],
        origin: &NativeWorkerOrigin,
    ) -> io::Result<NativeWorkerOrigin> {
        if !self.executable_unchanged()? {
            return Ok(origin.clone());
        }
        validate_native_object_bytes(object)?;
        let output_digest: [u8; 32] = Sha256::digest(object).into();
        validate_origin_output(origin, &output_digest, object.len())?;
        let encoded = serde_json::to_vec(origin).map_err(io::Error::other)?;
        if encoded.len() > MAX_ORIGIN_BYTES {
            return Err(invalid(
                "native stdlib constituent origin exceeds its bound",
            ));
        }
        let path = self.path(key);
        with_shared_stdlib_cache_publish_lock(&path, || {
            match File::open(&path) {
                Ok(existing) => {
                    let bytes = unsafe { memmap2::MmapOptions::new().map(&existing) }?;
                    if bytes.starts_with(MAGIC) {
                        let (offset, winner) = admitted_object(&bytes, key)?;
                        if &bytes[offset..] != object {
                            let previous = &bytes[offset..];
                            let first_difference = previous
                                .iter()
                                .zip(object.iter())
                                .position(|(left, right)| left != right)
                                .unwrap_or(previous.len().min(object.len()));
                            let end = (first_difference + 16).min(previous.len().min(object.len()));
                            // Keep the refused emission so the two objects can
                            // be diffed (HF-852: the worker's temporary output
                            // is gone by now). It lives outside the entry's
                            // directory, whose mtime is the entry's last use.
                            let refused = self.refused_object_path(key, &output_digest);
                            let kept = refused
                                .parent()
                                .map_or(Ok(()), std::fs::create_dir_all)
                                .and_then(|()| {
                                    molt_artifact_publish::write_atomically(&refused, |writer| {
                                        writer.write_all(object)
                                    })
                                });
                            return Err(invalid(&format!(
                                "identical native object inputs produced different output bytes: \
                                 input={} entry={} first_difference={} previous_size={} \
                                 emitted_size={} previous_bytes={} emitted_bytes={} \
                                 emitter_input_sha256={} refused_object={}",
                                bytes_to_lower_hex(key),
                                path.display(),
                                first_difference,
                                previous.len(),
                                object.len(),
                                bytes_to_lower_hex(&previous[first_difference..end]),
                                bytes_to_lower_hex(&object[first_difference..end]),
                                origin.input.sha256,
                                match kept {
                                    Ok(_) => refused.display().to_string(),
                                    Err(error) => format!("not kept ({error})"),
                                },
                            )));
                        }
                        // The first generation owns its original emitter even
                        // when another worker independently emits equal bytes.
                        return Ok(winner);
                    }
                    // Unsupported old envelopes are replaced only under this
                    // publication lock, after the complete new origin is bound.
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
            molt_artifact_publish::write_atomically(&path, |writer| {
                writer.write_all(MAGIC)?;
                writer.write_all(key)?;
                writer.write_all(&output_digest)?;
                writer.write_all(&(object.len() as u64).to_le_bytes())?;
                writer.write_all(&(encoded.len() as u64).to_le_bytes())?;
                writer.write_all(&encoded)?;
                writer.write_all(object)
            })?;
            Ok(origin.clone())
        })
    }
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn admitted_object(bytes: &[u8], key: &[u8; 32]) -> io::Result<(usize, NativeWorkerOrigin)> {
    if bytes.len() < HEADER_SIZE || &bytes[..8] != MAGIC || &bytes[8..40] != key {
        return Err(invalid(
            "native stdlib constituent has an invalid schema or input identity",
        ));
    }
    let length = u64::from_le_bytes(bytes[72..80].try_into().unwrap());
    let origin_length = u64::from_le_bytes(bytes[80..88].try_into().unwrap());
    if origin_length == 0 || origin_length > MAX_ORIGIN_BYTES as u64 {
        return Err(invalid(
            "native stdlib constituent origin extent is invalid",
        ));
    }
    let offset = HEADER_SIZE + origin_length as usize;
    let encoded = bytes
        .get(HEADER_SIZE..offset)
        .ok_or_else(|| invalid("native stdlib constituent origin extent exceeds its entry"))?;
    let origin: NativeWorkerOrigin = serde_json::from_slice(encoded).map_err(|error| {
        invalid(&format!(
            "invalid native stdlib constituent origin: {error}"
        ))
    })?;
    let object = &bytes[offset..];
    let digest: [u8; 32] = Sha256::digest(object).into();
    if length != object.len() as u64 || digest[..] != bytes[40..72] {
        return Err(invalid(
            "native stdlib constituent output digest/extent mismatch",
        ));
    }
    validate_native_object_bytes(object)?;
    validate_origin_output(&origin, &digest, object.len())?;
    Ok((offset, origin))
}

fn validate_origin_output(
    origin: &NativeWorkerOrigin,
    digest: &[u8; 32],
    size: usize,
) -> io::Result<()> {
    origin.validate()?;
    if origin.output.size != size as u64 || origin.output.sha256 != bytes_to_lower_hex(digest) {
        return Err(invalid(
            "native stdlib constituent origin names different output bytes",
        ));
    }
    Ok(())
}

#[cfg(test)]
#[path = "objects_tests.rs"]
mod tests;
