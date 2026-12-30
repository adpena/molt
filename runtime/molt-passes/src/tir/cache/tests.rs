use super::*;
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

// Use a unique temp directory per test run to avoid collisions.
static TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

struct ThreadTrackingAllocator;

#[derive(Clone, Copy, Default)]
struct ThreadAllocations {
    count: u64,
    bytes: usize,
}

thread_local! {
    static TRACK_ALLOCATIONS: Cell<bool> = const { Cell::new(false) };
    static THREAD_ALLOCATIONS: Cell<ThreadAllocations> =
        const { Cell::new(ThreadAllocations { count: 0, bytes: 0 }) };
}

fn record_thread_allocation(bytes: usize) {
    let _ = TRACK_ALLOCATIONS.try_with(|tracking| {
        if tracking.get() {
            let _ = THREAD_ALLOCATIONS.try_with(|sample| {
                let current = sample.get();
                sample.set(ThreadAllocations {
                    count: current.count.saturating_add(1),
                    bytes: current.bytes.saturating_add(bytes),
                });
            });
        }
    });
}

unsafe impl GlobalAlloc for ThreadTrackingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        record_thread_allocation(layout.size());
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        record_thread_allocation(layout.size());
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        record_thread_allocation(new_size);
        unsafe { System.realloc(ptr, layout, new_size) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static TEST_ALLOCATOR: ThreadTrackingAllocator = ThreadTrackingAllocator;

fn count_thread_allocations<T>(run: impl FnOnce() -> T) -> (T, ThreadAllocations) {
    THREAD_ALLOCATIONS.with(|sample| sample.set(ThreadAllocations::default()));
    TRACK_ALLOCATIONS.with(|tracking| tracking.set(true));
    let result = run();
    TRACK_ALLOCATIONS.with(|tracking| tracking.set(false));
    let allocations = THREAD_ALLOCATIONS.with(Cell::get);
    (result, allocations)
}

fn tmp_cache_dir() -> PathBuf {
    let n = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    static TEST_RUN_NONCE: OnceLock<u128> = OnceLock::new();
    let run_nonce = TEST_RUN_NONCE.get_or_init(|| {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("test run must follow the Unix epoch")
            .as_nanos()
    });
    std::env::temp_dir().join(format!(
        "molt-cache-test-{}-{run_nonce}-{n}",
        std::process::id()
    ))
}

fn make_cache() -> CompilationCache {
    CompilationCache::open(&Default::default(), tmp_cache_dir())
}

fn make_cache_with_memory_limit(max_memory_bytes: usize) -> CompilationCache {
    CompilationCache::open_with_memory_limit(&Default::default(), tmp_cache_dir(), max_memory_bytes)
}

fn fixture_hash(func_name: &str, body: &[u8]) -> String {
    let mut key = CompilationCacheKey::new(b"molt-cache-test-fixture-v1");
    key.field(b"function-name", func_name.as_bytes());
    key.field(b"body", body);
    key.finish_hex()
}

fn env_lock() -> &'static Mutex<()> {
    static ENV_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    ENV_LOCK.get_or_init(|| Mutex::new(()))
}

const CACHE_ENV_NAMES: &[&str] = &[
    "MOLT_CACHE",
    "MOLT_BACKEND_TIR_CACHE_MEMORY_MB",
    "MOLT_BACKEND_MEMORY_AVAILABLE_GB",
    "MOLT_BACKEND_MAX_PROCESS_RSS_GB",
    "MOLT_CLI_MEMORY_AVAILABLE_GB",
    "MOLT_MEMORY_AVAILABLE_GB",
    "MOLT_BACKEND_MEMORY_RESERVE_GB",
    "MOLT_CLI_MEMORY_RESERVE_GB",
    "MOLT_MEMORY_RESERVE_GB",
];

struct EnvRestore {
    saved: Vec<(&'static str, Option<String>)>,
}

impl EnvRestore {
    fn apply(updates: &[(&'static str, &'static str)]) -> Self {
        let saved = CACHE_ENV_NAMES
            .iter()
            .map(|name| (*name, std::env::var(name).ok()))
            .collect::<Vec<_>>();
        unsafe {
            for name in CACHE_ENV_NAMES {
                std::env::remove_var(name);
            }
            for (name, value) in updates {
                std::env::set_var(name, value);
            }
        }
        Self { saved }
    }
}

impl Drop for EnvRestore {
    fn drop(&mut self) {
        unsafe {
            for (name, value) in &self.saved {
                if let Some(value) = value {
                    std::env::set_var(name, value);
                } else {
                    std::env::remove_var(name);
                }
            }
        }
    }
}

/// 1. put + get round-trip (in-memory)
#[test]
fn test_put_get_roundtrip() {
    let mut cache = make_cache();
    let hash = fixture_hash("my_func", b"op1 op2 op3");
    let artifact = b"compiled artifact bytes";

    cache.put(&hash, artifact).unwrap();
    let result = cache.get(&hash);

    assert_eq!(result.as_deref(), Some(artifact.as_slice()));
}

#[test]
fn warm_memory_hits_share_storage_and_do_not_copy_artifact_bytes() {
    let mut cache = make_cache_with_memory_limit(2 * 1024 * 1024);
    let hash = fixture_hash("warm", b"large-artifact");
    let artifact = vec![0x5a; 1024 * 1024];
    let allocation = artifact.as_ptr();
    let published = cache.put_owned(&hash, artifact).unwrap().unwrap();
    assert_eq!(published.as_ptr(), allocation);
    let equal = cache.put_owned(&hash, published.to_vec()).unwrap().unwrap();
    assert!(Arc::ptr_eq(&published.0, &equal.0));

    let first = cache.get(&hash).unwrap();
    assert!(Arc::ptr_eq(&published.0, &first.0));
    let second = cache.get(&hash).unwrap();
    assert!(Arc::ptr_eq(&first.0, &second.0));
    let lru_capacity = cache.resident.capacity();
    let start = std::time::Instant::now();
    let (_, allocations) = count_thread_allocations(|| {
        for _ in 0..10_000 {
            let hit = std::hint::black_box(cache.get(&hash).unwrap());
            assert!(Arc::ptr_eq(&first.0, &hit.0));
        }
    });
    let elapsed = start.elapsed();
    eprintln!(
        "warm cache: 10000 shared 1MiB hits in {elapsed:?} ({:?}/hit), allocations={}",
        elapsed / 10_000,
        allocations.count,
    );
    assert!(elapsed < std::time::Duration::from_secs(2));
    assert_eq!(
        allocations.count, 0,
        "resident cache hits must remain allocation-free"
    );
    assert_eq!(cache.resident.len(), 1);
    assert_eq!(
        cache.resident.capacity(),
        lru_capacity,
        "warm hits must promote the existing LRU node in place"
    );
}

#[test]
fn explicit_memory_cache_env_overrides_adaptive_default() {
    let _guard = env_lock().lock().expect("env lock");
    let _env = EnvRestore::apply(&[
        ("MOLT_BACKEND_TIR_CACHE_MEMORY_MB", "3"),
        ("MOLT_MEMORY_AVAILABLE_GB", "1"),
        ("MOLT_MEMORY_RESERVE_GB", "1"),
    ]);
    let limit = default_memory_cache_limit_bytes(
        &molt_ir::backend_environment::BackendEnvironment::capture().unwrap(),
    );
    assert_eq!(limit, 3 * 1024 * 1024);
}

#[test]
fn memory_cache_default_uses_available_memory_after_reserve() {
    let _guard = env_lock().lock().expect("env lock");
    let _env = EnvRestore::apply(&[
        ("MOLT_MEMORY_AVAILABLE_GB", "4"),
        ("MOLT_MEMORY_RESERVE_GB", "2"),
    ]);
    let limit = default_memory_cache_limit_bytes(
        &molt_ir::backend_environment::BackendEnvironment::capture().unwrap(),
    );
    assert_eq!(
        limit,
        16 * 1024 * 1024,
        "2 GiB usable memory divided by the adaptive cache divisor"
    );
}

#[test]
fn memory_cache_intersects_raw_allowance_with_the_admitted_process_cap() {
    let _guard = env_lock().lock().expect("env lock");
    let _env = EnvRestore::apply(&[
        ("MOLT_BACKEND_MEMORY_AVAILABLE_GB", "8"),
        ("MOLT_BACKEND_MEMORY_RESERVE_GB", "1"),
        ("MOLT_BACKEND_MAX_PROCESS_RSS_GB", "2"),
    ]);
    assert_eq!(
        default_memory_cache_limit_bytes(
            &molt_ir::backend_environment::BackendEnvironment::capture().unwrap()
        ),
        16 * 1024 * 1024
    );
}

#[test]
fn memory_cache_keeps_reserve_out_of_the_already_admitted_cap() {
    let _guard = env_lock().lock().expect("env lock");
    let _env = EnvRestore::apply(&[
        ("MOLT_BACKEND_MEMORY_RESERVE_GB", "1"),
        ("MOLT_BACKEND_MAX_PROCESS_RSS_GB", "2"),
    ]);
    assert_eq!(
        default_memory_cache_limit_bytes(
            &molt_ir::backend_environment::BackendEnvironment::capture().unwrap()
        ),
        16 * 1024 * 1024
    );
}

#[test]
fn backend_cache_dir_uses_env_root_and_version_namespace() {
    let _guard = env_lock().lock().expect("env lock");
    let root = tmp_cache_dir();
    unsafe { std::env::set_var("MOLT_CACHE", &root) };
    let dir = backend_cache_dir(&BackendEnvironment::capture().unwrap(), &Default::default())
        .expect("MOLT_CACHE names a root");
    unsafe { std::env::remove_var("MOLT_CACHE") };
    assert!(
        dir.starts_with(&root),
        "backend cache dir should live under configured MOLT_CACHE root: dir={dir:?} root={root:?}"
    );
    assert_ne!(
        dir, root,
        "backend cache dir should use a versioned namespace below the root"
    );
}

#[test]
fn without_molt_cache_the_backend_keeps_no_persistent_cache() {
    // HF-443: the backend fell back to `.molt_cache` in its current
    // directory: the compiler checkout for a daemon, the crate for a test.
    let _guard = env_lock().lock().expect("env lock");
    let _env = EnvRestore::apply(&[]);
    assert_eq!(
        backend_cache_dir(&BackendEnvironment::capture().unwrap(), &Default::default()),
        None
    );
    assert!(
        CompilationCache::open_backend_namespace(
            &BackendEnvironment::capture().unwrap(),
            &Default::default()
        )
        .is_none()
    );
    let _env = EnvRestore::apply(&[("MOLT_CACHE", "")]);
    assert_eq!(
        backend_cache_dir(&BackendEnvironment::capture().unwrap(), &Default::default()),
        None
    );
}

const CACHEDIR_SIGNATURE: &[u8] = b"Signature: 8a477f597d28d172789f06886806bc55\n";

#[test]
fn the_first_write_tags_the_cache_directory_never_the_root() {
    // https://bford.info/cachedir/: the signature line starts the file.
    let root = tmp_cache_dir();
    let mut cache = CompilationCache::open_backend_namespace_under(
        &molt_ir::backend_environment::BackendEnvironment::capture().unwrap(),
        &Default::default(),
        root.clone(),
    );
    assert!(!root.exists(), "opening a cache performs no I/O");
    cache
        .put(&fixture_hash("first", b"body"), b"artifact")
        .expect("first write");
    let namespace = cache.cache_dir.clone();
    let tag = namespace.join("CACHEDIR.TAG");
    let text = std::fs::read(&tag).expect("the namespace carries a cache directory tag");
    assert!(text.starts_with(CACHEDIR_SIGNATURE));
    // The Molt cache root also holds durable state (home/: installed tools,
    // MOLT_BIN), so a backup or a lane retirement must not treat it as a cache.
    assert!(!root.join("CACHEDIR.TAG").exists());
    // The tag and the artifact stage in functions/.
    for directory in [namespace.clone(), namespace.join("functions")] {
        let names = std::fs::read_dir(&directory)
            .expect("cache directory")
            .map(|entry| {
                entry
                    .expect("entry")
                    .file_name()
                    .into_string()
                    .expect("utf-8")
            })
            .collect::<std::collections::BTreeSet<_>>();
        assert!(
            names.iter().all(|name| !name.contains(".tmp.")),
            "no stage is left behind in {}: {names:?}",
            directory.display()
        );
    }

    // A directory that already has a tag keeps it.
    let custom = b"Signature: 8a477f597d28d172789f06886806bc55\n# kept\n";
    std::fs::write(&tag, custom).expect("custom tag");
    let mut again = CompilationCache::open_backend_namespace_under(
        &molt_ir::backend_environment::BackendEnvironment::capture().unwrap(),
        &Default::default(),
        root.clone(),
    );
    assert!(matches!(
        again.put(&fixture_hash("second", b"body"), b"artifact"),
        Err(CompilationCacheWriteError::Unavailable(_))
    ));
    assert_eq!(std::fs::read(&tag).expect("tag"), custom);

    // An explicitly placed cache tags its own directory, not its parent.
    let parent = tmp_cache_dir();
    let mut placed = CompilationCache::open(&Default::default(), parent.join("placed"));
    placed
        .put(&fixture_hash("placed", b"body"), b"artifact")
        .expect("placed write");
    assert!(!parent.join("CACHEDIR.TAG").exists());
    assert!(
        std::fs::read(parent.join("placed").join("CACHEDIR.TAG"))
            .expect("placed tag")
            .starts_with(CACHEDIR_SIGNATURE)
    );
    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&parent);
}

#[test]
fn a_trim_that_creates_the_namespace_tags_it() {
    let directory = tmp_cache_dir();
    let mut cache = CompilationCache::open(&Default::default(), directory.clone());
    cache.trim().expect("trim");
    let tag = std::fs::read(directory.join("CACHEDIR.TAG")).expect("tag");
    assert!(tag.starts_with(CACHEDIR_SIGNATURE));
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
fn installing_a_tag_never_replaces_one_already_there() {
    // The race the presence check cannot close: another writer's tag lands
    // between the check and the install.
    let directory = tmp_cache_dir();
    let staging = directory.join("functions");
    std::fs::create_dir_all(&staging).expect("staging");
    let tag = directory.join("CACHEDIR.TAG");
    let theirs = b"Signature: 8a477f597d28d172789f06886806bc55\n# theirs\n";
    std::fs::write(&tag, theirs).expect("their tag");
    install_tag(&mut CacheStaging::default(), &staging, &tag).expect("install");
    assert_eq!(std::fs::read(&tag).expect("tag"), theirs);
    assert_eq!(std::fs::read_dir(&staging).expect("staging").count(), 0);
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
fn concurrent_first_writers_leave_one_whole_tag() {
    let directory = tmp_cache_dir();
    std::thread::scope(|scope| {
        for writer in 0..8 {
            let directory = directory.clone();
            scope.spawn(move || {
                let mut cache = CompilationCache::open(&Default::default(), directory);
                cache
                    .put(
                        &fixture_hash(&format!("writer-{writer}"), b"body"),
                        b"artifact",
                    )
                    .expect("write");
            });
        }
    });
    let tag = std::fs::read(directory.join("CACHEDIR.TAG")).expect("tag");
    assert!(tag.starts_with(CACHEDIR_SIGNATURE));
    let staged = std::fs::read_dir(directory.join("functions"))
        .expect("functions")
        .filter(|entry| {
            entry
                .as_ref()
                .expect("entry")
                .file_name()
                .to_string_lossy()
                .contains(".tmp.")
        })
        .count();
    assert_eq!(staged, 0, "every writer's stage was renamed or removed");
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
fn backend_cache_dir_for_is_deterministic_and_input_sensitive() {
    let root = tmp_cache_dir();
    let exe_a = PathBuf::from("/tmp/molt-backend-a");
    let exe_b = PathBuf::from("/tmp/molt-backend-b");
    let dir_a_1 = backend_cache_dir_for(&root, &exe_a, 111, b"build-a");
    let dir_a_2 = backend_cache_dir_for(&root, &exe_a, 111, b"build-a");
    let dir_b = backend_cache_dir_for(&root, &exe_b, 111, b"build-a");
    let dir_time = backend_cache_dir_for(&root, &exe_a, 222, b"build-a");
    let dir_build = backend_cache_dir_for(&root, &exe_a, 111, b"build-b");

    assert_eq!(
        dir_a_1, dir_a_2,
        "same inputs must produce the same cache dir"
    );
    assert_ne!(dir_a_1, dir_b, "exe path must affect the cache namespace");
    assert_ne!(dir_a_1, dir_time, "mtime must affect the cache namespace");
    assert_ne!(
        dir_a_1, dir_build,
        "build identity must invalidate same-path/same-mtime replacements"
    );
    assert!(
        dir_a_1.starts_with(&root),
        "cache namespace must stay under the provided root"
    );
}

#[cfg(unix)]
#[test]
fn backend_cache_dir_distinguishes_non_utf8_paths_with_same_lossy_display() {
    use std::os::unix::ffi::OsStringExt as _;

    let root = tmp_cache_dir();
    let exe_a = PathBuf::from(std::ffi::OsString::from_vec(vec![b'm', 0x80]));
    let exe_b = PathBuf::from(std::ffi::OsString::from_vec(vec![b'm', 0x81]));
    assert_eq!(exe_a.to_string_lossy(), exe_b.to_string_lossy());
    assert_ne!(
        backend_cache_dir_for(&root, &exe_a, 111, b"build"),
        backend_cache_dir_for(&root, &exe_b, 111, b"build"),
        "raw Unix executable path bytes must own cache namespace identity"
    );
}

#[cfg(windows)]
#[test]
fn backend_cache_dir_distinguishes_unpaired_utf16_paths_with_same_lossy_display() {
    use std::os::windows::ffi::OsStringExt as _;

    let root = tmp_cache_dir();
    let exe_a = PathBuf::from(std::ffi::OsString::from_wide(&[b'm' as u16, 0xd800]));
    let exe_b = PathBuf::from(std::ffi::OsString::from_wide(&[b'm' as u16, 0xd801]));
    assert_eq!(exe_a.to_string_lossy(), exe_b.to_string_lossy());
    assert_ne!(
        backend_cache_dir_for(&root, &exe_a, 111, b"build"),
        backend_cache_dir_for(&root, &exe_b, 111, b"build"),
        "raw Windows executable UTF-16 units must own cache namespace identity"
    );
}

/// 2. get on missing key → None
#[test]
fn test_get_missing_key() {
    let mut cache = make_cache();
    assert!(cache.get("nonexistent_hash").is_none());
}

/// 5. Fixture keys are consistent for identical inputs.
#[test]
fn fixture_hash_is_consistent() {
    let h1 = fixture_hash("func_a", b"body bytes");
    let h2 = fixture_hash("func_a", b"body bytes");
    assert_eq!(h1, h2, "same inputs must produce the same hash");
}

/// Fixture keys differ for different inputs.
#[test]
fn fixture_hash_distinguishes_inputs() {
    let h1 = fixture_hash("func_a", b"body A");
    let h2 = fixture_hash("func_a", b"body B");
    assert_ne!(h1, h2, "different bodies must produce different hashes");

    let h3 = fixture_hash("func_x", b"body A");
    let h4 = fixture_hash("func_y", b"body A");
    assert_ne!(h3, h4, "different names must produce different hashes");
}

#[test]
fn zero_length_artifacts_are_rejected_before_disk_or_index_mutation() {
    let mut cache = make_cache();
    let key = fixture_hash("empty", b"body");
    let rejected = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = cache.put(&key, &[]);
    }));
    assert!(rejected.is_err());
    assert!(cache.get(&key).is_none());
    assert!(
        !cache
            .cache_dir
            .join("functions")
            .join(format!("{key}.bin"))
            .exists()
    );
}

#[test]
fn canonical_cache_key_is_length_delimited_typed_and_streamable() {
    let build_partitioned = |first: &[u8], second: &[u8]| {
        let mut key = CompilationCacheKey::new(b"ambiguity-test-v1");
        key.field(b"part", first);
        key.field(b"part", second);
        key.finish_hex()
    };
    assert_ne!(
        build_partitioned(b"a", b"bc"),
        build_partitioned(b"ab", b"c"),
        "length-delimited fields must resist concatenation ambiguity"
    );

    let mut raw = CompilationCacheKey::new(b"typed-field-test-v1");
    raw.field(b"value", &[7; 32]);
    let raw = raw.finish_hex();
    let mut streamed = CompilationCacheKey::new(b"typed-field-test-v1");
    streamed
        .digest_field(b"value", |writer| {
            writer
                .write_all(&[7; 32])
                .map_err(|error| error.to_string())
        })
        .unwrap();
    assert_ne!(
        raw,
        streamed.finish_hex(),
        "raw and digest fields are domain-separated"
    );
}

#[test]
fn fixture_key_is_namespaced_sha256_and_process_deterministic() {
    let first = fixture_hash("func", b"body");
    let second = fixture_hash("func", b"body");
    assert_eq!(first, second);
    assert_eq!(first.len(), 64);
    assert!(first.bytes().all(|byte| byte.is_ascii_hexdigit()));
}

#[test]
fn test_get_missing_artifact_file() {
    let dir = tmp_cache_dir();
    let mut cache = CompilationCache::open(&Default::default(), dir);
    let hash = fixture_hash("missing", b"artifact");
    assert!(cache.get(&hash).is_none());
}

#[test]
fn same_process_concurrent_writers_use_collision_free_temp_files() {
    let dir = tmp_cache_dir();
    let h1 = fixture_hash("thread-a", b"artifact-a");
    let h2 = fixture_hash("thread-b", b"artifact-b");
    std::thread::scope(|scope| {
        for (hash, artifact) in [
            (h1.clone(), b"artifact-a".as_slice()),
            (h2.clone(), b"artifact-b".as_slice()),
        ] {
            let dir = dir.clone();
            scope.spawn(move || {
                let mut cache = CompilationCache::open(&Default::default(), dir);
                cache.put(&hash, artifact).unwrap();
            });
        }
    });

    let mut reader = CompilationCache::open(&Default::default(), dir.clone());
    assert_eq!(reader.get(&h1).as_deref(), Some(b"artifact-a".as_slice()));
    assert_eq!(reader.get(&h2).as_deref(), Some(b"artifact-b".as_slice()));
    for directory in [dir.clone(), dir.join("functions")] {
        for entry in std::fs::read_dir(directory).unwrap() {
            let name = entry.unwrap().file_name();
            assert!(
                !name.to_string_lossy().contains(".tmp."),
                "completed writers must clean every unique temp file"
            );
        }
    }
}

#[test]
fn external_poison_invalidates_an_already_resident_hit_and_equal_put() {
    let dir = tmp_cache_dir();
    let hash = fixture_hash("resident-poison", b"semantic-contract");
    let mut resident = CompilationCache::open(&Default::default(), dir.clone());
    let mut divergent_writer = CompilationCache::open(&Default::default(), dir.clone());
    resident.put(&hash, b"first").unwrap();
    assert_eq!(resident.get(&hash).as_deref(), Some(b"first".as_slice()));

    assert!(matches!(
        divergent_writer.put(&hash, b"second"),
        Err(CompilationCacheWriteError::Integrity(_))
    ));
    // The original reader is still resident and has not yet seen the poison.
    // A third handle may evict every ordinary artifact in the meantime.
    CompilationCache::open_with_limits(dir, 0, 0, 0)
        .trim()
        .unwrap();
    assert!(resident.get(&hash).is_none());
    assert!(resident.resident.peek(hash.as_str()).is_none());
    assert!(matches!(
        resident.put(&hash, b"first"),
        Err(CompilationCacheWriteError::Integrity(_))
    ));
}

#[test]
fn corrupt_artifact_repairs_then_same_key_divergence_is_immutably_poisoned() {
    let dir = tmp_cache_dir();
    let hash = fixture_hash("same-key", b"semantic-contract");
    let functions = dir.join("functions");
    std::fs::create_dir_all(&functions).unwrap();
    let artifact_path = functions.join(format!("{hash}.bin"));
    std::fs::write(&artifact_path, b"truncated-poison").unwrap();

    let mut repair = CompilationCache::open(&Default::default(), dir.clone());
    repair.put(&hash, b"rebuilt-artifact").unwrap();
    let repaired = std::fs::read(&artifact_path).unwrap();
    assert_eq!(
        decode_cache_envelope(&hash, &repaired).unwrap().1,
        b"rebuilt-artifact"
    );

    let barrier = Arc::new(std::sync::Barrier::new(3));
    std::thread::scope(|scope| {
        for artifact in [b"writer-a".as_slice(), b"writer-b-complete".as_slice()] {
            let dir = dir.clone();
            let hash = hash.clone();
            let barrier = Arc::clone(&barrier);
            scope.spawn(move || {
                let mut cache = CompilationCache::open(&Default::default(), dir);
                barrier.wait();
                assert!(matches!(
                    cache.put(&hash, artifact),
                    Err(CompilationCacheWriteError::Integrity(_))
                ));
            });
        }
        barrier.wait();
    });
    let poison_path = functions.join(format!("{hash}.poison"));
    assert!(poison_path.is_file());
    assert!(matches!(
        decode_cache_envelope(&hash, &std::fs::read(&poison_path).unwrap()),
        Ok((CacheEnvelopeKind::Poison, _))
    ));
    let mut reopened = CompilationCache::open(&Default::default(), dir);
    assert!(reopened.get(&hash).is_none());
    assert!(matches!(
        reopened.put(&hash, b"rebuilt-artifact"),
        Err(CompilationCacheWriteError::Integrity(_))
    ));
}

#[test]
fn publication_and_residency_have_independent_limits() {
    let hash = fixture_hash("owned", b"oversize");
    for resident in [0, 4096] {
        for disk in [512, 4096] {
            let dir = tmp_cache_dir();
            let mut cache = CompilationCache::open_with_limits(dir.clone(), resident, 8, disk);
            for _ in 0..2 {
                let result = cache.put_owned(&hash, vec![0x5a; 1024]).unwrap();
                assert_eq!(result.is_some(), disk == 4096);
                assert_eq!(cache.artifact_path(&hash).unwrap().exists(), disk == 4096);
                assert_eq!(cache.resident.len(), usize::from(resident == 4096));
            }
            if disk == 4096 {
                std::fs::remove_dir_all(dir).unwrap();
            } else {
                assert!(
                    !dir.exists(),
                    "memory-only writes should leave the disk untouched"
                );
            }
        }
    }
}

#[test]
fn memory_only_oversized_same_key_divergence_persists_bounded_poison() {
    let dir = tmp_cache_dir();
    let hash = fixture_hash("memory-only", b"same-contract");
    let mut cache = CompilationCache::open_with_limits(dir.clone(), 4096, 8, 512);
    let first = vec![b'a'; 1024];
    let second = vec![b'b'; 1024];
    cache.put(&hash, &first).unwrap();
    assert!(!cache.artifact_path(&hash).unwrap().exists());
    assert!(matches!(
        cache.put(&hash, &second),
        Err(CompilationCacheWriteError::Integrity(_))
    ));
    let poison_path = cache.poison_path(&hash).unwrap();
    assert!(std::fs::metadata(&poison_path).unwrap().len() <= 512);

    let mut reopened = CompilationCache::open_with_limits(dir, 4096, 8, 512);
    assert!(reopened.get(&hash).is_none());
    assert!(matches!(
        reopened.put(&hash, &first),
        Err(CompilationCacheWriteError::Integrity(_))
    ));
}

#[test]
fn later_disk_publication_fences_an_older_memory_only_entry() {
    let dir = tmp_cache_dir();
    let matching_key = fixture_hash("later-publication", b"same body");
    let divergent_key = fixture_hash("later-publication", b"different body");
    let smaller_key = fixture_hash("later-publication", b"smaller body");
    let trimmed_key = fixture_hash("later-publication", b"trimmed body");
    let original = [b'a'; 1024];
    let divergent = [b'b'; 1024];
    let smaller = [b'c'; 64];
    let mut reader = CompilationCache::open_with_limits(dir.clone(), 8192, 8, 256);
    let mut other_reader = CompilationCache::open_with_limits(dir.clone(), 4096, 8, 256);
    let mut trimmer = CompilationCache::open_with_limits(dir.clone(), 0, 8, 0);
    let mut publisher = CompilationCache::open(&Default::default(), dir);

    reader.put(&matching_key, &original).unwrap();
    reader.put(&divergent_key, &original).unwrap();
    reader.put(&smaller_key, &original).unwrap();
    reader.put(&trimmed_key, &original).unwrap();
    other_reader.put(&divergent_key, &original).unwrap();
    assert_eq!(
        reader.get(&divergent_key).as_deref(),
        Some(original.as_slice())
    );
    publisher.put(&matching_key, &original).unwrap();
    publisher.put(&divergent_key, &divergent).unwrap();
    publisher.put(&smaller_key, &smaller).unwrap();
    publisher.put(&trimmed_key, &divergent).unwrap();

    assert_eq!(
        reader.get(&matching_key).as_deref(),
        Some(original.as_slice())
    );
    assert!(reader.get(&divergent_key).is_none());
    assert!(reader.get(&smaller_key).is_none());
    assert_eq!(
        reader.read_many(
            &[&matching_key, &smaller_key],
            <[u8]>::len,
            |range, read| { range.map(read).collect() }
        ),
        vec![Some(original.len()), None]
    );
    assert!(matches!(
        reader.put(&smaller_key, &smaller),
        Err(CompilationCacheWriteError::Integrity(_))
    ));
    assert!(publisher.get(&smaller_key).is_none());
    assert_eq!(
        publisher.get(&divergent_key).as_deref(),
        Some(divergent.as_slice())
    );
    assert!(matches!(
        other_reader.put(&divergent_key, &original),
        Err(CompilationCacheWriteError::Integrity(_))
    ));
    assert!(publisher.get(&divergent_key).is_none());

    assert!(reader.get(&trimmed_key).is_none());
    trimmer.trim().unwrap();
    assert!(!publisher.artifact_path(&trimmed_key).unwrap().exists());
    assert!(publisher.get(&trimmed_key).is_none());
    assert!(reader.get(&trimmed_key).is_none());
    assert!(matches!(
        reader.put(&trimmed_key, &original),
        Err(CompilationCacheWriteError::Unavailable(_))
    ));
    assert!(matches!(
        reader.put(&trimmed_key, &divergent),
        Err(CompilationCacheWriteError::Integrity(_))
    ));
    assert!(publisher.get(&trimmed_key).is_none());
}

#[test]
fn trimmed_publications_cannot_be_served_beside_a_republished_body() {
    let dir = tmp_cache_dir();
    let key = fixture_hash("trim-and-republish", b"same compilation key");
    let original = [b'a'; 64];
    let replacement = [b'b'; 64];
    let mut publisher = CompilationCache::open_with_limits(dir.clone(), 4096, 8, 4096);
    let mut reader = CompilationCache::open_with_limits(dir.clone(), 4096, 8, 4096);
    let mut peer = CompilationCache::open_with_limits(dir.clone(), 4096, 8, 4096);
    let mut trimmer = CompilationCache::open_with_limits(dir, 0, 8, 0);

    publisher.put(&key, &original).unwrap();
    assert_eq!(reader.get(&key).as_deref(), Some(original.as_slice()));
    trimmer.trim().unwrap();
    assert!(reader.get(&key).is_none());
    peer.put(&key, &replacement).unwrap();
    assert_eq!(peer.get(&key).as_deref(), Some(replacement.as_slice()));
    assert!(publisher.get(&key).is_none());
    assert_eq!(
        reader.read_many(&[&key], <[u8]>::len, |range, read| {
            range.map(read).collect()
        }),
        vec![None]
    );
    trimmer.trim().unwrap();
    assert!(peer.get(&key).is_none());
    assert!(matches!(
        publisher.put(&key, &original),
        Err(CompilationCacheWriteError::Unavailable(_))
    ));
    assert!(matches!(
        publisher.put(&key, &replacement),
        Err(CompilationCacheWriteError::Integrity(_))
    ));
}

#[test]
fn oversized_corrupt_disk_entry_does_not_block_recomputed_resident_payload() {
    for trailing in [false, true] {
        probe_recomputed_resident_payload_with_corrupt_disk_entry(trailing);
    }
}

fn probe_recomputed_resident_payload_with_corrupt_disk_entry(trailing: bool) {
    let dir = tmp_cache_dir();
    let key = fixture_hash("oversized-corrupt-entry", b"same-contract");
    let payload = [b'a'; 1024];
    let mut writer = CompilationCache::open(&Default::default(), dir.clone());
    writer.put(&key, &payload).unwrap();
    let path = writer.artifact_path(&key).unwrap();
    let mut corrupt = std::fs::read(&path).unwrap();
    if trailing {
        corrupt.push(0);
    } else {
        *corrupt.last_mut().unwrap() ^= 1;
    }
    std::fs::write(&path, &corrupt).unwrap();

    let mut cache = CompilationCache::open_with_limits(dir, 4096, 8, 256);
    assert!(cache.get(&key).is_none());
    cache.put(&key, &payload).unwrap();
    assert_eq!(cache.get(&key).as_deref(), Some(payload.as_slice()));
    assert_eq!(std::fs::read(path).unwrap(), corrupt);
    assert!(!cache.poison_path(&key).unwrap().exists());
}

#[test]
fn oversized_write_quarantines_verified_disk_hit_that_did_not_fit_in_memory() {
    let dir = tmp_cache_dir();
    let key = fixture_hash("unretained-disk-hit", b"same-contract");
    let control_key = fixture_hash("memory-budget-control", b"other-contract");
    let incumbent = [b'a'; 1024];
    let contender = [b'b'; 1025];
    let disk_limit = (cache_artifact_header_bytes() + incumbent.len()) as u64;
    let mut peer = CompilationCache::open_with_limits(dir.clone(), usize::MAX, 8, disk_limit);
    peer.put(&key, &incumbent).unwrap();
    let mut probe = CompilationCache::open_with_limits(dir.clone(), usize::MAX, 8, disk_limit);
    probe.store_memory_data(
        &control_key,
        CachedArtifact::from_published_payload(contender.to_vec()),
        ResidentBacking::Published,
    );
    let memory_limit = probe.stats().resident_bytes;
    assert_eq!(peer.get(&key).as_deref(), Some(incumbent.as_slice()));

    let mut cache = CompilationCache::open_with_limits(dir, memory_limit, 8, disk_limit);
    assert_eq!(cache.get(&key).as_deref(), Some(incumbent.as_slice()));
    assert_eq!(cache.stats().resident_entries, 0);
    assert!(matches!(
        cache.put(&key, &contender),
        Err(CompilationCacheWriteError::Integrity(_))
    ));
    assert!(cache.get(&key).is_none());
    assert!(peer.get(&key).is_none());
}

#[test]
fn durable_poison_falls_back_to_minimal_envelope_and_retires_ordinary_artifact() {
    let dir = tmp_cache_dir();
    let hash = fixture_hash("minimal-poison", b"same-contract");
    let artifact = b"a";
    let artifact_envelope = encode_cache_envelope(&hash, CacheEnvelopeKind::Artifact, artifact);
    let detailed_poison = encode_cache_envelope(
        &hash,
        CacheEnvelopeKind::Poison,
        &nondeterminism_poison_payload(artifact, b"b"),
    );
    let max_persistent_bytes = artifact_envelope.len() as u64;
    assert!(detailed_poison.len() as u64 > max_persistent_bytes);

    let mut cache = CompilationCache::open_with_limits(dir.clone(), 4096, 8, max_persistent_bytes);
    cache.put(&hash, artifact).unwrap();
    let artifact_path = cache.artifact_path(&hash).unwrap();
    assert!(artifact_path.is_file());
    assert!(matches!(
        cache.put(&hash, b"b"),
        Err(CompilationCacheWriteError::Integrity(_))
    ));
    assert!(!artifact_path.exists());
    let poison_path = cache.poison_path(&hash).unwrap();
    let poison = std::fs::read(&poison_path).unwrap();
    let (kind, payload) = decode_cache_envelope(&hash, &poison).unwrap();
    assert_eq!(kind, CacheEnvelopeKind::Poison);
    assert!(
        payload.is_empty(),
        "the bounded fallback marker is sufficient"
    );
    assert!(poison.len() as u64 <= max_persistent_bytes);

    let mut reopened = CompilationCache::open_with_limits(dir, 4096, 8, max_persistent_bytes);
    assert!(reopened.get(&hash).is_none());
    assert!(matches!(
        reopened.put(&hash, artifact),
        Err(CompilationCacheWriteError::Integrity(_))
    ));
}

#[test]
fn zero_payload_budget_still_quarantines_all_resident_handles() {
    let dir = tmp_cache_dir();
    let hash = fixture_hash("memory-only-zero-cap", b"same-contract");
    let mut cache = CompilationCache::open_with_limits(dir.clone(), 4096, 8, 0);
    let mut other = CompilationCache::open_with_limits(dir, 4096, 8, 0);
    other.put(&hash, b"first").unwrap();
    cache.put(&hash, b"first").unwrap();
    assert!(cache.get(&hash).is_some());

    let error = cache
        .put(&hash, b"second")
        .expect_err("known divergence must fail closed even without durable capacity");
    assert!(matches!(error, CompilationCacheWriteError::Integrity(_)));
    assert!(cache.get(&hash).is_none());
    assert!(cache.resident.peek(hash.as_str()).is_none());
    assert!(!cache.artifact_path(&hash).unwrap().exists());
    assert!(cache.poison_path(&hash).unwrap().is_file());
    assert!(other.get(&hash).is_none());
    assert!(matches!(
        other.put(&hash, b"first"),
        Err(CompilationCacheWriteError::Integrity(_))
    ));
}

#[test]
fn an_admission_budget_refusal_preserves_a_larger_immutable_incumbent() {
    let dir = tmp_cache_dir();
    let key = fixture_hash("mixed-budgets", b"same key");
    let mut writer = CompilationCache::open(&Default::default(), dir.clone());
    writer.put(&key, &[42; 1024]).unwrap();
    let mut limited = CompilationCache::open_with_limits(dir.clone(), 0, 8, 256);
    assert!(limited.get(&key).is_none());
    assert!(matches!(
        limited.put(&key, b"small"),
        Err(CompilationCacheWriteError::Unavailable(_))
    ));
    let mut reader = CompilationCache::open(&Default::default(), dir.clone());
    assert_eq!(reader.get(&key).as_deref(), Some([42; 1024].as_slice()));
    assert!(!reader.poison_path(&key).unwrap().exists());
    let mut resident = CompilationCache::open_with_limits(dir.clone(), 4096, 8, 256);
    assert!(matches!(
        resident.put(&key, &[43; 512]),
        Err(CompilationCacheWriteError::Unavailable(_))
    ));
    assert_eq!(resident.stats().resident_entries, 0);
    assert!(resident.get(&key).is_none());
    assert_eq!(reader.get(&key).as_deref(), Some([42; 1024].as_slice()));
    resident.put(&key, &[42; 1024]).unwrap();
    assert_eq!(resident.get(&key).as_deref(), Some([42; 1024].as_slice()));
    assert!(!resident.poison_path(&key).unwrap().exists());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn authenticated_envelope_cannot_be_replayed_under_a_different_key() {
    let dir = tmp_cache_dir();
    let key_a = fixture_hash("key-a", b"body");
    let key_b = fixture_hash("key-b", b"body");
    let functions = dir.join("functions");
    std::fs::create_dir_all(&functions).unwrap();
    std::fs::write(
        functions.join(format!("{key_b}.bin")),
        encode_cache_envelope(&key_a, CacheEnvelopeKind::Artifact, b"artifact"),
    )
    .unwrap();
    let mut cache = CompilationCache::open(&Default::default(), dir);
    assert!(cache.get(&key_b).is_none());
    assert!(cache.stats().telemetry.corruptions > 0);
}

#[test]
fn cache_directory_io_failure_is_typed_availability_not_integrity() {
    let cache_path = tmp_cache_dir();
    std::fs::write(&cache_path, b"not-a-directory").unwrap();
    let mut cache = CompilationCache::open(&Default::default(), cache_path);
    let hash = fixture_hash("unavailable", b"body");
    assert!(matches!(
        cache.put(&hash, b"artifact"),
        Err(CompilationCacheWriteError::Unavailable(_))
    ));
}

#[test]
fn invalid_hashes_cannot_escape_the_canonical_artifact_directory() {
    let dir = tmp_cache_dir();
    let mut cache = CompilationCache::open(&Default::default(), dir.clone());
    assert!(cache.get("../escape").is_none());
    let rejected = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = cache.put("../escape", b"artifact");
    }));
    assert!(rejected.is_err());
    assert!(!dir.join("escape.bin").exists());
}

fn set_mtime(path: &std::path::Path, time: SystemTime) {
    std::fs::OpenOptions::new()
        .write(true)
        .open(path)
        .and_then(|file| file.set_modified(time))
        .unwrap();
}

fn tracked_files(dir: &std::path::Path) -> Vec<(String, u64)> {
    let mut files = std::fs::read_dir(dir.join("functions"))
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .filter_map(|entry| {
                    let name = entry.file_name().into_string().ok()?;
                    (name.ends_with(".bin") || name.ends_with(".poison"))
                        .then(|| (name, entry.metadata().unwrap().len()))
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    files.sort();
    files
}

#[test]
fn memory_eviction_keeps_artifacts_on_disk() {
    let dir = tmp_cache_dir();
    let h1 = fixture_hash("fn_1", b"body 1");
    let h2 = fixture_hash("fn_2", b"body 2");
    let h3 = fixture_hash("fn_3", b"body 3");
    let mut probe =
        CompilationCache::open_with_memory_limit(&Default::default(), dir.clone(), usize::MAX);
    probe.store_memory_data(
        &h1,
        CachedArtifact::from_published_payload(b"1111".to_vec()),
        ResidentBacking::Published,
    );
    let entry_bytes = probe.stats().resident_bytes;
    assert!(entry_bytes > 4, "metadata participates in admission");
    let budget = 2 * entry_bytes;
    let mut cache = CompilationCache::open_with_memory_limit(&Default::default(), dir, budget);

    cache.put(&h1, b"1111").unwrap();
    cache.put(&h2, b"2222").unwrap();
    assert_eq!(cache.stats().resident_entries, 2);
    cache.put(&h3, b"3333").unwrap();
    assert!(cache.stats().resident_bytes <= budget);
    assert!(
        cache.resident.peek(h1.as_str()).is_none(),
        "evict the cold entry"
    );

    let before = cache.stats().telemetry.disk_hits;
    assert_eq!(cache.get(&h1).as_deref(), Some(b"1111".as_slice()));
    assert_eq!(cache.stats().telemetry.disk_hits, before + 1);
    assert!(cache.stats().resident_bytes <= budget);
}

#[test]
fn memory_cache_does_not_retain_oversized_artifacts() {
    let mut cache = make_cache_with_memory_limit(4);
    let hash = fixture_hash("large_func", b"body");

    cache.put(&hash, b"artifact-too-large").unwrap();
    assert_eq!(cache.stats().resident_bytes, 0);
    assert_eq!(
        cache.get(&hash).as_deref(),
        Some(b"artifact-too-large".as_slice())
    );
    assert_eq!(
        cache.stats().resident_bytes,
        0,
        "oversized disk hits must not be retained in memory"
    );
}

#[test]
fn resident_lru_scales_with_many_entries_and_bounded_residency() {
    const ENTRY_BYTES: usize = 1024;
    const RESIDENT_ENTRIES: usize = 128;
    const TOTAL_ENTRIES: usize = 20_000;

    let dir = tmp_cache_dir();
    let mut probe =
        CompilationCache::open_with_memory_limit(&Default::default(), dir.clone(), usize::MAX);
    let packed = vec![0x6b; ENTRY_BYTES];
    let mut reserved = Vec::with_capacity(2 * ENTRY_BYTES);
    reserved.extend_from_slice(&packed);
    let spare_bytes = reserved.capacity() - packed.capacity();
    probe.store_memory_data(
        &format!("{:064x}", 0),
        CachedArtifact::from_published_payload(packed),
        ResidentBacking::Published,
    );
    let entry_bytes = probe.stats().resident_bytes + spare_bytes;
    let artifact = CachedArtifact::from_published_payload(reserved);
    let mut cache = CompilationCache::open_with_memory_limit(
        &Default::default(),
        dir,
        entry_bytes * RESIDENT_ENTRIES,
    );
    let start = std::time::Instant::now();
    for index in 0..TOTAL_ENTRIES {
        cache.store_memory_data(
            &format!("{index:064x}"),
            artifact.clone(),
            ResidentBacking::Published,
        );
    }
    let elapsed = start.elapsed();

    assert_eq!(cache.resident.len(), RESIDENT_ENTRIES);
    assert_eq!(cache.stats().resident_bytes, entry_bytes * RESIDENT_ENTRIES);
    assert!(
        cache
            .resident
            .peek(format!("{:064x}", TOTAL_ENTRIES - 1).as_str())
            .is_some()
    );
    assert!(
        cache
            .resident
            .peek(format!("{:064x}", 0).as_str())
            .is_none()
    );
    eprintln!("resident LRU: {TOTAL_ENTRIES} insertions, {RESIDENT_ENTRIES} resident, {elapsed:?}");
    assert!(elapsed < std::time::Duration::from_secs(5));
}

#[test]
fn tiny_artifacts_cannot_hide_resident_key_and_quarantine_path_cost() {
    let mut cache = make_cache_with_memory_limit(64);
    let hash = fixture_hash("tiny", b"body");
    cache.put(&hash, b"x").unwrap();
    assert_eq!(
        cache.stats().resident_entries,
        0,
        "the 64-byte key alone exhausts the budget"
    );
    assert_eq!(cache.get(&hash).as_deref(), Some(b"x".as_slice()));
    assert_eq!(
        cache.stats().resident_bytes,
        0,
        "disk hits obey the same ownership budget"
    );
}

#[test]
fn tiny_artifacts_charge_long_quarantine_paths_before_retention() {
    let mut root = tmp_cache_dir();
    for _ in 0..16 {
        root.push("long-cache-component".repeat(7));
    }
    // Exercise memory admission without requiring the host filesystem to admit
    // this path length. The quarantine path alone exceeds the memory budget.
    assert!(root.as_os_str().as_encoded_bytes().len() > 1024);
    let mut cache = CompilationCache::open_with_memory_limit(&Default::default(), root, 1024);
    let hash = fixture_hash("path", b"body");
    cache.store_memory_data(
        &hash,
        CachedArtifact::from_published_payload(vec![1]),
        ResidentBacking::Published,
    );
    assert_eq!(cache.stats().resident_entries, 0);
    assert_eq!(cache.stats().resident_bytes, 0);
}

#[test]
fn artifacts_survive_reopening() {
    let dir = tmp_cache_dir();
    let h1 = fixture_hash("fn_a", b"body a");
    let h2 = fixture_hash("fn_b", b"body b");
    {
        let mut cache = CompilationCache::open(&Default::default(), dir.clone());
        cache.put(&h1, b"artifact a").unwrap();
        cache.put(&h2, b"artifact b").unwrap();
    }
    let mut reopened = CompilationCache::open(&Default::default(), dir);
    assert_eq!(reopened.get(&h1).as_deref(), Some(b"artifact a".as_slice()));
    assert_eq!(reopened.get(&h2).as_deref(), Some(b"artifact b".as_slice()));
    assert_eq!(reopened.stats().telemetry.disk_hits, 2);
}

#[test]
fn disk_hit_does_not_allocate_a_second_artifact_buffer() {
    let dir = tmp_cache_dir();
    let hash = fixture_hash("disk", b"large-artifact");
    let artifact = vec![0x5a; 2 * 1024 * 1024];
    CompilationCache::open(&Default::default(), dir.clone())
        .put(&hash, &artifact)
        .unwrap();
    let mut reopened = CompilationCache::open(&Default::default(), dir);

    let (hit, allocations) = count_thread_allocations(|| reopened.get(&hash));
    assert_eq!(hit.as_deref(), Some(artifact.as_slice()));
    assert_eq!(reopened.stats().telemetry.disk_hits, 1);
    assert!(
        allocations.bytes < 2 * artifact.len(),
        "disk admission allocated {} bytes for a {}-byte payload",
        allocations.bytes,
        artifact.len()
    );
}

#[test]
fn opening_a_cache_performs_no_io() {
    let dir = tmp_cache_dir();
    let mut cache = CompilationCache::open(&Default::default(), dir.clone());
    assert!(
        !dir.exists(),
        "open must not create, lock or scan the namespace"
    );
    assert!(cache.get(&fixture_hash("absent", b"body")).is_none());
    assert!(!dir.exists(), "a miss must not create the namespace");
}

#[test]
fn concurrent_identical_writers_publish_once_and_reuse() {
    const WRITERS: usize = 8;
    let dir = tmp_cache_dir();
    let hash = fixture_hash("shared", b"body");
    let barrier = Arc::new(std::sync::Barrier::new(WRITERS));
    let telemetry = std::thread::scope(|scope| {
        let handles = (0..WRITERS)
            .map(|_| {
                let dir = dir.clone();
                let hash = hash.clone();
                let barrier = Arc::clone(&barrier);
                scope.spawn(move || {
                    let mut cache = CompilationCache::open(&Default::default(), dir);
                    barrier.wait();
                    cache.put(&hash, b"same payload").unwrap();
                    cache.stats().telemetry
                })
            })
            .collect::<Vec<_>>();
        handles
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .collect::<Vec<_>>()
    });
    assert_eq!(telemetry.iter().map(|t| t.writes).sum::<u64>(), 1);
    assert_eq!(
        telemetry.iter().map(|t| t.reuses).sum::<u64>(),
        WRITERS as u64 - 1
    );
    assert_eq!(telemetry.iter().map(|t| t.corruptions).sum::<u64>(), 0);
    assert_eq!(tracked_files(&dir).len(), 1);
    let mut reader = CompilationCache::open(&Default::default(), dir);
    assert_eq!(
        reader.get(&hash).as_deref(),
        Some(b"same payload".as_slice())
    );
}

#[test]
fn a_held_trim_lock_never_blocks_reads_writes_or_other_trims() {
    let dir = tmp_cache_dir();
    std::fs::create_dir_all(&dir).unwrap();
    let held = File::create(dir.join(CACHE_TRIM_LOCK_FILE)).unwrap();
    held.lock().unwrap();

    let hash = fixture_hash("unlocked", b"body");
    let mut cache = CompilationCache::open(&Default::default(), dir.clone());
    cache.put(&hash, b"artifact").unwrap();
    let mut reader = CompilationCache::open(&Default::default(), dir.clone());
    assert_eq!(reader.get(&hash).as_deref(), Some(b"artifact".as_slice()));
    cache.trim().unwrap();
    assert_eq!(
        cache.stats().telemetry.trims,
        0,
        "a busy trim lock means another process is trimming"
    );
    assert!(!dir.join(CACHE_TRIM_STAMP_FILE).exists());

    held.unlock().unwrap();
    cache.trim().unwrap();
    assert_eq!(cache.stats().telemetry.trims, 1);
}

#[test]
fn trim_bounds_concurrent_writers_to_entry_and_byte_limits() {
    let dir = tmp_cache_dir();
    let sample_hash = fixture_hash("sample", b"body");
    let envelope_bytes =
        encode_cache_envelope(&sample_hash, CacheEnvelopeKind::Artifact, b"row-00").len() as u64;
    let max_entries = 3;
    let max_bytes = envelope_bytes * 2;
    std::thread::scope(|scope| {
        for index in 0..12 {
            let dir = dir.clone();
            scope.spawn(move || {
                let hash = fixture_hash(&format!("writer-{index}"), b"body");
                let mut cache =
                    CompilationCache::open_with_limits(dir, 4096, max_entries, max_bytes);
                cache
                    .put(&hash, format!("row-{index:02}").as_bytes())
                    .unwrap();
            });
        }
    });
    assert_eq!(
        tracked_files(&dir).len(),
        12,
        "writes are not bounded inline"
    );

    let mut trimmer = CompilationCache::open_with_limits(dir.clone(), 4096, max_entries, max_bytes);
    trimmer.trim().unwrap();
    let files = tracked_files(&dir);
    assert!(files.len() <= max_entries);
    assert!(files.iter().map(|(_, bytes)| bytes).sum::<u64>() <= max_bytes);
    assert_eq!(
        files.len(),
        2,
        "the byte limit binds before the entry limit"
    );
    assert_eq!(trimmer.stats().telemetry.evicted_entries, 10);
}

#[test]
fn trim_evicts_least_recently_used_files_and_hits_refresh_recency() {
    let dir = tmp_cache_dir();
    let cold = fixture_hash("cold", b"body");
    let hot = fixture_hash("hot", b"body");
    let newcomer = fixture_hash("new", b"body");
    let mut writer = CompilationCache::open_with_limits(dir.clone(), 4096, 2, 1 << 20);
    writer.put(&cold, b"c").unwrap();
    writer.put(&hot, b"h").unwrap();
    writer.put(&newcomer, b"n").unwrap();
    let now = SystemTime::now();
    let hour = std::time::Duration::from_secs(3600);
    set_mtime(&writer.artifact_path(&cold).unwrap(), now - 2 * hour);
    set_mtime(&writer.artifact_path(&hot).unwrap(), now - 3 * hour);

    // A fresh process hits `hot`; its stale recency is refreshed on use.
    let mut reader = CompilationCache::open(&Default::default(), dir.clone());
    assert!(reader.get(&hot).is_some());
    writer.trim().unwrap();

    assert!(!writer.artifact_path(&cold).unwrap().exists());
    assert!(writer.artifact_path(&hot).unwrap().exists());
    assert!(writer.artifact_path(&newcomer).unwrap().exists());
    assert_eq!(writer.stats().telemetry.evicted_entries, 1);
}

#[test]
fn trim_retires_only_identified_stale_producer_stages() {
    let dir = tmp_cache_dir();
    let hash = fixture_hash("tracked", b"body");
    let mut cache = CompilationCache::open(&Default::default(), dir.clone());
    cache.put(&hash, b"artifact").unwrap();
    let functions = dir.join("functions");
    let stale_temp = functions.join(format!(".{hash}.bin.tmp.1.1"));
    let live_temp = functions.join(format!(".{hash}.bin.tmp.1.2"));
    let untracked = functions.join("index.txt");
    for path in [&stale_temp, &live_temp, &untracked] {
        std::fs::write(path, b"x").unwrap();
    }
    set_mtime(
        &stale_temp,
        SystemTime::now() - CACHE_RECENCY_INTERVAL - std::time::Duration::from_secs(1),
    );

    cache.trim().unwrap();
    assert!(!stale_temp.exists());
    assert!(live_temp.exists(), "a live writer's staging file survives");
    assert!(untracked.exists());
    assert!(cache.artifact_path(&hash).unwrap().exists());
    let telemetry = cache.stats().telemetry;
    assert_eq!(telemetry.temp_files_retired, 1);
    assert_eq!(telemetry.evicted_entries, 0);
}

#[test]
fn capacity_trim_preserves_foreign_bytes_at_an_artifact_name() {
    let directory = tmp_cache_dir();
    let mut cache = CompilationCache::open(&Default::default(), directory.clone());
    let real = fixture_hash("real", b"body");
    cache.put(&real, b"compiled bytes").unwrap();
    let foreign = cache
        .artifact_path(&fixture_hash("foreign", b"body"))
        .unwrap();
    std::fs::write(&foreign, b"operator payload").unwrap();
    let mut trimmer = CompilationCache::open_with_limits(directory.clone(), 0, 0, 0);
    trimmer.trim().unwrap();
    assert!(!cache.artifact_path(&real).unwrap().exists());
    assert_eq!(std::fs::read(&foreign).unwrap(), b"operator payload");
    std::fs::remove_dir_all(&directory).unwrap();
}

#[test]
fn the_ledger_ends_only_unheld_namespaces_under_its_own_root() {
    let root = tmp_cache_dir();
    let mut managed = CompilationCache::open_backend_namespace_under(
        &molt_ir::backend_environment::BackendEnvironment::capture().unwrap(),
        &Default::default(),
        root.clone(),
    );
    let old = UNIX_EPOCH + Duration::from_secs(1_000_000);
    let hash = fixture_hash("sibling", b"namespace");
    let key = fixture_hash("body", b"source");
    // The formerly swept preimage outside the managed root stays intact. A
    // managed sibling that predates the ledger belongs to an earlier
    // namespace version: the ledger's birth ends it.
    let legacy = root.join(&hash);
    let current = root.join(&MANAGED_LAYOUT.directory).join(&hash);
    let explicit = root
        .join(&MANAGED_LAYOUT.directory)
        .join(fixture_hash("explicit", b"namespace"));
    for sibling in [&legacy, &current, &explicit] {
        let mut writer = CompilationCache::open(&Default::default(), sibling.clone());
        writer.put(&key, b"other producer").unwrap();
        writer.trim().unwrap();
        let tag = sibling.join(CACHEDIR_TAG_FILE);
        if sibling == &current {
            std::fs::write(&tag, MANAGED_LAYOUT.tag.as_bytes()).unwrap();
        }
        for member in [tag, sibling.join(CACHE_TRIM_STAMP_FILE)] {
            set_mtime(&member, old);
        }
    }
    managed.put(&key, b"current producer").unwrap();
    assert!(!managed.cache_dir.join(CACHE_TRIM_STAMP_FILE).exists());
    assert_eq!(
        managed.get(&key).as_deref(),
        Some(b"current producer".as_slice())
    );
    assert_eq!(
        CompilationCache::open(&Default::default(), legacy.clone())
            .get(&key)
            .as_deref(),
        Some(b"other producer".as_slice())
    );
    assert!(!current.exists());
    assert_eq!(
        CompilationCache::open(&Default::default(), explicit)
            .get(&key)
            .as_deref(),
        Some(b"other producer".as_slice())
    );
    std::fs::remove_dir_all(&root).unwrap();
}

fn shared_namespace(root: &Path, label: &[u8], budget_bytes: u64) -> CompilationCache {
    let mut identity = CompilationCacheKey::new(b"molt-test-shared-namespace");
    identity.field(b"label", label);
    let mut cache = CompilationCache::open_shared_backend_namespace(
        &Default::default(),
        &Default::default(),
        Some(root.to_path_buf()),
        identity,
    )
    .expect("explicit root");
    cache.max_persistent_bytes = budget_bytes;
    cache
}

/// Every new backend image opens a new namespace; before the ledger nothing
/// ended the old ones (molt-linux grew from 15 GB to 37 GB in one day).
#[test]
fn a_new_namespace_ends_the_least_recently_used_idle_one() {
    let root = tmp_cache_dir();
    let budget = 2 * (cache_artifact_header_bytes() as u64 + 6);
    let key = fixture_hash("key", b"body");
    let seed = |label: &[u8]| {
        let mut cache = shared_namespace(&root, label, budget);
        cache.put(&key, b"active").unwrap();
        cache.cache_dir.clone()
    };
    let first = seed(b"first image");
    let second = seed(b"second image");
    assert!(
        first.exists() && second.exists(),
        "unspent grants must return at close"
    );
    let layout = first.parent().unwrap();
    let now = unix_seconds(SystemTime::now());
    // Renew at controlled times so a name sort cannot stand in for LRU.
    let (cold, hot) = if first < second {
        (&second, &first)
    } else {
        (&first, &second)
    };
    ledger::renew(layout, namespace_name(hot), now + 7200).unwrap();
    let mut third = shared_namespace(&root, b"third image", budget);
    third.put(&key, b"third").unwrap();
    assert!(hot.exists());
    assert!(!cold.exists());
    assert_eq!(third.stats().telemetry.evicted_namespaces, 1);
    assert_eq!(third.get(&key).as_deref(), Some(b"third".as_slice()));
    // Idle retirement also runs with spare capacity. A lease still wins.
    let later = shared_namespace(&root, b"later image", budget * 2);
    ledger::insert(
        layout,
        &later.cache_dir,
        later.max_entries,
        &mut CacheStaging::default(),
        now + 7201 + ledger::IDLE.as_secs(),
    )
    .unwrap();
    assert!(!hot.exists());
    assert!(third.cache_dir.exists());
    drop(third);
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn a_held_namespace_is_never_the_victim() {
    let envelope = cache_artifact_header_bytes() as u64 + 6;
    for (budget, entries) in [(envelope, 100), (4 * envelope, 2)] {
        let root = tmp_cache_dir();
        let key = fixture_hash("key", b"body");
        let mut live = shared_namespace(&root, b"live build", budget);
        live.max_entries = entries;
        live.put(&key, b"live").unwrap();
        let mut next = shared_namespace(&root, b"next build", budget);
        next.max_entries = entries;
        for label in [b"first", b"later"] {
            let rejected = fixture_hash("key", label);
            let Err(CompilationCacheWriteError::Unavailable(diagnostic)) =
                next.put(&rejected, label)
            else {
                panic!("a full root with only live namespaces refuses every write");
            };
            assert!(diagnostic.contains("is full"), "{diagnostic}");
            assert!(next.get(&rejected).is_none());
            assert_eq!(next.stats().resident_bytes, 0);
        }
        assert!(next.put(&key, &[0; 1024]).is_err());
        assert_eq!(next.stats().resident_entries, 0);
        assert_eq!(std::fs::read_dir(&next.functions_dir).unwrap().count(), 0);
        assert_eq!(live.get(&key).as_deref(), Some(b"live".as_slice()));
        drop((live, next));
        // The refusal expires with its consumer.
        let mut reopened = shared_namespace(&root, b"next build", budget);
        reopened.max_entries = entries;
        reopened.put(&key, b"fits").unwrap();
        drop(reopened);
        std::fs::remove_dir_all(&root).unwrap();
    }
}

#[test]
fn managed_writes_never_adopt_an_existing_untagged_namespace() {
    let root = tmp_cache_dir();
    let mut cache = CompilationCache::open_backend_namespace_under(
        &molt_ir::backend_environment::BackendEnvironment::capture().unwrap(),
        &Default::default(),
        root.clone(),
    );
    std::fs::create_dir_all(&cache.functions_dir).unwrap();
    let foreign = cache.functions_dir.join("operator-data");
    std::fs::write(&foreign, b"preserve").unwrap();
    let key = fixture_hash("key", b"body");
    assert!(cache.get(&key).is_none());
    assert!(matches!(
        cache.put(&key, b"value"),
        Err(CompilationCacheWriteError::Unavailable(_))
    ));
    assert!(!cache.cache_dir.join(CACHEDIR_TAG_FILE).exists());
    assert!(!cache.cache_dir.join(CACHE_TRIM_LOCK_FILE).exists());
    assert_eq!(std::fs::read(&foreign).unwrap(), b"preserve");
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn simultaneous_first_writers_share_one_complete_namespace() {
    let root = tmp_cache_dir();
    let start = std::sync::Barrier::new(4);
    std::thread::scope(|scope| {
        for index in 0..4u8 {
            let root = &root;
            let start = &start;
            scope.spawn(move || {
                let mut writer = CompilationCache::open_backend_namespace_under(
                    &molt_ir::backend_environment::BackendEnvironment::capture().unwrap(),
                    &Default::default(),
                    root.clone(),
                );
                let key = fixture_hash("parallel", &[index]);
                start.wait();
                writer.put(&key, &[index]).unwrap();
            });
        }
    });
    let mut reader = CompilationCache::open_backend_namespace_under(
        &molt_ir::backend_environment::BackendEnvironment::capture().unwrap(),
        &Default::default(),
        root.clone(),
    );
    for index in 0..4u8 {
        assert_eq!(
            reader.get(&fixture_hash("parallel", &[index])).as_deref(),
            Some([index].as_slice())
        );
    }
    assert_eq!(
        std::fs::read_dir(reader.cache_dir.parent().unwrap())
            .unwrap()
            .filter(|entry| entry.as_ref().unwrap().file_type().unwrap().is_dir())
            .count(),
        1
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn staged_namespace_cannot_replace_an_empty_foreign_directory() {
    let root = tmp_cache_dir();
    let cache = CompilationCache::open_backend_namespace_under(
        &molt_ir::backend_environment::BackendEnvironment::capture().unwrap(),
        &Default::default(),
        root.clone(),
    );
    std::fs::create_dir_all(&cache.cache_dir).unwrap();
    publish_managed_namespace(
        &mut CacheStaging::default(),
        cache.cache_dir.parent().unwrap(),
        &cache.cache_dir,
    )
    .unwrap();
    assert_eq!(std::fs::read_dir(&cache.cache_dir).unwrap().count(), 0);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn managed_activation_does_not_recreate_or_follow_replaced_lock() {
    let root = tmp_cache_dir();
    let mut cache = CompilationCache::open_backend_namespace_under(
        &molt_ir::backend_environment::BackendEnvironment::capture().unwrap(),
        &Default::default(),
        root.clone(),
    );
    cache.activate_managed(true).unwrap();
    let lock = cache.cache_dir.join(CACHE_TRIM_LOCK_FILE);
    drop(cache);
    std::fs::remove_file(&lock).unwrap();
    let mut peer = CompilationCache::open_backend_namespace_under(
        &molt_ir::backend_environment::BackendEnvironment::capture().unwrap(),
        &Default::default(),
        root.clone(),
    );
    assert!(peer.activate_managed(true).is_err());
    assert!(!lock.exists());
    #[cfg(unix)]
    {
        let absent = root.join("outside-the-namespace");
        std::os::unix::fs::symlink(&absent, &lock).unwrap();
        assert!(peer.activate_managed(true).is_err());
        assert!(!absent.exists());
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn namespace_reactivation_obeys_the_eviction_lock() {
    let root = tmp_cache_dir();
    let key = fixture_hash("key", b"body");
    let mut writer = CompilationCache::open_backend_namespace_under(
        &molt_ir::backend_environment::BackendEnvironment::capture().unwrap(),
        &Default::default(),
        root.clone(),
    );
    writer.put(&key, b"value").unwrap();
    let (lock, _) = open_regular_member(
        &writer.cache_dir.join(CACHE_TRIM_LOCK_FILE),
        MemberAccess::Update,
    )
    .unwrap();
    assert!(matches!(
        lock.try_lock(),
        Err(std::fs::TryLockError::WouldBlock)
    ));
    drop(writer);
    lock.try_lock().unwrap();
    let mut reader = CompilationCache::open_backend_namespace_under(
        &molt_ir::backend_environment::BackendEnvironment::capture().unwrap(),
        &Default::default(),
        root.clone(),
    );
    assert!(reader.get(&key).is_none());
    drop(lock);
    assert_eq!(reader.get(&key).as_deref(), Some(b"value".as_slice()));
    drop(reader);
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn torn_artifacts_read_as_misses_and_are_retired() {
    let dir = tmp_cache_dir();
    let hash = fixture_hash("torn", b"body");
    let mut writer = CompilationCache::open(&Default::default(), dir.clone());
    writer.put(&hash, b"complete artifact").unwrap();
    let path = writer.artifact_path(&hash).unwrap();
    let envelope = std::fs::read(&path).unwrap();
    std::fs::write(&path, &envelope[..envelope.len() - 1]).unwrap();

    let mut reader = CompilationCache::open(&Default::default(), dir);
    assert!(reader.get(&hash).is_none());
    assert_eq!(reader.stats().telemetry.corruptions, 1);
    assert!(!path.exists());
    reader.put(&hash, b"complete artifact").unwrap();
    assert_eq!(reader.stats().telemetry.writes, 1);
}

#[test]
fn bounded_read_rejects_an_oversized_file_before_decode() {
    let dir = tmp_cache_dir();
    let hash = fixture_hash("oversized", b"artifact");
    let max_bytes = 512;
    let mut cache = CompilationCache::open_with_limits(dir.clone(), 4096, 8, max_bytes);
    let functions = dir.join("functions");
    std::fs::create_dir_all(&functions).unwrap();
    let artifact = functions.join(format!("{hash}.bin"));
    File::create(&artifact)
        .unwrap()
        .set_len(max_bytes + 1)
        .unwrap();

    assert!(cache.get(&hash).is_none());
    assert_eq!(cache.stats().telemetry.corruptions, 0);
    assert!(artifact.is_file());
    assert!(matches!(
        cache.put(&hash, b"repaired"),
        Err(CompilationCacheWriteError::Unavailable(_))
    ));
    let mut admitted = CompilationCache::open(&Default::default(), dir);
    assert!(admitted.get(&hash).is_none());
    assert_eq!(admitted.stats().telemetry.corruptions, 1);
    assert!(!artifact.exists());
    cache.put(&hash, b"repaired").unwrap();
    assert_eq!(cache.get(&hash).as_deref(), Some(b"repaired".as_slice()));
}
