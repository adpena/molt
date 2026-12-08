//! Execution identity for persistent compiler products.
//!
//! Admission receipts name how a tool was built. A persistent optimization
//! instead depends on the host images that execute it. Keep filesystem tokens
//! for custody checks and use their verified contents for cache identity.
//! Linux GNU and macOS can establish the loaded images; other hosts keep the
//! per-installation identity.

use std::sync::{Arc, OnceLock};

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

/// The identity of the images used by one backend service or invocation.
/// The parent retains cache custody when it supplies a proved worker image.
#[derive(Default)]
pub struct BackendProductContext {
    observed: OnceLock<Result<Arc<LoadedBackendProduct>, ProductRefusal>>,
    cache_ownership: ConstituentCacheOwnership,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum ConstituentCacheOwnership {
    #[default]
    Backend,
    Parent,
}

enum ProductRefusal {
    #[cfg(any(target_os = "macos", all(target_os = "linux", target_env = "gnu")))]
    Observation(std::io::Error),
    #[cfg(not(any(target_os = "macos", all(target_os = "linux", target_env = "gnu"))))]
    InstallationOnly,
}

/// An admitted image must still be the one the compiler is executing.
#[derive(Debug)]
pub struct RevokedBackendProduct {
    pub reason: &'static str,
}

impl std::fmt::Display for RevokedBackendProduct {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "the executing backend's identity was revoked: {}",
            self.reason
        )
    }
}

impl BackendProductContext {
    pub fn new(cache_ownership: ConstituentCacheOwnership) -> Self {
        Self {
            cache_ownership,
            ..Self::default()
        }
    }

    fn product(&self) -> &Result<Arc<LoadedBackendProduct>, ProductRefusal> {
        self.observed.get_or_init(|| {
            #[cfg(any(target_os = "macos", all(target_os = "linux", target_env = "gnu")))]
            return platform::Images::capture()
                .and_then(platform::Images::verify_content)
                .map(Arc::new)
                .map_err(ProductRefusal::Observation);
            #[cfg(not(any(target_os = "macos", all(target_os = "linux", target_env = "gnu"))))]
            Err(ProductRefusal::InstallationOnly)
        })
    }

    pub fn loaded(&self) -> Result<Option<Arc<LoadedBackendProduct>>, RevokedBackendProduct> {
        let Ok(product) = self.product() else {
            return Ok(None);
        };
        #[cfg(any(target_os = "macos", all(target_os = "linux", target_env = "gnu")))]
        product
            .observation
            .current()
            .map_err(|reason| RevokedBackendProduct { reason })?;
        Ok(Some(Arc::clone(product)))
    }

    pub fn observation_refusal(&self) -> Option<&std::io::Error> {
        #[cfg(any(target_os = "macos", all(target_os = "linux", target_env = "gnu")))]
        if let Err(ProductRefusal::Observation(error)) = self.product() {
            return Some(error);
        }
        None
    }

    pub fn cache_ownership(&self) -> ConstituentCacheOwnership {
        self.cache_ownership
    }
}

pub fn loaded_image_observation() -> Option<[u8; 32]> {
    #[cfg(any(target_os = "macos", all(target_os = "linux", target_env = "gnu")))]
    return platform::Images::capture()
        .ok()
        .map(|images| images.token());
    #[cfg(not(any(target_os = "macos", all(target_os = "linux", target_env = "gnu"))))]
    None
}
