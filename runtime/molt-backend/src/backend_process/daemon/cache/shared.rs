use molt_ir::deterministic_hash::HashMap;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

use molt_ir::addressed_program::{AddressedProgram, AdmittedWireBody, FunctionDigest};

use super::state::DaemonLru;
use crate::backend_process::origin::DaemonCacheEntry;
use crate::backend_process::protocol::DaemonCacheKey;
use crate::backend_process::shared_stdlib_cache::{
    ApplicationSourceKey, RetainedApplicationSource, RetainedStdlibPartition,
};

/// The daemon's compiled-output cache, shared by concurrent connections.
///
/// The LRU lock is held only to look up or insert bytes, never across a
/// compile. `begin` gives single-flight per key: the first caller compiles,
/// and concurrent callers for the same key wait, then reuse its output.
pub(crate) struct DaemonCache {
    lru: Arc<Mutex<DaemonLru>>,
    max_bytes: Option<usize>,
    in_flight: Mutex<HashMap<Arc<DaemonCacheKey>, Arc<InFlight>>>,
}

/// One charged lease on a current archive plan, released even if a
/// connection leaves preparation without submitting a compile.
pub(crate) struct StdlibPlanLease {
    lru: Arc<Mutex<DaemonLru>>,
    plan: Arc<RetainedStdlibPartition>,
}

impl StdlibPlanLease {
    pub(crate) fn plan(&self) -> &RetainedStdlibPartition {
        &self.plan
    }
}

impl Drop for StdlibPlanLease {
    fn drop(&mut self) {
        lock(&self.lru).release_stdlib(*self.plan.authority());
    }
}

#[derive(Default)]
struct InFlight {
    done: Mutex<bool>,
    finished: Condvar,
    /// Callers blocked on this flight, so tests can order their threads.
    #[cfg(test)]
    waiting: std::sync::atomic::AtomicUsize,
}

/// A caller's place in one key's single flight.
pub(crate) enum Flight<'a> {
    /// This caller compiles; dropping the guard releases the waiters.
    Leader(FlightGuard<'a>),
    /// Another caller compiled this key while this one waited.
    Waited,
}

pub(crate) struct FlightGuard<'a> {
    cache: &'a DaemonCache,
    key: Arc<DaemonCacheKey>,
    flight: Arc<InFlight>,
}

impl Drop for FlightGuard<'_> {
    fn drop(&mut self) {
        lock(&self.cache.in_flight).remove(&self.key);
        *lock(&self.flight.done) = true;
        self.flight.finished.notify_all();
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // A panicking compile must not wedge every later request.
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl DaemonCache {
    pub(crate) fn new(max_bytes: Option<usize>) -> Self {
        Self {
            lru: Arc::new(Mutex::new(DaemonLru::new(max_bytes))),
            max_bytes,
            in_flight: Mutex::new(HashMap::default()),
        }
    }

    pub(crate) fn max_bytes(&self) -> Option<usize> {
        self.max_bytes
    }

    pub(crate) fn get_entry(&self, key: &DaemonCacheKey) -> Option<Arc<DaemonCacheEntry>> {
        lock(&self.lru).get_entry(key)
    }

    pub(crate) fn native_terminal_batch(&self, key: [u8; 32]) -> Option<[u8; 32]> {
        lock(&self.lru).native_terminal_batch(key)
    }

    pub(crate) fn insert_native_terminal_batch(&self, key: [u8; 32], object: [u8; 32]) {
        lock(&self.lru).insert_native_terminal_batch(key, object);
    }

    pub(crate) fn application_sources(
        &self,
        keys: impl Iterator<Item = ApplicationSourceKey>,
    ) -> impl Iterator<Item = (ApplicationSourceKey, Arc<RetainedApplicationSource>)> {
        let mut lru = lock(&self.lru);
        keys.filter_map(|key| lru.application_source(key).map(|row| (key, row)))
            .collect::<Vec<_>>()
            .into_iter()
    }

    pub(crate) fn retain_application_sources(
        &self,
        sources: impl IntoIterator<Item = (ApplicationSourceKey, Arc<RetainedApplicationSource>)>,
    ) {
        let mut lru = lock(&self.lru);
        for (key, source) in sources {
            lru.retain_application_source(key, source);
        }
    }

    pub(crate) fn insert_artifact(
        &self,
        module: Option<&Arc<DaemonCacheKey>>,
        function: Option<&Arc<DaemonCacheKey>>,
        value: Arc<DaemonCacheEntry>,
    ) {
        lock(&self.lru).insert_artifact(module, function, value);
    }

    pub(crate) fn lease_stdlib(&self, key: [u8; 32]) -> Option<StdlibPlanLease> {
        lock(&self.lru)
            .lease_stdlib(key)
            .map(|plan| self.stdlib_lease(plan))
    }

    pub(crate) fn pin_stdlib(
        &self,
        order: &[FunctionDigest],
        target: Option<&str>,
    ) -> Option<StdlibPlanLease> {
        let candidates = lock(&self.lru).stdlib_candidates();
        let mut matching = candidates.into_iter().filter_map(|candidate| {
            let plan = candidate.upgrade()?;
            plan.covers_order(order.iter().copied(), target)
                .then(|| (*plan.authority(), candidate))
        });
        let (key, candidate) = matching.next()?;
        if matching.next().is_some() {
            return None;
        }
        let mut lru = lock(&self.lru);
        if !lru.has_stdlib_candidate(&candidate, &key) {
            return None;
        }
        lru.lease_stdlib(key).map(|plan| self.stdlib_lease(plan))
    }

    fn stdlib_lease(&self, plan: Arc<RetainedStdlibPartition>) -> StdlibPlanLease {
        StdlibPlanLease {
            lru: Arc::clone(&self.lru),
            plan,
        }
    }

    /// Install a newly verified archive plan and keep its exact generation
    /// charged through the caller's application publication. A pinned
    /// generation or an insufficient budget can prevent replacement.
    pub(crate) fn install_stdlib(
        &self,
        plan: Arc<RetainedStdlibPartition>,
    ) -> Option<StdlibPlanLease> {
        let key = *plan.authority();
        let mut lru = lock(&self.lru);
        if !lru.insert_retained_stdlib(plan) {
            return None;
        }
        let plan = lru.lease_stdlib(key).expect("newly installed archive plan");
        Some(self.stdlib_lease(plan))
    }

    #[cfg(test)]
    pub(crate) fn insert(&self, key: Arc<DaemonCacheKey>, value: Arc<DaemonCacheEntry>) {
        self.insert_artifact(Some(&key), None, value);
    }

    /// Program positions whose bodies are not resident. One lock covers the
    /// whole program; each resident body is promoted.
    pub(crate) fn missing_functions(&self, digests: &[FunctionDigest]) -> Vec<usize> {
        let mut lru = lock(&self.lru);
        digests
            .iter()
            .enumerate()
            .filter(|(_, digest)| lru.get_function(**digest).is_none())
            .map(|(position, _)| position)
            .collect()
    }

    /// Pin the unshipped bodies in program order before adding the shipped
    /// bodies can evict them. An incomplete lease still seeds the next request,
    /// but none of its resident bodies need decoding.
    pub(crate) fn admit_program(
        &self,
        program: &AddressedProgram,
        compiler_holds: impl Fn(&FunctionDigest) -> bool,
    ) -> Result<(Vec<AdmittedWireBody>, Vec<FunctionDigest>), Vec<usize>> {
        let mut lru = lock(&self.lru);
        let mut pinned = Vec::new();
        let mut held = Vec::new();
        let mut missing = Vec::new();
        for (position, digest) in program.digests().iter().enumerate() {
            if program.ships(digest) {
                continue;
            }
            if compiler_holds(digest) {
                held.push(*digest);
                continue;
            }
            match lru.get_function(*digest) {
                Some(wire) if missing.is_empty() => pinned.push(wire),
                Some(_) => (),
                None => missing.push(position),
            }
        }
        for (digest, wire) in program.shipped_wire() {
            lru.insert_function(digest, wire.clone());
        }
        if missing.is_empty() {
            Ok((pinned, held))
        } else {
            Err(missing)
        }
    }

    #[cfg(all(test, feature = "native-backend"))]
    pub(crate) fn is_empty(&self) -> bool {
        lock(&self.lru).usage().0 == 0
    }

    /// Entry count and charged retained ownership bytes, for health reports.
    /// Includes keys/context/output storage; this is not process RSS.
    pub(crate) fn health_usage(&self) -> (usize, usize, usize) {
        lock(&self.lru).health_usage()
    }

    #[cfg(test)]
    pub(crate) fn usage(&self) -> (usize, usize) {
        let (entries, bytes, _) = self.health_usage();
        (entries, bytes)
    }

    /// Resident artifact lookup keys.
    #[cfg(test)]
    pub(crate) fn artifact_entries(&self) -> usize {
        lock(&self.lru).artifact_entries()
    }

    /// Join `key`'s single flight.
    pub(crate) fn begin(&self, key: &Arc<DaemonCacheKey>) -> Flight<'_> {
        let leader = {
            let mut in_flight = lock(&self.in_flight);
            match in_flight.get(key.as_ref()) {
                Some(existing) => Err(Arc::clone(existing)),
                None => {
                    let flight = Arc::new(InFlight::default());
                    in_flight.insert(Arc::clone(key), Arc::clone(&flight));
                    Ok(flight)
                }
            }
        };
        match leader {
            Ok(flight) => Flight::Leader(FlightGuard {
                cache: self,
                key: Arc::clone(key),
                flight,
            }),
            Err(existing) => {
                #[cfg(test)]
                existing
                    .waiting
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let mut done = lock(&existing.done);
                while !*done {
                    done = existing
                        .finished
                        .wait(done)
                        .unwrap_or_else(PoisonError::into_inner);
                }
                Flight::Waited
            }
        }
    }
}

#[cfg(test)]
#[path = "shared_tests.rs"]
mod tests;
