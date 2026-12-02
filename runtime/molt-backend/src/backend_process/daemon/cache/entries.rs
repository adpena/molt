use std::sync::Arc;

use super::shared::DaemonCache;
use crate::backend_process::origin::DaemonCacheEntry;
use crate::backend_process::protocol::DaemonCacheKey;

pub(crate) fn insert_daemon_cache_entries(
    cache: &DaemonCache,
    cache_key: Option<&Arc<DaemonCacheKey>>,
    function_cache_key: Option<&Arc<DaemonCacheKey>>,
    entry: Arc<DaemonCacheEntry>,
) {
    cache.insert_artifact(cache_key, function_cache_key, entry);
}
