//! Execution identity for persistent compiler products.
//!
//! Admission receipts name how a tool was built. A persistent optimization
//! instead depends on the host images that execute it. Keep filesystem tokens
//! for custody checks and use their verified contents for cache identity.
//! Linux GNU and macOS can establish the loaded images; other hosts keep the
//! per-installation identity.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

#[cfg(all(target_os = "linux", target_env = "gnu"))]
mod linux;
#[cfg(all(target_os = "linux", target_env = "gnu"))]
use linux as platform;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
use macos as platform;

pub struct LoadedBackendProduct {
    identity: [u8; 32],
    #[cfg(any(target_os = "macos", all(target_os = "linux", target_env = "gnu")))]
    observation: platform::Images,
}

impl LoadedBackendProduct {
    pub fn identity(&self) -> &[u8; 32] {
        &self.identity
    }

    pub fn still_current(&self) -> bool {
        #[cfg(any(target_os = "macos", all(target_os = "linux", target_env = "gnu")))]
        return self.observation.still_current();
        #[cfg(not(any(target_os = "macos", all(target_os = "linux", target_env = "gnu"))))]
        false
    }

    pub fn worker_observation(&self) -> Option<[u8; 32]> {
        #[cfg(any(target_os = "macos", all(target_os = "linux", target_env = "gnu")))]
        return Some(self.observation.token());
        #[cfg(not(any(target_os = "macos", all(target_os = "linux", target_env = "gnu"))))]
        None
    }

    pub fn matches_executable(&self, executable: &std::path::Path) -> bool {
        #[cfg(any(target_os = "macos", all(target_os = "linux", target_env = "gnu")))]
        return self.observation.matches_executable(executable);
        #[cfg(not(any(target_os = "macos", all(target_os = "linux", target_env = "gnu"))))]
        {
            let _ = executable;
            false
        }
    }
}

static PRODUCT: OnceLock<Option<LoadedBackendProduct>> = OnceLock::new();

/// Reuse the digest during the process lifetime. Recheck the observation at
/// the operation boundary before returning a persistent content identity.
#[derive(Debug)]
pub struct RevokedBackendProduct;

pub fn loaded_product() -> Result<Option<&'static LoadedBackendProduct>, RevokedBackendProduct> {
    #[cfg(any(target_os = "macos", all(target_os = "linux", target_env = "gnu")))]
    {
        let product =
            PRODUCT.get_or_init(|| platform::Images::capture().ok()?.verify_content().ok());
        if product
            .as_ref()
            .is_some_and(|product| !product.still_current())
        {
            return Err(RevokedBackendProduct);
        }
        Ok(product.as_ref())
    }
    #[cfg(not(any(target_os = "macos", all(target_os = "linux", target_env = "gnu"))))]
    Ok(PRODUCT.get_or_init(|| None).as_ref())
}

static CONSTITUENT_CACHE_OWNED_BY_PARENT: AtomicBool = AtomicBool::new(false);

/// A proved constituent's persistent cache belongs to its parent. Letting its
/// nested passes open the legacy namespace could admit a different product.
pub fn use_parent_constituent_cache() {
    CONSTITUENT_CACHE_OWNED_BY_PARENT.store(true, Ordering::Release);
}

pub fn parent_owns_constituent_cache() -> bool {
    CONSTITUENT_CACHE_OWNED_BY_PARENT.load(Ordering::Acquire)
}

pub fn loaded_image_observation() -> Option<[u8; 32]> {
    #[cfg(any(target_os = "macos", all(target_os = "linux", target_env = "gnu")))]
    return platform::Images::capture()
        .ok()
        .map(|images| images.token());
    #[cfg(not(any(target_os = "macos", all(target_os = "linux", target_env = "gnu"))))]
    None
}
