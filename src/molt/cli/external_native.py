from __future__ import annotations

from molt.compilation_target import Target, TargetKind, target_name, is_wasm_target

from molt.compiler_analysis import python_import_scan as _source_import_scan

import contextlib
import json
import os
import platform
import re
import sys
from dataclasses import dataclass
from collections.abc import Collection, Mapping, Sequence
from pathlib import Path
from typing import Any, cast

from molt.source_root import compiler_source_root
from molt._wasm_abi_generated import (
    WASM_EXTERNAL_NATIVE_LINK_IMPORT_PRIMITIVE_CLASSES,
    WASM_IMPORT_REGISTRY,
    WASM_LINK_ALLOWED_IMPORTS,
    WASM_LINK_ALLOWED_IMPORT_PRIMITIVE_CLASSES,
    WASM_RUNTIME_HOST_EXPORTS,
    wasm_runtime_export_name,
)
from molt.cli.atomic_io import _atomic_copy_file, _remove_file_or_tree
from molt.c_api_symbols import c_api_primitive_class
from molt.c_api_symbols import is_c_api_external_requirement
from molt.c_api_symbols import is_c_api_symbol
from molt.c_api_symbols import is_cpython_abi_link_symbol
from molt.cli.extension_manifest import (
    _manifest_callable_exports,
    _manifest_dotted_name_tuple,
    _py_methoddef_names,
    _validate_extension_manifest,
)
from molt.file_hashing import _sha256_bytes, _sha256_file
from molt.cli.external_link_providers import (
    wasm_external_link_provider_symbol_classes,
)
from molt.cli.models import (
    _ExternalPackageNativeArtifactPlan,
    _ExternalNativeCallableExport,
    _ImportAdmissionPolicy,
    _StagedExternalPackageNativeArtifact,
)
from molt.cli.build_output_layout import _BuildOutputLayout
from molt.cli.module_resolution import _case_exact_file
from molt.python_module_names import canonical_python_module_names
from molt.cli.output import CliFailure as _CliFailure
from molt.cli.output import fail as _fail
from molt.cli.extension_scan_surface import _load_c_api_scan_surface
from molt.cli.extension_scan_surface import (
    _molt_runtime_namespace_symbol,
    _wasm_runtime_backed_abi_symbols,
    runtime_owned_link_symbol,
)
from molt.cli.source_extensions import (
    _SourceExtensionArtifactSymbolInspection,
    _inspect_source_extension_artifact_symbols,
    _wasm_relocatable_external_symbols,
    source_extension_manifest_errors_are_missing_sources,
    source_extension_manifest_required_capsule_imports,
    validate_source_extension_artifact_object_closure,
)
from molt.cli.source_extension_link_requirements import (
    SourceExtensionLinkInput,
    SourceExtensionLinkLoadingPolicy,
    SourceExtensionLinkRequirements,
    merge_source_extension_link_requirements,
    parse_source_extension_link_requirements,
    relocate_source_extension_link_inputs,
    resolve_source_extension_link_requirements,
)
from molt.cli.source_extension_target import (
    SourceExtensionLinkDialect,
    source_extension_link_dialect,
    resolve_source_extension_target_plan,
)
from molt.native_target import _host_target_triple
from molt.cli.source_extension_object_closure import (
    SourceExtensionObjectClosureError,
    validate_source_extension_object_closure,
)
from molt.target_python import (
    TargetPythonVersion,
    _DEFAULT_TARGET_PYTHON_VERSION,
    _parse_source_for_target,
)


@dataclass(frozen=True)
class _ExternalPackageNativeArtifact:
    package: str
    module: str
    package_dir: Path
    path: Path
    manifest_path: Path
    extension_sha256: str
    manifest_sha256: str
    capabilities: tuple[str, ...]
    abi_tag: str
    target_triple: str
    platform_tag: str
    runtime_linkage: str
    artifact_kind: str
    link_requirements: SourceExtensionLinkRequirements
    init_symbol: str = ""
    support_file_sha256: tuple[tuple[str, str], ...] = ()
    provided_capsules: tuple[str, ...] = ()
    required_capsules: tuple[str, ...] = ()
    python_exports: tuple[str, ...] = ()
    callable_exports: tuple["_ExternalNativeCallableExport", ...] = ()
    abi_symbols: tuple["_ExternalNativeAbiSymbol", ...] = ()
    c_api_symbols: tuple["_ExternalNativeCapiSymbol", ...] = ()
    # Dotted module names the extension imports dynamically at runtime
    # (PyImport_ImportModule and import-macro literals scanned from its C
    # sources). They must join the AOT import graph or module init fails
    # at runtime on tree-shaken modules. Non-package names (stdlib) ride
    # the import-graph closure; package-internal names ride sidecar
    # support custody and are recorded separately as compile roots.
    runtime_python_imports: tuple[str, ...] = ()
    runtime_python_import_modules: tuple[str, ...] = ()

    def digest_payload(self) -> dict[str, Any]:
        return {
            "package": self.package,
            "module": self.module,
            "package_dir": str(self.package_dir),
            "path": str(self.path),
            "manifest_path": str(self.manifest_path),
            "runtime_python_imports": list(self.runtime_python_imports),
            "runtime_python_import_modules": list(self.runtime_python_import_modules),
            "extension_sha256": self.extension_sha256,
            "manifest_sha256": self.manifest_sha256,
            "capabilities": list(self.capabilities),
            "abi_tag": self.abi_tag,
            "target_triple": self.target_triple,
            "platform_tag": self.platform_tag,
            "init_symbol": self.init_symbol,
            "runtime_linkage": self.runtime_linkage,
            "artifact_kind": self.artifact_kind,
            "link_requirements": self.link_requirements.manifest_payload(),
            "support_file_sha256": [
                {"path": rel_path, "sha256": digest}
                for rel_path, digest in self.support_file_sha256
            ],
            "provided_capsules": list(self.provided_capsules),
            "required_capsules": list(self.required_capsules),
            "python_exports": list(self.python_exports),
            "callable_exports": [
                export.digest_payload() for export in self.callable_exports
            ],
            "abi_symbols": [symbol.digest_payload() for symbol in self.abi_symbols],
            "c_api_symbols": [symbol.digest_payload() for symbol in self.c_api_symbols],
        }


@dataclass(frozen=True)
class _ExternalNativeAbiSymbol:
    symbol: str
    status: str
    primitive_class: str
    source: str

    def digest_payload(self) -> dict[str, Any]:
        return {
            "symbol": self.symbol,
            "status": self.status,
            "primitive_class": self.primitive_class,
            "source": self.source,
        }


@dataclass(frozen=True)
class _ExternalNativeCapiSymbol:
    symbol: str
    status: str
    primitive_class: str
    source: str

    def digest_payload(self) -> dict[str, Any]:
        return {
            "symbol": self.symbol,
            "status": self.status,
            "primitive_class": self.primitive_class,
            "source": self.source,
        }


def _parse_external_static_packages(raw: str) -> tuple[frozenset[str], str | None]:
    packages: set[str] = set()
    for part in re.split(r"[\s,]+", raw.strip()):
        if not part:
            continue
        if not re.fullmatch(
            r"[A-Za-z_][A-Za-z0-9_]*(?:\.[A-Za-z_][A-Za-z0-9_]*)*",
            part,
        ):
            return frozenset(), (
                "MOLT_EXTERNAL_STATIC_PACKAGES must contain comma/space-separated "
                f"Python package names; invalid entry: {part!r}"
            )
        packages.add(part)
    return frozenset(packages), None


_EXTERNAL_PACKAGE_NATIVE_ARTIFACT_SUFFIXES = (".so", ".pyd")
_EXTERNAL_PACKAGE_STATIC_LINK_ARTIFACT_SUFFIXES = (".molt.wasm", ".o", ".a")
_EXTERNAL_PACKAGE_ARTIFACT_SUFFIXES = (
    *_EXTERNAL_PACKAGE_NATIVE_ARTIFACT_SUFFIXES,
    *_EXTERNAL_PACKAGE_STATIC_LINK_ARTIFACT_SUFFIXES,
)
_EXTERNAL_PACKAGE_STATIC_SUPPORT_SUFFIXES = (".molt.wasm", ".o", ".a", ".py")
_EXTERNAL_PACKAGE_NATIVE_SOURCE_SUFFIXES = (
    ".c",
    ".cc",
    ".cpp",
    ".cxx",
    ".f",
    ".f90",
    ".f95",
    ".pxd",
    ".pyx",
    ".rs",
)
_SOURCE_RECOMPILED_EXTERNAL_PACKAGE_ROOTS = frozenset({"numpy", "scipy"})
_EXTERNAL_PACKAGE_EXTENSION_MANIFEST = "extension_manifest.json"
_EXTERNAL_PACKAGE_ARTIFACT_MANIFEST_SUFFIX = ".extension_manifest.json"
_EXTERNAL_PACKAGE_NATIVE_ARTIFACT_EXCLUDED_DIRS = {
    ".git",
    ".hg",
    ".mypy_cache",
    ".nox",
    ".pytest_cache",
    ".ruff_cache",
    ".tox",
    ".venv",
    "__pycache__",
    "build",
    "dist",
    "node_modules",
    "site-packages",
}


@dataclass(frozen=True, slots=True)
class _ExternalArtifactManifestSnapshot:
    path: Path
    payload: Mapping[str, Any]
    sha256: str


def _external_package_dir(root: Path, package: str) -> Path | None:
    package_dir = root.joinpath(*package.split("."))
    init_file = package_dir / "__init__.py"
    if package_dir.is_dir() and _case_exact_file(root, init_file):
        return package_dir.resolve()
    return None


def _source_recompiled_external_package_root(package: str) -> str | None:
    normalized = package.strip()
    for root in sorted(_SOURCE_RECOMPILED_EXTERNAL_PACKAGE_ROOTS):
        if normalized == root or normalized.startswith(root + "."):
            return root
    return None


def _native_artifact_source_packages_for_admission(
    admitted_packages: Collection[str],
) -> frozenset[str]:
    return frozenset(
        root
        for package in admitted_packages
        if (root := _source_recompiled_external_package_root(package)) is not None
    )


def _is_external_package_native_artifact(path: Path) -> bool:
    name = path.name.lower()
    return any(
        name.endswith(suffix) for suffix in _EXTERNAL_PACKAGE_NATIVE_ARTIFACT_SUFFIXES
    )


def _is_external_package_static_link_artifact(path: Path) -> bool:
    name = path.name.lower()
    return any(
        name.endswith(suffix)
        for suffix in _EXTERNAL_PACKAGE_STATIC_LINK_ARTIFACT_SUFFIXES
    )


def _external_artifact_manifest_path(artifact_path: Path) -> Path:
    return artifact_path.with_name(
        artifact_path.name + _EXTERNAL_PACKAGE_ARTIFACT_MANIFEST_SUFFIX
    )


def _is_external_extension_manifest_filename(filename: str) -> bool:
    lowered = filename.lower()
    return lowered == _EXTERNAL_PACKAGE_EXTENSION_MANIFEST or lowered.endswith(
        _EXTERNAL_PACKAGE_ARTIFACT_MANIFEST_SUFFIX
    )


def _manifest_declared_static_link_artifact(
    *,
    manifest_path: Path,
    package_dir: Path,
) -> Path | None:
    try:
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError):
        return None
    if not isinstance(manifest, dict):
        return None
    if manifest.get("loader_kind") != "libmolt_source":
        return None
    if manifest.get("runtime_linkage") != "static_link":
        return None
    extension = manifest.get("extension")
    if not isinstance(extension, str) or not extension.strip():
        return None
    extension_path = Path(extension.strip())
    candidates = (
        (extension_path,)
        if extension_path.is_absolute()
        else (manifest_path.parent / extension_path, package_dir / extension_path)
    )
    package_root = package_dir.resolve()
    for candidate in candidates:
        resolved = candidate.resolve()
        if not (resolved == package_root or resolved.is_relative_to(package_root)):
            continue
        if _case_exact_file(
            package_root, resolved
        ) and _is_external_package_static_link_artifact(resolved):
            return resolved
    return None


def _iter_external_package_native_artifacts(package_dir: Path) -> list[Path]:
    artifacts: dict[Path, None] = {}
    for current_root, dirnames, filenames in os.walk(package_dir):
        dirnames[:] = sorted(
            dirname
            for dirname in dirnames
            if dirname not in _EXTERNAL_PACKAGE_NATIVE_ARTIFACT_EXCLUDED_DIRS
            and not (Path(current_root) / dirname).is_symlink()
        )
        current = Path(current_root)
        for filename in sorted(filenames):
            path = current / filename
            if path.is_symlink():
                continue
            if _is_external_package_native_artifact(path):
                artifacts[path.resolve()] = None
                continue
            if _is_external_extension_manifest_filename(filename):
                declared = _manifest_declared_static_link_artifact(
                    manifest_path=path,
                    package_dir=package_dir,
                )
                if declared is not None:
                    artifacts[declared] = None
    return sorted(artifacts)


def _external_package_native_artifact_candidate_errors(
    *,
    external_module_roots: Sequence[Path],
    admitted_packages: Collection[str],
) -> list[str]:
    errors: list[str] = []
    for package in sorted(admitted_packages):
        native_root = _source_recompiled_external_package_root(package)
        if native_root is None:
            continue
        package_dirs: list[Path] = []
        artifact_candidate_count = 0
        for root in external_module_roots:
            package_dir = _external_package_dir(root.resolve(), package)
            if package_dir is None:
                continue
            package_dirs.append(package_dir)
            artifact_candidate_count += len(
                _iter_external_package_native_artifacts(package_dir)
            )
        if not package_dirs or artifact_candidate_count:
            continue
        roots = ", ".join(str(path) for path in package_dirs)
        errors.append(
            f"{package}: source-recompiled external static package admission "
            f"for native package root {native_root!r} requires at least one "
            "package-local Molt native artifact candidate before graph admission; "
            f"found none under {roots}. Build or stage libmolt source-recompiled "
            f"{native_root} artifacts, or remove {package!r} from "
            "MOLT_EXTERNAL_STATIC_PACKAGES."
        )
    return errors


def _external_extension_module_name(
    *,
    package: str,
    package_dir: Path,
    artifact_path: Path,
) -> str:
    rel = artifact_path.resolve().relative_to(package_dir.resolve())
    parent_parts = rel.parent.parts
    basename = rel.name
    for suffix in _EXTERNAL_PACKAGE_ARTIFACT_SUFFIXES:
        if basename.lower().endswith(suffix):
            basename = basename[: -len(suffix)]
            break
    basename = basename.split(".", 1)[0]
    return ".".join(part for part in (package, *parent_parts, basename) if part)


def _external_native_artifact_module_required(
    *,
    package: str,
    module_name: str,
    required_modules: frozenset[str] | None,
) -> bool:
    if required_modules is None:
        return True
    package_root = package.strip()
    for required_module in required_modules:
        if module_name == required_module or required_module.startswith(
            module_name + "."
        ):
            return True
        if required_module != package_root and module_name.startswith(
            required_module + "."
        ):
            return True
    return False


def _external_native_provider_reaches_required(
    *,
    provider_name: str,
    required_name: str,
) -> bool:
    return required_name == provider_name or required_name.startswith(
        provider_name + "."
    )


def _extension_path_matches_manifest(
    *,
    path: Path,
    manifest_extension: str,
    manifest_dir: Path,
    package_dir: Path,
) -> bool:
    expected_norm = manifest_extension.replace("\\", "/").strip()
    if not expected_norm:
        return False
    artifact_path = path.resolve()
    manifest_path = Path(expected_norm)
    if manifest_path.is_absolute():
        return manifest_path.resolve() == artifact_path
    return (manifest_dir / manifest_path).resolve() == artifact_path or (
        package_dir / manifest_path
    ).resolve() == artifact_path


def _find_external_extension_manifest(
    *,
    artifact_path: Path,
    package_dir: Path,
) -> Path | None:
    package_root = package_dir.resolve()
    artifact_specific = _external_artifact_manifest_path(artifact_path.resolve())
    if artifact_specific.parent == artifact_path.resolve().parent and _case_exact_file(
        artifact_specific.parent, artifact_specific
    ):
        return artifact_specific.resolve()
    current = artifact_path.resolve().parent
    for _ in range(6):
        if not (current == package_root or current.is_relative_to(package_root)):
            return None
        candidate = current / _EXTERNAL_PACKAGE_EXTENSION_MANIFEST
        if _case_exact_file(package_root, candidate):
            return candidate.resolve()
        if current == package_root:
            return None
        current = current.parent
    return None


def _required_manifest_str(
    manifest: Mapping[str, Any],
    field_name: str,
    errors: list[str],
) -> str:
    value = manifest.get(field_name)
    if isinstance(value, str) and value.strip():
        return value.strip()
    errors.append(f"extension_manifest.json {field_name} must be a non-empty string")
    return ""


def _manifest_support_file_sha256(
    manifest: Mapping[str, Any],
    *,
    manifest_path: Path,
    package_source_root: Path,
    errors: list[str],
) -> tuple[tuple[str, str], ...]:
    raw_support_files = manifest.get("support_files")
    if raw_support_files is None:
        return ()
    if not isinstance(raw_support_files, list):
        errors.append("extension_manifest.json support_files must be a list")
        return ()
    out: list[tuple[str, str]] = []
    seen: set[str] = set()
    for index, item in enumerate(raw_support_files):
        label = f"extension_manifest.json support_files[{index}]"
        if not isinstance(item, Mapping):
            errors.append(f"{label} must be an object")
            continue
        rel_value = item.get("path")
        sha_value = item.get("sha256")
        if not isinstance(rel_value, str) or not rel_value.strip():
            errors.append(f"{label}.path must be a non-empty relative path")
            continue
        rel_text = rel_value.replace("\\", "/").strip()
        rel_path = Path(rel_text)
        if rel_path.is_absolute() or any(
            part in {"", ".", ".."} for part in rel_path.parts
        ):
            errors.append(f"{label}.path escapes the package root: {rel_value!r}")
            continue
        if not (
            rel_text.endswith(".molt.wasm")
            or Path(rel_text).suffix in _EXTERNAL_PACKAGE_STATIC_SUPPORT_SUFFIXES
        ):
            errors.append(
                f"{label}.path must name a wasm static-link support artifact "
                "(.molt.wasm, .o, or .a) or checksummed upstream Python source "
                "(.py)"
            )
            continue
        if not isinstance(sha_value, str) or not re.fullmatch(
            r"[0-9a-fA-F]{64}", sha_value.strip()
        ):
            errors.append(f"{label}.sha256 must be a lowercase SHA-256 hex digest")
            continue
        if rel_text in seen:
            errors.append(f"{label}.path duplicates support file {rel_text!r}")
            continue
        support_path = (package_source_root / rel_path).resolve()
        try:
            support_path.relative_to(package_source_root.resolve())
        except ValueError:
            errors.append(f"{label}.path escapes the package root: {rel_value!r}")
            continue
        if not support_path.is_file():
            errors.append(
                f"{label}.path does not exist relative to {manifest_path.parent}: "
                f"{rel_text}"
            )
            continue
        expected = sha_value.strip().lower()
        actual = _sha256_file(support_path).lower()
        if actual != expected:
            errors.append(
                f"{label}.sha256 mismatch for {rel_text}: expected {expected}, got {actual}"
            )
            continue
        seen.add(rel_text)
        out.append((rel_text, expected))
    return tuple(sorted(out))


def _support_python_module_names(
    support_file_sha256: Collection[tuple[str, str]],
) -> frozenset[str]:
    names: set[str] = set()
    for rel_path, _digest in support_file_sha256:
        normalized = rel_path.replace("\\", "/")
        if not normalized.endswith(".py"):
            continue
        parts = normalized.split("/")
        if not parts:
            continue
        if parts[-1] == "__init__.py":
            module_parts = parts[:-1]
        else:
            module_parts = [*parts[:-1], parts[-1][:-3]]
        if module_parts:
            names.add(".".join(module_parts))
    return frozenset(names)


def _manifest_source_paths(
    manifest: Mapping[str, Any],
    *,
    manifest_path: Path,
    errors: list[str],
) -> tuple[Path, ...]:
    raw_sources = manifest.get("sources")
    if raw_sources is None:
        return ()
    if not isinstance(raw_sources, list) or not all(
        isinstance(item, str) and item.strip() for item in raw_sources
    ):
        errors.append("extension_manifest.json sources must be a list of paths")
        return ()
    source_entries = cast(list[str], raw_sources)
    paths: list[Path] = []
    for index, raw_source in enumerate(source_entries):
        source_path = Path(raw_source).expanduser()
        if not source_path.is_absolute():
            source_path = (manifest_path.parent / source_path).resolve()
        if not source_path.is_file():
            errors.append(
                f"extension_manifest.json sources[{index}] does not exist: "
                f"{source_path}"
            )
            continue
        paths.append(source_path)
    return tuple(paths)


def _manifest_py_methoddef_names(
    manifest: Mapping[str, Any],
    *,
    manifest_path: Path,
    errors: list[str],
) -> frozenset[str]:
    names: set[str] = set()
    for source_path in _manifest_source_paths(
        manifest,
        manifest_path=manifest_path,
        errors=errors,
    ):
        try:
            names.update(
                _py_methoddef_names(
                    source_path.read_text(encoding="utf-8", errors="replace")
                )
            )
        except OSError as exc:
            errors.append(
                f"extension_manifest.json source {source_path} could not be read: {exc}"
            )
    return frozenset(names)


def _validate_module_attr_callable_export_custody(
    *,
    package: str,
    manifest: Mapping[str, Any],
    manifest_path: Path,
    module_name: str,
    callable_exports: Collection["_ExternalNativeCallableExport"],
    support_file_sha256: Collection[tuple[str, str]],
) -> list[str]:
    errors: list[str] = []
    module_attr_exports = [
        export for export in callable_exports if export.binding == "module_attr"
    ]
    if not module_attr_exports:
        return []

    support_modules = _support_python_module_names(support_file_sha256)
    method_names: frozenset[str] | None = None
    for export in module_attr_exports:
        provider_module = export.provider_module or module_name
        if provider_module == module_name:
            if method_names is None:
                method_errors: list[str] = []
                method_names = _manifest_py_methoddef_names(
                    manifest,
                    manifest_path=manifest_path,
                    errors=method_errors,
                )
                errors.extend(f"{package}: {error}" for error in method_errors)
            if export.name not in method_names:
                errors.append(
                    f"{package}: callable export {export.qualified_name!r} uses "
                    f"module_attr provider {module_name!r}, but {export.name!r} "
                    "is not declared by a PyMethodDef entry in the admitted "
                    "extension sources. Declare an explicit provider_module backed "
                    "by checksummed upstream Python support source, or publish an "
                    "actual native extension method/direct_symbol export."
                )
            continue
        if provider_module not in support_modules:
            errors.append(
                f"{package}: callable export {export.qualified_name!r} uses "
                f"provider_module {provider_module!r}, but that provider is not "
                "a checksummed .py entry in extension_manifest.json support_files. "
                "Native wrapper publication must be backed by admitted upstream "
                "support source instead of package ancestry."
            )
    return errors


def _manifest_str_tuple(
    manifest: Mapping[str, Any],
    field_name: str,
) -> tuple[str, ...]:
    value = manifest.get(field_name)
    if not isinstance(value, list):
        return ()
    return tuple(
        sorted(
            {item.strip() for item in value if isinstance(item, str) and item.strip()}
        )
    )


def _manifest_object_closure_required_capsules(
    manifest: Mapping[str, Any],
) -> tuple[str, ...]:
    object_closure = manifest.get("object_closure")
    if not isinstance(object_closure, Mapping):
        return ()
    return _manifest_str_tuple(object_closure, "required_capsules")


def _manifest_has_sealed_extension_custody(manifest: Mapping[str, Any]) -> bool:
    object_closure = manifest.get("object_closure")
    return (
        isinstance(object_closure, Mapping)
        and isinstance(manifest.get("sealed_from_manifest_sha256"), str)
        and isinstance(manifest.get("sealed_from_extension_sha256"), str)
    )


_RUNTIME_PYTHON_IMPORT_MODULES_FIELD = "runtime_python_import_modules"


def _resolve_manifest_runtime_python_imports(
    manifest: Mapping[str, Any],
    *,
    package: str,
) -> tuple[tuple[str, ...], list[str]]:
    """Consume exactly the producer-attested eager roots; never rescan C inputs."""
    field = _RUNTIME_PYTHON_IMPORT_MODULES_FIELD
    if field not in manifest:
        return (), [
            f"{package}: extension manifest lacks '{field}'; rebuild or re-seal "
            "with complete source input custody before admission"
        ]
    try:
        return canonical_python_module_names(manifest[field], field=field), []
    except ValueError as exc:
        return (), [f"{package}: {exc}"]


def _validate_manifest_source_capsule_requirements(
    manifest: Mapping[str, Any],
    *,
    manifest_path: Path,
) -> list[str]:
    source_required, errors = source_extension_manifest_required_capsule_imports(
        manifest,
        manifest_path=manifest_path,
    )
    if errors:
        if _manifest_has_sealed_extension_custody(
            manifest
        ) and source_extension_manifest_errors_are_missing_sources(errors):
            return []
        return errors
    assert source_required is not None
    declared = set(_manifest_object_closure_required_capsules(manifest))
    missing = sorted(set(source_required) - declared)
    if not missing:
        return []
    details = ", ".join(
        f"{capsule} via {', '.join(source_required[capsule])}" for capsule in missing
    )
    return [
        "source-derived capsule requirement(s) missing from "
        f"object_closure.required_capsules: {details}. Regenerate the extension "
        "manifest from source scan authority before admitting this native artifact."
    ]


def _manifest_object_closure_defined_symbols(
    manifest: Mapping[str, Any],
) -> tuple[str, ...]:
    object_closure = manifest.get("object_closure")
    if not isinstance(object_closure, Mapping):
        return ()
    return _manifest_str_tuple(object_closure, "defined_symbols")


def _manifest_object_closure_runtime_symbols(
    manifest: Mapping[str, Any],
) -> tuple[str, ...]:
    object_closure = manifest.get("object_closure")
    if not isinstance(object_closure, Mapping):
        return ()
    return _manifest_str_tuple(object_closure, "runtime_symbols")


def _manifest_object_closure_required_c_api_symbols(
    manifest: Mapping[str, Any],
) -> tuple[str, ...]:
    object_closure = manifest.get("object_closure")
    if not isinstance(object_closure, Mapping):
        return ()
    return tuple(
        sorted(
            {
                symbol
                for symbol in _manifest_str_tuple(
                    object_closure, "required_c_api_symbols"
                )
                if is_c_api_external_requirement(symbol)
            }
        )
    )


def _manifest_object_closure_undefined_symbols(
    manifest: Mapping[str, Any],
) -> tuple[str, ...]:
    object_closure = manifest.get("object_closure")
    if not isinstance(object_closure, Mapping):
        return ()
    return _manifest_str_tuple(object_closure, "undefined_symbols")


def _molt_root_for_external_native_scan() -> Path:
    return compiler_source_root()


def _c_api_scan_header_for_manifest(
    manifest: Mapping[str, Any],
    *,
    molt_root: Path,
) -> Path | None:
    if manifest.get("abi_tier") == "cpython-abi":
        return molt_root / "runtime" / "molt-cpython-abi" / "include" / "Python.h"
    return None


def _abi_primitive_class(symbol: str) -> str:
    if symbol in WASM_LINK_ALLOWED_IMPORTS:
        return WASM_LINK_ALLOWED_IMPORT_PRIMITIVE_CLASSES[symbol]
    if symbol in WASM_IMPORT_REGISTRY or wasm_runtime_export_name(symbol) is not None:
        return "wasm_runtime_import"
    if symbol in WASM_RUNTIME_HOST_EXPORTS:
        return "wasm_runtime_host_export"
    return "native_project_symbol"


def _archive_provider_candidate_symbols(
    manifest: Mapping[str, Any],
) -> frozenset[str]:
    """Return only undefined symbols whose authority may be a toolchain archive.

    Generated link imports and runtime ABI names are classified without reading
    the host sysroot. Unknown Molt-runtime names must reach the ABI board's
    generated-authority rejection; an installed archive may not reclassify them.
    """

    defined_symbols = set(_manifest_object_closure_defined_symbols(manifest))
    runtime_backed_symbols = _wasm_runtime_backed_abi_symbols()
    return frozenset(
        symbol
        for symbol in _manifest_object_closure_undefined_symbols(manifest)
        if not is_c_api_symbol(symbol)
        and symbol not in defined_symbols
        and symbol not in WASM_EXTERNAL_NATIVE_LINK_IMPORT_PRIMITIVE_CLASSES
        and symbol not in runtime_backed_symbols
        and not _molt_runtime_namespace_symbol(symbol)
    )


def _object_closure_abi_symbol_board(
    manifest: Mapping[str, Any],
    *,
    external_link_classes: Mapping[str, str],
    external_symbols: Collection[str] | None = None,
    package_defined_symbols: Collection[str] = (),
) -> tuple[tuple[_ExternalNativeAbiSymbol, ...], list[str]]:
    undefined_symbols = set(
        _manifest_object_closure_undefined_symbols(manifest)
        if external_symbols is None
        else external_symbols
    )
    non_c_api_symbols = sorted(
        symbol for symbol in undefined_symbols if not is_c_api_symbol(symbol)
    )
    if not non_c_api_symbols:
        return (), []

    defined_symbols = set(_manifest_object_closure_defined_symbols(manifest))
    runtime_symbols = set(_manifest_object_closure_runtime_symbols(manifest))
    runtime_backed_symbols = _wasm_runtime_backed_abi_symbols()
    records: list[_ExternalNativeAbiSymbol] = []
    errors: list[str] = []
    for symbol in non_c_api_symbols:
        sources = {"undefined_symbols"}
        if symbol in defined_symbols:
            sources.add("defined_symbols")
            status = "project_defined"
            primitive_class = "native_project_symbol"
        elif symbol in external_link_classes:
            if symbol in runtime_symbols:
                sources.add("runtime_symbols")
            status = "external_link"
            primitive_class = external_link_classes[symbol]
        elif symbol in runtime_symbols:
            sources.add("runtime_symbols")
            if symbol in runtime_backed_symbols:
                status = "runtime_backed"
                primitive_class = _abi_primitive_class(symbol)
            elif _molt_runtime_namespace_symbol(symbol):
                status = "missing"
                primitive_class = "unknown_abi_symbol"
                errors.append(
                    f"object_closure runtime ABI symbol {symbol!r} is not in "
                    "the generated WASM ABI/link import surface"
                )
            else:
                status = "missing"
                primitive_class = "native_package_symbol"
                errors.append(
                    f"object_closure runtime ABI symbol {symbol!r} is package-native "
                    "but has no object owner; add its defining source/object to "
                    "object_closure.defined_symbols or declare an explicit "
                    "external link/runtime ABI authority"
                )
        elif symbol in runtime_backed_symbols:
            status = "missing"
            primitive_class = _abi_primitive_class(symbol)
            errors.append(
                f"object_closure undefined ABI symbol {symbol!r} is generated "
                "runtime-backed but missing from object_closure.runtime_symbols"
            )
        elif symbol in package_defined_symbols and not _molt_runtime_namespace_symbol(
            symbol
        ):
            status = "package_native"
            primitive_class = "native_package_symbol"
        else:
            status = "missing"
            primitive_class = "unknown_abi_symbol"
            errors.append(
                f"object_closure undefined ABI symbol {symbol!r} is missing; "
                "declare it in object_closure.defined_symbols or in "
                "object_closure.runtime_symbols backed by the generated WASM ABI "
                "surface or package-native closure"
            )
        records.append(
            _ExternalNativeAbiSymbol(
                symbol=symbol,
                status=status,
                primitive_class=primitive_class,
                source="+".join(sorted(sources)),
            )
        )
    return tuple(records), errors


def _object_closure_c_api_symbol_board(
    manifest: Mapping[str, Any],
    *,
    external_symbols: Collection[str] | None = None,
    package_defined_symbols: Collection[str] = (),
) -> tuple[tuple[_ExternalNativeCapiSymbol, ...] | None, list[str]]:
    """Classify the closure's C-API symbols.

    ``package_defined_symbols`` are exact same-variant sibling definitions.
    They may fill a missing package-owned C-API symbol, but never replace the
    canonical runtime, CPython ABI, source-only, or fail-fast authority.
    """
    required_symbols = set(_manifest_object_closure_required_c_api_symbols(manifest))
    undefined_symbols = set(
        _manifest_object_closure_undefined_symbols(manifest)
        if external_symbols is None
        else external_symbols
    )
    c_api_symbols = sorted(
        {
            symbol
            for symbol in (*required_symbols, *undefined_symbols)
            if is_c_api_symbol(symbol)
        }
    )
    if not c_api_symbols:
        return (), []

    molt_root = _molt_root_for_external_native_scan()
    surface, header_path, load_error = _load_c_api_scan_surface(
        molt_root,
        header_path=_c_api_scan_header_for_manifest(manifest, molt_root=molt_root),
    )
    if surface is None:
        return None, [
            "extension_manifest.json object_closure C-API symbol board could "
            f"not load {header_path}: {load_error}"
        ]

    defined_symbols = set(_manifest_object_closure_defined_symbols(manifest))
    runtime_symbols = set(_manifest_object_closure_runtime_symbols(manifest))
    records: list[_ExternalNativeCapiSymbol] = []
    errors: list[str] = []
    for symbol in c_api_symbols:
        if symbol in defined_symbols:
            status = "project_defined"
        else:
            status = surface.status_for(symbol)
        primitive_class = c_api_primitive_class(symbol)
        if (
            symbol in runtime_symbols
            and symbol in undefined_symbols
            and is_cpython_abi_link_symbol(symbol)
            and status not in {"project_defined", "fail_fast"}
        ):
            status = "cpython_abi_link"
        if (
            status == "missing"
            and primitive_class == "numpy_c_api"
            and symbol in required_symbols
            and symbol not in undefined_symbols
        ):
            status = "source_compile_only"
        if (
            status == "missing"
            and symbol in undefined_symbols
            and symbol in package_defined_symbols
            and not is_cpython_abi_link_symbol(symbol)
        ):
            status = "package_native"
        sources: set[str] = set()
        if symbol in required_symbols:
            sources.add("required_c_api_symbols")
        if symbol in undefined_symbols:
            sources.add("undefined_symbols")
        if symbol in runtime_symbols:
            sources.add("runtime_symbols")
        if "undefined_symbols" in sources and status in {
            "source_compile_only",
            "fail_fast",
            "missing",
        }:
            errors.append(
                f"object_closure undefined C-API symbol {symbol!r} is {status}; "
                f"primitive_class={primitive_class}"
            )
        elif status in {"fail_fast", "missing"}:
            errors.append(
                f"object_closure required C-API symbol {symbol!r} is {status}; "
                f"primitive_class={primitive_class}"
            )
        records.append(
            _ExternalNativeCapiSymbol(
                symbol=symbol,
                status=status,
                primitive_class=primitive_class,
                source="+".join(sorted(sources)),
            )
        )
    return tuple(records), errors


def _validate_external_package_native_artifact(
    *,
    package: str,
    package_dir: Path,
    artifact_path: Path,
    manifest_snapshot: _ExternalArtifactManifestSnapshot,
    expected_target_triple: str,
    expected_target_python: TargetPythonVersion,
    package_defined_symbols: Collection[str] = (),
    package_function_signatures: Mapping[str, tuple[tuple[str, ...], str]]
    | None = None,
    inspection: _SourceExtensionArtifactSymbolInspection,
) -> tuple[_ExternalPackageNativeArtifact | None, list[str]]:
    manifest_path = manifest_snapshot.path
    manifest = manifest_snapshot.payload
    errors: list[str] = []
    module_name = _external_extension_module_name(
        package=package,
        package_dir=package_dir,
        artifact_path=artifact_path,
    )
    validation = _validate_extension_manifest(
        manifest,
        manifest_dir=manifest_path.parent,
        wheel_path=None,
        require_nonempty_capabilities=False,
        required_abi=None,
        require_checksum=False,
        warn_missing_checksum=False,
    )
    errors.extend(f"{package}: {error}" for error in validation.errors)
    loader_kind = _required_manifest_str(manifest, "loader_kind", errors)
    if loader_kind and loader_kind != "libmolt_source":
        errors.append(
            f"{package}: external static package native artifacts must use "
            f"loader_kind 'libmolt_source', found {loader_kind!r}"
        )
    runtime_linkage = _required_manifest_str(manifest, "runtime_linkage", errors)
    artifact_kind = _required_manifest_str(manifest, "artifact_kind", errors)
    object_closure = manifest.get("object_closure")
    validated_object_closure: tuple[dict[str, Any], str] | None = None
    if isinstance(object_closure, Mapping):
        try:
            validated_object_closure = validate_source_extension_object_closure(
                manifest
            )
        except SourceExtensionObjectClosureError as exc:
            errors.append(f"{package}: object_closure is invalid: {exc}")
    else:
        errors.append(f"{package}: extension manifest has no object_closure")
    init_symbol = _required_manifest_str(manifest, "init_symbol", errors)
    manifest_module = _required_manifest_str(manifest, "module", errors)
    if manifest_module and manifest_module != module_name:
        errors.append(
            f"{package}: manifest module {manifest_module!r} does not match "
            f"native artifact module {module_name!r}"
        )
    manifest_extension = _required_manifest_str(manifest, "extension", errors)
    if manifest_extension and not _extension_path_matches_manifest(
        path=artifact_path,
        manifest_extension=manifest_extension,
        manifest_dir=manifest_path.parent,
        package_dir=package_dir,
    ):
        errors.append(
            f"{package}: manifest extension {manifest_extension!r} does not "
            f"match native artifact {artifact_path}"
        )
    expected_extension_sha = _required_manifest_str(
        manifest,
        "extension_sha256",
        errors,
    ).lower()
    actual_extension_sha = inspection.artifact_digest
    if actual_extension_sha is None:
        return None, [
            f"{package}: native artifact inspection has no content digest: {artifact_path}"
        ]
    if expected_extension_sha and expected_extension_sha != actual_extension_sha:
        errors.append(
            f"{package}: extension_sha256 mismatch for {artifact_path.name}: "
            f"expected {expected_extension_sha}, got {actual_extension_sha}"
        )
    target_triple = _required_manifest_str(manifest, "target_triple", errors)
    if target_triple and target_triple.lower() != expected_target_triple.lower():
        errors.append(
            f"{package}: native artifact target {target_triple!r} does not match "
            f"requested target {expected_target_triple!r}"
        )
    target_python = _required_manifest_str(manifest, "target_python", errors)
    if target_python and target_python != expected_target_python.tag:
        errors.append(
            f"{package}: native artifact target Python {target_python!r} does not "
            f"match requested target {expected_target_python.tag!r}"
        )
    platform_tag = _required_manifest_str(manifest, "platform_tag", errors)
    abi_tag = _required_manifest_str(manifest, "abi_tag", errors)
    link_requirements, link_requirement_errors = (
        parse_source_extension_link_requirements(
            manifest,
            expected_target_triple=target_triple,
        )
    )
    errors.extend(f"{package}: {error}" for error in link_requirement_errors)
    resolved_link_requirements: SourceExtensionLinkRequirements | None = None
    if link_requirements is not None:
        resolved_link_requirements, resolution_errors = (
            resolve_source_extension_link_requirements(
                link_requirements,
                package_root=package_dir,
                manifest_dir=manifest_path.parent,
            )
        )
        errors.extend(f"{package}: {error}" for error in resolution_errors)
    provided_capsules = _manifest_str_tuple(manifest, "provided_capsules")
    required_capsules = _manifest_object_closure_required_capsules(manifest)
    capsule_requirement_errors = _validate_manifest_source_capsule_requirements(
        manifest,
        manifest_path=manifest_path,
    )
    errors.extend(f"{package}: {error}" for error in capsule_requirement_errors)
    if capsule_requirement_errors:
        # The capsule-requirement check is the single authority for manifest
        # source-path resolution and checksum integrity. When it has already
        # rejected the source set, the runtime-import scan below would only
        # re-derive (and re-report) the identical source-resolution failure, so
        # skip it: the artifact is rejected regardless and its runtime imports
        # are unused once errors are present.
        runtime_python_imports: tuple[str, ...] = ()
    else:
        runtime_python_imports, runtime_import_derivation_errors = (
            _resolve_manifest_runtime_python_imports(
                manifest,
                package=package,
            )
        )
        errors.extend(runtime_import_derivation_errors)
    python_exports = _manifest_dotted_name_tuple(
        manifest,
        "python_exports",
        package=package,
        errors=errors,
    )
    callable_exports = _manifest_callable_exports(
        manifest,
        package=package,
        errors=errors,
    )
    package_source_root = _external_package_source_root(package_dir, package)
    manifest_support_file_sha256 = _manifest_support_file_sha256(
        manifest,
        manifest_path=manifest_path,
        package_source_root=package_source_root,
        errors=errors,
    )
    errors.extend(
        _validate_module_attr_callable_export_custody(
            package=package,
            manifest=manifest,
            manifest_path=manifest_path,
            module_name=module_name,
            callable_exports=callable_exports,
            support_file_sha256=manifest_support_file_sha256,
        )
    )
    binary_required_symbols = _wasm_relocatable_external_symbols(inspection)
    if artifact_kind == "wasm_relocatable_object":
        external_link_classes = dict(WASM_EXTERNAL_NATIVE_LINK_IMPORT_PRIMITIVE_CLASSES)
        if _archive_provider_candidate_symbols(manifest) - set(package_defined_symbols):
            external_link_classes = {
                **wasm_external_link_provider_symbol_classes(target_triple),
                **external_link_classes,
            }
        abi_symbols, abi_symbol_errors = _object_closure_abi_symbol_board(
            manifest,
            external_link_classes=external_link_classes,
            external_symbols=binary_required_symbols,
            package_defined_symbols=package_defined_symbols,
        )
        errors.extend(f"{package}: {error}" for error in abi_symbol_errors)
    else:
        # The generated WASM import/provider surface is not an authority for a
        # native archive's target-toolchain symbols. Native closure and C-API
        # custody are validated independently; the typed native link plan owns
        # final provider resolution for the selected OS/architecture.
        abi_symbols = ()
        external_link_classes = {}
    c_api_symbols, c_api_symbol_errors = _object_closure_c_api_symbol_board(
        manifest,
        external_symbols=binary_required_symbols,
        package_defined_symbols=package_defined_symbols,
    )
    errors.extend(f"{package}: {error}" for error in c_api_symbol_errors)
    direct_symbols = (
        tuple(
            sorted(
                {
                    export.symbol
                    for export in callable_exports
                    if export.binding == "direct_symbol" and export.symbol
                }
            )
        )
        if runtime_linkage == "static_link"
        else ()
    )
    if validated_object_closure is not None:
        errors.extend(
            f"{package}: {error}"
            for error in validate_source_extension_artifact_object_closure(
                artifact_path=artifact_path,
                manifest=manifest,
                required_function_exports=direct_symbols,
                external_link_provider_classes=external_link_classes,
                package_function_signatures=package_function_signatures,
                inspection=inspection,
                validated_closure=validated_object_closure,
            )
        )
    try:
        current_manifest_sha256 = _sha256_file(manifest_path)
    except OSError as exc:
        errors.append(
            f"{package}: extension manifest changed or became unreadable during "
            f"validation: {manifest_path}: {exc}"
        )
    else:
        if current_manifest_sha256 != manifest_snapshot.sha256:
            errors.append(
                f"{package}: extension manifest changed while its artifact plan "
                f"was being validated: {manifest_path}; expected "
                f"{manifest_snapshot.sha256}, got {current_manifest_sha256}"
            )
    if errors:
        return None, errors
    assert c_api_symbols is not None
    package_init_support_file_sha256 = _external_native_support_file_sha256(
        package=package,
        package_dir=package_dir,
        module=module_name,
    )
    # Package-internal Python modules the extension imports dynamically at
    # runtime travel through the same sidecar/support custody as declared
    # support files; only non-package names (stdlib) go to the import-graph
    # closure. Molt never synthesizes package modules from visibility.
    package_prefix = f"{package}."
    runtime_import_support_file_sha256: list[tuple[str, str]] = []
    external_runtime_python_imports: list[str] = []
    runtime_python_import_modules: list[str] = []

    def _package_module_candidate(import_name: str) -> Path | None:
        rel_parts = import_name.split(".")
        module_candidate = package_source_root.joinpath(*rel_parts).with_suffix(".py")
        init_candidate = package_source_root.joinpath(*rel_parts, "__init__.py")
        for candidate in (module_candidate, init_candidate):
            if candidate.is_file():
                return candidate
        return None

    def _package_module_imports(module_name: str, source_path: Path) -> set[str]:
        from molt.cli.syntax_facts import default_syntax_facts_table
        from molt.compiler_analysis.python_namespace_writes import (
            python_package_name,
        )
        from molt.compiler_analysis.python_source_keys import (
            _PythonAstDigestAdmission,
        )

        is_package = source_path.name == "__init__.py"
        try:
            text = source_path.read_text(encoding="utf-8", errors="replace")
            tree = _parse_source_for_target(
                text,
                filename=str(source_path),
                target_python=expected_target_python,
            )
        except (OSError, SyntaxError) as exc:
            errors.append(
                f"{package}: cannot read runtime import source {source_path}: {exc}"
            )
            return set()
        admission = _PythonAstDigestAdmission(tree)
        default_syntax_facts_table().seed_namespace_summary(
            admission,
            text,
            expected_target_python,
            package=python_package_name(module_name, is_package=is_package),
        )
        # This closure captures source files for support custody. Discovery
        # candidates are not sealed execution imports; the product graph still
        # establishes exact source/AST/catalog custody before compiling them.
        projection = _source_import_scan._collect_imports_for_graph(
            tree,
            module_name=module_name,
            is_package=is_package,
            import_scan_mode="module_init",
            target_python=expected_target_python,
            ast_digest_admission=admission,
        )
        names = set(projection.imports) | set(
            projection.dynamic_relative_import_candidates
        )
        return {
            name for name in names if name == package or name.startswith(package_prefix)
        }

    package_init_support_modules = _support_python_module_names(
        package_init_support_file_sha256
    )
    exported_package_init_modules = {
        name for name in python_exports if name in package_init_support_modules
    } | {
        export.module
        for export in callable_exports
        if export.module in package_init_support_modules
    }
    pending_names = list(runtime_python_imports)
    pending_names.extend(sorted(exported_package_init_modules))
    seen_names: set[str] = set()
    while pending_names:
        import_name = pending_names.pop()
        if import_name in seen_names:
            continue
        seen_names.add(import_name)
        if import_name != package and not import_name.startswith(package_prefix):
            external_runtime_python_imports.append(import_name)
            continue
        candidate = _package_module_candidate(import_name)
        if candidate is None:
            # An attested root may be a sibling native extension, not a .py
            # file. Preserve it for exact module-graph admission; only
            # speculative from-import attributes may stop here.
            if import_name in runtime_python_imports:
                external_runtime_python_imports.append(import_name)
            continue
        rel_path = candidate.relative_to(package_source_root).as_posix()
        runtime_import_support_file_sha256.append((rel_path, _sha256_file(candidate)))
        runtime_python_import_modules.append(import_name)
        # The sealed support surface is the transitive package-internal
        # Python closure of every runtime-imported module: its imports run
        # at module exec and need the same sidecar custody.
        pending_names.extend(_package_module_imports(import_name, candidate))
    if errors:
        return None, errors
    support_file_sha256 = tuple(
        sorted(
            {
                *package_init_support_file_sha256,
                *manifest_support_file_sha256,
                *runtime_import_support_file_sha256,
            }
        )
    )
    return (
        _ExternalPackageNativeArtifact(
            package=package,
            module=module_name,
            package_dir=package_dir.resolve(),
            path=artifact_path.resolve(),
            manifest_path=manifest_path.resolve(),
            extension_sha256=actual_extension_sha,
            manifest_sha256=manifest_snapshot.sha256,
            capabilities=tuple(validation.capabilities),
            abi_tag=abi_tag,
            target_triple=target_triple,
            platform_tag=platform_tag,
            init_symbol=init_symbol,
            runtime_linkage=runtime_linkage,
            artifact_kind=artifact_kind,
            link_requirements=(
                link_requirements
                if link_requirements is not None
                else SourceExtensionLinkRequirements(
                    (target_triple or expected_target_triple).lower()
                )
            ),
            support_file_sha256=support_file_sha256,
            provided_capsules=provided_capsules,
            required_capsules=required_capsules,
            python_exports=python_exports,
            callable_exports=callable_exports,
            abi_symbols=abi_symbols,
            c_api_symbols=c_api_symbols,
            runtime_python_imports=tuple(sorted(external_runtime_python_imports)),
            runtime_python_import_modules=tuple(sorted(runtime_python_import_modules)),
        ),
        [],
    )


def _load_external_artifact_manifest(
    *,
    artifact_path: Path,
    package_dir: Path,
) -> tuple[_ExternalArtifactManifestSnapshot | None, list[str]]:
    manifest_path = _find_external_extension_manifest(
        artifact_path=artifact_path,
        package_dir=package_dir,
    )
    if manifest_path is None:
        return (
            None,
            [
                f"native artifact {artifact_path} is missing extension_manifest.json sidecar"
            ],
        )
    try:
        manifest_bytes = manifest_path.read_bytes()
        manifest = json.loads(manifest_bytes.decode("utf-8"))
    except (OSError, UnicodeError, json.JSONDecodeError) as exc:
        return (
            None,
            [f"invalid extension manifest {manifest_path}: {exc}"],
        )
    if not isinstance(manifest, Mapping):
        return (
            None,
            [f"extension manifest {manifest_path} must be an object"],
        )
    return (
        _ExternalArtifactManifestSnapshot(
            path=manifest_path,
            payload=manifest,
            sha256=_sha256_bytes(manifest_bytes),
        ),
        [],
    )


def _external_artifact_requested_target_triple(target: Target | None) -> str:
    return resolve_source_extension_target_plan(
        TargetKind.NATIVE if target is None else target,
        host_platform=sys.platform,
        host_arch=platform.machine(),
    ).target_triple


def _capsule_provider_errors(
    artifacts: Sequence[_ExternalPackageNativeArtifact],
) -> list[str]:
    providers: dict[str, str] = {}
    errors: list[str] = []
    for artifact in artifacts:
        for capsule in artifact.provided_capsules:
            existing = providers.get(capsule)
            if existing is not None and existing != artifact.module:
                errors.append(
                    f"{artifact.package}: capsule {capsule!r} is provided by "
                    f"multiple native artifacts: {existing}, {artifact.module}"
                )
                continue
            providers[capsule] = artifact.module
    return errors


def _missing_capsule_requirements(
    artifacts: Sequence[_ExternalPackageNativeArtifact],
) -> dict[str, tuple[_ExternalPackageNativeArtifact, ...]]:
    provided = {
        capsule for artifact in artifacts for capsule in artifact.provided_capsules
    }
    missing: dict[str, list[_ExternalPackageNativeArtifact]] = {}
    for artifact in artifacts:
        for capsule in artifact.required_capsules:
            if capsule not in provided:
                missing.setdefault(capsule, []).append(artifact)
    return {
        capsule: tuple(sorted(consumers, key=lambda artifact: artifact.module))
        for capsule, consumers in sorted(missing.items())
    }


def _close_external_native_provider_artifacts(
    artifacts: Sequence[_ExternalPackageNativeArtifact],
    provider_candidates: Sequence[_ExternalPackageNativeArtifact],
    mismatched_capsule_providers: Mapping[str, Collection[str]],
    symbol_dependencies: Mapping[tuple[str, Path], Collection[Path]],
) -> tuple[tuple[_ExternalPackageNativeArtifact, ...] | None, list[str]]:
    selected = list(artifacts)
    selected_keys = {(artifact.package, artifact.path) for artifact in selected}
    remaining = {
        (artifact.package, artifact.path): artifact
        for artifact in provider_candidates
        if (artifact.package, artifact.path) not in selected_keys
    }
    while True:
        provider_errors = _capsule_provider_errors(selected)
        if provider_errors:
            return None, provider_errors
        missing = _missing_capsule_requirements(selected)
        to_add: dict[tuple[str, Path], _ExternalPackageNativeArtifact] = {}
        for consumer in selected:
            for path in symbol_dependencies.get((consumer.package, consumer.path), ()):
                key = (consumer.package, path)
                if key not in selected_keys:
                    if key not in remaining:
                        return None, [
                            f"package symbol provider {path} has no validated artifact"
                        ]
                    to_add[key] = remaining[key]
        if not missing and not to_add:
            return tuple(selected), []
        errors: list[str] = []
        for capsule, consumers in missing.items():
            consumer_modules = ", ".join(consumer.module for consumer in consumers)
            consumer_keys = {
                (consumer.runtime_linkage, consumer.target_triple.lower())
                for consumer in consumers
            }
            providers: list[_ExternalPackageNativeArtifact] = []
            incompatible_providers: list[str] = []
            for provider in remaining.values():
                if capsule not in provider.provided_capsules:
                    continue
                provider_key = (
                    provider.runtime_linkage,
                    provider.target_triple.lower(),
                )
                if provider_key in consumer_keys:
                    providers.append(provider)
                else:
                    incompatible_providers.append(
                        f"{provider.module}={provider.runtime_linkage}/"
                        f"{provider.target_triple}"
                    )
            if not providers:
                incompatible_providers.extend(
                    mismatched_capsule_providers.get(capsule, ())
                )
                suffix = ""
                if incompatible_providers:
                    suffix = "; incompatible provider artifact(s): " + ", ".join(
                        sorted(incompatible_providers)
                    )
                consumer_key_text = ", ".join(
                    f"{linkage}/{target}" for linkage, target in sorted(consumer_keys)
                )
                errors.append(
                    "native capsule "
                    f"{capsule!r} required by {consumer_modules} has no "
                    "target-compatible validated provider artifact in the admitted "
                    f"package plan for {consumer_key_text}{suffix}"
                )
                continue
            if len(providers) > 1:
                provider_names = ", ".join(
                    sorted(provider.module for provider in providers)
                )
                errors.append(
                    "native capsule "
                    f"{capsule!r} required by {consumer_modules} has multiple "
                    f"candidate provider artifacts: {provider_names}"
                )
                continue
            provider = providers[0]
            to_add[(provider.package, provider.path)] = provider
        if errors:
            return None, errors
        if not to_add:
            return None, [
                "native capsule provider closure made no progress for "
                + ", ".join(missing)
            ]
        for artifact in sorted(
            to_add.values(),
            key=lambda item: (item.package, item.module, str(item.path)),
        ):
            selected.append(artifact)
            key = (artifact.package, artifact.path)
            selected_keys.add(key)
            remaining.pop(key, None)


@dataclass(frozen=True)
class _ExternalNativeArtifactCandidate:
    package: str
    package_dir: Path
    path: Path
    manifest: _ExternalArtifactManifestSnapshot
    inspection: _SourceExtensionArtifactSymbolInspection

    def variant(self) -> tuple[object, ...]:
        payload = self.manifest.payload
        return (
            self.package,
            self.package_dir,
            str(payload.get("target_triple", "")).strip().lower(),
            *(
                str(payload.get(field, "")).strip()
                for field in (
                    "target_python",
                    "abi_tier",
                    "abi_tag",
                    "platform_tag",
                    "runtime_linkage",
                    "artifact_kind",
                )
            ),
        )


@dataclass(frozen=True)
class _ExternalNativeSymbolProvider:
    candidate: _ExternalNativeArtifactCandidate
    wasm_definition_kinds: tuple[str, ...] | None
    function_signature: tuple[tuple[str, ...], str] | None


def _package_symbol_provider_edges(
    candidates: Sequence[_ExternalNativeArtifactCandidate],
) -> tuple[
    dict[Path, dict[str, _ExternalNativeSymbolProvider]],
    list[str],
]:
    """Resolve one exact same-variant owner per symbol from captured binary facts.

    These are provisional edges, not admission: the plan is returned only after
    every candidate passes ordinary full manifest/byte/closure validation.
    This permits cycles without accepting an unvalidated provider or rescanning.
    """
    index: dict[tuple[object, ...], dict[str, list[_ExternalNativeSymbolProvider]]] = {}
    for candidate in candidates:
        if candidate.manifest.payload.get("runtime_linkage") != "static_link":
            continue
        if candidate.inspection.artifact_digest != candidate.manifest.payload.get(
            "extension_sha256"
        ):
            continue
        symbols = index.setdefault(candidate.variant(), {})
        interface = candidate.inspection.wasm_interface
        definition_kinds: dict[str, list[str]] = {}
        signatures: dict[str, tuple[tuple[str, ...], str]] = {}
        if interface is not None:
            for symbol in interface.linking_symbols.symbols:
                if symbol.is_externally_linkable:
                    definition_kinds.setdefault(symbol.name, []).append(symbol.kind)
            signatures = {
                name: (params, result)
                for name, params, result in interface.function_definition_signatures
            }
        for name in candidate.inspection.defined_symbols:
            symbols.setdefault(name, []).append(
                _ExternalNativeSymbolProvider(
                    candidate,
                    tuple(definition_kinds.get(name, ()))
                    if interface is not None
                    else None,
                    signatures.get(name),
                )
            )
    edges: dict[Path, dict[str, _ExternalNativeSymbolProvider]] = {}
    errors: list[str] = []
    for candidate in candidates:
        selected: dict[str, _ExternalNativeSymbolProvider] = {}
        symbols = index.get(candidate.variant(), {})
        requirements = (
            _wasm_relocatable_external_symbols(candidate.inspection)
            if candidate.inspection.wasm_imports is not None
            else candidate.inspection.undefined_symbols
        )
        interface = candidate.inspection.wasm_interface
        c_api_surface = None
        required_kinds: dict[str, set[str]] = {}
        if interface is not None:
            for symbol in interface.linking_symbols.symbols:
                if not symbol.is_defined:
                    required_kinds.setdefault(symbol.name, set()).add(symbol.kind)
            for item in interface.imports:
                if item.kind == 0:
                    required_kinds.setdefault(item.name, set()).add("function")
        for name in requirements or ():
            providers = {
                provider.candidate.path: provider
                for provider in symbols.get(name, ())
                if provider.candidate.path != candidate.path
            }
            if not providers:
                continue
            if interface is not None:
                reserved = runtime_owned_link_symbol(name, wasm=True)
                if not reserved and is_c_api_symbol(name):
                    if c_api_surface is None:
                        molt_root = _molt_root_for_external_native_scan()
                        c_api_surface, header_path, load_error = (
                            _load_c_api_scan_surface(
                                molt_root,
                                header_path=_c_api_scan_header_for_manifest(
                                    candidate.manifest.payload, molt_root=molt_root
                                ),
                            )
                        )
                        if c_api_surface is None:
                            errors.append(
                                f"{candidate.package}: cannot load package symbol authority {header_path}: {load_error}"
                            )
                            continue
                    reserved = runtime_owned_link_symbol(name, c_api_surface, wasm=True)
                if reserved:
                    errors.append(
                        f"{candidate.package}: package symbol {name!r} collides with "
                        "canonical runtime/link/C-API authority"
                    )
                    continue
            if len(providers) != 1:
                errors.append(
                    f"{candidate.package}: package symbol {name!r} has ambiguous providers: "
                    + ", ".join(str(path) for path in sorted(providers))
                )
                continue
            provider = next(iter(providers.values()))
            if interface is not None:
                definitions = provider.wasm_definition_kinds or ()
                provided_kinds = set(definitions)
                needed = required_kinds.get(name, set())
                if (
                    len(definitions) != 1
                    or len(needed) != 1
                    or needed != provided_kinds
                    or not needed <= {"function", "data"}
                ):
                    errors.append(
                        f"{candidate.package}: package symbol {name!r} kind mismatch: "
                        f"consumer={sorted(needed)!r}, provider={sorted(provided_kinds)!r}"
                    )
                    continue
            selected[name] = provider
        edges[candidate.path] = selected
    return edges, errors


@dataclass(frozen=True)
class _NativeArtifactRefusal:
    """An artifact whose admission failed in a way that matters only when the
    program reaches its module (a missing manifest, another target Python)."""

    package: str
    module: str
    error: str


@dataclass(frozen=True)
class _NativeArtifactCatalog:
    """Every admitted package's native artifacts, validated once per build.

    The compiler's filesystem stage reads the providers and refusals as fixed
    providers. After it settles the program, ``plan`` selects the reached
    artifacts and checks the facts that depend on reachability.
    """

    providers: tuple[_ExternalPackageNativeArtifact, ...]
    refusals: tuple[_NativeArtifactRefusal, ...]
    # Per source-recompiled admitted package: the names its artifacts publish,
    # and the wrong-target candidates a custody error names.
    package_root_providers: Mapping[str, frozenset[str]]
    mismatched_provider_targets: Mapping[str, frozenset[str]]
    mismatched_capsule_providers: Mapping[str, frozenset[str]]
    symbol_dependencies: Mapping[tuple[str, Path], frozenset[Path]]

    def plan(
        self, reached: Collection[str]
    ) -> tuple[_ExternalPackageNativeArtifactPlan | None, list[str]]:
        """The artifacts ``reached`` requires, closed over capsule providers."""
        required = frozenset(reached)
        errors = [
            f"{refusal.package}: {refusal.error}"
            for refusal in self.refusals
            if _external_native_artifact_module_required(
                package=refusal.package,
                module_name=refusal.module,
                required_modules=required,
            )
        ]
        artifacts = [
            artifact
            for artifact in self.providers
            if _external_native_artifact_module_required(
                package=artifact.package,
                module_name=artifact.module,
                required_modules=required,
            )
            or not required.isdisjoint(_native_artifact_provider_names(artifact))
        ]
        for package, providers in sorted(self.package_root_providers.items()):
            if package not in required or any(
                _external_native_provider_reaches_required(
                    provider_name=provider,
                    required_name=package,
                )
                for provider in providers
            ):
                continue
            provider_summary = ", ".join(sorted(providers)) or "<none>"
            mismatched = ", ".join(sorted(self.mismatched_provider_targets[package]))
            target_detail = (
                f" Wrong-target candidates: {mismatched}." if mismatched else ""
            )
            errors.append(
                f"{package}: required source-recompiled package import {package!r} "
                "has no manifest-symbol owner in admitted native artifacts. Child "
                "artifact modules are not package-root import custody; publish "
                f"{package!r} in python_exports before graph/backend admission. "
                "Candidate providers: "
                f"{provider_summary}.{target_detail}"
            )
        if errors:
            return None, errors
        closed_artifacts, capsule_errors = _close_external_native_provider_artifacts(
            artifacts,
            self.providers,
            self.mismatched_capsule_providers,
            self.symbol_dependencies,
        )
        if capsule_errors:
            return None, capsule_errors
        assert closed_artifacts is not None
        return (
            _ExternalPackageNativeArtifactPlan(
                artifacts=tuple(
                    sorted(
                        closed_artifacts, key=lambda item: (item.module, str(item.path))
                    )
                )
            ),
            [],
        )


def _native_artifact_provider_names(
    artifact: _ExternalPackageNativeArtifact,
) -> tuple[str, ...]:
    """The import names an artifact satisfies: its module, its python_exports
    and the names of its callable exports."""
    return (
        artifact.module,
        *artifact.python_exports,
        *(f"{export.module}.{export.name}" for export in artifact.callable_exports),
    )


def _external_package_native_artifact_catalog(
    *,
    external_module_roots: Sequence[Path],
    admitted_packages: Collection[str],
    target: Target | None,
    target_python: TargetPythonVersion = _DEFAULT_TARGET_PYTHON_VERSION,
) -> tuple[_NativeArtifactCatalog | None, list[str]]:
    """Validate every admitted package's artifacts once. An error here fails
    the build whatever the program reaches."""
    errors: list[str] = []
    errors.extend(
        _external_package_native_artifact_candidate_errors(
            external_module_roots=external_module_roots,
            admitted_packages=admitted_packages,
        )
    )
    if errors:
        return None, errors
    refusals: list[_NativeArtifactRefusal] = []
    provider_candidates: list[_ExternalPackageNativeArtifact] = []
    candidates: list[_ExternalNativeArtifactCandidate] = []
    symbol_dependencies: dict[tuple[str, Path], frozenset[Path]] = {}
    recompiled_packages = {
        package
        for package in admitted_packages
        if _source_recompiled_external_package_root(package) is not None
    }
    package_root_providers: dict[str, set[str]] = {
        package: set() for package in recompiled_packages
    }
    provider_identities: dict[tuple[str, str], tuple[Path, str, str]] = {}
    mismatched_provider_targets: dict[str, set[str]] = {
        package: set() for package in recompiled_packages
    }
    mismatched_capsule_providers: dict[str, set[str]] = {}
    requested_target_triple: str | None = None
    for package in sorted(admitted_packages):
        for root in external_module_roots:
            package_dir = _external_package_dir(root.resolve(), package)
            if package_dir is None:
                continue
            artifact_paths = _iter_external_package_native_artifacts(package_dir)
            for artifact_path in artifact_paths:
                if requested_target_triple is None:
                    try:
                        requested_target_triple = (
                            _external_artifact_requested_target_triple(target)
                        )
                    except (RuntimeError, ValueError) as exc:
                        return None, [
                            "external native artifacts do not support compiler "
                            f"target {target_name(TargetKind.NATIVE if target is None else target)!r}: {exc}"
                        ]
                module_name = _external_extension_module_name(
                    package=package,
                    package_dir=package_dir,
                    artifact_path=artifact_path,
                )
                manifest_snapshot, manifest_errors = _load_external_artifact_manifest(
                    artifact_path=artifact_path,
                    package_dir=package_dir,
                )
                if manifest_errors:
                    if manifest_snapshot is None:
                        refusals.extend(
                            _NativeArtifactRefusal(package, module_name, error)
                            for error in manifest_errors
                        )
                    else:
                        errors.extend(
                            f"{package}: {error}" for error in manifest_errors
                        )
                    continue
                assert manifest_snapshot is not None
                manifest_path = manifest_snapshot.path
                manifest = manifest_snapshot.payload
                artifact_target_triple = manifest.get("target_triple")
                if (
                    not isinstance(artifact_target_triple, str)
                    or not artifact_target_triple.strip()
                ):
                    errors.append(
                        f"{package}: extension manifest {manifest_path} has no "
                        "target_triple authority"
                    )
                    continue
                artifact_target_triple = artifact_target_triple.strip().lower()
                if artifact_target_triple != requested_target_triple:
                    if package in mismatched_provider_targets:
                        mismatched_provider_targets[package].add(
                            f"{module_name}={artifact_target_triple}"
                        )
                    runtime_linkage = manifest.get("runtime_linkage")
                    linkage = (
                        runtime_linkage.strip()
                        if isinstance(runtime_linkage, str) and runtime_linkage.strip()
                        else "<unknown>"
                    )
                    for capsule in _manifest_str_tuple(manifest, "provided_capsules"):
                        mismatched_capsule_providers.setdefault(capsule, set()).add(
                            f"{module_name}={linkage}/{artifact_target_triple}"
                        )
                    continue
                artifact_target_python = manifest.get("target_python")
                if (
                    not isinstance(artifact_target_python, str)
                    or not artifact_target_python.strip()
                ):
                    errors.append(
                        f"{package}: extension manifest {manifest_path} has no "
                        "target_python authority"
                    )
                    continue
                artifact_target_python = artifact_target_python.strip()
                if artifact_target_python != target_python.tag:
                    candidate = (
                        f"{module_name}={artifact_target_triple}/"
                        f"{artifact_target_python}"
                    )
                    if package in mismatched_provider_targets:
                        mismatched_provider_targets[package].add(candidate)
                    refusals.append(
                        _NativeArtifactRefusal(
                            package,
                            module_name,
                            f"native artifact target Python "
                            f"{artifact_target_python!r} for {module_name!r} does "
                            f"not match requested target {target_python.tag!r}",
                        )
                    )
                    runtime_linkage = manifest.get("runtime_linkage")
                    linkage = (
                        runtime_linkage.strip()
                        if isinstance(runtime_linkage, str) and runtime_linkage.strip()
                        else "<unknown>"
                    )
                    for capsule in _manifest_str_tuple(manifest, "provided_capsules"):
                        mismatched_capsule_providers.setdefault(capsule, set()).add(
                            f"{module_name}={linkage}/{artifact_target_triple}/"
                            f"{artifact_target_python}"
                        )
                    continue
                try:
                    inspection = _inspect_source_extension_artifact_symbols(
                        artifact_path,
                        target_triple=artifact_target_triple,
                        aggregate_linker_closure=True,
                    )
                except (OSError, ValueError, RuntimeError) as exc:
                    errors.append(f"{package}: cannot inspect {artifact_path}: {exc}")
                    continue
                if inspection is None or inspection.artifact_digest is None:
                    errors.append(
                        f"{package}: cannot inspect native artifact {artifact_path}"
                    )
                    continue
                candidates.append(
                    _ExternalNativeArtifactCandidate(
                        package,
                        package_dir,
                        artifact_path,
                        manifest_snapshot,
                        inspection,
                    )
                )
    symbol_edges, symbol_errors = _package_symbol_provider_edges(candidates)
    errors.extend(symbol_errors)
    for candidate in candidates:
        assert requested_target_triple is not None
        package = candidate.package
        selected_providers = symbol_edges[candidate.path]
        package_function_signatures = {
            name: provider.function_signature
            for name, provider in selected_providers.items()
            if provider.function_signature is not None
        }
        symbol_dependencies[(package, candidate.path)] = frozenset(
            provider.candidate.path for provider in selected_providers.values()
        )
        artifact, artifact_errors = _validate_external_package_native_artifact(
            package=package,
            package_dir=candidate.package_dir,
            artifact_path=candidate.path,
            manifest_snapshot=candidate.manifest,
            inspection=candidate.inspection,
            package_function_signatures=package_function_signatures,
            expected_target_triple=requested_target_triple,
            expected_target_python=target_python,
            package_defined_symbols=frozenset(selected_providers),
        )
        errors.extend(artifact_errors)
        if artifact is None:
            continue
        module_key = (package, artifact.module)
        identity = (
            artifact.path,
            artifact.extension_sha256,
            artifact.manifest_sha256,
        )
        previous = provider_identities.get(module_key)
        if previous is not None:
            if previous[0] != identity[0] and previous[1:] != identity[1:]:
                errors.append(
                    f"{package}: conflicting native artifact providers for "
                    f"{artifact.module!r}: {previous[0]} "
                    f"(artifact={previous[1]}, manifest={previous[2]}) vs "
                    f"{identity[0]} (artifact={identity[1]}, "
                    f"manifest={identity[2]}). Module-root order is not "
                    "provider authority; publish one canonical package seal."
                )
            continue
        provider_identities[module_key] = identity
        provider_candidates.append(artifact)
        if package in package_root_providers:
            package_root_providers[package].update(
                _native_artifact_provider_names(artifact)
            )
    if errors:
        return None, errors
    return (
        _NativeArtifactCatalog(
            providers=tuple(provider_candidates),
            refusals=tuple(refusals),
            package_root_providers={
                package: frozenset(names)
                for package, names in package_root_providers.items()
            },
            mismatched_provider_targets={
                package: frozenset(names)
                for package, names in mismatched_provider_targets.items()
            },
            mismatched_capsule_providers={
                capsule: frozenset(names)
                for capsule, names in mismatched_capsule_providers.items()
            },
            symbol_dependencies=symbol_dependencies,
        ),
        [],
    )


def _external_native_artifact_error_summary(
    errors: Sequence[str],
    *,
    limit: int = 12,
) -> str:
    if len(errors) <= limit:
        return "; ".join(errors)
    shown = "; ".join(errors[:limit])
    remaining = len(errors) - limit
    return (
        f"{shown}; ... and {remaining} more external native artifact custody error(s)."
    )


def _first_external_package_native_source_marker(package_dir: Path) -> Path | None:
    for current_root, dirnames, filenames in os.walk(package_dir):
        dirnames[:] = sorted(
            dirname
            for dirname in dirnames
            if dirname not in _EXTERNAL_PACKAGE_NATIVE_ARTIFACT_EXCLUDED_DIRS
            and not (Path(current_root) / dirname).is_symlink()
        )
        current = Path(current_root)
        for filename in sorted(filenames):
            path = current / filename
            if path.is_symlink():
                continue
            lowered = filename.lower()
            if _is_external_package_native_artifact(path) or any(
                lowered.endswith(suffix)
                for suffix in _EXTERNAL_PACKAGE_NATIVE_SOURCE_SUFFIXES
            ):
                return path.resolve()
    return None


def _manifest_is_wasm_static_link_artifact(manifest: Mapping[str, Any]) -> bool:
    if manifest.get("loader_kind") != "libmolt_source":
        return False
    if manifest.get("runtime_linkage") != "static_link":
        return False
    artifact_kind = manifest.get("artifact_kind")
    if artifact_kind not in {"wasm_relocatable_object", "static_archive"}:
        return False
    target_triple = manifest.get("target_triple")
    return isinstance(target_triple, str) and target_triple.lower().startswith("wasm32")


def _external_package_has_wasm_static_link_artifact(package_dir: Path) -> bool:
    for artifact_path in _iter_external_package_native_artifacts(package_dir):
        manifest_path = _find_external_extension_manifest(
            artifact_path=artifact_path,
            package_dir=package_dir,
        )
        if manifest_path is None:
            continue
        try:
            manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
        except (OSError, json.JSONDecodeError):
            continue
        if isinstance(manifest, Mapping) and _manifest_is_wasm_static_link_artifact(
            manifest
        ):
            return True
    return False


def _wasm_static_link_artifact_export_names(
    *,
    package: str,
    package_dir: Path,
    artifact_path: Path,
) -> tuple[str, ...]:
    manifest_path = _find_external_extension_manifest(
        artifact_path=artifact_path,
        package_dir=package_dir,
    )
    if manifest_path is None:
        return ()
    try:
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError):
        return ()
    if not isinstance(manifest, Mapping):
        return ()
    if not _manifest_is_wasm_static_link_artifact(manifest):
        return ()
    errors: list[str] = []
    python_exports = _manifest_dotted_name_tuple(
        manifest,
        "python_exports",
        package=package,
        errors=errors,
    )
    callable_exports = _manifest_callable_exports(
        manifest,
        package=package,
        errors=errors,
    )
    return (
        *python_exports,
        *(export.qualified_name for export in callable_exports),
    )


def _wasm_external_package_export_custody_errors(
    *,
    external_module_roots: Sequence[Path],
    admitted_packages: Collection[str],
) -> list[str]:
    errors: list[str] = []
    for package in sorted(admitted_packages):
        native_root = _source_recompiled_external_package_root(package)
        if native_root is None:
            continue
        package_dirs: list[Path] = []
        static_artifacts: list[Path] = []
        exported_names: set[str] = set()
        for root in external_module_roots:
            package_dir = _external_package_dir(root.resolve(), package)
            if package_dir is None:
                continue
            package_dirs.append(package_dir)
            for artifact_path in _iter_external_package_native_artifacts(package_dir):
                manifest_path = _find_external_extension_manifest(
                    artifact_path=artifact_path,
                    package_dir=package_dir,
                )
                if manifest_path is None:
                    continue
                try:
                    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
                except (OSError, json.JSONDecodeError):
                    continue
                if not isinstance(manifest, Mapping):
                    continue
                if not _manifest_is_wasm_static_link_artifact(manifest):
                    continue
                static_artifacts.append(artifact_path.resolve())
                exported_names.update(
                    _wasm_static_link_artifact_export_names(
                        package=package,
                        package_dir=package_dir,
                        artifact_path=artifact_path,
                    )
                )
        if not static_artifacts or exported_names:
            continue
        roots = ", ".join(str(path) for path in package_dirs)
        artifacts = ", ".join(str(path) for path in sorted(static_artifacts))
        errors.append(
            f"{package}: admitted WASM source-recompiled package root "
            f"{native_root!r} has static_link libmolt_source artifacts but no "
            "manifest-declared python_exports or callable_exports. Import "
            f"visibility for {package!r} must not select native artifacts by "
            "directory ancestry; publish package-symbol export custody in "
            "extension_manifest.json so reachable object closure can stay "
            f"tree-shaken. Artifacts: {artifacts}. Roots: {roots}"
        )
    return errors


def _wasm_external_package_native_source_errors(
    *,
    external_module_roots: Sequence[Path],
    admitted_packages: Collection[str],
) -> list[str]:
    errors: list[str] = []
    for package in sorted(admitted_packages):
        package_dirs: list[Path] = []
        first_marker: Path | None = None
        has_wasm_static_link_artifact = False
        for root in external_module_roots:
            package_dir = _external_package_dir(root.resolve(), package)
            if package_dir is None:
                continue
            package_dirs.append(package_dir)
            marker = _first_external_package_native_source_marker(package_dir)
            if marker is not None and first_marker is None:
                first_marker = marker
            if _external_package_has_wasm_static_link_artifact(package_dir):
                has_wasm_static_link_artifact = True
        if first_marker is None or has_wasm_static_link_artifact:
            continue
        roots = ", ".join(str(path) for path in package_dirs)
        errors.append(
            f"{package}: admitted WASM external static package contains "
            f"native source/artifact marker {first_marker} but has no wasm32 "
            "static_link libmolt_source artifact manifest in its admitted "
            "package roots. Source roots alone are not linkable for WASM; "
            "publish source-recompiled native artifacts with extension_manifest.json "
            f"and python_exports for package symbols before admission. Roots: {roots}"
        )
    return errors


def _resolve_import_admission_policy(
    *,
    external_module_roots: Sequence[Path],
    program_module_roots: Sequence[Path],
    json_output: bool,
    target: Target | None = None,
) -> tuple[_ImportAdmissionPolicy | None, _CliFailure | None]:
    """The admitted packages and their source custody. Native artifacts are
    validated by ``_external_package_native_artifact_catalog``."""
    packages, error = _parse_external_static_packages(
        os.environ.get("MOLT_EXTERNAL_STATIC_PACKAGES", "")
    )
    if error is not None:
        return None, _fail(error, json_output, command="build")
    candidate_errors = _external_package_native_artifact_candidate_errors(
        external_module_roots=external_module_roots,
        admitted_packages=packages,
    )
    if candidate_errors:
        return None, _fail(
            "External static package native-artifact custody errors: "
            + _external_native_artifact_error_summary(candidate_errors),
            json_output,
            command="build",
        )
    if target is not None and is_wasm_target(target):
        wasm_native_source_errors = _wasm_external_package_native_source_errors(
            external_module_roots=external_module_roots,
            admitted_packages=packages,
        )
        if wasm_native_source_errors:
            return None, _fail(
                "External static package native-artifact custody errors: "
                + _external_native_artifact_error_summary(wasm_native_source_errors),
                json_output,
                command="build",
            )
        wasm_export_custody_errors = _wasm_external_package_export_custody_errors(
            external_module_roots=external_module_roots,
            admitted_packages=packages,
        )
        if wasm_export_custody_errors:
            return None, _fail(
                "External static package native-artifact custody errors: "
                + _external_native_artifact_error_summary(wasm_export_custody_errors),
                json_output,
                command="build",
            )
    return _ImportAdmissionPolicy(
        external_roots=tuple(external_module_roots),
        program_roots=tuple(program_module_roots),
        admitted_external_packages=packages,
        native_artifact_source_packages=(
            _native_artifact_source_packages_for_admission(packages)
        ),
    ), None


def _external_package_source_root(package_dir: Path, package: str) -> Path:
    resolved = package_dir.resolve()
    package_parts = tuple(part for part in package.split(".") if part)
    if (
        package_parts
        and len(resolved.parts) >= len(package_parts)
        and tuple(resolved.parts[-len(package_parts) :]) == package_parts
    ):
        return resolved.parents[len(package_parts) - 1]
    return resolved.parent


def _external_native_support_source_paths_for(
    *,
    package: str,
    package_dir: Path,
    module: str,
) -> tuple[Path, ...]:
    out: list[Path] = []
    seen: set[Path] = set()

    def add(path: Path) -> None:
        resolved = path.resolve()
        if resolved not in seen:
            seen.add(resolved)
            out.append(path)

    package_source_root = _external_package_source_root(package_dir, package)
    module_parent_parts = tuple(part for part in module.split(".")[:-1] if part)
    for index in range(1, len(module_parent_parts) + 1):
        init_path = package_source_root.joinpath(
            *module_parent_parts[:index],
            "__init__.py",
        )
        add(init_path)

    return tuple(out)


def _external_native_support_source_paths(
    artifact: _ExternalPackageNativeArtifact,
) -> tuple[Path, ...]:
    out: list[Path] = []
    seen: set[Path] = set()

    def add(path: Path) -> None:
        resolved = path.resolve()
        if resolved not in seen:
            seen.add(resolved)
            out.append(path)

    for path in _external_native_support_source_paths_for(
        package=artifact.package,
        package_dir=artifact.package_dir,
        module=artifact.module,
    ):
        add(path)
    package_source_root = _external_package_source_root(
        artifact.package_dir,
        artifact.package,
    )
    for rel_path, _sha256 in artifact.support_file_sha256:
        add(package_source_root / Path(rel_path))
    return tuple(out)


def _external_native_support_file_sha256(
    *,
    package: str,
    package_dir: Path,
    module: str,
) -> tuple[tuple[str, str], ...]:
    package_source_root = _external_package_source_root(package_dir, package)
    support: list[tuple[str, str]] = []
    for source_path in _external_native_support_source_paths_for(
        package=package,
        package_dir=package_dir,
        module=module,
    ):
        if not source_path.is_file():
            continue
        rel_path = (
            source_path.resolve().relative_to(package_source_root.resolve()).as_posix()
        )
        support.append((rel_path, _sha256_file(source_path).lower()))
    return tuple(sorted(support))


def _external_native_disallowed_shim_source_paths(
    artifact: _ExternalPackageNativeArtifact,
) -> tuple[Path, ...]:
    out: list[Path] = []
    seen: set[Path] = set()

    def add(path: Path) -> None:
        resolved = path.resolve()
        if resolved not in seen:
            seen.add(resolved)
            out.append(path)

    artifact_path = artifact.path
    add(artifact_path.with_name(f"{artifact_path.name}.molt.py"))
    add(artifact_path.with_name(f"{artifact_path.name}.py"))
    stripped = artifact_path.with_suffix("")
    if stripped != artifact_path:
        add(stripped.with_name(f"{stripped.name}.molt.py"))
        add(stripped.with_name(f"{stripped.name}.py"))
        for marker in (".cpython-", ".abi", ".cp"):
            marker_index = stripped.name.rfind(marker)
            if marker_index > 0:
                prefix_name = stripped.name[:marker_index]
                add(stripped.with_name(f"{prefix_name}.molt.py"))
                add(stripped.with_name(f"{prefix_name}.py"))
    if artifact_path.parent.name == "__pycache__":
        parent = artifact_path.parent.parent
        stem = artifact_path.name.rsplit(".", 1)[0]
        module_stem = stem.split(".", 1)[0]
        if module_stem:
            add(parent / f"{module_stem}.molt.py")
            add(parent / f"{module_stem}.py")
    local_name = artifact.module.rsplit(".", 1)[-1]
    if local_name:
        add(artifact_path.parent / f"{local_name}.molt.py")
        add(artifact_path.parent / f"{local_name}.py")
        add(artifact_path.parent / local_name / "__init__.molt.py")
        add(artifact_path.parent / local_name / "__init__.py")
    if artifact_path.name.startswith("__init__."):
        add(artifact_path.parent / "__init__.molt.py")
        add(artifact_path.parent / "__init__.py")
    return tuple(out)


def _external_staged_path_for_source(
    *,
    runtime_root: Path,
    package_source_root: Path,
    source_path: Path,
) -> Path:
    resolved_source = source_path.resolve()
    try:
        relative = resolved_source.relative_to(package_source_root)
    except ValueError as exc:
        raise OSError(
            f"external native support path escapes admitted package root: {source_path}"
        ) from exc
    return runtime_root / relative


def _remove_staged_external_candidate(path: Path) -> None:
    with contextlib.suppress(OSError):
        if path.exists() or path.is_symlink():
            _remove_file_or_tree(path)


def _stage_external_native_required_file(
    *,
    source_path: Path,
    staged_path: Path,
    expected_sha256: str,
    label: str,
) -> None:
    expected = expected_sha256.lower()
    actual = _sha256_file(source_path).lower()
    if actual != expected:
        raise OSError(
            f"External native artifact {label} checksum changed before staging: "
            f"{source_path} expected {expected}, got {actual}"
        )
    if staged_path.is_file() and _sha256_file(staged_path).lower() == expected:
        # The stage is content-addressed by the plan digest, so a matching file
        # is this exact artifact. Reuse it: replacing it would fail on Windows
        # while a concurrent build holds it open.
        return
    _atomic_copy_file(source_path, staged_path)
    staged = _sha256_file(staged_path).lower()
    if staged != expected:
        _remove_staged_external_candidate(staged_path)
        raise OSError(
            f"External native artifact {label} changed during staging: "
            f"{source_path} expected {expected}, staged {staged}"
        )


def _stage_external_native_support_files(
    artifact: _ExternalPackageNativeArtifact,
    *,
    runtime_root: Path,
    package_source_root: Path,
) -> tuple[Path, ...]:
    staged_paths: list[Path] = []
    expected_support = dict(artifact.support_file_sha256)
    for source_path in _external_native_support_source_paths(artifact):
        staged_path = _external_staged_path_for_source(
            runtime_root=runtime_root,
            package_source_root=package_source_root,
            source_path=source_path,
        )
        rel_path = (
            source_path.resolve().relative_to(package_source_root.resolve()).as_posix()
        )
        if source_path.is_file():
            expected_sha256 = expected_support.get(rel_path)
            if expected_sha256 is None:
                raise OSError(
                    "External native support file appeared after plan resolution: "
                    f"{source_path}"
                )
            _stage_external_native_required_file(
                source_path=source_path,
                staged_path=staged_path,
                expected_sha256=expected_sha256,
                label=f"support file {rel_path}",
            )
            staged_paths.append(staged_path)
        elif rel_path in expected_support:
            raise OSError(
                "External native support file disappeared after plan resolution: "
                f"{source_path}"
            )
        else:
            _remove_staged_external_candidate(staged_path)
    for source_path in _external_native_disallowed_shim_source_paths(artifact):
        staged_path = _external_staged_path_for_source(
            runtime_root=runtime_root,
            package_source_root=package_source_root,
            source_path=source_path,
        )
        _remove_staged_external_candidate(staged_path)
    return tuple(staged_paths)


def _external_native_link_requirements(
    artifacts: Sequence[_StagedExternalPackageNativeArtifact],
    *,
    target_triple: str,
) -> SourceExtensionLinkRequirements:
    """Project admitted artifacts and dependencies into one ordered link stream.

    A primary archive contains the already-admitted eager object closure, not
    a lazy source library. Its members must survive on every target, including
    ELF constructor-only units. Dependency loading/group policies remain exact.
    Support files are runtime data; only declared link inputs reach the linker.
    """
    plans: list[SourceExtensionLinkRequirements] = []
    for artifact in artifacts:
        if artifact.runtime_linkage != "static_link" or artifact.artifact_kind not in {
            "static_archive",
            "wasm_relocatable_object",
        }:
            raise ValueError(
                "External native link requires admitted static artifacts: "
                f"{artifact.module}={artifact.runtime_linkage}/{artifact.artifact_kind}"
            )
        roots = {
            export.symbol
            for export in artifact.callable_exports
            if export.binding == "direct_symbol" and export.symbol
        }
        if artifact.init_symbol:
            roots.add(artifact.init_symbol)
        # Manifest callable names are C names; typed retained symbols are raw
        # linker names, including Mach-O's ABI-leading underscore.
        if (
            source_extension_link_dialect(artifact.target_triple)
            is SourceExtensionLinkDialect.MACHO
        ):
            roots = {"_" + symbol for symbol in roots}
        plans.append(
            SourceExtensionLinkRequirements(
                artifact.target_triple,
                (
                    SourceExtensionLinkInput(
                        str(artifact.staged_path.resolve(strict=True)),
                        artifact.extension_sha256,
                        SourceExtensionLinkLoadingPolicy.ALL_MEMBERS
                        if artifact.artifact_kind == "static_archive"
                        else SourceExtensionLinkLoadingPolicy.DEFAULT,
                    ),
                ),
                tuple(sorted(roots)),
            )
        )
        plans.append(artifact.link_requirements)
    return merge_source_extension_link_requirements(plans, target_triple=target_triple)


def _stage_external_native_link_inputs(
    artifact: _ExternalPackageNativeArtifact,
    *,
    runtime_root: Path,
    package_source_root: Path,
) -> tuple[tuple[str, Path], ...]:
    staged_paths: list[tuple[str, Path]] = []
    for link_input in artifact.link_requirements.inputs:
        relative_path = link_input.path
        expected_sha256 = link_input.sha256
        relative = Path(relative_path)
        candidates = (
            artifact.manifest_path.parent / relative,
            artifact.package_dir / relative,
        )
        source_path = next(
            (candidate.resolve() for candidate in candidates if candidate.is_file()),
            None,
        )
        if source_path is None:
            raise OSError(
                "External native link input disappeared after plan resolution: "
                f"{relative_path}"
            )
        package_dir = artifact.package_dir.resolve()
        if not (source_path == package_dir or source_path.is_relative_to(package_dir)):
            raise OSError(
                "External native link input escaped package custody after plan "
                f"resolution: {source_path}"
            )
        staged_path = _external_staged_path_for_source(
            runtime_root=runtime_root,
            package_source_root=package_source_root,
            source_path=source_path,
        )
        _stage_external_native_required_file(
            source_path=source_path,
            staged_path=staged_path,
            expected_sha256=expected_sha256,
            label=f"link input {relative_path}",
        )
        staged_paths.append((relative_path, staged_path))
    return tuple(staged_paths)


def _stage_external_package_native_artifacts_for_build(
    native_artifact_plan: _ExternalPackageNativeArtifactPlan,
    *,
    artifacts_root: Path,
) -> tuple[_StagedExternalPackageNativeArtifact, ...]:
    if not native_artifact_plan.artifacts:
        return ()
    runtime_root = (
        artifacts_root / "external_static_packages" / native_artifact_plan.digest()
    )
    staged_artifacts: list[_StagedExternalPackageNativeArtifact] = []
    for artifact in native_artifact_plan.artifacts:
        package_source_root = _external_package_source_root(
            artifact.package_dir,
            artifact.package,
        )
        staged_path = _external_staged_path_for_source(
            runtime_root=runtime_root,
            package_source_root=package_source_root,
            source_path=artifact.path,
        )
        staged_manifest_path = _external_staged_path_for_source(
            runtime_root=runtime_root,
            package_source_root=package_source_root,
            source_path=artifact.manifest_path,
        )
        _stage_external_native_required_file(
            source_path=artifact.path,
            staged_path=staged_path,
            expected_sha256=artifact.extension_sha256,
            label="extension",
        )
        _stage_external_native_required_file(
            source_path=artifact.manifest_path,
            staged_path=staged_manifest_path,
            expected_sha256=artifact.manifest_sha256,
            label="manifest",
        )
        staged_support_paths = _stage_external_native_support_files(
            artifact,
            runtime_root=runtime_root,
            package_source_root=package_source_root,
        )
        staged_link_inputs = _stage_external_native_link_inputs(
            artifact,
            runtime_root=runtime_root,
            package_source_root=package_source_root,
        )
        staged_link_requirements = relocate_source_extension_link_inputs(
            artifact.link_requirements,
            relocated_paths=dict(staged_link_inputs),
        )
        staged_link_input_paths = tuple(path for _relative, path in staged_link_inputs)
        staged_artifacts.append(
            _StagedExternalPackageNativeArtifact(
                package=artifact.package,
                module=artifact.module,
                runtime_root=runtime_root,
                source_path=artifact.path,
                source_manifest_path=artifact.manifest_path,
                staged_path=staged_path,
                staged_manifest_path=staged_manifest_path,
                staged_support_paths=staged_support_paths,
                extension_sha256=artifact.extension_sha256,
                manifest_sha256=artifact.manifest_sha256,
                capabilities=artifact.capabilities,
                abi_tag=artifact.abi_tag,
                target_triple=artifact.target_triple,
                platform_tag=artifact.platform_tag,
                init_symbol=artifact.init_symbol,
                runtime_linkage=artifact.runtime_linkage,
                artifact_kind=artifact.artifact_kind,
                link_requirements=staged_link_requirements,
                staged_link_input_paths=staged_link_input_paths,
                support_file_sha256=artifact.support_file_sha256,
                provided_capsules=artifact.provided_capsules,
                required_capsules=artifact.required_capsules,
                python_exports=artifact.python_exports,
                callable_exports=artifact.callable_exports,
                abi_symbols=artifact.abi_symbols,
                c_api_symbols=artifact.c_api_symbols,
            )
        )
    return tuple(staged_artifacts)


def _external_native_artifact_output_custody_error(
    *,
    native_artifact_plan: _ExternalPackageNativeArtifactPlan,
    output_layout: _BuildOutputLayout,
    target: Target,
) -> str | None:
    if not native_artifact_plan.artifacts:
        return None
    if not output_layout.is_wasm and output_layout.emit_mode == "bin":
        expected_target = (output_layout.target_triple or _host_target_triple()).lower()
        mismatches = [
            f"{artifact.module}={artifact.target_triple}"
            for artifact in native_artifact_plan.artifacts
            if artifact.target_triple.lower() != expected_target
        ]
        if mismatches:
            return (
                "External static package native-artifact target mismatch: "
                f"expected {expected_target}; " + ", ".join(mismatches)
            )
        linkage_mismatches = [
            f"{artifact.module}={artifact.runtime_linkage}/{artifact.artifact_kind}"
            for artifact in native_artifact_plan.artifacts
            if artifact.runtime_linkage != "static_link"
            or artifact.artifact_kind != "static_archive"
        ]
        if linkage_mismatches:
            return (
                "External static package native binary output requires "
                "static_link static_archive artifacts: " + ", ".join(linkage_mismatches)
            )
        return None
    if output_layout.is_wasm and (output_layout.linked or output_layout.split_runtime):
        mismatches = [
            f"{artifact.module}={artifact.runtime_linkage}/"
            f"{artifact.artifact_kind}/{artifact.target_triple}"
            for artifact in native_artifact_plan.artifacts
            if artifact.runtime_linkage != "static_link"
            or artifact.artifact_kind
            not in {
                "wasm_relocatable_object",
                "static_archive",
            }
            or not artifact.target_triple.lower().startswith("wasm32")
        ]
        if mismatches:
            return (
                "Linked WASM external static packages require wasm32 static_link "
                "libmolt_source artifacts: " + ", ".join(mismatches)
            )
        return None
    packages = ", ".join(
        sorted({artifact.package for artifact in native_artifact_plan.artifacts})
    )
    return (
        "External static packages require native binary output with target-matched "
        "static_link archives, or linked WASM output with wasm32 static_link "
        "artifacts. "
        f"Unsupported target/emit combination: target={target_name(target)}, "
        f"emit={output_layout.emit_mode}, packages={packages}."
    )
