//! Source catalogue in the application lease's existing registry header.
//! The leaf decoder holds logical rows. The compiler that owns the runtime
//! layout turns them into the single packed registry used by later phases.

use serde::{Deserialize, Deserializer};
use std::marker::PhantomData;

use super::ModuleRegistryIR;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModuleRegistryCatalog {
    pub schema: u32,
    pub registry_digest: String,
    pub roots_fingerprint: u64,
    pub manifest_fingerprint: u64,
    pub catalog_rows: Vec<ModuleRegistryCatalogRow>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModuleRegistryCatalogRow {
    pub name: String,
    pub init_symbol: Option<String>,
    pub parent: Option<u32>,
    pub alias_target: Option<u32>,
    pub kind: u8,
    pub flags: u8,
    pub runtime_root: Option<u8>,
    pub origin: String,
    pub portions: Vec<String>,
    pub globals: Vec<String>,
    pub static_cells: Option<u32>,
    /// `IdentityMask` words: the builtins the module's global loads always
    /// find, from the lowering plan (`ProgramLoweringModule::builtins`).
    #[serde(default)]
    pub builtins: [u64; 4],
}

/// The compiler's packing authority at the input boundary. The IR library
/// must not acquire a dependency on the runtime's concrete storage codec.
pub trait RegistryCatalogPacker {
    type Error: std::fmt::Display;

    fn pack(catalog: ModuleRegistryCatalog) -> Result<ModuleRegistryIR, Self::Error>;
}

pub(crate) struct NoRegistryPacker;

pub(crate) struct RegistryRequiresCompiler;

impl std::fmt::Display for RegistryRequiresCompiler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("logical module registry requires admission by the compiler")
    }
}

impl RegistryCatalogPacker for NoRegistryPacker {
    type Error = RegistryRequiresCompiler;

    fn pack(_: ModuleRegistryCatalog) -> Result<ModuleRegistryIR, Self::Error> {
        Err(RegistryRequiresCompiler)
    }
}

pub(crate) struct ReadCatalog<P>(ModuleRegistryIR, PhantomData<P>);

impl<'de, P: RegistryCatalogPacker> Deserialize<'de> for ReadCatalog<P> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let catalog = ModuleRegistryCatalog::deserialize(deserializer)?;
        let registry = P::pack(catalog).map_err(serde::de::Error::custom)?;
        Ok(Self(registry, PhantomData))
    }
}

pub(crate) struct AmbiguousRegistryInput;

impl std::fmt::Display for AmbiguousRegistryInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("an IR header cannot carry both module_registry and module_catalog")
    }
}

pub(crate) fn admit_single_registry<P>(
    packed: Option<ModuleRegistryIR>,
    catalog: Option<ReadCatalog<P>>,
) -> Result<Option<ModuleRegistryIR>, AmbiguousRegistryInput> {
    match (packed, catalog) {
        (Some(_), Some(_)) => Err(AmbiguousRegistryInput),
        (Some(registry), None) => Ok(Some(registry)),
        (None, Some(catalog)) => Ok(Some(catalog.0)),
        (None, None) => Ok(None),
    }
}
