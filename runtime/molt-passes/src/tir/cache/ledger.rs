//! The managed root's namespace ledger: the one owner of backend-tir capacity.
//!
//! A managed namespace is keyed on the loaded backend image, so every new
//! compiler opens a new namespace and no later compiler reads the old one.
//! Nothing outside the writer may end them: the ledger at the managed root
//! records each namespace's last use and the bytes and entries its writers
//! reserved. One root budget covers every namespace. A writer reserves a
//! grant before it stages an artifact. Under the ledger lock that reservation
//! first ends namespaces idle past [`IDLE`], then the least recently used
//! until the grant fits. A namespace a live consumer holds (its trim lock is
//! held shared) is never a victim. When only held namespaces remain, the
//! reservation fails with a diagnostic and the writer keeps the artifact in
//! memory. Eviction marks the row, renames the namespace aside and removes
//! it, so an interrupted eviction finishes at the next reservation. Renewal
//! inside [`RENEWAL`] reads the ledger without an exclusive lock or write.
//! This is `molt.cli.generation_store`'s ledger, enforced at the writer.

use super::{
    CacheStaging, MemberAccess, is_canonical_cache_hash, namespace_name, open_regular_member,
    publish_managed_namespace, require_direct_directory, require_managed_tag,
};
use std::collections::BTreeMap;
use std::io::{self, Read, Write};
use std::path::Path;
use std::time::Duration;

const LEDGER_FILE: &str = "ledger.json";
const LEDGER_LOCK_FILE: &str = ".ledger.lock";
const LEDGER_SCHEMA: &str = "molt-backend-tir-ledger-v1";
const EVICTED_PREFIX: &str = ".evicted-";
/// A namespace nobody used for a day belongs to a retired compiler: the
/// backend generation store ends an idle compiler executable after the same
/// window.
pub(super) const IDLE: Duration = Duration::from_secs(24 * 60 * 60);
/// A renewal inside this window writes nothing.
pub(super) const RENEWAL: Duration = Duration::from_secs(60 * 60);
/// One reservation's size: a cold standard-library build reserves about
/// fifteen grants, so the ledger lock is taken rarely.
pub(super) const GRANT: Quota = Quota {
    bytes: 64 * 1024 * 1024,
    entries: 4096,
};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct Quota {
    pub(super) bytes: u64,
    pub(super) entries: u64,
}

impl Quota {
    fn fits_within(self, limit: Quota) -> bool {
        self.bytes <= limit.bytes && self.entries <= limit.entries
    }

    pub(super) fn minus(self, other: Quota) -> Quota {
        Quota {
            bytes: self.bytes.saturating_sub(other.bytes),
            entries: self.entries.saturating_sub(other.entries),
        }
    }

    pub(super) fn plus(self, other: Quota) -> Quota {
        Quota {
            bytes: self.bytes.saturating_add(other.bytes),
            entries: self.entries.saturating_add(other.entries),
        }
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Ledger {
    schema: String,
    rows: BTreeMap<String, Row>,
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Default)]
struct Row {
    /// Seconds since the Unix epoch.
    last_used: u64,
    bytes: u64,
    entries: u64,
    #[serde(default)]
    evicting: bool,
}

impl Row {
    fn quota(&self) -> Quota {
        Quota {
            bytes: self.bytes,
            entries: self.entries,
        }
    }
}

/// What one ledger transaction ended.
#[derive(Debug, Default, Eq, PartialEq)]
pub(super) struct Evicted {
    pub(super) namespaces: u64,
    pub(super) quota: Quota,
}

/// Record the namespace before exposing it. A failed or interrupted publication
/// leaves at most an empty row, retried on use and eligible for eviction.
pub(super) fn insert(
    root: &Path,
    directory: &Path,
    max_entries: usize,
    staging: &mut CacheStaging,
    now: u64,
) -> io::Result<()> {
    let name = namespace_name(directory);
    locked(root, |ledger, evicted| {
        if !ledger.rows.contains_key(name) {
            end_idle(root, ledger, name, now, evicted)?;
            // Bound even consumers that never publish an artifact.
            if ledger.rows.len() >= max_entries {
                for victim in victims(ledger, name) {
                    if end(root, ledger, &victim, evicted)? && ledger.rows.len() < max_entries {
                        break;
                    }
                }
                if ledger.rows.len() >= max_entries {
                    return Err(io::Error::other(
                        "backend-tir cache is full: live builds hold all namespace slots",
                    ));
                }
            }
            ledger.rows.insert(
                name.to_owned(),
                Row {
                    last_used: now,
                    ..Row::default()
                },
            );
            write(root, ledger)?;
        }
        publish_managed_namespace(staging, root, directory)
    })
    .map(|_| ())
}

fn active(ledger: &Ledger, name: &str) -> io::Result<()> {
    if ledger.rows.get(name).is_some_and(|row| !row.evicting) {
        Ok(())
    } else {
        Err(io::Error::other(
            "backend-tir namespace has no active ledger entry",
        ))
    }
}

/// Pair the namespace name with its open lock across a concurrent eviction.
pub(super) fn bind(root: &Path) -> io::Result<std::fs::File> {
    let (lock, _) = open_regular_member(&root.join(LEDGER_LOCK_FILE), MemberAccess::Read)?;
    lock.lock_shared()?;
    Ok(lock)
}

/// A hit inside the renewal window needs no exclusive lock or write.
pub(super) fn renew(root: &Path, name: &str, now: u64) -> io::Result<()> {
    if let Some(ledger) = read(root)? {
        active(&ledger, name)?;
        if now.saturating_sub(ledger.rows[name].last_used) < RENEWAL.as_secs() {
            return Ok(());
        }
    }
    locked(root, |ledger, _| {
        active(ledger, name)?;
        ledger.rows.get_mut(name).unwrap().last_used = now;
        Ok(())
    })
    .map(|_| ())
}

fn victims(ledger: &Ledger, keep: &str) -> Vec<String> {
    let mut names: Vec<_> = ledger
        .rows
        .keys()
        .filter(|name| name.as_str() != keep)
        .cloned()
        .collect();
    names.sort_by_key(|name| ledger.rows[name].last_used);
    names
}

/// Evict only to fit this artifact. Batch future reservations from remaining room.
pub(super) fn reserve(
    root: &Path,
    name: &str,
    need: Quota,
    budget: Quota,
    now: u64,
) -> Result<(Quota, Evicted), String> {
    let refusal = |error: io::Error| {
        format!(
            "backend-tir ledger {} is unavailable: {error}",
            root.display()
        )
    };
    let mut grant = Quota::default();
    let evicted = locked(root, |ledger, evicted| {
        active(ledger, name)?;
        ledger.rows.get_mut(name).unwrap().last_used = now;
        let mut total = ledger.rows.values().fold(Quota::default(), |n, row| n.plus(row.quota()));
        if !need.fits_within(budget.minus(total)) || !total.fits_within(budget) {
            for victim in victims(ledger, name) {
                let quota = ledger.rows[&victim].quota();
                if end(root, ledger, &victim, evicted)? {
                    total = total.minus(quota);
                    if total.fits_within(budget) && need.fits_within(budget.minus(total)) { break; }
                }
            }
        }
        let free = budget.minus(total);
        if !total.fits_within(budget) || !need.fits_within(free) {
            return Err(io::Error::other(format!(
                "backend-tir cache {} is full: {} bytes and {} entries reserved of a {}-byte, {}-entry budget, {} bytes and {} entries needed for {name}; no unheld victim remains",
                root.display(), total.bytes, total.entries, budget.bytes, budget.entries, need.bytes, need.entries
            )));
        }
        grant = Quota {
            bytes: if need.bytes == 0 { 0 } else { GRANT.bytes.max(need.bytes).min(free.bytes) },
            entries: if need.entries == 0 { 0 } else { GRANT.entries.min(free.entries) },
        };
        let row = ledger.rows.get_mut(name).unwrap();
        row.bytes += grant.bytes;
        row.entries += grant.entries;
        Ok(())
    }).map_err(refusal)?;
    Ok((grant, evicted))
}

/// Return the unused part of a consumer's reservations when it closes.
pub(super) fn settle(root: &Path, name: &str, unused: Quota) -> io::Result<()> {
    if unused == Quota::default() {
        return Ok(());
    }
    locked(root, |ledger, _| {
        if let Some(row) = ledger.rows.get_mut(name) {
            row.bytes = row.bytes.saturating_sub(unused.bytes);
            row.entries = row.entries.saturating_sub(unused.entries);
        }
        Ok(())
    })
    .map(|_| ())
}

fn read(root: &Path) -> io::Result<Option<Ledger>> {
    match open_regular_member(&root.join(LEDGER_FILE), MemberAccess::Read) {
        Ok((mut file, _)) => {
            let mut bytes = Vec::new();
            file.read_to_end(&mut bytes)?;
            let ledger: Ledger = serde_json::from_slice(&bytes).map_err(io::Error::other)?;
            if ledger.schema != LEDGER_SCHEMA {
                return Err(io::Error::other(format!(
                    "unknown backend-tir ledger schema {:?}",
                    ledger.schema
                )));
            }
            if !ledger.rows.keys().all(|key| is_canonical_cache_hash(key)) {
                return Err(io::Error::other("invalid backend-tir ledger namespace"));
            }
            Ok(Some(ledger))
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// Run `update` on the ledger under the root lock and publish the result.
fn locked(
    root: &Path,
    update: impl FnOnce(&mut Ledger, &mut Evicted) -> io::Result<()>,
) -> io::Result<Evicted> {
    require_direct_directory(root)?;
    let (lock, _) = open_regular_member(&root.join(LEDGER_LOCK_FILE), MemberAccess::Create)?;
    lock.lock()?;
    let mut evicted = Evicted::default();
    let mut ledger = match read(root)? {
        Some(ledger) => ledger,
        None => {
            let mut ledger = Ledger {
                schema: LEDGER_SCHEMA.to_string(),
                rows: BTreeMap::new(),
            };
            adopt_unledgered(root, &mut ledger)?;
            write(root, &ledger)?;
            ledger
        }
    };
    // An eviction interrupted after its mark finishes before anything else.
    let interrupted: Vec<String> = ledger
        .rows
        .iter()
        .filter(|(_, row)| row.evicting)
        .map(|(name, _)| name.clone())
        .collect();
    for name in interrupted {
        if !end(root, &mut ledger, &name, &mut evicted)? {
            return Err(io::Error::other(
                "backend-tir cache is full: live build holds a retiring namespace",
            ));
        }
    }
    update(&mut ledger, &mut evicted)?;
    write(root, &ledger)?;
    Ok(evicted)
}

/// The ledger's birth: every namespace already present predates it and
/// belongs to an earlier namespace version, so no current compiler reads it.
/// End each one nobody holds. This is the one directory read, at birth only.
fn adopt_unledgered(root: &Path, ledger: &mut Ledger) -> io::Result<()> {
    for entry in std::fs::read_dir(root)? {
        let entry = entry?;
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        if !is_canonical_cache_hash(&name)
            || !entry.file_type()?.is_dir()
            || require_direct_directory(&entry.path()).is_err()
            || require_managed_tag(&entry.path()).is_err()
        {
            continue;
        }
        // Persist the complete migration before the first rename. An older
        // compiler may still hold unknown bytes, so admit no grant over it.
        ledger.rows.insert(
            name,
            Row {
                evicting: true,
                ..Row::default()
            },
        );
    }
    Ok(())
}

fn end_idle(
    root: &Path,
    ledger: &mut Ledger,
    keep: &str,
    now: u64,
    evicted: &mut Evicted,
) -> io::Result<()> {
    let idle: Vec<String> = ledger
        .rows
        .iter()
        .filter(|(name, row)| {
            name.as_str() != keep && now.saturating_sub(row.last_used) > IDLE.as_secs()
        })
        .map(|(name, _)| name.clone())
        .collect();
    for name in idle {
        end(root, ledger, &name, evicted)?;
    }
    Ok(())
}

/// End one namespace unless a live consumer holds it. Returns whether the
/// namespace ended.
fn end(root: &Path, ledger: &mut Ledger, name: &str, evicted: &mut Evicted) -> io::Result<bool> {
    let directory = root.join(name);
    let aside = root.join(format!("{EVICTED_PREFIX}{name}"));
    let pending = ledger.rows[name].evicting;
    if directory.try_exists()? {
        require_direct_directory(&directory)?;
        let (lock, _) = open_regular_member(
            &directory.join(super::CACHE_TRIM_LOCK_FILE),
            MemberAccess::Update,
        )?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(std::fs::TryLockError::WouldBlock) => return Ok(false),
            Err(std::fs::TryLockError::Error(error)) => return Err(error),
        }
        require_managed_tag(&directory)?;
        if aside.try_exists()? {
            return Err(io::Error::other(
                "backend-tir eviction destination occupied",
            ));
        }
        if !pending {
            ledger.rows.get_mut(name).unwrap().evicting = true;
            write(root, ledger)?;
        }
        std::fs::rename(&directory, &aside)?;
        drop(lock);
        std::fs::remove_dir_all(&aside)?;
    } else if pending && aside.try_exists()? {
        require_direct_directory(&aside)?;
        std::fs::remove_dir_all(&aside)?;
    }
    if let Some(row) = ledger.rows.remove(name) {
        evicted.namespaces += 1;
        evicted.quota = evicted.quota.plus(row.quota());
    }
    Ok(true)
}

fn write(root: &Path, ledger: &Ledger) -> io::Result<()> {
    // The root lock owns one stage, including after interruption.
    let temp = root.join(".ledger.json.tmp");
    match std::fs::remove_file(&temp) {
        Ok(()) => (),
        Err(error) if error.kind() == io::ErrorKind::NotFound => (),
        Err(error) => return Err(error),
    }
    let mut file = std::fs::File::create_new(&temp)?;
    file.write_all(&serde_json::to_vec(ledger).map_err(io::Error::other)?)?;
    drop(file);
    std::fs::rename(&temp, root.join(LEDGER_FILE))
}
