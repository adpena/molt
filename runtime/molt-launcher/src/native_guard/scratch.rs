//! The `molt.guard-scratch.v2` lease shared with the existing recovery reader.

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use molt_artifact_publish::{
    move_regular_file_exclusive, open_regular_artifact, publish_directory_exclusive,
    write_bytes_atomically,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::custody::{exclusive_lock, hex_bytes, lock_existing, random_token};
use super::durable_directory::{DirectoryIdentity, directory_identity};
use crate::selection_generated::GIB_BYTES;

const SCHEMA: &str = "molt.guard-scratch.v2";
const SCRATCH_ENV: &str = "MOLT_GUARD_SCRATCH_ROOT";
const TARGET_RECEIPT: &str = ".molt-scratch-target.json";
const MAX_RECORD_BYTES: usize = 65536;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum ScratchState {
    Leased,
    Indeterminate,
    Retiring,
    Retained,
    Reclaiming,
    Reclaimed,
    Blocked,
}

#[derive(Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Owner {
    schema: String,
    token: String,
    generation: PathBuf,
    guard_marker: PathBuf,
    target: PathBuf,
    target_identity: DirectoryIdentity,
    target_receipt: String,
    state: ScratchState,
    #[serde(skip_serializing_if = "Option::is_none")]
    terminal_digest: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    closure: Option<Closure>,
    #[serde(skip_serializing_if = "Option::is_none")]
    removal_attempts: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    removal_errors: Option<Vec<String>>,
}

#[derive(Debug, PartialEq, Eq, Deserialize, Serialize)]
struct Allocation {
    schema: String,
    nonce: String,
}

#[derive(Debug, PartialEq, Eq, Deserialize, Serialize)]
pub(super) struct Closure {
    pub(super) closed: bool,
    pub(super) authority: String,
    pub(super) reason: String,
}

#[derive(Serialize)]
struct Terminal<'a> {
    schema: &'static str,
    token: &'a str,
    generation: &'a Path,
    target_identity: &'a DirectoryIdentity,
    target: &'a Path,
    source_target: &'a Path,
    closed: bool,
    success: bool,
    closure: &'a Closure,
    finished_ns: u64,
    retained_bytes: u64,
}

#[derive(Serialize)]
struct Index<'a> {
    schema: &'static str,
    terminal_digest: &'a str,
}

#[derive(Deserialize)]
struct IndexedTerminal {
    schema: String,
    terminal_digest: String,
}

#[derive(Deserialize)]
struct TerminalEvidence {
    schema: String,
    token: String,
    generation: PathBuf,
    target: PathBuf,
    target_identity: DirectoryIdentity,
    source_target: PathBuf,
    closed: bool,
    success: bool,
    finished_ns: u64,
    retained_bytes: u64,
}

#[derive(Clone, Debug, Serialize)]
pub(super) struct ScratchOutcome {
    state: ScratchState,
    receipt: Option<PathBuf>,
    error: Option<String>,
}

impl ScratchOutcome {
    pub(super) fn resolved(&self) -> bool {
        matches!(self.state, ScratchState::Retained | ScratchState::Reclaimed)
    }
}

struct RetainedGeneration {
    generation: PathBuf,
    digest: String,
    finished_ns: u64,
    retained_bytes: u64,
    already_reclaimed: bool,
    success: bool,
}

pub(super) struct ScratchLease {
    owner: Owner,
    lock: Option<File>,
}

impl ScratchLease {
    /// root is the canonical selection after live scratch-capacity admission.
    pub(super) fn acquire(root: &Path, marker: &Path, token: &str) -> io::Result<Self> {
        if !root.is_absolute()
            || root.file_name() != Some(OsStr::new("v2"))
            || token.len() != 32
            || !token
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid guard scratch coordinate",
            ));
        }
        fs::create_dir_all(root)?;
        if fs::canonicalize(root)? != root {
            return Err(io::Error::other(
                "guard scratch root changed before allocation",
            ));
        }
        let generation = root.join(token);
        fs::DirBuilder::new().mode(0o700).create(&generation)?;
        let lock = exclusive_lock(&generation.join("lock"))?;
        let name = random_token()?;
        let target = root.join(format!("pt-{}", &name[..8]));
        fs::DirBuilder::new().mode(0o700).create(&target)?;
        let nonce = random_token()?;
        write_exclusive(
            &target.join(TARGET_RECEIPT),
            &Allocation {
                schema: SCHEMA.into(),
                nonce: nonce.clone(),
            },
        )?;
        let owner = Owner {
            schema: SCHEMA.into(),
            token: token.into(),
            generation,
            guard_marker: marker.into(),
            target_identity: directory_identity(&target)?,
            target,
            target_receipt: nonce,
            state: ScratchState::Leased,
            terminal_digest: None,
            error: None,
            closure: None,
            removal_attempts: None,
            removal_errors: None,
        };
        write_exclusive(&owner.generation.join("owner.json"), &owner)?;
        Ok(Self {
            owner,
            lock: Some(lock),
        })
    }

    pub(super) fn child_environment(&self, environment: &mut BTreeMap<OsString, OsString>) {
        let new_target = self.owner.target.as_os_str();
        let scratch = OsStr::new(SCRATCH_ENV);
        let pytest = OsStr::new("PYTEST_DEBUG_TEMPROOT");
        if environment
            .get(scratch)
            .is_some_and(|old| environment.get(pytest) == Some(old))
        {
            environment.insert(pytest.into(), new_target.into());
        }
        environment.insert(scratch.into(), new_target.into());
    }

    fn root(&self) -> &Path {
        self.owner
            .generation
            .parent()
            .expect("validated scratch generation has a parent")
    }

    fn owner_path(&self) -> PathBuf {
        self.owner.generation.join("owner.json")
    }

    fn index(&self) -> PathBuf {
        self.root()
            .join("pending")
            .join(format!("{}.json", self.owner.token))
    }

    fn verify_target(&self) -> io::Result<()> {
        let allocation: Allocation = read_record(&self.owner.target.join(TARGET_RECEIPT))?;
        if allocation.schema != SCHEMA
            || allocation.nonce != self.owner.target_receipt
            || directory_identity(&self.owner.target)? != self.owner.target_identity
        {
            return Err(io::Error::other(
                "guard scratch payload changed after allocation",
            ));
        }
        Ok(())
    }

    fn publish_owner(&self) -> io::Result<()> {
        write_bytes_atomically(&self.owner_path(), &serialized(&self.owner)?)
    }

    pub(super) fn outcome(&self) -> ScratchOutcome {
        ScratchOutcome {
            state: self.owner.state,
            receipt: Some(self.owner_path()),
            error: self.owner.error.clone(),
        }
    }

    pub(super) fn finish(mut self, success: bool, closure: Closure) -> io::Result<ScratchOutcome> {
        let current: Owner = read_record(&self.owner_path())?;
        if current != self.owner {
            return Err(io::Error::other(
                "guard scratch owner changed from its leased generation",
            ));
        }
        self.verify_target()?;
        if !closure.closed {
            self.owner.state = ScratchState::Indeterminate;
            self.owner.closure = Some(closure);
            self.publish_owner()?;
            return Ok(self.outcome());
        }
        let destination = self.owner.generation.join("payload");
        let finished_ns = u64::try_from(
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_err(io::Error::other)?
                .as_nanos(),
        )
        .map_err(io::Error::other)?;
        let terminal = Terminal {
            schema: SCHEMA,
            token: &self.owner.token,
            generation: &self.owner.generation,
            target_identity: &self.owner.target_identity,
            target: &destination,
            source_target: &self.owner.target,
            closed: true,
            success,
            closure: &closure,
            finished_ns,
            retained_bytes: if success {
                0
            } else {
                tree_size(&self.owner.target)?
            },
        };
        // serde_json::Value orders string keys recursively, matching the
        // exact JSON digest read by the existing scratch recovery owner.
        let terminal = serde_json::to_vec(&serde_json::to_value(terminal)?)?;
        let terminal_digest = hex_bytes(&Sha256::digest(&terminal));
        write_bytes_exclusive(&self.owner.generation.join("terminal.json"), &terminal)?;
        let index = self.index();
        let staged = self.owner.generation.join("pending.json");
        let index_ready = (|| -> io::Result<()> {
            write_bytes_atomically(
                &staged,
                &serialized(&Index {
                    schema: SCHEMA,
                    terminal_digest: &terminal_digest,
                })?,
            )?;
            fs::create_dir_all(index.parent().expect("scratch index has a parent"))?;
            move_regular_file_exclusive(&staged, &index)
        })();
        let old_target = std::mem::replace(&mut self.owner.target, destination);
        self.owner.state = ScratchState::Retiring;
        self.owner.terminal_digest = Some(terminal_digest);
        self.publish_owner()?;
        if let Err(error) = publish_directory_exclusive(&old_target, &self.owner.target) {
            self.owner.state = ScratchState::Blocked;
            self.owner.error = Some(error.to_string());
            self.publish_owner()?;
            if index_ready.is_ok() {
                fs::remove_file(index)?;
            }
            return Ok(self.outcome());
        }
        self.owner.state = ScratchState::Retained;
        self.publish_owner()?;
        if !success && index_ready.is_ok() {
            return Ok(self.outcome());
        }
        self.reclaim(index_ready.is_ok())
    }

    fn reclaim(mut self, indexed: bool) -> io::Result<ScratchOutcome> {
        self.verify_target()?;
        self.owner.state = ScratchState::Reclaiming;
        self.publish_owner()?;
        if let Err(error) = fs::remove_dir_all(&self.owner.target) {
            self.owner.state = ScratchState::Retained;
            let error = error.to_string();
            self.owner.error = Some(error.clone());
            self.owner.removal_attempts = Some(self.owner.removal_attempts.unwrap_or(0) + 1);
            self.owner
                .removal_errors
                .get_or_insert_with(Vec::new)
                .push(error);
            self.publish_owner()?;
            return Ok(self.outcome());
        }
        self.owner.state = ScratchState::Reclaimed;
        self.publish_owner()?;
        drop(self.lock.take());
        remove_reclaimed(&self.owner.generation, indexed.then(|| self.index()))?;
        Ok(ScratchOutcome {
            state: ScratchState::Reclaimed,
            receipt: None,
            error: None,
        })
    }
}

fn remove_reclaimed(generation: &Path, index: Option<PathBuf>) -> io::Result<()> {
    let root = generation
        .parent()
        .ok_or_else(|| io::Error::other("scratch generation has no root"))?;
    let token = generation
        .file_name()
        .ok_or_else(|| io::Error::other("scratch generation has no token"))?;
    let removing = root.join("removing");
    fs::create_dir_all(&removing)?;
    let tombstone = removing.join(token);
    match publish_directory_exclusive(generation, &tombstone) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound && !generation.exists() => {
            return Ok(());
        }
        Err(error) => return Err(error),
    }
    fs::remove_dir_all(tombstone)?;
    if let Some(index) = index {
        fs::remove_file(index)?;
    }
    Ok(())
}

fn read_indexed(generation: &Path, indexed: &str, owner: &Owner) -> io::Result<TerminalEvidence> {
    let token = generation
        .file_name()
        .and_then(OsStr::to_str)
        .unwrap_or_default();
    let terminal: serde_json::Value = read_record(&generation.join("terminal.json"))?;
    let digest = hex_bytes(&Sha256::digest(serde_json::to_vec(&terminal)?));
    let receipt: TerminalEvidence = serde_json::from_value(terminal)?;
    if digest != indexed
        || owner.terminal_digest.as_deref() != Some(indexed)
        || receipt.schema != SCHEMA
        || owner.schema != SCHEMA
        || receipt.token != token
        || owner.token != token
        || receipt.generation != generation
        || owner.generation != generation
        || receipt.target != generation.join("payload")
        || owner.target != receipt.target
        || receipt.source_target.parent() != generation.parent()
        || receipt.target_identity != owner.target_identity
        || !receipt.closed
    {
        return Err(io::Error::other(
            "guard scratch terminal generation is unverified",
        ));
    }
    Ok(receipt)
}

fn observe_indexed(root: &Path, index: &Path) -> io::Result<Option<RetainedGeneration>> {
    let Some(token) = index.file_stem().and_then(OsStr::to_str).filter(|token| {
        token.len() == 32
            && token
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    }) else {
        return Ok(None);
    };
    if index.extension() != Some(OsStr::new("json")) {
        return Ok(None);
    }
    let committed: IndexedTerminal = read_record(index)?;
    if committed.schema != SCHEMA {
        return Ok(None);
    }
    let generation = root.join(token);
    let _lock = lock_existing(&generation.join("lock"))?;
    let owner: Owner = read_record(&generation.join("owner.json"))?;
    if !matches!(
        owner.state,
        ScratchState::Retained | ScratchState::Reclaimed
    ) {
        return Ok(None);
    }
    let receipt = read_indexed(&generation, &committed.terminal_digest, &owner)?;
    Ok(Some(RetainedGeneration {
        generation,
        digest: committed.terminal_digest,
        finished_ns: receipt.finished_ns,
        retained_bytes: receipt.retained_bytes,
        already_reclaimed: owner.state == ScratchState::Reclaimed,
        success: receipt.success,
    }))
}

/// Enforce the existing indexed failure retention in newest-first order.
/// Ambiguous and legacy records remain the existing recovery owner's work.
pub(super) fn reclaim_pending(root: &Path) -> io::Result<Vec<String>> {
    let entries = match fs::read_dir(root.join("pending")) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut eligible = Vec::new();
    let mut diagnostics = Vec::new();
    for entry in entries {
        let path = entry?.path();
        match observe_indexed(root, &path) {
            Ok(Some(entry)) => eligible.push((entry, path)),
            Ok(None) => {}
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::NotFound
                ) => {}
            Err(error) => diagnostics.push(format!("{}: {error}", path.display())),
        }
    }
    eligible.sort_unstable_by(|(left, _), (right, _)| {
        (right.finished_ns, right.retained_bytes, &right.generation).cmp(&(
            left.finished_ns,
            left.retained_bytes,
            &left.generation,
        ))
    });
    let mut count = 0;
    let mut bytes = 0u64;
    for (entry, index) in eligible {
        let result = (|| -> io::Result<()> {
            let lock = lock_existing(&entry.generation.join("lock"))?;
            let owner: Owner = read_record(&entry.generation.join("owner.json"))?;
            let receipt = read_indexed(&entry.generation, &entry.digest, &owner)?;
            let lease = ScratchLease {
                owner,
                lock: Some(lock),
            };
            if entry.already_reclaimed && lease.owner.state == ScratchState::Reclaimed {
                match fs::symlink_metadata(&receipt.target) {
                    Ok(_) => return Err(io::Error::other("reclaimed scratch still has a payload")),
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                    Err(error) => return Err(error),
                }
                match directory_identity(&receipt.source_target) {
                    Ok(identity) if identity == receipt.target_identity => {
                        return Err(io::Error::other("scratch payload move was undone"));
                    }
                    Ok(_) => {}
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                    Err(error) => return Err(error),
                }
                drop(lease);
                return remove_reclaimed(&entry.generation, Some(index));
            }
            if lease.owner.state != ScratchState::Retained {
                return Err(io::Error::other(
                    "indexed scratch changed state before retention",
                ));
            }
            lease.verify_target()?;
            if !entry.success
                && count < 3
                && bytes.saturating_add(entry.retained_bytes) <= 2 * GIB_BYTES
            {
                count += 1;
                bytes += entry.retained_bytes;
            } else if lease.owner.removal_attempts.unwrap_or(0) < 3 {
                let outcome = lease.reclaim(true)?;
                if let Some(error) = outcome.error {
                    return Err(io::Error::other(error));
                }
            } else {
                return Err(io::Error::other(
                    "scratch removal retry limit; explicit cleanup required",
                ));
            }
            Ok(())
        })();
        if let Err(error) = result
            && !matches!(
                error.kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::NotFound
            )
        {
            diagnostics.push(format!("{}: {error}", entry.generation.display()));
        }
    }
    Ok(diagnostics)
}

fn tree_size(root: &Path) -> io::Result<u64> {
    let mut pending = vec![root.to_path_buf()];
    let mut bytes = 0u64;
    while let Some(parent) = pending.pop() {
        for entry in fs::read_dir(parent)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            if kind.is_dir() {
                pending.push(entry.path());
            } else if !kind.is_symlink() && entry.path() != root.join(TARGET_RECEIPT) {
                bytes = bytes.saturating_add(entry.metadata()?.len());
            }
        }
    }
    Ok(bytes)
}

fn read_record<T: serde::de::DeserializeOwned>(path: &Path) -> io::Result<T> {
    let file = open_regular_artifact(path)?;
    let mut bytes = Vec::new();
    file.take((MAX_RECORD_BYTES + 1) as u64)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_RECORD_BYTES {
        return Err(io::Error::other(
            "guard scratch record exceeds its size limit",
        ));
    }
    Ok(serde_json::from_slice(&bytes)?)
}

fn serialized(value: &impl Serialize) -> io::Result<Vec<u8>> {
    Ok(serde_json::to_vec(value)?)
}

fn write_exclusive(path: &Path, value: &impl Serialize) -> io::Result<()> {
    let bytes = serialized(value)?;
    write_bytes_exclusive(path, &bytes)
}

fn write_bytes_exclusive(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if path.file_name() == Some(OsStr::new(TARGET_RECEIPT)) {
        // A lease target remains private until its owner is published.
        return OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)?
            .write_all(bytes);
    }
    let pending = path.with_extension("stage");
    write_bytes_atomically(&pending, bytes)?;
    move_regular_file_exclusive(&pending, path)
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    #[test]
    fn scratch_generation_requires_payload_identity_and_indexes_failed_guest_output() {
        let path =
            std::env::temp_dir().join(format!("molt-native-scratch-{}", random_token().unwrap()));
        let root = fs::canonicalize(path.parent().unwrap())
            .unwrap()
            .join(path.file_name().unwrap());
        let generations = root.join("gs/v2");
        let marker = root.join("active/guard.json");
        let closed = || Closure {
            closed: true,
            authority: "molt-test".into(),
            reason: "group_closed".into(),
        };

        let token = random_token().unwrap();
        let failure = ScratchLease::acquire(&generations, &marker, &token).unwrap();
        let target = failure.owner.target.clone();
        fs::write(target.join("guest.log"), b"retained guest diagnostic").unwrap();
        let failed = failure.finish(false, closed()).unwrap();
        assert_eq!(failed.state, ScratchState::Retained);
        let terminal = generations.join(&token).join("terminal.json");
        let terminal_bytes = fs::read(terminal).unwrap();
        let owner: Owner = read_record(&failed.receipt.unwrap()).unwrap();
        let pending: serde_json::Value =
            read_record(&generations.join("pending").join(format!("{token}.json"))).unwrap();
        assert_eq!(
            owner.terminal_digest,
            Some(hex_bytes(&Sha256::digest(&terminal_bytes)))
        );
        assert_eq!(
            pending["terminal_digest"].as_str(),
            owner.terminal_digest.as_deref()
        );
        assert!(!target.exists());
        assert_eq!(
            fs::read(owner.target.join("guest.log")).unwrap(),
            b"retained guest diagnostic"
        );

        let next = random_token().unwrap();
        let success = ScratchLease::acquire(&generations, &marker, &next).unwrap();
        assert_eq!(
            success.finish(true, closed()).unwrap().state,
            ScratchState::Reclaimed
        );
        assert!(!generations.join(next).exists());

        let replaced =
            ScratchLease::acquire(&generations, &marker, &random_token().unwrap()).unwrap();
        let challenger = replaced.owner.target.clone();
        fs::rename(&challenger, challenger.with_extension("original")).unwrap();
        fs::create_dir(&challenger).unwrap();
        fs::write(challenger.join("keep"), b"unrelated replacement").unwrap();
        assert!(replaced.finish(true, closed()).is_err());
        assert_eq!(
            fs::read(challenger.join("keep")).unwrap(),
            b"unrelated replacement"
        );
        fs::remove_dir_all(root).unwrap();
    }
}
