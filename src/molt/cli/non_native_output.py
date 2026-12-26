from __future__ import annotations

from molt.backend_protocol import BackendEmissionOrigin
from molt._wasm_runtime_exports import (
    wasm_runtime_lifetime_export_names,
    wasm_output_runtime_export_names,
)
from molt._wasm_abi_generated import (
    WASM_EXECUTION_MANIFEST_VERSION,
    RUNTIME_EXECUTION_ABIS,
    ATTACHED_EXECUTION_CONTEXT_ABI_FINGERPRINT,
    ATTACHED_EXECUTION_CONTEXT_ABI_SUFFIX,
    ATTACHED_EXECUTION_CONTEXT_ABI_SECTION,
    ATTACHED_CONTEXT_THREAD_RECORD_OFFSET,
    compiled_execution_symbol,
)
from molt.wasm_artifact import (
    require_current_wasm_execution_manifest,
    verify_wasm_execution_manifest_module,
    wasm_execution_manifest_launch,
)

import contextlib
from dataclasses import replace
import datetime as dt
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import time
import uuid
from pathlib import Path
from typing import Any, Callable, Collection, Mapping, TypedDict

from molt.capability_manifest import ResolvedRuntimePolicy
from molt import artifact_publication, input_report
from molt.durable_file_identity import StatToken
from molt.wasm_bundle import BundleManifest, write_wasm_bundle
from molt.wasm_optimizer_identity import (
    load_wasm_optimizer_attestation,
    wasm_optimizer_attestation_path,
    wasm_optimizer_cache_fact,
)


from molt.artifact_publication import copy_reconstructible_artifact
from molt.file_publication import staged_file_path
from molt.exact_json import canonical_json_bytes, encode_exact
from molt.source_root import installed_distribution_root
from molt._wasm_abi_generated import (
    WASM_ESSENTIAL_EXPORTS,
    WASM_PUBLIC_C_API_FUNCTION_SIGNATURES,
)
from molt.cli import wasm_link_inputs, wasm_toolchain
from molt.cli.app_export_contract import app_export_symbol_map, load_app_export_contract
from molt.browser_asset_closure import (
    BROWSER_WASM_ENTRY_ASSETS,
    browser_asset_manifest_keys,
    wasm_loader_asset_closure,
    wasm_loader_asset_payloads,
)
from molt.cli import link_fingerprints
from molt.cli.wasm_final_link_cache import (
    final_link_cache_entry,
    final_link_cache_key,
    ensure_final_link_result,
)
from molt.cli.link_selection_admission import link_selection_policy
from molt.cli.wasm_deployment import (
    WasmDeploymentGeneration,
    WasmDeploymentPlan,
    WasmDeploymentSources,
)
from molt.link_outputs import validate_link_output_paths, wasm_link_output_paths
from molt.cli.atomic_io import (
    _atomic_copy_file,
    _atomic_write_json,
    _remove_file_or_tree,
)
from molt.cli.browser_target_features import (
    TARGET_FEATURE_MANIFEST_ASSET_NAME,
    browser_target_feature_metadata,
)
from molt.cli.backend_artifact_contract import (
    BackendArtifactContract,
    BackendArtifactKind,
    BackendArtifactValidation,
    wasm_relocatable_object_error,
)
from molt.cli.command_runtime import _run_completed_command
from molt.cli.external_native import (
    _external_native_link_requirements,
    _stage_external_package_native_artifacts_for_build,
)
from molt.cli.build_request import BuildProfile
from molt.cli.models import (
    _ExternalPackageNativeArtifactPlan,
    _PreparedNonNativeResult,
    _RuntimeArtifactState,
    _StagedExternalPackageNativeArtifact,
)
from molt.cli.output import (
    CliFailure as _CliFailure,
    fail as _fail,
    subprocess_output_text,
)
from molt.cli.python_source_closure import (
    local_python_import_closure,
)
from molt.default_paths import compiler_tooling_cache_root
from molt.cli.runtime_wasm_generation import RuntimeWasmGeneration, RuntimeWasmTrust
from molt.cli.runtime_wasm_validation import (
    _validate_wasm_structural,
)
from molt.cli.wasm_host import resolve_molt_wasm_host_binary
from molt.cli.source_extension_link_requirements import (
    SourceExtensionLinkRequirements,
    merge_source_extension_link_requirements,
    source_extension_link_file,
)
from molt.cli.wasm import (
    WASM_WORKER_COMPATIBILITY_DATE,
    _generate_split_worker_js,
    _generate_split_wrangler_jsonc,
    _runtime_export_name_for_import_from_manifest,
    _runtime_import_export_names_from_manifest,
    _runtime_import_name_for_export_from_manifest,
    _runtime_import_result_kinds_from_manifest,
    _runtime_import_signatures_from_manifest,
)
from molt.native_callable_abi import (
    NATIVE_CALLABLE_ABI_PYINIT_MODULE_V1,
    native_callable_browser_signature,
)
from molt.toolchain_identity import (
    stable_executable_probe,
    StableRegularFileObservation,
    capture_stable_regular_file,
    stable_regular_file_identity,
    verify_stable_regular_file_identity,
)
from molt.wasm_artifact import (
    WasmExportSignature,
    _collect_wasm_module_import_names,
    _wasm_export_function_signatures,
    _wasm_import_minima,
)


_BUNDLE_EXCLUDED_NATIVE_SUFFIXES = {
    ".a",
    ".dll",
    ".dylib",
    ".o",
    ".pyd",
    ".rlib",
    ".so",
    ".wasm",
}


def _load_optimizer_publication(
    outputs: Mapping[str, Path],
    *,
    cache_fact: Mapping[str, str],
    level: str,
    preserve_debug: bool,
) -> dict[str, Any]:
    """Admit optimizer evidence against the exact generation being published."""
    attestation = load_wasm_optimizer_attestation(outputs["optimizer"])
    identity = stable_regular_file_identity(
        outputs["linked"], label="optimized linked WASM output"
    )
    if (
        set(cache_fact) != {"tool", "sha256", "binaryen_version"}
        or cache_fact.get("tool") != "wasm-opt"
        or attestation["wasm_opt_sha256"] != cache_fact["sha256"]
        or attestation["binaryen_version"] != cache_fact["binaryen_version"]
        or attestation["optimization_level"] != level
        or attestation["optimization_preserve_debug"] is not preserve_debug
        or attestation["published_output_sha256"] != identity.sha256
    ):
        raise ValueError(
            "WASM optimizer evidence differs from the admitted tool or published artifact"
        )
    return attestation


def _file_asset(path: Path, asset_path: str) -> dict[str, object]:
    h = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(65536), b""):
            h.update(chunk)
    return {
        "path": asset_path,
        "size": path.stat().st_size,
        "sha256": h.hexdigest(),
    }


_SHA256_RE = re.compile(r"^[0-9a-f]{64}$")


def _precompile_receipt_artifacts(stdout: str) -> dict[str, dict[str, object]]:
    """Validate the sole receipt emitted by the Rust precompile authority."""
    try:
        receipt = json.loads(stdout)
    except json.JSONDecodeError as exc:
        raise ValueError(
            f"molt-wasm-host returned invalid precompile JSON: {exc}"
        ) from exc
    if not isinstance(receipt, dict):
        raise ValueError("molt-wasm-host precompile receipt must be an object")
    if (
        type(receipt.get("version")) is not int
        or receipt.get("version") != 1
        or receipt.get("kind") != "molt-wasm-precompile"
    ):
        raise ValueError("molt-wasm-host returned an unsupported precompile receipt")
    artifacts = receipt.get("artifacts")
    if not isinstance(artifacts, dict) or set(artifacts).difference(
        {"main", "runtime"}
    ):
        raise ValueError("molt-wasm-host precompile receipt has invalid artifacts")
    validated: dict[str, dict[str, object]] = {}
    for name in ("main", "runtime"):
        if name not in artifacts and name == "runtime":
            continue
        artifact = artifacts.get(name)
        if not isinstance(artifact, dict):
            raise ValueError(f"molt-wasm-host precompile receipt lacks {name} artifact")
        if set(artifact) != {"source", "path", "source_sha256", "sha256", "size"}:
            raise ValueError(
                f"molt-wasm-host precompile receipt has invalid {name} fields"
            )
        source, path = artifact.get("source"), artifact.get("path")
        size = artifact.get("size")
        source_sha256 = artifact.get("source_sha256")
        sha256 = artifact.get("sha256")
        if (
            not isinstance(source, str)
            or not source
            or not isinstance(path, str)
            or not path
            or isinstance(size, bool)
            or not isinstance(size, int)
            or size <= 0
            or not isinstance(source_sha256, str)
            or not _SHA256_RE.fullmatch(source_sha256)
            or not isinstance(sha256, str)
            or not _SHA256_RE.fullmatch(sha256)
        ):
            raise ValueError(
                f"molt-wasm-host precompile receipt has invalid {name} artifact"
            )
        validated[name] = artifact
    return validated


def _validate_precompile_receipt_outputs(
    artifacts: dict[str, dict[str, object]],
) -> None:
    """Fail before success if the host receipt does not name its published bytes."""
    for name, artifact in artifacts.items():
        path = Path(str(artifact["path"]))
        if not path.is_file():
            raise ValueError(f"molt-wasm-host did not publish {name} artifact: {path}")
        observed = stable_regular_file_identity(path, label=f"host precompiled {name}")
        if observed.size != artifact["size"] or observed.sha256 != artifact["sha256"]:
            raise ValueError(
                f"molt-wasm-host published corrupt {name} artifact: {path}"
            )


def _bytes_asset(payload: bytes, asset_path: str) -> dict[str, object]:
    return {
        "path": asset_path,
        "size": len(payload),
        "sha256": hashlib.sha256(payload).hexdigest(),
    }


def _app_export_manifest(
    contract: dict[str, object], artifact: Path
) -> dict[str, object]:
    """The linked module's app exports, each under the name a host calls.

    An LLVM wasm32 object exports each function under its public name
    (``app_export_symbol_map``).
    """
    raw_bindings = contract.get("bindings")
    if not isinstance(raw_bindings, list):
        raise ValueError("app export contract bindings are unavailable")
    public_by_symbol = {
        symbol: public for public, symbol in app_export_symbol_map(contract).items()
    }

    def exported_as(symbol: str) -> str:
        physical = compiled_execution_symbol(symbol)
        return public_by_symbol.get(physical, physical)

    export_names = {
        exported_as(symbol)
        for binding in raw_bindings
        if isinstance(binding, dict)
        and binding.get("disposition") == "export"
        and isinstance((symbol := binding.get("symbol")), str)
    }
    signatures = _wasm_export_function_signatures(
        artifact,
        export_names=export_names,
    )
    missing = sorted(export_names - signatures.keys())
    if missing:
        raise ValueError(
            "linked artifact is missing contract-declared app callable export(s): "
            + ", ".join(missing)
        )
    bindings: list[dict[str, object]] = []
    for raw_binding in raw_bindings:
        if not isinstance(raw_binding, dict):
            raise ValueError("app export contract binding is not an object")
        binding = dict(raw_binding)
        symbol = binding.get("symbol")
        if binding.get("disposition") == "export" and isinstance(symbol, str):
            binding["symbol"] = exported_as(symbol)
            binding["signature"] = signatures[exported_as(symbol)]
        bindings.append(binding)
    return {
        "schema": contract["schema"],
        "contract_digest": contract["contract_digest"],
        "registry_digest": contract["registry_digest"],
        "entry_module": contract["entry_module"],
        "call_abi": contract["call_abi"],
        "bindings": bindings,
    }


class _WasmFinalLinkFailure(RuntimeError):
    """A failed final-link command, distinct from cache publication failure."""


class _RuntimeImportAbiManifest(TypedDict):
    module: str
    names: list[str]
    export_names: dict[str, str]
    signatures: dict[str, dict[str, object]]
    runtime_export_signatures: dict[str, WasmExportSignature]
    result_kinds: dict[str, str]
    execution_context_abi: dict[str, object]


def _external_static_bundle_arcname(root: Path, path: Path) -> str | None:
    if not path.is_file() or path.is_symlink():
        return None
    rel = path.relative_to(root)
    parts = rel.parts
    if "__pycache__" in parts or any(part in {"", ".", ".."} for part in parts):
        return None
    if path.suffix in _BUNDLE_EXCLUDED_NATIVE_SUFFIXES:
        return None
    if path.name.endswith((".pyc", ".pyo")):
        return None
    return rel.as_posix()


def _write_external_static_packages_bundle(
    runtime_roots: Collection[Path],
    output: Path,
) -> BundleManifest | None:
    roots = tuple(
        dict.fromkeys(
            root.resolve(strict=False)
            for root in runtime_roots
            if root.exists() and root.is_dir()
        )
    )
    if not roots:
        return None

    return write_wasm_bundle(
        roots,
        output,
        include=lambda root, path: (
            _external_static_bundle_arcname(root, path) is not None
        ),
        omit_empty=True,
    )


def _runtime_export_signatures_for_imports(
    runtime_wasm: Path, import_names: set[str]
) -> dict[str, WasmExportSignature]:
    import_to_export = {}
    for import_name in import_names:
        export_name = _runtime_export_name_for_import_from_manifest(import_name)
        if export_name is not None:
            import_to_export[import_name] = export_name
    export_signatures = _wasm_export_function_signatures(
        runtime_wasm,
        export_names=import_to_export.values(),
    )
    return {
        import_name: export_signatures[export_name]
        for import_name, export_name in sorted(import_to_export.items())
        if export_name in export_signatures
    }


def _runtime_import_abi_manifest(
    runtime_module: Path, import_names: Collection[str]
) -> _RuntimeImportAbiManifest:
    names = set(import_names)
    runtime_export_signatures = _runtime_export_signatures_for_imports(
        runtime_module, names
    )
    return {
        "module": "molt_runtime",
        "execution_context_abi": {
            "fingerprint": str(ATTACHED_EXECUTION_CONTEXT_ABI_FINGERPRINT),
            "suffix": ATTACHED_EXECUTION_CONTEXT_ABI_SUFFIX,
            "section": ATTACHED_EXECUTION_CONTEXT_ABI_SECTION,
            "thread_record_offset": ATTACHED_CONTEXT_THREAD_RECORD_OFFSET,
        },
        "names": sorted(names),
        "export_names": {
            **_runtime_import_export_names_from_manifest(names),
            **wasm_runtime_lifetime_export_names(),
        },
        "signatures": _runtime_import_signatures_from_manifest(
            names,
            runtime_export_signatures=runtime_export_signatures,
        ),
        "runtime_export_signatures": runtime_export_signatures,
        "result_kinds": _runtime_import_result_kinds_from_manifest(
            names,
            runtime_export_signatures=runtime_export_signatures,
        ),
    }


def _runtime_host_abi_import_names() -> set[str]:
    """Project generated host publication roots into runtime-import ABI keys."""

    names: set[str] = set()
    for logical in WASM_ESSENTIAL_EXPORTS:
        execution = RUNTIME_EXECUTION_ABIS.get(logical)
        if (
            logical in WASM_PUBLIC_C_API_FUNCTION_SIGNATURES
            and execution is not None
            and execution.context == "Attached"
        ):
            names.add(execution.physical_symbol)
        elif (
            name := _runtime_import_name_for_export_from_manifest(logical)
        ) is not None:
            names.add(name)
    return names


def _replace_directory_tree_from_source(
    src: Path,
    dst: Path,
    *,
    ignore: Any = None,
) -> None:
    dst.parent.mkdir(parents=True, exist_ok=True)
    tmp_path = dst.with_name(f".{dst.name}.{os.getpid()}.{uuid.uuid4().hex}.tmp")
    backup_path = dst.with_name(f".{dst.name}.{os.getpid()}.{uuid.uuid4().hex}.old")
    try:
        shutil.copytree(src, tmp_path, ignore=ignore)
        had_existing = dst.exists() or dst.is_symlink()
        if had_existing:
            os.replace(dst, backup_path)
        try:
            os.replace(tmp_path, dst)
        except BaseException:
            if had_existing and backup_path.exists() and not dst.exists():
                os.replace(backup_path, dst)
            raise
        if backup_path.exists():
            _remove_file_or_tree(backup_path)
        if os.name == "posix":
            with contextlib.suppress(OSError):
                dir_fd = os.open(dst.parent, os.O_RDONLY)
                try:
                    os.fsync(dir_fd)
                finally:
                    os.close(dir_fd)
    finally:
        with contextlib.suppress(OSError):
            if tmp_path.exists():
                _remove_file_or_tree(tmp_path)
        with contextlib.suppress(OSError):
            if backup_path.exists():
                _remove_file_or_tree(backup_path)


def _snapshot_manifest_asset_digest(
    *, manifest_path: Path, manifest: Mapping[str, object], role: str
) -> str:
    observed = verify_wasm_execution_manifest_module(
        manifest,
        manifest_path,
        role,
    )
    return f"sha256:{observed.sha256}"


def _snapshot_execution_identity(output_wasm: Path) -> str | None:
    manifest_path = output_wasm.parent / "manifest.json"
    if not manifest_path.exists():
        return None
    try:
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as exc:
        raise ValueError(f"failed to read snapshot execution manifest: {exc}") from exc
    require_current_wasm_execution_manifest(manifest)
    mode = manifest.get("mode")
    if mode == "linked":
        linked = _snapshot_manifest_asset_digest(
            manifest_path=manifest_path,
            manifest=manifest,
            role="linked",
        )
        return f"molt.snapshot.execution.v{WASM_EXECUTION_MANIFEST_VERSION}|linked|linked={linked}"
    if mode == "split-runtime":
        app = _snapshot_manifest_asset_digest(
            manifest_path=manifest_path,
            manifest=manifest,
            role="app",
        )
        runtime = _snapshot_manifest_asset_digest(
            manifest_path=manifest_path,
            manifest=manifest,
            role="runtime",
        )
        return f"molt.snapshot.execution.v{WASM_EXECUTION_MANIFEST_VERSION}|split-runtime|app={app}|runtime={runtime}"
    raise ValueError(f"snapshot execution manifest has unsupported mode: {mode!r}")


def _generate_snapshot_header(
    *,
    output_wasm: Path,
    target_profile: str,
    resolved_capability_policy: ResolvedRuntimePolicy,
    verbose: bool,
) -> None:
    """Generate a non-restorable v2 snapshot metadata template."""
    snapshot_dir = output_wasm.parent
    snapshot_path = snapshot_dir / "molt.snapshot.json"

    execution_identity = _snapshot_execution_identity(output_wasm)

    mount_plan = [
        {
            "path": mount.path,
            "mount_type": mount.type,
            "max_size": mount.max_size,
            "source": mount.source,
        }
        for mount in resolved_capability_policy.mounts
    ]

    source_date_epoch_raw = os.environ.get("SOURCE_DATE_EPOCH", "315532800")
    try:
        source_date_epoch = int(source_date_epoch_raw)
        if source_date_epoch < 0:
            raise ValueError
        determinism_stamp = (
            dt.datetime.fromtimestamp(source_date_epoch, tz=dt.timezone.utc)
            .replace(microsecond=0)
            .isoformat()
            .replace("+00:00", "Z")
        )
    except (OverflowError, OSError, ValueError) as exc:
        raise ValueError(
            "SOURCE_DATE_EPOCH must be a non-negative representable integer"
        ) from exc

    header = {
        "snapshot_version": 2,
        "artifact_kind": "metadata-template",
        "restorable": False,
        "state_scope": None,
        "abi_version": "0.1.0",
        "target_profile": target_profile,
        "execution_identity": execution_identity,
        "mount_plan": mount_plan,
        "capability_manifest": list(resolved_capability_policy.grants.capabilities),
        "capability_policy": resolved_capability_policy.canonical_payload(),
        "capability_policy_digest": resolved_capability_policy.digest(),
        "determinism_stamp": determinism_stamp,
        "init_state_size": 0,
        "payload_hash": None,
        "integrity_hash": None,
    }

    _atomic_write_json(snapshot_path, header, indent=2)
    if verbose:
        print(
            f"Wrote non-restorable snapshot metadata template: {snapshot_path}",
            file=sys.stderr,
        )


def _browser_native_callable_manifest(
    native_artifact_plan: _ExternalPackageNativeArtifactPlan | None,
    *,
    required_symbols: Collection[str] = (),
) -> dict[str, Any]:
    required = frozenset(required_symbols)
    symbols: dict[str, dict[str, Any]] = {}
    if not required:
        return {"module": "molt_native", "symbols": symbols}
    if native_artifact_plan is None:
        missing = ", ".join(sorted(required))
        raise ValueError(
            "app imports native callable symbol(s) without staged native "
            f"artifact custody: {missing}"
        )

    def add_symbol(
        symbol: str,
        *,
        abi: str,
        export_payload: dict[str, Any],
    ) -> None:
        if symbol not in required:
            return
        existing = symbols.get(symbol)
        if existing is None:
            symbols[symbol] = {
                "abi": abi,
                "binding": "direct_symbol",
                "signature": native_callable_browser_signature(abi),
                "exports": [export_payload],
            }
            return
        if existing.get("abi") != abi:
            raise ValueError(
                f"native symbol {symbol!r} has conflicting callable "
                f"ABIs {existing.get('abi')!r} and {abi!r}"
            )
        existing_exports = existing.setdefault("exports", [])
        if not isinstance(existing_exports, list):
            raise ValueError(
                f"native symbol {symbol!r} manifest exports were corrupted"
            )
        existing_exports.append(export_payload)

    for artifact in native_artifact_plan.artifacts:
        artifact_payload = {
            "package": artifact.package,
            "module": artifact.module,
            "manifest_sha256": artifact.manifest_sha256,
            "extension_sha256": artifact.extension_sha256,
        }
        if artifact.init_symbol:
            add_symbol(
                artifact.init_symbol,
                abi=NATIVE_CALLABLE_ABI_PYINIT_MODULE_V1,
                export_payload={
                    "qualified_name": artifact.module,
                    "module": artifact.module,
                    "name": artifact.module.rsplit(".", 1)[-1],
                    "binding": "direct_symbol",
                    "abi": NATIVE_CALLABLE_ABI_PYINIT_MODULE_V1,
                    "symbol": artifact.init_symbol,
                    "kind": "extension_init",
                    "artifact": artifact_payload,
                },
            )
        for export in artifact.callable_exports:
            if export.binding != "direct_symbol":
                continue
            if not export.symbol:
                raise ValueError(
                    f"{export.qualified_name} direct_symbol export is missing symbol"
                )
            if export.symbol not in required:
                continue
            export_payload = export.digest_payload()
            export_payload["qualified_name"] = export.qualified_name
            export_payload["artifact"] = artifact_payload
            add_symbol(export.symbol, abi=export.abi, export_payload=export_payload)
    missing_required = sorted(required - symbols.keys())
    if missing_required:
        missing = ", ".join(missing_required)
        raise ValueError(
            "app imports native callable symbol(s) missing from staged native "
            f"artifact plan: {missing}"
        )
    for symbol in symbols:
        symbols[symbol]["exports"] = sorted(
            symbols[symbol]["exports"],
            key=lambda item: item["qualified_name"],
        )
    return {
        "module": "molt_native",
        "symbols": {symbol: symbols[symbol] for symbol in sorted(symbols)},
    }


def _staged_artifacts_need_wasm_libc_link(
    artifacts: tuple[_StagedExternalPackageNativeArtifact, ...],
) -> bool:
    return any(
        symbol.status == "external_link"
        and symbol.primitive_class == "wasm_libc_link_import"
        for artifact in artifacts
        for symbol in artifact.abi_symbols
    )


def _staged_artifacts_need_wasm_compiler_rt_link(
    artifacts: tuple[_StagedExternalPackageNativeArtifact, ...],
) -> bool:
    return any(
        symbol.status == "external_link"
        and symbol.primitive_class == "wasm_compiler_rt_link_import"
        for artifact in artifacts
        for symbol in artifact.abi_symbols
    )


def _staged_artifacts_need_wasm_libcxx_link(
    artifacts: tuple[_StagedExternalPackageNativeArtifact, ...],
) -> bool:
    return any(
        symbol.status == "external_link"
        and symbol.primitive_class == "wasm_libcxx_link_import"
        for artifact in artifacts
        for symbol in artifact.abi_symbols
    )


def _external_native_artifact_fingerprint_inputs(
    artifacts: tuple[_StagedExternalPackageNativeArtifact, ...],
) -> tuple[Path, ...]:
    return tuple(
        path
        for artifact in artifacts
        for path in (
            artifact.staged_path,
            artifact.staged_manifest_path,
            *artifact.staged_support_paths,
            *artifact.staged_link_input_paths,
        )
    )


def _wasm_tool_source_identities(molt_root: Path, tool: Path) -> tuple[str, str]:
    """Name the compiler-owned tool program used by the two Wasm link keys."""
    if installed_distribution_root(molt_root) is not None:
        from molt.cli.compiler_identity import installed_compiler_admission

        admission = installed_compiler_admission(molt_root)
        if admission is None:
            raise ValueError("installed Wasm linker has no admitted release source")
        # Source admission already verifies the complete immutable inventory.
        # One release can share all of these static tool dependencies without
        # parsing its own Python again. The build observation covers that
        # inventory through the verifier's reads in the same operation.
        return admission.fingerprint, admission.fingerprint
    # These dependency analyses belong to the compiler's Python tools. An
    # application's cache selection must not evict unchanged link inputs.
    graph_cache_root = compiler_tooling_cache_root(molt_root)
    link_sources = local_python_import_closure(
        molt_root, (tool,), cache_root=graph_cache_root, reuse_resolved_queries=True
    )
    deployment_sources = local_python_import_closure(
        molt_root,
        (Path(__file__),),
        cache_root=graph_cache_root,
        reuse_resolved_queries=True,
    )
    if input_report.active():
        for path, digest in {
            **link_sources.source_sha256,
            **deployment_sources.source_sha256,
        }.items():
            input_report.report_file(path, digest)
    return link_sources.content_digest, deployment_sources.content_digest


def _merge_wasm_application_archive(
    path: Path,
    *,
    public_name: str,
    validation: BackendArtifactValidation,
    emission_origin: BackendEmissionOrigin | None,
    linker: tuple[wasm_toolchain.WasmLinkerIdentity, StableRegularFileObservation],
) -> BackendArtifactValidation:
    """Project an admitted private archive into the public relocatable module."""
    from molt.file_publication import durable_replace
    from molt.temporary_artifacts import OwnedTemporaryDirectory

    before = StableRegularFileObservation.capture(
        path, label="WASM application archive"
    )
    if not validation.admits(before.identity):
        raise ValueError("application archive differs from validated backend output")
    archive_content = (before.identity.sha256, before.identity.size)
    if emission_origin is not None and archive_content != (
        emission_origin.output_sha256,
        emission_origin.output_size,
    ):
        raise ValueError("Wasm application archive differs from original emission")
    selection, observed = linker
    with OwnedTemporaryDirectory.for_publication(path, purpose="wasm-merge") as temp:
        merged = Path(temp) / public_name
        with stable_executable_probe(
            selection.path, label="WASM partial linker", identity=observed.identity
        ) as (entrypoint, _):
            result = _run_completed_command(
                [
                    str(entrypoint),
                    "-r",
                    "--whole-archive",
                    str(path),
                    "--no-whole-archive",
                    "-o",
                    str(merged),
                ],
                cwd=path.parent,
                env=None,
                capture_output=True,
                memory_guard_prefix="MOLT_WASM_LINK",
            )
        if result.returncode != 0:
            raise ValueError(
                result.stderr.strip() or "WASM application archive merge failed"
            )
        before.verify(label="WASM application archive")
        merged_observation = StableRegularFileObservation.capture(
            merged, label="merged WASM application"
        )
        contract = BackendArtifactContract(
            BackendArtifactKind.WASM_OBJECT, validation.contract.target_triple
        )
        contract.validate(merged)
        if error := wasm_relocatable_object_error(merged.read_bytes()):
            raise ValueError(error)
        merged_observation.verify(label="merged WASM application")
        durable_replace(merged, path)
    return BackendArtifactValidation(contract, merged_observation.identity)


def _prepare_non_native_build_result(
    *,
    is_wasm: bool,
    is_wasm_freestanding: bool = False,
    wasm_opt_level: str | None = "Oz",
    linked: bool,
    require_linked: bool,
    capture_link_inputs: bool = False,
    emission_origin: BackendEmissionOrigin | None = None,
    output_validation: BackendArtifactValidation | None = None,
    wasm_linker: tuple[wasm_toolchain.WasmLinkerIdentity, StableRegularFileObservation]
    | None = None,
    compiler_cache_path: Path | None = None,
    linked_output_path: Path | None,
    output_artifact: Path,
    json_output: bool,
    resolved_capability_policy: ResolvedRuntimePolicy,
    runtime_state: _RuntimeArtifactState,
    ensure_runtime_wasm_both: (
        Callable[[set[str] | frozenset[str] | None], bool] | None
    ) = None,
    runtime_cargo_profile: str,
    molt_root: Path,
    split_runtime: bool = False,
    precompile: bool = False,
    project_root: Path | None = None,
    profile: BuildProfile = "dev",
    warnings: list[str] | None = None,
    native_artifact_plan: _ExternalPackageNativeArtifactPlan | None = None,
    artifacts_root: Path | None = None,
    stage_timings_ms: dict[str, float] | None = None,
    phase_starts: dict[str, float] | None = None,
    wasm_facts_scanner: Path | None,
    app_export_contract_path: Path | None = None,
    stdlib_archive: Path | None = None,
    validate_inputs: Callable[[], None],
) -> tuple[_PreparedNonNativeResult | None, _CliFailure | None]:
    with contextlib.ExitStack() as generation_custody:
        return _prepare_non_native_build_result_in_generation(
            generation_custody=generation_custody,
            is_wasm=is_wasm,
            is_wasm_freestanding=is_wasm_freestanding,
            wasm_opt_level=wasm_opt_level,
            linked=linked,
            require_linked=require_linked,
            capture_link_inputs=capture_link_inputs,
            emission_origin=emission_origin,
            output_validation=output_validation,
            wasm_linker=wasm_linker,
            compiler_cache_path=compiler_cache_path,
            linked_output_path=linked_output_path,
            output_artifact=output_artifact,
            json_output=json_output,
            resolved_capability_policy=resolved_capability_policy,
            runtime_state=runtime_state,
            ensure_runtime_wasm_both=ensure_runtime_wasm_both,
            runtime_cargo_profile=runtime_cargo_profile,
            molt_root=molt_root,
            split_runtime=split_runtime,
            precompile=precompile,
            project_root=project_root,
            profile=profile,
            warnings=warnings,
            native_artifact_plan=native_artifact_plan,
            artifacts_root=artifacts_root,
            stage_timings_ms=stage_timings_ms,
            phase_starts=phase_starts,
            wasm_facts_scanner=wasm_facts_scanner,
            app_export_contract_path=app_export_contract_path,
            stdlib_archive=stdlib_archive,
            validate_inputs=validate_inputs,
        )


def _prepare_non_native_build_result_in_generation(
    *,
    generation_custody: contextlib.ExitStack,
    is_wasm: bool,
    is_wasm_freestanding: bool = False,
    wasm_opt_level: str | None = "Oz",
    linked: bool,
    require_linked: bool,
    capture_link_inputs: bool = False,
    emission_origin: BackendEmissionOrigin | None = None,
    output_validation: BackendArtifactValidation | None = None,
    wasm_linker: tuple[wasm_toolchain.WasmLinkerIdentity, StableRegularFileObservation]
    | None = None,
    compiler_cache_path: Path | None = None,
    linked_output_path: Path | None,
    output_artifact: Path,
    json_output: bool,
    resolved_capability_policy: ResolvedRuntimePolicy,
    runtime_state: _RuntimeArtifactState,
    ensure_runtime_wasm_both: (
        Callable[[set[str] | frozenset[str] | None], bool] | None
    ) = None,
    runtime_cargo_profile: str,
    molt_root: Path,
    split_runtime: bool = False,
    precompile: bool = False,
    project_root: Path | None = None,
    profile: BuildProfile = "dev",
    warnings: list[str] | None = None,
    native_artifact_plan: _ExternalPackageNativeArtifactPlan | None = None,
    artifacts_root: Path | None = None,
    stage_timings_ms: dict[str, float] | None = None,
    phase_starts: dict[str, float] | None = None,
    wasm_facts_scanner: Path | None,
    app_export_contract_path: Path | None = None,
    stdlib_archive: Path | None = None,
    validate_inputs: Callable[[], None],
) -> tuple[_PreparedNonNativeResult | None, _CliFailure | None]:
    if capture_link_inputs:
        # Only the native link records and replays its inputs; the LLVM
        # wasm32 link has no input observation.
        return None, _fail(
            "Link input capture is native-only; the WASM link does not record its inputs.",
            json_output,
            command="build",
        )
    if is_wasm:
        output_wasm = output_artifact
        deployment: WasmDeploymentGeneration | None = None
        deployment_plan: WasmDeploymentPlan | None = None
        deployment_sources: WasmDeploymentSources | None = None
        published_products: dict[str, Path] | None = None
        publication_tokens: dict[Path, StatToken] | None = None
        observe_publication: Callable[[], None] | None = None
        link_skipped = False
        optimizer_attestation: dict[str, Any] | None = None
        optimizer_cache_fact: dict[str, str] | None = None
        host_binary: str | None = None
        resolved_linked_output = linked_output_path
        bundle_root: Path | None = None
        artifacts: dict[str, str] = {"wasm": str(output_wasm)}
        # Browser execution has one canonical deploy shape: the sealed split
        # app/runtime bundle.  The old raw ``output.wasm`` lane had no manifest,
        # no owned-result adapters, and could not satisfy browser_host's strict
        # ABI/integrity contract.  Keep raw output only as a build intermediate.
        _split_runtime = split_runtime
        staged_runtime_wasm: Path | None = None
        runtime_wasm: Path | None = None
        runtime_reloc_wasm: Path | None = None
        # The split-runtime lane reads the staged artifact set too, so the
        # empty defaults must exist on every path, not just `linked`.
        staged_external_native_artifacts: tuple[
            _StagedExternalPackageNativeArtifact, ...
        ] = ()
        external_native_fingerprint_inputs: tuple[Path, ...] = ()
        wasm_link_target = (
            "wasm32-unknown-unknown" if is_wasm_freestanding else "wasm32-wasip1"
        )
        wasm_link_requirements = SourceExtensionLinkRequirements(wasm_link_target)
        app_export_contract: dict[str, object] | None = None
        if linked or _split_runtime:
            if phase_starts is not None:
                phase_starts["wasm_link_prepare"] = time.perf_counter()
            if wasm_facts_scanner is None:
                return None, _fail(
                    "Linked WASM requires an admitted WASM inspection tool",
                    json_output,
                    command="build",
                )
            if app_export_contract_path is None:
                return None, _fail(
                    "Linked WASM requires the frontend app export contract",
                    json_output,
                    command="build",
                )
            try:
                app_export_contract = load_app_export_contract(app_export_contract_path)
            except ValueError as exc:
                return None, _fail(
                    f"Invalid frontend app export contract: {exc}",
                    json_output,
                    command="build",
                )
            if (
                native_artifact_plan is not None
                and native_artifact_plan.links_native_code
            ):
                pinned_c = native_artifact_plan.pinned_c_archive
                try:
                    staged_external_native_artifacts = (
                        _stage_external_package_native_artifacts_for_build(
                            native_artifact_plan,
                            artifacts_root=artifacts_root or output_wasm.parent,
                        )
                    )
                    wasm_link_requirements = _external_native_link_requirements(
                        staged_external_native_artifacts,
                        target_triple=wasm_link_target,
                    )
                    provider_inputs: list[Path] = []
                    external_native_fingerprint_inputs = (
                        _external_native_artifact_fingerprint_inputs(
                            staged_external_native_artifacts
                        )
                    )
                    needs_wasm_libc_link = (
                        pinned_c is not None
                        or _staged_artifacts_need_wasm_libc_link(
                            staged_external_native_artifacts
                        )
                    )
                    needs_wasm_compiler_rt_link = (
                        pinned_c is not None
                        or _staged_artifacts_need_wasm_compiler_rt_link(
                            staged_external_native_artifacts
                        )
                    )
                    needs_wasm_libcxx_link = _staged_artifacts_need_wasm_libcxx_link(
                        staged_external_native_artifacts
                    )
                    c_abi_plan = (
                        wasm_link_inputs.resolve_wasi_c_abi_plan()
                        if needs_wasm_libc_link
                        or needs_wasm_compiler_rt_link
                        or needs_wasm_libcxx_link
                        else None
                    )
                    if needs_wasm_libc_link:
                        assert c_abi_plan is not None
                        libc_provider = c_abi_plan.path("libc")
                        provider_inputs.append(libc_provider)
                        external_native_fingerprint_inputs = (
                            *external_native_fingerprint_inputs,
                            libc_provider,
                        )
                    if needs_wasm_compiler_rt_link:
                        assert c_abi_plan is not None
                        compiler_rt_provider = c_abi_plan.path("compiler_rt")
                        provider_inputs.append(compiler_rt_provider)
                        external_native_fingerprint_inputs = (
                            *external_native_fingerprint_inputs,
                            compiler_rt_provider,
                        )
                    if needs_wasm_libcxx_link:
                        cxx_runtime_providers = (
                            wasm_link_inputs.wasm_cxx_runtime_archives(plan=c_abi_plan)
                        )
                        resolved_cxx_runtime_providers = tuple(
                            provider.resolve(strict=False)
                            for provider in cxx_runtime_providers
                        )
                        provider_inputs.extend(resolved_cxx_runtime_providers)
                        external_native_fingerprint_inputs = (
                            *external_native_fingerprint_inputs,
                            *resolved_cxx_runtime_providers,
                        )
                    if pinned_c is not None:
                        external_native_fingerprint_inputs = (
                            *external_native_fingerprint_inputs,
                            *(Path(item.path) for item in pinned_c.requirements.inputs),
                        )
                    wasm_link_requirements = merge_source_extension_link_requirements(
                        (
                            wasm_link_requirements,
                            *(() if pinned_c is None else (pinned_c.requirements,)),
                            SourceExtensionLinkRequirements(
                                wasm_link_target,
                                tuple(
                                    source_extension_link_file(path)
                                    for path in provider_inputs
                                ),
                            ),
                        ),
                        target_triple=wasm_link_target,
                    )
                except (OSError, ValueError) as exc:
                    return None, _fail(
                        f"Failed to stage external native artifacts for WASM link: {exc}",
                        json_output,
                        command="build",
                    )
                if staged_external_native_artifacts:
                    artifacts["external_static_packages_root"] = str(
                        staged_external_native_artifacts[0].runtime_root
                    )
                    for index, artifact in enumerate(staged_external_native_artifacts):
                        artifacts[f"external_native_artifact_{index}"] = str(
                            artifact.staged_path
                        )
                        artifacts[f"external_native_artifact_{index}_manifest"] = str(
                            artifact.staged_manifest_path
                        )
            try:
                application_observation = StableRegularFileObservation.capture(
                    output_wasm, label="WASM application link input"
                )
                if output_validation is None:
                    # Standalone callers have no backend publication proof.
                    structural_error = _validate_wasm_structural(output_wasm)
                    if structural_error is not None:
                        raise ValueError(structural_error)
                    application_observation.verify(label="validated WASM application")
                elif (
                    output_validation.contract.kind
                    is not BackendArtifactKind.WASM_OBJECT
                    or not output_validation.admits(application_observation.identity)
                ):
                    raise ValueError(
                        "application bytes differ from validated backend output"
                    )
                required_runtime_exports = _collect_wasm_module_import_names(
                    application_observation.identity.path, "molt_runtime"
                )
            except (OSError, ValueError) as exc:
                return None, _fail(
                    f"Generated wasm module failed structural validation before linking: {exc}",
                    json_output,
                    command="build",
                )
            if native_artifact_plan is not None:
                required_runtime_exports.update(
                    native_artifact_plan.runtime_export_symbols()
                )
            # Re-admit the selected runtime against the emitted import obligations.
            # The successful admission also supplies the bytes for the link key.
            runtime_admission_started_ns = time.time_ns()
            if ensure_runtime_wasm_both is None or not ensure_runtime_wasm_both(
                required_runtime_exports
            ):
                failure = runtime_state.runtime_wasm_build_failure
                return None, _fail(
                    "Atomic runtime WASM pair build failed"
                    if failure is None
                    else failure.summary,
                    json_output,
                    command="build",
                    data=None
                    if failure is None
                    else {"runtime_wasm_failure": failure.json_payload()},
                )
            runtime_generation = runtime_state.runtime_wasm_pair
            if runtime_generation is None:
                return None, _fail(
                    "Runtime WASM has no admitted generation",
                    json_output,
                    command="build",
                )
            runtime_receipt = runtime_generation.receipt_identity
            if runtime_receipt is None:
                return None, _fail(
                    "Runtime WASM link requires its admitted receipt",
                    json_output,
                    command="build",
                )
            pair = (
                runtime_generation
                if isinstance(runtime_generation, RuntimeWasmGeneration)
                else None
            )
            if _split_runtime and pair is None:
                return None, _fail(
                    "Split WASM deployment requires an admitted runtime pair",
                    json_output,
                    command="build",
                )
            runtime_wasm = pair.shared if pair is not None and _split_runtime else None
            reserved_shared = () if pair is None else (pair.shared,)
            runtime_reloc_wasm = runtime_generation.reloc
            runtime_link_members = (
                runtime_generation.reloc_member_identity,
                *(
                    (pair.shared_member_identity,)
                    if pair is not None and _split_runtime
                    else ()
                ),
            )
            runtime_link_paths = tuple(member.path for member in runtime_link_members)
            runtime_custody = (*runtime_link_members, runtime_receipt)
            if linked and resolved_linked_output is None:
                resolved_linked_output = output_wasm.with_name("output_linked.wasm")
            linked_opt_level = wasm_opt_level if linked else None
            try:
                side_sdk_capture_ns = time.time_ns()
                side_sdk_archives = (
                    wasm_link_inputs.wasm_side_module_sdk_archives()
                    if _split_runtime
                    else ()
                )
                side_sdk_paths = tuple(identity.path for identity in side_sdk_archives)
                link_outputs = wasm_link_output_paths(
                    resolved_linked_output,
                    external_selection=bool(wasm_link_requirements.items),
                    optimize=linked_opt_level is not None,
                    split_output_dir=output_wasm.parent if _split_runtime else None,
                    inputs=(
                        output_wasm,
                        *((stdlib_archive,) if stdlib_archive is not None else ()),
                        runtime_reloc_wasm,
                        *reserved_shared,
                        runtime_receipt.path,
                        *side_sdk_paths,
                        *external_native_fingerprint_inputs,
                        *(
                            path
                            for artifact in staged_external_native_artifacts
                            for path in (
                                artifact.source_path,
                                artifact.source_manifest_path,
                            )
                        ),
                        app_export_contract_path,
                    ),
                )
            except (OSError, ValueError) as exc:
                return None, _fail(str(exc), json_output, command="build")
            if resolved_linked_output is not None:
                resolved_linked_output.parent.mkdir(parents=True, exist_ok=True)
            tool = molt_root / "tools" / "wasm_link.py"
            # Provenance authorizes these exact runtime members at execution;
            # it does not change the link when their admitted bytes are equal.
            # Keep it separate from the command's code-generating arguments.
            runtime_admission_args = RuntimeWasmTrust.of(runtime_generation).arguments(
                runtime_generation.manifest
            )
            link_args = [
                "--runtime",
                str(runtime_reloc_wasm),
                "--input",
                str(application_observation.identity.path),
                "--wasm-facts-scanner",
                str(wasm_facts_scanner),
            ]
            if resolved_linked_output is not None:
                link_args.extend(["--output", str(resolved_linked_output)])
            link_args.extend(["--app-export-contract", str(app_export_contract_path)])
            if stdlib_archive is not None:
                # The shared stdlib archive the wasm32 application object was
                # partitioned from; the link loads every member.
                link_args.extend(["--stdlib-archive", str(stdlib_archive)])
            native_link_plan_bytes = canonical_json_bytes(
                {
                    "link_requirements": wasm_link_requirements.manifest_payload(),
                }
            )
            if _split_runtime:
                assert runtime_wasm is not None
                split_dir = output_wasm.parent
                link_args.extend(
                    [
                        "--split-runtime",
                        "--runtime-shared",
                        str(runtime_wasm),
                        "--split-output-dir",
                        str(split_dir),
                    ]
                )
            if is_wasm_freestanding:
                link_args.append("--freestanding")
            if linked_opt_level is not None:
                link_args.extend(["--optimize", "--optimize-level", linked_opt_level])
            if profile == "dev":
                link_args.append("--preserve-debug-sections")
            link_project_root = project_root or molt_root
            try:
                linker, linker_observation = (
                    wasm_linker or wasm_toolchain.observe_wasm_linker(molt_root)
                )
                linker_observation.verify(label="WASM linker")
                link_executable = linker_observation.identity
                # Transport the role entrypoint and exact content coordinate.
                # The content is already in the link inputs and both cache keys.
                runtime_admission_args.extend(
                    ("--wasm-linker", str(linker.path), str(link_executable.path))
                )
                # wasm-ld reads the tool's import allowlist directly; neither
                # the tool's Python closure nor any argument names it. As a
                # producer-bound input it keys the final link and the build
                # record, and the tool verifies its bytes before linking.
                link_allowlist = tool.with_name("wasm_allowed_imports.txt")
                link_observations = (
                    tuple(
                        StableRegularFileObservation(identity, side_sdk_capture_ns)
                        for identity in side_sdk_archives
                    )
                    + (application_observation, linker_observation)
                    + tuple(
                        StableRegularFileObservation.capture(
                            path.resolve(), label="WASM link input"
                        )
                        for path in dict.fromkeys(
                            (
                                *(
                                    (stdlib_archive,)
                                    if stdlib_archive is not None
                                    else ()
                                ),
                                app_export_contract_path,
                                wasm_facts_scanner,
                                link_allowlist,
                                *external_native_fingerprint_inputs,
                            )
                        )
                        if path.resolve()
                        not in (
                            *side_sdk_paths,
                            application_observation.identity.path,
                            link_executable.path,
                        )
                    )
                )
                admitted_link_inputs = tuple(
                    item.identity for item in link_observations
                )
                observed_link_inputs = {
                    str(item.identity.path): item for item in link_observations
                }
                observed_link_inputs.update(
                    (
                        str(member.path),
                        StableRegularFileObservation(
                            member, runtime_admission_started_ns
                        ),
                    )
                    for member in runtime_link_members
                )
                expected_input_args = [
                    argument
                    for identity in admitted_link_inputs
                    for argument in (
                        "--expected-input",
                        str(identity.path),
                        identity.sha256,
                    )
                ]
                link_args.extend(expected_input_args)
                if linked_opt_level is not None:
                    optimizer_cache_fact = wasm_optimizer_cache_fact()
                deploy_asset_root = molt_root / "wasm"
                browser_asset_names = (
                    wasm_loader_asset_closure(
                        deploy_asset_root, BROWSER_WASM_ENTRY_ASSETS
                    )
                    if _split_runtime
                    else ()
                )
                browser_deploy_sources = (
                    (
                        deploy_asset_root / "browser_asset_graph.generated.json",
                        deploy_asset_root / TARGET_FEATURE_MANIFEST_ASSET_NAME,
                        *(
                            deploy_asset_root.joinpath(*Path(asset).parts)
                            for asset in browser_asset_names
                        ),
                    )
                    if _split_runtime
                    else ()
                )
                package_roots = tuple(
                    dict.fromkeys(
                        artifact.runtime_root.resolve()
                        for artifact in staged_external_native_artifacts
                    )
                )
                with artifact_publication.publication_payload_snapshot(
                    package_roots,
                    include=lambda root, path: (
                        _external_static_bundle_arcname(root, path) is not None
                    ),
                ) as package_snapshot:
                    package_payload_inputs = tuple(
                        path
                        for root, paths in package_snapshot.items()
                        for path in paths
                        if _external_static_bundle_arcname(root, path) is not None
                    )
                    deployment_sources = WasmDeploymentSources.capture(
                        (*package_payload_inputs, *browser_deploy_sources),
                        package_snapshot,
                        lambda root, path: (
                            _external_static_bundle_arcname(root, path) is not None
                        ),
                    )
                deployment_plan = WasmDeploymentPlan.create(
                    link_outputs,
                    output_root=output_wasm.parent,
                    split=_split_runtime,
                    loader_assets=tuple(browser_asset_names),
                    target_feature_asset=TARGET_FEATURE_MANIFEST_ASSET_NAME,
                    bundle=bool(package_payload_inputs),
                    precompile=precompile,
                )
                link_fingerprint_path = link_fingerprints._link_fingerprint_path(
                    deployment_plan.outputs["manifest"]
                )
                stored_link_fingerprint = link_fingerprints._read_link_fingerprint(
                    link_fingerprint_path
                )
                validate_link_output_paths(
                    deployment_plan.outputs,
                    inputs=(
                        output_wasm,
                        *((stdlib_archive,) if stdlib_archive is not None else ()),
                        runtime_reloc_wasm,
                        *reserved_shared,
                        runtime_receipt.path,
                        app_export_contract_path,
                        *external_native_fingerprint_inputs,
                        *package_payload_inputs,
                        *(identity.path for identity in admitted_link_inputs),
                    ),
                )
                if precompile:
                    host_binary = resolve_molt_wasm_host_binary(
                        molt_root,
                        cargo_profile=runtime_cargo_profile,
                    )
                    if host_binary is None:
                        raise ValueError(
                            "--precompile requires a matching molt-wasm-host binary "
                            "(set MOLT_WASM_HOST_BIN or build the runtime profile)"
                        )
                selection_policy = (
                    link_selection_policy() if wasm_link_requirements.items else None
                )
                link_source_identity, deployment_source_identity = (
                    _wasm_tool_source_identities(molt_root, tool)
                )
                link_source_fact = {
                    "role": "wasm-link-source-closure",
                    "content_digest": link_source_identity,
                    "imports": "isolated-source",
                }
                if input_report.active():
                    input_report.report_probe(linker.path)
                    # Warm final-link reuse can skip the reads these authorities
                    # performed on a miss. The build record still owns them.
                    internal_inputs = {
                        application_observation.identity.path,
                        app_export_contract_path.resolve(),
                    }
                    # The backend's stdlib archive is derived from the same
                    # recorded compiler and program inputs as the app object.
                    # Its exact bytes still key and fence the final link.
                    if stdlib_archive is not None:
                        internal_inputs.add(stdlib_archive.resolve())
                    for identity in (*admitted_link_inputs, *runtime_link_members):
                        if identity.path not in internal_inputs:
                            input_report.report_captured_file(
                                identity.path, identity.stat_token(), identity.sha256
                            )
                    for identity in deployment_sources.files:
                        input_report.report_data_file(identity.path)
            except (OSError, ValueError) as exc:
                return None, _fail(
                    f"Failed to derive WASM linker fingerprint closure: {exc}",
                    json_output,
                    command="build",
                )
            link_fingerprint = link_fingerprints._link_fingerprint(
                project_root=link_project_root,
                inputs=[
                    output_wasm,
                    *((stdlib_archive,) if stdlib_archive is not None else ()),
                    *runtime_link_paths,
                    *browser_deploy_sources,
                    *external_native_fingerprint_inputs,
                    *package_payload_inputs,
                    *((Path(host_binary),) if host_binary is not None else ()),
                    app_export_contract_path,
                ],
                link_cmd=link_args,
                observed_inputs=observed_link_inputs,
                tool_facts=(
                    *(
                        (optimizer_cache_fact,)
                        if optimizer_cache_fact is not None
                        else ()
                    ),
                    *((selection_policy,) if selection_policy is not None else ()),
                    link_source_fact,
                    {
                        "role": "wasm-native-link-plan",
                        "content_digest": hashlib.sha256(
                            native_link_plan_bytes
                        ).hexdigest(),
                    },
                    {
                        "role": "wasm-deployment",
                        "source_digest": deployment_source_identity,
                        "capability_policy": resolved_capability_policy.canonical_payload(),
                        "precompile": precompile,
                        "host_environment": {
                            name: value
                            for name, value in sorted(os.environ.items())
                            if name.startswith("MOLT_WASM_")
                            or name == "MOLT_DETERMINISTIC"
                        }
                        if precompile
                        else None,
                        "outputs": {
                            role: str(path.resolve())
                            for role, path in deployment_plan.outputs.items()
                        },
                        "compatibility_date": WASM_WORKER_COMPATIBILITY_DATE
                        if _split_runtime
                        else None,
                    },
                ),
                stored_fingerprint=(
                    stored_link_fingerprint["fingerprint"]
                    if stored_link_fingerprint
                    else None
                ),
            )
            if link_fingerprint is None:
                return None, _fail(
                    "Unable to fingerprint the complete WASM deployment inputs",
                    json_output,
                    command="build",
                )
            try:
                assert deployment_sources is not None
                deployment_sources.verify_files()
                for identity in (*admitted_link_inputs, *runtime_custody):
                    verify_stable_regular_file_identity(
                        identity, label="WASM link input"
                    )
                if linker.path.resolve(strict=True) != link_executable.path:
                    raise ValueError("WASM linker entrypoint changed after admission")
            except (OSError, ValueError) as exc:
                return None, _fail(str(exc), json_output, command="build")
            published_products = deployment_plan.build_products(
                output_wasm, link_fingerprint_path
            )
            if json_output or input_report.active():
                raw = application_observation.identity
                product_paths = tuple(
                    path for path in published_products.values() if path != output_wasm
                )

                def capture_publication() -> None:
                    nonlocal publication_tokens
                    snapshot = {output_wasm: raw.stat_token()}
                    for path in product_paths:
                        token = input_report.stat_token(path)
                        if token is None:
                            input_report.refuse(f"unreportable WASM product {path}")
                            return
                        snapshot[path] = token
                    publication_tokens = snapshot

                observe_publication = capture_publication
            link_skipped = link_fingerprints._link_outputs_match(
                outputs=deployment_plan.outputs,
                fingerprint=link_fingerprint,
                receipt_path=link_fingerprint_path,
                observe_match=observe_publication,
            )
            if link_skipped and linked_opt_level is not None:
                try:
                    assert optimizer_cache_fact is not None
                    optimizer_attestation = _load_optimizer_publication(
                        deployment_plan.outputs,
                        cache_fact=optimizer_cache_fact,
                        level=linked_opt_level,
                        preserve_debug=profile == "dev",
                    )
                except (OSError, ValueError):
                    link_skipped = False
            if link_skipped:
                artifacts.update(deployment_plan.artifacts())
                if _split_runtime:
                    bundle_root = deployment_plan.root
            else:
                native_link_plan_path: Path | None = None
                link_timings_path: Path | None = None
                link_run_args = link_args.copy()
                # Rejected bytes outlive both linker scratch and the private
                # deployment generation, even when final publication fails.
                link_run_args.extend(
                    [
                        "--failure-evidence-dir",
                        str(deployment_plan.root / "wasm-link-evidence"),
                    ]
                )
                # The linker and post-link optimizer are separate from input
                # admission and cache lookup in wasm_link_prepare.
                if phase_starts is not None and "wasm_link" not in phase_starts:
                    phase_starts["wasm_link"] = time.perf_counter()
                try:
                    deployment = generation_custody.enter_context(
                        WasmDeploymentGeneration.prepare(deployment_plan)
                    )
                    if "linked" in link_outputs:
                        link_run_args[link_run_args.index("--output") + 1] = str(
                            deployment.outputs["linked"]
                        )
                    if _split_runtime:
                        link_run_args[link_run_args.index("--split-output-dir") + 1] = (
                            str(deployment.root)
                        )
                    deployment_entry = deployment.outputs[
                        "app" if _split_runtime else "linked"
                    ]
                    native_link_plan_path = staged_file_path(
                        deployment_entry, purpose="native-link-plan"
                    )
                    native_link_plan_path.write_bytes(native_link_plan_bytes)
                    link_run_args.extend(
                        ["--native-link-plan", str(native_link_plan_path)]
                    )
                    link_run_args.extend(
                        [
                            "--expected-input",
                            str(native_link_plan_path.resolve()),
                            hashlib.sha256(native_link_plan_bytes).hexdigest(),
                        ]
                    )
                    if stage_timings_ms is not None:
                        link_timings_path = staged_file_path(
                            deployment_entry, purpose="link-timings"
                        )
                        link_run_args.extend(
                            ["--phase-timings-file", str(link_timings_path)]
                        )
                    # The runtime pair already owns the shared member. Cache
                    # only the products this application link generated.
                    link_result_outputs = {
                        role: deployment.outputs[role]
                        for role in link_outputs
                        if role != "runtime"
                    }
                    link_result_entry = final_link_cache_entry(
                        final_link_cache_key(
                            link_run_args,
                            cwd=molt_root,
                            observed_inputs=observed_link_inputs,
                            tool_facts=(
                                link_source_fact,
                                *(
                                    (optimizer_cache_fact,)
                                    if optimizer_cache_fact is not None
                                    else ()
                                ),
                                *(
                                    (selection_policy,)
                                    if selection_policy is not None
                                    else ()
                                ),
                            ),
                        )
                    )

                    def admit_link_result(
                        link_process: subprocess.CompletedProcess[str] | None = None,
                    ) -> None:
                        nonlocal optimizer_attestation
                        for identity in (*admitted_link_inputs, *runtime_custody):
                            verify_stable_regular_file_identity(
                                identity, label="WASM link input"
                            )
                        if link_process is not None and link_process.returncode != 0:
                            err = (
                                link_process.stderr.strip()
                                or link_process.stdout.strip()
                            )
                            msg = "Wasm link failed"
                            if err:
                                msg = f"{msg}: {err}"
                            raise _WasmFinalLinkFailure(msg)
                        if selection_policy is not None:
                            from molt.cli.link_selection_admission import (
                                validate_link_selection_policy,
                            )

                            validate_link_selection_policy(
                                deployment.outputs["selection"],
                                selection_policy,
                                roles={
                                    role
                                    for role in ("linked", "app")
                                    if role in link_outputs
                                },
                            )
                        if linked_opt_level is not None:
                            assert optimizer_cache_fact is not None
                            optimizer_attestation = _load_optimizer_publication(
                                deployment.outputs,
                                cache_fact=optimizer_cache_fact,
                                level=linked_opt_level,
                                preserve_debug=profile == "dev",
                            )

                    def produce_link_result() -> None:
                        from molt.python_interpreter import readonly_bytecode_arguments

                        # The child has no input observer. Its fresh generation
                        # excludes even timestamp-valid stale caches.
                        process = _run_completed_command(
                            [
                                sys.executable,
                                "-I",
                                *readonly_bytecode_arguments(deployment.root),
                                str(tool),
                                *link_run_args,
                                *runtime_admission_args,
                            ],
                            cwd=molt_root,
                            env=None,
                            capture_output=True,
                            memory_guard_prefix="MOLT_WASM_LINK",
                        )
                        admit_link_result(process)

                    if stage_timings_ms is not None:
                        stage_timings_ms["wasm_link_result_cache_hits"] = 0.0
                    link_result = ensure_final_link_result(
                        link_result_entry, link_result_outputs, produce_link_result
                    )
                    link_result_reused = link_result.reused
                    if stage_timings_ms is not None:
                        stage_timings_ms["wasm_link_result_cache_hits"] = float(
                            link_result_reused
                        )
                    if link_result_reused:
                        admit_link_result()
                        if _split_runtime:
                            assert pair is not None
                            copy_reconstructible_artifact(
                                pair.shared_member_identity,
                                deployment.outputs["runtime"],
                            )
                    if (
                        link_result.publication_error is not None
                        and warnings is not None
                    ):
                        warnings.append(
                            "WASM link result was not cached: "
                            + str(link_result.publication_error)
                        )
                    resolved_linked_output = deployment.outputs.get("linked")
                except _WasmFinalLinkFailure as exc:
                    return None, _fail(str(exc), json_output, command="build")
                except (OSError, ValueError) as exc:
                    return None, _fail(
                        f"Failed to prepare WASM link publication: {exc}",
                        json_output,
                        command="build",
                    )
                finally:
                    if stage_timings_ms is not None and link_timings_path is not None:
                        try:
                            link_timings = json.loads(
                                link_timings_path.read_text(encoding="utf-8")
                            )
                        except (OSError, ValueError, TypeError):
                            link_timings = {}
                        for name, value in link_timings.items():
                            if isinstance(name, str) and isinstance(
                                value, (int, float)
                            ):
                                stage_timings_ms[name] = round(
                                    max(0.0, float(value)), 6
                                )
                    for transport in (
                        native_link_plan_path,
                        link_timings_path,
                    ):
                        if transport is not None:
                            with contextlib.suppress(OSError):
                                transport.unlink()
                if phase_starts is not None and "wasm_publish" not in phase_starts:
                    phase_starts["wasm_publish"] = time.perf_counter()
        if not is_wasm_freestanding and not _split_runtime and not linked:
            required_runtime_exports = _collect_wasm_module_import_names(
                output_wasm, "molt_runtime"
            )
            if native_artifact_plan is not None:
                required_runtime_exports.update(
                    native_artifact_plan.runtime_export_symbols()
                )
            if ensure_runtime_wasm_both is None or not ensure_runtime_wasm_both(
                required_runtime_exports
            ):
                return None, _fail(
                    "Atomic runtime WASM pair build failed",
                    json_output,
                    command="build",
                )
            pair = runtime_state.runtime_wasm_pair
            runtime_wasm = (
                pair.shared if isinstance(pair, RuntimeWasmGeneration) else None
            )
            if runtime_wasm is None or not runtime_wasm.is_file():
                return None, _fail(
                    "Runtime WASM generation has no selected shared member",
                    json_output,
                    command="build",
                )
            staged_runtime_wasm = output_wasm.with_name("molt_runtime.wasm")
            if staged_runtime_wasm != runtime_wasm:
                try:
                    _atomic_copy_file(runtime_wasm, staged_runtime_wasm)
                except OSError as exc:
                    return None, _fail(
                        f"Failed to stage runtime wasm: {exc}",
                        json_output,
                        command="build",
                    )
            artifacts["runtime_wasm"] = str(staged_runtime_wasm)
        if resolved_linked_output is not None:
            artifacts["linked_wasm"] = str(resolved_linked_output)
            if optimizer_attestation is not None:
                artifacts["wasm_optimizer_attestation"] = str(
                    wasm_optimizer_attestation_path(resolved_linked_output)
                )
        cwasm_path: str | None = artifacts.get("cwasm")
        runtime_cwasm_path: str | None = artifacts.get("runtime_cwasm")
        primary_output = output_wasm
        if require_linked and resolved_linked_output is not None:
            primary_output = resolved_linked_output
        consumer_output = (
            (deployment.outputs if deployment is not None else deployment_plan.outputs)[
                "app"
            ]
            if _split_runtime and deployment_plan is not None and not require_linked
            else resolved_linked_output or primary_output
        )
        success_messages = (
            [f"Successfully built {primary_output}"]
            if require_linked
            else [f"Successfully built {output_wasm}"]
        )
        if resolved_linked_output is not None and not require_linked:
            success_messages.append(f"Successfully linked {resolved_linked_output}")
        if (
            linked
            and not _split_runtime
            and resolved_linked_output is not None
            and not link_skipped
        ):
            assert app_export_contract is not None
            try:
                app_exports_manifest = _app_export_manifest(
                    app_export_contract, resolved_linked_output
                )
            except ValueError as exc:
                return None, _fail(
                    f"Linked WASM app export manifest is invalid: {exc}",
                    json_output,
                    command="build",
                )
            linked_export_signatures = _wasm_export_function_signatures(
                resolved_linked_output,
                export_name_prefix="molt_",
            )
            linked_runtime_import_names = {
                import_name
                for export_name in linked_export_signatures
                if (
                    import_name := _runtime_import_name_for_export_from_manifest(
                        export_name
                    )
                )
                is not None
            }
            linked_env_import_names = _collect_wasm_module_import_names(
                resolved_linked_output,
                "env",
            )
            linked_self_imports = linked_env_import_names.intersection(
                linked_export_signatures
            )
            unexpected_linked_self_imports = linked_self_imports.difference(
                wasm_output_runtime_export_names()
            )
            if unexpected_linked_self_imports:
                return None, _fail(
                    "Linked WASM has self-imports outside generated output export "
                    f"authority: {sorted(unexpected_linked_self_imports)!r}",
                    json_output,
                    command="build",
                )
            assert deployment is not None
            linked_manifest = deployment.outputs["manifest"]
            deployment.stage_payload(
                "manifest",
                encode_exact(
                    {
                        "version": WASM_EXECUTION_MANIFEST_VERSION,
                        "mode": "linked",
                        "launch": wasm_execution_manifest_launch(
                            resolved_capability_policy
                        ),
                        **(
                            {"optimizer": optimizer_attestation}
                            if optimizer_attestation is not None
                            else {}
                        ),
                        "abi": {
                            "runtime_imports": _runtime_import_abi_manifest(
                                resolved_linked_output,
                                linked_runtime_import_names,
                            ),
                            "linked_self_imports": sorted(linked_self_imports),
                            "app_exports": app_exports_manifest,
                        },
                        "modules": {
                            "linked": _file_asset(
                                resolved_linked_output,
                                resolved_linked_output.name,
                            )
                        },
                        "entry": {
                            "module": "linked",
                            "function": compiled_execution_symbol("molt_main"),
                        },
                    },
                    sort_keys=False,
                ),
            )
            artifacts["manifest"] = str(linked_manifest)

        # --split-runtime: wasm_link.py produces app.wasm + molt_runtime.wasm;
        # generate manifest.json and worker.js shim here.
        if _split_runtime and runtime_reloc_wasm is not None and not link_skipped:
            assert app_export_contract is not None
            assert deployment is not None
            split_dir = deployment.root

            app_wasm = split_dir / "app.wasm"
            rt_wasm = split_dir / "molt_runtime.wasm"
            manifest = split_dir / "manifest.json"
            wasm_asset_root = molt_root / "wasm"
            target_feature_manifest_src = (
                wasm_asset_root / TARGET_FEATURE_MANIFEST_ASSET_NAME
            )
            try:
                browser_asset_payloads = wasm_loader_asset_payloads(
                    wasm_asset_root,
                    BROWSER_WASM_ENTRY_ASSETS,
                )
                browser_asset_names = tuple(browser_asset_payloads)
                browser_asset_keys = browser_asset_manifest_keys(browser_asset_names)
                browser_assets = {
                    browser_asset_keys[name]: _bytes_asset(payload, name)
                    for name, payload in browser_asset_payloads.items()
                }
                target_feature_identity, target_feature_payload = (
                    capture_stable_regular_file(
                        target_feature_manifest_src,
                        label="WASM target feature manifest",
                    )
                )
                target_feature_manifest_asset = {
                    "path": TARGET_FEATURE_MANIFEST_ASSET_NAME,
                    "size": target_feature_identity.size,
                    "sha256": target_feature_identity.sha256,
                }
            except (OSError, ValueError) as exc:
                return None, _fail(
                    f"Invalid split-runtime browser asset closure: {exc}",
                    json_output,
                    command="build",
                )

            if not app_wasm.exists() or not rt_wasm.exists():
                return None, _fail(
                    "Split-runtime link did not produce expected artifacts "
                    f"(app.wasm={app_wasm.exists()}, molt_runtime.wasm={rt_wasm.exists()})",
                    json_output,
                    command="build",
                )
            try:
                app_exports_manifest = _app_export_manifest(
                    app_export_contract, app_wasm
                )
            except ValueError as exc:
                return None, _fail(
                    f"Split-runtime app export manifest is invalid: {exc}",
                    json_output,
                    command="build",
                )

            app_size = app_wasm.stat().st_size
            rt_size = rt_wasm.stat().st_size
            app_memory_min, app_table_min = _wasm_import_minima(app_wasm)
            rt_memory_min, rt_table_min = _wasm_import_minima(rt_wasm)
            # The app is a side module: it binds its runtime imports to the
            # runtime's exports directly (`placeSideModule`).
            runtime_abi_names = _runtime_host_abi_import_names()
            app_native_callable_import_names = _collect_wasm_module_import_names(
                app_wasm, "molt_native"
            )
            app_env_import_names = _collect_wasm_module_import_names(app_wasm, "env")
            runtime_env_import_names = _collect_wasm_module_import_names(rt_wasm, "env")
            browser_host_import_names = app_env_import_names | runtime_env_import_names
            runtime_import_abi = _runtime_import_abi_manifest(
                rt_wasm,
                runtime_abi_names,
            )
            shared_memory_initial_pages = max(
                app_memory_min or 0,
                rt_memory_min or 0,
            )
            shared_table_initial = max(
                app_table_min or 0,
                rt_table_min or 0,
                8192,
            )
            try:
                native_callables_manifest = _browser_native_callable_manifest(
                    native_artifact_plan,
                    required_symbols=app_native_callable_import_names,
                )
            except ValueError as exc:
                return None, _fail(
                    f"Split-runtime native callable manifest invalid: {exc}",
                    json_output,
                    command="build",
                )
            browser_embed_abi = {"native_callables": native_callables_manifest}
            bundle_manifest: BundleManifest | None = None
            bundle_tar = split_dir / "bundle.tar"
            with contextlib.suppress(FileNotFoundError):
                bundle_tar.unlink()
            if staged_external_native_artifacts:
                try:
                    bundle_manifest = _write_external_static_packages_bundle(
                        tuple(
                            artifact.runtime_root
                            for artifact in staged_external_native_artifacts
                        ),
                        bundle_tar,
                    )
                except (OSError, ValueError) as exc:
                    return None, _fail(
                        f"Failed to stage split-runtime external package bundle: {exc}",
                        json_output,
                        command="build",
                    )

            assets: dict[str, dict[str, object]] = {
                **browser_assets,
                "target_feature_manifest": target_feature_manifest_asset,
            }
            target_features = browser_target_feature_metadata(
                browser_host_import_names=browser_host_import_names,
                manifest_asset=target_feature_manifest_asset,
            )
            manifest_data: dict[str, Any] = {
                "version": WASM_EXECUTION_MANIFEST_VERSION,
                "mode": "split-runtime",
                "tree_shaken": True,
                "shared_memory_initial_pages": shared_memory_initial_pages,
                "shared_table_initial": shared_table_initial,
                "abi": {
                    "runtime_imports": runtime_import_abi,
                    "browser_embed": browser_embed_abi,
                    "app_exports": app_exports_manifest,
                },
                "modules": {
                    "runtime": _file_asset(rt_wasm, "molt_runtime.wasm"),
                    "app": _file_asset(app_wasm, "app.wasm"),
                },
                "assets": assets,
                "target_features": target_features,
                "total_size": app_size + rt_size,
                "instantiation_order": ["runtime", "app"],
                "entry": {
                    "module": "app",
                    "function": compiled_execution_symbol("molt_main"),
                },
                "launch": wasm_execution_manifest_launch(resolved_capability_policy),
            }
            if bundle_manifest is not None:
                bundle_size = bundle_tar.stat().st_size
                assets["bundle"] = {
                    **_file_asset(bundle_tar, "bundle.tar"),
                    "file_count": len(bundle_manifest["files"]),
                    "source_total_bytes": bundle_manifest["total_bytes"],
                }
                manifest_data["total_size"] = app_size + rt_size + bundle_size
            deployment.stage_payload(
                "manifest", encode_exact(manifest_data, sort_keys=False)
            )

            # Generate split-runtime Cloudflare Workers shim with full
            # WASI support and multi-module instantiation.
            worker_js = split_dir / "worker.js"
            deployment.stage_payload(
                "worker_js",
                _generate_split_worker_js(
                    deployment_manifest=manifest_data,
                    shared_memory_initial_pages=shared_memory_initial_pages,
                    shared_table_initial=shared_table_initial,
                ).encode("utf-8"),
            )
            try:
                for name, payload in browser_asset_payloads.items():
                    deployment.stage_payload(f"asset:{name}", payload)
            except OSError as exc:
                return None, _fail(
                    f"Failed to stage split-runtime browser asset closure: {exc}",
                    json_output,
                    command="build",
                )
            try:
                deployment.stage_payload("target_features", target_feature_payload)
            except OSError as exc:
                return None, _fail(
                    f"Failed to stage split-runtime target feature manifest: {exc}",
                    json_output,
                    command="build",
                )

            # Generate wrangler.jsonc for Cloudflare Workers deployment.
            # JSONC is the modern Wrangler config shape and matches the
            # live-verification tooling contract.
            wrangler_jsonc = split_dir / "wrangler.jsonc"
            deployment.stage_payload(
                "wrangler_config",
                _generate_split_wrangler_jsonc(
                    WASM_WORKER_COMPATIBILITY_DATE,
                    browser_asset_names,
                ).encode("utf-8"),
            )
            bundle_root = split_dir
            artifacts.update(
                {
                    "app_wasm": str(app_wasm),
                    "runtime_wasm": str(rt_wasm),
                    "manifest": str(manifest),
                    "worker_js": str(worker_js),
                    "wrangler_config": str(wrangler_jsonc),
                }
            )
            if bundle_manifest is not None:
                artifacts["bundle_tar"] = str(bundle_tar)

            # Cloudflare Workers isolate memory limit: 128MB.
            # Warn if the combined WASM size exceeds a safe threshold.
            combined_mb = (app_size + rt_size) / (1024 * 1024)
            if combined_mb > 100:
                success_messages.append(
                    f"WARNING: Combined WASM size ({combined_mb:.1f}MB) approaches "
                    f"Cloudflare Workers 128MB isolate memory limit. "
                    f"Consider enabling --stdlib-profile micro for smaller builds."
                )
            success_messages.append(
                f"Split runtime: {app_wasm.name} ({app_size // 1024}KB) "
                f"+ {rt_wasm.name} ({rt_size // 1024}KB)"
            )

        if precompile and not link_skipped:
            manifest_value = artifacts.get("manifest")
            if not isinstance(manifest_value, str):
                return None, _fail(
                    "--precompile requires linked or split-runtime output with a canonical manifest",
                    json_output,
                    command="build",
                )
            if host_binary is None:
                return None, _fail(
                    "--precompile requires a matching molt-wasm-host binary "
                    "(set MOLT_WASM_HOST_BIN or build the runtime Cargo profile)",
                    json_output,
                    command="build",
                )
            try:
                precompile_proc = _run_completed_command(
                    [host_binary, "--precompile", manifest_value],
                    cwd=molt_root,
                    env=deployment.precompile_environment()
                    if deployment is not None
                    else None,
                    capture_output=True,
                    memory_guard_prefix="MOLT_WASM_LINK",
                    timeout=60,
                )
                if precompile_proc.returncode != 0:
                    detail = (
                        subprocess_output_text(precompile_proc.stderr).strip()
                        or subprocess_output_text(precompile_proc.stdout).strip()
                    )
                    raise ValueError(
                        "molt-wasm-host precompilation failed"
                        + (f": {detail}" if detail else "")
                    )
                receipt_artifacts = _precompile_receipt_artifacts(
                    subprocess_output_text(precompile_proc.stdout)
                )
                _validate_precompile_receipt_outputs(receipt_artifacts)
                assert deployment is not None
                expected_roles = {"main": "cwasm"}
                if _split_runtime:
                    expected_roles["runtime"] = "runtime_cwasm"
                if receipt_artifacts.keys() != expected_roles.keys():
                    raise ValueError(
                        "Host precompile receipt does not cover the deployment modules"
                    )
                for role, output_role in expected_roles.items():
                    artifact = receipt_artifacts[role]
                    source = deployment.outputs[
                        "runtime"
                        if role == "runtime"
                        else "app"
                        if _split_runtime
                        else "linked"
                    ]
                    if (
                        Path(str(artifact["path"])).resolve()
                        != deployment.outputs[output_role].resolve()
                        or Path(str(artifact["source"])).resolve() != source.resolve()
                        or artifact["source_sha256"]
                        != _file_asset(source, source.name)["sha256"]
                    ):
                        raise ValueError(
                            "Host precompile receipt escaped its private deployment generation"
                        )
            except subprocess.TimeoutExpired as exc:
                detail = (
                    subprocess_output_text(exc.stderr).strip()
                    or subprocess_output_text(exc.stdout).strip()
                )
                return None, _fail(
                    f"Precompilation timed out after {exc.timeout} seconds"
                    + (f": {detail}" if detail else ""),
                    json_output,
                    command="build",
                )
            except (OSError, ValueError) as exc:
                return None, _fail(
                    f"Precompilation failed: {exc}",
                    json_output,
                    command="build",
                )
            cwasm_path = str(receipt_artifacts["main"]["path"])
            artifacts["cwasm"] = cwasm_path
            if "runtime" in receipt_artifacts:
                runtime_cwasm_path = str(receipt_artifacts["runtime"]["path"])
                artifacts["runtime_cwasm"] = runtime_cwasm_path
            success_messages.append(f"Precompiled {cwasm_path}")

        prepared = _PreparedNonNativeResult(
            primary_output=primary_output,
            consumer_output=consumer_output,
            bundle_root=bundle_root,
            linked_output_path=resolved_linked_output,
            success_messages=success_messages,
            extra_fields={
                "linked": linked,
                "require_linked": require_linked,
                **(
                    {"linked_output": str(resolved_linked_output)}
                    if resolved_linked_output is not None
                    else {}
                ),
                **({"cwasm_output": cwasm_path} if cwasm_path is not None else {}),
                **(
                    {"runtime_cwasm_output": runtime_cwasm_path}
                    if runtime_cwasm_path is not None
                    else {}
                ),
            },
            artifacts=artifacts,
            published_products=published_products,
        )
        if deployment is not None:
            try:
                assert deployment_sources is not None
                deployment_sources.verify()
                for identity in admitted_link_inputs:
                    verify_stable_regular_file_identity(
                        identity, label="WASM link input"
                    )
                deployment.publish(
                    link_fingerprints.FinalLinkReceiptRequest.from_fingerprint(
                        link_fingerprint_path, link_fingerprint
                    ),
                    validate_inputs=validate_inputs,
                    observe_commit=observe_publication,
                )
            except (OSError, ValueError, RuntimeError) as exc:
                return None, _fail(
                    f"Failed to publish WASM deployment: {exc}",
                    json_output,
                    command="build",
                )
            prepared = deployment.public_result(prepared)
        if observe_publication is not None and publication_tokens is None:
            input_report.refuse("WASM build has no observed publication generation")
        return replace(prepared, publication_tokens=publication_tokens), None
    return _PreparedNonNativeResult(
        primary_output=output_artifact,
        consumer_output=output_artifact,
        bundle_root=None,
        linked_output_path=linked_output_path,
        success_messages=[f"Successfully built {output_artifact}"],
        extra_fields={},
        artifacts={"object": str(output_artifact)},
    ), None
