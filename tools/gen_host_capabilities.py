#!/usr/bin/env python3
"""Generate host-capability profiles and runtime tiers from one authority."""

from __future__ import annotations

import re
import sys
import tomllib
from dataclasses import dataclass
from pathlib import Path
from collections.abc import Iterable
from typing import cast

_REPO_ROOT = Path(__file__).resolve().parents[1]
if str(_REPO_ROOT) not in sys.path:
    sys.path.insert(0, str(_REPO_ROOT))

from tools.import_file import bind_repository_imports  # noqa: E402

bind_repository_imports(__file__)

from tools.generator_io import (  # noqa: E402
    generator_main,
    ruff_format_source,
    rustfmt_source,
)
from molt.cli.build_output_layout import _DEPLOY_PROFILE_CHOICES  # noqa: E402
from molt.release_matrix import RELEASE_TARGETS, SUPPORTED_CPYTHON_VERSIONS  # noqa: E402
from molt.target_python_policy import TARGET_PYTHON_FEATURES  # noqa: E402
from molt.target_python import (  # noqa: E402
    _DEFAULT_TARGET_PYTHON_VERSION,
    _SUPPORTED_TARGET_PYTHON_VERSIONS,
    TargetPythonVersion,
    python_version_header_dir,
)
from molt.wasi_sysroot import WASI_TARGET_INCLUDE_DIRS  # noqa: E402


ROOT = Path(__file__).resolve().parents[1]
SOURCE = ROOT / "runtime" / "host_capabilities.toml"
OUT_PYTHON = ROOT / "src" / "molt" / "_host_capabilities_generated.py"
OUT_RUST = (
    ROOT / "runtime" / "molt-runtime-core" / "src" / "host_capabilities_generated.rs"
)
OUT_RUST_PYTHON = ROOT / "runtime/molt-obj-model/src/python_version_generated.rs"
# One C version header per target; a build includes the one for its target.
# The runtime is not built per target and takes the default (HF-1170).
OUT_C_PYTHON = {
    target: python_version_header_dir(ROOT, target) / "_molt_python_version.generated.h"
    for target in (*_SUPPORTED_TARGET_PYTHON_VERSIONS, None)
}
OUT_JAVASCRIPT = ROOT / "wasm" / "host_capabilities_generated.js"
OUT_MARKDOWN = (
    ROOT / "docs" / "spec" / "areas" / "security" / "host_capabilities.generated.md"
)
OUTPUTS = (
    OUT_PYTHON,
    OUT_RUST,
    OUT_RUST_PYTHON,
    *OUT_C_PYTHON.values(),
    OUT_JAVASCRIPT,
    OUT_MARKDOWN,
)

EXECUTION_TARGETS = frozenset(("native", *_DEPLOY_PROFILE_CHOICES))
WASI_RUST_TARGET = WASI_TARGET_INCLUDE_DIRS[0]
TARGET_PLATFORMS = frozenset(
    {str(target["platform"]) for target in RELEASE_TARGETS} | {"wasi"}
)
TARGET_ARCHITECTURES = frozenset(
    {
        *(str(target["rust_target"]).split("-", 1)[0] for target in RELEASE_TARGETS),
        WASI_RUST_TARGET.split("-", 1)[0],
    }
)
TARGET_PYTHON_VERSIONS = frozenset(SUPPORTED_CPYTHON_VERSIONS)

_NAME_RE = re.compile(r"^[a-z][a-z0-9_-]*$")
_TOKEN_RE = re.compile(r"^[a-z0-9][a-z0-9._-]*$")


class SchemaError(ValueError):
    """The checked-in host-capability authority is inconsistent."""


@dataclass(frozen=True)
class GrantFamily:
    name: str
    description: str
    grants: tuple[str, ...]


@dataclass(frozen=True)
class Tier(GrantFamily):
    inherits: tuple[str, ...]
    effective_grants: tuple[str, ...]


@dataclass(frozen=True)
class Operation:
    name: str
    capabilities: tuple[str, ...]
    targets: tuple[str, ...]
    platforms: tuple[str, ...]
    architectures: tuple[str, ...]
    python_versions: tuple[str, ...]


@dataclass(frozen=True)
class Schema:
    default_tier: str
    explicit_policy_tier: str
    maximum_builtin_tier: str
    profiles: tuple[GrantFamily, ...]
    tiers: tuple[Tier, ...]
    capabilities: tuple[str, ...]
    operations: tuple[Operation, ...]


def _rows(value: object, context: str) -> list[dict[str, object]]:
    if not isinstance(value, list) or not value:
        raise SchemaError(f"{context} must be a non-empty array of tables")
    if not all(isinstance(row, dict) for row in value):
        raise SchemaError(f"{context} rows must be tables")
    return cast(list[dict[str, object]], value)


def _name(value: object, context: str) -> str:
    if not isinstance(value, str) or _NAME_RE.fullmatch(value) is None:
        raise SchemaError(f"{context} must be a lowercase identifier")
    return value


def _token(value: object, context: str) -> str:
    if not isinstance(value, str) or _TOKEN_RE.fullmatch(value) is None:
        raise SchemaError(f"{context} must be a lowercase dotted identifier")
    return value


def _projection_name(value: str) -> str:
    return re.sub(r"[^A-Za-z0-9]+", "_", value).strip("_").upper()


def _rust_variant(value: str) -> str:
    return "".join(part.capitalize() for part in re.split(r"[^A-Za-z0-9]+", value))


def _validate_projection_names(values: Iterable[str], context: str) -> None:
    source = tuple(values)
    constant_names = [_projection_name(value) for value in source]
    rust_variants = [_rust_variant(value) for value in source]
    if len(constant_names) != len(set(constant_names)):
        raise SchemaError(f"{context} identifiers collide after constant projection")
    if len(rust_variants) != len(set(rust_variants)):
        raise SchemaError(f"{context} identifiers collide after Rust projection")


def _description(value: object, context: str) -> str:
    if not isinstance(value, str) or not value.strip():
        raise SchemaError(f"{context} must be a non-empty string")
    return value


def _strings(value: object, context: str, *, tokens: bool) -> tuple[str, ...]:
    if not isinstance(value, list) or not all(isinstance(item, str) for item in value):
        raise SchemaError(f"{context} must be an array of strings")
    result = tuple(cast(str, item) for item in value)
    if len(result) != len(set(result)):
        raise SchemaError(f"{context} entries must be unique")
    if tokens:
        invalid = [item for item in result if _TOKEN_RE.fullmatch(item) is None]
        if invalid:
            raise SchemaError(
                f"{context} contains invalid capability tokens: {invalid!r}"
            )
    return result


def _validate_vocabulary(
    values: tuple[str, ...], vocabulary: frozenset[str], context: str
) -> None:
    unknown = sorted(set(values) - vocabulary)
    if unknown:
        raise SchemaError(
            f"{context} contains unsupported values {unknown!r}; "
            f"expected members of {sorted(vocabulary)!r}"
        )


def _family(row: dict[str, object], context: str) -> GrantFamily:
    if set(row) != {"name", "description", "grants"}:
        raise SchemaError(f"{context} keys must be exactly name, description, grants")
    name = _name(row["name"], f"{context}.name")
    return GrantFamily(
        name=name,
        description=_description(row["description"], f"{context}.{name}.description"),
        grants=_strings(row["grants"], f"{context}.{name}.grants", tokens=True),
    )


def load_schema(path: Path = SOURCE) -> Schema:
    data = tomllib.loads(path.read_text(encoding="utf-8"))
    expected_keys = {
        "schema_version",
        "default_tier",
        "explicit_policy_tier",
        "maximum_builtin_tier",
        "profile",
        "tier",
        "operation",
    }
    if set(data) != expected_keys:
        raise SchemaError(f"top-level keys must be exactly {sorted(expected_keys)!r}")
    if data["schema_version"] != 1:
        raise SchemaError("host-capability authority schema_version must be 1")

    profiles = tuple(
        _family(row, f"profile[{index}]")
        for index, row in enumerate(_rows(data["profile"], "profile"))
    )
    profile_names = [profile.name for profile in profiles]
    if len(profile_names) != len(set(profile_names)):
        raise SchemaError("profile names must be unique")

    raw_tiers = _rows(data["tier"], "tier")
    tier_names: list[str] = []
    tier_rows: list[tuple[GrantFamily, tuple[str, ...]]] = []
    for index, row in enumerate(raw_tiers):
        if set(row) != {"name", "description", "inherits", "grants"}:
            raise SchemaError(
                f"tier[{index}] keys must be exactly name, description, inherits, grants"
            )
        family = GrantFamily(
            name=_name(row["name"], f"tier[{index}].name"),
            description=_description(row["description"], f"tier[{index}].description"),
            grants=_strings(row["grants"], f"tier[{index}].grants", tokens=True),
        )
        inherits = _strings(row["inherits"], f"tier[{index}].inherits", tokens=False)
        if family.name in tier_names:
            raise SchemaError(f"duplicate tier name {family.name!r}")
        unknown_or_forward = [name for name in inherits if name not in tier_names]
        if unknown_or_forward:
            raise SchemaError(
                f"tier {family.name!r} must inherit only earlier tiers: "
                f"{unknown_or_forward!r}"
            )
        tier_names.append(family.name)
        tier_rows.append((family, inherits))

    effective_by_name: dict[str, tuple[str, ...]] = {}
    tiers: list[Tier] = []
    for family, inherits in tier_rows:
        effective = tuple(
            dict.fromkeys(
                grant
                for inherited in inherits
                for grant in effective_by_name[inherited]
            )
        )
        effective = tuple(dict.fromkeys([*effective, *family.grants]))
        effective_by_name[family.name] = effective
        tiers.append(
            Tier(
                name=family.name,
                description=family.description,
                grants=family.grants,
                inherits=inherits,
                effective_grants=effective,
            )
        )

    default_tier = _name(data["default_tier"], "default_tier")
    explicit_policy_tier = _name(data["explicit_policy_tier"], "explicit_policy_tier")
    maximum_builtin_tier = _name(data["maximum_builtin_tier"], "maximum_builtin_tier")
    for context, tier in (
        ("default_tier", default_tier),
        ("explicit_policy_tier", explicit_policy_tier),
        ("maximum_builtin_tier", maximum_builtin_tier),
    ):
        if tier not in effective_by_name:
            raise SchemaError(f"{context} references unknown tier {tier!r}")
    if effective_by_name[explicit_policy_tier]:
        raise SchemaError("explicit_policy_tier must grant no ambient capabilities")

    operations: list[Operation] = []
    operations_by_name: dict[str, Operation] = {}
    for index, row in enumerate(_rows(data["operation"], "operation")):
        required_keys = {"name"}
        optional_keys = {"targets", "platforms", "architectures", "python_versions"}
        requirement_keys = set(row) & {"capabilities", "requires"}
        if (
            not required_keys <= set(row)
            or len(requirement_keys) != 1
            or set(row) - required_keys - optional_keys - requirement_keys
        ):
            raise SchemaError(
                f"operation[{index}] keys must be name, exactly one of "
                "capabilities/requires, and optional "
                "targets/platforms/architectures/python_versions"
            )
        name = _token(row["name"], f"operation[{index}].name")
        requirement_key = next(iter(requirement_keys))
        requirements = _strings(
            row[requirement_key],
            f"operation[{index}].{requirement_key}",
            tokens=True,
        )
        if not requirements:
            raise SchemaError(f"operation[{index}].{requirement_key} must not be empty")
        components: tuple[Operation, ...] = ()
        if requirement_key == "requires":
            unknown_or_forward = [
                required
                for required in requirements
                if required not in operations_by_name
            ]
            if unknown_or_forward:
                raise SchemaError(
                    f"operation {name!r} must require only earlier operations: "
                    f"{unknown_or_forward!r}"
                )
            components = tuple(
                operations_by_name[required] for required in requirements
            )
            capabilities = tuple(
                dict.fromkeys(
                    capability
                    for component in components
                    for capability in component.capabilities
                )
            )
        else:
            capabilities = requirements
        targets = _strings(
            row.get("targets", []), f"operation[{index}].targets", tokens=True
        )
        platforms = _strings(
            row.get("platforms", []), f"operation[{index}].platforms", tokens=True
        )
        architectures = _strings(
            row.get("architectures", []),
            f"operation[{index}].architectures",
            tokens=True,
        )
        python_versions = _strings(
            row.get("python_versions", []),
            f"operation[{index}].python_versions",
            tokens=True,
        )
        _validate_vocabulary(targets, EXECUTION_TARGETS, f"operation[{index}].targets")
        _validate_vocabulary(
            platforms, TARGET_PLATFORMS, f"operation[{index}].platforms"
        )
        _validate_vocabulary(
            architectures,
            TARGET_ARCHITECTURES,
            f"operation[{index}].architectures",
        )
        _validate_vocabulary(
            python_versions,
            TARGET_PYTHON_VERSIONS,
            f"operation[{index}].python_versions",
        )
        if name in operations_by_name:
            raise SchemaError(f"duplicate operation name {name!r}")
        dimensions = {
            "targets": targets,
            "platforms": platforms,
            "architectures": architectures,
            "python_versions": python_versions,
        }
        for dimension, values in dimensions.items():
            constraints = [
                values,
                *(getattr(component, dimension) for component in components),
            ]
            bounded = [constraint for constraint in constraints if constraint]
            if bounded:
                admitted = set(bounded[0]).intersection(*bounded[1:])
                if not admitted:
                    raise SchemaError(
                        f"operation {name!r} has no shared {dimension} across its requirements"
                    )
                dimensions[dimension] = tuple(
                    value for value in bounded[0] if value in admitted
                )
        operation = Operation(
            name,
            capabilities,
            dimensions["targets"],
            dimensions["platforms"],
            dimensions["architectures"],
            dimensions["python_versions"],
        )
        operations.append(operation)
        operations_by_name[name] = operation

    capabilities = tuple(
        sorted(
            {
                *(grant for profile in profiles for grant in profile.grants),
                *(grant for tier in tiers for grant in tier.effective_grants),
                *(
                    capability
                    for operation in operations
                    for capability in operation.capabilities
                ),
            }
        )
    )
    _validate_projection_names(capabilities, "capability")
    _validate_projection_names(operations_by_name, "operation")
    missing_from_maximum = sorted(
        set(capabilities) - set(effective_by_name[maximum_builtin_tier])
    )
    if missing_from_maximum:
        raise SchemaError(
            f"maximum_builtin_tier omits built-in capabilities: {missing_from_maximum!r}"
        )

    return Schema(
        default_tier,
        explicit_policy_tier,
        maximum_builtin_tier,
        profiles,
        tuple(tiers),
        capabilities,
        tuple(operations),
    )


def render_python(schema: Schema) -> str:
    lines = [
        "# @generated by tools/gen_host_capabilities.py from\n",
        "# runtime/host_capabilities.toml. DO NOT EDIT.\n",
        '"""Built-in host-capability profiles and runtime tiers."""\n\n',
        "from __future__ import annotations\n\n",
        "from enum import StrEnum\n",
        "from types import MappingProxyType\n",
        "from typing import Final, Mapping\n\n",
        "class CapabilityId(StrEnum):\n",
    ]
    lines.extend(
        f"    {_projection_name(capability)} = {capability!r}\n"
        for capability in schema.capabilities
    )
    lines.extend(["\n", "class OperationId(StrEnum):\n"])
    lines.extend(
        f"    {_projection_name(operation.name)} = {operation.name!r}\n"
        for operation in schema.operations
    )
    lines.extend(
        [
            "\n",
            "OPERATION_CAPABILITIES: Final[Mapping[OperationId, tuple[CapabilityId, ...]]] = MappingProxyType({\n",
        ]
    )
    for operation in schema.operations:
        capabilities = ", ".join(
            f"CapabilityId.{_projection_name(capability)}"
            for capability in operation.capabilities
        )
        if len(operation.capabilities) == 1:
            capabilities += ","
        lines.append(
            f"    OperationId.{_projection_name(operation.name)}: ({capabilities}),\n"
        )
    lines.extend(
        [
            "})\n",
            "OPERATION_TARGETS: Final[Mapping[OperationId, tuple[str, ...]]] = MappingProxyType({\n",
        ]
    )
    for operation in schema.operations:
        if operation.targets:
            lines.append(
                f"    OperationId.{_projection_name(operation.name)}: "
                f"{operation.targets!r},\n"
            )
    lines.extend(
        [
            "})\n",
            "OPERATION_PLATFORMS: Final[Mapping[OperationId, tuple[str, ...]]] = MappingProxyType({\n",
        ]
    )
    for operation in schema.operations:
        if operation.platforms:
            lines.append(
                f"    OperationId.{_projection_name(operation.name)}: "
                f"{operation.platforms!r},\n"
            )
    lines.extend(
        [
            "})\n",
            "OPERATION_ARCHITECTURES: Final[Mapping[OperationId, tuple[str, ...]]] = MappingProxyType({\n",
        ]
    )
    for operation in schema.operations:
        if operation.architectures:
            lines.append(
                f"    OperationId.{_projection_name(operation.name)}: "
                f"{operation.architectures!r},\n"
            )
    lines.extend(
        [
            "})\n",
            "OPERATION_PYTHON_VERSIONS: Final[Mapping[OperationId, tuple[str, ...]]] = MappingProxyType({\n",
        ]
    )
    for operation in schema.operations:
        if operation.python_versions:
            lines.append(
                f"    OperationId.{_projection_name(operation.name)}: "
                f"{operation.python_versions!r},\n"
            )
    lines.extend(
        [
            "})\n\n",
            f"SUPPORTED_EXECUTION_TARGETS: Final = {tuple(sorted(EXECUTION_TARGETS))!r}\n",
            f"SUPPORTED_TARGET_PLATFORMS: Final = {tuple(sorted(TARGET_PLATFORMS))!r}\n",
            f"SUPPORTED_TARGET_ARCHITECTURES: Final = {tuple(sorted(TARGET_ARCHITECTURES))!r}\n",
            f"SUPPORTED_TARGET_PYTHON_VERSIONS: Final = {tuple(sorted(TARGET_PYTHON_VERSIONS))!r}\n",
            f"DEFAULT_CAPABILITY_TIER: Final = {schema.default_tier!r}\n",
            f"EXPLICIT_CAPABILITY_TIER: Final = {schema.explicit_policy_tier!r}\n",
            f"MAXIMUM_BUILTIN_CAPABILITY_TIER: Final = {schema.maximum_builtin_tier!r}\n",
            "CAPABILITY_PROFILES: Final[Mapping[str, tuple[str, ...]]] = MappingProxyType({\n",
        ]
    )
    for profile in schema.profiles:
        lines.append(f"    {profile.name!r}: {profile.grants!r},\n")
    lines.append("})\n\n")
    lines.append(
        "CAPABILITY_TIERS: Final[Mapping[str, tuple[str, ...]]] = MappingProxyType({\n"
    )
    for tier in schema.tiers:
        lines.append(f"    {tier.name!r}: {tier.effective_grants!r},\n")
    lines.extend(
        [
            "})\n\n",
            "def capabilities_for_operation(operation: OperationId) -> tuple[CapabilityId, ...]:\n",
            '    """Return the exact built-in capabilities required by an operation."""\n',
            "    return OPERATION_CAPABILITIES[operation]\n\n",
            "def operation_supports_target(\n",
            "    operation: OperationId, *, target: str, platform: str, architecture: str, python_version: str\n",
            ") -> bool:\n",
            '    """Return whether an operation is declared for one target cell."""\n',
            "    if target not in SUPPORTED_EXECUTION_TARGETS:\n",
            "        return False\n",
            "    if platform not in SUPPORTED_TARGET_PLATFORMS:\n",
            "        return False\n",
            "    if architecture not in SUPPORTED_TARGET_ARCHITECTURES:\n",
            "        return False\n",
            "    if python_version not in SUPPORTED_TARGET_PYTHON_VERSIONS:\n",
            "        return False\n",
            "    targets = OPERATION_TARGETS.get(operation, ())\n",
            "    platforms = OPERATION_PLATFORMS.get(operation, ())\n",
            "    architectures = OPERATION_ARCHITECTURES.get(operation, ())\n",
            "    python_versions = OPERATION_PYTHON_VERSIONS.get(operation, ())\n",
            "    return (not targets or target in targets) and (\n",
            "        not platforms or platform in platforms\n",
            "    ) and (not architectures or architecture in architectures) and (\n",
            "        not python_versions or python_version in python_versions\n",
            "    )\n\n",
            "def capabilities_for_tier(name: str) -> tuple[str, ...] | None:\n",
            '    """Return flattened grants, or ``None`` for an unknown tier."""\n',
            "    return CAPABILITY_TIERS.get(name.strip().casefold())\n",
        ]
    )
    return "".join(lines)


def _rust_string(value: str) -> str:
    return '"' + value.replace("\\", "\\\\").replace('"', '\\"') + '"'


_RELEASE_LEVELS = {
    "alpha": ("Alpha", 0xA, "a"),
    "beta": ("Beta", 0xB, "b"),
    "candidate": ("Candidate", 0xC, "rc"),
    "final": ("Final", 0xF, ""),
}


def _version_display(target: TargetPythonVersion) -> str:
    _, _, suffix = _RELEASE_LEVELS[target.release]
    display = f"{target.major}.{target.minor}.{target.micro}"
    return f"{display}{suffix}{target.serial}" if suffix else display


def render_rust_python_policy() -> str:
    target = _DEFAULT_TARGET_PYTHON_VERSION
    release, _, _ = _RELEASE_LEVELS[target.release]
    variants = "".join(
        f"    {variant} = {value:#x},\n"
        for variant, value, _ in _RELEASE_LEVELS.values()
    )
    decode = "".join(
        f'            b"{name}" => Some(Self::{variant}),\n'
        for name, (variant, _, _) in _RELEASE_LEVELS.items()
    )
    names = "".join(
        f'            Self::{variant} => "{name}",\n'
        for name, (variant, _, _) in _RELEASE_LEVELS.items()
    )
    suffixes = "".join(
        f"            Self::{variant} => "
        + (f'Some("{suffix}")' if suffix else "None")
        + ",\n"
        for variant, _, suffix in _RELEASE_LEVELS.values()
    )
    features = ", ".join(
        f"({major}, {minor})"
        for major, minor in (
            version.split(".") for version in sorted(TARGET_PYTHON_VERSIONS)
        )
    )
    display = _version_display(_DEFAULT_TARGET_PYTHON_VERSION)
    feature_variants = "".join(
        f"    /// {row.meaning}\n    {_rust_variant(row.feature.value)},\n"
        for row in TARGET_PYTHON_FEATURES
    )
    feature_firsts = "".join(
        f"        TargetPythonFeature::{_rust_variant(row.feature.value)} => "
        f"({row.first.split('.')[0]}, {row.first.split('.')[1]}),\n"
        for row in TARGET_PYTHON_FEATURES
    )
    return (
        "// @generated by tools/gen_host_capabilities.py. DO NOT EDIT.\n"
        "//! Admitted Python versions and provisional default from the canonical target owner.\n\n"
        "#[repr(u8)]\n#[derive(Clone, Copy, Debug, Eq, PartialEq)]\n"
        f"pub enum PythonReleaseLevel {{\n{variants}}}\n\n"
        "impl PythonReleaseLevel {\n"
        "    /// Decode the existing Python startup boundary.\n"
        "    pub fn from_name(name: &[u8]) -> Option<Self> {\n        match name {\n"
        f"{decode}            _ => None,\n        }}\n    }}\n"
        "    pub const fn as_str(self) -> &'static str {\n        match self {\n"
        f"{names}        }}\n    }}\n"
        "    pub const fn version_suffix(self) -> Option<&'static str> {\n        match self {\n"
        f"{suffixes}        }}\n    }}\n}}\n\n"
        "#[repr(C)]\n#[derive(Clone, Copy, Debug, Eq, PartialEq)]\n"
        "pub struct PythonVersionInfo {\n"
        "    pub major: i64,\n"
        "    pub minor: i64,\n"
        "    pub micro: i64,\n"
        "    pub releaselevel: PythonReleaseLevel,\n"
        "    pub serial: i64,\n"
        "}\n\n"
        "pub const DEFAULT_TARGET_PYTHON_VERSION: PythonVersionInfo = PythonVersionInfo {\n"
        f"    major: {target.major}, minor: {target.minor}, micro: {target.micro},\n"
        f"    releaselevel: PythonReleaseLevel::{release}, serial: {target.serial},\n"
        "};\n"
        f"pub const SUPPORTED_TARGET_PYTHON_VERSIONS: [(i64, i64); {len(TARGET_PYTHON_VERSIONS)}] = [{features}];\n"
        f'pub const DEFAULT_CPYTHON_VERSION_CSTR: &core::ffi::CStr = c"{display} (Molt runtime)";\n\n'
        "/// The version feature table (`src/molt/target_python_policy.py`).\n"
        "#[derive(Clone, Copy, Debug, Eq, PartialEq)]\n"
        f"pub enum TargetPythonFeature {{\n{feature_variants}}}\n\n"
        "/// Whether target `major.minor` has `feature`: it is the feature's\n"
        "/// first target or a later one.\n"
        "pub const fn target_has(major: i64, minor: i64, feature: TargetPythonFeature) -> bool {\n"
        "    let (first_major, first_minor) = match feature {\n"
        f"{feature_firsts}    }};\n"
        "    major > first_major || (major == first_major && minor >= first_minor)\n"
        "}\n\n"
        "impl PythonVersionInfo {\n"
        "    pub const fn has(self, feature: TargetPythonFeature) -> bool {\n"
        "        target_has(self.major, self.minor, feature)\n"
        "    }\n"
        "}\n"
    )


def render_c_python_policy(target: TargetPythonVersion) -> str:
    _, level, _ = _RELEASE_LEVELS[target.release]
    return (
        "/* @generated by tools/gen_host_capabilities.py. DO NOT EDIT. */\n"
        "#ifndef MOLT_PYTHON_VERSION_H\n#define MOLT_PYTHON_VERSION_H\n\n"
        f"#define PY_MAJOR_VERSION {target.major}\n"
        f"#define PY_MINOR_VERSION {target.minor}\n"
        f"#define PY_MICRO_VERSION {target.micro}\n"
        f"#define PY_RELEASE_LEVEL {level:#x}\n"
        f"#define PY_RELEASE_SERIAL {target.serial}\n"
        "#define PY_VERSION_HEX ((PY_MAJOR_VERSION << 24) | (PY_MINOR_VERSION << 16) | "
        "(PY_MICRO_VERSION << 8) | (PY_RELEASE_LEVEL << 4) | PY_RELEASE_SERIAL)\n"
        f'#define PY_VERSION "{_version_display(target)}"\n\n'
        "#endif /* MOLT_PYTHON_VERSION_H */\n"
    )


def _rust_target_policy(schema: Schema) -> tuple[list[str], list[str]]:
    deployments = {target: 1 << i for i, target in enumerate(sorted(EXECUTION_TARGETS))}
    platforms = {target: 1 << i for i, target in enumerate(sorted(TARGET_PLATFORMS))}
    arches = {target: 1 << i for i, target in enumerate(sorted(TARGET_ARCHITECTURES))}
    releases = {
        target: 1 << i for i, target in enumerate(sorted(TARGET_PYTHON_VERSIONS))
    }
    domains = (deployments, platforms, arches, releases)
    os_variants = {
        "linux": "Linux",
        "macos": "Macos",
        "windows": "Windows",
        "wasi": "Wasm",
    }
    arch_variants = {"x86_64": "X86_64", "aarch64": "Aarch64", "wasm32": "Wasm32"}
    if (
        any(len(domain) > 8 for domain in domains)
        or platforms.keys() != os_variants.keys()
        or arches.keys() != arch_variants.keys()
    ):
        raise SchemaError("host operation target domains exceed the Rust ABI")

    definition = [
        "use molt_codegen_abi::{Architecture, OperatingSystem};\n",
        "use molt_obj_model::python_version::PythonVersionInfo;\n\n",
        "#[derive(Clone, Copy, Debug, Eq, PartialEq)]\n",
        "#[repr(u8)]\n",
        "pub enum HostExecutionTarget {\n",
        *(f"    {_rust_variant(name)},\n" for name in deployments),
        "}\n\n",
        "impl HostExecutionTarget {\n",
        "    pub fn from_name(name: &str) -> Option<Self> {\n",
        "        match name {\n",
        *(
            f"            {_rust_string(name)} => Some(Self::{_rust_variant(name)}),\n"
            for name in deployments
        ),
        "            _ => None,\n",
        "        }\n",
        "    }\n\n",
        "    pub const fn as_str(self) -> &'static str {\n",
        "        match self {\n",
        *(
            f"            Self::{_rust_variant(name)} => {_rust_string(name)},\n"
            for name in deployments
        ),
        "        }\n",
        "    }\n\n",
        "    const fn bit(self) -> u8 { 1 << self as u8 }\n",
        "}\n\n",
    ]

    grouped: dict[tuple[int, ...], list[str]] = {}
    for operation in schema.operations:
        selected_domains = (
            operation.targets,
            operation.platforms,
            operation.architectures,
            operation.python_versions,
        )
        mask = tuple(
            sum(domain[name] for name in selected or domain)
            for selected, domain in zip(selected_domains, domains, strict=True)
        )
        grouped.setdefault(mask, []).append(f"Self::{_rust_variant(operation.name)}")

    operation_methods = [
        "    const fn target_masks(self) -> [u8; 4] {\n",
        "        match self {\n",
        *(
            f"            {' | '.join(operations)} => {list(mask)},\n"
            for mask, operations in grouped.items()
        ),
        "        }\n",
        "    }\n\n",
        "    pub fn supports_target(\n",
        "        self,\n",
        "        execution: HostExecutionTarget,\n",
        "        os: OperatingSystem,\n",
        "        arch: Architecture,\n",
        "        python: PythonVersionInfo,\n",
        "    ) -> bool {\n",
        "        let platform = match os {\n",
        *(
            f"            OperatingSystem::{os_variants[name]} => {bit},\n"
            for name, bit in platforms.items()
        ),
        "            _ => return false,\n",
        "        };\n",
        "        let architecture = match arch {\n",
        *(
            f"            Architecture::{arch_variants[name]} => {bit},\n"
            for name, bit in arches.items()
        ),
        "            _ => return false,\n",
        "        };\n",
        "        let release = match python.major_minor() {\n",
        *(
            f"            ({name.replace('.', ', ')}) => {bit},\n"
            for name, bit in releases.items()
        ),
        "            _ => return false,\n",
        "        };\n",
        "        let [executions, platforms, architectures, releases] = self.target_masks();\n",
        "        executions & execution.bit() != 0\n",
        "            && platforms & platform != 0\n",
        "            && architectures & architecture != 0\n",
        "            && releases & release != 0\n",
        "    }\n",
    ]
    return definition, operation_methods


def _rust_capability_tiers(schema: Schema) -> list[str]:
    tiers = schema.tiers
    minimum: dict[str, str] = {}
    for tier in tiers:
        for grant in tier.effective_grants:
            minimum.setdefault(grant, tier.name)
    return [
        "#[derive(Clone, Copy, Debug, Eq, PartialEq)]\n",
        "pub enum RuntimeCapabilityTier {\n",
        *(f"    {_rust_variant(tier.name)},\n" for tier in tiers),
        "}\n\n",
        "impl RuntimeCapabilityTier {\n",
        "    pub fn from_name(name: &str) -> Option<Self> {\n",
        "        match name {\n",
        *(
            f"            {_rust_string(tier.name)} => Some(Self::{_rust_variant(tier.name)}),\n"
            for tier in tiers
        ),
        "            _ => None,\n",
        "        }\n",
        "    }\n\n",
        "    pub const fn as_str(self) -> &'static str {\n",
        "        match self {\n",
        *(
            f"            Self::{_rust_variant(tier.name)} => {_rust_string(tier.name)},\n"
            for tier in tiers
        ),
        "        }\n",
        "    }\n\n",
        "    pub const fn grants(self) -> &'static [CapabilityId] {\n",
        "        match self {\n",
        *(
            f"            Self::{_rust_variant(tier.name)} => &["
            + ", ".join(
                f"CapabilityId::{_rust_variant(grant)}"
                for grant in tier.effective_grants
            )
            + "],\n"
            for tier in tiers
        ),
        "        }\n",
        "    }\n",
        "}\n\n",
        "impl CapabilityId {\n",
        "    pub const fn minimum_tier(self) -> Option<RuntimeCapabilityTier> {\n",
        "        match self {\n",
        *(
            f"            Self::{_rust_variant(capability)} => "
            f"Some(RuntimeCapabilityTier::{_rust_variant(tier)}),\n"
            for capability, tier in sorted(minimum.items())
        ),
        *(
            ["            _ => None,\n"]
            if minimum.keys() != set(schema.capabilities)
            else []
        ),
        "        }\n",
        "    }\n",
        "}\n\n",
        f"pub const DEFAULT_CAPABILITY_TIER: RuntimeCapabilityTier = "
        f"RuntimeCapabilityTier::{_rust_variant(schema.default_tier)};\n",
        f"pub const MAXIMUM_BUILTIN_CAPABILITY_TIER: RuntimeCapabilityTier = "
        f"RuntimeCapabilityTier::{_rust_variant(schema.maximum_builtin_tier)};\n\n",
    ]


def render_rust(schema: Schema) -> str:
    target_definition, target_methods = _rust_target_policy(schema)
    if len(schema.capabilities) > 128:
        raise SchemaError("known host grants exceed the runtime's u128 grant word")
    lines = [
        "// @generated by tools/gen_host_capabilities.py from\n",
        "// runtime/host_capabilities.toml. DO NOT EDIT.\n\n",
        "//! Built-in host-capability runtime tiers and target admission.\n\n",
        *target_definition,
        "#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]\n",
        "#[repr(u8)]\n",
        "pub enum CapabilityId {\n",
    ]
    lines.extend(
        f"    {_rust_variant(capability)},\n" for capability in schema.capabilities
    )
    lines.extend(
        [
            "}\n\n",
            "impl CapabilityId {\n",
            f"    pub const ALL: [Self; {len(schema.capabilities)}] = [\n",
            *(
                f"        Self::{_rust_variant(capability)},\n"
                for capability in schema.capabilities
            ),
            "    ];\n\n",
            "    pub const fn bit(self) -> u128 { 1 << self as u8 }\n\n",
            "    pub fn from_name(name: &str) -> Option<Self> {\n",
            "        match name {\n",
            *(
                f"            {_rust_string(capability)} => Some(Self::{_rust_variant(capability)}),\n"
                for capability in schema.capabilities
            ),
            "            _ => None,\n",
            "        }\n",
            "    }\n\n",
            "    pub const fn as_str(self) -> &'static str {\n",
            "        match self {\n",
        ]
    )
    lines.extend(
        f"            Self::{_rust_variant(capability)} => {_rust_string(capability)},\n"
        for capability in schema.capabilities
    )
    lines.extend(
        [
            "        }\n",
            "    }\n",
            "}\n\n",
            "#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]\n",
            "pub enum OperationId {\n",
        ]
    )
    lines.extend(
        f"    {_rust_variant(operation.name)},\n" for operation in schema.operations
    )
    lines.extend(
        [
            "}\n\n",
            "impl OperationId {\n",
            "    pub fn from_name(name: &str) -> Option<Self> {\n",
            "        match name {\n",
        ]
    )
    lines.extend(
        f"            {_rust_string(operation.name)} => Some(Self::{_rust_variant(operation.name)}),\n"
        for operation in schema.operations
    )
    lines.extend(
        [
            "            _ => None,\n",
            "        }\n",
            "    }\n\n",
            "    pub const fn as_str(self) -> &'static str {\n",
            "        match self {\n",
        ]
    )
    lines.extend(
        f"            Self::{_rust_variant(operation.name)} => {_rust_string(operation.name)},\n"
        for operation in schema.operations
    )
    lines.extend(
        [
            "        }\n",
            "    }\n\n",
            "    pub const fn required_capabilities(self) -> &'static [CapabilityId] {\n",
            "        match self {\n",
        ]
    )
    for operation in schema.operations:
        capabilities = ", ".join(
            f"CapabilityId::{_rust_variant(capability)}"
            for capability in operation.capabilities
        )
        lines.append(
            f"            Self::{_rust_variant(operation.name)} => &[{capabilities}],\n"
        )
    lines.extend(
        [
            "        }\n",
            "    }\n\n",
            *target_methods,
            "}\n\n",
            *_rust_capability_tiers(schema),
            "\n#[cfg(test)]\n",
            "mod tests {\n",
            "    use super::*;\n\n",
            "    #[test]\n",
            "    fn explicit_policy_tier_has_no_ambient_grants() {\n",
            f"        assert!(RuntimeCapabilityTier::{_rust_variant(schema.explicit_policy_tier)}.grants().is_empty());\n",
            '        assert!(RuntimeCapabilityTier::from_name("unknown").is_none());\n',
            "    }\n\n",
            "    #[test]\n",
            "    fn tiers_are_monotone() {\n",
        ]
    )
    for parent, child in zip(schema.tiers, schema.tiers[1:]):
        lines.append(
            f"        for capability in RuntimeCapabilityTier::{_rust_variant(parent.name)}.grants() {{\n"
        )
        lines.append(
            f"            assert!(RuntimeCapabilityTier::{_rust_variant(child.name)}.grants().contains(capability));\n"
        )
        lines.append("        }\n")
    lines.extend(["    }\n", "}\n"])
    return "".join(lines)


def render_javascript(schema: Schema) -> str:
    lines = [
        "// @generated by tools/gen_host_capabilities.py from\n",
        "// runtime/host_capabilities.toml. DO NOT EDIT.\n\n",
        "export const CapabilityId = Object.freeze({\n",
    ]
    lines.extend(
        f"  {_projection_name(capability)}: {capability!r},\n"
        for capability in schema.capabilities
    )
    lines.extend(["});\n", "export const OperationId = Object.freeze({\n"])
    lines.extend(
        f"  {_projection_name(operation.name)}: {operation.name!r},\n"
        for operation in schema.operations
    )
    lines.extend(["});\n", "export const OPERATION_CAPABILITIES = Object.freeze({\n"])
    for operation in schema.operations:
        capabilities = ", ".join(repr(item) for item in operation.capabilities)
        lines.append(f"  [{operation.name!r}]: Object.freeze([{capabilities}]),\n")
    lines.extend(
        [
            "});\n",
            "export const OPERATION_TARGETS = Object.freeze({\n",
        ]
    )
    for operation in schema.operations:
        if operation.targets:
            values = ", ".join(repr(item) for item in operation.targets)
            lines.append(f"  [{operation.name!r}]: Object.freeze([{values}]),\n")
    lines.extend(
        [
            "});\n",
            "export const OPERATION_PLATFORMS = Object.freeze({\n",
        ]
    )
    for operation in schema.operations:
        if operation.platforms:
            values = ", ".join(repr(item) for item in operation.platforms)
            lines.append(f"  [{operation.name!r}]: Object.freeze([{values}]),\n")
    lines.extend(
        [
            "});\n",
            "export const OPERATION_ARCHITECTURES = Object.freeze({\n",
        ]
    )
    for operation in schema.operations:
        if operation.architectures:
            values = ", ".join(repr(item) for item in operation.architectures)
            lines.append(f"  [{operation.name!r}]: Object.freeze([{values}]),\n")
    lines.extend(
        [
            "});\n",
            "export const OPERATION_PYTHON_VERSIONS = Object.freeze({\n",
        ]
    )
    for operation in schema.operations:
        if operation.python_versions:
            values = ", ".join(repr(item) for item in operation.python_versions)
            lines.append(f"  [{operation.name!r}]: Object.freeze([{values}]),\n")
    lines.extend(
        [
            "});\n",
            f"export const SUPPORTED_EXECUTION_TARGETS = Object.freeze({list(sorted(EXECUTION_TARGETS))!r});\n",
            f"export const SUPPORTED_TARGET_PLATFORMS = Object.freeze({list(sorted(TARGET_PLATFORMS))!r});\n",
            f"export const SUPPORTED_TARGET_ARCHITECTURES = Object.freeze({list(sorted(TARGET_ARCHITECTURES))!r});\n",
            f"export const SUPPORTED_TARGET_PYTHON_VERSIONS = Object.freeze({list(sorted(TARGET_PYTHON_VERSIONS))!r});\n",
            "export function operationSupportsTarget(operation, { target, platform, architecture, pythonVersion }) {\n",
            "  if (!SUPPORTED_EXECUTION_TARGETS.includes(target)\n",
            "      || !SUPPORTED_TARGET_PLATFORMS.includes(platform)\n",
            "      || !SUPPORTED_TARGET_ARCHITECTURES.includes(architecture)\n",
            "      || !SUPPORTED_TARGET_PYTHON_VERSIONS.includes(pythonVersion)) return false;\n",
            "  const targets = OPERATION_TARGETS[operation] || [];\n",
            "  const platforms = OPERATION_PLATFORMS[operation] || [];\n",
            "  const architectures = OPERATION_ARCHITECTURES[operation] || [];\n",
            "  const pythonVersions = OPERATION_PYTHON_VERSIONS[operation] || [];\n",
            "  return (!targets.length || targets.includes(target))\n",
            "    && (!platforms.length || platforms.includes(platform))\n",
            "    && (!architectures.length || architectures.includes(architecture))\n",
            "    && (!pythonVersions.length || pythonVersions.includes(pythonVersion));\n",
            "}\n",
            f"export const DEFAULT_CAPABILITY_TIER = {schema.default_tier!r};\n",
            f"export const EXPLICIT_CAPABILITY_TIER = {schema.explicit_policy_tier!r};\n",
            f"export const MAXIMUM_BUILTIN_CAPABILITY_TIER = {schema.maximum_builtin_tier!r};\n",
            "export const CAPABILITY_TIERS = Object.freeze({\n",
        ]
    )
    for tier in schema.tiers:
        grants = ", ".join(repr(grant) for grant in tier.effective_grants)
        lines.append(f"  {tier.name!r}: Object.freeze([{grants}]),\n")
    lines.append("});\n")
    return "".join(lines)


def render_markdown(schema: Schema) -> str:
    minimum_tier: dict[str, str] = {}
    for tier in schema.tiers:
        for capability in tier.effective_grants:
            minimum_tier.setdefault(capability, tier.name)
    lines = [
        "<!-- @generated by tools/gen_host_capabilities.py from "
        "runtime/host_capabilities.toml. DO NOT EDIT. -->\n\n",
        "# Host capability registry\n\n",
        "This is the generated human projection of the canonical built-in host "
        "permission schema. Empty target, platform, architecture, or Python-version cells mean "
        "the operation is not restricted on that axis.\n\n",
        "## Profiles\n\n",
        "| Profile | Exact grants |\n",
        "| --- | --- |\n",
    ]
    for profile in schema.profiles:
        grants = ", ".join(f"`{grant}`" for grant in profile.grants) or "none"
        lines.append(f"| `{profile.name}` | {grants} |\n")
    lines.extend(
        [
            "\n## Built-in capabilities\n\n",
            "| Capability | Minimum tier |\n",
            "| --- | --- |\n",
        ]
    )
    for capability in schema.capabilities:
        lines.append(
            f"| `{capability}` | `{minimum_tier.get(capability, schema.maximum_builtin_tier)}` |\n"
        )
    lines.extend(
        [
            "\n## Audited operations\n\n",
            "| Operation | Required capabilities | Targets | Platforms | Architectures | CPython versions |\n",
            "| --- | --- | --- | --- | --- | --- |\n",
        ]
    )
    for operation in schema.operations:
        capabilities = ", ".join(
            f"`{capability}`" for capability in operation.capabilities
        )
        targets = ", ".join(f"`{value}`" for value in operation.targets) or "all"
        platforms = ", ".join(f"`{value}`" for value in operation.platforms) or "all"
        architectures = (
            ", ".join(f"`{value}`" for value in operation.architectures) or "all"
        )
        python_versions = (
            ", ".join(f"`{value}`" for value in operation.python_versions) or "all"
        )
        lines.append(
            f"| `{operation.name}` | {capabilities} | {targets} | {platforms} | {architectures} | {python_versions} |\n"
        )
    return "".join(lines)


def render_all(schema: Schema) -> dict[Path, str]:
    return {
        OUT_PYTHON: ruff_format_source(render_python(schema), path=OUT_PYTHON),
        OUT_RUST: rustfmt_source(render_rust(schema), label="host capabilities"),
        OUT_RUST_PYTHON: rustfmt_source(
            render_rust_python_policy(), label="Python policy"
        ),
        **{
            path: render_c_python_policy(target or _DEFAULT_TARGET_PYTHON_VERSION)
            for target, path in OUT_C_PYTHON.items()
        },
        OUT_JAVASCRIPT: render_javascript(schema),
        OUT_MARKDOWN: render_markdown(schema),
    }


def generated_outputs() -> dict[Path, str]:
    """Each output path mapped to its exact generated text."""
    return render_all(load_schema())


def main(argv: list[str] | None = None) -> int:
    return generator_main(generated_outputs, argv, description=__doc__)


if __name__ == "__main__":
    raise SystemExit(main())
