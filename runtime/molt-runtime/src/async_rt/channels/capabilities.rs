use crate::BuiltinExc;
use crate::vfs::caps::MountCapability;
use molt_codegen_abi::HOST_PLATFORM;

use crate::audit::{AuditArgs, audit_capability_decision};
use crate::{PyToken, runtime_state};
use molt_runtime_core::host_capabilities_generated::{
    CapabilityId, DEFAULT_CAPABILITY_TIER, HostExecutionTarget, MAXIMUM_BUILTIN_CAPABILITY_TIER,
    OperationId, RuntimeCapabilityTier,
};

#[derive(Clone, Debug, Eq, PartialEq)]
struct ExternalCapability(Box<str>);

#[derive(Clone, Copy)]
pub(crate) enum CapabilityName<'name> {
    Known(CapabilityId),
    External(&'name str),
}

impl<'name> CapabilityName<'name> {
    fn from_name(name: &'name str) -> Self {
        CapabilityId::from_name(name).map_or(Self::External(name), Self::Known)
    }

    pub(crate) fn from_mount(grant: MountCapability) -> Self {
        Self::from_name(grant.token())
    }

    fn spelling(self) -> &'name str {
        match self {
            Self::Known(capability) => capability.as_str(),
            Self::External(name) => name,
        }
    }

    fn minimum_tier(self) -> Option<RuntimeCapabilityTier> {
        match self {
            Self::Known(capability) => capability.minimum_tier(),
            Self::External(_) => None,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct CapabilityGrants {
    known: u128,
    external: Box<[ExternalCapability]>,
    pub(crate) explicit_maximum_tier: bool,
}

impl CapabilityGrants {
    fn contains_known(&self, capability: CapabilityId) -> bool {
        self.known & capability.bit() != 0
    }

    fn contains(&self, capability: CapabilityName<'_>) -> bool {
        match capability {
            CapabilityName::Known(id) => self.contains_known(id),
            CapabilityName::External(name) => self
                .external
                .binary_search_by(|grant| grant.0.as_bytes().cmp(name.as_bytes()))
                .is_ok(),
        }
    }

    pub(crate) fn names<'a>(&'a self) -> impl Iterator<Item = &'a str> {
        CapabilityId::ALL
            .into_iter()
            .filter(move |&capability| self.contains_known(capability))
            .map(|capability| -> &'a str { capability.as_str() })
            .chain(self.external.iter().map(|grant| grant.0.as_ref()))
    }
}

fn load_capabilities() -> CapabilityGrants {
    let selected = std::env::var("MOLT_CAPABILITY_TIER")
        .ok()
        .map(|name| RuntimeCapabilityTier::from_name(&name.trim().to_ascii_lowercase()));
    let explicit_maximum_tier = selected == Some(Some(MAXIMUM_BUILTIN_CAPABILITY_TIER));
    // A missing setting uses the default. An invalid setting contributes no tier grants.
    let tier = selected.unwrap_or(Some(DEFAULT_CAPABILITY_TIER));
    let mut known = tier
        .into_iter()
        .flat_map(RuntimeCapabilityTier::grants)
        .fold(0, |mask, grant| mask | grant.bit());
    let mut external = Vec::new();
    let caps = std::env::var("MOLT_CAPABILITIES").unwrap_or_default();
    for cap in caps.split(',').map(str::trim).filter(|cap| !cap.is_empty()) {
        match CapabilityName::from_name(cap) {
            CapabilityName::Known(capability) => known |= capability.bit(),
            CapabilityName::External(name) => external.push(ExternalCapability(name.into())),
        }
    }
    external.sort_unstable_by(|left, right| left.0.as_bytes().cmp(right.0.as_bytes()));
    external.dedup();
    CapabilityGrants {
        known,
        external: external.into_boxed_slice(),
        explicit_maximum_tier,
    }
}

#[derive(Clone)]
pub(crate) enum ConfiguredExecutionTarget {
    Known(HostExecutionTarget),
    Unrecognized(Box<str>),
}

impl ConfiguredExecutionTarget {
    fn from_name(name: String) -> Self {
        match HostExecutionTarget::from_name(&name) {
            Some(target) => Self::Known(target),
            None => Self::Unrecognized(name.into_boxed_str()),
        }
    }

    fn label(&self) -> &str {
        match self {
            Self::Known(target) => target.as_str(),
            Self::Unrecognized(name) => name,
        }
    }
}

fn load_execution_target() -> ConfiguredExecutionTarget {
    if !cfg!(target_arch = "wasm32") {
        return ConfiguredExecutionTarget::Known(HostExecutionTarget::Native);
    }
    std::env::var("MOLT_EXECUTION_TARGET").map_or(
        ConfiguredExecutionTarget::Known(HostExecutionTarget::Wasi),
        |target| ConfiguredExecutionTarget::from_name(target.trim().to_ascii_lowercase()),
    )
}

/// Freeze target selection together with the grant set before bootstrap can
/// admit operations, including hash-secret entropy during class construction.
pub(crate) fn freeze_capabilities(py: &PyToken<'_>) {
    let state = runtime_state(py);
    assert!(state.capabilities.set(load_capabilities()).is_ok());
    assert!(state.execution_target.set(load_execution_target()).is_ok());
}

fn grants<'a>(py: &'a PyToken<'_>) -> &'a CapabilityGrants {
    runtime_state(py)
        .capabilities
        .get()
        .expect("runtime grants must be frozen before use")
}

pub(crate) fn is_trusted(py: &PyToken<'_>) -> bool {
    grants(py).explicit_maximum_tier
}

pub(crate) fn has_capability(py: &PyToken<'_>, capability: CapabilityId) -> bool {
    grants(py).contains_known(capability)
}

pub(crate) fn has_named_capability(py: &PyToken<'_>, name: &str) -> bool {
    grants(py).contains(CapabilityName::from_name(name))
}

/// Capability platform coordinates describe the guest runtime, independently
/// of its deployment target. All wasm32 hosts share the existing WASI platform
/// contract; native coordinates retain Rust's OS names (macos, windows, linux).
#[inline]
fn operation_platform() -> &'static str {
    #[cfg(target_arch = "wasm32")]
    {
        molt_runtime_platform::env_support::sys_platform_str()
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        std::env::consts::OS
    }
}

#[inline]
pub(crate) fn operation_supported_here(_py: &PyToken<'_>, operation: OperationId) -> bool {
    let target = runtime_state(_py)
        .execution_target
        .get()
        .expect("runtime execution target must be frozen before use");
    let ConfiguredExecutionTarget::Known(execution) = target else {
        return false;
    };
    let python = crate::object::ops_sys::runtime_target_python_info(runtime_state(_py));
    operation.supports_target(*execution, HOST_PLATFORM.os, HOST_PLATFORM.arch, python)
}

fn operation_capabilities(
    operation: OperationId,
    adapter: impl Iterator<Item = CapabilityName<'static>>,
) -> impl Iterator<Item = CapabilityName<'static>> {
    operation
        .required_capabilities()
        .iter()
        .copied()
        .map(CapabilityName::Known)
        .chain(adapter)
}

fn operation_grants_allowed(
    py: &PyToken<'_>,
    operation: OperationId,
    args: AuditArgs,
    extra_capabilities: impl Iterator<Item = CapabilityName<'static>>,
) -> bool {
    let grants = grants(py);
    let mut all_allowed = true;
    for capability in operation_capabilities(operation, extra_capabilities) {
        let allowed = grants.contains(capability);
        audit_capability_decision(
            operation.as_str(),
            capability.spelling(),
            args.clone(),
            allowed,
        );
        all_allowed &= allowed;
    }
    all_allowed
}

/// Evaluate and audit one generated host operation against its target cell and exact grants.
pub(crate) fn operation_allowed(
    _py: &PyToken<'_>,
    operation: OperationId,
    args: AuditArgs,
) -> bool {
    operation_supported_here(_py, operation)
        && operation_grants_allowed(_py, operation, args, std::iter::empty())
}

/// Require a named operation through the generated identifier authority.
pub(crate) fn require_named_operation<T: crate::builtins::exceptions::ExceptionSentinel>(
    _py: &PyToken<'_>,
    name: &str,
    args: AuditArgs,
) -> Result<(), T> {
    let Some(operation) = OperationId::from_name(name) else {
        return Err(crate::raise_exception::<T>(
            _py,
            BuiltinExc::ValueError,
            &format!("unknown host operation '{name}'"),
        ));
    };
    require_operation(_py, operation, args)
}

/// Require one generated host operation, preserving every denied grant in
/// the diagnostic and the same operation/capability pair in the audit stream.
pub(crate) fn require_operation<T: crate::builtins::exceptions::ExceptionSentinel>(
    _py: &PyToken<'_>,
    operation: OperationId,
    args: AuditArgs,
) -> Result<(), T> {
    require_operation_with_capabilities(_py, operation, args, std::iter::empty())
}

/// Require an operation and the selected adapter's additional grants together.
/// Adapter requirements are ordered, distinct and disjoint from the generated
/// base requirements; the adapter owns that mapping, not a second grant checker.
/// The capability iterator can be revisited when formatting a denial.
pub(crate) fn require_operation_with_capabilities<
    T: crate::builtins::exceptions::ExceptionSentinel,
>(
    _py: &PyToken<'_>,
    operation: OperationId,
    args: AuditArgs,
    extra_capabilities: impl Iterator<Item = CapabilityName<'static>> + Clone,
) -> Result<(), T> {
    let target = runtime_state(_py)
        .execution_target
        .get()
        .expect("runtime execution target must be frozen before use");
    if !operation_supported_here(_py, operation) {
        let target = target.label();
        let platform = operation_platform();
        let architecture = std::env::consts::ARCH;
        return Err(crate::raise_exception::<T>(
            _py,
            BuiltinExc::RuntimeError,
            &format!(
                "operation '{}' is unavailable for target={target}, platform={platform}, architecture={architecture}",
                operation.as_str()
            ),
        ));
    }
    if operation_grants_allowed(_py, operation, args, extra_capabilities.clone()) {
        return Ok(());
    }
    let grants = grants(_py);
    let missing = operation_capabilities(operation, extra_capabilities)
        .filter(|&capability| !grants.contains(capability))
        .map(CapabilityName::spelling)
        .collect::<Vec<_>>()
        .join(", ");
    Err(crate::raise_exception::<T>(
        _py,
        BuiltinExc::PermissionError,
        &format!(
            "missing [{missing}] capabilities for '{}'",
            operation.as_str()
        ),
    ))
}

/// Suggest the minimum tier or env var needed to grant a missing capability.
/// Raise a PermissionError with an actionable message including the
/// capability name and a finite generated tier suggestion.
pub(crate) fn raise_capability_denied<T: crate::builtins::exceptions::ExceptionSentinel>(
    _py: &crate::concurrency::PyToken<'_>,
    capability: CapabilityId,
) -> T {
    let cap = capability.as_str();
    let hint = capability_hint(CapabilityName::Known(capability));
    crate::raise_exception::<T>(
        _py,
        BuiltinExc::PermissionError,
        &format!("missing '{cap}' capability. {hint}"),
    )
}

/// Suggest the minimum tier or env var needed to grant a missing capability.
pub(crate) fn capability_fix_hint(name: &str) -> String {
    capability_hint(CapabilityName::from_name(name))
}

fn capability_hint(capability: CapabilityName<'_>) -> String {
    let name = capability.spelling();
    if let Some(tier) = capability.minimum_tier() {
        return format!(
            "Grant MOLT_CAPABILITIES={name} or select MOLT_CAPABILITY_TIER={}",
            tier.as_str(),
        );
    }
    format!("Grant MOLT_CAPABILITIES={name}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use molt_codegen_abi::{Architecture, OperatingSystem};
    use molt_obj_model::python_version_generated::DEFAULT_TARGET_PYTHON_VERSION;

    #[test]
    fn current_runtime_platform_admits_portable_operations() {
        let ConfiguredExecutionTarget::Known(target) = load_execution_target() else {
            panic!("portable operation test requires an admitted host target");
        };
        assert!(OperationId::IoOpenReadwrite.supports_target(
            target,
            HOST_PLATFORM.os,
            HOST_PLATFORM.arch,
            DEFAULT_TARGET_PYTHON_VERSION,
        ));
        if cfg!(target_arch = "wasm32") {
            assert_eq!(
                operation_platform(),
                molt_runtime_platform::env_support::sys_platform_str()
            );
            assert!(!OperationId::ThreadSpawnShared.supports_target(
                target,
                HOST_PLATFORM.os,
                HOST_PLATFORM.arch,
                DEFAULT_TARGET_PYTHON_VERSION,
            ));
        }
    }

    #[test]
    fn generated_operation_target_gates_apply_to_boolean_checks() {
        let version = DEFAULT_TARGET_PYTHON_VERSION;
        let native = HostExecutionTarget::Native;
        let arch = Architecture::X86_64;
        let linux = OperatingSystem::Linux;
        assert!(OperationId::SelectPoll.supports_target(
            native,
            OperatingSystem::Windows,
            arch,
            version
        ));
        assert!(OperationId::SelectEpoll.supports_target(native, linux, arch, version));
        assert!(!OperationId::SelectEpoll.supports_target(
            HostExecutionTarget::Browser,
            linux,
            arch,
            version
        ));
        assert!(matches!(
            ConfiguredExecutionTarget::from_name("unknown".to_owned()),
            ConfiguredExecutionTarget::Unrecognized(_)
        ));
        let unsupported = molt_obj_model::python_version::PythonVersionInfo {
            minor: 16,
            ..version
        };
        assert!(!OperationId::SelectPoll.supports_target(native, linux, arch, unsupported));
    }
}
