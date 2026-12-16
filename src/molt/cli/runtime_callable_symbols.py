from __future__ import annotations

from collections.abc import Callable, Mapping
from dataclasses import dataclass
import hashlib
import json
import time
from pathlib import Path

from molt._wasm_abi_generated import (
    RUNTIME_EXECUTION_ABIS,
    WASM_NON_RUNTIME_CALLABLE_INTRINSICS,
    WASM_PUBLIC_C_API_FUNCTION_SIGNATURES,
)
from molt.exact_json import canonical_json_sha256
from molt.file_publication import atomic_write_bytes
from molt.typed_cache import typed_cache
from molt.cli import native_symbol_inspection
from molt.cli.config_resolution import DEFAULT_RUNTIME_STDLIB_PROFILE
from molt.cli.installed_runtime_contract import InstalledNativeAdmission
from molt.cli.installed_runtime import (
    InstalledRuntimeCell,
    installed_native_callable_projection,
    select_installed_native_runtime,
)
from molt.cli.models import _RuntimeArtifactState
from molt.cli.output import CliFailure as _CliFailure
from molt.cli.output import fail as _fail
from molt.cli.runtime_native_build import (
    PrepareNativeRuntimeBuild,
    _ensure_native_runtime_lib_ready_for_codegen,
)
from molt.cli.runtime_native_codegen import (
    NativeRuntimeCodegenBinding,
    WasmRuntimeCallableBinding,
)
from molt.cli.runtime_native_generation import (
    NativeRuntimeGeneration,
    NativeRuntimeGenerationConsumerError,
)
from molt.cli.native_link_manifest import NativeLinkDependencyManifestError
from molt.toolchain_identity import (
    StableRegularFileHandle,
    StableRegularFileIdentity,
    capture_stable_regular_file,
    stable_regular_file_identity,
    verify_stable_regular_file_identity,
)


def _record_runtime_callable_stage_ms(
    stage_timings_ms: dict[str, float] | None,
    name: str,
    started_at: float,
) -> None:
    if stage_timings_ms is None:
        return
    stage_timings_ms[name] = round(
        max(0.0, (time.perf_counter() - started_at) * 1000.0),
        6,
    )


@dataclass(frozen=True, slots=True)
class RuntimeCallableProjection:
    """Materialized generation admitted against immutable archive-derived bytes."""

    identity: StableRegularFileIdentity
    semantic_digest: str


_RUNTIME_CALLABLE_REQUIREMENT = native_symbol_inspection.NativeSymbolRequirement(
    function_prefix="molt_",
    excluded_functions=WASM_NON_RUNTIME_CALLABLE_INTRINSICS,
)


@typed_cache(maxsize=1)
def _runtime_callable_catalog_identity() -> str:
    return canonical_json_sha256(
        {
            "abi": sorted(
                (name, abi.context, abi.physical_symbol)
                for name, abi in RUNTIME_EXECUTION_ABIS.items()
            ),
            "excluded": sorted(WASM_NON_RUNTIME_CALLABLE_INTRINSICS),
            "public_c_api": sorted(WASM_PUBLIC_C_API_FUNCTION_SIGNATURES),
        }
    )


def _runtime_callable_action_receipt(
    runtime_lib: Path, action: native_symbol_inspection._NativeSymbolAction
) -> Path:
    identity = canonical_json_sha256(
        {
            "native_symbols": native_symbol_inspection._native_symbol_action_identity(
                action.key
            ),
            "catalog": _runtime_callable_catalog_identity(),
        }
    )
    return runtime_lib.with_name(f"{runtime_lib.name}.callable_action.v1.{identity}")


def _read_runtime_callable_receipt(
    path: Path,
) -> tuple[StableRegularFileIdentity, str] | None:
    try:
        path.lstat()
    except FileNotFoundError:
        return None
    observed, payload = capture_stable_regular_file(
        path, label="runtime callable action receipt", max_bytes=65
    )
    digest = payload.removesuffix(b"\n")
    if (
        len(payload) != 65
        or len(digest) != 64
        or any(byte not in b"0123456789abcdef" for byte in digest)
    ):
        raise ValueError(f"runtime callable action receipt is malformed: {path}")
    return observed, digest.decode("ascii")


def _derive_runtime_callable_content(
    action: native_symbol_inspection._NativeSymbolAction,
) -> bytes:
    # This host-shared result must come from the admitted archive and reader.
    # An application-local symbol cache has no authority to publish it.
    members = native_symbol_inspection._symbol_artifact_members(
        action.opened.path, opened=action.opened, require_archive=True
    )
    facts = action.read(members)
    legacy = sorted(
        name
        for name, abi in RUNTIME_EXECUTION_ABIS.items()
        if abi.context == "Attached"
        and name in facts.defined_functions
        and name not in WASM_PUBLIC_C_API_FUNCTION_SIGNATURES
    )
    if legacy:
        raise ValueError(
            "legacy runtime callable definitions: " + ", ".join(legacy[:8])
        )
    symbols = tuple(
        sorted(
            name
            for name, abi in RUNTIME_EXECUTION_ABIS.items()
            if name.startswith("molt_")
            and name not in WASM_NON_RUNTIME_CALLABLE_INTRINSICS
            and abi.physical_symbol in facts.defined_functions
        )
    )
    if not symbols:
        raise ValueError("runtime staticlib defines no molt_* callable symbols")
    return _runtime_callable_projection_content(symbols)


def _runtime_callable_symbols_file(
    runtime_lib: Path,
    *,
    identity: StableRegularFileIdentity,
    target_triple: str | None = None,
    capture: native_symbol_inspection.NativeArtifactCapture | None = None,
) -> tuple[RuntimeCallableProjection | None, str | None]:
    """Admit the runtime callable action's result beside the admitted archive.

    The action key binds archive contents and the selected reader and ABI.
    The receipt is published after the archive and reader fences close, and
    addresses the exact projection bytes. Reuse still authenticates the archive.
    """
    try:
        with native_symbol_inspection._open_native_symbol_artifact(
            runtime_lib, identity, capture=capture
        ) as (opened, admitted):
            action = native_symbol_inspection._capture_native_symbol_action(
                opened,
                admitted,
                archive=True,
                nm_command=None,
                target_triple=target_triple,
                requirement=_RUNTIME_CALLABLE_REQUIREMENT,
            )
            receipt_path = _runtime_callable_action_receipt(runtime_lib, action)
            receipt = _read_runtime_callable_receipt(receipt_path)
            if receipt is None:
                content = _derive_runtime_callable_content(action)
                expected_sha256 = hashlib.sha256(content).hexdigest()
            else:
                content = None
                expected_sha256 = receipt[1]
            projection_path = runtime_lib.with_name(
                _runtime_callable_projection_name(
                    runtime_lib.name,
                    archive_sha256=admitted.sha256,
                    projection_sha256=expected_sha256,
                )
            )
            if content is not None:
                try:
                    atomic_write_bytes(
                        projection_path, content, exclusive=True, create_parent=False
                    )
                except FileExistsError:
                    pass
            projection = _admit_runtime_callable_projection(
                projection_path,
                runtime_lib=runtime_lib,
                archive_identity=admitted,
                expected_sha256=expected_sha256,
                _archive_opened=opened,
            )
            if receipt is not None:
                verify_stable_regular_file_identity(
                    receipt[0], label="runtime callable action receipt"
                )
            action.verify_reader()
        if content is not None:
            try:
                atomic_write_bytes(
                    receipt_path,
                    (expected_sha256 + "\n").encode("ascii"),
                    exclusive=True,
                    create_parent=False,
                )
            except FileExistsError:
                winner = _read_runtime_callable_receipt(receipt_path)
                if winner is None or winner[1] != expected_sha256:
                    raise ValueError(
                        "runtime callable action produced inconsistent results"
                    )
            from molt.cli.product_store import record_product_derivation

            record_product_derivation(projection_path)
        return projection, None
    except (OSError, ValueError) as exc:
        return None, f"runtime staticlib callable inspection failed: {exc}"


def _runtime_callable_projection_name(
    runtime_lib_name: str, *, archive_sha256: str, projection_sha256: str
) -> str:
    """Content-addressed name binding one projection to one archive generation."""
    return (
        f"{runtime_lib_name}.callable_symbols.v4."
        f"{archive_sha256}.{projection_sha256}.txt"
    )


def _runtime_callable_projection_content(symbols: tuple[str, ...]) -> bytes:
    """The one canonical byte encoding native codegen consumes."""
    return ("\n".join(symbols) + "\n").encode("utf-8")


def _runtime_callable_projection_symbols(content: bytes) -> tuple[str, ...]:
    """Decode only bytes that are exactly this module's canonical encoding."""
    try:
        text = content.decode("utf-8")
    except UnicodeDecodeError as exc:
        raise ValueError("runtime callable projection is not canonical UTF-8") from exc
    symbols = tuple(text[:-1].split("\n")) if text.endswith("\n") else ()
    if (
        not symbols
        or _runtime_callable_projection_content(symbols) != content
        or list(symbols) != sorted(set(symbols))
        or any(
            not name.startswith("molt_") or name in WASM_NON_RUNTIME_CALLABLE_INTRINSICS
            for name in symbols
        )
    ):
        raise ValueError("runtime callable projection is not canonical")
    return symbols


def _admit_runtime_callable_projection(
    path: Path,
    *,
    runtime_lib: Path,
    archive_identity: StableRegularFileIdentity,
    expected_sha256: str,
    captured: tuple[StableRegularFileIdentity, bytes] | None = None,
    _archive_opened: StableRegularFileHandle | None = None,
) -> RuntimeCallableProjection:
    """Admit one materialized projection by bytes, archive binding and location.

    The filename is a claim, never an authority: the captured bytes must have
    the expected digest and canonical encoding, and the name must address both
    those bytes and the exact archive generation beside which they are stored.
    ``_archive_opened`` is a borrow from native symbol or installed product
    admission, which has already hashed the archive and owns the descriptor
    through the projection and its closing fences.
    """
    identity, content = (
        captured
        if captured is not None
        else capture_stable_regular_file(
            path, label="native runtime callable projection", max_bytes=16 * 1024 * 1024
        )
    )
    if identity.path != path.absolute():
        raise ValueError("runtime callable projection observation names another path")
    if identity.sha256 != expected_sha256:
        raise ValueError(
            "runtime callable projection changed before archive-derived admission: "
            f"{path}; content does not match its archive-derived digest"
        )
    if (
        path.resolve(strict=True).parent
        != archive_identity.path.resolve(strict=True).parent
    ):
        raise ValueError(
            f"runtime callable projection {path} is not adjacent to its archive "
            f"{archive_identity.path}"
        )
    if path.name != _runtime_callable_projection_name(
        runtime_lib.name,
        archive_sha256=archive_identity.sha256,
        projection_sha256=identity.sha256,
    ):
        raise ValueError(
            f"runtime callable projection {path} is not named for archive "
            f"{archive_identity.sha256} and its own bytes"
        )
    symbols = _runtime_callable_projection_symbols(content)
    verify_stable_regular_file_identity(
        identity, label="native runtime callable projection"
    )
    if _archive_opened is None:
        native_symbol_inspection._require_unchanged_symbol_artifact(
            runtime_lib, archive_identity
        )
    elif _archive_opened.path != archive_identity.path or _archive_opened.stream.closed:
        raise ValueError("callable projection lost its admitted archive handle")
    # An owned caller already hashed this archive and retains the same context
    # through materialization. Its closing fences run before the result escapes.
    return RuntimeCallableProjection(
        identity, _runtime_callable_symbols_digest(symbols)
    )


def _installed_runtime_callable_projection(
    cell: InstalledRuntimeCell,
    admission: InstalledNativeAdmission,
) -> tuple[RuntimeCallableProjection | None, str | None]:
    """Admit the signed cell's projection; installed Molt never reads symbols.

    The release producer materialized these bytes with
    ``_runtime_callable_symbols_file``. They must equal the signed cell record,
    be canonical, and be addressed to the retained archive this operation
    admitted. There is no symbol-reader fallback.
    """
    try:
        installed_native_callable_projection(cell, admission)
        return (
            RuntimeCallableProjection(
                admission.callable_projection, admission.callable_semantic_digest
            ),
            None,
        )
    except (OSError, ValueError) as exc:
        return None, f"installed runtime callable projection admission failed: {exc}"


def _runtime_callable_symbols_digest(symbols: tuple[str, ...]) -> str:
    """Digest the same immutable symbol tuple used for the byte projection."""
    if not symbols:
        return ""
    payload = json.dumps(
        {
            "schema": "runtime-callable-symbols-v3-logical-execution-abi",
            "non_runtime_callable_intrinsics": sorted(
                WASM_NON_RUNTIME_CALLABLE_INTRINSICS
            ),
            "symbols": symbols,
        },
        sort_keys=True,
        separators=(",", ":"),
    ).encode("utf-8")
    return hashlib.sha256(payload).hexdigest()


def _stage_runtime_callable_symbols_for_native_codegen(
    runtime_state: _RuntimeArtifactState,
    *,
    target_triple: str | None,
    json_output: bool,
    runtime_cargo_profile: str,
    molt_root: Path,
    cargo_timeout: float | None,
    stdlib_profile: str | None = DEFAULT_RUNTIME_STDLIB_PROFILE,
    resolved_modules: set[str] | frozenset[str] | None = None,
    is_wasm_freestanding: bool = False,
    stage_timings_ms: dict[str, float] | None = None,
    prepare_runtime_build: PrepareNativeRuntimeBuild | None = None,
) -> tuple[str, _CliFailure | None]:
    runtime_lib = runtime_state.runtime_lib
    # Readiness may be an in-flight producer that already owns the build
    # identity. Discard only the old codegen binding until it has completed.
    runtime_state.native_runtime_codegen_binding = None
    if runtime_lib is None or is_wasm_freestanding:
        runtime_state.revoke_native_runtime_admission()
        return "", None
    source_projection: (
        tuple[NativeRuntimeGeneration, RuntimeCallableProjection] | None
    ) = None
    projection_seconds = 0.0

    def consume_source_generation(
        generation: NativeRuntimeGeneration,
        capture: native_symbol_inspection.NativeArtifactCapture,
    ) -> None:
        nonlocal source_projection, projection_seconds
        if source_projection is not None:
            raise ValueError("native codegen received more than one source generation")
        started = time.perf_counter()
        try:
            projection, failure = _runtime_callable_symbols_file(
                generation.members[0][1].path,
                identity=generation.members[0][1],
                target_triple=target_triple,
                capture=capture,
            )
            if projection is None:
                raise NativeRuntimeGenerationConsumerError(
                    f"runtime callable projection failed: {failure}"
                )
            source_projection = generation, projection
        finally:
            projection_seconds += time.perf_counter() - started
            _record_runtime_callable_stage_ms(
                stage_timings_ms, "runtime_callable_symbols_file", started
            )

    ensure_start = time.perf_counter()
    runtime_ready = _ensure_native_runtime_lib_ready_for_codegen(
        runtime_state,
        target_triple=target_triple,
        json_output=json_output,
        runtime_cargo_profile=runtime_cargo_profile,
        molt_root=molt_root,
        cargo_timeout=cargo_timeout,
        diagnostics_enabled=False,
        phase_starts={},
        stdlib_profile=stdlib_profile,
        resolved_modules=resolved_modules,
        stage_timings_ms=stage_timings_ms,
        consume=consume_source_generation,
        prepare_runtime_build=prepare_runtime_build,
    )
    _record_runtime_callable_stage_ms(
        stage_timings_ms,
        "runtime_callable_symbols_ensure_runtime_lib",
        ensure_start + projection_seconds,
    )
    # Readiness selects an immutable generation. The original coordinate names
    # Cargo output and cannot authorize symbol projection or final linking.
    runtime_lib = runtime_state.runtime_lib
    if not runtime_ready or runtime_lib is None or not runtime_lib.exists():
        runtime_state.revoke_native_runtime_admission()
        failure = runtime_state.native_runtime_build_failure
        failure_detail = ""
        failure_data: dict[str, object] | None = None
        if failure is not None:
            failure_detail = (
                f" stage={failure.stage}; first_error={failure.summary!r};"
                + (
                    f" evidence={failure.evidence_path};"
                    if failure.evidence_path is not None
                    else ""
                )
            )
            failure_data = {"runtime_build_failure": failure.json_payload()}
        return "", _fail(
            "native runtime staticlib build failed"
            f"{failure_detail} expected_artifact={runtime_lib}; cannot stage the "
            "callable-symbol set native codegen requires.",
            json_output,
            command="build",
            data=failure_data,
        )
    build_identity = runtime_state.native_runtime_build_identity
    if build_identity is None:
        runtime_state.revoke_native_runtime_admission()
        return "", _fail(
            "native runtime readiness omitted its admitted build identity",
            json_output,
            command="build",
        )
    admission = runtime_state.installed_native_admission
    try:
        cell = select_installed_native_runtime(
            molt_root,
            target_triple=target_triple,
            cargo_profile=runtime_cargo_profile,
            stdlib_profile=stdlib_profile,
            extra_runtime_features=runtime_state.extra_runtime_features,
        )
        if cell is not None and admission is None:
            raise ValueError(
                "installed runtime has no admitted generation for code generation"
            )
        if cell is None and admission is not None:
            raise ValueError("installed runtime selection changed after admission")
        if admission is not None:
            # The operation's installed admission hashed these retained members
            # and validated their receipt and custody; bind that exact
            # generation through its fences instead of reading it again.
            if (
                admission.runtime_lib != runtime_lib
                or admission.build_identity != build_identity
            ):
                raise ValueError(
                    "installed native runtime admission names another generation"
                )
            admission.verify()
            archive_identity = admission.archive
            manifest_identity = admission.manifest
            link_facts = admission.link_facts
            custody = admission.custody
        else:
            generation = runtime_state.native_runtime_generation
            if (
                generation is None
                or generation.runtime_lib != runtime_lib
                or generation.build_identity != build_identity
                or source_projection is None
                or source_projection[0] is not generation
            ):
                raise ValueError("native codegen lost its admitted source generation")
            generation.verify()
            archive_identity = generation.members[0][1]
            manifest_identity = generation.members[1][1]
            link_facts = generation.link_facts
            custody = generation.custody
    except (OSError, ValueError, NativeLinkDependencyManifestError) as exc:
        runtime_state.revoke_native_runtime_admission()
        return "", _fail(
            f"native runtime changed before callable codegen admission: {exc}",
            json_output,
            command="build",
        )
    if admission is None:
        assert source_projection is not None
        projection = source_projection[1]
        symbols_failure = None
    else:
        symbol_file_start = time.perf_counter()
        assert cell is not None
        projection, symbols_failure = _installed_runtime_callable_projection(
            cell, admission
        )
        _record_runtime_callable_stage_ms(
            stage_timings_ms,
            "runtime_callable_symbols_file",
            symbol_file_start,
        )
    if projection is None:
        runtime_state.revoke_native_runtime_admission()
        return "", _fail(
            "failed to admit the runtime staticlib's molt_* callable "
            f"symbols for {runtime_lib}: {symbols_failure}. Native codegen "
            "requires callable inputs admitted from the selected runtime archive.",
            json_output,
            command="build",
        )
    binding = NativeRuntimeCodegenBinding(
        runtime_lib=runtime_lib,
        build_identity=build_identity,
        archive=archive_identity,
        callable_symbols=projection.identity,
        semantic_digest=projection.semantic_digest,
        manifest=manifest_identity,
        link_facts=link_facts,
        custody=custody,
    )
    try:
        binding.verify()
    except (OSError, ValueError) as exc:
        runtime_state.revoke_native_runtime_admission()
        return "", _fail(
            f"native runtime changed while binding code generation: {exc}",
            json_output,
            command="build",
        )
    runtime_state.native_runtime_codegen_binding = binding
    return projection.semantic_digest, None


def wasm_runtime_callable_binding(
    reloc_runtime: StableRegularFileIdentity,
    linking_names: Callable[[Mapping[str, str]], frozenset[str]],
    *,
    projection_path: Path,
) -> WasmRuntimeCallableBinding:
    """Project the callables a relocatable runtime module defines.

    LLVM's wasm32 codegen links against this module with wasm-ld, so its
    linking symbol table is the authority, as the staticlib's symbol table is
    for native codegen. The projection is content-addressed in the build's
    projection sits beside the module, named for its own bytes, as the native
    projection sits beside its archive, in the same canonical encoding.
    """
    candidates = {
        name: abi.physical_symbol
        for name, abi in RUNTIME_EXECUTION_ABIS.items()
        if name.startswith("molt_") and name not in WASM_NON_RUNTIME_CALLABLE_INTRINSICS
    }
    defined = linking_names({physical: "function" for physical in candidates.values()})
    symbols = tuple(
        sorted(name for name, physical in candidates.items() if physical in defined)
    )
    if not symbols:
        raise ValueError("relocatable runtime WASM defines no molt_* callable symbols")
    content = _runtime_callable_projection_content(symbols)
    digest = hashlib.sha256(content).hexdigest()
    path = projection_path.with_name(f"{projection_path.name}.callables.{digest}.txt")
    try:
        atomic_write_bytes(path, content, exclusive=True, create_parent=False)
    except FileExistsError:
        pass
    else:
        from molt.cli.product_store import record_product_derivation

        record_product_derivation(path)
    identity = stable_regular_file_identity(path, label="runtime WASM callable symbols")
    if identity.sha256 != digest:
        raise ValueError(f"runtime WASM callable projection {path} has foreign bytes")
    return WasmRuntimeCallableBinding(
        runtime=reloc_runtime,
        callable_symbols=identity,
        semantic_digest=_runtime_callable_symbols_digest(symbols),
    )
