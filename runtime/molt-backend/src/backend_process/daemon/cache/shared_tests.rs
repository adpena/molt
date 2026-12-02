use super::*;
use crate::backend_process::origin::DaemonCacheEntry;
use crate::backend_process::protocol::DaemonJobRequest;
use std::sync::atomic::Ordering;
use std::thread;

fn key(source: &str) -> Arc<DaemonCacheKey> {
    let mut job = DaemonJobRequest::from_json_value(
        &serde_json::json!({"id":"flight", "output":"unused", "cache_key":source, "probe_cache_only":true, "function_digests": ""}),
        "job",
    )
    .expect("job");
    job.take_artifact_cache_keys()
        .expect("cache identity")
        .module
        .expect("nonempty key")
}

/// Blocks until `count` callers wait on `flight`.
fn await_waiters(flight: &InFlight, count: usize) {
    while flight.waiting.load(Ordering::SeqCst) < count {
        thread::yield_now();
    }
}

#[test]
fn archive_aliases_share_the_payload_but_keep_independent_typed_lookups() {
    let _scope = molt_backend::backend_environment::enter(Arc::default());
    let module = key("module");
    let function = key("function");
    let payload = DaemonCacheEntry::fixture(vec![11; 8192]);
    let cache = DaemonCache::new(Some(16_000));
    cache.insert_artifact(Some(&module), Some(&function), Arc::clone(&payload));
    let (entries, charged, functions) = cache.health_usage();
    assert_eq!((entries, functions), (2, 0));
    assert!(charged > 8192 && charged < 16_000);
    for key in [&module, &function] {
        assert!(Arc::ptr_eq(&cache.get_entry(key).unwrap(), &payload));
    }

    let duplicate = DaemonCache::new(Some(16_000));
    duplicate.insert_artifact(Some(&module), Some(&module), payload);
    assert_eq!(duplicate.artifact_entries(), 1);
    assert!(duplicate.health_usage().1 < charged);
}

#[test]
fn archive_aliases_are_refused_when_their_metadata_exceeds_the_budget() {
    let _scope = molt_backend::backend_environment::enter(Arc::default());
    let module = key("module");
    let function = key("function");
    let value = DaemonCacheEntry::fixture(vec![17; 8192]);
    let probe = DaemonCache::new(None);
    probe.insert_artifact(None, Some(&function), Arc::clone(&value));
    let function_charge = probe.health_usage().1;
    let cache = DaemonCache::new(Some(function_charge));
    cache.insert_artifact(Some(&module), Some(&function), Arc::clone(&value));
    assert_eq!(cache.health_usage(), (1, function_charge, 0));
    assert!(cache.get_entry(&module).is_none());
    assert!(Arc::ptr_eq(&cache.get_entry(&function).unwrap(), &value));
}

#[test]
fn overwriting_one_alias_cannot_retarget_or_retire_its_sibling() {
    let _scope = molt_backend::backend_environment::enter(Arc::default());
    let module = key("old module");
    let shared_function_key = key("common function");
    let new_module = key("new module");
    let original = DaemonCacheEntry::fixture(b"earlier".as_slice());
    let replacement = DaemonCacheEntry::fixture(b"later".as_slice());
    let cache = DaemonCache::new(Some(8_192));
    cache.insert_artifact(
        Some(&module),
        Some(&shared_function_key),
        Arc::clone(&original),
    );
    cache.insert_artifact(
        Some(&new_module),
        Some(&shared_function_key),
        Arc::clone(&replacement),
    );
    assert!(Arc::ptr_eq(&cache.get_entry(&module).unwrap(), &original));
    for key in [&new_module, &shared_function_key] {
        assert!(Arc::ptr_eq(&cache.get_entry(key).unwrap(), &replacement));
    }
    assert_eq!(cache.artifact_entries(), 3);

    // An oversized replacement retires the collided key and leaves other
    // generations and the displaced archive's remaining key intact.
    cache.insert_artifact(
        None,
        Some(&shared_function_key),
        DaemonCacheEntry::fixture(vec![0; 8192]),
    );
    assert!(cache.get_entry(&shared_function_key).is_none());
    assert!(Arc::ptr_eq(&cache.get_entry(&module).unwrap(), &original));
    assert!(Arc::ptr_eq(
        &cache.get_entry(&new_module).unwrap(),
        &replacement
    ));
    assert_eq!(cache.artifact_entries(), 2);
}

#[test]
fn evicted_aliases_leave_concurrent_holders_of_the_original_generation_intact() {
    let _scope = molt_backend::backend_environment::enter(Arc::default());
    let cache = Arc::new(DaemonCache::new(Some(12_000)));
    let module = key("module");
    let function = key("function");
    let payload = DaemonCacheEntry::fixture(vec![11; 8192]);
    let provenance = payload.origin.clone();
    cache.insert_artifact(Some(&module), Some(&function), payload);
    let barrier = Arc::new(std::sync::Barrier::new(2));
    let holder = {
        let barrier = Arc::clone(&barrier);
        let key = Arc::clone(&function);
        let cache = Arc::clone(&cache);
        thread::spawn(move || {
            let live = cache.get_entry(&key).unwrap();
            barrier.wait();
            barrier.wait();
            assert_eq!(live.origin, provenance);
            assert_eq!(live.bytes.as_ref(), &[11; 8192]);
        })
    };
    barrier.wait();
    cache.insert_artifact(
        None,
        Some(&function),
        DaemonCacheEntry::fixture(vec![29; 8192]),
    );
    let retired_module = cache.get_entry(&module);
    let new_function = cache.get_entry(&function);
    barrier.wait();
    holder.join().unwrap();
    assert!(retired_module.is_none());
    assert_eq!(new_function.unwrap().bytes.as_ref(), &[29; 8192]);
}

#[test]
fn one_caller_compiles_and_concurrent_callers_reuse_its_output() {
    let _scope = molt_backend::backend_environment::enter(Arc::default());
    let cache = Arc::new(DaemonCache::new(None));
    let key = key("module");
    let Flight::Leader(guard) = cache.begin(&key) else {
        panic!("the first caller leads");
    };
    let followers: Vec<_> = (0..4)
        .map(|_| {
            let cache = Arc::clone(&cache);
            let key = Arc::clone(&key);
            thread::spawn(move || {
                matches!(cache.begin(&key), Flight::Waited)
                    && cache
                        .get_entry(&key)
                        .as_ref()
                        .map(|entry| entry.bytes.as_ref())
                        == Some(b"out".as_slice())
            })
        })
        .collect();
    await_waiters(&guard.flight, 4);
    cache.insert(
        Arc::clone(&key),
        DaemonCacheEntry::fixture(b"out".as_slice()),
    );
    drop(guard);
    for follower in followers {
        assert!(
            follower.join().expect("follower"),
            "a follower compiled again"
        );
    }
    // The flight ended, so the next caller for the key leads again.
    assert!(matches!(cache.begin(&key), Flight::Leader(_)));
}

#[test]
fn a_leader_without_output_releases_its_followers() {
    let _scope = molt_backend::backend_environment::enter(Arc::default());
    let cache = Arc::new(DaemonCache::new(None));
    let key = key("module");
    let Flight::Leader(guard) = cache.begin(&key) else {
        panic!("the first caller leads");
    };
    let follower = {
        let cache = Arc::clone(&cache);
        let key = Arc::clone(&key);
        thread::spawn(move || {
            matches!(cache.begin(&key), Flight::Waited) && cache.get_entry(&key).is_none()
        })
    };
    await_waiters(&guard.flight, 1);
    // A failed or oversized compile caches nothing; the follower then
    // compiles for itself instead of waiting forever.
    drop(guard);
    assert!(follower.join().expect("follower"));
}

#[test]
fn flights_for_different_keys_do_not_block_each_other() {
    let _scope = molt_backend::backend_environment::enter(Arc::default());
    let cache = DaemonCache::new(None);
    let first = cache.begin(&key("first"));
    let second = cache.begin(&key("second"));
    assert!(matches!(first, Flight::Leader(_)));
    assert!(matches!(second, Flight::Leader(_)));
}

#[test]
fn same_source_different_target_has_independent_flight_state() {
    let _scope = molt_backend::backend_environment::enter(Arc::default());
    let cache = DaemonCache::new(None);
    let first = key("same");
    let mut changed = DaemonJobRequest::from_json_value(
        &serde_json::json!({"id":"flight", "output":"unused", "cache_key":"same", "probe_cache_only":true, "function_digests": "",
            "wasm_data_base":4096, "target_triple":"aarch64-unknown-linux-gnu"}),
        "job",
    )
    .expect("changed target");
    let changed = changed
        .take_artifact_cache_keys()
        .expect("cache identity")
        .module
        .unwrap();
    let Flight::Leader(first_guard) = cache.begin(&first) else {
        panic!("first target must lead");
    };
    // Inspect the lookup before joining, so a broken key does not deadlock the oracle.
    assert!(!lock(&cache.in_flight).contains_key(changed.as_ref()));
    let Flight::Leader(changed_guard) = cache.begin(&changed) else {
        panic!("different target must lead independently");
    };
    assert_eq!(lock(&cache.in_flight).len(), 2);
    drop(first_guard);
    assert!(lock(&cache.in_flight).contains_key(changed.as_ref()));
    drop(changed_guard);
    assert!(lock(&cache.in_flight).is_empty());
}

#[test]
fn same_source_different_actual_semantics_has_independent_flight_state() {
    use molt_backend::backend_environment::{BackendEnvironment, enter};
    let scoped_key = |value: &str| {
        let environment = BackendEnvironment::from_request(
            serde_json::json!({"MOLT_DISABLE_SPLIT_FIELD_DEFOREST":value})
                .as_object()
                .unwrap(),
        )
        .unwrap();
        let _scope = enter(Arc::new(environment));
        key("same")
    };
    let cache = DaemonCache::new(None);
    let first = scoped_key("");
    let second = scoped_key("1");
    let Flight::Leader(first_guard) = cache.begin(&first) else {
        panic!("first semantic input must lead");
    };
    // A lookup assertion before begin prevents a broken key from deadlocking
    // this test while the first leader is deliberately retained.
    assert!(!lock(&cache.in_flight).contains_key(second.as_ref()));
    let Flight::Leader(second_guard) = cache.begin(&second) else {
        panic!("different actual semantics must lead independently");
    };
    assert_eq!(lock(&cache.in_flight).len(), 2);
    cache.insert(
        Arc::clone(&first),
        DaemonCacheEntry::fixture(b"first".as_slice()),
    );
    assert!(cache.get_entry(&second).is_none());
    drop(first_guard);
    assert!(lock(&cache.in_flight).contains_key(second.as_ref()));
    drop(second_guard);
    assert!(lock(&cache.in_flight).is_empty());
}
