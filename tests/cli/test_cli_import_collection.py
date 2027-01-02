from __future__ import annotations

from tests.cli.native_link_test_support import resolve_native_artifact_plan
from tests.cli.frontend_test_support import prepare_entry_analysis
from tests.build_record_launcher import reported_launch_products
from tests.application_entry_support import (
    empty_app_export_contract,
    fixture_application_entries,
)

from molt.backend_protocol_generated import (
    LeaseJobSource,
    ProbeJobSource,
    ProgramLoweringPlan,
)
from molt.compiler_analysis.python_function_kind import FunctionKind

from tests.source_declaration_support import module_function

from molt.compiler_analysis.python_import_redirects import NO_IMPORT_REDIRECTS
from molt import compiled_symbols

from molt._wasm_abi_generated import compiled_execution_symbol

from molt.compilation_target import resolve_artifact_target
from molt.compilation_target import TargetKind
from tests.artifact_targets import artifact_target as _target

from tests.wasm_execution_manifest import wasm_execution_launch

from molt._wasm_abi_generated import WASM_EXECUTION_MANIFEST_VERSION

from molt.compiler_analysis.native_support_slice import ModuleBodySelection

from molt.cargo_execution_policy import cargo_profile_directory

from molt import host_capacity, native_target

from molt.compilation_target import admit_target

from molt.cli.build_request import BuildRequest

from molt.process_environment import ProcessEnvironment

from tests.runtime_build_identity_helper import native_runtime_build_inputs

from molt.cli.cache_keys import FunctionDigests

from molt.compiler_analysis import python_import_scan as _source_import_scan

import ast

from molt.compiler_analysis.python_imports import UnresolvedStaticImportError
import contextlib
import hashlib
import importlib
import importlib.util
import io
import json
import os
import re
import shutil
import stat
import subprocess
import sys
import tarfile
import threading
import time
import types
from concurrent.futures import ThreadPoolExecutor
from collections import Counter
from dataclasses import dataclass, replace
from multiprocessing.context import BaseContext
from pathlib import Path
from types import SimpleNamespace
from typing import Any, Callable, Iterator, Literal, Mapping, Never, Sequence, cast

import msgpack
import pytest

from tests.namespace_summary_test_support import seeded_admission

from molt.backend_environment import CodegenSelection
from molt.backend_protocol import BACKEND_DAEMON_PROTOCOL_VERSION
from molt.cli import entrypoint
from molt.backend_binary_identity import identify_backend_binary
import molt.wasm_artifact as wasm_artifact
from molt import c_api_symbols as cli_c_api_symbols
from molt._wasm_runtime_exports import wasm_static_link_runtime_symbols_for_imports
from molt.capability_manifest import CapabilityManifest
from molt.cli import backend_binary as cli_backend_binary
from molt.cli import backend_cache_setup as cli_backend_cache_setup
from molt.cli import backend_compile as cli_backend_compile
from molt.cli import backend_output_pipeline as cli_backend_output_pipeline
from molt.cli import backend_pipeline as cli_backend_pipeline
from molt.cli import build_diagnostics as cli_build_diagnostics
from molt.cli import build_inputs as cli_build_inputs
from molt.cli import build_output_layout as cli_build_output_layout
from molt.cli import build_results as cli_build_results
from molt.cli import config_resolution as cli_config_resolution
from molt.cli import external_native as cli_external_native
from molt.cli import frontend_execution as cli_frontend_execution
from molt.cli import frontend_parallel as cli_frontend_parallel
from molt.cli import frontend_pipeline as cli_frontend_pipeline
from molt.cli import link_fingerprints as cli_link_fingerprints
from molt.cli import link_pipeline as cli_link_pipeline
from molt.cli import maintenance as cli_maintenance
from molt.cli import module_cache as cli_module_cache
from molt.cli import module_dependencies as cli_module_dependencies
from molt.cli import module_resolution as cli_module_resolution
from molt.cli import module_source as cli_module_source
from molt.cli import module_stdlib_policy as cli_module_stdlib_policy
from molt.cli import native_symbol_inspection, wasm_link_inputs
from molt.cli.runtime_native_codegen import NativeRuntimeCodegenBinding
from molt.cli import non_native_output as cli_non_native_output
from molt.cli import runtime_features as cli_runtime_features
from molt.cli import script_commands as cli_commands
from molt.cli import source_extension_runtime_imports as cli_runtime_imports
from molt.cli import source_extensions as cli_source_extensions
from molt.cli import syntax_facts as cli_syntax_facts
from molt.cli import wrapper_build as cli_wrapper_build
from molt.cli.backend_artifact_contract import (
    BackendArtifactContract,
    BackendArtifactKind,
    BackendArtifactValidation,
    resolve_backend_artifact_contract,
)
from molt.cli.extension_manifest import _default_molt_c_api_version
from molt.cli.models import (
    _EMPTY_EXTERNAL_PACKAGE_NATIVE_ARTIFACT_PLAN,
    _ExternalNativeCallableExport,
    _ExternalNativeModuleAttrPublishSpec,
    _ExternalNativeModuleInitSpec,
    _ExternalPackageNativeArtifactPlan,
    _StagedExternalPackageNativeArtifact,
)
from molt.cli.external_native import (
    _ExternalNativeAbiSymbol,
    _ExternalNativeCapiSymbol,
    _ExternalPackageNativeArtifact,
)
from molt.cli.frontend_parallel import _FrontendWorkerResourceDecision
from molt.compiler_analysis.python_imports import (
    ModuleSourceRole,
    _StaticSourceExecutionRequest,
)
from molt.native_target import resolve_native_target_spec
from molt.cli.python_source_closure import (
    LocalPythonSourceClosure,
    local_python_import_closure,
)
from molt.cli.runtime_cargo_plan import RuntimeCargoPlan
from molt.cli.source_extension_link_requirements import (
    SourceExtensionLinkInput,
    SourceExtensionLinkLoadingPolicy,
    SourceExtensionLinkProvider,
    SourceExtensionLinkProviderKind,
    SourceExtensionLinkRequirements,
    read_source_extension_link_plan,
    source_extension_link_file,
)
from molt.cli.source_extension_object_closure import (
    finalize_source_extension_object_closure,
    source_extension_wasm_import_receipts,
)
from molt.cli.source_extension_object_closure_schema import (
    SOURCE_EXTENSION_NATIVE_SYMBOL_AUTHORITY,
    SOURCE_EXTENSION_OBJECT_CLOSURE_SCHEMA_VERSION,
    SOURCE_EXTENSION_WASM_SYMBOL_AUTHORITY,
)
from molt.frontend import ClassId, MoltValue, SimpleTIRGenerator
from molt.node_runtime import NodeRuntime, NodeRuntimeError
from molt.source_root import compiler_source_root
from molt.target_python import _DEFAULT_TARGET_PYTHON_VERSION, TargetPythonVersion
from molt.compiler_analysis.python_namespace_graph import PythonNamespacePremise
from molt.type_facts import Fact, FunctionFacts, ModuleFacts, TypeFacts
from molt.wasm_linking_symbols import parse_wasm_linking_symbols
from molt.cli.rust_cpu_policy import RustCpuPolicy
from tests.cli.native_link_test_support import (
    RUNTIME_BUILD_IDENTITY,
    NativeArchiveFixtureCatalog,
    native_codegen_binding,
    native_runtime_generation_fixture,
    write_test_static_archive,
    static_archive_bytes,
    transport_codegen_binding,
    write_one_shot_origin,
    write_test_darwin_sdk,
    write_test_native_link_manifest,
)
from tests.cli.process_guard import (
    cli_test_popen_kwargs,
    close_cli_test_process_group,
    run_cli_test_process,
)
from tests.compiler_identity_helper import (
    compiler_cargo_stdout,
    compiler_environment_inputs,
    stub_compiler_admission,
    write_compiler_source,
)
from tests.native_artifact_fixtures import (
    NativeSymbolFixture,
    native_relocatable_object,
)
from tests.runtime_build_identity_helper import (
    RuntimeFixtureRoot,
    runtime_wasm_codegen_binding_fixture,
    mock_wasm_optimizer_cache_fact,
    mock_wasm_optimizer_publications,
)
from tests.wasm_object_fixtures import (
    wasm_exporting_i64_unary_symbol as _wasm_exporting_i64_unary_symbol,
)
from tests.wasm_object_fixtures import (
    wasm_exporting_i64_unary_symbols as _wasm_exporting_i64_unary_symbols,
)
from tests.process_guard_common import (
    HUNG_CHILD_SOURCE,
    current_thread_only,
    install_module_view,
    hung_child_marker,
    stop_test_processes_carrying,
)
from molt.cli import build_locks as cli_build_locks
from molt.cli import env_paths as cli_env_paths
from molt.cli import extension_manifest as cli_extension_manifest
from molt.cli import json_cache as cli_json_cache
from molt.cli import models as cli_models
from molt.cli import output as cli_output
from molt import default_paths as molt_default_paths
from molt import file_hashing as molt_file_hashing
from molt import process_model as molt_process_model
from molt import source_root as molt_source_root
import socket
import tracemalloc
from molt.cli import backend_cache as cli_backend_cache
from molt.cli import build_command as cli_build_command
from molt.cli import artifact_sync as cli_artifact_sync
from molt.cli import backend_daemon_config as cli_backend_daemon_config
from molt.cli import backend_daemon_logs as cli_backend_daemon_logs
from molt.cli import backend_daemon_startup as cli_backend_daemon_startup
from molt.cli import cargo_profiles as cli_cargo_profiles
from molt.cli import native_main_stub as cli_native_main_stub
from molt.cli.backend_execution import _BackendDaemonCompileResult
from molt.cli.backend_ir import _PreparedBackendIR
from molt.cli.module_registry import build_module_registry
from molt.cli.frontend_execution import (
    _FrontendLayerExecutionContext,
    _FrontendLayerRuntimeHooks,
)
from molt.cli import process_execution as cli_process_execution
from molt.cli.process_execution import _TimedResult

cli_deps = importlib.import_module("molt.cli.deps")
cli_frontend_worker = importlib.import_module("molt.cli.frontend_worker")
cli_module_graph = importlib.import_module("molt.cli.module_graph")

# A scan of a whole closed program: no code holds a PEP 667 frame-locals
# writer (HF-901), so callbacks leave a helper's parameters in SSA.
WHOLE_PROGRAM = PythonNamespacePremise((), 0, 0, ())


ROOT = Path(__file__).resolve().parents[2]
_BACKEND_DAEMON_VERSION_REQUEST_BYTES = (
    f'{{"version":{BACKEND_DAEMON_PROTOCOL_VERSION}}}\n'.encode("ascii")
)
ARTIFACT_STATE = importlib.import_module("molt.cli.artifact_state")
ATOMIC_IO = importlib.import_module("molt.cli.atomic_io")
BACKEND_CACHE = importlib.import_module("molt.cli.backend_cache")
BACKEND_EXECUTION = importlib.import_module("molt.cli.backend_execution")
BACKEND_DAEMON_CUSTODY = importlib.import_module("molt.backend_daemon_custody")
BACKEND_IR = importlib.import_module("molt.cli.backend_ir")
CACHE_FINGERPRINTS = importlib.import_module("molt.cli.cache_fingerprints")
CACHE_KEYS = importlib.import_module("molt.cli.cache_keys")
backend_ir_transport = importlib.import_module("molt.cli.backend_ir_transport")
BackendIrProgram = backend_ir_transport.BackendIrProgram
COMMAND_RUNTIME = importlib.import_module("molt.cli.command_runtime")
LOCKFILES = importlib.import_module("molt.cli.lockfiles")
PROJECT_ROOTS = importlib.import_module("molt.cli.project_roots")
RUNTIME_BUILD = importlib.import_module("molt.cli.runtime_build")
RUNTIME_NATIVE_BUILD = importlib.import_module("molt.cli.runtime_native_build")
RUNTIME_WASM_BUILD = importlib.import_module("molt.cli.runtime_wasm_build")
RUNTIME_WASM_BUILD_SUPPORT = importlib.import_module(
    "molt.cli.runtime_wasm_build_support"
)
RUNTIME_WASM_BUILD_SPEC = importlib.import_module("molt.cli.runtime_wasm_build_spec")
RUNTIME_WASM_BUILD_POLICY = importlib.import_module(
    "molt.cli.runtime_wasm_build_policy"
)
RUNTIME_PATHS = importlib.import_module("molt.cli.runtime_paths")
RUNTIME_WASM_VALIDATION = importlib.import_module("molt.cli.runtime_wasm_validation")
RUNTIME_FINGERPRINTS = importlib.import_module("molt.cli.runtime_fingerprints")
RUNTIME_CALLABLE_SYMBOLS = importlib.import_module("molt.cli.runtime_callable_symbols")
NATIVE_LINK_COMMAND = importlib.import_module("molt.cli.native_link_command")
NATIVE_LINK_DEPS = importlib.import_module("molt.cli.native_link_deps")
TARGET_PYTHON = importlib.import_module("molt.target_python")


@pytest.fixture
def native_archives(
    monkeypatch: pytest.MonkeyPatch,
    runtime_fixture_root: RuntimeFixtureRoot,
) -> NativeArchiveFixtureCatalog:
    catalog = NativeArchiveFixtureCatalog()
    monkeypatch.setattr(
        native_symbol_inspection,
        "_read_native_global_symbol_facts",
        catalog.read_symbols,
    )
    monkeypatch.setattr(
        native_symbol_inspection,
        "_default_molt_cache",
        lambda: runtime_fixture_root.path / "symbol-cache",
    )
    return catalog


def _rewrite_preserving_mtime(
    path: Path, source: str, original: os.stat_result
) -> None:
    path.write_text(source, encoding="utf-8")
    os.utime(path, ns=(original.st_atime_ns, original.st_mtime_ns))


# exFAT (an artifact SSD where pytest tmp may live) cannot represent
# timestamps before the 1980 FAT epoch, so os.utime with a ~1970 time raises
# WinError 87. Shift artificial "old" mtimes above the epoch, preserving their
# relative order, so retention / rebuild-detection tests run on exFAT.
_EXFAT_EPOCH_NS = 315_532_800 * 1_000_000_000  # 1980-01-01 UTC in nanoseconds


def _set_stale_mtime(path: Path, *, ns_offset: int = 0) -> None:
    """Set an artificially OLD but exFAT-valid mtime (>= the 1980 FAT epoch)."""
    stamp = _EXFAT_EPOCH_NS + ns_offset
    os.utime(path, ns=(stamp, stamp))


def _fake_backend_ensure_success(backend_bin: Path, *args: object, **kwargs: object):
    del args, kwargs
    return cli_backend_binary._BackendBinaryEnsureResult(ok=True, binary=backend_bin)


@pytest.fixture
def real_syntax_facts_producer(monkeypatch: pytest.MonkeyPatch) -> None:
    """A build whose backend binary is faked still describes its sources
    with the real producer, admitted before the test fakes the backend."""
    producer = cli_syntax_facts._default_producer()
    monkeypatch.setattr(
        cli_frontend_pipeline,
        "build_syntax_facts_table",
        lambda **_kwargs: cli_syntax_facts.SyntaxFactsTable(lambda: producer),
    )


def _clear_molt_home_caches() -> None:
    molt_default_paths._default_user_state_cached.cache_clear()
    molt_default_paths._default_molt_home_cached.cache_clear()
    molt_default_paths._default_molt_bin_cached.cache_clear()
    cli_json_cache._PERSISTED_JSON_OBJECT_CACHE.clear()
    cli_module_source._source_content_sha256_cached.cache_clear()


def _enable_fake_backend_daemon_unix_socket(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setattr(BACKEND_EXECUTION.socket, "AF_UNIX", 1, raising=False)


def _compile_c_object(tmp_path: Path, name: str, source: str) -> Path:
    src = tmp_path / f"{name}.c"
    obj = tmp_path / f"{name}.o"
    src.write_text(source, encoding="utf-8")
    run_cli_test_process(
        ["clang", "-c", str(src), "-o", str(obj)],
        check=True,
        capture_output=True,
        text=True,
    )
    return obj


def _install_fake_backend_compile(
    monkeypatch: pytest.MonkeyPatch,
    *,
    output_bytes: bytes | None = None,
    backend_inputs: list[bytes | None] | None = None,
    backend_ir_files: list[Path] | None = None,
    seen_envs: list[dict[str, str] | None] | None = None,
) -> None:
    fake_runtime_root = (
        Path(os.environ["MOLT_CACHE"]) / "fake-native-runtime" / "dev-fast"
    )
    fake_runtime_lib = fake_runtime_root / RUNTIME_PATHS._runtime_lib_archive_name(
        "micro", None
    )
    fake_symbols_file = fake_runtime_root / "molt-runtime-symbols.txt"

    def write_fake_runtime_artifacts() -> None:
        fake_runtime_root.mkdir(parents=True, exist_ok=True)
        if not fake_runtime_lib.exists():
            fake_runtime_lib.write_bytes(
                static_archive_bytes(
                    native_relocatable_object(symbols=("molt_test_intrinsic",))
                )
            )
            write_test_native_link_manifest(
                fake_runtime_lib, build_identity=RUNTIME_BUILD_IDENTITY
            )
            fake_symbols_file.write_text("molt_test_intrinsic\n", encoding="utf-8")

    def fake_initialize_runtime_artifact_state(
        *,
        is_wasm: bool,
        emit_mode: str,
        **kwargs: object,
    ) -> cli_models._RuntimeArtifactState:
        state = cli_models._RuntimeArtifactState()
        if not is_wasm and emit_mode in {"bin", "obj"}:
            write_fake_runtime_artifacts()
            state.runtime_lib = fake_runtime_lib
        return state

    def fake_ensure_runtime_lib_ready(
        runtime_state: cli_models._RuntimeArtifactState, **kwargs: object
    ) -> bool:
        if runtime_state.runtime_lib is None:
            return True
        write_fake_runtime_artifacts()
        runtime_state.native_runtime_build_identity = RUNTIME_BUILD_IDENTITY
        runtime_state.native_runtime_generation = native_runtime_generation_fixture(
            runtime_state.runtime_lib,
            RUNTIME_BUILD_IDENTITY,
            consume=kwargs.get("consume"),
        )
        return True

    def fake_run_subprocess_captured_to_tempfiles(
        cmd: list[str], **kwargs: object
    ) -> subprocess.CompletedProcess[bytes]:
        backend_input = kwargs.get("input")
        if backend_inputs is not None:
            assert backend_input is None or isinstance(backend_input, bytes)
            backend_inputs.append(backend_input)
        if backend_ir_files is not None:
            assert "--ir-file" in cmd
            backend_ir_files.append(Path(cmd[cmd.index("--ir-file") + 1]))
        env = cast(dict[str, str] | None, kwargs.get("env"))
        if seen_envs is not None:
            seen_envs.append(dict(env) if env is not None else None)
        output = Path(cmd[cmd.index("--output") + 1])
        output.parent.mkdir(parents=True, exist_ok=True)
        output.write_bytes(
            native_relocatable_object(symbols=("molt_main",))
            if output_bytes is None
            else output_bytes
        )
        if "--capture-origin" in cmd:
            write_one_shot_origin(cmd)
        return subprocess.CompletedProcess(cmd, 0, b"", b"")

    write_fake_runtime_artifacts()

    monkeypatch.setattr(
        cli_backend_compile,
        "_run_subprocess_captured_to_tempfiles",
        fake_run_subprocess_captured_to_tempfiles,
    )
    monkeypatch.setattr(
        COMMAND_RUNTIME,
        "_run_subprocess_captured_to_tempfiles",
        fake_run_subprocess_captured_to_tempfiles,
    )
    monkeypatch.setattr(
        cli_backend_compile,
        "_initialize_runtime_artifact_state",
        fake_initialize_runtime_artifact_state,
    )
    monkeypatch.setattr(
        RUNTIME_BUILD,
        "_initialize_runtime_artifact_state",
        fake_initialize_runtime_artifact_state,
    )
    monkeypatch.setattr(
        cli_backend_compile,
        "_maybe_start_native_runtime_lib_ready_async",
        lambda *args, **kwargs: None,
    )
    monkeypatch.setattr(
        RUNTIME_NATIVE_BUILD,
        "_maybe_start_native_runtime_lib_ready_async",
        lambda *args, **kwargs: None,
    )
    monkeypatch.setattr(
        RUNTIME_NATIVE_BUILD, "_ensure_runtime_lib_ready", fake_ensure_runtime_lib_ready
    )
    # The synthetic producer and the final input capture describe the same
    # runtime. Keep generation/manifest admission real; this orchestration
    # fixture does not compile a runtime from the surrounding source checkout.
    monkeypatch.setattr(
        RUNTIME_NATIVE_BUILD,
        "current_native_runtime_build_inputs",
        lambda *args, **kwargs: native_runtime_build_inputs(RUNTIME_BUILD_IDENTITY),
    )
    monkeypatch.setattr(
        RUNTIME_CALLABLE_SYMBOLS,
        "_ensure_native_runtime_lib_ready_for_codegen",
        fake_ensure_runtime_lib_ready,
    )
    monkeypatch.setattr(
        RUNTIME_CALLABLE_SYMBOLS,
        "_runtime_callable_symbols_file",
        lambda runtime_lib, **_kwargs: (
            _runtime_callable_projection_fixture(fake_symbols_file),
            None,
        ),
    )


def _native_dispatch_binding_fixture(root: Path):
    from tempfile import mkdtemp

    from tests.cli.native_link_test_support import native_codegen_binding

    root.mkdir(parents=True, exist_ok=True)
    root = Path(mkdtemp(prefix="runtime-", dir=root))
    archive = root / "runtime.lib"
    if not archive.exists():
        write_test_static_archive(archive, payload=b"test runtime")
    return native_codegen_binding(archive, RUNTIME_BUILD_IDENTITY)


def _runtime_callable_projection_fixture(path: Path):
    from molt.toolchain_identity import stable_regular_file_identity

    # Orchestration-only fixture: the projection authority has its own real
    # archive-fact and mutation tests in test_cli_runtime_callable_symbols_authority.
    symbols = tuple(sorted(set(path.read_text(encoding="utf-8").splitlines())))
    return RUNTIME_CALLABLE_SYMBOLS.RuntimeCallableProjection(
        stable_regular_file_identity(path, label="test callable projection"),
        RUNTIME_CALLABLE_SYMBOLS._runtime_callable_symbols_digest(symbols),
    )


def test_resolve_module_path_prefers_package_over_module(tmp_path: Path) -> None:
    module = tmp_path / "shadowed.py"
    module.write_text("value = 'module'\n", encoding="utf-8")
    package_dir = tmp_path / "shadowed"
    package_dir.mkdir()
    package_init = package_dir / "__init__.py"
    package_init.write_text("value = 'package'\n", encoding="utf-8")
    assert (
        cli_module_resolution._resolve_module_path("shadowed", [tmp_path])
        == package_init
    )


def test_resolve_module_path_requires_exact_case(tmp_path: Path) -> None:
    package_dir = tmp_path / "tinygrad"
    package_dir.mkdir()
    tensor = package_dir / "tensor.py"
    tensor.write_text("class Tensor:\n    pass\n", encoding="utf-8")

    assert (
        cli_module_resolution._resolve_module_path("tinygrad.tensor", [tmp_path])
        == tensor
    )
    assert (
        cli_module_resolution._resolve_module_path("tinygrad.Tensor", [tmp_path])
        is None
    )


def test_prefixed_module_root_resolves_vendored_source_layout(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    vendor_root = tmp_path / "subprojects" / "array_api_compat" / "array_api_compat"
    package_root = vendor_root / "array_api_compat"
    common = package_root / "common"
    common.mkdir(parents=True)
    package_init = package_root / "__init__.py"
    package_init.write_text(
        "from .common._helpers import is_numpy_namespace\n", encoding="utf-8"
    )
    (common / "__init__.py").write_text("", encoding="utf-8")
    helper = common / "_helpers.py"
    helper.write_text(
        "def is_numpy_namespace(xp):\n    return True\n", encoding="utf-8"
    )
    monkeypatch.setenv(
        "MOLT_MODULE_ROOTS",
        f"scipy._external.array_api_compat={package_root}",
    )

    assert (
        cli_module_resolution._resolve_module_path(
            "scipy._external.array_api_compat",
            [tmp_path],
        )
        == package_init
    )
    assert (
        cli_module_resolution._resolve_module_path(
            "scipy._external.array_api_compat.common._helpers",
            [tmp_path],
        )
        == helper
    )
    assert (
        cli_module_resolution._module_name_from_path(
            helper,
            [vendor_root],
            cli_module_resolution._stdlib_root_path(),
        )
        == "scipy._external.array_api_compat.common._helpers"
    )


def test_prefixed_module_root_is_external_admission_root(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    vendor_package = tmp_path / "vendor" / "pkg"
    vendor_package.mkdir(parents=True)
    (vendor_package / "__init__.py").write_text("", encoding="utf-8")
    monkeypatch.setenv("MOLT_MODULE_ROOTS", f"upstream.pkg={vendor_package}")

    resolved = cli_module_resolution.resolve_module_roots(
        ROOT,
        ROOT,
        entry_search_root=ROOT,
        respect_pythonpath=False,
        lib_paths=[],
    )

    assert vendor_package.resolve() in resolved.roots
    assert vendor_package.resolve() in resolved.external_roots


def test_module_resolution_cache_snapshots_prefixed_root_env(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    first = tmp_path / "first" / "pkg"
    second = tmp_path / "second" / "pkg"
    first.mkdir(parents=True)
    second.mkdir(parents=True)
    first_init = first / "__init__.py"
    second_init = second / "__init__.py"
    first_init.write_text("VALUE = 1\n", encoding="utf-8")
    second_init.write_text("VALUE = 2\n", encoding="utf-8")
    stdlib_root = cli_module_resolution._stdlib_root_path()

    monkeypatch.setenv("MOLT_MODULE_ROOTS", f"upstream.pkg={first}")
    cache = cli_module_resolution._ModuleResolutionCache()
    assert (
        cli_module_resolution._resolve_module_path(
            "upstream.pkg",
            [tmp_path],
            module_root_aliases=cache.module_root_aliases,
            import_topology=cache.import_topology,
        )
        == first_init
    )
    assert (
        cache.module_name_from_path(first_init, [tmp_path], stdlib_root)
        == "upstream.pkg"
    )

    monkeypatch.setenv("MOLT_MODULE_ROOTS", f"upstream.pkg={second}")
    assert (
        cli_module_resolution._resolve_module_path(
            "upstream.pkg",
            [tmp_path],
            module_root_aliases=cache.module_root_aliases,
            import_topology=cache.import_topology,
        )
        == first_init
    )
    cache = cli_module_resolution._ModuleResolutionCache()
    assert (
        cli_module_resolution._resolve_module_path(
            "upstream.pkg",
            [tmp_path],
            module_root_aliases=cache.module_root_aliases,
            import_topology=cache.import_topology,
        )
        == second_init
    )
    assert (
        cache.module_name_from_path(second_init, [tmp_path], stdlib_root)
        == "upstream.pkg"
    )


def test_stdlib_test_support_layout_resolves_like_cpython() -> None:
    stdlib_root = cli_module_resolution._stdlib_root_path()
    support_pkg = cli_module_resolution._resolve_module_path(
        "test.support", [stdlib_root]
    )
    import_helper = cli_module_resolution._resolve_module_path(
        "test.support.import_helper", [stdlib_root]
    )
    os_helper = cli_module_resolution._resolve_module_path(
        "test.support.os_helper", [stdlib_root]
    )
    warnings_helper = cli_module_resolution._resolve_module_path(
        "test.support.warnings_helper", [stdlib_root]
    )

    assert support_pkg == stdlib_root / "test" / "support" / "__init__.py"
    assert import_helper == stdlib_root / "test" / "support" / "import_helper.py"
    assert os_helper == stdlib_root / "test" / "support" / "os_helper.py"
    assert warnings_helper == stdlib_root / "test" / "support" / "warnings_helper.py"


_PYTHON_CALL_KINDS = {"call_func", "call_keywords", "call_loaded_method"}


def _assert_one_python_call_gives_the_result(ops: list[dict[str, object]]) -> None:
    """The source has one call, and a later operation reads its result."""
    [index] = [i for i, op in enumerate(ops) if op.get("kind") in _PYTHON_CALL_KINDS]
    result = ops[index]["out"]
    assert any(result in (op.get("args") or ()) for op in ops[index + 1 :])


def _frontend_main_ops_for_import_source(
    source: str, **kwargs: object
) -> list[dict[str, object]]:
    gen = SimpleTIRGenerator(**kwargs)
    gen.visit(gen.prepare_source(source))
    ir = gen.to_json()
    return next(func["ops"] for func in ir["functions"] if func["name"] == "molt_main")


def _frontend_import_transaction_calls(
    ops: list[dict[str, object]],
) -> set[tuple[str, tuple[str, ...], int, bool]]:
    """Each ``__import__``-form import: (name, fromlist, level, globals is
    None); its operands are the transaction's."""
    const_none = {
        op["out"]
        for op in ops
        if op.get("kind") == "const_none" and isinstance(op.get("out"), str)
    }
    return {
        (op["s_value"], tuple(op["fromlist"]), op["value"], op["args"][1] in const_none)
        for op in ops
        if op.get("kind") == "import_name" and op.get("import_form") == "dunder"
    }


def _is_compiler_root(op: dict[str, object]) -> bool:
    """A compiler root (bedrock §13 M9): ``import_name`` in its ``root``
    form, which ensure owns without the public finders."""
    return op.get("kind") == "import_name" and op.get("import_form") == "root"


def _frontend_import_module_calls(ops: list[dict[str, object]]) -> set[str]:
    return {
        op["s_value"]
        for op in ops
        if op.get("kind") == "import_name" and op.get("import_form") == "module"
    }


def test_source_import_syntax_uses_import_transaction_not_module_import() -> None:
    ops = _frontend_main_ops_for_import_source(
        "import pkg.helper as helper\nimport json\n",
        known_modules={"json", "pkg", "pkg.helper"},
        stdlib_allowlist={"json"},
    )

    assert all(not _is_compiler_root(op) for op in ops)
    calls = _frontend_import_transaction_calls(ops)
    assert ("pkg.helper", (), 0, True) in calls
    assert ("json", (), 0, True) in calls
    assert "pkg.helper" not in _frontend_import_module_calls(ops)
    assert any(op.get("kind") == "module_import_from" for op in ops)


def test_literal_importlib_import_module_uses_public_import_module_intrinsic() -> None:
    ops = _frontend_main_ops_for_import_source(
        "import importlib\nvalue = importlib.import_module('json')\n",
        known_modules={"importlib", "json"},
        stdlib_allowlist={"importlib", "json"},
    )

    assert "json" in _frontend_import_module_calls(ops)
    assert all(
        name != "json"
        for name, _fromlist, _level, _globals_none in (
            _frontend_import_transaction_calls(ops)
        )
    )


@pytest.mark.usefixtures("host_syntax_facts")
def test_relative_from_import_syntax_is_canonicalized_before_transaction() -> None:
    ops = _frontend_main_ops_for_import_source(
        "from .helper import ping\n",
        module_name="pkg.main",
        module_spec_name="pkg.main",
        source_path="/tmp/pkg/main.py",
        known_modules={"pkg", "pkg.helper"},
    )

    assert all(not _is_compiler_root(op) for op in ops)
    calls = _frontend_import_transaction_calls(ops)
    assert ("pkg.helper", ("ping",), 0, True) in calls
    assert ("helper", ("ping",), 1, False) not in calls


@pytest.mark.usefixtures("host_syntax_facts")
def test_deferred_relative_import_preserves_call_time_globals_transaction() -> None:
    gen = SimpleTIRGenerator(
        module_name="pkg.entry",
        module_spec_name="pkg.entry",
        source_path="/tmp/pkg/entry.py",
        known_modules={"pkg", "pkg.child", "other.pkg", "other.pkg.child"},
        module_source_role="user",
    )
    from tests.source_declaration_support import assert_shared_tuple
    from tests.test_frontend_builtin_call_lowering import _statement_import

    source = "def load():\n    from .child import value\n__package__ = 'other.pkg'\n"
    gen.visit(gen.prepare_source(source))
    functions = gen.to_json()["functions"]
    load_ops = next(
        function["ops"]
        for function in functions
        if str(function["name"]).endswith(".load")
    )
    args = _statement_import(load_ops, "child", relative_level=1)
    assert_shared_tuple(gen, source, load_ops, args[3], ("value",))
    assert not _frontend_import_transaction_calls(load_ops)


def test_import_transaction_implementation_modules_use_bootstrap_imports() -> None:
    ops = _frontend_main_ops_for_import_source(
        "import os\nimport sys\n",
        module_name="importlib",
        module_source_role="stdlib",
        known_modules={"os", "sys"},
        stdlib_allowlist={"os", "sys"},
    )

    assert any(_is_compiler_root(op) for op in ops)
    assert not _frontend_import_transaction_calls(ops)


@pytest.mark.usefixtures("host_syntax_facts")
@pytest.mark.parametrize(
    ("module_name", "module_source_role"),
    [
        ("builtins", "stdlib"),
        ("importlib", "stdlib"),
        ("importlib.util", "stdlib"),
        ("_warnings", "stdlib"),
    ],
)
def test_bootstrap_module_functions_still_use_public_import_transactions(
    module_name: str,
    module_source_role: ModuleSourceRole,
) -> None:
    gen = SimpleTIRGenerator(
        module_name=module_name,
        known_modules={"os", "sys"},
        module_source_role=module_source_role,
    )
    gen.visit(
        gen.prepare_source("import sys\ndef load():\n    import os\n    return os\n")
    )
    functions = gen.to_json()["functions"]
    body = next(
        function["ops"] for function in functions if function["name"] == "molt_main"
    )
    load = next(
        function["ops"]
        for function in functions
        if str(function["name"]).endswith(".load")
    )
    assert any(_is_compiler_root(op) for op in body)
    assert not _frontend_import_transaction_calls(body)
    from tests.test_frontend_builtin_call_lowering import _statement_import

    members = _statement_import(load, "os")[3]
    assert any(op["kind"] == "const_none" and op["out"] == members for op in load)
    assert all(not _is_compiler_root(op) for op in load)


@pytest.mark.parametrize(
    "module_name",
    ["builtins", "_molt_importer", "importlib", "importlib.util", "_warnings"],
)
@pytest.mark.parametrize("explicit_role", [False, True])
def test_user_module_bootstrap_spelling_keeps_public_import_transactions(
    module_name: str,
    explicit_role: bool,
) -> None:
    ops = _frontend_main_ops_for_import_source(
        "import os\nimport sys\n",
        module_name=module_name,
        known_modules={"os", "sys"},
        **({"module_source_role": "user"} if explicit_role else {}),
    )

    assert all(not _is_compiler_root(op) for op in ops)
    calls = _frontend_import_transaction_calls(ops)
    assert ("os", (), 0, True) in calls
    assert ("sys", (), 0, True) in calls


def test_source_extension_runtime_python_imports_detects_c_import_calls() -> None:
    source = """
    static int exec(PyObject *module) {
        PyImport_ImportModule("math");
        IMPORT_GLOBAL("nativepkg.exceptions", ComplexWarning);
        npy_cache_import("nativepkg._core._internal", "normalize_axis_tuple");
        return 0;
    }
    """

    assert cli_runtime_imports.source_extension_runtime_python_imports(source) == (
        "math",
        "nativepkg._core._internal",
        "nativepkg.exceptions",
    )


def test_source_extension_runtime_python_imports_skips_helper_body_imports() -> None:
    source = """
    static int __Pyx_init_co_variables(void) {
        PyImport_ImportModule("inspect");
        return 0;
    }
    static PyObject *__Pyx_DecompressString(void) {
        PyImport_ImportModuleLevel("compression.zstd", NULL, NULL, NULL, 0);
        return NULL;
    }
    static int __pyx_pymod_exec__nativepkg(PyObject *module) {
        PyImport_ImportModule("numpy");
        IMPORT_GLOBAL("math", floor, floor_obj);
        return 0;
    }
    """

    assert cli_runtime_imports.source_extension_runtime_python_imports(source) == (
        "math",
        "numpy",
    )


def test_source_extension_runtime_python_imports_keeps_nested_init_context() -> None:
    source = r"""
    extern "C" {
    PyMODINIT_FUNC PyInit_nativepkg(void) {
        if (ready) {
            PyImport_ImportModule("math");
        }
        return NULL;
    }
    }
    static int helper(void) {
        PyImport_ImportModule("inspect");
        return 0;
    }
    """

    assert cli_runtime_imports.source_extension_runtime_python_imports(source) == (
        "math",
    )


def test_source_extension_runtime_python_imports_admits_cython_modinit_helpers() -> (
    None
):
    # Cython 3.x emits its unconditional exec-time imports inside dedicated
    # ``__Pyx_modinit_*`` helpers that ``__pyx_pymod_exec_<mod>`` calls during
    # ``Py_mod_exec``. scipy.ndimage's ``_ni_label`` imports Cython's
    # shared-utility module ``scipy._cyutility`` from
    # ``__Pyx_modinit_shared_function_import_code`` and ``numpy`` from
    # ``__Pyx_modinit_type_import_code``. Before the scanner recognized this
    # helper family those imports were dropped, so the witness failed at
    # runtime with ``No module named 'scipy._cyutility'``.
    source = r"""
    static int __Pyx_modinit_shared_function_import_code(void *mstate) {
        __pyx_t_1 = PyImport_ImportModule("scipy._cyutility");
        return 0;
    }
    static int __Pyx_modinit_type_import_code(void *mstate) {
        __pyx_t_1 = PyImport_ImportModule("numpy");
        return 0;
    }
    static int __Pyx_DecompressString(void) {
        PyImport_ImportModule("compression.zstd");
        return 0;
    }
    static int __pyx_pymod_exec__ni_label(PyObject *module) {
        if (unlikely((__Pyx_modinit_type_import_code(mstate) < 0))) return -1;
        if (unlikely((__Pyx_modinit_shared_function_import_code(mstate) < 0)))
            return -1;
        return 0;
    }
    """

    imports = cli_runtime_imports.source_extension_runtime_python_imports(source)
    # Teeth: both exec-time helper imports must be admitted...
    assert "scipy._cyutility" in imports
    assert "numpy" in imports
    # ...while the genuine lazy runtime helper stays excluded.
    assert "compression.zstd" not in imports
    assert imports == ("numpy", "scipy._cyutility")


def test_source_extension_eager_import_function_name_precise_cython_modinit() -> None:
    # The eager admission is scoped to the ``__Pyx_modinit_`` init family only;
    # arbitrary Cython runtime helpers stay lazy so their imports are not
    # dragged in as AOT roots.
    eager = cli_runtime_imports._source_extension_eager_import_function_name
    assert eager("__Pyx_modinit_shared_function_import_code")
    assert eager("__Pyx_modinit_type_import_code")
    assert eager("__Pyx_modinit_function_import_code")
    assert eager("__Pyx_modinit_global_init_code")
    assert eager("__pyx_pymod_exec__ni_label")
    assert eager("PyInit__ni_label")
    # Not eager: lazy Cython helpers / unrelated functions.
    assert not eager("__Pyx_init_co_variables")
    assert not eager("__Pyx_DecompressString")
    assert not eager("__Pyx_ImportType_3_2_8")
    assert not eager("helper")
    assert not eager(None)


def _sealed_manifest_custody_overrides() -> dict[str, Any]:
    """Overrides that mark a manifest as a sealed extension root.

    ``external_native._manifest_has_sealed_extension_custody`` keys on the
    ``sealed_from_*`` provenance fields, so a test that exercises sealed-root
    behavior must set them.
    """
    return {
        "sealed_from_manifest_sha256": "0" * 64,
        "sealed_from_extension_sha256": "0" * 64,
    }


@pytest.mark.parametrize("target_minor", [12, 13, 14, 15])
@pytest.mark.usefixtures("host_syntax_facts")
def test_sealed_manifest_runtime_import_field_is_self_contained_without_source(
    native_archives: NativeArchiveFixtureCatalog,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    target_minor: int,
) -> None:
    """A sealed manifest's persisted runtime-import field stages a C-only import.

    numpy imports ``numpy._core._exceptions`` only from its C source
    (``npy_static_data.c`` via ``IMPORT_GLOBAL``); no Python module importer
    pulls it. The retained source-input closure is for verification/resealing;
    admission must consume persisted facts without re-running the C scanner.
    The field must stage that submodule even when the original build checkout
    is absent. Without the field the submodule used to silently vanish.
    """
    selected_target = TargetPythonVersion(3, target_minor, 0)
    from unittest.mock import patch
    from molt.cli.syntax_facts import _CompilerHost

    external_root = tmp_path / "site"
    # The runtime-imported package-internal submodule has NO Python importer.
    hidden_path = external_root / "nativepkg" / "hidden.py"
    hidden_path.parent.mkdir(parents=True)
    hidden_path.write_text(
        "class Boom(RuntimeError):\n    pass\n",
        encoding="utf-8",
    )
    hidden_sha = hashlib.sha256(hidden_path.read_bytes()).hexdigest()
    overrides = {
        "target_python": selected_target.tag,
        "target_triple": "wasm32-wasip1",
        "platform_tag": "wasm32_wasip1",
        "runtime_linkage": "static_link",
        "artifact_kind": "wasm_relocatable_object",
        "python_exports": ["nativepkg.dynamic"],
        # This test supplies an already persisted projection, not a source scan.
        "runtime_python_import_modules": ["math", "nativepkg.hidden"],
    }
    overrides.update(_sealed_manifest_custody_overrides())
    _write_external_native_artifact(
        external_root,
        native_archives=native_archives,
        package="nativepkg",
        relative_module="_native",
        artifact_name="_native.molt.wasm",
        manifest_overrides=overrides,
    )

    def unexpected_runtime_import_scan(*args: Any, **kwargs: Any) -> Any:
        pytest.fail("admission must not scan C runtime imports")

    monkeypatch.setattr(
        cli_source_extensions,
        "source_extension_manifest_runtime_python_imports",
        unexpected_runtime_import_scan,
    )
    monkeypatch.setenv("MOLT_EXTERNAL_STATIC_PACKAGES", "nativepkg")
    policy, policy_error = cli_external_native._resolve_import_admission_policy(
        external_module_roots=(external_root,),
        program_module_roots=(),
        json_output=False,
        target=admit_target("wasm"),
    )
    assert policy_error is None
    assert policy is not None
    with patch.object(
        _CompilerHost, "inventory", autospec=True, side_effect=_CompilerHost.inventory
    ) as inventory:
        plan, plan_errors = resolve_native_artifact_plan(
            external_module_roots=(external_root,),
            admitted_packages=policy.admitted_external_packages,
            target=admit_target("wasm"),
            target_python=selected_target,
        )
    assert plan_errors == []
    assert plan is not None
    waves = [call.args[1] for call in inventory.call_args_list]
    assert {wave.target_minor for wave in waves} == {target_minor}
    assert [
        row.module_name
        for wave in waves
        for row in wave.sources
        if row.module_name == "nativepkg.hidden"
    ] == ["nativepkg.hidden"]
    artifact = plan.artifacts[0]
    # The stdlib import went to the AOT import-graph closure; the
    # package-internal C-only import got staged as a support module even though
    # no C source (and no Python importer) named it.
    assert artifact.runtime_python_imports == ("math",)
    assert artifact.runtime_python_import_modules == ("nativepkg.hidden",)
    assert ("nativepkg/hidden.py", hidden_sha) in artifact.support_file_sha256


@pytest.mark.parametrize("source_present", [False, True])
def test_manifest_without_runtime_import_custody_fails_closed(
    tmp_path: Path,
    source_present: bool,
) -> None:
    """Source availability never substitutes for missing publisher facts."""
    source = tmp_path / "native_exec.c"
    if source_present:
        source.write_text(
            'int module_exec(void) { PyImport_ImportModule("math"); }', encoding="utf-8"
        )
    manifest = {"sources": [str(source)], **_sealed_manifest_custody_overrides()}
    result, errors = cli_external_native._resolve_manifest_runtime_python_imports(
        manifest,
        package="nativepkg",
    )
    assert result == ()
    assert errors, "missing publisher custody must not activate a source rescan"
    joined = " ".join(errors)
    assert "runtime_python_import_modules" in joined
    assert "re-seal" in joined.lower()


@pytest.mark.parametrize(
    "value", [None, "math", ["math", "math"], ["re", "math"], [" math"], [1]]
)
def test_admission_rejects_malformed_persisted_runtime_imports(value: object) -> None:
    result, errors = cli_external_native._resolve_manifest_runtime_python_imports(
        {"runtime_python_import_modules": value},
        package="nativepkg",
    )
    assert result == ()
    assert errors and "runtime_python_import_modules" in errors[0]


def test_admission_accepts_attested_empty_runtime_imports() -> None:
    assert cli_external_native._resolve_manifest_runtime_python_imports(
        {"runtime_python_import_modules": []},
        package="nativepkg",
    ) == ((), [])


@pytest.mark.usefixtures("host_syntax_facts")
@pytest.mark.parametrize(
    "imported_module", ["nativepkg.missing", "nativepkg._sibling", "nativepkg._native"]
)
def test_attested_runtime_module_without_python_source_survives_admission(
    native_archives: NativeArchiveFixtureCatalog,
    tmp_path: Path,
    imported_module: str,
) -> None:
    external_root = tmp_path / "site"
    if imported_module == "nativepkg._sibling":
        _write_external_native_artifact(
            external_root,
            native_archives=native_archives,
            package="nativepkg",
            relative_module="_sibling",
        )
    _write_external_native_artifact(
        external_root,
        native_archives=native_archives,
        package="nativepkg",
        relative_module="_native",
        manifest_overrides={"runtime_python_import_modules": [imported_module]},
    )
    plan, errors = resolve_native_artifact_plan(
        external_module_roots=(external_root,),
        admitted_packages={"nativepkg"},
        target=admit_target("native"),
    )
    assert errors == []
    assert plan is not None
    artifact = next(
        item for item in plan.artifacts if item.module == "nativepkg._native"
    )
    # Rust reads the Python parent. Only graph resolution can tell a missing
    # leaf from a native sibling or the requesting extension itself.
    assert imported_module in artifact.runtime_python_imports


@pytest.mark.parametrize("source_imports", [(), ("math",)])
def test_runtime_import_producer_replaces_stale_facts_and_records_empty_closure(
    tmp_path: Path,
    source_imports: tuple[str, ...],
) -> None:
    source = tmp_path / "exec.c"
    statements = "".join(f'PyImport_ImportModule("{name}");' for name in source_imports)
    source.write_text(
        f"int module_exec(void) {{{statements} return 0;}}", encoding="utf-8"
    )
    manifest: dict[str, Any] = {
        "runtime_python_import_modules": ["nativepkg.stale"],
        "object_closure": {
            "objects": [
                {
                    "source": str(source),
                    "language": "c",
                    "source_sha256": hashlib.sha256(source.read_bytes()).hexdigest(),
                }
            ]
        },
    }
    errors = cli_source_extensions.canonicalize_source_extension_manifest_runtime_python_imports(
        manifest,
        manifest_path=tmp_path / "extension_manifest.json",
    )
    assert errors == []
    assert manifest["runtime_python_import_modules"] == list(source_imports)


def test_source_extension_runtime_python_import_scan_filters_import_callees() -> None:
    source = """
static int module_exec(PyObject *module) {
    // PyImport_ImportModule("comment_only");
    const char *debug = "PyImport_ImportModule(\"string_only\")";
    PyImport_ImportModule("math");
    IMPORT_GLOBAL("numpy._core._internal", "dtype", dtype_obj);
    npy_cache_import("numpy.exceptions", "AxisError");
    import_helper("nativepkg._internal");
    important("not_a_module");
    return 0;
}
"""

    assert cli_runtime_imports.source_extension_runtime_python_imports(source) == (
        "math",
        "nativepkg._internal",
        "numpy._core._internal",
        "numpy.exceptions",
    )


def test_source_extension_manifest_runtime_python_imports_uses_object_closure_sources(
    tmp_path: Path,
) -> None:
    closure_source = tmp_path / "closure.c"
    stale_top_level_source = tmp_path / "stale.c"
    closure_source.write_text(
        "static int exec(PyObject *module) {\n"
        '    PyImport_ImportModule("math");\n'
        "    return 0;\n"
        "}\n",
        encoding="utf-8",
    )
    stale_top_level_source.write_text(
        "static int exec(PyObject *module) {\n"
        '    PyImport_ImportModule("json");\n'
        "    return 0;\n"
        "}\n",
        encoding="utf-8",
    )
    manifest_path = tmp_path / "artifact.extension_manifest.json"
    manifest = {
        "sources": [str(stale_top_level_source)],
        "object_closure": {
            "objects": [
                {
                    "source": str(closure_source),
                    "language": "c",
                    "source_sha256": hashlib.sha256(
                        closure_source.read_bytes()
                    ).hexdigest(),
                }
            ]
        },
    }

    imports, errors = (
        cli_source_extensions.source_extension_manifest_runtime_python_imports(
            manifest,
            manifest_path=manifest_path,
        )
    )

    assert errors == []
    assert imports == ("math",)


def test_source_extension_manifest_runtime_python_imports_rejects_partial_closure(
    tmp_path: Path,
) -> None:
    closure_source = tmp_path / "closure.c"
    missing_source = tmp_path / "generated" / "missing.c"
    closure_source.write_text(
        "static int exec(PyObject *module) {\n"
        '    PyImport_ImportModule("math");\n'
        "    return 0;\n"
        "}\n",
        encoding="utf-8",
    )
    manifest_path = tmp_path / "artifact.extension_manifest.json"
    manifest: dict[str, object] = {
        "object_closure": {
            "objects": [
                {
                    "source": str(missing_source),
                    "language": "c",
                    "source_sha256": "0" * 64,
                },
                {
                    "source": str(closure_source),
                    "language": "c",
                    "source_sha256": hashlib.sha256(
                        closure_source.read_bytes()
                    ).hexdigest(),
                },
            ]
        }
    }

    imports, errors = (
        cli_source_extensions.source_extension_manifest_runtime_python_imports(
            manifest,
            manifest_path=manifest_path,
        )
    )

    assert imports == ()
    assert errors == [
        "extension_manifest.json source missing: "
        "object_closure.objects[0].source: "
        f"{missing_source}"
    ]
    manifest["runtime_python_import_modules"] = ["nativepkg.persisted"]
    publication_errors = cli_source_extensions.canonicalize_source_extension_manifest_runtime_python_imports(
        manifest,
        manifest_path=manifest_path,
    )
    assert publication_errors == errors
    assert manifest["runtime_python_import_modules"] == ["nativepkg.persisted"]


def test_backend_ir_isolate_import_is_bounded_by_runtime_dispatch_roots(
    tmp_path: Path,
) -> None:
    entry_path = tmp_path / "demo.py"
    gc_path = tmp_path / "gc.py"
    machinery_path = tmp_path / "machinery.py"
    entry_path.write_text("import gc\n", encoding="utf-8")
    gc_path.write_text("", encoding="utf-8")
    machinery_path.write_text("", encoding="utf-8")
    module_graph = {
        "demo": entry_path,
        "gc": gc_path,
        "importlib.machinery": machinery_path,
    }
    module_order = ["gc", "importlib.machinery", "demo"]
    integration_state = cli_models._FrontendIntegrationState(
        functions=[
            {
                "name": compiled_symbols.module_init_symbol(module_name),
                "params": [],
                "return_abi": "void",
                "ops": [{"kind": "ret_void"}],
            }
            for module_name in module_order
        ],
        known_classes={},
    )
    prepared, error = BACKEND_IR._prepare_backend_ir(
        publish_application_entries=lambda plan: fixture_application_entries(
            tmp_path, plan, TARGET_PYTHON._DEFAULT_TARGET_PYTHON_VERSION.minor
        ),
        entry_module="demo",
        entry_execution_kind="script",
        module_graph=module_graph,
        logical_source_path_by_module={
            name: str(path) for name, path in module_graph.items()
        },
        namespace_portions_by_module={},
        known_modules=set(module_graph),
        stdlib_allowlist=set(module_graph),
        integration_state=integration_state,
        fail=cli_output.fail,
        json_output=True,
        module_order=module_order,
        runtime_import_dispatch_roots={"gc"},
        spawn_enabled=False,
        pgo_profile_summary=None,
        runtime_feedback_summary=None,
        emit_ir_path=None,
        target_python=TARGET_PYTHON._DEFAULT_TARGET_PYTHON_VERSION,
        validate_inputs=lambda: None,
        module_source_role_by_module={name: "user" for name in module_graph},
        facts_target=resolve_artifact_target(TargetKind.NATIVE),
    )

    assert error is None
    assert prepared is not None
    # Import bedrock (design doc 69 PR1): the native lane has no
    # molt_isolate_import string_eq chain; runtime import dispatch membership
    # is the registry's MODULE_INIT_TABLE column, bounded by the same
    # dispatch-roots authority the chain used.
    assert all(
        func["name"] != "molt_isolate_import" for func in prepared.ir["functions"]
    )
    registry = prepared.module_registry
    assert registry is not None
    gc_row = registry.row_of("gc")
    assert gc_row is not None
    assert gc_row.init_symbol == compiled_symbols.module_init_symbol("gc")
    machinery_row = registry.row_of("importlib.machinery")
    assert machinery_row is not None
    assert machinery_row.init_symbol == "", (
        "modules outside the runtime dispatch roots own no init lane"
    )
    assert (
        compiled_symbols.module_init_symbol("importlib.machinery")
        not in registry.init_symbols()
    )


def test_backend_ir_isolate_import_roots_runtime_support_closure(
    tmp_path: Path,
) -> None:
    module_names = [
        "gc",
        "importlib",
        "importlib.machinery",
        "importlib._bootstrap",
        "json",
        "demo",
    ]
    module_graph: dict[str, Path] = {}
    for module_name in module_names:
        module_path = tmp_path / f"{module_name.replace('.', '_')}.py"
        module_path.write_text("", encoding="utf-8")
        module_graph[module_name] = module_path
    module_order = list(module_names)
    integration_state = cli_models._FrontendIntegrationState(
        functions=[
            {
                "name": compiled_symbols.module_init_symbol(module_name),
                "params": [],
                "return_abi": "void",
                "ops": [{"kind": "ret_void"}],
            }
            for module_name in module_order
        ],
        known_classes={},
    )
    prepared, error = BACKEND_IR._prepare_backend_ir(
        publish_application_entries=lambda plan: fixture_application_entries(
            tmp_path, plan, TARGET_PYTHON._DEFAULT_TARGET_PYTHON_VERSION.minor
        ),
        entry_module="demo",
        entry_execution_kind="script",
        module_graph=module_graph,
        logical_source_path_by_module={
            name: str(path) for name, path in module_graph.items()
        },
        namespace_portions_by_module={},
        known_modules=set(module_graph),
        stdlib_allowlist=set(module_graph),
        integration_state=integration_state,
        fail=cli_output.fail,
        json_output=True,
        module_order=module_order,
        runtime_import_dispatch_roots={
            "gc",
            "importlib",
            "importlib.machinery",
            "importlib._bootstrap",
        },
        spawn_enabled=False,
        pgo_profile_summary=None,
        runtime_feedback_summary=None,
        emit_ir_path=None,
        target_python=TARGET_PYTHON._DEFAULT_TARGET_PYTHON_VERSION,
        validate_inputs=lambda: None,
        module_source_role_by_module={name: "user" for name in module_graph},
        facts_target=resolve_artifact_target(TargetKind.NATIVE),
    )

    assert error is None
    assert prepared is not None
    # Import bedrock (design doc 69 PR1): runtime-support-closure membership
    # is registry init-lane membership; the string_eq chain is gone.
    assert all(
        func["name"] != "molt_isolate_import" for func in prepared.ir["functions"]
    )
    registry = prepared.module_registry
    assert registry is not None
    init_symbols = set(registry.init_symbols())
    for module_name in (
        "gc",
        "importlib",
        "importlib.machinery",
        "importlib._bootstrap",
    ):
        row = registry.row_of(module_name)
        assert row is not None
        assert row.init_symbol == compiled_symbols.module_init_symbol(module_name)
        assert row.init_symbol in init_symbols
    json_row = registry.row_of("json")
    assert json_row is not None
    assert json_row.init_symbol == ""
    assert compiled_symbols.module_init_symbol("json") not in init_symbols


def test_backend_ir_isolate_import_initializes_static_native_artifacts(
    tmp_path: Path,
) -> None:
    entry_path = tmp_path / "demo.py"
    entry_path.write_text("import nativepkg.ndimage\n", encoding="utf-8")
    module_graph = {"demo": entry_path}
    module_order = ["demo"]
    integration_state = cli_models._FrontendIntegrationState(
        functions=[
            {
                "name": compiled_symbols.module_init_symbol("demo"),
                "params": [],
                "return_abi": "void",
                "ops": [{"kind": "ret_void"}],
            }
        ],
        known_classes={},
    )
    package_dir = tmp_path / "site" / "nativepkg"
    artifact_path = package_dir / "ndimage" / "_nd_image.molt.wasm"
    artifact_path.parent.mkdir(parents=True)
    artifact_path.write_bytes(b"\0asm\x01\0\0\0native")
    manifest_path = artifact_path.with_name(
        "_nd_image.molt.wasm.extension_manifest.json"
    )
    manifest_path.write_text("{}", encoding="utf-8")
    native_artifact_plan = _ExternalPackageNativeArtifactPlan(
        artifacts=(
            _ExternalPackageNativeArtifact(
                package="nativepkg",
                module="nativepkg.ndimage._nd_image",
                package_dir=package_dir,
                path=artifact_path,
                manifest_path=manifest_path,
                extension_sha256=hashlib.sha256(artifact_path.read_bytes()).hexdigest(),
                manifest_sha256=hashlib.sha256(manifest_path.read_bytes()).hexdigest(),
                capabilities=(),
                abi_tag="molt_abi1",
                target_triple="wasm32-wasip1",
                platform_tag="wasm32_wasip1",
                init_symbol="PyInit__nd_image",
                runtime_linkage="static_link",
                artifact_kind="wasm_relocatable_object",
                link_requirements=SourceExtensionLinkRequirements("wasm32-wasip1"),
                provided_capsules=("nativepkg.legacy._nd_image._ARRAY_API",),
                support_file_sha256=(
                    ("nativepkg/__init__.py", "a" * 64),
                    ("nativepkg/ndimage/__init__.py", "b" * 64),
                ),
                callable_exports=(
                    _ExternalNativeCallableExport(
                        module="nativepkg.ndimage",
                        name="gaussian_filter",
                        binding="module_attr",
                        abi="molt.object_callargs_v1",
                        deterministic=True,
                    ),
                ),
            ),
        )
    )

    prepared, error = BACKEND_IR._prepare_backend_ir(
        publish_application_entries=lambda plan: fixture_application_entries(
            tmp_path, plan, TARGET_PYTHON._DEFAULT_TARGET_PYTHON_VERSION.minor
        ),
        entry_module="demo",
        entry_execution_kind="script",
        module_graph=module_graph,
        logical_source_path_by_module={
            name: str(path) for name, path in module_graph.items()
        },
        namespace_portions_by_module={},
        known_modules=set(module_graph) | native_artifact_plan.native_module_names(),
        stdlib_allowlist=set(module_graph),
        integration_state=integration_state,
        fail=cli_output.fail,
        json_output=True,
        module_order=module_order,
        runtime_import_dispatch_roots={
            "nativepkg",
            "nativepkg.ndimage",
            "nativepkg.ndimage._nd_image",
            "nativepkg.legacy",
            "nativepkg.legacy._nd_image",
        },
        spawn_enabled=False,
        pgo_profile_summary=None,
        runtime_feedback_summary=None,
        emit_ir_path=None,
        target_python=TARGET_PYTHON._DEFAULT_TARGET_PYTHON_VERSION,
        native_artifact_plan=native_artifact_plan,
        validate_inputs=lambda: None,
        module_source_role_by_module={name: "user" for name in module_graph},
        facts_target=resolve_artifact_target(admit_target("wasm")),
    )

    assert error is None
    assert prepared is not None
    functions = {func["name"]: func["ops"] for func in prepared.ir["functions"]}
    root_init = compiled_symbols.module_init_symbol("nativepkg")
    public_init = compiled_symbols.module_init_symbol("nativepkg.ndimage")
    extension_init = compiled_symbols.module_init_symbol("nativepkg.ndimage._nd_image")
    legacy_parent_init = compiled_symbols.module_init_symbol("nativepkg.legacy")
    capsule_alias_init = compiled_symbols.module_init_symbol(
        "nativepkg.legacy._nd_image"
    )
    assert root_init in functions
    assert public_init in functions
    assert extension_init in functions
    assert legacy_parent_init in functions
    assert capsule_alias_init not in functions
    assert "molt_isolate_import" not in functions

    registry = prepared.module_registry
    assert registry is not None
    rows = prepared.ir["module_catalog"]["catalog_rows"]
    for module_name, init_symbol in (
        ("nativepkg", root_init),
        ("nativepkg.ndimage", public_init),
        ("nativepkg.ndimage._nd_image", extension_init),
        ("nativepkg.legacy", legacy_parent_init),
    ):
        row = registry.row_of(module_name)
        assert row is not None
        assert rows[row.id].name == module_name
        assert rows[row.id].init_symbol == init_symbol
        assert rows[row.id].kind == row.kind_code
    alias_row = registry.row_of("nativepkg.legacy._nd_image")
    target_row = registry.row_of("nativepkg.ndimage._nd_image")
    assert alias_row is not None and target_row is not None
    assert alias_row.init_symbol == ""
    assert alias_row.alias_target == target_row.id
    assert rows[alias_row.id].name == alias_row.name
    assert rows[alias_row.id].init_symbol is None
    assert rows[alias_row.id].alias_target == target_row.id

    extension_ops = functions[extension_init]
    invoke_ops = [op for op in extension_ops if op.get("kind") == "invoke_ffi"]
    assert invoke_ops == [
        {
            "kind": "invoke_ffi",
            "args": ["v0", "p0", "p1"],
            "out": "v1",
            "native_callable_export": (
                "__molt_static_pyinit__.nativepkg.ndimage._nd_image"
            ),
            "native_callable_binding": "direct_symbol",
            "native_callable_abi": "molt.pyinit_module_v1",
            "native_callable_symbol": "PyInit__nd_image",
        }
    ]
    assert extension_ops[extension_ops.index(invoke_ops[0]) + 1] == {
        "kind": "check_exception",
        "exception_edge": "origin",
        "value": 1,
    }
    extension_call_targets = [
        op.get("s_value") for op in extension_ops if op.get("kind") == "call"
    ]
    assert "molt_cpython_abi_prepare_static_extension" not in extension_call_targets
    assert "molt_cpython_abi_pyinit_module_to_bits" not in extension_call_targets
    assert not any(op.get("kind") == "module_cache_set" for op in extension_ops)

    # Init-exactly-once is owned by the shared ModuleTable on native and WASM;
    # generated bodies are pure executors and aliases are data-only rows.
    for init_name in (root_init, public_init, extension_init, legacy_parent_init):
        body_ops = functions[init_name]
        assert [op.get("kind") for op in body_ops[:5]] != [
            "const_str",
            "module_cache_get",
            "const_none",
            "is",
            "if",
        ]

    public_ops = functions[public_init]
    public_call_targets = [
        op.get("s_value") for op in public_ops if op.get("kind") == "call"
    ]
    public_const_names = [
        op.get("s_value") for op in public_ops if op.get("kind") == "const_str"
    ]
    assert extension_init not in public_call_targets
    assert "molt_module_ensure" in public_call_targets
    assert "nativepkg.ndimage._nd_image" in public_const_names
    assert "gaussian_filter" in public_const_names
    gaussian_attr_vars = {
        op.get("out")
        for op in public_ops
        if op.get("kind") == "const_str" and op.get("s_value") == "gaussian_filter"
    }
    exported_value_vars = {
        op.get("out")
        for op in public_ops
        if op.get("kind") == "module_get_attr"
        and len(op.get("args", [])) == 2
        and op["args"][1] in gaussian_attr_vars
    }
    assert exported_value_vars
    assert any(
        op.get("kind") == "module_set_attr"
        and len(op.get("args", [])) == 3
        and op["args"][1] in gaussian_attr_vars
        and op["args"][2] in exported_value_vars
        for op in public_ops
    )


def test_every_module_reason_pairs_one_root_with_one_closure() -> None:
    reason = cli_models.ModuleReason
    roots = {value for value in reason if value in cli_models._CLOSURE_OF_ROOT}
    closures = {value.closure for value in roots}
    assert len(closures) == len(roots)
    assert roots.isdisjoint(closures)
    assert roots | closures == set(reason)
    for value in closures:
        with pytest.raises(ValueError, match="is a closure reason"):
            value.closure


def test_include_modules_add_flag_and_config_roots() -> None:
    resolve = cli_config_resolution.resolve_include_modules
    assert resolve(flag=["b.c", "a"], build_cfg={"include-modules": ["a", "z"]}) == (
        "a",
        "b.c",
        "z",
    )
    assert resolve(flag=[], build_cfg=None) == ()
    with pytest.raises(ValueError, match=r"--include-module entries .*'a-b'"):
        resolve(flag=["a-b"], build_cfg=None)
    with pytest.raises(ValueError, match=r"include-modules entries .*'1x'"):
        resolve(flag=[], build_cfg={"include-modules": ["1x"]})
    with pytest.raises(ValueError, match="must be a list"):
        resolve(flag=[], build_cfg={"include-modules": "a"})


def test_build_request_carries_flag_and_config_include_modules() -> None:
    from molt.cli.build_request_resolution import (
        parse_build_arguments,
        resolve_build_request,
    )

    args = parse_build_arguments(
        ["--include-module", "pkg.plugin", "--include-module=pkg.other"],
        file_path="app.py",
    )
    request = resolve_build_request(
        args,
        build_cfg={"include-modules": ["pkg.config"]},
        cfg_capabilities=None,
        env={},
    )
    assert request.include_modules == ("pkg.config", "pkg.other", "pkg.plugin")


@pytest.mark.parametrize("profile", cli_config_resolution.STDLIB_PROFILE_CHOICES)
def test_every_stdlib_profile_resolves_its_whole_core_set(
    profile: str, monkeypatch: pytest.MonkeyPatch
) -> None:
    # Ambient artifact selection must never change the source roots.
    monkeypatch.setenv(cli_config_resolution.MOLT_STDLIB_PROFILE_ENV, profile)
    roots = [
        cli_module_resolution._stdlib_root_path(),
        cli_module_graph._upstream_lib(_DEFAULT_TARGET_PYTHON_VERSION).lib,
    ]
    core = cli_module_stdlib_policy._core_stdlib_module_names()
    assert core
    topology = cli_module_resolution.PythonImportTopology()
    unresolved = [
        name
        for name in core
        if cli_module_resolution._resolve_module_path(
            name, roots, import_topology=topology
        )
        is None
    ]
    assert unresolved == []


def test_runtime_import_machinery_is_a_wasm_pure_target_fact() -> None:
    machinery = cli_models.RuntimeImportMachinery
    assert machinery.for_build(admit_target("wasm"), "pure") is machinery.REGISTRY_ONLY
    assert (
        machinery.for_build(admit_target("wasm"), " Pure ") is machinery.REGISTRY_ONLY
    )
    assert machinery.for_build(admit_target("wasm"), "auto") is machinery.PYTHON
    assert machinery.for_build(admit_target("wasm"), None) is machinery.PYTHON
    assert machinery.for_build(admit_target("native"), "pure") is machinery.PYTHON


def test_run_subprocess_captured_to_tempfiles_does_not_block_on_inherited_pipes(
    tmp_path: Path,
) -> None:
    """A child that keeps the captured streams open neither blocks the run
    nor outlives it: the guard ends it once the command exits.

    The parent exits right after it starts the child, so no periodic sample
    can see the child under its parent. The guard must still find it (POSIX:
    the census of the command's process group before the reap; Windows: the
    Job) and close the tree, or the run fails as an infrastructure failure.
    """
    from molt.process_model import process_command_argv

    marker = hung_child_marker()
    child_pid_file = tmp_path / "sleeper.pid"
    parent = tmp_path / "parent.py"
    parent.write_text(
        "import pathlib, subprocess, sys\n"
        "child = subprocess.Popen(\n"
        f"    [sys.executable, '-c', {HUNG_CHILD_SOURCE!r}, {marker!r}],\n"
        "    stdout=sys.stdout,\n"
        "    stderr=sys.stderr,\n"
        ")\n"
        f"pathlib.Path({str(child_pid_file)!r}).write_text(str(child.pid), encoding='utf-8')\n"
        "print('parent-done', flush=True)\n",
        encoding="utf-8",
    )

    # A run that waited on the inherited pipes would reach the timeout long
    # before the child exits. A loaded host can take seconds to start and
    # census the processes, so the oracle is the timeout, not a wall bound.
    timeout = 30.0
    try:
        start = time.perf_counter()
        result = COMMAND_RUNTIME._run_subprocess_captured_to_tempfiles(
            [sys.executable, str(parent)],
            timeout=timeout,
        )
        elapsed = time.perf_counter() - start
        child_pid = int(child_pid_file.read_text(encoding="utf-8"))

        assert result.returncode == 0
        assert "parent-done" in cli_output.subprocess_output_text(result.stdout)
        assert elapsed < timeout
        assert result.descendants_closed is True
        argv = process_command_argv(child_pid)
        assert argv is None or marker not in argv
    finally:
        # The child never exits by itself; stop it if the guard did not.
        stop_test_processes_carrying(marker)


def test_build_module_lowering_metadata_precomputes_module_flags(
    tmp_path: Path,
) -> None:
    module_graph = {
        "app_entry": tmp_path / "app.py",
        "pkg": tmp_path / "pkg" / "__init__.py",
        "pkg.mod": tmp_path / "pkg" / "mod.py",
    }
    (
        logical_source_path_by_module,
        is_package_by_module,
        execution_kind_by_module,
    ) = cli_module_graph._build_module_lowering_metadata(
        module_graph,
        entry_module="app_entry",
        entry_execution_kind="script",
    )

    assert logical_source_path_by_module["pkg"] == str(module_graph["pkg"])
    assert logical_source_path_by_module["pkg.mod"] == str(module_graph["pkg.mod"])
    assert is_package_by_module["pkg"] is True
    assert is_package_by_module["pkg.mod"] is False
    assert execution_kind_by_module == {
        "app_entry": "script",
        "pkg": "imported",
        "pkg.mod": "imported",
    }


def test_find_project_root_observes_new_project_markers(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.delenv("MOLT_PROJECT_ROOT", raising=False)
    nested = tmp_path / "a" / "b"
    nested.mkdir(parents=True)
    entry = nested / "main.py"
    entry.write_text("print(1)", encoding="utf-8")
    (tmp_path / "pyproject.toml").write_text(
        "[project]\nname='outer'\n", encoding="utf-8"
    )
    assert PROJECT_ROOTS._find_project_root(entry) == tmp_path
    (nested / "pyproject.toml").write_text(
        "[project]\nname='inner'\n", encoding="utf-8"
    )
    assert PROJECT_ROOTS._find_project_root(entry) == nested
    (nested / "pyproject.toml").unlink()
    assert PROJECT_ROOTS._find_project_root(entry) == tmp_path


def test_compiler_source_root_is_independent_of_guest_cwd(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    from molt import source_root

    expected = source_root.compiler_source_root()
    monkeypatch.chdir(tmp_path)
    assert molt_source_root.compiler_source_root() == expected
    monkeypatch.setenv("MOLT_SOURCE_ROOT", str(tmp_path / "explicit-source"))
    assert molt_source_root.compiler_source_root() == tmp_path / "explicit-source"


def test_stdlib_precedence_ignores_coverage_table(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    spec_path = (
        tmp_path / "docs/spec/areas/compat/surfaces/stdlib/stdlib_surface_matrix.md"
    )
    spec_path.parent.mkdir(parents=True, exist_ok=True)
    spec_path.write_text("| Module |\n| --- |\n| json / pathlib |\n", encoding="utf-8")
    monkeypatch.setenv("MOLT_PROJECT_ROOT", str(tmp_path))
    monkeypatch.setenv("MOLT_SOURCE_ROOT", str(tmp_path))
    monkeypatch.chdir(tmp_path)
    protected = cli_module_stdlib_policy._stdlib_allowlist()
    assert {"sys", "builtins", "os", "encodings"} <= protected
    assert protected.isdisjoint({"json", "pathlib"})


def test_respect_pythonpath_keeps_repo_src_internal(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    src_root = ROOT / "src"
    monkeypatch.setenv("PYTHONPATH", str(src_root))

    resolved = cli_module_resolution.resolve_module_roots(
        ROOT,
        ROOT,
        entry_search_root=ROOT,
        respect_pythonpath=True,
        lib_paths=[],
    )

    assert src_root.resolve() in resolved.roots
    assert src_root.resolve() not in resolved.external_roots


def _closure_ir(caller: str, ops: list[dict[str, object]], *defined: str) -> dict:
    return {
        "functions": [
            {"name": caller, "ops": ops},
            *({"name": name, "ops": []} for name in defined),
        ]
    }


def test_static_backend_ir_compiled_call_closure_accepts_defined_bodies() -> None:
    call = {"kind": "call", "s_value": "py.copy.copy", "args": ["v0"], "out": "v1"}
    runtime = {"kind": "call", "s_value": "molt_copy_helper", "args": [], "out": "v2"}
    ir = _closure_ir("pyinit.demo", [call, runtime], "py.copy.copy")
    assert (
        BACKEND_IR.FunctionReferenceIndex.from_ir(ir).compiled_call_closure_issue()
        is None
    )


def test_static_backend_ir_compiled_call_closure_reports_missing_body() -> None:
    call = {"kind": "call", "s_value": "py.copy.copy", "args": ["v0"], "out": "v1"}
    ir = _closure_ir("pyinit.collections", [call])

    issue = BACKEND_IR.FunctionReferenceIndex.from_ir(ir).compiled_call_closure_issue()

    assert issue is not None
    assert "py.copy.copy at pyinit.collections[0]" in issue


def test_static_backend_ir_compiled_call_closure_allows_lazy_missing_import() -> None:
    ops = [
        {"kind": "const_str", "s_value": "bz2", "out": "v0"},
        {"kind": "const_none", "out": "v2"},
        {
            "kind": "call",
            "s_value": "molt_importlib_import_module",
            "args": ["v0", "v2"],
            "out": "v1",
        },
    ]
    ir = _closure_ir("py.zipfile.ZipFile_read", ops)
    assert (
        BACKEND_IR.FunctionReferenceIndex.from_ir(ir).compiled_call_closure_issue()
        is None
    )


def _libmolt_source_manifest_fields(
    *,
    native_symbols: NativeSymbolFixture | None = None,
    module: str,
    artifact_name: str,
    artifact_bytes: bytes,
    target_triple: str | None = None,
    runtime_linkage: str = "static_link",
    artifact_kind: str | None = None,
) -> dict[str, Any]:
    module_leaf = module.rsplit(".", 1)[-1]
    init_symbol = f"PyInit_{module_leaf}"
    object_name = f"{module_leaf}.o"
    digest = hashlib.sha256(artifact_bytes).hexdigest()
    resolved_target_triple = target_triple or native_target._host_target_triple()
    resolved_artifact_kind = artifact_kind or (
        "wasm_relocatable_object"
        if artifact_name.endswith(".molt.wasm")
        else "static_archive"
    )
    wasm_artifact_kind = resolved_artifact_kind == "wasm_relocatable_object"
    if wasm_artifact_kind:
        import_interface = wasm_artifact.parse_wasm_import_interface(artifact_bytes)
        linking_symbols = parse_wasm_linking_symbols(
            artifact_bytes,
            wasm_imports=import_interface.imports,
        )
        defined_symbols = sorted(linking_symbols.defined_names)
        undefined_symbols = sorted(linking_symbols.undefined_names)
        wasm_imports = list(
            source_extension_wasm_import_receipts(import_interface.imports)
        )
        runtime_symbols = list(
            wasm_static_link_runtime_symbols_for_imports(
                (
                    *undefined_symbols,
                    *(receipt["name"] for receipt in wasm_imports),
                ),
                typed_imports=(
                    (receipt["module"], receipt["name"]) for receipt in wasm_imports
                ),
            )
        )
        symbol_authority = SOURCE_EXTENSION_WASM_SYMBOL_AUTHORITY
    else:
        defined_symbols = list(
            (native_symbols or NativeSymbolFixture(functions=(init_symbol,))).defined
        )
        undefined_symbols = []
        wasm_imports = None
        runtime_symbols = []
        symbol_authority = SOURCE_EXTENSION_NATIVE_SYMBOL_AUTHORITY
    manifest: dict[str, Any] = {
        "schema_version": 1,
        "module": module,
        "molt_c_api_version": _default_molt_c_api_version(compiler_source_root()),
        "abi_tag": f"molt_abi{_default_molt_c_api_version(compiler_source_root())}",
        "python_tag": "py3",
        "target_python": _DEFAULT_TARGET_PYTHON_VERSION.tag,
        "target_triple": resolved_target_triple,
        "platform_tag": cli_extension_manifest._wheel_token(resolved_target_triple),
        "capabilities": ["module.extension.exec"],
        "extension": artifact_name,
        "extension_sha256": digest,
        "loader_kind": "libmolt_source",
        "init_symbol": init_symbol,
        "runtime_linkage": runtime_linkage,
        "artifact_kind": resolved_artifact_kind,
        "link_requirements": {
            "target_triple": resolved_target_triple,
            "items": [],
            "retained_symbols": [],
        },
        "provided_capsules": [],
        # These baseline synthetic object bytes contain no eager C imports.
        # Fixtures with real import-bearing sources explicitly derive the field
        # through the producer canonicalizer before writing their manifest.
        "runtime_python_import_modules": [],
        "object_closure": {
            "schema_version": SOURCE_EXTENSION_OBJECT_CLOSURE_SCHEMA_VERSION,
            "root_symbol": init_symbol,
            "init_symbol_owner": object_name,
            "defined_symbols": defined_symbols,
            "undefined_symbols": undefined_symbols,
            "runtime_symbols": runtime_symbols,
            "required_c_api_symbols": [],
            "required_capsules": [],
            "project_generated_c_api_symbols": [],
            **({"wasm_imports": wasm_imports} if wasm_imports is not None else {}),
            "objects": [
                {
                    "source": artifact_name,
                    "object": object_name,
                    "language": "c",
                    "source_sha256": digest,
                    "object_sha256": digest,
                    "defined_symbols": defined_symbols,
                    "undefined_symbols": undefined_symbols,
                    "compile_command": [
                        "fixture-compiler",
                        "-x",
                        "c",
                        "-c",
                        artifact_name,
                    ],
                    "symbol_authority": symbol_authority,
                    **(
                        {"symbol_command": ["fixture-nm"]}
                        if not wasm_artifact_kind
                        else {}
                    ),
                    "dependencies": [],
                    "required_c_api_symbols": [],
                    "required_capsules": [],
                }
            ],
        },
        "build": {},
    }
    finalize_source_extension_object_closure(manifest)
    return manifest


def _apply_manifest_overrides(
    manifest: dict[str, Any],
    manifest_overrides: dict[str, Any] | None,
    *,
    intentionally_invalid_object_closure: bool = False,
) -> None:
    if not manifest_overrides:
        return
    initial_closure = manifest.get("object_closure")
    initial_objects = (
        initial_closure.get("objects") if isinstance(initial_closure, dict) else None
    )
    initial_object = (
        dict(initial_objects[0])
        if isinstance(initial_objects, list)
        and initial_objects
        and isinstance(initial_objects[0], dict)
        else {}
    )
    for key, value in manifest_overrides.items():
        if (
            key == "object_closure"
            and isinstance(value, dict)
            and isinstance(manifest.get("object_closure"), dict)
        ):
            cast(dict[str, Any], manifest["object_closure"]).update(value)
        else:
            manifest[key] = value
    link_requirements = manifest.get("link_requirements")
    if isinstance(link_requirements, dict):
        link_requirements["target_triple"] = manifest["target_triple"]
    sources = manifest.get("sources")
    closure = manifest.get("object_closure")
    objects = closure.get("objects") if isinstance(closure, dict) else None
    if (
        isinstance(sources, list)
        and isinstance(objects, list)
        and len(sources) == len(objects)
    ):
        for source, item in zip(sources, objects, strict=True):
            if isinstance(source, str) and isinstance(item, dict):
                item["source"] = source
                source_path = Path(source)
                if source_path.is_file():
                    item["source_sha256"] = hashlib.sha256(
                        source_path.read_bytes()
                    ).hexdigest()
    if intentionally_invalid_object_closure:
        return
    closure_overrides = manifest_overrides.get("object_closure")
    if isinstance(objects, list):
        for index, item in enumerate(objects):
            if not isinstance(item, dict):
                continue
            default_source = str(initial_object.get("source", "fixture-source.c"))
            source = item.setdefault(
                "source",
                default_source if index == 0 else f"{index}_{default_source}",
            )
            item.setdefault("source_sha256", initial_object.get("source_sha256"))
            item.setdefault("object_sha256", initial_object.get("object_sha256"))
            item.setdefault(
                "defined_symbols", list(initial_object.get("defined_symbols", ()))
            )
            item.setdefault(
                "undefined_symbols", list(initial_object.get("undefined_symbols", ()))
            )
            item.setdefault("language", "c")
            item.setdefault(
                "compile_command", ["fixture-compiler", "-x", "c", "-c", source]
            )
            item.setdefault("symbol_authority", initial_object.get("symbol_authority"))
            item.setdefault("dependencies", [])
            item.setdefault("required_c_api_symbols", [])
            item.setdefault("required_capsules", [])
            item.setdefault("project_generated_c_api_symbols", [])
            if item.get("symbol_authority") == SOURCE_EXTENSION_NATIVE_SYMBOL_AUTHORITY:
                item.setdefault("symbol_command", ["fixture-nm"])
            else:
                item.pop("symbol_command", None)
        if isinstance(closure, dict):
            root_symbol = closure.get("root_symbol")
            root_owners = [
                item.get("object")
                for item in objects
                if isinstance(item, dict)
                and root_symbol in item.get("defined_symbols", ())
            ]
            if len(root_owners) == 1:
                closure["init_symbol_owner"] = root_owners[0]
    if (
        isinstance(closure_overrides, dict)
        and isinstance(objects, list)
        and len(objects) == 1
        and isinstance(objects[0], dict)
    ):
        for field in (
            "defined_symbols",
            "undefined_symbols",
            "required_c_api_symbols",
            "required_capsules",
            "project_generated_c_api_symbols",
        ):
            values = closure_overrides.get(field)
            if isinstance(values, list):
                objects[0][field] = sorted(set(values))
    if isinstance(closure, dict) and isinstance(objects, list):
        for field in (
            "required_c_api_symbols",
            "required_capsules",
            "project_generated_c_api_symbols",
        ):
            closure[field] = sorted(
                {
                    value
                    for item in objects
                    if isinstance(item, dict)
                    for value in item.get(field, [])
                    if isinstance(value, str) and value
                }
            )
    finalize_source_extension_object_closure(manifest)


def _write_external_native_package(
    tmp_path: Path,
    *,
    native_archives: NativeArchiveFixtureCatalog,
    native_symbols: NativeSymbolFixture | None = None,
    package: str = "nativepkg",
    artifact_name: str = "_native.a",
    artifact_bytes: bytes | None = None,
    write_manifest: bool = True,
    checksum_override: str | None = None,
    manifest_overrides: dict[str, Any] | None = None,
    intentionally_invalid_object_closure: bool = False,
    derive_runtime_imports: bool = False,
    shim_source: str | None = None,
) -> tuple[Path, Path, Path]:
    external_root = tmp_path / "site"
    package_dir = external_root.joinpath(*package.split("."))
    package_dir.mkdir(parents=True)
    (package_dir / "__init__.py").write_text(
        f"import {package}._native\nVALUE = 1\n",
        encoding="utf-8",
    )
    artifact_path = package_dir / artifact_name
    if artifact_bytes is None:
        if artifact_name.endswith(".molt.wasm"):
            artifact_bytes = _wasm_exporting_i64_unary_symbol(
                f"PyInit_{artifact_name.split('.', 1)[0]}"
            )
        else:
            artifact_bytes = native_archives.archive(
                native_symbols or NativeSymbolFixture(functions=("PyInit__native",))
            )
    artifact_path.write_bytes(artifact_bytes)
    manifest_path = package_dir / "extension_manifest.json"
    if write_manifest:
        manifest = _libmolt_source_manifest_fields(
            native_symbols=native_symbols,
            module=f"{package}._native",
            artifact_name=artifact_name,
            artifact_bytes=artifact_bytes,
        )
        if checksum_override is not None:
            manifest["extension_sha256"] = checksum_override
        _apply_manifest_overrides(
            manifest,
            manifest_overrides,
            intentionally_invalid_object_closure=(intentionally_invalid_object_closure),
        )
        if derive_runtime_imports:
            errors = cli_source_extensions.canonicalize_source_extension_manifest_runtime_python_imports(
                manifest, manifest_path=manifest_path
            )
            assert errors == [], errors
        manifest_path.write_text(
            json.dumps(manifest, indent=2) + "\n", encoding="utf-8"
        )
    if shim_source is not None:
        (package_dir / f"{artifact_name}.molt.py").write_text(
            shim_source,
            encoding="utf-8",
        )
    return external_root, artifact_path, manifest_path


def _write_external_native_artifact(
    external_root: Path,
    *,
    native_archives: NativeArchiveFixtureCatalog,
    native_symbols: NativeSymbolFixture | None = None,
    package: str,
    relative_module: str,
    artifact_name: str | None = None,
    artifact_bytes: bytes | None = None,
    manifest_overrides: dict[str, Any] | None = None,
    intentionally_invalid_object_closure: bool = False,
    derive_runtime_imports: bool = False,
) -> tuple[Path, Path]:
    package_dir = external_root.joinpath(*package.split("."))
    package_dir.mkdir(parents=True, exist_ok=True)
    init_path = package_dir / "__init__.py"
    if not init_path.exists():
        init_path.write_text("VALUE = 1\n", encoding="utf-8")
    module_parts = relative_module.split(".")
    artifact_dir = package_dir.joinpath(*module_parts[:-1])
    artifact_dir.mkdir(parents=True, exist_ok=True)
    for index in range(1, len(module_parts)):
        parent_init = package_dir.joinpath(*module_parts[:index], "__init__.py")
        if not parent_init.exists():
            parent_init.write_text("", encoding="utf-8")
    artifact_path = artifact_dir / (artifact_name or f"{module_parts[-1]}.a")
    if artifact_bytes is not None:
        payload = artifact_bytes
    elif artifact_path.name.endswith(".molt.wasm"):
        payload = _wasm_exporting_i64_unary_symbol(f"PyInit_{module_parts[-1]}")
    else:
        payload = native_archives.archive(
            native_symbols
            or NativeSymbolFixture(functions=(f"PyInit_{module_parts[-1]}",))
        )
    artifact_path.write_bytes(payload)
    manifest_path = artifact_path.with_name(
        artifact_path.name + ".extension_manifest.json"
    )
    manifest = _libmolt_source_manifest_fields(
        native_symbols=native_symbols,
        module=f"{package}.{relative_module}",
        artifact_name=artifact_path.name,
        artifact_bytes=payload,
    )
    _apply_manifest_overrides(
        manifest,
        manifest_overrides,
        intentionally_invalid_object_closure=intentionally_invalid_object_closure,
    )
    if derive_runtime_imports:
        errors = cli_source_extensions.canonicalize_source_extension_manifest_runtime_python_imports(
            manifest, manifest_path=manifest_path
        )
        assert errors == [], errors
    manifest_path.write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")
    return artifact_path, manifest_path


def _wasm_extension_artifact(
    module: str,
    *symbols: str,
    imports: tuple[str, ...] = (),
    memory_imports: tuple[str, ...] = (),
    undefined_data_symbols: tuple[str, ...] = (),
) -> bytes:
    init_symbol = f"PyInit_{module.rsplit('.', 1)[-1]}"
    return _wasm_exporting_i64_unary_symbols(
        tuple(dict.fromkeys((init_symbol, *symbols))),
        imports=imports,
        memory_imports=memory_imports,
        undefined_data_symbols=undefined_data_symbols,
    )


def _write_source_only_external_package(
    tmp_path: Path,
    *,
    package: str,
    init_source: str = "VALUE = 1\n",
) -> tuple[Path, Path]:
    external_root = tmp_path / "site"
    package_parts = package.split(".")
    package_dir = external_root.joinpath(*package_parts)
    package_dir.mkdir(parents=True)
    for index in range(1, len(package_parts)):
        parent_init = external_root.joinpath(*package_parts[:index], "__init__.py")
        if not parent_init.exists():
            parent_init.write_text("", encoding="utf-8")
    (package_dir / "__init__.py").write_text(init_source, encoding="utf-8")
    return external_root, package_dir


def test_external_static_package_native_artifact_plan_validates_manifest(
    native_archives: NativeArchiveFixtureCatalog,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    external_root, artifact_path, manifest_path = _write_external_native_package(
        tmp_path,
        native_archives=native_archives,
    )
    monkeypatch.setenv("MOLT_EXTERNAL_STATIC_PACKAGES", "nativepkg")

    policy, error = cli_external_native._resolve_import_admission_policy(
        external_module_roots=(external_root,),
        program_module_roots=(),
        json_output=False,
    )

    assert error is None
    assert policy is not None
    plan, plan_errors = resolve_native_artifact_plan(
        external_module_roots=(external_root,),
        admitted_packages=policy.admitted_external_packages,
        target=None,
    )
    assert plan_errors == []
    assert plan is not None
    assert policy.admitted_external_packages == frozenset({"nativepkg"})
    assert len(plan.artifacts) == 1
    artifact = plan.artifacts[0]
    assert artifact.package == "nativepkg"
    assert artifact.module == "nativepkg._native"
    assert artifact.package_dir == (external_root / "nativepkg").resolve()
    assert artifact.path == artifact_path.resolve()
    assert artifact.manifest_path == manifest_path.resolve()
    assert artifact.capabilities == ("module.extension.exec",)
    assert artifact.init_symbol == "PyInit__native"
    assert artifact.runtime_linkage == "static_link"
    assert artifact.artifact_kind == "static_archive"
    assert artifact.support_file_sha256 == (
        (
            "nativepkg/__init__.py",
            hashlib.sha256(
                (external_root / "nativepkg" / "__init__.py").read_bytes()
            ).hexdigest(),
        ),
    )
    assert (
        artifact.extension_sha256
        == hashlib.sha256(artifact_path.read_bytes()).hexdigest()
    )
    assert (
        plan.digest_payload()["artifacts"][0]["manifest_sha256"]
        == hashlib.sha256(manifest_path.read_bytes()).hexdigest()
    )


@pytest.mark.parametrize(
    "major_delta", [-1, 0, 1, None], ids=["old", "matching", "future", "oversized"]
)
def test_external_native_static_resolver_enforces_compiled_c_api_generation(
    native_archives: NativeArchiveFixtureCatalog,
    tmp_path: Path,
    major_delta: int | None,
) -> None:
    external_root, artifact_path, manifest_path = _write_external_native_package(
        tmp_path, native_archives=native_archives
    )
    artifact_bytes = artifact_path.read_bytes()
    current_abi = _default_molt_c_api_version(compiler_source_root())

    # Establish that this exact native fixture passes binary/source custody.
    baseline, errors = resolve_native_artifact_plan(
        external_module_roots=(external_root,),
        admitted_packages={"nativepkg"},
        target=None,
    )
    assert errors == []
    assert baseline is not None
    assert len(baseline.artifacts) == 1
    assert baseline.artifacts[0].artifact_kind == "static_archive"

    declared_abi = (
        "9" * 5000 if major_delta is None else str(int(current_abi) + major_delta)
    )
    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    manifest["molt_c_api_version"] = declared_abi
    manifest["abi_tag"] = f"molt_abi{declared_abi}"
    finalize_source_extension_object_closure(manifest)
    manifest_path.write_text(json.dumps(manifest), encoding="utf-8")
    manifest_bytes = manifest_path.read_bytes()

    original_digit_limit = sys.get_int_max_str_digits()
    try:
        if major_delta is None:
            sys.set_int_max_str_digits(4300)
        plan, errors = resolve_native_artifact_plan(
            external_module_roots=(external_root,),
            admitted_packages={"nativepkg"},
            target=None,
        )
    finally:
        if major_delta is None:
            sys.set_int_max_str_digits(original_digit_limit)
    if major_delta is None or major_delta:
        assert plan is None
        expected_error = (
            "extension C-API layout major cannot be represented; "
            "rebuild the extension against this runtime"
            if major_delta is None
            else (
                "extension C-API layout major mismatch: "
                f"artifact declares {declared_abi}, runtime requires {current_abi}; "
                "rebuild the extension against this runtime"
            )
        )
        assert errors == [f"nativepkg: {expected_error}"]
    else:
        assert errors == []
        assert plan is not None
        assert [artifact.path for artifact in plan.artifacts] == [
            artifact_path.resolve()
        ]
        assert (
            plan.artifacts[0].extension_sha256
            == hashlib.sha256(artifact_bytes).hexdigest()
        )
    assert artifact_path.read_bytes() == artifact_bytes
    assert manifest_path.read_bytes() == manifest_bytes


def test_native_archive_fixture_preserves_digest_and_cache_custody(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    native_archives: NativeArchiveFixtureCatalog,
) -> None:
    artifact_path = tmp_path / "fixture.a"
    symbols = NativeSymbolFixture(functions=("PyInit__native",), data=("state",))
    first_bytes = native_archives.archive(symbols, revision=b"first")
    artifact_path.write_bytes(first_bytes)

    def forbid_reader_execution(*args: object, **kwargs: object) -> Never:
        pytest.fail("synthetic symbol reader executable is identity-only")

    # A tripwire must catch this launch from any module, subprocess.run among
    # them, so it stays process-wide. Only this thread meets the fake.
    monkeypatch.setattr(
        subprocess,
        "Popen",
        current_thread_only(forbid_reader_execution, subprocess.Popen),
    )
    first = native_symbol_inspection._native_archive_global_symbol_facts(artifact_path)
    assert first.artifact_digest == hashlib.sha256(first_bytes).hexdigest()
    assert first.defined == frozenset({"PyInit__native", "state"})
    assert first.defined_functions == frozenset({"PyInit__native"})
    assert first.members is not None
    assert len(first.members) == 1
    assert first.members[0].identity.ordinal == 0
    assert first.members[0].identity.member.name == "object.o"
    assert first.members[0].symbols.defined == first.defined
    assert (
        native_symbol_inspection._native_archive_global_symbol_facts(artifact_path)
        == first
    )

    def forbid_uncached_read(*args: object, **kwargs: object) -> Never:
        pytest.fail("persistent facts should serve unchanged archive bytes")

    monkeypatch.setattr(
        native_symbol_inspection,
        "_read_native_global_symbol_facts",
        forbid_uncached_read,
    )
    native_symbol_inspection._NATIVE_ARCHIVE_SYMBOL_SETS_CACHE.clear()
    assert (
        native_symbol_inspection._native_archive_global_symbol_facts(artifact_path)
        == first
    )
    monkeypatch.setattr(
        native_symbol_inspection,
        "_read_native_global_symbol_facts",
        native_archives.read_symbols,
    )
    second_bytes = native_archives.archive(symbols, revision=b"second")
    artifact_path.write_bytes(second_bytes)
    second = native_symbol_inspection._native_archive_global_symbol_facts(artifact_path)
    assert second.artifact_digest == hashlib.sha256(second_bytes).hexdigest()
    assert second.artifact_digest != first.artifact_digest


def test_native_archive_fixture_reads_owned_descriptor_without_reopening(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    import builtins
    from molt.toolchain_identity import open_stable_regular_file

    catalog = NativeArchiveFixtureCatalog()
    path = tmp_path / "owned.a"
    payload = catalog.archive(
        NativeSymbolFixture(functions=("entry",), data=("state",))
    )
    path.write_bytes(payload)
    with open_stable_regular_file(path, label="fixture reader input") as opened:
        members = native_symbol_inspection._symbol_artifact_members(
            path, opened=opened, require_archive=True
        )
        assert members is not None and len(members) == 1
        assert members[0].member.name == "object.o"
        assert members[0].member.content_offset == 68
        opened.stream.seek(7)
        with monkeypatch.context() as no_reopen:
            no_reopen.setattr(
                Path,
                "read_bytes",
                lambda self: pytest.fail("reader must use its admitted descriptor"),
            )
            no_reopen.setattr(
                Path,
                "open",
                lambda *args, **kwargs: pytest.fail(
                    "reader must not reopen a pathname"
                ),
            )
            no_reopen.setattr(
                builtins,
                "open",
                lambda *args, **kwargs: pytest.fail(
                    "reader must not reopen a pathname"
                ),
            )
            facts = catalog.read_symbols(path, archive_members=members, _opened=opened)
        assert facts.defined == frozenset({"entry", "state"})
        assert facts.defined_functions == frozenset({"entry"})
        assert facts.members is not None
        assert facts.members[0].identity == members[0]
        assert not opened.stream.closed
        assert opened.stream.tell() == 7


@pytest.mark.parametrize(
    "violation", ["absent", "wrong-path", "member-digest", "closed"]
)
def test_native_archive_fixture_rejects_unowned_or_mismatched_reader_input(
    tmp_path: Path, violation: str
) -> None:
    from molt.toolchain_identity import open_stable_regular_file

    catalog = NativeArchiveFixtureCatalog()
    path = tmp_path / "owned.a"
    payload = catalog.archive(NativeSymbolFixture(functions=("entry",)))
    path.write_bytes(payload)
    other = tmp_path / "same-bytes-other.a"
    other.write_bytes(payload)
    with open_stable_regular_file(path, label="fixture reader input") as opened:
        members = native_symbol_inspection._symbol_artifact_members(
            path, opened=opened, require_archive=True
        )
        assert members is not None
        if violation != "closed":
            supplied = None if violation == "absent" else opened
            selected_path = other if violation == "wrong-path" else path
            if violation == "member-digest":
                members = (replace(members[0], sha256="0" * 64),)
            with pytest.raises(native_symbol_inspection.NativeSymbolInspectionError):
                catalog.read_symbols(
                    selected_path, archive_members=members, _opened=supplied
                )
    if violation == "closed":
        with pytest.raises(
            native_symbol_inspection.NativeSymbolInspectionError,
            match="live owned descriptor",
        ):
            catalog.read_symbols(path, archive_members=members, _opened=opened)


def test_native_archive_fixture_rejects_manifest_symbol_lie(
    tmp_path: Path,
    native_archives: NativeArchiveFixtureCatalog,
) -> None:
    _root, artifact_path, manifest_path = _write_external_native_package(
        tmp_path,
        native_archives=native_archives,
        manifest_overrides={
            "object_closure": {"defined_symbols": ["PyInit__native", "invented"]}
        },
    )
    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    errors = cli_source_extensions.validate_source_extension_artifact_object_closure(
        artifact_path=artifact_path,
        manifest=manifest,
    )
    assert any("defined-symbol closure differs" in error for error in errors), errors
    assert any("invented" in error for error in errors), errors


def test_native_archive_fixture_rejects_unregistered_bytes(
    tmp_path: Path,
    native_archives: NativeArchiveFixtureCatalog,
) -> None:
    artifact_path = tmp_path / "unknown.a"
    artifact_path.write_bytes(static_archive_bytes(b"unregistered"))
    with pytest.raises(
        native_symbol_inspection.NativeSymbolInspectionError,
        match="unregistered synthetic native artifact bytes",
    ):
        native_symbol_inspection._native_archive_global_symbol_facts(artifact_path)


@pytest.mark.parametrize(
    "target_triple",
    [
        "x86_64-pc-windows-msvc",
        "aarch64-pc-windows-msvc",
        "x86_64-apple-darwin",
        "aarch64-apple-darwin",
        "x86_64-unknown-linux-gnu",
        "aarch64-unknown-linux-gnu",
    ],
)
def test_native_archive_fixture_data_sections_match_target_contract(
    tmp_path: Path,
    target_triple: str,
) -> None:
    catalog = NativeArchiveFixtureCatalog()
    artifact_path = tmp_path / "fixture.a"
    artifact_path.write_bytes(
        catalog.archive(
            NativeSymbolFixture(functions=("PyInit__native",), data=("state",)),
            target_triple=target_triple,
        )
    )
    resolve_backend_artifact_contract(
        target=admit_target(target_triple), emit_mode="bin"
    ).validate(artifact_path)


@pytest.mark.parametrize("masquerade", ["init", "direct"])
def test_native_archive_data_symbol_cannot_satisfy_callable_custody(
    tmp_path: Path,
    native_archives: NativeArchiveFixtureCatalog,
    masquerade: str,
) -> None:
    artifact_path = tmp_path / "nativepkg" / "_native.molt.a"
    artifact_path.parent.mkdir(parents=True)
    symbols = NativeSymbolFixture(
        functions=("PyInit__native",) if masquerade == "direct" else (),
        data=("invoke",) if masquerade == "direct" else ("PyInit__native",),
    )
    artifact_bytes = native_archives.archive(symbols)
    artifact_path.write_bytes(artifact_bytes)
    manifest = _libmolt_source_manifest_fields(
        native_symbols=symbols,
        module="nativepkg._native",
        artifact_name=artifact_path.name,
        artifact_bytes=artifact_bytes,
    )
    errors = cli_source_extensions.validate_source_extension_artifact_object_closure(
        artifact_path=artifact_path,
        manifest=manifest,
        required_function_exports=({"invoke"} if masquerade == "direct" else ()),
    )

    expected = (
        "direct_symbol callable export(s)"
        if masquerade == "direct"
        else "root_symbol 'PyInit__native' is not a defined function"
    )
    assert any(expected in error for error in errors)


def test_wasm_data_symbol_cannot_satisfy_init_function_custody(
    tmp_path: Path,
) -> None:
    artifact_path = tmp_path / "nativepkg" / "_native.molt.wasm"
    artifact_path.parent.mkdir(parents=True)
    artifact_bytes = _wasm_extension_artifact("nativepkg._native")
    artifact_path.write_bytes(artifact_bytes)
    manifest = _libmolt_source_manifest_fields(
        module="nativepkg._native",
        artifact_name=artifact_path.name,
        artifact_bytes=artifact_bytes,
        target_triple="wasm32-wasip1",
        artifact_kind="wasm_relocatable_object",
    )
    inspection = cli_source_extensions._SourceExtensionArtifactSymbolInspection(
        defined_symbols=frozenset({"PyInit__native"}),
        undefined_symbols=frozenset(),
        defined_function_symbols=frozenset(),
        symbol_authority=SOURCE_EXTENSION_WASM_SYMBOL_AUTHORITY,
        wasm_imports=(),
        wasm_function_import_signatures=(),
        wasm_function_exports=(),
        artifact_bytes=artifact_bytes,
        artifact_digest=hashlib.sha256(artifact_bytes).hexdigest(),
    )

    errors = cli_source_extensions.validate_source_extension_artifact_object_closure(
        artifact_path=artifact_path,
        manifest=manifest,
        inspection=inspection,
    )

    assert any(
        "root_symbol 'PyInit__native' is not a defined function" in error
        for error in errors
    )


def test_wasm_closure_binds_symbol_inspection_to_manifest_bytes(tmp_path: Path) -> None:
    artifact_path = tmp_path / "_native.molt.wasm"
    artifact_bytes = _wasm_extension_artifact("nativepkg._native")
    artifact_path.write_bytes(artifact_bytes)
    inspection = cli_source_extensions._inspect_source_extension_artifact_symbols(
        artifact_path, target_triple="wasm32-wasip1", aggregate_linker_closure=True
    )
    assert inspection is not None
    # An empty custom section changes content identity without changing symbols.
    replacement = artifact_bytes + b"\x00\x01\x00"
    artifact_path.write_bytes(replacement)
    manifest = _libmolt_source_manifest_fields(
        module="nativepkg._native",
        artifact_name=artifact_path.name,
        artifact_bytes=replacement,
        target_triple="wasm32-wasip1",
        artifact_kind="wasm_relocatable_object",
    )
    errors = cli_source_extensions.validate_source_extension_artifact_object_closure(
        artifact_path=artifact_path, manifest=manifest, inspection=inspection
    )
    assert any(
        "inspected bytes differ from extension_sha256" in error for error in errors
    )


def test_external_native_plan_rejects_manifest_mutation_after_snapshot(
    native_archives: NativeArchiveFixtureCatalog,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    external_root, _artifact_path, manifest_path = _write_external_native_package(
        tmp_path,
        native_archives=native_archives,
    )
    original_loader = cli_external_native._load_external_artifact_manifest

    def mutate_after_snapshot(
        *, artifact_path: Path, package_dir: Path
    ) -> tuple[cli_external_native._ExternalArtifactManifestSnapshot, list[str]]:
        snapshot, errors = original_loader(
            artifact_path=artifact_path, package_dir=package_dir
        )
        assert snapshot is not None
        manifest_path.write_bytes(manifest_path.read_bytes() + b"\n")
        return snapshot, errors

    monkeypatch.setattr(
        cli_external_native,
        "_load_external_artifact_manifest",
        mutate_after_snapshot,
    )

    plan, errors = resolve_native_artifact_plan(
        external_module_roots=(external_root,),
        admitted_packages={"nativepkg"},
        target=admit_target("native"),
    )

    assert plan is None
    assert any("manifest changed while its artifact plan" in error for error in errors)


def test_external_static_package_wasm_artifact_plan_is_manifest_led(
    native_archives: NativeArchiveFixtureCatalog,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    external_root, artifact_path, _manifest_path = _write_external_native_package(
        tmp_path,
        native_archives=native_archives,
        artifact_name="_native.molt.wasm",
        manifest_overrides={
            "target_triple": "wasm32-wasip1",
            "platform_tag": "wasm32_wasip1",
            "runtime_linkage": "static_link",
            "artifact_kind": "wasm_relocatable_object",
        },
    )
    (external_root / "nativepkg" / "stray.o").write_bytes(b"not-a-manifest-artifact")
    monkeypatch.setenv("MOLT_EXTERNAL_STATIC_PACKAGES", "nativepkg")

    policy, error = cli_external_native._resolve_import_admission_policy(
        external_module_roots=(external_root,),
        program_module_roots=(),
        json_output=False,
        target=admit_target("wasm"),
    )

    assert error is None
    assert policy is not None
    plan, plan_errors = resolve_native_artifact_plan(
        external_module_roots=(external_root,),
        admitted_packages=policy.admitted_external_packages,
        target=admit_target("wasm"),
    )
    assert plan_errors == []
    assert plan is not None
    assert len(plan.artifacts) == 1
    artifact = plan.artifacts[0]
    assert artifact.path == artifact_path.resolve()
    assert artifact.target_triple == "wasm32-wasip1"
    assert artifact.runtime_linkage == "static_link"
    assert artifact.artifact_kind == "wasm_relocatable_object"


def test_external_static_package_wasm_support_archives_require_typed_link_custody(
    native_archives: NativeArchiveFixtureCatalog,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    external_root, _artifact_path, manifest_path = _write_external_native_package(
        tmp_path,
        native_archives=native_archives,
        artifact_name="_native.molt.wasm",
        manifest_overrides={
            "target_triple": "wasm32-wasip1",
            "platform_tag": "wasm32_wasip1",
            "runtime_linkage": "static_link",
            "artifact_kind": "wasm_relocatable_object",
        },
    )
    support_archive = external_root / "nativepkg" / "_loops.a"
    support_archive.write_bytes(b"!<arch>\nloops")
    support_sha = hashlib.sha256(support_archive.read_bytes()).hexdigest()
    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    manifest["support_files"] = [
        {
            "path": "nativepkg/_loops.a",
            "sha256": support_sha,
        }
    ]
    manifest_path.write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")
    monkeypatch.setenv("MOLT_EXTERNAL_STATIC_PACKAGES", "nativepkg")

    policy, error = cli_external_native._resolve_import_admission_policy(
        external_module_roots=(external_root,),
        program_module_roots=(),
        json_output=False,
        target=admit_target("wasm"),
    )

    assert error is None
    assert policy is not None
    plan, plan_errors = resolve_native_artifact_plan(
        external_module_roots=(external_root,),
        admitted_packages=policy.admitted_external_packages,
        target=admit_target("wasm"),
    )
    assert plan_errors == []
    assert plan is not None
    artifact = plan.artifacts[0]
    assert ("nativepkg/_loops.a", support_sha) in artifact.support_file_sha256
    staged = cli_external_native._stage_external_package_native_artifacts_for_build(
        plan,
        artifacts_root=tmp_path / "artifacts",
    )
    assert len(staged) == 1
    staged_archive = staged[0].runtime_root / "nativepkg" / "_loops.a"
    assert staged_archive in staged[0].staged_support_paths
    assert staged_archive.read_bytes() == support_archive.read_bytes()
    requirements = cli_external_native._external_native_link_requirements(
        staged,
        target_triple="wasm32-wasip1",
    )
    assert staged_archive not in {Path(item.path) for item in requirements.inputs}


def test_external_static_package_manifest_support_python_source_is_staged_not_linked(
    native_archives: NativeArchiveFixtureCatalog,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    external_root, _artifact_path, manifest_path = _write_external_native_package(
        tmp_path,
        native_archives=native_archives,
        artifact_name="_native.molt.wasm",
        manifest_overrides={
            "target_triple": "wasm32-wasip1",
            "platform_tag": "wasm32_wasip1",
            "runtime_linkage": "static_link",
            "artifact_kind": "wasm_relocatable_object",
        },
    )
    wrapper = external_root / "nativepkg" / "_morphology.py"
    wrapper.write_text(
        "from . import _native\n"
        "def distance_transform_edt(mask):\n"
        "    return _native.euclidean_feature_transform(mask)\n",
        encoding="utf-8",
    )
    wrapper_sha = hashlib.sha256(wrapper.read_bytes()).hexdigest()
    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    manifest["support_files"] = [
        {
            "path": "nativepkg/_morphology.py",
            "sha256": wrapper_sha,
        }
    ]
    manifest_path.write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")
    monkeypatch.setenv("MOLT_EXTERNAL_STATIC_PACKAGES", "nativepkg")

    policy, error = cli_external_native._resolve_import_admission_policy(
        external_module_roots=(external_root,),
        program_module_roots=(),
        json_output=False,
        target=admit_target("wasm"),
    )

    assert error is None
    assert policy is not None
    plan, plan_errors = resolve_native_artifact_plan(
        external_module_roots=(external_root,),
        admitted_packages=policy.admitted_external_packages,
        target=admit_target("wasm"),
    )
    assert plan_errors == []
    assert plan is not None
    artifact = plan.artifacts[0]
    assert ("nativepkg/_morphology.py", wrapper_sha) in artifact.support_file_sha256
    staged = cli_external_native._stage_external_package_native_artifacts_for_build(
        plan,
        artifacts_root=tmp_path / "artifacts",
    )
    assert len(staged) == 1
    staged_wrapper = staged[0].runtime_root / "nativepkg" / "_morphology.py"
    assert staged_wrapper in staged[0].staged_support_paths
    assert staged_wrapper.read_text(encoding="utf-8") == wrapper.read_text(
        encoding="utf-8"
    )
    requirements = cli_external_native._external_native_link_requirements(
        staged,
        target_triple="wasm32-wasip1",
    )
    assert staged_wrapper not in {Path(item.path) for item in requirements.inputs}


def test_external_package_artifact_specific_manifests_allow_same_directory_modules(
    tmp_path: Path,
) -> None:
    external_root = tmp_path / "site"
    package_dir = external_root / "nativepkg"
    ndimage_dir = package_dir / "ndimage"
    ndimage_dir.mkdir(parents=True)
    (package_dir / "__init__.py").write_text("VALUE = 1\n", encoding="utf-8")
    (ndimage_dir / "__init__.py").write_text("", encoding="utf-8")
    modules = ("_nd_image", "_ni_label")
    for module in modules:
        artifact_path = ndimage_dir / f"{module}.molt.wasm"
        payload = _wasm_exporting_i64_unary_symbol(f"PyInit_{module}")
        artifact_path.write_bytes(payload)
        manifest = _libmolt_source_manifest_fields(
            module=f"nativepkg.ndimage.{module}",
            artifact_name=artifact_path.name,
            artifact_bytes=payload,
            target_triple="wasm32-wasip1",
        )
        artifact_path.with_name(
            artifact_path.name + ".extension_manifest.json"
        ).write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")

    plan, errors = resolve_native_artifact_plan(
        external_module_roots=(external_root,),
        admitted_packages={"nativepkg"},
        target=admit_target("wasm"),
        required_modules={
            "nativepkg.ndimage._nd_image",
            "nativepkg.ndimage._ni_label",
        },
    )

    assert errors == []
    assert plan is not None
    assert [artifact.module for artifact in plan.artifacts] == [
        "nativepkg.ndimage._nd_image",
        "nativepkg.ndimage._ni_label",
    ]
    assert {artifact.manifest_path.name for artifact in plan.artifacts} == {
        "_nd_image.molt.wasm.extension_manifest.json",
        "_ni_label.molt.wasm.extension_manifest.json",
    }


def test_external_native_artifact_plan_selects_python_exported_imports(
    native_archives: NativeArchiveFixtureCatalog,
    tmp_path: Path,
) -> None:
    external_root = tmp_path / "site"
    package_dir = external_root / "nativepkg"
    ndimage_dir = package_dir / "ndimage"
    ndimage_dir.mkdir(parents=True)
    (package_dir / "__init__.py").write_text("VALUE = 1\n", encoding="utf-8")
    (ndimage_dir / "__init__.py").write_text("", encoding="utf-8")
    _write_external_native_artifact(
        external_root,
        native_archives=native_archives,
        package="nativepkg",
        relative_module="ndimage._nd_image",
        artifact_name="_nd_image.molt.wasm",
        manifest_overrides={
            "target_triple": "wasm32-wasip1",
            "platform_tag": "wasm32_wasip1",
            "runtime_linkage": "static_link",
            "artifact_kind": "wasm_relocatable_object",
            "python_exports": ["nativepkg.ndimage.distance_transform_edt"],
        },
    )

    plan, errors = resolve_native_artifact_plan(
        external_module_roots=(external_root,),
        admitted_packages={"nativepkg"},
        target=admit_target("wasm"),
        required_modules={"nativepkg.ndimage.distance_transform_edt"},
    )

    assert errors == []
    assert plan is not None
    assert [artifact.module for artifact in plan.artifacts] == [
        "nativepkg.ndimage._nd_image",
    ]
    assert plan.artifacts[0].python_exports == (
        "nativepkg.ndimage.distance_transform_edt",
    )
    assert plan.native_python_export_names() == frozenset(
        {"nativepkg.ndimage.distance_transform_edt"}
    )
    assert plan.native_module_names() == frozenset(
        {
            "nativepkg",
            "nativepkg.ndimage",
            "nativepkg.ndimage._nd_image",
        }
    )


@pytest.mark.usefixtures("host_syntax_facts")
def test_external_native_artifact_plan_selects_callable_exported_imports(
    native_archives: NativeArchiveFixtureCatalog,
    tmp_path: Path,
) -> None:
    external_root = tmp_path / "site"
    native_symbol = "molt_nativepkg_ndimage_distance_transform_edt"
    _write_external_native_artifact(
        external_root,
        native_archives=native_archives,
        package="nativepkg",
        relative_module="ndimage._nd_image",
        artifact_name="_nd_image.molt.wasm",
        artifact_bytes=_wasm_extension_artifact(
            "nativepkg.ndimage._nd_image", native_symbol
        ),
        manifest_overrides={
            "target_triple": "wasm32-wasip1",
            "platform_tag": "wasm32_wasip1",
            "runtime_linkage": "static_link",
            "artifact_kind": "wasm_relocatable_object",
            "callable_exports": [
                {
                    "module": "nativepkg.ndimage",
                    "name": "distance_transform_edt",
                    "binding": "direct_symbol",
                    "abi": "molt.forward_f32_v1",
                    "symbol": native_symbol,
                    "effects": ["read", "write"],
                    "deterministic": True,
                }
            ],
        },
    )

    plan, errors = resolve_native_artifact_plan(
        external_module_roots=(external_root,),
        admitted_packages={"nativepkg"},
        target=admit_target("wasm"),
        required_modules={"nativepkg.ndimage.distance_transform_edt"},
    )

    assert errors == []
    assert plan is not None
    assert [artifact.module for artifact in plan.artifacts] == [
        "nativepkg.ndimage._nd_image",
    ]
    assert plan.native_callable_export_names() == frozenset(
        {"nativepkg.ndimage.distance_transform_edt"}
    )
    assert plan.native_callable_exports_by_qualified_name() == {
        "nativepkg.ndimage.distance_transform_edt": {
            "module": "nativepkg.ndimage",
            "name": "distance_transform_edt",
            "binding": "direct_symbol",
            "abi": "molt.forward_f32_v1",
            "symbol": native_symbol,
            "effects": ["read", "write"],
            "deterministic": True,
        }
    }


@pytest.mark.usefixtures("host_syntax_facts")
def test_external_native_artifact_plan_selects_module_attr_callable_exports(
    native_archives: NativeArchiveFixtureCatalog,
    tmp_path: Path,
) -> None:
    external_root = tmp_path / "site"
    source_path = external_root / "nativepkg" / "ndimage" / "src" / "nd_image.c"
    source_path.parent.mkdir(parents=True)
    source_path.write_text(
        "\n".join(
            [
                "#include <Python.h>",
                "static PyObject *native_gaussian_filter(PyObject *self, PyObject *args) {",
                "    return PyLong_FromLong(1);",
                "}",
                "static PyMethodDef ndimage_methods[] = {",
                '    {"gaussian_filter", native_gaussian_filter, METH_VARARGS, ""},',
                "    {NULL, NULL, 0, NULL},",
                "};",
                "",
            ]
        ),
        encoding="utf-8",
    )
    _write_external_native_artifact(
        external_root,
        native_archives=native_archives,
        package="nativepkg",
        relative_module="ndimage._nd_image",
        artifact_name="_nd_image.molt.wasm",
        manifest_overrides={
            "target_triple": "wasm32-wasip1",
            "platform_tag": "wasm32_wasip1",
            "runtime_linkage": "static_link",
            "artifact_kind": "wasm_relocatable_object",
            "sources": [str(source_path)],
            "callable_exports": [
                {
                    "module": "nativepkg.ndimage",
                    "name": "gaussian_filter",
                    "binding": "module_attr",
                    "abi": "molt.object_callargs_v1",
                    "effects": [],
                    "deterministic": True,
                }
            ],
        },
    )

    plan, errors = resolve_native_artifact_plan(
        external_module_roots=(external_root,),
        admitted_packages={"nativepkg"},
        target=admit_target("wasm"),
        required_modules={"nativepkg.ndimage.gaussian_filter"},
    )

    assert errors == []
    assert plan is not None
    assert [artifact.module for artifact in plan.artifacts] == [
        "nativepkg.ndimage._nd_image",
    ]
    assert plan.native_callable_exports_by_qualified_name() == {
        "nativepkg.ndimage.gaussian_filter": {
            "module": "nativepkg.ndimage",
            "name": "gaussian_filter",
            "binding": "module_attr",
            "abi": "molt.object_callargs_v1",
            "effects": [],
            "deterministic": True,
        }
    }
    specs = plan.native_module_init_specs()
    assert [(spec.module, spec.init_symbol) for spec in specs] == [
        ("nativepkg", ""),
        ("nativepkg.ndimage", ""),
        ("nativepkg.ndimage._nd_image", "PyInit__nd_image"),
    ]
    ndimage_spec = next(spec for spec in specs if spec.module == "nativepkg.ndimage")
    assert [
        (publish.provider_module, publish.attr)
        for publish in ndimage_spec.module_attr_exports
    ] == [("nativepkg.ndimage._nd_image", "gaussian_filter")]


def test_external_native_artifact_plan_rejects_fake_module_attr_export(
    native_archives: NativeArchiveFixtureCatalog,
    tmp_path: Path,
) -> None:
    external_root = tmp_path / "site"
    source_path = external_root / "nativepkg" / "ndimage" / "src" / "nd_image.c"
    source_path.parent.mkdir(parents=True)
    source_path.write_text(
        "\n".join(
            [
                "#include <Python.h>",
                "static PyObject *native_min_or_max_filter(PyObject *self, PyObject *args) {",
                "    return PyLong_FromLong(1);",
                "}",
                "static PyMethodDef ndimage_methods[] = {",
                '    {"min_or_max_filter", native_min_or_max_filter, METH_VARARGS, ""},',
                "    {NULL, NULL, 0, NULL},",
                "};",
                "",
            ]
        ),
        encoding="utf-8",
    )
    _write_external_native_artifact(
        external_root,
        native_archives=native_archives,
        package="nativepkg",
        relative_module="ndimage._nd_image",
        artifact_name="_nd_image.molt.wasm",
        manifest_overrides={
            "target_triple": "wasm32-wasip1",
            "platform_tag": "wasm32_wasip1",
            "runtime_linkage": "static_link",
            "artifact_kind": "wasm_relocatable_object",
            "sources": [str(source_path)],
            "callable_exports": [
                {
                    "module": "nativepkg.ndimage",
                    "name": "gaussian_filter",
                    "binding": "module_attr",
                    "abi": "molt.object_callargs_v1",
                }
            ],
        },
    )

    plan, errors = resolve_native_artifact_plan(
        external_module_roots=(external_root,),
        admitted_packages={"nativepkg"},
        target=admit_target("wasm"),
        required_modules={"nativepkg.ndimage.gaussian_filter"},
    )

    assert plan is None
    assert errors, errors
    assert any(
        "not declared by a PyMethodDef entry" in error
        and "nativepkg.ndimage.gaussian_filter" in error
        for error in errors
    )


@pytest.mark.usefixtures("host_syntax_facts")
def test_external_native_artifact_plan_rejects_duplicate_module_roots(
    native_archives: NativeArchiveFixtureCatalog,
    tmp_path: Path,
) -> None:
    staged_root = tmp_path / "staged"
    source_root = tmp_path / "source"
    support_path = staged_root / "nativepkg" / "ndimage" / "_filters.py"
    support_path.parent.mkdir(parents=True)
    support_path.write_text(
        "def gaussian_filter(value):\n    return value\n",
        encoding="utf-8",
    )
    support_sha = hashlib.sha256(support_path.read_bytes()).hexdigest()
    _staged_artifact, _staged_manifest = _write_external_native_artifact(
        staged_root,
        native_archives=native_archives,
        package="nativepkg",
        relative_module="ndimage._nd_image",
        artifact_name="_nd_image.molt.wasm",
        manifest_overrides={
            "target_triple": "wasm32-wasip1",
            "platform_tag": "wasm32_wasip1",
            "runtime_linkage": "static_link",
            "artifact_kind": "wasm_relocatable_object",
            "support_files": [
                {
                    "path": "nativepkg/ndimage/_filters.py",
                    "sha256": support_sha,
                }
            ],
            "callable_exports": [
                {
                    "module": "nativepkg.ndimage",
                    "name": "gaussian_filter",
                    "binding": "module_attr",
                    "provider_module": "nativepkg.ndimage._filters",
                    "abi": "molt.object_callargs_v1",
                }
            ],
        },
    )
    stale_source = source_root / "nativepkg" / "ndimage" / "src" / "nd_image.c"
    stale_source.parent.mkdir(parents=True)
    stale_source.write_text(
        "\n".join(
            [
                "#include <Python.h>",
                "static PyMethodDef ndimage_methods[] = {",
                '    {"min_or_max_filter", NULL, METH_VARARGS, ""},',
                "    {NULL, NULL, 0, NULL},",
                "};",
            ]
        ),
        encoding="utf-8",
    )
    source_support_path = source_root / "nativepkg" / "ndimage" / "_filters.py"
    source_support_path.write_bytes(support_path.read_bytes())
    _write_external_native_artifact(
        source_root,
        native_archives=native_archives,
        package="nativepkg",
        relative_module="ndimage._nd_image",
        artifact_name="_nd_image.molt.wasm",
        manifest_overrides={
            "target_triple": "wasm32-wasip1",
            "platform_tag": "wasm32_wasip1",
            "runtime_linkage": "static_link",
            "artifact_kind": "wasm_relocatable_object",
            "sources": [str(stale_source)],
            "support_files": [
                {
                    "path": "nativepkg/ndimage/_filters.py",
                    "sha256": support_sha,
                }
            ],
            "callable_exports": [
                {
                    "module": "nativepkg.ndimage",
                    "name": "gaussian_filter",
                    "binding": "module_attr",
                    "provider_module": "nativepkg.ndimage._filters",
                    "abi": "molt.object_callargs_v1",
                }
            ],
        },
    )

    plan, errors = resolve_native_artifact_plan(
        external_module_roots=(staged_root, source_root),
        admitted_packages={"nativepkg"},
        target=admit_target("wasm"),
    )

    assert plan is None
    assert len(errors) == 1
    assert "conflicting native artifact providers" in errors[0]
    assert "Module-root order is not provider authority" in errors[0]


def test_scoped_native_callable_exports_include_provider_module() -> None:
    exports = {
        "nativepkg.ndimage.gaussian_filter": {
            "module": "nativepkg.ndimage",
            "name": "gaussian_filter",
            "binding": "module_attr",
            "provider_module": "nativepkg.ndimage._filters",
            "abi": "molt.object_call_v1",
        }
    }

    scoped = cli_module_cache._scoped_native_callable_exports(
        "nativepkg.ndimage._filters",
        module_dep_closures={
            "nativepkg.ndimage._filters": frozenset({"nativepkg.ndimage._filters"})
        },
        native_callable_exports=exports,
    )

    assert scoped == exports


@pytest.mark.usefixtures("host_syntax_facts")
def test_native_support_provider_prunes_unreachable_functions() -> None:
    source = """
from collections.abc import Iterable
from nativepkg import docs
from scipy._lib._array_api import array_namespace
import math

@docs.docfiller
def gaussian_filter(value):
    if isinstance(value, Iterable):
        return _shared(value)
    return _shared(value)

def _shared(value):
    return value

def vectorized_filter(value):
    return array_namespace(math.sqrt(value))
"""
    provider = "nativepkg.ndimage._filters"
    gen = SimpleTIRGenerator(
        module_name=provider,
        known_modules={
            provider,
            "collections",
            "collections.abc",
            "scipy._lib._array_api",
        },
        direct_call_modules={provider},
        native_callable_exports={
            "nativepkg.ndimage.gaussian_filter": {
                "module": "nativepkg.ndimage",
                "name": "gaussian_filter",
                "binding": "module_attr",
                "provider_module": provider,
                "abi": "molt.object_call_v1",
            }
        },
        module_source_role="user",
    )

    gen.visit(gen.prepare_source(source))
    ir = gen.to_json()
    function_names = {func["name"] for func in ir["functions"]}
    string_constants = {
        op.get("s_value")
        for func in ir["functions"]
        for op in func.get("ops", [])
        if op.get("kind") == "const_str"
    }

    assert "py.nativepkg.ndimage._filters.gaussian_filter" in function_names
    assert "py.nativepkg.ndimage._filters._shared" in function_names
    assert "py.nativepkg.ndimage._filters.vectorized_filter" not in function_names
    assert "collections.abc" in string_constants
    assert "math" not in string_constants
    assert "nativepkg" not in string_constants
    assert "scipy._lib._array_api" not in string_constants


def test_external_native_artifact_plan_rejects_missing_wasm_callable_symbol(
    native_archives: NativeArchiveFixtureCatalog,
    tmp_path: Path,
) -> None:
    external_root = tmp_path / "site"
    _write_external_native_artifact(
        external_root,
        native_archives=native_archives,
        package="nativepkg",
        relative_module="ndimage._nd_image",
        artifact_name="_nd_image.molt.wasm",
        artifact_bytes=_wasm_extension_artifact(
            "nativepkg.ndimage._nd_image", "molt_nativepkg_other"
        ),
        manifest_overrides={
            "target_triple": "wasm32-wasip1",
            "platform_tag": "wasm32_wasip1",
            "runtime_linkage": "static_link",
            "artifact_kind": "wasm_relocatable_object",
            "callable_exports": [
                {
                    "module": "nativepkg.ndimage",
                    "name": "distance_transform_edt",
                    "binding": "direct_symbol",
                    "abi": "molt.forward_f32_v1",
                    "symbol": "molt_nativepkg_ndimage_distance_transform_edt",
                }
            ],
        },
    )

    plan, errors = resolve_native_artifact_plan(
        external_module_roots=(external_root,),
        admitted_packages={"nativepkg"},
        target=admit_target("wasm"),
        required_modules={"nativepkg.ndimage.distance_transform_edt"},
    )

    assert plan is None
    assert any(
        "direct_symbol callable export(s) are absent from artifact function exports: "
        "molt_nativepkg_ndimage_distance_transform_edt" in error
        for error in errors
    ), errors


def test_external_native_artifact_plan_rejects_archive_callable_symbol_without_closure(
    native_archives: NativeArchiveFixtureCatalog,
    tmp_path: Path,
) -> None:
    external_root = tmp_path / "site"
    _write_external_native_artifact(
        external_root,
        native_archives=native_archives,
        package="nativepkg",
        relative_module="ndimage._nd_image",
        artifact_name="_nd_image.a",
        native_symbols=NativeSymbolFixture(
            functions=(
                "PyInit__nd_image",
                "molt_nativepkg_ndimage_distance_transform_edt",
            )
        ),
        intentionally_invalid_object_closure=True,
        manifest_overrides={
            "runtime_linkage": "static_link",
            "artifact_kind": "static_archive",
            "object_closure": {"defined_symbols": [], "objects": []},
            "callable_exports": [
                {
                    "module": "nativepkg.ndimage",
                    "name": "distance_transform_edt",
                    "binding": "direct_symbol",
                    "abi": "molt.forward_f32_v1",
                    "symbol": "molt_nativepkg_ndimage_distance_transform_edt",
                }
            ],
        },
    )

    plan, errors = resolve_native_artifact_plan(
        external_module_roots=(external_root,),
        admitted_packages={"nativepkg"},
        target=admit_target("native"),
        required_modules={"nativepkg.ndimage.distance_transform_edt"},
    )

    assert plan is None
    assert any(
        "object_closure is invalid: extension object_closure.objects is empty" in error
        for error in errors
    ), errors


@pytest.mark.usefixtures("host_syntax_facts")
def test_external_native_artifact_plan_accepts_archive_callable_defined_symbol(
    native_archives: NativeArchiveFixtureCatalog,
    tmp_path: Path,
) -> None:
    external_root = tmp_path / "site"
    native_symbol = "molt_nativepkg_ndimage_distance_transform_edt"
    _write_external_native_artifact(
        external_root,
        native_archives=native_archives,
        package="nativepkg",
        relative_module="ndimage._nd_image",
        artifact_name="_nd_image.a",
        native_symbols=NativeSymbolFixture(
            functions=("PyInit__nd_image", native_symbol)
        ),
        manifest_overrides={
            "runtime_linkage": "static_link",
            "artifact_kind": "static_archive",
            "object_closure": {"defined_symbols": ["PyInit__nd_image", native_symbol]},
            "callable_exports": [
                {
                    "module": "nativepkg.ndimage",
                    "name": "distance_transform_edt",
                    "binding": "direct_symbol",
                    "abi": "molt.forward_f32_v1",
                    "symbol": native_symbol,
                }
            ],
        },
    )

    plan, errors = resolve_native_artifact_plan(
        external_module_roots=(external_root,),
        admitted_packages={"nativepkg"},
        target=admit_target("native"),
        required_modules={"nativepkg.ndimage.distance_transform_edt"},
    )

    assert errors == []
    assert plan is not None
    assert plan.native_callable_export_names() == frozenset(
        {"nativepkg.ndimage.distance_transform_edt"}
    )


def test_c_api_primitive_class_contract_buckets_shared_surfaces() -> None:
    cases = {
        "PyArray_NDIM": "numpy_c_api",
        "npy_intp": "numpy_c_api",
        "NPY_INT": "numpy_c_api",
        "_Pyx_PyObject_Call": "cython_runtime_helper",
        "PyCapsule_Import": "capsules",
        "PyErr_SetString": "exceptions",
        "Py_INCREF": "refcount",
        "PyMem_Malloc": "memory_allocator",
        "PyObject_GetBuffer": "buffer_protocol",
        "PyImport_ImportModule": "import_system",
        "PyModule_Create2": "module_state",
        "PyGILState_Ensure": "gil_threading",
        "PyUnicode_FromString": "unicode_text",
        "PyBytes_FromStringAndSize": "bytes_bytearray",
        "PyObject_Call": "call_protocol",
        "PyDescr_NewGetSet": "descriptor_protocol",
        "PyMapping_GetItemString": "iterator_mapping_helpers",
        "PyLong_FromLong": "numeric_scalars",
        "PyCode_New": "code_frame_eval",
        "PyType_Ready": "object_type_lifecycle",
        "PyOS_strtol": "python_c_api",
    }

    assert {
        symbol: cli_c_api_symbols.c_api_primitive_class(symbol) for symbol in cases
    } == cases
    assert cli_c_api_symbols.is_cpython_abi_link_symbol("PyModuleDef_Init")
    assert cli_c_api_symbols.is_cpython_abi_link_symbol("PyObject_Init")
    assert cli_c_api_symbols.is_cpython_abi_link_symbol("PyErr_SetString")
    assert not cli_c_api_symbols.is_cpython_abi_link_symbol("PyArray_NDIM")
    assert not cli_c_api_symbols.is_cpython_abi_link_symbol("_Pyx_PyObject_Call")


def test_external_native_artifact_plan_records_c_api_symbol_board(
    native_archives: NativeArchiveFixtureCatalog,
    tmp_path: Path,
) -> None:
    external_root = tmp_path / "site"
    _write_external_native_artifact(
        external_root,
        native_archives=native_archives,
        package="nativepkg",
        relative_module="ndimage._nd_image",
        artifact_name="_nd_image.molt.wasm",
        artifact_bytes=_wasm_extension_artifact(
            "nativepkg.ndimage._nd_image",
            "molt_nativepkg_placeholder",
            imports=("PyLong_FromLong",),
        ),
        manifest_overrides={
            "target_triple": "wasm32-wasip1",
            "platform_tag": "wasm32_wasip1",
            "runtime_linkage": "static_link",
            "artifact_kind": "wasm_relocatable_object",
            "object_closure": {
                "required_c_api_symbols": ["PyLong_FromLong", "PyArray_NDIM"],
                "undefined_symbols": ["PyLong_FromLong"],
            },
        },
    )

    plan, errors = resolve_native_artifact_plan(
        external_module_roots=(external_root,),
        admitted_packages={"nativepkg"},
        target=admit_target("wasm"),
        required_modules={"nativepkg.ndimage._nd_image"},
    )

    assert errors == []
    assert plan is not None
    board = {
        symbol.symbol: symbol.digest_payload()
        for symbol in plan.artifacts[0].c_api_symbols
    }
    assert board["PyLong_FromLong"] == {
        "symbol": "PyLong_FromLong",
        "status": "cpython_abi_link",
        "primitive_class": "numeric_scalars",
        "source": "required_c_api_symbols+runtime_symbols+undefined_symbols",
    }
    assert board["PyArray_NDIM"] == {
        "symbol": "PyArray_NDIM",
        "status": "source_compile_only",
        "primitive_class": "numpy_c_api",
        "source": "required_c_api_symbols",
    }


def test_external_native_artifact_plan_ignores_declaration_only_c_api_requirements(
    native_archives: NativeArchiveFixtureCatalog,
    tmp_path: Path,
) -> None:
    external_root = tmp_path / "artifacts"
    _write_external_native_artifact(
        external_root,
        native_archives=native_archives,
        package="nativepkg",
        relative_module="_native",
        manifest_overrides={
            "object_closure": {
                "required_c_api_symbols": [
                    "Python",
                    "PyMODINIT_FUNC",
                    "PyTypeObject",
                    "PyLong_FromLong",
                ],
            },
        },
    )

    plan, errors = resolve_native_artifact_plan(
        external_module_roots=(external_root,),
        admitted_packages={"nativepkg"},
        target=admit_target("native"),
    )

    assert errors == []
    assert plan is not None
    assert len(plan.artifacts) == 1
    board = {
        record.symbol: record.digest_payload()
        for record in plan.artifacts[0].c_api_symbols
    }
    assert sorted(board) == ["PyLong_FromLong"]
    assert board["PyLong_FromLong"]["primitive_class"] == "numeric_scalars"


def test_external_native_artifact_plan_records_required_only_numpy_c_api_board(
    native_archives: NativeArchiveFixtureCatalog,
    tmp_path: Path,
) -> None:
    external_root = tmp_path / "site"
    _write_external_native_artifact(
        external_root,
        native_archives=native_archives,
        package="nativepkg",
        relative_module="core._multiarray_umath",
        artifact_name="_multiarray_umath.molt.wasm",
        artifact_bytes=_wasm_extension_artifact(
            "nativepkg.core._multiarray_umath", "molt_nativepkg_placeholder"
        ),
        manifest_overrides={
            "target_triple": "wasm32-wasip1",
            "platform_tag": "wasm32_wasip1",
            "runtime_linkage": "static_link",
            "artifact_kind": "wasm_relocatable_object",
            "object_closure": {
                "required_c_api_symbols": [
                    "PyArray_BoolDType",
                    "PyDataType_ISBOOL",
                    "PyDimMem_RENEW",
                ],
            },
        },
    )

    plan, errors = resolve_native_artifact_plan(
        external_module_roots=(external_root,),
        admitted_packages={"nativepkg"},
        target=admit_target("wasm"),
        required_modules={"nativepkg.core._multiarray_umath"},
    )

    assert errors == []
    assert plan is not None
    board = {
        symbol.symbol: symbol.digest_payload()
        for symbol in plan.artifacts[0].c_api_symbols
    }
    assert board == {
        "PyArray_BoolDType": {
            "symbol": "PyArray_BoolDType",
            "status": "source_compile_only",
            "primitive_class": "numpy_c_api",
            "source": "required_c_api_symbols",
        },
        "PyDataType_ISBOOL": {
            "symbol": "PyDataType_ISBOOL",
            "status": "source_compile_only",
            "primitive_class": "numpy_c_api",
            "source": "required_c_api_symbols",
        },
        "PyDimMem_RENEW": {
            "symbol": "PyDimMem_RENEW",
            "status": "source_compile_only",
            "primitive_class": "numpy_c_api",
            "source": "required_c_api_symbols",
        },
    }


def test_external_native_artifact_plan_records_imported_cpython_c_api_link(
    native_archives: NativeArchiveFixtureCatalog,
    tmp_path: Path,
) -> None:
    external_root = tmp_path / "site"
    _write_external_native_artifact(
        external_root,
        native_archives=native_archives,
        package="nativepkg",
        relative_module="core._multiarray_umath",
        artifact_name="_multiarray_umath.molt.wasm",
        artifact_bytes=_wasm_extension_artifact(
            "nativepkg.core._multiarray_umath",
            "molt_nativepkg_placeholder",
            imports=("PyOS_strtol",),
        ),
        manifest_overrides={
            "target_triple": "wasm32-wasip1",
            "platform_tag": "wasm32_wasip1",
            "runtime_linkage": "static_link",
            "artifact_kind": "wasm_relocatable_object",
            "object_closure": {
                "runtime_symbols": ["PyOS_strtol"],
                "required_c_api_symbols": ["PyOS_strtol"],
                "undefined_symbols": ["PyOS_strtol"],
            },
        },
    )

    plan, errors = resolve_native_artifact_plan(
        external_module_roots=(external_root,),
        admitted_packages={"nativepkg"},
        target=admit_target("wasm"),
        required_modules={"nativepkg.core._multiarray_umath"},
    )

    assert errors == []
    assert plan is not None
    assert [symbol.digest_payload() for symbol in plan.artifacts[0].c_api_symbols] == [
        {
            "symbol": "PyOS_strtol",
            "status": "cpython_abi_link",
            "primitive_class": "python_c_api",
            "source": "required_c_api_symbols+runtime_symbols+undefined_symbols",
        }
    ]


def test_external_native_artifact_plan_rejects_wasm_import_missing_from_sidecar(
    native_archives: NativeArchiveFixtureCatalog,
    tmp_path: Path,
) -> None:
    external_root = tmp_path / "site"
    _write_external_native_artifact(
        external_root,
        native_archives=native_archives,
        package="nativepkg",
        relative_module="ndimage._nd_image",
        artifact_name="_nd_image.molt.wasm",
        artifact_bytes=_wasm_extension_artifact(
            "nativepkg.ndimage._nd_image",
            "molt_nativepkg_placeholder",
            imports=("PyLong_FromLong",),
        ),
        manifest_overrides={
            "target_triple": "wasm32-wasip1",
            "platform_tag": "wasm32_wasip1",
            "runtime_linkage": "static_link",
            "artifact_kind": "wasm_relocatable_object",
            "object_closure": {
                "required_c_api_symbols": ["PyLong_FromLong"],
                "undefined_symbols": ["PyLong_FromLong"],
                "wasm_imports": [],
            },
        },
    )

    plan, errors = resolve_native_artifact_plan(
        external_module_roots=(external_root,),
        admitted_packages={"nativepkg"},
        target=admit_target("wasm"),
        required_modules={"nativepkg.ndimage._nd_image"},
    )

    assert plan is None
    assert any(
        "_nd_image.molt.wasm import records absent from "
        "object_closure.wasm_imports: [('env', 'PyLong_FromLong', 'function')]" in error
        for error in errors
    ), errors


def test_external_native_artifact_plan_allows_object_local_resolved_undefineds(
    native_archives: NativeArchiveFixtureCatalog,
    tmp_path: Path,
) -> None:
    external_root = tmp_path / "site"
    entry_source = tmp_path / "sources" / "entry.c"
    filters_source = tmp_path / "sources" / "filters.c"
    entry_source.parent.mkdir()
    entry_source.write_text(
        "int PyInit__nd_image(void) { return 0; }\n", encoding="utf-8"
    )
    filters_source.write_text(
        "int NI_Correlate(void) { return 0; }\n", encoding="utf-8"
    )
    _write_external_native_artifact(
        external_root,
        native_archives=native_archives,
        package="nativepkg",
        relative_module="ndimage._nd_image",
        artifact_name="_nd_image.molt.wasm",
        artifact_bytes=_wasm_extension_artifact(
            "nativepkg.ndimage._nd_image",
            "NI_Correlate",
            imports=("PyLong_FromLong",),
        ),
        manifest_overrides={
            "target_triple": "wasm32-wasip1",
            "platform_tag": "wasm32_wasip1",
            "runtime_linkage": "static_link",
            "artifact_kind": "wasm_relocatable_object",
            "object_closure": {
                "required_c_api_symbols": ["PyLong_FromLong"],
                "objects": [
                    {
                        "source": str(entry_source),
                        "language": "c",
                        "source_sha256": hashlib.sha256(
                            entry_source.read_bytes()
                        ).hexdigest(),
                        "object": "0_entry.o",
                        "defined_symbols": ["PyInit__nd_image"],
                        "undefined_symbols": [
                            "NI_Correlate",
                            "PyLong_FromLong",
                        ],
                        "required_capsules": [],
                    },
                    {
                        "source": str(filters_source),
                        "language": "c",
                        "source_sha256": hashlib.sha256(
                            filters_source.read_bytes()
                        ).hexdigest(),
                        "object": "1_filters.o",
                        "defined_symbols": ["NI_Correlate"],
                        "undefined_symbols": [],
                        "required_capsules": [],
                    },
                ],
            },
        },
    )

    plan, errors = resolve_native_artifact_plan(
        external_module_roots=(external_root,),
        admitted_packages={"nativepkg"},
        target=admit_target("wasm"),
        required_modules={"nativepkg.ndimage._nd_image"},
    )

    assert errors == []
    assert plan is not None
    assert [artifact.module for artifact in plan.artifacts] == [
        "nativepkg.ndimage._nd_image"
    ]


def test_external_native_artifact_plan_rejects_sidecar_undefined_symbol_not_imported(
    native_archives: NativeArchiveFixtureCatalog,
    tmp_path: Path,
) -> None:
    external_root = tmp_path / "site"
    _write_external_native_artifact(
        external_root,
        native_archives=native_archives,
        package="nativepkg",
        relative_module="ndimage._nd_image",
        artifact_name="_nd_image.molt.wasm",
        artifact_bytes=_wasm_extension_artifact(
            "nativepkg.ndimage._nd_image", "molt_nativepkg_placeholder"
        ),
        manifest_overrides={
            "target_triple": "wasm32-wasip1",
            "platform_tag": "wasm32_wasip1",
            "runtime_linkage": "static_link",
            "artifact_kind": "wasm_relocatable_object",
            "object_closure": {
                "required_c_api_symbols": ["PyLong_FromLong"],
                "undefined_symbols": ["PyLong_FromLong"],
            },
        },
    )

    plan, errors = resolve_native_artifact_plan(
        external_module_roots=(external_root,),
        admitted_packages={"nativepkg"},
        target=admit_target("wasm"),
        required_modules={"nativepkg.ndimage._nd_image"},
    )

    assert plan is None
    assert any(
        "_nd_image.molt.wasm undefined-symbol closure differs from "
        "object_closure.undefined_symbols; missing=[]; stale=['PyLong_FromLong']"
        in error
        for error in errors
    ), errors


@pytest.mark.parametrize(
    "runtime_symbol",
    [
        compiled_execution_symbol("molt_alloc"),
        compiled_execution_symbol("molt_hash_new"),
    ],
)
def test_external_native_artifact_plan_records_runtime_abi_symbol_board(
    native_archives: NativeArchiveFixtureCatalog,
    tmp_path: Path,
    runtime_symbol: str,
) -> None:
    external_root = tmp_path / "site"
    _write_external_native_artifact(
        external_root,
        native_archives=native_archives,
        package="nativepkg",
        relative_module="ndimage._nd_image",
        artifact_name="_nd_image.molt.wasm",
        artifact_bytes=_wasm_extension_artifact(
            "nativepkg.ndimage._nd_image",
            "molt_nativepkg_placeholder",
            imports=(runtime_symbol,),
        ),
        manifest_overrides={
            "target_triple": "wasm32-wasip1",
            "platform_tag": "wasm32_wasip1",
            "runtime_linkage": "static_link",
            "artifact_kind": "wasm_relocatable_object",
            "object_closure": {
                "runtime_symbols": [runtime_symbol],
                "undefined_symbols": [runtime_symbol],
            },
        },
    )

    plan, errors = resolve_native_artifact_plan(
        external_module_roots=(external_root,),
        admitted_packages={"nativepkg"},
        target=admit_target("wasm"),
        required_modules={"nativepkg.ndimage._nd_image"},
    )

    assert errors == []
    assert plan is not None
    assert [symbol.digest_payload() for symbol in plan.artifacts[0].abi_symbols] == [
        {
            "symbol": runtime_symbol,
            "status": "runtime_backed",
            "primitive_class": "wasm_runtime_import",
            "source": "runtime_symbols+undefined_symbols",
        }
    ]
    assert plan.runtime_export_symbols() == frozenset({runtime_symbol})


def test_archive_provider_candidate_authority_excludes_non_provider_classes() -> None:
    manifest = {
        "object_closure": {
            "defined_symbols": ["project_owned"],
            "undefined_symbols": [
                "PyLong_FromLong",
                "project_owned",
                "molt_capi_semantic_type",
                "molt_alloc",
                compiled_execution_symbol("molt_alloc"),
                "molt_future_magic",
                "__molt_future_magic",
                "malloc",
            ],
        }
    }

    assert cli_external_native._archive_provider_candidate_symbols(manifest) == {
        "malloc"
    }


def test_external_native_artifact_plan_records_external_link_symbol_board(
    native_archives: NativeArchiveFixtureCatalog,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setattr(
        cli_external_native,
        "wasm_external_link_provider_symbol_classes",
        lambda _target_triple=None: {"malloc": "wasm_libc_link_import"},
    )
    external_root = tmp_path / "site"
    _write_external_native_artifact(
        external_root,
        native_archives=native_archives,
        package="nativepkg",
        relative_module="ndimage._nd_image",
        artifact_name="_nd_image.molt.wasm",
        artifact_bytes=_wasm_extension_artifact(
            "nativepkg.ndimage._nd_image",
            "molt_nativepkg_placeholder",
            imports=("malloc",),
        ),
        manifest_overrides={
            "target_triple": "wasm32-wasip1",
            "platform_tag": "wasm32_wasip1",
            "runtime_linkage": "static_link",
            "artifact_kind": "wasm_relocatable_object",
            "object_closure": {
                "undefined_symbols": ["malloc"],
            },
        },
    )

    plan, errors = resolve_native_artifact_plan(
        external_module_roots=(external_root,),
        admitted_packages={"nativepkg"},
        target=admit_target("wasm"),
        required_modules={"nativepkg.ndimage._nd_image"},
    )

    assert errors == []
    assert plan is not None
    assert [symbol.digest_payload() for symbol in plan.artifacts[0].abi_symbols] == [
        {
            "symbol": "malloc",
            "status": "external_link",
            "primitive_class": "wasm_libc_link_import",
            "source": "undefined_symbols",
        }
    ]


def test_external_native_artifact_plan_records_libcxx_link_symbol_board(
    native_archives: NativeArchiveFixtureCatalog,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setattr(
        cli_external_native,
        "wasm_external_link_provider_symbol_classes",
        lambda _target_triple=None: {
            "_ZNSt11logic_errorC2EPKc": "wasm_libcxx_link_import"
        },
    )
    external_root = tmp_path / "site"
    _write_external_native_artifact(
        external_root,
        native_archives=native_archives,
        package="nativepkg",
        relative_module="core._multiarray_umath",
        artifact_name="_multiarray_umath.molt.wasm",
        artifact_bytes=_wasm_extension_artifact(
            "nativepkg.core._multiarray_umath",
            "molt_nativepkg_placeholder",
            imports=("_ZNSt11logic_errorC2EPKc",),
        ),
        manifest_overrides={
            "target_triple": "wasm32-wasip1",
            "platform_tag": "wasm32_wasip1",
            "runtime_linkage": "static_link",
            "artifact_kind": "wasm_relocatable_object",
            "object_closure": {
                "undefined_symbols": ["_ZNSt11logic_errorC2EPKc"],
            },
        },
    )

    plan, errors = resolve_native_artifact_plan(
        external_module_roots=(external_root,),
        admitted_packages={"nativepkg"},
        target=admit_target("wasm"),
        required_modules={"nativepkg.core._multiarray_umath"},
    )

    assert errors == []
    assert plan is not None
    assert [symbol.digest_payload() for symbol in plan.artifacts[0].abi_symbols] == [
        {
            "symbol": "_ZNSt11logic_errorC2EPKc",
            "status": "external_link",
            "primitive_class": "wasm_libcxx_link_import",
            "source": "undefined_symbols",
        }
    ]


def test_external_native_artifact_plan_records_cpython_abi_link_symbol_board(
    native_archives: NativeArchiveFixtureCatalog,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setattr(
        cli_external_native,
        "wasm_external_link_provider_symbol_classes",
        lambda _target_triple=None: pytest.fail(
            "generated external-link symbols must not inspect provider archives"
        ),
    )
    external_root = tmp_path / "site"
    _write_external_native_artifact(
        external_root,
        native_archives=native_archives,
        package="nativepkg",
        relative_module="core._multiarray_umath",
        artifact_name="_multiarray_umath.molt.wasm",
        artifact_bytes=_wasm_extension_artifact(
            "nativepkg.core._multiarray_umath",
            "molt_nativepkg_placeholder",
            imports=("molt_capi_semantic_type", "molt_cpython_abi_date_from_date"),
        ),
        manifest_overrides={
            "target_triple": "wasm32-wasip1",
            "platform_tag": "wasm32_wasip1",
            "runtime_linkage": "static_link",
            "artifact_kind": "wasm_relocatable_object",
            "object_closure": {
                "runtime_symbols": [
                    "molt_capi_semantic_type",
                    "molt_cpython_abi_date_from_date",
                ],
                "undefined_symbols": [
                    "molt_capi_semantic_type",
                    "molt_cpython_abi_date_from_date",
                ],
            },
        },
    )

    plan, errors = resolve_native_artifact_plan(
        external_module_roots=(external_root,),
        admitted_packages={"nativepkg"},
        target=admit_target("wasm"),
        required_modules={"nativepkg.core._multiarray_umath"},
    )

    assert errors == []
    assert plan is not None
    assert [symbol.digest_payload() for symbol in plan.artifacts[0].abi_symbols] == [
        {
            "symbol": "molt_capi_semantic_type",
            "status": "external_link",
            "primitive_class": "molt_cpython_abi_link_import",
            "source": "runtime_symbols+undefined_symbols",
        },
        {
            "symbol": "molt_cpython_abi_date_from_date",
            "status": "external_link",
            "primitive_class": "molt_cpython_abi_link_import",
            "source": "runtime_symbols+undefined_symbols",
        },
    ]


@pytest.mark.parametrize("provider_classes", [{}, {"malloc": "wasm_libc_link_import"}])
def test_external_native_artifact_plan_rejects_package_native_symbol_without_owner(
    native_archives: NativeArchiveFixtureCatalog,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    provider_classes: dict[str, str],
) -> None:
    # The package-owned symbol is absent with or without unrelated external
    # providers. Host toolchain archives are not inputs to this admission case.
    monkeypatch.setattr(
        cli_external_native,
        "wasm_external_link_provider_symbol_classes",
        lambda _target_triple=None: provider_classes,
    )
    external_root = tmp_path / "site"
    _write_external_native_artifact(
        external_root,
        native_archives=native_archives,
        package="nativepkg",
        relative_module="core._multiarray_umath",
        artifact_name="_multiarray_umath.molt.wasm",
        artifact_bytes=_wasm_extension_artifact(
            "nativepkg.core._multiarray_umath",
            "molt_nativepkg_placeholder",
            imports=("BOOL_absolute",),
        ),
        manifest_overrides={
            "target_triple": "wasm32-wasip1",
            "platform_tag": "wasm32_wasip1",
            "runtime_linkage": "static_link",
            "artifact_kind": "wasm_relocatable_object",
            "object_closure": {
                "runtime_symbols": ["BOOL_absolute"],
                "objects": [
                    {
                        "object": "umathmodule.o",
                        "defined_symbols": ["PyInit__multiarray_umath"],
                        "undefined_symbols": ["BOOL_absolute"],
                        "required_capsules": [],
                    }
                ],
            },
        },
    )

    plan, errors = resolve_native_artifact_plan(
        external_module_roots=(external_root,),
        admitted_packages={"nativepkg"},
        target=admit_target("wasm"),
        required_modules={"nativepkg.core._multiarray_umath"},
    )

    assert plan is None
    assert any(
        "object_closure runtime ABI symbol 'BOOL_absolute' is package-native "
        "but has no object owner" in error
        for error in errors
    )


def test_external_native_artifact_plan_rejects_runtime_abi_without_custody(
    native_archives: NativeArchiveFixtureCatalog,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setattr(
        cli_external_native,
        "wasm_external_link_provider_symbol_classes",
        lambda _target_triple=None: pytest.fail(
            "generated runtime symbols must not inspect provider archives"
        ),
    )
    runtime_symbol = compiled_execution_symbol("molt_alloc")
    external_root = tmp_path / "site"
    _write_external_native_artifact(
        external_root,
        native_archives=native_archives,
        package="nativepkg",
        relative_module="ndimage._nd_image",
        artifact_name="_nd_image.molt.wasm",
        artifact_bytes=_wasm_extension_artifact(
            "nativepkg.ndimage._nd_image",
            "molt_nativepkg_placeholder",
            imports=(runtime_symbol,),
        ),
        manifest_overrides={
            "target_triple": "wasm32-wasip1",
            "platform_tag": "wasm32_wasip1",
            "runtime_linkage": "static_link",
            "artifact_kind": "wasm_relocatable_object",
            "object_closure": {
                "runtime_symbols": [],
                "undefined_symbols": [runtime_symbol],
            },
        },
    )

    plan, errors = resolve_native_artifact_plan(
        external_module_roots=(external_root,),
        admitted_packages={"nativepkg"},
        target=admit_target("wasm"),
        required_modules={"nativepkg.ndimage._nd_image"},
    )

    assert plan is None
    assert any(
        f"object_closure undefined ABI symbol {runtime_symbol!r} is generated "
        "runtime-backed but missing from object_closure.runtime_symbols" in error
        for error in errors
    )


def test_external_native_artifact_plan_rejects_unknown_runtime_abi_symbol(
    native_archives: NativeArchiveFixtureCatalog,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setattr(
        cli_external_native,
        "wasm_external_link_provider_symbol_classes",
        lambda _target_triple=None: pytest.fail(
            "unknown Molt runtime symbols must reach generated-ABI rejection"
        ),
    )
    external_root = tmp_path / "site"
    _write_external_native_artifact(
        external_root,
        native_archives=native_archives,
        package="nativepkg",
        relative_module="ndimage._nd_image",
        artifact_name="_nd_image.molt.wasm",
        artifact_bytes=_wasm_extension_artifact(
            "nativepkg.ndimage._nd_image",
            "molt_nativepkg_placeholder",
            imports=("molt_future_magic",),
        ),
        manifest_overrides={
            "target_triple": "wasm32-wasip1",
            "platform_tag": "wasm32_wasip1",
            "runtime_linkage": "static_link",
            "artifact_kind": "wasm_relocatable_object",
            "object_closure": {
                "runtime_symbols": ["molt_future_magic"],
                "undefined_symbols": ["molt_future_magic"],
            },
        },
    )

    plan, errors = resolve_native_artifact_plan(
        external_module_roots=(external_root,),
        admitted_packages={"nativepkg"},
        target=admit_target("wasm"),
        required_modules={"nativepkg.ndimage._nd_image"},
    )

    assert plan is None
    assert any(
        "object_closure runtime ABI symbol 'molt_future_magic' is not in "
        "the generated WASM ABI/link import surface" in error
        for error in errors
    )


def test_external_native_artifact_plan_rejects_missing_c_api_symbol(
    native_archives: NativeArchiveFixtureCatalog,
    tmp_path: Path,
) -> None:
    external_root = tmp_path / "site"
    _write_external_native_artifact(
        external_root,
        native_archives=native_archives,
        package="nativepkg",
        relative_module="ndimage._nd_image",
        artifact_name="_nd_image.molt.wasm",
        manifest_overrides={
            "target_triple": "wasm32-wasip1",
            "platform_tag": "wasm32_wasip1",
            "runtime_linkage": "static_link",
            "artifact_kind": "wasm_relocatable_object",
            "object_closure": {
                "required_c_api_symbols": ["PyCode_NewWithPosOnlyArgs"],
            },
        },
    )

    plan, errors = resolve_native_artifact_plan(
        external_module_roots=(external_root,),
        admitted_packages={"nativepkg"},
        target=admit_target("wasm"),
        required_modules={"nativepkg.ndimage._nd_image"},
    )

    assert plan is None
    assert any(
        "object_closure required C-API symbol 'PyCode_NewWithPosOnlyArgs' "
        "is missing; primitive_class=code_frame_eval" in error
        for error in errors
    )


def test_external_native_artifact_plan_uses_cpython_abi_header_surface(
    native_archives: NativeArchiveFixtureCatalog,
    tmp_path: Path,
) -> None:
    external_root = tmp_path / "site"
    required_symbols = [
        "PyDescr_IsData",
        "PyDict_SetDefaultRef",
        "PyErr_FormatUnraisable",
        "PyImport_ImportModuleLevel",
        "PyInterpreterState_GetIDFromThreadState",
        "PyLong_AsNativeBytes",
        "PyLong_FromNativeBytes",
        "PyLong_FromUnsignedNativeBytes",
        "PyMapping_GetOptionalItem",
        "PyUnicode_FindChar",
        "PyUnstable_SetImmortal",
    ]
    _write_external_native_artifact(
        external_root,
        native_archives=native_archives,
        package="nativepkg",
        relative_module="ndimage._ni_label",
        artifact_name="_ni_label.molt.wasm",
        manifest_overrides={
            "abi_tier": "cpython-abi",
            "target_triple": "wasm32-wasip1",
            "platform_tag": "wasm32_wasip1",
            "runtime_linkage": "static_link",
            "artifact_kind": "wasm_relocatable_object",
            "object_closure": {
                "required_c_api_symbols": required_symbols,
            },
        },
    )

    plan, errors = resolve_native_artifact_plan(
        external_module_roots=(external_root,),
        admitted_packages={"nativepkg"},
        target=admit_target("wasm"),
        required_modules={"nativepkg.ndimage._ni_label"},
    )

    assert errors == []
    assert plan is not None
    assert len(plan.artifacts) == 1
    c_api_status = {
        record.symbol: record.status for record in plan.artifacts[0].c_api_symbols
    }
    for symbol in required_symbols:
        assert c_api_status[symbol] == "runtime_backed"


def test_external_native_artifact_plan_rejects_undefined_numpy_c_api_symbol(
    native_archives: NativeArchiveFixtureCatalog,
    tmp_path: Path,
) -> None:
    external_root = tmp_path / "site"
    _write_external_native_artifact(
        external_root,
        native_archives=native_archives,
        package="nativepkg",
        relative_module="ndimage._nd_image",
        artifact_name="_nd_image.molt.wasm",
        artifact_bytes=_wasm_extension_artifact(
            "nativepkg.ndimage._nd_image",
            "molt_nativepkg_placeholder",
            imports=("PyArray_NDIM",),
        ),
        manifest_overrides={
            "target_triple": "wasm32-wasip1",
            "platform_tag": "wasm32_wasip1",
            "runtime_linkage": "static_link",
            "artifact_kind": "wasm_relocatable_object",
            "object_closure": {
                "required_c_api_symbols": ["PyArray_NDIM"],
                "undefined_symbols": ["PyArray_NDIM"],
            },
        },
    )

    plan, errors = resolve_native_artifact_plan(
        external_module_roots=(external_root,),
        admitted_packages={"nativepkg"},
        target=admit_target("wasm"),
        required_modules={"nativepkg.ndimage._nd_image"},
    )

    assert plan is None
    assert any(
        "object_closure undefined C-API symbol 'PyArray_NDIM' is "
        "missing; primitive_class=numpy_c_api" in error
        for error in errors
    ), errors


def test_external_native_artifact_plan_rejects_unknown_callable_export_abi(
    native_archives: NativeArchiveFixtureCatalog,
    tmp_path: Path,
) -> None:
    external_root = tmp_path / "site"
    _write_external_native_artifact(
        external_root,
        native_archives=native_archives,
        package="nativepkg",
        relative_module="ndimage._nd_image",
        artifact_name="_nd_image.molt.wasm",
        manifest_overrides={
            "target_triple": "wasm32-wasip1",
            "platform_tag": "wasm32_wasip1",
            "runtime_linkage": "static_link",
            "artifact_kind": "wasm_relocatable_object",
            "callable_exports": [
                {
                    "module": "nativepkg.ndimage",
                    "name": "distance_transform_edt",
                    "binding": "direct_symbol",
                    "abi": "molt.forward_f33_v1",
                    "symbol": "molt_nativepkg_ndimage_distance_transform_edt",
                    "effects": ["read", "write"],
                    "deterministic": True,
                }
            ],
        },
    )

    plan, errors = resolve_native_artifact_plan(
        external_module_roots=(external_root,),
        admitted_packages={"nativepkg"},
        target=admit_target("wasm"),
        required_modules={"nativepkg.ndimage._nd_image"},
    )

    assert plan is None
    assert any(
        "callable_exports[0].abi must be one of: "
        "molt.object_call_v1, molt.object_callargs_v1, molt.forward_f32_v1" in error
        for error in errors
    )


def test_source_recompiled_static_package_requires_native_artifact_candidate_pregraph(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    external_root, package_dir = _write_source_only_external_package(
        tmp_path,
        package="scipy",
    )
    monkeypatch.setenv("MOLT_EXTERNAL_STATIC_PACKAGES", "scipy")

    policy, error = cli_external_native._resolve_import_admission_policy(
        external_module_roots=(external_root,),
        program_module_roots=(),
        json_output=False,
    )

    assert policy is None
    assert error == 2
    stderr = capsys.readouterr().err
    assert "source-recompiled external static package admission" in stderr
    assert "before graph admission" in stderr
    assert "scipy" in stderr
    assert str(package_dir) in stderr


def test_source_recompiled_static_subpackage_requires_native_artifact_candidate(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    _write_source_only_external_package(
        tmp_path,
        package="scipy.ndimage",
        init_source="from . import filters\n",
    )
    monkeypatch.setenv("MOLT_EXTERNAL_STATIC_PACKAGES", "scipy.ndimage")

    policy, error = cli_external_native._resolve_import_admission_policy(
        external_module_roots=(tmp_path / "site",),
        program_module_roots=(),
        json_output=False,
    )

    assert policy is None
    assert error == 2
    stderr = capsys.readouterr().err
    assert "native package root 'scipy'" in stderr
    assert "scipy.ndimage" in stderr


def test_pure_python_external_static_package_can_defer_without_native_artifacts(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    external_root, _package_dir = _write_source_only_external_package(
        tmp_path,
        package="purepkg",
    )
    monkeypatch.setenv("MOLT_EXTERNAL_STATIC_PACKAGES", "purepkg")

    policy, error = cli_external_native._resolve_import_admission_policy(
        external_module_roots=(external_root,),
        program_module_roots=(),
        json_output=False,
    )

    assert error is None
    assert policy is not None
    plan, plan_errors = resolve_native_artifact_plan(
        external_module_roots=(external_root,),
        admitted_packages=policy.admitted_external_packages,
        target=None,
    )
    assert plan_errors == []
    assert plan is not None
    assert policy.admitted_external_packages == frozenset({"purepkg"})
    assert plan.artifacts == ()


def test_native_artifact_plan_rejects_source_recompiled_package_without_candidates(
    tmp_path: Path,
) -> None:
    external_root, package_dir = _write_source_only_external_package(
        tmp_path,
        package="numpy",
    )

    plan, errors = resolve_native_artifact_plan(
        external_module_roots=(external_root,),
        admitted_packages={"numpy"},
        target=admit_target("native"),
    )

    assert plan is None
    assert len(errors) == 1
    assert "native package root 'numpy'" in errors[0]
    assert str(package_dir) in errors[0]


def test_external_static_package_native_artifact_requires_matching_checksum(
    native_archives: NativeArchiveFixtureCatalog,
    tmp_path: Path,
) -> None:
    external_root, _artifact_path, _manifest_path = _write_external_native_package(
        tmp_path,
        native_archives=native_archives,
        checksum_override="0" * 64,
    )
    plan, errors = resolve_native_artifact_plan(
        external_module_roots=(external_root,),
        admitted_packages={"nativepkg"},
        target=None,
    )
    assert plan is None
    assert "extension_sha256 mismatch" in errors[0]


def test_external_static_package_native_artifact_rejects_module_mismatch(
    native_archives: NativeArchiveFixtureCatalog,
    tmp_path: Path,
) -> None:
    external_root, _artifact_path, _manifest_path = _write_external_native_package(
        tmp_path,
        native_archives=native_archives,
        manifest_overrides={"module": "otherpkg._native"},
    )
    plan, errors = resolve_native_artifact_plan(
        external_module_roots=(external_root,),
        admitted_packages={"nativepkg"},
        target=None,
    )
    assert plan is None
    assert "does not match native artifact module" in errors[0]


@pytest.mark.parametrize("artifact_target", ["py313", "py314"])
def test_external_native_artifact_plan_rejects_target_python_mismatch(
    native_archives: NativeArchiveFixtureCatalog,
    tmp_path: Path,
    artifact_target: str,
) -> None:
    external_root, _artifact_path, _manifest_path = _write_external_native_package(
        tmp_path,
        native_archives=native_archives,
        manifest_overrides={"target_python": artifact_target},
    )

    plan, errors = resolve_native_artifact_plan(
        external_module_roots=(external_root,),
        admitted_packages={"nativepkg"},
        target=admit_target("native"),
        target_python=TargetPythonVersion(3, 12, 0),
        required_modules={"nativepkg._native"},
    )

    assert plan is None
    assert len(errors) == 1
    assert "native artifact target Python" in errors[0]
    assert repr(artifact_target) in errors[0]
    assert repr("py312") in errors[0]


def test_external_static_package_native_artifact_rejects_extension_path_mismatch(
    native_archives: NativeArchiveFixtureCatalog,
    tmp_path: Path,
) -> None:
    external_root, _artifact_path, _manifest_path = _write_external_native_package(
        tmp_path,
        native_archives=native_archives,
        artifact_name="_native.so",
        manifest_overrides={"extension": "nested/_native.so"},
    )
    plan, errors = resolve_native_artifact_plan(
        external_module_roots=(external_root,),
        admitted_packages={"nativepkg"},
        target=None,
    )
    assert plan is None
    assert "does not match native artifact" in errors[0]


def test_external_static_package_native_artifact_rejects_invalid_manifest_json(
    native_archives: NativeArchiveFixtureCatalog,
    tmp_path: Path,
) -> None:
    external_root, _artifact_path, manifest_path = _write_external_native_package(
        tmp_path,
        native_archives=native_archives,
        artifact_name="_native.so",
    )
    manifest_path.write_text("{", encoding="utf-8")
    plan, errors = resolve_native_artifact_plan(
        external_module_roots=(external_root,),
        admitted_packages={"nativepkg"},
        target=None,
    )
    assert plan is None
    assert "invalid extension manifest" in errors[0]


def test_external_native_artifact_error_summary_is_bounded() -> None:
    errors = [f"pkg: native artifact ext{i}.so is missing sidecar" for i in range(20)]

    summary = cli_external_native._external_native_artifact_error_summary(
        errors,
        limit=5,
    )

    assert "ext0.so" in summary
    assert "ext4.so" in summary
    assert "ext5.so" not in summary
    assert "15 more external native artifact custody error(s)" in summary


def test_external_native_artifact_plan_filters_to_required_modules(
    native_archives: NativeArchiveFixtureCatalog,
    tmp_path: Path,
) -> None:
    external_root, artifact_path, _manifest_path = _write_external_native_package(
        tmp_path,
        native_archives=native_archives,
        artifact_name="_native.pyd",
        write_manifest=False,
    )

    skipped_plan, skipped_errors = resolve_native_artifact_plan(
        external_module_roots=(external_root,),
        admitted_packages={"nativepkg"},
        target=admit_target("native"),
        required_modules={"nativepkg.unused"},
    )
    required_plan, required_errors = resolve_native_artifact_plan(
        external_module_roots=(external_root,),
        admitted_packages={"nativepkg"},
        target=admit_target("native"),
        required_modules={"nativepkg._native"},
    )

    assert skipped_errors == []
    assert skipped_plan is not None
    assert skipped_plan.artifacts == ()
    assert required_plan is None
    assert len(required_errors) == 1
    assert str(artifact_path) in required_errors[0]


@pytest.mark.usefixtures("host_syntax_facts")
def test_external_native_artifact_plan_does_not_expand_package_root_to_children(
    native_archives: NativeArchiveFixtureCatalog,
    tmp_path: Path,
) -> None:
    external_root = tmp_path / "site"
    _write_external_native_artifact(
        external_root,
        native_archives=native_archives,
        package="scipy",
        relative_module="ndimage._nd_image",
        artifact_name="_nd_image.molt.wasm",
        manifest_overrides={
            "target_triple": "wasm32-wasip1",
            "platform_tag": "wasm32_wasip1",
            "runtime_linkage": "static_link",
            "artifact_kind": "wasm_relocatable_object",
        },
    )

    root_plan, root_errors = resolve_native_artifact_plan(
        external_module_roots=(external_root,),
        admitted_packages={"scipy"},
        target=admit_target("wasm"),
        required_modules={"scipy"},
    )
    child_plan, child_errors = resolve_native_artifact_plan(
        external_module_roots=(external_root,),
        admitted_packages={"scipy"},
        target=admit_target("wasm"),
        required_modules={"scipy.ndimage"},
    )

    # A bare package-root import is never owned by child artifact modules:
    # instead of expanding the root to every child artifact, the plan fails
    # closed toward explicit python_exports package-root custody.
    assert root_plan is None
    assert len(root_errors) == 1
    assert "has no manifest-symbol owner" in root_errors[0]
    assert "scipy.ndimage._nd_image" in root_errors[0]
    assert child_errors == []
    assert child_plan is not None
    assert [artifact.module for artifact in child_plan.artifacts] == [
        "scipy.ndimage._nd_image"
    ]

    owned_root = tmp_path / "site_owned"
    _write_external_native_artifact(
        owned_root,
        native_archives=native_archives,
        package="scipy",
        relative_module="ndimage._nd_image",
        artifact_name="_nd_image.molt.wasm",
        manifest_overrides={
            "target_triple": "wasm32-wasip1",
            "platform_tag": "wasm32_wasip1",
            "runtime_linkage": "static_link",
            "artifact_kind": "wasm_relocatable_object",
            "python_exports": ["scipy", "scipy.ndimage"],
        },
    )
    owned_plan, owned_errors = resolve_native_artifact_plan(
        external_module_roots=(owned_root,),
        admitted_packages={"scipy"},
        target=admit_target("wasm"),
        required_modules={"scipy"},
    )

    # The artifact that publishes the package root in python_exports is the
    # package-root import custody owner and is admitted without expansion.
    assert owned_errors == []
    assert owned_plan is not None
    assert [artifact.module for artifact in owned_plan.artifacts] == [
        "scipy.ndimage._nd_image"
    ]


@pytest.mark.parametrize("artifact_name", ["_native.so", "_native.pyd"])
def test_external_static_package_admission_leaves_artifact_validation_to_catalog(
    native_archives: NativeArchiveFixtureCatalog,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    artifact_name: str,
) -> None:
    external_root, artifact_path, _manifest_path = _write_external_native_package(
        tmp_path,
        native_archives=native_archives,
        artifact_name=artifact_name,
        write_manifest=False,
    )
    monkeypatch.setenv("MOLT_EXTERNAL_STATIC_PACKAGES", "nativepkg")

    policy, error = cli_external_native._resolve_import_admission_policy(
        external_module_roots=(external_root,),
        program_module_roots=(),
        json_output=False,
    )
    assert error is None
    assert policy is not None

    plan, errors = resolve_native_artifact_plan(
        external_module_roots=(external_root,),
        admitted_packages=policy.admitted_external_packages,
        target=None,
    )
    assert plan is None
    assert str(artifact_path) in errors[0]
    assert "extension_manifest.json" in errors[0]


@pytest.mark.parametrize(
    "target", ["wasm", "wasm-freestanding", "wasm32-wasip1", "wasm32-unknown-unknown"]
)
def test_wasm_external_static_package_with_native_source_requires_static_artifact(
    tmp_path: Path,
    target: str,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    external_root = tmp_path / "site"
    package_dir = external_root / "nativepkg"
    package_dir.mkdir(parents=True)
    (package_dir / "__init__.py").write_text("VALUE = 1\n", encoding="utf-8")
    native_source = package_dir / "_native.c"
    native_source.write_text("int nativepkg(void) { return 1; }\n", encoding="utf-8")
    monkeypatch.setenv("MOLT_EXTERNAL_STATIC_PACKAGES", "nativepkg")

    policy, error = cli_external_native._resolve_import_admission_policy(
        external_module_roots=(external_root,),
        program_module_roots=(),
        json_output=False,
        target=admit_target(target),
    )

    assert policy is None
    assert error == 2
    stderr = capsys.readouterr().err
    assert "native source/artifact marker" in stderr
    assert str(native_source) in stderr
    assert "wasm32 static_link libmolt_source artifact manifest" in stderr
    assert "python_exports" in stderr


@pytest.mark.parametrize(
    "target", ["wasm", "wasm-freestanding", "wasm32-wasip1", "wasm32-unknown-unknown"]
)
def test_wasm_source_recompiled_static_package_requires_export_custody(
    native_archives: NativeArchiveFixtureCatalog,
    tmp_path: Path,
    target: str,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    external_root = tmp_path / "artifacts"
    _artifact_path, _manifest_path = _write_external_native_artifact(
        external_root,
        native_archives=native_archives,
        package="numpy",
        relative_module="_core._multiarray_umath",
        artifact_name="_multiarray_umath.molt.wasm",
        manifest_overrides={
            "target_triple": "wasm32-wasip1",
            "platform_tag": "wasm32_wasip1",
            "runtime_linkage": "static_link",
            "artifact_kind": "wasm_relocatable_object",
        },
    )
    monkeypatch.setenv("MOLT_EXTERNAL_STATIC_PACKAGES", "numpy")

    policy, error = cli_external_native._resolve_import_admission_policy(
        external_module_roots=(external_root,),
        program_module_roots=(),
        json_output=False,
        target=admit_target(target),
    )

    assert policy is None
    assert error == 2
    stderr = capsys.readouterr().err
    assert "source-recompiled package root 'numpy'" in stderr
    assert "python_exports or callable_exports" in stderr
    assert "must not select native artifacts by directory ancestry" in stderr
    assert "_multiarray_umath.molt.wasm" in stderr


def test_source_recompiled_package_root_import_requires_export_owner(
    native_archives: NativeArchiveFixtureCatalog,
    tmp_path: Path,
) -> None:
    external_root = tmp_path / "artifacts"
    _write_external_native_artifact(
        external_root,
        native_archives=native_archives,
        package="numpy",
        relative_module="_core._multiarray_umath",
        artifact_name="_multiarray_umath.molt.wasm",
        manifest_overrides={
            "target_triple": "wasm32-wasip1",
            "platform_tag": "wasm32_wasip1",
            "runtime_linkage": "static_link",
            "artifact_kind": "wasm_relocatable_object",
            "python_exports": ["numpy._core._multiarray_umath"],
        },
    )

    plan, errors = resolve_native_artifact_plan(
        external_module_roots=(external_root,),
        admitted_packages={"numpy"},
        target=admit_target("wasm"),
        required_modules={"numpy"},
    )

    assert plan is None
    assert len(errors) == 1
    assert "required source-recompiled package import 'numpy'" in errors[0]
    assert "publish 'numpy' in python_exports" in errors[0]
    assert "numpy._core._multiarray_umath" in errors[0]


def test_wasm_external_static_package_accepts_merged_source_and_artifact_roots(
    native_archives: NativeArchiveFixtureCatalog,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    source_root = tmp_path / "source"
    package_dir = source_root / "scipy"
    package_dir.mkdir(parents=True)
    (package_dir / "__init__.py").write_text(
        "from . import ndimage\n", encoding="utf-8"
    )
    (package_dir / "_native.c").write_text(
        "int scipy_native_marker(void) { return 1; }\n",
        encoding="utf-8",
    )
    artifact_root = tmp_path / "artifacts"
    _write_external_native_artifact(
        artifact_root,
        native_archives=native_archives,
        package="scipy",
        relative_module="ndimage._nd_image",
        artifact_name="_nd_image.molt.wasm",
        manifest_overrides={
            "target_triple": "wasm32-wasip1",
            "platform_tag": "wasm32_wasip1",
            "runtime_linkage": "static_link",
            "artifact_kind": "wasm_relocatable_object",
            "python_exports": ["scipy.ndimage.distance_transform_edt"],
        },
    )
    monkeypatch.setenv("MOLT_EXTERNAL_STATIC_PACKAGES", "scipy")

    policy, error = cli_external_native._resolve_import_admission_policy(
        external_module_roots=(source_root, artifact_root),
        program_module_roots=(),
        json_output=False,
        target=admit_target("wasm"),
    )

    assert error is None
    assert policy is not None
    plan, plan_errors = resolve_native_artifact_plan(
        external_module_roots=(source_root, artifact_root),
        admitted_packages=policy.admitted_external_packages,
        target=admit_target("wasm"),
        required_modules=(),
    )
    assert plan_errors == []
    assert plan is not None
    assert plan.artifacts == ()


@pytest.mark.parametrize(
    "target", ["wasm", "wasm-freestanding", "wasm32-wasip1", "wasm32-unknown-unknown"]
)
def test_wasm_external_static_package_allows_pure_python_source_closure(
    tmp_path: Path,
    target: str,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    external_root = tmp_path / "site"
    package_dir = external_root / "purepkg"
    package_dir.mkdir(parents=True)
    (package_dir / "__init__.py").write_text("VALUE = 1\n", encoding="utf-8")
    monkeypatch.setenv("MOLT_EXTERNAL_STATIC_PACKAGES", "purepkg")

    policy, error = cli_external_native._resolve_import_admission_policy(
        external_module_roots=(external_root,),
        program_module_roots=(),
        json_output=False,
        target=admit_target(target),
    )

    assert error is None
    assert policy is not None
    plan, plan_errors = resolve_native_artifact_plan(
        external_module_roots=(external_root,),
        admitted_packages=policy.admitted_external_packages,
        target=admit_target(target),
    )
    assert plan_errors == []
    assert plan is not None
    assert policy.admitted_external_packages == frozenset({"purepkg"})
    assert plan.artifacts == ()


def test_wasm_external_static_package_allows_deferred_static_link_artifact(
    native_archives: NativeArchiveFixtureCatalog,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    external_root, artifact_path, _manifest_path = _write_external_native_package(
        tmp_path,
        native_archives=native_archives,
        artifact_name="_native.molt.wasm",
        manifest_overrides={
            "target_triple": "wasm32-wasip1",
            "platform_tag": "wasm32_wasip1",
            "runtime_linkage": "static_link",
            "artifact_kind": "wasm_relocatable_object",
            "python_exports": ["nativepkg.distance_transform_edt"],
        },
    )
    (external_root / "nativepkg" / "_native.c").write_text(
        "int nativepkg(void) { return 1; }\n",
        encoding="utf-8",
    )
    monkeypatch.setenv("MOLT_EXTERNAL_STATIC_PACKAGES", "nativepkg")

    policy, error = cli_external_native._resolve_import_admission_policy(
        external_module_roots=(external_root,),
        program_module_roots=(),
        json_output=False,
        target=admit_target("wasm"),
    )

    assert error is None
    assert policy is not None
    catalog, errors = cli_external_native._external_package_native_artifact_catalog(
        external_module_roots=(external_root,),
        admitted_packages=policy.admitted_external_packages,
        target=admit_target("wasm"),
    )
    assert not errors and catalog is not None
    deferred, errors = catalog.plan(())
    assert not errors and deferred is not None and deferred.artifacts == ()
    reached, errors = catalog.plan(("nativepkg.distance_transform_edt",))
    assert not errors and reached is not None
    assert [artifact.path for artifact in reached.artifacts] == [
        artifact_path.resolve()
    ]


def test_external_native_artifact_plan_closes_over_capsule_providers(
    native_archives: NativeArchiveFixtureCatalog,
    tmp_path: Path,
) -> None:
    external_root = tmp_path / "site"
    capsule = "nativepkg.core._multiarray_umath._ARRAY_API"
    _write_external_native_artifact(
        external_root,
        native_archives=native_archives,
        package="nativepkg",
        relative_module="core._multiarray_umath",
        artifact_name="_multiarray_umath.molt.wasm",
        manifest_overrides={
            "target_triple": "wasm32-wasip1",
            "platform_tag": "wasm32_wasip1",
            "runtime_linkage": "static_link",
            "artifact_kind": "wasm_relocatable_object",
            "provided_capsules": [capsule],
        },
    )
    _write_external_native_artifact(
        external_root,
        native_archives=native_archives,
        package="nativepkg",
        relative_module="consumer",
        artifact_name="consumer.molt.wasm",
        manifest_overrides={
            "target_triple": "wasm32-wasip1",
            "platform_tag": "wasm32_wasip1",
            "runtime_linkage": "static_link",
            "artifact_kind": "wasm_relocatable_object",
            "object_closure": {"required_capsules": [capsule]},
        },
    )
    package_dir = external_root / "nativepkg"
    (package_dir / "unused.so").write_bytes(b"unchecked-wheel-extension")

    plan, errors = resolve_native_artifact_plan(
        external_module_roots=(external_root,),
        admitted_packages={"nativepkg"},
        target=admit_target("wasm"),
        required_modules={"nativepkg.consumer"},
    )

    assert errors == []
    assert plan is not None
    assert [artifact.module for artifact in plan.artifacts] == [
        "nativepkg.consumer",
        "nativepkg.core._multiarray_umath",
    ]
    by_module = {artifact.module: artifact for artifact in plan.artifacts}
    assert by_module["nativepkg.consumer"].required_capsules == (capsule,)
    assert by_module["nativepkg.core._multiarray_umath"].provided_capsules == (capsule,)


def test_case_exact_file_refreshes_stale_directory_cache(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    # Each lookup operation lists a directory afresh. A file created after an
    # earlier operation is found even when the directory's stat token did not
    # change, as on a filesystem with coarse timestamps.
    from molt.cli import python_import_topology

    package_dir = tmp_path / "nativepkg" / "ndimage"
    package_dir.mkdir(parents=True)
    (package_dir / "_nd_image.so").write_bytes(b"host artifact")
    staged = package_dir / "_nd_image.molt.wasm"
    directory_state = python_import_topology._directory_state
    pinned = directory_state(package_dir)
    assert pinned is not None

    def coarse_directory_state(
        path: Path,
    ) -> python_import_topology._DirectoryState | None:
        return pinned if path == package_dir else directory_state(path)

    monkeypatch.setattr(
        python_import_topology, "_directory_state", coarse_directory_state
    )

    assert not cli_module_resolution._case_exact_file(tmp_path, staged)
    staged.write_bytes(b"wasm artifact")

    assert cli_module_resolution._case_exact_file(tmp_path, staged)


def test_case_exact_lookup_ignores_changes_above_its_root(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # A shared parent, such as the temporary directory every test uses, gains
    # entries at any moment. CPython uses a search root as given, so neither
    # the lookup nor its validation may depend on directories above the root.
    from molt.cli import python_import_topology

    root = tmp_path / "site"
    module = root / "Pkg" / "__init__.py"
    module.parent.mkdir(parents=True)
    module.write_text("", encoding="utf-8")
    read_entries = python_import_topology._read_entries
    churn = iter(range(1_000_000))

    def read_while_parent_changes(
        path: Path, *, recorded: bool
    ) -> tuple[os.DirEntry[str], ...]:
        (tmp_path / f"unrelated-{next(churn)}").mkdir()
        return read_entries(path, recorded=recorded)

    monkeypatch.setattr(
        python_import_topology, "_read_entries", read_while_parent_changes
    )
    topology = python_import_topology.PythonImportTopology()

    assert cli_module_resolution._case_exact_file(
        root, module, import_topology=topology
    )
    assert not cli_module_resolution._case_exact_file(
        root, root / "pkg" / "__init__.py", import_topology=topology
    )
    assert not cli_module_resolution._case_exact_file(
        root / "Pkg", tmp_path / "elsewhere.py", import_topology=topology
    )
    topology.validate()


def _native_callable_contract_test_artifact(
    tmp_path: Path,
    *,
    provider: str,
    exports: tuple[_ExternalNativeCallableExport, ...],
) -> _ExternalPackageNativeArtifact:
    package_dir = tmp_path / "site" / "nativepkg"
    return _ExternalPackageNativeArtifact(
        package="nativepkg",
        module=provider,
        package_dir=package_dir,
        path=package_dir / f"{provider.rsplit('.', 1)[-1]}.a",
        manifest_path=package_dir / f"{provider.rsplit('.', 1)[-1]}.json",
        extension_sha256=provider + "-extension",
        manifest_sha256=provider + "-manifest",
        capabilities=(),
        abi_tag="molt-extension-v1",
        target_triple="x86_64-pc-windows-msvc",
        platform_tag="win_amd64",
        runtime_linkage="static_link",
        artifact_kind="static_archive",
        link_requirements=SourceExtensionLinkRequirements("x86_64-pc-windows-msvc"),
        callable_exports=exports,
    )


@pytest.mark.parametrize(
    "first_abi,first_arity,second_abi,second_arity,detail",
    [
        (
            "molt.forward_f32_v1",
            None,
            "molt.object_callargs_v1",
            None,
            "conflicting callable contracts",
        ),
        (
            "molt.object_call_v1",
            1,
            "molt.object_call_v1",
            2,
            "conflicting callable contracts",
        ),
    ],
)
def test_native_callable_plan_rejects_physical_symbol_contract_conflicts(
    tmp_path: Path,
    first_abi: str,
    first_arity: int | None,
    second_abi: str,
    second_arity: int | None,
    detail: str,
) -> None:
    symbol = "molt_nativepkg_shared"
    plan = _ExternalPackageNativeArtifactPlan(
        artifacts=(
            _native_callable_contract_test_artifact(
                tmp_path,
                provider="nativepkg._first",
                exports=(
                    _ExternalNativeCallableExport(
                        module="nativepkg",
                        name="first",
                        binding="direct_symbol",
                        abi=first_abi,
                        symbol=symbol,
                        arity=first_arity,
                    ),
                ),
            ),
            _native_callable_contract_test_artifact(
                tmp_path,
                provider="nativepkg._second",
                exports=(
                    _ExternalNativeCallableExport(
                        module="nativepkg",
                        name="second",
                        binding="direct_symbol",
                        abi=second_abi,
                        symbol=symbol,
                        arity=second_arity,
                    ),
                ),
            ),
        )
    )

    conflicts = plan.native_callable_contract_conflicts()

    assert len(conflicts) == 1
    assert detail in conflicts[0]
    assert symbol in conflicts[0]


def test_native_callable_plan_reports_missing_direct_variadic_arity(
    tmp_path: Path,
) -> None:
    plan = _ExternalPackageNativeArtifactPlan(
        artifacts=(
            _native_callable_contract_test_artifact(
                tmp_path,
                provider="nativepkg._provider",
                exports=(
                    _ExternalNativeCallableExport(
                        module="nativepkg",
                        name="run",
                        binding="direct_symbol",
                        abi="molt.object_call_v1",
                        symbol="molt_nativepkg_run",
                    ),
                ),
            ),
        )
    )

    assert plan.native_callable_contract_conflicts() == (
        "native callable export 'nativepkg.run' is invalid: direct_symbol ABI "
        "'molt.object_call_v1' requires explicit arity",
    )


def test_native_callable_plan_allows_same_symbol_contract_aliases(
    tmp_path: Path,
) -> None:
    symbol = "molt_nativepkg_shared"
    plan = _ExternalPackageNativeArtifactPlan(
        artifacts=(
            _native_callable_contract_test_artifact(
                tmp_path,
                provider="nativepkg._first",
                exports=(
                    _ExternalNativeCallableExport(
                        module="nativepkg",
                        name="first",
                        binding="direct_symbol",
                        abi="molt.object_call_v1",
                        symbol=symbol,
                        arity=1,
                    ),
                ),
            ),
            _native_callable_contract_test_artifact(
                tmp_path,
                provider="nativepkg._second",
                exports=(
                    _ExternalNativeCallableExport(
                        module="nativepkg",
                        name="second",
                        binding="direct_symbol",
                        abi="molt.object_call_v1",
                        symbol=symbol,
                        arity=1,
                    ),
                ),
            ),
        )
    )

    assert plan.native_callable_contract_conflicts() == ()
    assert set(plan.native_callable_exports_by_qualified_name()) == {
        "nativepkg.first",
        "nativepkg.second",
    }


def test_native_callable_plan_deduplicates_identical_qualified_contracts(
    tmp_path: Path,
) -> None:
    export = _ExternalNativeCallableExport(
        module="nativepkg",
        name="shared",
        binding="direct_symbol",
        abi="molt.object_call_v1",
        symbol="molt_nativepkg_shared",
        arity=1,
    )
    plan = _ExternalPackageNativeArtifactPlan(
        artifacts=tuple(
            _native_callable_contract_test_artifact(
                tmp_path,
                provider=provider,
                exports=(export,),
            )
            for provider in ("nativepkg._first", "nativepkg._second")
        )
    )

    assert plan.native_callable_contract_conflicts() == ()
    assert list(plan.native_callable_exports_by_qualified_name()) == [
        "nativepkg.shared"
    ]
    nativepkg_spec = next(
        spec for spec in plan.native_module_init_specs() if spec.module == "nativepkg"
    )
    assert nativepkg_spec.direct_symbol_exports == (export,)


def test_native_callable_plan_rejects_qualified_name_provider_collision(
    tmp_path: Path,
) -> None:
    plan = _ExternalPackageNativeArtifactPlan(
        artifacts=tuple(
            _native_callable_contract_test_artifact(
                tmp_path,
                provider=provider,
                exports=(
                    _ExternalNativeCallableExport(
                        module="nativepkg",
                        name="shared",
                        binding="module_attr",
                        abi="molt.object_callargs_v1",
                    ),
                ),
            )
            for provider in ("nativepkg._first", "nativepkg._second")
        )
    )

    conflicts = plan.native_callable_contract_conflicts()

    assert len(conflicts) == 1
    assert "nativepkg.shared" in conflicts[0]
    assert "provider='nativepkg._first'" in conflicts[0]
    assert "provider='nativepkg._second'" in conflicts[0]


def test_direct_native_callable_wrapper_owns_ffi_and_publication_metadata() -> None:
    export = _ExternalNativeCallableExport(
        module="nativepkg",
        name="run",
        binding="direct_symbol",
        abi="molt.object_callargs_v1",
        symbol="molt_nativepkg_run",
    )

    wrapper = BACKEND_IR._native_callable_wrapper_function(export)
    wrapper_ops = wrapper["ops"]
    init_ops = BACKEND_IR._build_registry_native_module_init_ops(
        _ExternalNativeModuleInitSpec(
            module="nativepkg",
            direct_symbol_exports=(export,),
        ),
        register_global_code_id=lambda symbol: {wrapper["name"]: 0}[symbol],
    )

    invoke_ops = [op for op in wrapper_ops if op["kind"] == "invoke_ffi"]
    assert len(invoke_ops) == 1
    assert invoke_ops[0]["native_callable_symbol"] == "molt_nativepkg_run"
    assert not any(op["kind"] == "invoke_ffi" for op in init_ops)
    assert sum(op["kind"] == "release" for op in wrapper_ops) == 2
    assert wrapper_ops[1] == {
        "kind": "check_exception",
        "exception_edge": "origin",
        "value": 2,
    }
    invoke_index = wrapper_ops.index(invoke_ops[0])
    assert wrapper_ops[invoke_index + 1] == {
        "kind": "check_exception",
        "exception_edge": "origin",
        "value": 1,
    }
    assert wrapper_ops[invoke_index + 2] == {"kind": "release", "args": ["v0"]}
    failure_label = wrapper_ops.index({"kind": "label", "value": 1})
    assert wrapper_ops[failure_label + 1] == {"kind": "release", "args": ["v0"]}
    unwind = {"kind": "ret_void", "unwind": True}
    assert wrapper_ops[failure_label + 2] == unwind
    allocation_failure_label = wrapper_ops.index({"kind": "label", "value": 2})
    assert wrapper_ops[allocation_failure_label + 1 :] == [unwind]

    assert sum(op["kind"] == "func_new" for op in init_ops) == 1
    const_strings = {
        op["out"]: op["s_value"] for op in init_ops if op["kind"] == "const_str"
    }
    globals_ops = [
        op
        for op in init_ops
        if op["kind"] == "module_get_attr"
        and const_strings.get(op["args"][1]) == "__dict__"
    ]
    assert len(globals_ops) == 1
    code_slot_ops = [op for op in init_ops if op["kind"] == "code_slot_set"]
    assert len(code_slot_ops) == 1
    assert code_slot_ops[0]["args"][1] == globals_ops[0]["out"]
    assert code_slot_ops[0]["s_value"] == wrapper["name"]
    assert "value" not in code_slot_ops[0]
    assert all("value" not in op for op in init_ops if op["kind"] == "call")
    published = [
        op
        for op in init_ops
        if op["kind"] == "module_set_attr" and const_strings.get(op["args"][1]) == "run"
    ]
    assert len(published) == 1
    for index, op in enumerate(init_ops[:-1]):
        if op["kind"] in {
            "func_new",
            "const_str",
            "tuple_new",
            "code_new",
            "module_get_attr",
            "code_slot_set",
            "call",
            "module_set_attr",
        }:
            check = init_ops[index + 1]
            assert check["kind"] == "check_exception"
            assert {"kind": "label", "value": check["value"]} in init_ops


def _source_init_for_native_callable_publication(
    module_name: str = "nativepkg",
) -> dict[str, Any]:
    return {
        "name": compiled_symbols.module_init_symbol(module_name),
        "module": module_name,
        "params": [],
        "return_abi": "void",
        "ops": [
            {
                "kind": "const_str",
                "s_value": module_name,
                "out": "v0",
            },
            {"kind": "module_new", "args": ["v0"], "out": "v1"},
            {
                "kind": "module_cache_set",
                "args": ["v0", "v1"],
                "out": "v2",
            },
            {
                "kind": "trace_enter_slot",
                "s_value": compiled_symbols.module_init_symbol(module_name),
            },
            {
                "kind": "frame_locals_set",
                "args": ["v1"],
            },
            {
                "kind": "check_exception",
                "exception_edge": "origin",
                "value": 7,
            },
            {"kind": "label", "value": 2},
            {
                "kind": "const_str",
                "s_value": "source-body-finished",
                "out": "v3",
            },
            {"kind": "check_exception", "exception_edge": "origin", "value": 7},
            {"kind": "trace_exit"},
            {"kind": "ret_void"},
            {"kind": "label", "value": 7},
            {
                "kind": "module_cache_del",
                "args": ["v0"],
                "out": "v4",
            },
            {"kind": "trace_exit"},
            {"kind": "ret_void"},
        ],
    }


def _source_publication_metadata(module_name: str = "nativepkg") -> dict[str, Any]:
    return {
        compiled_symbols.module_init_symbol(module_name): {
            "source_module_publication": {
                "publication": {
                    "module_name": module_name,
                    "module_value": "v1",
                    "failure_label": 7,
                },
                "boundary_index": 4,
            }
        }
    }


@pytest.mark.parametrize("existing_prologue_check", [False, True])
def test_native_callable_publication_augments_existing_source_init_once(
    existing_prologue_check: bool,
) -> None:
    direct_exports = (
        _ExternalNativeCallableExport(
            module="nativepkg",
            name="run",
            binding="direct_symbol",
            abi="molt.object_call_v1",
            symbol="molt_nativepkg_run",
            arity=1,
        ),
        _ExternalNativeCallableExport(
            module="nativepkg",
            name="filter",
            binding="direct_symbol",
            abi="molt.object_callargs_v1",
            symbol="molt_nativepkg_filter",
        ),
    )
    spec = _ExternalNativeModuleInitSpec(
        module="nativepkg",
        module_attr_exports=(
            _ExternalNativeModuleAttrPublishSpec(
                provider_module="nativepkg._provider",
                attr="provided",
            ),
        ),
        direct_symbol_exports=direct_exports,
    )
    source_init = _source_init_for_native_callable_publication()
    function_metadata = _source_publication_metadata()
    publication_insert_index = (
        function_metadata[source_init["name"]]["source_module_publication"][
            "boundary_index"
        ]
        + 1
    )
    if not existing_prologue_check:
        del source_init["ops"][publication_insert_index]
    borrowed = source_init
    borrowed_ops = source_init["ops"]
    before = json.loads(json.dumps(source_init))
    unchanged = {"name": "unrelated", "params": [], "ops": [{"kind": "ret_void"}]}
    functions = [source_init, unchanged]
    code_ids: dict[str, int] = {}

    def register(symbol: str) -> int:
        return code_ids.setdefault(symbol, len(code_ids))

    BACKEND_IR._append_static_native_callable_wrapper_functions(
        functions,
        specs=(spec,),
        register_global_code_id=register,
    )
    generated = BACKEND_IR._append_static_native_module_init_functions(
        functions,
        function_metadata=function_metadata,
        specs=(spec,),
        register_global_code_id=register,
    )

    assert generated == ()
    init_functions = [
        function for function in functions if function["name"] == "pyinit.nativepkg"
    ]
    assert len(init_functions) == 1
    source_init = init_functions[0]
    assert borrowed == before
    assert source_init is not borrowed
    assert source_init["ops"] is not borrowed_ops
    assert functions[1] is unchanged
    retained_op_ids = {id(op) for op in source_init["ops"]}
    for op in borrowed_ops:
        assert id(op) in retained_op_ids
    assert {
        function["name"]
        for function in functions
        if function.get("module") == "nativepkg" and function is not source_init
    } == {
        BACKEND_IR._native_callable_wrapper_symbol(export) for export in direct_exports
    }

    ops = source_init["ops"]
    source_end = ops.index(
        {
            "kind": "const_str",
            "s_value": "source-body-finished",
            "out": "v3",
        }
    )
    normal_trace_exit = ops.index({"kind": "trace_exit"})
    publication_indices = [
        index for index, op in enumerate(ops) if op["kind"] == "func_new"
    ]
    frame_locals_index = ops.index({"kind": "frame_locals_set", "args": ["v1"]})
    assert len(publication_indices) == 2
    assert "source_module_publication" not in source_init
    assert not any("source_module_publication_boundary" in op for op in ops)
    assert (
        frame_locals_index
        < min(publication_indices)
        < max(publication_indices)
        < source_end
        < normal_trace_exit
    )
    assert publication_insert_index == frame_locals_index + 1
    assert ops[publication_insert_index] == {
        "kind": "check_exception",
        "exception_edge": "origin",
        "value": 7,
    }

    const_strings = {
        op["out"]: op["s_value"] for op in ops if op["kind"] == "const_str"
    }
    published_attrs = {
        const_strings[op["args"][1]]
        for op in ops
        if op["kind"] == "module_set_attr"
        and op["args"][0] == "v1"
        and op["args"][1] in const_strings
    }
    assert published_attrs == {"provided", "run", "filter"}
    provider_init = compiled_symbols.module_init_symbol("nativepkg._provider")
    assert (
        sum(op["kind"] == "call" and op.get("s_value") == provider_init for op in ops)
        == 1
    )
    provider_gets = [
        op
        for op in ops
        if op["kind"] == "module_get_attr"
        and const_strings.get(op["args"][1]) == "provided"
    ]
    assert len(provider_gets) == 1
    assert any(
        op["kind"] == "module_set_attr"
        and const_strings.get(op["args"][1]) == "provided"
        and op["args"][2] == provider_gets[0]["out"]
        for op in ops
    )
    provider_call_index = next(
        index
        for index, op in enumerate(ops)
        if op["kind"] == "call" and op.get("s_value") == provider_init
    )
    direct_publication_indices = [
        index
        for index, op in enumerate(ops)
        if op["kind"] == "module_set_attr"
        and const_strings.get(op["args"][1]) in {"run", "filter"}
    ]
    assert len(direct_publication_indices) == 2
    assert max(direct_publication_indices) < provider_call_index
    assert frame_locals_index + 1 < provider_call_index < source_end
    assert ops[provider_call_index + 1] == {
        "kind": "check_exception",
        "exception_edge": "origin",
        "value": 7,
    }
    source_body_index = ops.index({"kind": "label", "value": 2})
    for index in range(publication_insert_index, source_body_index):
        op = ops[index]
        if (
            op["kind"] not in BACKEND_IR.SIMPLEIR_STRUCTURAL_KINDS
            and op["kind"] != "check_exception"
        ):
            assert ops[index + 1] == {
                "kind": "check_exception",
                "exception_edge": "origin",
                "value": 7,
            }


@pytest.mark.usefixtures("host_syntax_facts")
@pytest.mark.parametrize(
    "module_chunking,module_chunk_max_ops",
    [(False, 0), (True, 1)],
)
def test_compiled_source_init_publishes_before_capture_and_rebinding(
    module_chunking: bool,
    module_chunk_max_ops: int,
) -> None:
    export = _ExternalNativeCallableExport(
        module="nativepkg",
        name="run",
        binding="direct_symbol",
        abi="molt.object_call_v1",
        symbol="molt_nativepkg_run",
        arity=1,
    )
    generator = SimpleTIRGenerator(
        module_name="nativepkg",
        source_path="/tmp/nativepkg/__init__.py",
        known_modules={
            "nativepkg",
            "nativepkg._provider",
            "builtins",
            "importlib",
            "importlib.machinery",
        },
        module_chunking=module_chunking,
        module_chunk_max_ops=module_chunk_max_ops,
        native_callable_exports={export.qualified_name: export.digest_payload()},
        module_source_role="user",
    )
    generator.visit(
        generator.prepare_source(
            'captured = globals()["run"]\n'
            "def replacement(value):\n"
            "    return value\n"
            "run = replacement\n"
        )
    )
    document = generator.to_json(scope="module")
    functions = document["functions"]
    function_metadata = document["function_metadata"]
    source_init = next(
        function for function in functions if function["name"] == "pyinit.nativepkg"
    )
    envelope = function_metadata[source_init["name"]]["source_module_publication"]
    assert envelope["publication"]["module_name"] == "nativepkg"
    assert envelope["publication"]["module_value"]
    publication_failure_label = envelope["publication"]["failure_label"]
    assert source_init["ops"][envelope["boundary_index"]]["kind"] == "frame_locals_set"
    assert all(
        "source_module_publication_boundary" not in op for op in source_init["ops"]
    )

    code_ids: dict[str, int] = {}

    def register(symbol: str) -> int:
        return code_ids.setdefault(symbol, len(code_ids))

    spec = _ExternalNativeModuleInitSpec(
        module="nativepkg",
        module_attr_exports=(
            _ExternalNativeModuleAttrPublishSpec(
                provider_module="nativepkg._provider",
                attr="provided",
            ),
        ),
        direct_symbol_exports=(export,),
    )
    BACKEND_IR._append_static_native_callable_wrapper_functions(
        functions,
        specs=(spec,),
        register_global_code_id=register,
    )
    borrowed = source_init
    before = json.loads(json.dumps(borrowed))
    generated = BACKEND_IR._append_static_native_module_init_functions(
        functions,
        function_metadata=function_metadata,
        specs=(spec,),
        register_global_code_id=register,
    )

    assert generated == ()
    assert borrowed == before
    source_init = next(
        function for function in functions if function["name"] == borrowed["name"]
    )
    assert source_init is not borrowed
    assert "source_module_publication" not in source_init
    assert not any(
        op.get("source_module_publication_boundary") is True
        for function in functions
        for op in function["ops"]
    )
    wrapper_symbol = BACKEND_IR._native_callable_wrapper_symbol(export)
    init_ops = source_init["ops"]
    wrapper_value = next(
        op["out"]
        for op in init_ops
        if op["kind"] == "func_new" and op.get("s_value") == wrapper_symbol
    )
    frame_locals_index = next(
        index for index, op in enumerate(init_ops) if op["kind"] == "frame_locals_set"
    )
    const_strings = {
        op["out"]: op["s_value"] for op in init_ops if op["kind"] == "const_str"
    }
    assert not any(
        op["kind"] == "module_set_attr"
        and const_strings.get(op["args"][1]) == "__spec__"
        for op in init_ops
    )
    enter_index = next(
        index for index, op in enumerate(init_ops) if op["kind"] == "trace_enter_slot"
    )
    assert enter_index < frame_locals_index
    provider_symbol = compiled_symbols.module_init_symbol("nativepkg._provider")
    provider_index = next(
        index
        for index, op in enumerate(init_ops)
        if op["kind"] == "call" and op.get("s_value") == provider_symbol
    )
    assert provider_index > frame_locals_index
    wrapper_index = next(
        index
        for index, op in enumerate(init_ops)
        if op["kind"] == "func_new" and op.get("s_value") == wrapper_symbol
    )
    assert frame_locals_index + 1 < wrapper_index
    assert init_ops[frame_locals_index + 1] == {
        "kind": "check_exception",
        "exception_edge": "origin",
        "value": publication_failure_label,
    }

    execution_rank = {"pyinit.nativepkg": 0}
    chunk_names = {
        function["name"]
        for function in functions
        if function.get("execution_context") == "inherited"
    }
    for call_index, op in enumerate(init_ops, start=1):
        target = op.get("s_value")
        if op["kind"] in {"call", "call_internal"} and target in chunk_names:
            execution_rank[str(target)] = call_index

    attr_events: list[tuple[tuple[int, int], str, dict[str, Any]]] = []
    for function in functions:
        rank = execution_rank.get(function["name"])
        if rank is None:
            continue
        ops = function["ops"]
        const_strings = {
            op["out"]: op["s_value"] for op in ops if op["kind"] == "const_str"
        }
        for op_index, op in enumerate(ops):
            if op["kind"] != "module_set_attr":
                continue
            attr = const_strings.get(op["args"][1])
            if attr in {"captured", "run"}:
                attr_events.append(((rank, op_index), attr, op))

    native_publication = next(
        event
        for event in attr_events
        if event[1] == "run" and event[2]["args"][2] == wrapper_value
    )
    captured_publication = next(
        event for event in attr_events if event[1] == "captured"
    )
    source_rebinding = next(
        event
        for event in attr_events
        if event[1] == "run" and event[2]["args"][2] != wrapper_value
    )
    assert native_publication[0] < captured_publication[0] < source_rebinding[0]


def test_native_callable_publication_fails_closed_on_unstructured_init_collision() -> (
    None
):
    export = _ExternalNativeCallableExport(
        module="nativepkg",
        name="run",
        binding="direct_symbol",
        abi="molt.object_call_v1",
        symbol="molt_nativepkg_run",
        arity=1,
    )
    functions = [
        {
            "name": "pyinit.nativepkg",
            "params": [],
            "ops": [{"kind": "ret_void"}],
        }
    ]

    with pytest.raises(
        ValueError,
        match="missing canonical source-module publication metadata",
    ):
        BACKEND_IR._append_static_native_module_init_functions(
            functions,
            function_metadata={},
            specs=(
                _ExternalNativeModuleInitSpec(
                    module="nativepkg",
                    direct_symbol_exports=(export,),
                ),
            ),
            register_global_code_id=lambda _symbol: 1,
        )

    assert len(functions) == 1


@pytest.mark.parametrize(
    "publication",
    [
        {"module_name": "nativepkg", "module_value": "", "failure_label": 7},
        {"module_name": "nativepkg", "module_value": "v1", "failure_label": True},
        {"module_value": "v1", "failure_label": 7},
        {"module_name": "", "module_value": "v1", "failure_label": 7},
        {"module_name": 7, "module_value": "v1", "failure_label": 7},
    ],
)
def test_native_callable_publication_rejects_invalid_source_metadata(
    publication: dict[str, object],
) -> None:
    export = _ExternalNativeCallableExport(
        module="nativepkg",
        name="run",
        binding="direct_symbol",
        abi="molt.object_call_v1",
        symbol="molt_nativepkg_run",
        arity=1,
    )
    source_init = _source_init_for_native_callable_publication()
    function_metadata = _source_publication_metadata()
    function_metadata[source_init["name"]]["source_module_publication"][
        "publication"
    ] = publication

    with pytest.raises(ValueError):
        BACKEND_IR._append_static_native_module_init_functions(
            [source_init],
            function_metadata=function_metadata,
            specs=(
                _ExternalNativeModuleInitSpec(
                    module="nativepkg",
                    direct_symbol_exports=(export,),
                ),
            ),
            register_global_code_id=lambda _symbol: 1,
        )


@pytest.mark.parametrize(
    "malformation",
    ["metadata", "orphan", "bool-index", "missing-index", "past-end", "wrong-kind"],
)
@pytest.mark.parametrize("named", [False, True])
def test_source_publication_envelope_is_preflighted_without_native_specs(
    named: bool, malformation: str
) -> None:
    source_init = _source_init_for_native_callable_publication()
    function_metadata = _source_publication_metadata()
    envelope = function_metadata[source_init["name"]]["source_module_publication"]
    if not named:
        del source_init["name"]
    if malformation == "metadata":
        del envelope["publication"]["failure_label"]
    elif malformation == "orphan":
        function_metadata["absent"] = function_metadata.pop("pyinit.nativepkg")
    elif malformation == "bool-index":
        envelope["boundary_index"] = False
    elif malformation == "missing-index":
        del envelope["boundary_index"]
    elif malformation == "past-end":
        envelope["boundary_index"] = len(source_init["ops"])
    else:
        source_init["ops"][4]["kind"] = "const"
    functions = [source_init]
    before = json.loads(json.dumps(functions))
    metadata_before = json.loads(json.dumps(function_metadata))
    registered: list[str] = []
    with pytest.raises(ValueError):
        BACKEND_IR._append_static_native_module_init_functions(
            functions,
            function_metadata=function_metadata,
            specs=(),
            register_global_code_id=lambda symbol: registered.append(symbol) or 1,
        )
    assert functions == before
    assert function_metadata == metadata_before
    assert registered == []


@pytest.mark.parametrize("authority", ["extension", "alias"])
def test_native_extension_init_collision_with_source_init_fails_closed(
    authority: str,
) -> None:
    functions = [_source_init_for_native_callable_publication()]
    function_metadata = _source_publication_metadata()

    with pytest.raises(
        ValueError,
        match=f"collides with native {authority} module authority",
    ):
        BACKEND_IR._append_static_native_module_init_functions(
            functions,
            function_metadata=function_metadata,
            specs=(
                _ExternalNativeModuleInitSpec(
                    module="nativepkg",
                    init_symbol="PyInit_nativepkg" if authority == "extension" else "",
                    alias_of="nativepkg._provider" if authority == "alias" else "",
                ),
            ),
            register_global_code_id=lambda _symbol: 1,
        )

    assert len(functions) == 1


@pytest.mark.parametrize(
    "owners",
    ["duplicate-source", "source-identity-mismatch", "native-native"],
)
def test_native_publication_preflights_complete_body_identity_without_mutation(
    owners: str,
) -> None:
    # Distinct modules never share an init symbol (`molt.compiled_symbols` is
    # injective), so every collision here is two owners of one module.
    source_name = native_name = "nativepkg.tools"
    functions: list[dict[str, Any]] = []
    function_metadata = (
        {} if owners == "native-native" else _source_publication_metadata(source_name)
    )
    specs: tuple[_ExternalNativeModuleInitSpec, ...] = ()
    if owners == "duplicate-source":
        functions = [
            _source_init_for_native_callable_publication(source_name),
            _source_init_for_native_callable_publication(source_name),
        ]
    elif owners == "source-identity-mismatch":
        source = _source_init_for_native_callable_publication(source_name)
        source["name"] = compiled_symbols.module_init_symbol("unrelated")
        function_metadata[source["name"]] = function_metadata.pop(
            compiled_symbols.module_init_symbol(source_name)
        )
        functions = [source]
    elif owners in {"source-native", "source-direct"}:
        functions = [_source_init_for_native_callable_publication(source_name)]
        exports = (
            (
                _ExternalNativeCallableExport(
                    module=native_name,
                    name="run",
                    binding="direct_symbol",
                    abi="molt.object_call_v1",
                    symbol="molt_native_tools_run",
                    arity=1,
                ),
            )
            if owners == "source-direct"
            else ()
        )
        specs = (
            _ExternalNativeModuleInitSpec(
                module=native_name,
                direct_symbol_exports=exports,
            ),
        )
    else:
        # Both specs have no exports: neither may silently consume the other's body.
        specs = tuple(
            _ExternalNativeModuleInitSpec(module=name)
            for name in (source_name, native_name)
        )
    before = json.loads(json.dumps(functions))
    registered: list[str] = []

    def register(symbol: str) -> int:
        registered.append(symbol)
        return len(registered)

    with pytest.raises(ValueError):
        BACKEND_IR._append_static_native_module_init_functions(
            functions,
            function_metadata=function_metadata,
            specs=specs,
            register_global_code_id=register,
        )
    assert functions == before
    assert registered == []


@pytest.mark.parametrize("source_owner", [False, True])
@pytest.mark.parametrize("alias_first", [False, True])
def test_registry_alias_has_no_body_symbol_to_collide_with(
    source_owner: bool,
    alias_first: bool,
) -> None:
    body_name, alias_name = "nativepkg_tools", "nativepkg.tools"
    functions = (
        [_source_init_for_native_callable_publication(body_name)]
        if source_owner
        else []
    )
    function_metadata = _source_publication_metadata(body_name) if source_owner else {}
    alias = _ExternalNativeModuleInitSpec(module=alias_name, alias_of=body_name)
    specs = [alias]
    if not source_owner:
        body = _ExternalNativeModuleInitSpec(module=body_name)
        specs = [alias, body] if alias_first else [body, alias]
    generated = BACKEND_IR._append_static_native_module_init_functions(
        functions,
        function_metadata=function_metadata,
        specs=tuple(specs),
        register_global_code_id=lambda _symbol: 1,
    )
    assert set(generated) == ({alias_name} if source_owner else {alias_name, body_name})
    assert len(functions) == 1
    assert functions[0]["name"] == compiled_symbols.module_init_symbol(body_name)
    assert "source_module_publication" not in functions[0]


@pytest.mark.parametrize("source_owner", [False, True])
def test_native_publication_rejects_export_for_a_different_containing_module(
    source_owner: bool,
) -> None:
    functions = [_source_init_for_native_callable_publication()] if source_owner else []
    function_metadata = _source_publication_metadata() if source_owner else {}
    export = _ExternalNativeCallableExport(
        module="otherpkg",
        name="run",
        binding="direct_symbol",
        abi="molt.object_call_v1",
        symbol="molt_other_run",
        arity=1,
    )
    before = json.loads(json.dumps(functions))
    with pytest.raises(ValueError):
        BACKEND_IR._append_static_native_module_init_functions(
            functions,
            function_metadata=function_metadata,
            specs=(
                _ExternalNativeModuleInitSpec(
                    module="nativepkg",
                    direct_symbol_exports=(export,),
                ),
            ),
            register_global_code_id=lambda _symbol: 1,
        )
    assert functions == before


def test_entry_source_identity_survives_json_and_explicit_main_registry_alias() -> None:
    generator = SimpleTIRGenerator(
        module_name="application",
        module_execution_kind="module",
        source_path="/virtual/application.py",
        module_source_role="user",
    )
    generator.visit(generator.prepare_source("pass\n"))
    document = json.loads(json.dumps(generator.to_json(scope="module")))
    functions = document["functions"]
    function_metadata = document["function_metadata"]
    source_init = next(
        function
        for function in functions
        if function["name"] == compiled_symbols.module_init_symbol("application")
    )
    assert (
        function_metadata[source_init["name"]]["source_module_publication"][
            "publication"
        ]["module_name"]
        == "application"
    )
    before = json.loads(json.dumps(source_init))
    borrowed_ops = source_init["ops"]
    assert (
        BACKEND_IR._append_static_native_module_init_functions(
            functions,
            function_metadata=function_metadata,
            specs=(),
            register_global_code_id=lambda _symbol: 1,
        )
        == ()
    )
    assert source_init == before
    replacement = next(
        function for function in functions if function["name"] == source_init["name"]
    )
    assert replacement is source_init
    assert replacement["ops"] is borrowed_ops
    for old, new in zip(borrowed_ops, replacement["ops"], strict=True):
        assert new is old
    assert all("source_module_publication" not in function for function in functions)
    assert all(
        "source_module_publication_boundary" not in op
        for function in functions
        for op in function["ops"]
    )
    registry = BACKEND_IR._build_module_registry(
        target_python=_DEFAULT_TARGET_PYTHON_VERSION,
        entry_module="application",
        entry_execution_kind="script",
        module_graph={"application": Path("/virtual/application.py")},
        logical_source_path_by_module={"application": "/virtual/application.py"},
        namespace_portions_by_module={},
        module_order=["application"],
        runtime_import_dispatch_roots=(),
        native_module_init_specs=(),
        spawn_enabled=False,
        global_layouts={},
        module_namespace_facts={},
        import_redirects=NO_IMPORT_REDIRECTS,
        module_source_role_by_module={
            name: "user" for name in {"application": Path("/virtual/application.py")}
        },
    )
    rows = {row.name: row for row in registry.rows}
    assert rows["__main__"].init_symbol == rows["application"].init_symbol
    assert rows["__main__"].origin == rows["application"].origin


@pytest.mark.parametrize("module_name", ["nativepkg", "nativepkg.child"])
def test_generated_native_publication_is_direct_first_once_and_rollback_owned(
    module_name: str,
) -> None:
    export = _ExternalNativeCallableExport(
        module=module_name,
        name="run",
        binding="direct_symbol",
        abi="molt.object_call_v1",
        symbol="molt_nativepkg_run",
        arity=1,
    )
    spec = _ExternalNativeModuleInitSpec(
        module=module_name,
        direct_symbol_exports=(export,),
        module_attr_exports=(
            _ExternalNativeModuleAttrPublishSpec(
                provider_module=f"{module_name}._provider",
                attr="provided",
            ),
        ),
    )
    ops = BACKEND_IR._build_registry_native_module_init_ops(
        spec, register_global_code_id=lambda _symbol: 1
    )
    strings = {op["out"]: op["s_value"] for op in ops if op["kind"] == "const_str"}
    publication = {
        name: [
            index
            for index, op in enumerate(ops)
            if op["kind"] == "module_set_attr" and strings.get(op["args"][1]) == name
        ]
        for name in ("run", "provided")
    }
    assert all(len(indices) == 1 for indices in publication.values())
    provider_calls = [
        index
        for index, op in enumerate(ops)
        if op["kind"] == "call"
        and op.get("s_value")
        == compiled_symbols.module_init_symbol(f"{module_name}._provider")
    ]
    assert len(provider_calls) == 1
    provider_call = provider_calls[0]
    assert publication["run"][0] < provider_call < publication["provided"][0]

    def failure_handler(index: int) -> list[dict[str, Any]]:
        check = ops[index + 1]
        assert check["kind"] == "check_exception"
        start = ops.index({"kind": "label", "value": check["value"]}) + 1
        end = next(i for i in range(start, len(ops)) if ops[i]["kind"] == "ret_void")
        return ops[start:end]

    cache_set = next(i for i, op in enumerate(ops) if op["kind"] == "module_cache_set")
    module_new = next(i for i, op in enumerate(ops) if op["kind"] == "module_new")
    func_new = next(i for i, op in enumerate(ops) if op["kind"] == "func_new")
    module_name_value = ops[cache_set]["args"][0]
    for index in (cache_set, func_new, provider_call, publication["provided"][0]):
        handler = failure_handler(index)
        cleanup = [op for op in handler if op["kind"] == "module_cache_del"]
        assert len(cleanup) == 1
        assert cleanup[0]["args"] == [module_name_value]
        assert not any(op["kind"] == "check_exception" for op in handler)
    for index in (0, module_new):
        assert not any(
            op["kind"] == "module_cache_del" for op in failure_handler(index)
        )


def test_static_extension_pyinit_is_the_single_publication_owner() -> None:
    ops = BACKEND_IR._build_registry_native_module_init_ops(
        _ExternalNativeModuleInitSpec(
            module="nativepkg._native",
            init_symbol="PyInit__native",
        ),
        register_global_code_id=lambda _symbol: 1,
    )
    module_name = next(
        op["out"]
        for op in ops
        if op["kind"] == "const_str" and op.get("s_value") == "nativepkg._native"
    )
    pyinit_ops = [op for op in ops if op["kind"] == "invoke_ffi"]
    assert len(pyinit_ops) == 1
    pyinit = pyinit_ops[0]
    assert pyinit["args"] == [module_name, "p0", "p1"]
    assert [op for op in ops if op.get("unwind")] == [
        {"kind": "ret_void", "unwind": True}
    ]
    assert (
        pyinit["native_callable_export"] == "__molt_static_pyinit__.nativepkg._native"
    )
    assert pyinit["native_callable_abi"] == "molt.pyinit_module_v1"
    assert pyinit["native_callable_symbol"] == "PyInit__native"
    pyinit_index = ops.index(pyinit)
    assert ops[pyinit_index + 1] == {
        "kind": "check_exception",
        "exception_edge": "origin",
        "value": 1,
    }
    assert all(
        pyinit["out"] not in op.get("args", []) for op in ops[: pyinit_index + 2]
    )
    assert not any(
        op.get("s_value")
        in {
            "molt_cpython_abi_prepare_static_extension",
            "molt_cpython_abi_pyinit_module_to_bits",
        }
        for op in ops
    )
    assert not any(op["kind"] == "module_cache_set" for op in ops)
    # Registry extension thunks also service direct exec_module calls. Their
    # consumers own error cleanup.
    assert not any(op["kind"] == "module_cache_del" for op in ops)


def test_external_native_artifact_plan_closes_over_object_capsule_requirements(
    native_archives: NativeArchiveFixtureCatalog,
    tmp_path: Path,
) -> None:
    external_root = tmp_path / "site"
    capsule = "numpy.core._multiarray_umath._ARRAY_API"
    wasm_manifest = {
        "target_triple": "wasm32-wasip1",
        "platform_tag": "wasm32_wasip1",
        "runtime_linkage": "static_link",
        "artifact_kind": "wasm_relocatable_object",
    }
    _write_external_native_artifact(
        external_root,
        native_archives=native_archives,
        package="numpy",
        relative_module="_core._multiarray_umath",
        artifact_name="_multiarray_umath.molt.wasm",
        manifest_overrides={**wasm_manifest, "provided_capsules": [capsule]},
    )
    _write_external_native_artifact(
        external_root,
        native_archives=native_archives,
        package="scipy",
        relative_module="ndimage._nd_image",
        artifact_name="_nd_image.molt.wasm",
        manifest_overrides={
            **wasm_manifest,
            "object_closure": {
                "objects": [
                    {
                        "object": "0_nd_image.o",
                        "required_capsules": [capsule],
                    }
                ]
            },
        },
    )

    plan, errors = resolve_native_artifact_plan(
        external_module_roots=(external_root,),
        admitted_packages={"numpy", "scipy"},
        target=admit_target("wasm"),
        required_modules={"scipy.ndimage"},
    )

    assert errors == []
    assert plan is not None
    assert [artifact.module for artifact in plan.artifacts] == [
        "numpy._core._multiarray_umath",
        "scipy.ndimage._nd_image",
    ]
    by_module = {artifact.module: artifact for artifact in plan.artifacts}
    assert by_module["scipy.ndimage._nd_image"].required_capsules == (capsule,)
    assert by_module["numpy._core._multiarray_umath"].provided_capsules == (capsule,)


@pytest.mark.usefixtures("host_syntax_facts")
def test_external_native_artifact_plan_publishes_capsule_owner_alias_modules(
    native_archives: NativeArchiveFixtureCatalog,
    tmp_path: Path,
) -> None:
    external_root = tmp_path / "site"
    capsule = "numpy.core._multiarray_umath._ARRAY_API"
    wasm_manifest = {
        "target_triple": "wasm32-wasip1",
        "platform_tag": "wasm32_wasip1",
        "runtime_linkage": "static_link",
        "artifact_kind": "wasm_relocatable_object",
    }
    _write_external_native_artifact(
        external_root,
        native_archives=native_archives,
        package="numpy",
        relative_module="_core._multiarray_umath",
        artifact_name="_multiarray_umath.molt.wasm",
        manifest_overrides={
            **wasm_manifest,
            "python_exports": ["numpy"],
            "provided_capsules": [capsule],
        },
    )

    plan, errors = resolve_native_artifact_plan(
        external_module_roots=(external_root,),
        admitted_packages={"numpy"},
        target=admit_target("wasm"),
        required_modules={"numpy"},
    )

    assert errors == []
    assert plan is not None
    assert "numpy.core" in plan.native_module_names()
    assert "numpy.core._multiarray_umath" in plan.native_module_names()
    specs = {spec.module: spec for spec in plan.native_module_init_specs()}
    assert specs["numpy._core._multiarray_umath"].init_symbol == (
        "PyInit__multiarray_umath"
    )
    assert specs["numpy.core._multiarray_umath"].alias_of == (
        "numpy._core._multiarray_umath"
    )
    assert not specs["numpy.core._multiarray_umath"].is_extension


def test_external_native_artifact_plan_rejects_source_capsule_manifest_drift(
    native_archives: NativeArchiveFixtureCatalog,
    tmp_path: Path,
) -> None:
    external_root = tmp_path / "site"
    source_path = tmp_path / "scipy" / "ndimage" / "src" / "nd_image.c"
    source_path.parent.mkdir(parents=True)
    source_path.write_text(
        "static int module_exec(PyObject *module) {\n"
        "    if (_import_array() < 0) { return -1; }\n"
        "    return 0;\n"
        "}\n",
        encoding="utf-8",
    )
    _write_external_native_artifact(
        external_root,
        native_archives=native_archives,
        package="scipy",
        relative_module="ndimage._nd_image",
        artifact_name="_nd_image.molt.wasm",
        manifest_overrides={
            "target_triple": "wasm32-wasip1",
            "platform_tag": "wasm32_wasip1",
            "runtime_linkage": "static_link",
            "artifact_kind": "wasm_relocatable_object",
            "sources": [str(source_path)],
            "object_closure": {"required_capsules": []},
        },
    )

    plan, errors = resolve_native_artifact_plan(
        external_module_roots=(external_root,),
        admitted_packages={"scipy"},
        target=admit_target("wasm"),
        required_modules={"scipy.ndimage"},
    )

    assert plan is None
    assert len(errors) == 1
    assert "source-derived capsule requirement(s)" in errors[0]
    assert "numpy.core._multiarray_umath._ARRAY_API via _import_array" in errors[0]
    assert "object_closure.required_capsules" in errors[0]


def test_external_native_artifact_plan_accepts_source_capsule_manifest_custody(
    native_archives: NativeArchiveFixtureCatalog,
    tmp_path: Path,
) -> None:
    external_root = tmp_path / "site"
    capsule = "numpy.core._multiarray_umath._ARRAY_API"
    source_path = tmp_path / "scipy" / "ndimage" / "src" / "nd_image.c"
    source_path.parent.mkdir(parents=True)
    source_path.write_text(
        "static int module_exec(PyObject *module) {\n"
        "    if (_import_array() < 0) { return -1; }\n"
        "    return 0;\n"
        "}\n",
        encoding="utf-8",
    )
    wasm_manifest = {
        "target_triple": "wasm32-wasip1",
        "platform_tag": "wasm32_wasip1",
        "runtime_linkage": "static_link",
        "artifact_kind": "wasm_relocatable_object",
    }
    _write_external_native_artifact(
        external_root,
        native_archives=native_archives,
        package="numpy",
        relative_module="_core._multiarray_umath",
        artifact_name="_multiarray_umath.molt.wasm",
        manifest_overrides={**wasm_manifest, "provided_capsules": [capsule]},
    )
    _write_external_native_artifact(
        external_root,
        native_archives=native_archives,
        package="scipy",
        relative_module="ndimage._nd_image",
        artifact_name="_nd_image.molt.wasm",
        manifest_overrides={
            **wasm_manifest,
            "sources": [str(source_path)],
            "object_closure": {"required_capsules": [capsule]},
        },
    )

    plan, errors = resolve_native_artifact_plan(
        external_module_roots=(external_root,),
        admitted_packages={"numpy", "scipy"},
        target=admit_target("wasm"),
        required_modules={"scipy.ndimage"},
    )

    assert errors == []
    assert plan is not None
    assert [artifact.module for artifact in plan.artifacts] == [
        "numpy._core._multiarray_umath",
        "scipy.ndimage._nd_image",
    ]


def test_external_native_artifact_plan_does_not_guess_stale_source_plan_manifest_sources(
    native_archives: NativeArchiveFixtureCatalog,
    tmp_path: Path,
) -> None:
    external_root = tmp_path / "site"
    capsule = "numpy.core._multiarray_umath._ARRAY_API"
    source_root = tmp_path / "scipy_source"
    stale_source_root = tmp_path / "deleted" / "scipy_source"
    source_path = source_root / "scipy" / "ndimage" / "src" / "nd_image.c"
    stale_source_path = stale_source_root / "scipy" / "ndimage" / "src" / "nd_image.c"
    source_path.parent.mkdir(parents=True)
    source_path.write_text(
        "static int module_exec(PyObject *module) {\n"
        "    if (_import_array() < 0) { return -1; }\n"
        "    return 0;\n"
        "}\n",
        encoding="utf-8",
    )
    source_sha256 = hashlib.sha256(source_path.read_bytes()).hexdigest()
    artifact_bytes = _wasm_exporting_i64_unary_symbol("PyInit__nd_image")
    artifact_sha256 = hashlib.sha256(artifact_bytes).hexdigest()
    wasm_manifest = {
        "target_triple": "wasm32-wasip1",
        "platform_tag": "wasm32_wasip1",
        "runtime_linkage": "static_link",
        "artifact_kind": "wasm_relocatable_object",
    }
    _write_external_native_artifact(
        external_root,
        native_archives=native_archives,
        package="numpy",
        relative_module="_core._multiarray_umath",
        artifact_name="_multiarray_umath.molt.wasm",
        manifest_overrides={**wasm_manifest, "provided_capsules": [capsule]},
    )
    _write_external_native_artifact(
        external_root,
        native_archives=native_archives,
        package="scipy",
        relative_module="ndimage._nd_image",
        artifact_name="_nd_image.molt.wasm",
        artifact_bytes=artifact_bytes,
        manifest_overrides={
            **wasm_manifest,
            "sources": [str(stale_source_path)],
            "source_plan": {"source_root": str(stale_source_root)},
            "object_closure": {
                "required_capsules": [capsule],
                "objects": [
                    {
                        "source": str(stale_source_path),
                        "object": "0_nd_image.o",
                        "producer_unit": {
                            "target_id": "nd_image@sha",
                            "object": "scipy/ndimage/_nd_image.p/nd_image.c.o",
                        },
                        "language": "c",
                        "source_sha256": source_sha256,
                        "object_sha256": artifact_sha256,
                        "defined_symbols": ["PyInit__nd_image"],
                        "undefined_symbols": [],
                        "required_c_api_symbols": [],
                        "required_capsules": [capsule],
                    }
                ],
            },
        },
    )

    plan, errors = resolve_native_artifact_plan(
        external_module_roots=(external_root,),
        admitted_packages={"numpy", "scipy"},
        target=admit_target("wasm"),
        required_modules={"scipy.ndimage"},
    )

    assert plan is None
    assert any(
        "source missing" in error and str(stale_source_path) in error
        for error in errors
    )


def test_external_native_artifact_plan_does_not_guess_stale_source_plan_build_sources(
    native_archives: NativeArchiveFixtureCatalog,
    tmp_path: Path,
) -> None:
    external_root = tmp_path / "site"
    capsule = "numpy.core._multiarray_umath._ARRAY_API"
    build_root = tmp_path / "meson_build"
    stale_build_root = tmp_path / "deleted" / "meson_build"
    source_path = build_root / "scipy" / "ndimage" / "_nd_image.c"
    stale_source_path = stale_build_root / "scipy" / "ndimage" / "_nd_image.c"
    source_path.parent.mkdir(parents=True)
    source_path.write_text(
        "static int module_exec(PyObject *module) {\n"
        "    if (_import_array() < 0) { return -1; }\n"
        "    return 0;\n"
        "}\n",
        encoding="utf-8",
    )
    source_sha256 = hashlib.sha256(source_path.read_bytes()).hexdigest()
    artifact_bytes = _wasm_exporting_i64_unary_symbol("PyInit__nd_image")
    artifact_sha256 = hashlib.sha256(artifact_bytes).hexdigest()
    wasm_manifest = {
        "target_triple": "wasm32-wasip1",
        "platform_tag": "wasm32_wasip1",
        "runtime_linkage": "static_link",
        "artifact_kind": "wasm_relocatable_object",
    }
    _write_external_native_artifact(
        external_root,
        native_archives=native_archives,
        package="numpy",
        relative_module="_core._multiarray_umath",
        artifact_name="_multiarray_umath.molt.wasm",
        manifest_overrides={**wasm_manifest, "provided_capsules": [capsule]},
    )
    _write_external_native_artifact(
        external_root,
        native_archives=native_archives,
        package="scipy",
        relative_module="ndimage._nd_image",
        artifact_name="_nd_image.molt.wasm",
        artifact_bytes=artifact_bytes,
        manifest_overrides={
            **wasm_manifest,
            "sources": [str(stale_source_path)],
            "source_plan": {"build_root": str(stale_build_root)},
            "object_closure": {
                "required_capsules": [capsule],
                "objects": [
                    {
                        "source": str(stale_source_path),
                        "object": "0_nd_image.o",
                        "producer_unit": {
                            "target_id": "nd_image@sha",
                            "object": "scipy/ndimage/_nd_image.p/nd_image.c.o",
                        },
                        "language": "c",
                        "source_sha256": source_sha256,
                        "object_sha256": artifact_sha256,
                        "defined_symbols": ["PyInit__nd_image"],
                        "undefined_symbols": [],
                        "required_c_api_symbols": [],
                        "required_capsules": [capsule],
                    }
                ],
            },
        },
    )

    plan, errors = resolve_native_artifact_plan(
        external_module_roots=(external_root,),
        admitted_packages={"numpy", "scipy"},
        target=admit_target("wasm"),
        required_modules={"scipy.ndimage"},
    )

    assert plan is None
    assert any(
        "source missing" in error and str(stale_source_path) in error
        for error in errors
    )


def test_external_native_artifact_plan_rejects_sealed_missing_sources_without_runtime_imports(
    native_archives: NativeArchiveFixtureCatalog,
    tmp_path: Path,
) -> None:
    external_root = tmp_path / "site"
    capsule = "numpy.core._multiarray_umath._ARRAY_API"
    missing_source = tmp_path / "deleted_build" / "scipy" / "ndimage" / "_nd_image.c"
    runtime_import_source = tmp_path / "scipy_source" / "nd_image_imports.c"
    runtime_import_source.parent.mkdir(parents=True)
    runtime_import_source.write_text(
        "static int module_exec(PyObject *module) {\n"
        '    PyImport_ImportModule("math");\n'
        "    return 0;\n"
        "}\n",
        encoding="utf-8",
    )
    wasm_manifest = {
        "target_triple": "wasm32-wasip1",
        "platform_tag": "wasm32_wasip1",
        "runtime_linkage": "static_link",
        "artifact_kind": "wasm_relocatable_object",
    }
    _write_external_native_artifact(
        external_root,
        native_archives=native_archives,
        package="numpy",
        relative_module="_core._multiarray_umath",
        artifact_name="_multiarray_umath.molt.wasm",
        manifest_overrides={**wasm_manifest, "provided_capsules": [capsule]},
    )
    _artifact_path, missing_runtime_manifest = _write_external_native_artifact(
        external_root,
        native_archives=native_archives,
        package="scipy",
        relative_module="ndimage._nd_image",
        artifact_name="_nd_image.molt.wasm",
        manifest_overrides={
            **wasm_manifest,
            "sources": [str(missing_source)],
            "sealed_from_manifest_sha256": "0" * 64,
            "sealed_from_extension_sha256": "1" * 64,
            "object_closure": {
                "required_capsules": [capsule],
                "objects": [
                    {
                        "source": str(missing_source),
                        "object": "0_nd_image.o",
                        "defined_symbols": ["PyInit__nd_image"],
                        "undefined_symbols": [],
                        "required_c_api_symbols": [],
                        "required_capsules": [capsule],
                    },
                    {
                        "source": str(runtime_import_source),
                        "source_sha256": hashlib.sha256(
                            runtime_import_source.read_bytes()
                        ).hexdigest(),
                        "object": "1_nd_image_imports.o",
                        "defined_symbols": [],
                        "undefined_symbols": [],
                        "required_c_api_symbols": [],
                        "required_capsules": [],
                    },
                ],
            },
        },
    )
    missing_runtime_payload = json.loads(
        missing_runtime_manifest.read_text(encoding="utf-8")
    )
    missing_runtime_payload.pop("runtime_python_import_modules")
    missing_runtime_manifest.write_text(
        json.dumps(missing_runtime_payload), encoding="utf-8"
    )

    plan, errors = resolve_native_artifact_plan(
        external_module_roots=(external_root,),
        admitted_packages={"numpy", "scipy"},
        target=admit_target("wasm"),
        required_modules={"scipy.ndimage"},
    )

    assert plan is None
    assert len(errors) == 1
    assert "runtime_python_import_modules" in errors[0]
    assert "re-seal" in errors[0].lower()


def test_external_native_artifact_plan_rejects_unsealed_missing_sources(
    native_archives: NativeArchiveFixtureCatalog,
    tmp_path: Path,
) -> None:
    external_root = tmp_path / "site"
    capsule = "numpy.core._multiarray_umath._ARRAY_API"
    missing_source = tmp_path / "deleted_build" / "scipy" / "ndimage" / "_nd_image.c"
    wasm_manifest = {
        "target_triple": "wasm32-wasip1",
        "platform_tag": "wasm32_wasip1",
        "runtime_linkage": "static_link",
        "artifact_kind": "wasm_relocatable_object",
    }
    _write_external_native_artifact(
        external_root,
        native_archives=native_archives,
        package="numpy",
        relative_module="_core._multiarray_umath",
        artifact_name="_multiarray_umath.molt.wasm",
        manifest_overrides={**wasm_manifest, "provided_capsules": [capsule]},
    )
    _write_external_native_artifact(
        external_root,
        native_archives=native_archives,
        package="scipy",
        relative_module="ndimage._nd_image",
        artifact_name="_nd_image.molt.wasm",
        manifest_overrides={
            **wasm_manifest,
            "sources": [str(missing_source)],
            "object_closure": {
                "required_capsules": [capsule],
                "objects": [
                    {
                        "source": str(missing_source),
                        "object": "0_nd_image.o",
                        "defined_symbols": ["PyInit__nd_image"],
                        "undefined_symbols": [],
                        "required_c_api_symbols": [],
                        "required_capsules": [capsule],
                    }
                ],
            },
        },
    )

    plan, errors = resolve_native_artifact_plan(
        external_module_roots=(external_root,),
        admitted_packages={"numpy", "scipy"},
        target=admit_target("wasm"),
        required_modules={"scipy.ndimage"},
    )

    assert plan is None
    assert any(
        "extension_manifest.json source missing: object_closure.objects[0].source"
        in error
        for error in errors
    )


def test_external_native_artifact_plan_rejects_declared_source_hash_mismatch(
    native_archives: NativeArchiveFixtureCatalog,
    tmp_path: Path,
) -> None:
    external_root = tmp_path / "site"
    capsule = "numpy.core._multiarray_umath._ARRAY_API"
    source_root = tmp_path / "scipy_source"
    source_path = source_root / "scipy" / "ndimage" / "src" / "nd_image.c"
    source_path.parent.mkdir(parents=True)
    source_path.write_text(
        "static int module_exec(PyObject *module) {\n"
        "    if (_import_array() < 0) { return -1; }\n"
        "    return 0;\n"
        "}\n",
        encoding="utf-8",
    )
    wasm_manifest = {
        "target_triple": "wasm32-wasip1",
        "platform_tag": "wasm32_wasip1",
        "runtime_linkage": "static_link",
        "artifact_kind": "wasm_relocatable_object",
    }
    _write_external_native_artifact(
        external_root,
        native_archives=native_archives,
        package="scipy",
        relative_module="ndimage._nd_image",
        artifact_name="_nd_image.molt.wasm",
        manifest_overrides={
            **wasm_manifest,
            "object_closure": {
                "required_capsules": [capsule],
                "objects": [
                    {
                        "source": str(source_path),
                        "object": "0_nd_image.o",
                        "source_sha256": "0" * 64,
                        "object_sha256": "1" * 64,
                        "defined_symbols": ["PyInit__nd_image"],
                        "undefined_symbols": [],
                        "required_c_api_symbols": [],
                        "required_capsules": [capsule],
                    }
                ],
            },
        },
    )

    plan, errors = resolve_native_artifact_plan(
        external_module_roots=(external_root,),
        admitted_packages={"scipy"},
        target=admit_target("wasm"),
        required_modules={"scipy.ndimage"},
    )

    assert plan is None
    assert any(
        "source checksum mismatch" in error and str(source_path) in error
        for error in errors
    )


def test_external_native_artifact_plan_rejects_sealed_source_checksum_mismatch(
    native_archives: NativeArchiveFixtureCatalog,
    tmp_path: Path,
) -> None:
    external_root = tmp_path / "site"
    source_path = tmp_path / "generated.c"
    source_path.write_text("int module_exec(void) { return 0; }\n", encoding="utf-8")
    _write_external_native_artifact(
        external_root,
        native_archives=native_archives,
        package="scipy",
        relative_module="ndimage._nd_image",
        artifact_name="_nd_image.molt.wasm",
        manifest_overrides={
            "target_triple": "wasm32-wasip1",
            "platform_tag": "wasm32_wasip1",
            "runtime_linkage": "static_link",
            "artifact_kind": "wasm_relocatable_object",
            "sealed_from_manifest_sha256": "0" * 64,
            "sealed_from_extension_sha256": "1" * 64,
            "object_closure": {
                "objects": [
                    {
                        "source": str(source_path),
                        "source_sha256": "2" * 64,
                        "object": "0_nd_image.o",
                    }
                ],
            },
        },
    )

    plan, errors = resolve_native_artifact_plan(
        external_module_roots=(external_root,),
        admitted_packages={"scipy"},
        target=admit_target("wasm"),
        required_modules={"scipy.ndimage"},
    )

    assert plan is None
    assert len(errors) == 1
    assert "source checksum mismatch" in errors[0]


def test_external_native_artifact_plan_closes_over_wasm_static_capsule_providers(
    native_archives: NativeArchiveFixtureCatalog,
    tmp_path: Path,
) -> None:
    external_root = tmp_path / "site"
    capsule = "nativepkg.core._multiarray_umath._ARRAY_API"
    wasm_manifest = {
        "target_triple": "wasm32-wasip1",
        "platform_tag": "wasm32_wasip1",
        "runtime_linkage": "static_link",
        "artifact_kind": "wasm_relocatable_object",
    }
    _write_external_native_artifact(
        external_root,
        native_archives=native_archives,
        package="nativepkg",
        relative_module="core._multiarray_umath",
        artifact_name="_multiarray_umath.molt.wasm",
        manifest_overrides={**wasm_manifest, "provided_capsules": [capsule]},
    )
    _write_external_native_artifact(
        external_root,
        native_archives=native_archives,
        package="nativepkg",
        relative_module="consumer",
        artifact_name="consumer.molt.wasm",
        manifest_overrides={
            **wasm_manifest,
            "object_closure": {"required_capsules": [capsule]},
        },
    )

    plan, errors = resolve_native_artifact_plan(
        external_module_roots=(external_root,),
        admitted_packages={"nativepkg"},
        target=admit_target("wasm"),
        required_modules={"nativepkg.consumer"},
    )

    assert errors == []
    assert plan is not None
    assert [artifact.module for artifact in plan.artifacts] == [
        "nativepkg.consumer",
        "nativepkg.core._multiarray_umath",
    ]
    assert all(artifact.runtime_linkage == "static_link" for artifact in plan.artifacts)


def test_external_native_artifact_plan_rejects_target_skewed_capsule_provider(
    native_archives: NativeArchiveFixtureCatalog,
    tmp_path: Path,
) -> None:
    external_root = tmp_path / "site"
    capsule = "nativepkg.core._multiarray_umath._ARRAY_API"
    _write_external_native_artifact(
        external_root,
        native_archives=native_archives,
        package="nativepkg",
        relative_module="core._multiarray_umath",
        manifest_overrides={"provided_capsules": [capsule]},
    )
    _write_external_native_artifact(
        external_root,
        native_archives=native_archives,
        package="nativepkg",
        relative_module="consumer",
        artifact_name="consumer.molt.wasm",
        manifest_overrides={
            "target_triple": "wasm32-wasip1",
            "platform_tag": "wasm32_wasip1",
            "runtime_linkage": "static_link",
            "artifact_kind": "wasm_relocatable_object",
            "object_closure": {"required_capsules": [capsule]},
        },
    )

    plan, errors = resolve_native_artifact_plan(
        external_module_roots=(external_root,),
        admitted_packages={"nativepkg"},
        target=admit_target("wasm"),
        required_modules={"nativepkg.consumer"},
    )

    assert plan is None
    assert len(errors) == 1
    assert "target-compatible validated provider artifact" in errors[0]
    assert (
        "nativepkg.core._multiarray_umath="
        f"static_link/{native_target._host_target_triple()}" in errors[0]
    )


def test_external_native_artifact_plan_rejects_missing_capsule_provider(
    native_archives: NativeArchiveFixtureCatalog,
    tmp_path: Path,
) -> None:
    external_root = tmp_path / "site"
    capsule = "nativepkg.core._multiarray_umath._ARRAY_API"
    _write_external_native_artifact(
        external_root,
        native_archives=native_archives,
        package="nativepkg",
        relative_module="consumer",
        artifact_name="consumer.molt.wasm",
        manifest_overrides={
            "target_triple": "wasm32-wasip1",
            "platform_tag": "wasm32_wasip1",
            "runtime_linkage": "static_link",
            "artifact_kind": "wasm_relocatable_object",
            "object_closure": {"required_capsules": [capsule]},
        },
    )

    plan, errors = resolve_native_artifact_plan(
        external_module_roots=(external_root,),
        admitted_packages={"nativepkg"},
        target=admit_target("wasm"),
        required_modules={"nativepkg.consumer"},
    )

    assert plan is None
    assert len(errors) == 1
    assert capsule in errors[0]
    assert "nativepkg.consumer" in errors[0]
    assert "no target-compatible validated provider artifact" in errors[0]


def test_external_native_artifact_plan_rejects_ambiguous_capsule_provider(
    native_archives: NativeArchiveFixtureCatalog,
    tmp_path: Path,
) -> None:
    external_root = tmp_path / "site"
    capsule = "nativepkg.core._multiarray_umath._ARRAY_API"
    _write_external_native_artifact(
        external_root,
        native_archives=native_archives,
        package="nativepkg",
        relative_module="providers.provider_a",
        artifact_name="provider_a.molt.wasm",
        manifest_overrides={
            "target_triple": "wasm32-wasip1",
            "platform_tag": "wasm32_wasip1",
            "runtime_linkage": "static_link",
            "artifact_kind": "wasm_relocatable_object",
            "provided_capsules": [capsule],
        },
    )
    _write_external_native_artifact(
        external_root,
        native_archives=native_archives,
        package="nativepkg",
        relative_module="providers.provider_b",
        artifact_name="provider_b.molt.wasm",
        manifest_overrides={
            "target_triple": "wasm32-wasip1",
            "platform_tag": "wasm32_wasip1",
            "runtime_linkage": "static_link",
            "artifact_kind": "wasm_relocatable_object",
            "provided_capsules": [capsule],
        },
    )
    _write_external_native_artifact(
        external_root,
        native_archives=native_archives,
        package="nativepkg",
        relative_module="consumer",
        artifact_name="consumer.molt.wasm",
        manifest_overrides={
            "target_triple": "wasm32-wasip1",
            "platform_tag": "wasm32_wasip1",
            "runtime_linkage": "static_link",
            "artifact_kind": "wasm_relocatable_object",
            "object_closure": {"required_capsules": [capsule]},
        },
    )

    plan, errors = resolve_native_artifact_plan(
        external_module_roots=(external_root,),
        admitted_packages={"nativepkg"},
        target=admit_target("wasm"),
        required_modules={"nativepkg.consumer"},
    )

    assert plan is None
    assert len(errors) == 1
    assert "multiple candidate provider artifacts" in errors[0]
    assert "nativepkg.providers.provider_a" in errors[0]
    assert "nativepkg.providers.provider_b" in errors[0]


def test_external_native_artifact_output_custody_accepts_native_binary(
    native_archives: NativeArchiveFixtureCatalog,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    external_root, _artifact_path, _manifest_path = _write_external_native_package(
        tmp_path,
        native_archives=native_archives,
    )
    monkeypatch.setenv("MOLT_EXTERNAL_STATIC_PACKAGES", "nativepkg")
    policy, error = cli_external_native._resolve_import_admission_policy(
        external_module_roots=(external_root,),
        program_module_roots=(),
        json_output=False,
    )
    assert error is None
    assert policy is not None
    plan, plan_errors = resolve_native_artifact_plan(
        external_module_roots=(external_root,),
        admitted_packages=policy.admitted_external_packages,
        target=None,
    )
    assert plan_errors == []
    assert plan is not None
    output_layout = cli_build_output_layout._BuildOutputLayout(
        is_wasm=False,
        is_wasm_freestanding=False,
        split_runtime=False,
        linked=False,
        target_triple=None,
        emit_mode="bin",
        output_artifact=tmp_path / "output.o",
        output_binary=tmp_path / "app",
        linked_output_path=None,
        emit_ir_path=None,
        facts_target=_target(None),
    )

    assert (
        cli_external_native._external_native_artifact_output_custody_error(
            native_artifact_plan=plan,
            output_layout=output_layout,
            target=admit_target("native"),
        )
        is None
    )


def test_external_native_artifact_output_custody_rejects_unpublished_outputs(
    native_archives: NativeArchiveFixtureCatalog,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    external_root, _artifact_path, _manifest_path = _write_external_native_package(
        tmp_path,
        native_archives=native_archives,
    )
    monkeypatch.setenv("MOLT_EXTERNAL_STATIC_PACKAGES", "nativepkg")
    policy, error = cli_external_native._resolve_import_admission_policy(
        external_module_roots=(external_root,),
        program_module_roots=(),
        json_output=False,
    )
    assert error is None
    assert policy is not None
    plan, plan_errors = resolve_native_artifact_plan(
        external_module_roots=(external_root,),
        admitted_packages=policy.admitted_external_packages,
        target=None,
    )
    assert plan_errors == []
    assert plan is not None
    unsupported_layouts = [
        (
            "native",
            cli_build_output_layout._BuildOutputLayout(
                is_wasm=False,
                is_wasm_freestanding=False,
                split_runtime=False,
                linked=False,
                target_triple=None,
                emit_mode="obj",
                output_artifact=tmp_path / "output.o",
                output_binary=None,
                linked_output_path=None,
                emit_ir_path=None,
                facts_target=_target(None),
            ),
            "External static packages require native binary output",
            "target=native",
            "packages=nativepkg",
        ),
        (
            "wasm",
            cli_build_output_layout._BuildOutputLayout(
                is_wasm=True,
                is_wasm_freestanding=False,
                split_runtime=False,
                linked=True,
                target_triple=None,
                emit_mode="wasm",
                output_artifact=tmp_path / "output.wasm",
                output_binary=None,
                linked_output_path=tmp_path / "output_linked.wasm",
                emit_ir_path=None,
                facts_target=_target("wasm32-wasip1"),
            ),
            "Linked WASM external static packages require wasm32 static_link",
            (
                "nativepkg._native=static_link/static_archive/"
                f"{native_target._host_target_triple()}"
            ),
            None,
        ),
    ]

    for target, output_layout, expected, detail, package_detail in unsupported_layouts:
        error_message = (
            cli_external_native._external_native_artifact_output_custody_error(
                native_artifact_plan=plan,
                output_layout=output_layout,
                target=admit_target(target),
            )
        )
        assert error_message is not None
        assert expected in error_message
        assert detail in error_message
        if package_detail is not None:
            assert package_detail in error_message


def test_frontend_known_modules_do_not_authorize_unknown_children() -> None:
    gen = SimpleTIRGenerator(
        known_modules={"externalpkg"},
        stdlib_allowlist=set(),
        module_source_role="user",
    )

    assert gen._is_known_project_module("externalpkg")
    assert not gen._is_known_project_module("externalpkg.hidden")
    assert not gen._should_attempt_runtime_module_import("externalpkg.hidden")


@pytest.mark.usefixtures("host_syntax_facts")
def test_frontend_known_modules_do_not_authorize_native_python_direct_calls() -> None:
    ops = _frontend_main_ops_for_import_source(
        "from scipy.ndimage import distance_transform_edt\n"
        "mask = 1\n"
        "result = distance_transform_edt(mask)\n",
        module_name="field_solve",
        known_modules={"field_solve", "scipy", "scipy.ndimage"},
        direct_call_modules={"field_solve"},
        stdlib_allowlist=set(),
        module_functions={
            "scipy.ndimage": {
                "distance_transform_edt": module_function(
                    "distance_transform_edt",
                    parameter_count=1,
                    unambiguous_symbol=False,
                )
            }
        },
    )

    calls = [
        op for op in ops if op.get("kind") == "call_func" and op.get("source_line") == 3
    ]
    assert len(calls) == 1
    assert len(calls[0]["args"]) == 2
    callee = next(op for op in ops if op.get("out") == calls[0]["args"][0])
    assert callee["kind"] == "module_get_global"
    assert all(
        not (
            op.get("kind") == "call"
            and op.get("s_value") == "py.scipy.ndimage.distance_transform_edt"
        )
        for op in ops
    )


@pytest.mark.usefixtures("host_syntax_facts")
def test_frontend_from_import_known_child_module_does_not_authorize_python_direct_call() -> (
    None
):
    ops = _frontend_main_ops_for_import_source(
        "from scipy import ndimage\n"
        "mask = 1\n"
        "result = ndimage.distance_transform_edt(mask)\n",
        module_name="field_solve",
        known_modules={"field_solve", "scipy", "scipy.ndimage"},
        direct_call_modules={"field_solve"},
        stdlib_allowlist=set(),
        module_functions={
            "scipy.ndimage": {
                "distance_transform_edt": module_function(
                    "distance_transform_edt",
                    parameter_count=1,
                    unambiguous_symbol=False,
                )
            }
        },
    )

    # A module attribute call is CPython's method-form load and the call that
    # adopts its (callable, self_or_null) pair, then the one argument.
    calls = [
        op
        for op in ops
        if op.get("kind") == "call_loaded_method" and op.get("source_line") == 3
    ]
    assert len(calls) == 1
    assert len(calls[0]["args"]) == 3
    callee = next(op for op in ops if op.get("var") == calls[0]["args"][0])
    assert callee["kind"] == "load_method"
    assert callee["s_value"] == "distance_transform_edt"
    assert all(
        not (
            op.get("kind") == "call"
            and op.get("s_value") == "py.scipy.ndimage.distance_transform_edt"
        )
        for op in ops
    )


@pytest.mark.usefixtures("host_syntax_facts")
def test_frontend_native_callable_export_uses_captured_import_object() -> None:
    export: dict[str, object] = {
        "module": "scipy.ndimage",
        "name": "distance_transform_edt",
        "binding": "direct_symbol",
        "abi": "molt.forward_f32_v1",
        "symbol": "molt_scipy_ndimage_distance_transform_edt",
    }

    ops = _frontend_main_ops_for_import_source(
        "from scipy.ndimage import distance_transform_edt\n"
        "mask = 1\n"
        "result = distance_transform_edt(mask)\n",
        module_name="field_solve",
        known_modules={"field_solve", "scipy", "scipy.ndimage"},
        direct_call_modules={"field_solve"},
        stdlib_allowlist=set(),
        module_functions={
            "scipy.ndimage": {
                "distance_transform_edt": module_function(
                    "distance_transform_edt",
                    parameter_count=1,
                    unambiguous_symbol=False,
                )
            }
        },
        native_callable_exports={"scipy.ndimage.distance_transform_edt": export},
    )

    assert not any(
        op.get("kind") == "invoke_ffi" and op.get("native_callable_export")
        for op in ops
    )
    assert any(
        op.get("kind") in {"call_bind", "call_func", "call_indirect", "call_guarded"}
        for op in ops
    )
    assert all(
        not (
            op.get("kind") == "call"
            and op.get("s_value") == "py.scipy.ndimage.distance_transform_edt"
        )
        for op in ops
    )


@pytest.mark.usefixtures("host_syntax_facts")
def test_frontend_native_callable_export_uses_live_child_module_attr() -> None:
    export: dict[str, object] = {
        "module": "scipy.ndimage",
        "name": "distance_transform_edt",
        "binding": "direct_symbol",
        "abi": "molt.object_call_v1",
        "symbol": "molt_scipy_ndimage_distance_transform_edt",
        "arity": 1,
    }

    ops = _frontend_main_ops_for_import_source(
        "from scipy import ndimage\n"
        "mask = 1\n"
        "result = ndimage.distance_transform_edt(mask)\n",
        module_name="field_solve",
        known_modules={"field_solve", "scipy", "scipy.ndimage"},
        direct_call_modules={"field_solve"},
        stdlib_allowlist=set(),
        module_functions={
            "scipy.ndimage": {
                "distance_transform_edt": module_function(
                    "distance_transform_edt",
                    parameter_count=1,
                    unambiguous_symbol=False,
                )
            }
        },
        native_callable_exports={"scipy.ndimage.distance_transform_edt": export},
    )

    assert not any(
        op.get("kind") == "invoke_ffi" and op.get("native_callable_export")
        for op in ops
    )
    _assert_one_python_call_gives_the_result(ops)
    assert all(
        not (
            op.get("kind") == "call"
            and op.get("s_value") == "py.scipy.ndimage.distance_transform_edt"
        )
        for op in ops
    )


@pytest.mark.usefixtures("host_syntax_facts")
def test_frontend_native_callable_callargs_export_uses_live_child_module_attr() -> None:
    export: dict[str, object] = {
        "module": "scipy.ndimage",
        "name": "gaussian_filter",
        "binding": "direct_symbol",
        "abi": "molt.object_callargs_v1",
        "symbol": "molt_scipy_ndimage_gaussian_filter",
    }

    ops = _frontend_main_ops_for_import_source(
        "from scipy import ndimage\n"
        "mask = 1\n"
        "result = ndimage.gaussian_filter(mask, sigma=1.5)\n",
        module_name="field_solve",
        known_modules={"field_solve", "scipy", "scipy.ndimage"},
        direct_call_modules={"field_solve"},
        stdlib_allowlist=set(),
        native_callable_exports={"scipy.ndimage.gaussian_filter": export},
    )

    assert not any(
        op.get("kind") == "invoke_ffi" and op.get("native_callable_export")
        for op in ops
    )
    # The live attribute is called as a loaded method carrying its keyword
    # names; no call-arguments builder remains (HF-670).
    assert any(
        op.get("kind") == "call_loaded_method" and op.get("keyword_names") == ["sigma"]
        for op in ops
    )
    assert not any(str(op.get("kind", "")).startswith("callargs_") for op in ops)


@pytest.mark.usefixtures("host_syntax_facts")
@pytest.mark.parametrize(
    "name,arguments,abi,keyword",
    [
        ("distance_transform_edt", "mask", "molt.object_call_v1", None),
        ("gaussian_filter", "mask, sigma=1.5", "molt.object_callargs_v1", "sigma"),
        ("maximum_filter", "mask, size=15", "molt.object_callargs_v1", "size"),
        ("minimum_filter", "mask, size=11", "molt.object_callargs_v1", "size"),
        ("label", "mask", "molt.object_call_v1", None),
    ],
)
@pytest.mark.parametrize(
    "import_statement,callee",
    [
        ("from scipy.ndimage import {name}", "{name}"),
        ("import scipy.ndimage as ndi", "ndi.{name}"),
        ("from scipy import ndimage", "ndimage.{name}"),
        ("import scipy.ndimage", "scipy.ndimage.{name}"),
    ],
)
def test_frontend_pact_ndimage_operation_closure_calls_published_callable(
    name: str,
    arguments: str,
    abi: str,
    keyword: str | None,
    import_statement: str,
    callee: str,
) -> None:
    # Each cell tests its admitted binding before any arbitrary Python callback.
    # A prior call may rebind every module global; chaining all twenty calls and
    # requiring static exports after the first silently assumed that away.
    export_name = f"scipy.ndimage.{name}"
    ops = _frontend_main_ops_for_import_source(
        import_statement.format(name=name)
        + "\nmask = 1\n"
        + f"result = {callee.format(name=name)}({arguments})\n",
        module_name="field_solve",
        known_modules={"field_solve", "scipy", "scipy.ndimage"},
        direct_call_modules={"field_solve"},
        stdlib_allowlist=set(),
        native_callable_exports={
            export_name: {
                "module": "scipy.ndimage",
                "name": name,
                "binding": "module_attr",
                "abi": abi,
            }
        },
    )
    assert not any(
        op.get("kind") == "invoke_ffi" and op.get("native_callable_export")
        for op in ops
    )
    # A keyword call carries its names on the call itself (HF-670).
    assert not any(str(op.get("kind", "")).startswith("callargs_") for op in ops)
    assert sum(keyword in (op.get("keyword_names") or ()) for op in ops) == int(
        keyword is not None
    )
    _assert_one_python_call_gives_the_result(ops)
    assert all(
        not (
            op.get("kind") == "call"
            and isinstance(op.get("s_value"), str)
            and op["s_value"].startswith(
                compiled_symbols.module_function_prefix("scipy.ndimage")
            )
        )
        for op in ops
    )


@pytest.mark.usefixtures("host_syntax_facts")
def test_frontend_native_callable_module_attr_export_uses_normal_dispatch() -> None:
    export: dict[str, object] = {
        "module": "scipy.ndimage",
        "name": "distance_transform_edt",
        "binding": "module_attr",
        "abi": "molt.object_call_v1",
    }

    ops = _frontend_main_ops_for_import_source(
        "from scipy.ndimage import distance_transform_edt\n"
        "mask = 1\n"
        "result = distance_transform_edt(mask)\n",
        module_name="field_solve",
        known_modules={"field_solve", "scipy", "scipy.ndimage"},
        direct_call_modules={"field_solve"},
        stdlib_allowlist=set(),
        module_functions={
            "scipy.ndimage": {
                "distance_transform_edt": module_function(
                    "distance_transform_edt",
                    parameter_count=1,
                    unambiguous_symbol=False,
                )
            }
        },
        native_callable_exports={"scipy.ndimage.distance_transform_edt": export},
    )

    assert not any(
        op.get("kind") == "invoke_ffi" and op.get("native_callable_export")
        for op in ops
    )
    assert any(
        op.get("kind") in {"call_bind", "call_func", "call_indirect", "call_guarded"}
        for op in ops
    )
    assert all(
        not (
            op.get("kind") == "call"
            and op.get("s_value") == "py.scipy.ndimage.distance_transform_edt"
        )
        for op in ops
    )


def test_frontend_native_callable_module_attr_rejects_memory_abi() -> None:
    export: dict[str, object] = {
        "module": "scipy.ndimage",
        "name": "distance_transform_edt",
        "binding": "module_attr",
        "abi": "molt.forward_f32_v1",
    }

    with pytest.raises(ValueError, match="module_attr binding cannot use"):
        _frontend_main_ops_for_import_source(
            "from scipy.ndimage import distance_transform_edt\n"
            "mask = 1\n"
            "result = distance_transform_edt(mask)\n",
            module_name="field_solve",
            known_modules={"field_solve", "scipy", "scipy.ndimage"},
            direct_call_modules={"field_solve"},
            stdlib_allowlist=set(),
            module_functions={
                "scipy.ndimage": {
                    "distance_transform_edt": module_function(
                        "distance_transform_edt",
                        parameter_count=1,
                        unambiguous_symbol=False,
                    )
                }
            },
            native_callable_exports={"scipy.ndimage.distance_transform_edt": export},
        )


@pytest.mark.usefixtures("host_syntax_facts")
def test_frontend_native_python_export_without_callable_metadata_uses_object_dispatch() -> (
    None
):
    sources = [
        "from scipy.ndimage import distance_transform_edt\n"
        "mask = 1\n"
        "result = distance_transform_edt(mask)\n",
        "from scipy import ndimage\n"
        "mask = 1\n"
        "result = ndimage.distance_transform_edt(mask)\n",
        "import scipy.ndimage as ndi\n"
        "mask = 1\n"
        "result = ndi.distance_transform_edt(mask)\n",
        "import scipy.ndimage\n"
        "mask = 1\n"
        "result = scipy.ndimage.distance_transform_edt(mask)\n",
    ]

    for source in sources:
        ops = _frontend_main_ops_for_import_source(
            source,
            module_name="field_solve",
            known_modules={"field_solve", "scipy", "scipy.ndimage"},
            direct_call_modules={"field_solve"},
            stdlib_allowlist=set(),
            native_python_exports={"scipy.ndimage.distance_transform_edt"},
        )
        assert not any(op["kind"] == "invoke_ffi" for op in ops)
        invented_symbol = compiled_symbols.module_function_symbol(
            "scipy.ndimage", "distance_transform_edt"
        )
        assert not any(invented_symbol in str(op) for op in ops)
        export_calls = [
            op
            for op in ops
            if op["kind"]
            in {
                "call_bind",
                "call_func",
                "call_indirect",
                "call_guarded",
                "call_loaded_method",
            }
            and op.get("source_line") == 3
        ]
        assert len(export_calls) == 1, "the exported callable must use object dispatch"
        # A method-form load names its callable in `var`.
        producers = {op["out"]: op for op in ops if "out" in op}
        producers.update(
            {op["var"]: op for op in ops if op.get("kind") == "load_method"}
        )
        callee = producers[export_calls[0]["args"][0]]
        assert callee["kind"] not in {"func_ref", "const_str"}, (
            "Python export visibility cannot invent a machine callable"
        )


@pytest.mark.usefixtures("host_syntax_facts")
def test_rebound_native_python_export_calls_replacement_without_abi_metadata() -> None:
    ops = _frontend_main_ops_for_import_source(
        "from scipy.ndimage import distance_transform_edt\n"
        "distance_transform_edt = replacement\n"
        "result = distance_transform_edt(1)\n",
        module_name="field_solve",
        known_modules={"field_solve", "scipy", "scipy.ndimage"},
        direct_call_modules={"field_solve"},
        stdlib_allowlist=set(),
        native_python_exports={"scipy.ndimage.distance_transform_edt"},
    )
    names = {op["out"]: op["s_value"] for op in ops if op["kind"] == "const_str"}
    callees = {
        op["out"]
        for op in ops
        if op["kind"] == "module_get_global"
        and names.get(op["args"][1]) == "distance_transform_edt"
    }
    calls = [op for op in ops if op["kind"] == "call_func" and op["args"][0] in callees]
    assert len(calls) == 1
    assert len(calls[0]["args"]) == 2
    assert not any(op["kind"] == "invoke_ffi" for op in ops)


def test_collect_imports_module_init_scan_skips_function_body_imports() -> None:
    tree = ast.parse(
        "import os\ndef f() -> None:\n    import warnings\nclass C:\n    import re\n"
    )
    full = _source_import_scan._collect_imports(tree)
    module_init = _source_import_scan._collect_imports(
        tree, import_scan_mode="module_init"
    )
    assert "warnings" in full
    assert "re" in full
    assert "warnings" not in module_init
    assert "re" in module_init
    assert "os" in module_init


def test_collect_imports_prunes_type_checking_branches() -> None:
    tree = ast.parse(
        "TYPE_CHECKING = False\n"
        "if TYPE_CHECKING:\n"
        "    import typing\n"
        "    import warnings\n"
        "else:\n"
        "    import os\n"
    )

    for mode in ("full", "module_init"):
        imports = _source_import_scan._collect_imports(
            tree, import_scan_mode=cast(Any, mode)
        )
        assert "os" in imports
        assert "typing" not in imports
        assert "warnings" not in imports


def test_collect_imports_prunes_boolean_static_guard_branches() -> None:
    tree = ast.parse(
        "from typing import TYPE_CHECKING\n"
        "if TYPE_CHECKING or False:\n"
        "    import numpy\n"
        "if not TYPE_CHECKING:\n"
        "    import scipy\n"
        "if False and __import__('pandas'):\n"
        "    import pandas\n"
        "if TYPE_CHECKING is False:\n"
        "    import scipy.ndimage\n"
    )

    imports = set(
        _source_import_scan._collect_imports(
            tree,
            module_name="pkg",
            import_scan_mode="module_init",
        )
    )

    assert "typing" in imports
    assert "numpy" not in imports
    assert "pandas" not in imports
    assert "scipy" in imports
    assert "scipy.ndimage" in imports


def test_collect_imports_prunes_type_checking_alias_branches() -> None:
    tree = ast.parse(
        "from typing import TYPE_CHECKING as TC\n"
        "import typing as typing_alias\n"
        "if TC:\n"
        "    import warnings\n"
        "else:\n"
        "    import os\n"
        "if typing_alias.TYPE_CHECKING:\n"
        "    import re\n"
    )

    for mode in ("full", "module_init"):
        imports = _source_import_scan._collect_imports(
            tree, import_scan_mode=cast(Any, mode)
        )
        assert "os" in imports
        assert "typing" in imports
        assert "typing.TYPE_CHECKING" in imports
        assert "warnings" not in imports
        # Executing os can mutate typing's live module namespace before this
        # later attribute read; the imported TC value was a separate binding.
        assert "re" in imports


def test_collect_imports_type_checking_alias_rebind_stops_pruning() -> None:
    tree = ast.parse(
        "from typing import TYPE_CHECKING as TC\n"
        "TC = dynamic_flag\n"
        "if TC:\n"
        "    import warnings\n"
    )

    imports = _source_import_scan._collect_imports(tree)

    assert "typing" in imports
    assert "typing.TYPE_CHECKING" in imports
    assert "warnings" in imports


@pytest.mark.usefixtures("host_syntax_facts")
def test_collect_imports_resolves_module_constant_via_helper_call() -> None:
    source = (
        "import importlib\n"
        "MODULE_NAME = '_socket'\n"
        "def _probe(module_name):\n"
        "    return importlib.import_module(module_name)\n"
        "_probe(MODULE_NAME)\n"
    )
    tree = ast.parse(source)
    imports = _source_import_scan._collect_imports(
        tree,
        namespace_premise=WHOLE_PROGRAM,
        ast_digest_admission=seeded_admission(source, tree),
    )
    assert "_socket" in imports


@pytest.mark.usefixtures("host_syntax_facts")
def test_collect_imports_module_init_scan_resolves_top_level_helper_call() -> None:
    source = (
        "import importlib\n"
        "MODULE_NAME = '_socket'\n"
        "def _probe(module_name):\n"
        "    return importlib.import_module(module_name)\n"
        "_probe(MODULE_NAME)\n"
    )
    tree = ast.parse(source)
    imports = _source_import_scan._collect_imports(
        tree,
        import_scan_mode="module_init",
        namespace_premise=WHOLE_PROGRAM,
        ast_digest_admission=seeded_admission(source, tree),
    )
    assert "_socket" in imports


@pytest.mark.usefixtures("host_syntax_facts")
def test_collect_imports_resolves_helper_call_nested_in_expression() -> None:
    source = (
        "import importlib\n"
        "MODULE_NAME = '_socket'\n"
        "def _probe(module_name):\n"
        "    return importlib.import_module(module_name)\n"
        "print(_probe(MODULE_NAME))\n"
    )
    tree = ast.parse(source)
    imports = _source_import_scan._collect_imports(
        tree,
        namespace_premise=WHOLE_PROGRAM,
        ast_digest_admission=seeded_admission(source, tree),
    )
    assert "_socket" in imports


def test_collect_imports_resolves_name_argument_for_import_module() -> None:
    tree = ast.parse(
        "import importlib\nTARGET = 'pathlib'\nimportlib.import_module(TARGET)\n"
    )
    imports = _source_import_scan._collect_imports(tree)
    assert "pathlib" in imports


@pytest.mark.usefixtures("host_syntax_facts")
def test_collect_imports_resolves_canonical_importlib_wrapper() -> None:
    source = (
        "from importlib import import_module as canonical_import_module\n"
        "def load(name: str, package: object = None):\n"
        "    return canonical_import_module(name, package)\n"
        "machinery = load('importlib.machinery')\n"
        "util = load('importlib.util')\n"
        "_bootstrap = load('importlib._bootstrap')\n"
        "_bootstrap_external = load('importlib._bootstrap_external')\n"
    )
    tree = ast.parse(source)

    imports = _source_import_scan._collect_imports(
        tree,
        module_name="importlib",
        is_package=True,
        import_scan_mode="module_init",
        namespace_premise=WHOLE_PROGRAM,
        ast_digest_admission=seeded_admission(source, tree),
    )

    assert "importlib.machinery" in imports
    assert "importlib.util" in imports
    assert "importlib._bootstrap" in imports
    assert "importlib._bootstrap_external" in imports


@pytest.mark.usefixtures("host_syntax_facts")
def test_collect_imports_resolves_canonical_relative_importlib_wrapper() -> None:
    source = (
        "from importlib import import_module as canonical_import_module\n"
        "def load(name, package=None):\n"
        "    return canonical_import_module(name, package)\n"
        "value = load('.machinery', package='importlib')\n"
    )
    tree = ast.parse(source)

    imports = _source_import_scan._collect_imports(
        tree,
        module_name="importlib",
        is_package=True,
        import_scan_mode="module_init",
        namespace_premise=WHOLE_PROGRAM,
        ast_digest_admission=seeded_admission(source, tree),
    )

    assert "importlib.machinery" in imports


@pytest.mark.usefixtures("host_syntax_facts")
def test_collect_imports_real_importlib_init_defers_util() -> None:
    from tests.namespace_summary_test_support import (
        collect_imports_for_graph_from_source,
    )
    from tests.test_molt_discovery_syntax import _cpython

    target = _DEFAULT_TARGET_PYTHON_VERSION
    source = cli_module_graph._upstream_lib(target).lib / "importlib" / "__init__.py"
    projection = collect_imports_for_graph_from_source(
        source.read_text(encoding="utf-8"),
        module_name="importlib",
        is_package=True,
        import_scan_mode="module_init",
        target_python=target,
    )
    # A from-import also probes member names like _bootstrap.__import__.
    # Compare the package's direct children at the end of initialization.
    imports = set(projection.imports) | set(
        projection.dynamic_relative_import_candidates
    )
    observed = {name for name in imports if name.rpartition(".")[0] == "importlib"}
    expected = _cpython(
        target,
        "import sys, importlib\n"
        "for name in tuple(sys.modules):\n"
        "    if name.rpartition('.')[0] == 'importlib': print(name)\n",
        "",
        site=False,
    )
    assert observed == set(expected.splitlines())


def test_collect_imports_resolves_aliased_importlib_import_module() -> None:
    tree = ast.parse(
        "import importlib as loader\nTARGET = 'pathlib'\nloader.import_module(TARGET)\n"
    )
    imports = _source_import_scan._collect_imports(tree)
    assert "pathlib" in imports


def test_collect_imports_resolves_from_import_import_module_alias() -> None:
    tree = ast.parse(
        "from importlib import import_module as load_module\n"
        "TARGET = 'pathlib'\n"
        "load_module(TARGET)\n"
    )
    imports = _source_import_scan._collect_imports(tree)
    assert "pathlib" in imports


def test_collect_imports_does_not_resolve_future_importlib_alias() -> None:
    tree = ast.parse(
        "TARGET = 'pathlib'\nloader.import_module(TARGET)\nimport importlib as loader\n"
    )
    imports = _source_import_scan._collect_imports(tree)
    assert "pathlib" not in imports


def test_collect_imports_importlib_rebinding_blocks_static_resolution() -> None:
    tree = ast.parse(
        "import importlib\n"
        "TARGET = 'pathlib'\n"
        "def fake(name):\n"
        "    return None\n"
        "importlib.import_module = fake\n"
        "importlib.import_module(TARGET)\n"
    )
    imports = _source_import_scan._collect_imports(tree)
    assert "pathlib" not in imports


def test_collect_imports_function_local_importlib_alias_does_not_leak() -> None:
    tree = ast.parse(
        "def configure():\n"
        "    import importlib as loader\n"
        "TARGET = 'pathlib'\n"
        "loader.import_module(TARGET)\n"
    )
    imports = _source_import_scan._collect_imports(tree)
    assert "pathlib" not in imports


def test_collect_imports_function_local_rebinding_does_not_poison_module_alias() -> (
    None
):
    tree = ast.parse(
        "import importlib\n"
        "TARGET = 'pathlib'\n"
        "def configure():\n"
        "    importlib.import_module = lambda name: None\n"
        "importlib.import_module(TARGET)\n"
    )
    imports = _source_import_scan._collect_imports(tree)
    assert "pathlib" in imports


def test_collect_imports_resolves_importlib_rhs_before_alias_rebind() -> None:
    tree = ast.parse(
        "import importlib\n"
        "TARGET = 'pathlib'\n"
        "importlib = importlib.import_module(TARGET)\n"
    )
    imports = _source_import_scan._collect_imports(tree)
    assert "pathlib" in imports


def test_collect_static_source_execution_preserves_loader_name_and_path(
    tmp_path: Path,
) -> None:
    target = tmp_path / "runtime_site" / "target.py"
    target.parent.mkdir()
    target.write_text("VALUE = 1\n", encoding="utf-8")
    from importlib.util import spec_from_file_location

    tree = ast.parse(
        "import importlib.util\n"
        f"path = {str(target)!r}\n"
        "importlib.util.spec_from_file_location('loaded_name', path)\n"
    )

    requests = _source_import_scan._collect_static_source_execution_requests(
        tree, is_package=False
    )
    spec = spec_from_file_location("loaded_name", target)
    assert spec is not None and spec.origin is not None
    assert requests == (_StaticSourceExecutionRequest(spec.name, spec.origin),)


def test_cached_json_round_trips_molt_value_and_set() -> None:
    payload = {
        "value": MoltValue(name="v1", type_hint="int"),
        "names": {"alpha", "beta"},
    }

    encoded = json.dumps(payload, default=CACHE_KEYS._json_ir_default)
    decoded = cli_module_cache._decode_cached_json_value(json.loads(encoded))

    assert decoded["value"] == MoltValue(name="v1", type_hint="int")
    assert decoded["names"] == {"alpha", "beta"}


@pytest.mark.parametrize(
    "defect", ["set", "frozenset", "dictionary", "complex", "overflow", "depth"]
)
def test_malformed_cached_values_are_rejected_by_lowering_validator(
    tmp_path: Path, defect: str
) -> None:
    from copy import deepcopy

    if defect in {"set", "frozenset"}:
        tag = "__set__" if defect == "set" else "__frozenset__"
        malformed = json.loads(json.dumps({tag: [[]]}))
        constructor = set if defect == "set" else frozenset
        with pytest.raises(TypeError):
            constructor(malformed[tag])
        expected_error = TypeError
    elif defect == "dictionary":
        malformed = json.loads('{"__dict__":[[[],1]]}')
        with pytest.raises(TypeError):
            dict(malformed["__dict__"])
        expected_error = TypeError
    elif defect == "complex":
        malformed = json.loads('{"__complex__":[[],[]]}')
        with pytest.raises(TypeError):
            complex(*malformed["__complex__"])
        expected_error = TypeError
    elif defect == "overflow":
        malformed = json.loads(json.dumps({"__complex__": [10**400, 0]}))
        with pytest.raises(OverflowError):
            complex(*malformed["__complex__"])
        expected_error = OverflowError
    else:
        # Isolate value-walk exhaustion from the JSON parser's separate limit.
        # This remains a JSON-compatible value even when that parser rejects
        # the same depth earlier on a different supported host Python.
        malformed = 0
        for _ in range(sys.getrecursionlimit() + 100):
            malformed = [malformed]
        with pytest.raises(RecursionError):
            deepcopy(malformed)
        expected_error = RecursionError
    with pytest.raises(ValueError) as rejected:
        cli_module_cache._decode_cached_json_value(malformed)
    assert isinstance(rejected.value.__cause__, expected_error)

    source = tmp_path / "pkg.py"
    source.write_bytes(b"value = 1\n")
    snapshot = cli_module_source.PythonSourceSnapshot.capture(source)
    source_lease = cli_module_source._ModuleSourceLease.path_backed(
        source, snapshot=snapshot
    )
    context_digest = cli_module_cache._module_lowering_context_digest({"module": "pkg"})
    assert context_digest is not None
    lowering = {
        "version": cli_module_cache._MODULE_LOWERING_CACHE_SCHEMA_VERSION,
        "context_digest": context_digest,
        "size": source_lease.source_size,
        "source_sha256": source_lease.source_sha256,
        "source_kind": source_lease.source_kind,
        "result": {
            "body_selection": {"kind": "complete_source", "roots": []},
            "functions": [],
            "function_metadata": {},
        },
    }

    def validate_lowering(
        payload: Mapping[str, object],
    ) -> dict[str, object] | None:
        return cli_module_cache._validate_persisted_module_lowering_payload(
            payload,
            source,
            body_selection=ModuleBodySelection("complete_source"),
            source_lease=source_lease,
            module_name="pkg",
            context_digest=context_digest,
        )

    assert validate_lowering(lowering) == {
        "body_selection": {"kind": "complete_source", "roots": []},
        "functions": [],
        "function_metadata": {},
    }
    assert (
        validate_lowering(
            dict(
                lowering,
                result={
                    "body_selection": {"kind": "complete_source", "roots": []},
                    "functions": [],
                    "function_metadata": {},
                    "extra": malformed,
                },
            )
        )
        is None
    )


@pytest.mark.usefixtures("host_syntax_facts")
def test_collect_imports_resolves_helper_join_dynamic_module_name() -> None:
    source = (
        "import importlib\n"
        "def _module_name(parts):\n"
        "    return ''.join(parts)\n"
        "def _load(parts):\n"
        "    return importlib.import_module(_module_name(parts))\n"
        "_load(('ma', 'th'))\n"
        "_load(('sy', 's'))\n"
    )
    tree = ast.parse(source)
    imports = _source_import_scan._collect_imports(
        tree,
        namespace_premise=WHOLE_PROGRAM,
        ast_digest_admission=seeded_admission(source, tree),
    )
    assert "math" in imports
    assert "sys" in imports


def test_collect_imports_avoids_module_tree_walk_for_invalidated_nested_scan(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    tree = ast.parse(
        "import os\n"
        "import importlib\n"
        "MODULE_NAME = 'warnings'\n"
        "def _probe(module_name):\n"
        "    return importlib.import_module(module_name)\n"
        "_probe(MODULE_NAME)\n"
    )
    from molt.compiler_analysis.python_source_keys import _PythonAstDigestAdmission

    admission = _PythonAstDigestAdmission(tree)
    # Populate immutable lexical facts once before repeated projections.
    _source_import_scan._collect_imports(tree, ast_digest_admission=admission)
    module_tree_walks = 0
    original_walk = ast.walk

    def wrapped_walk(node: ast.AST) -> Iterator[ast.AST]:
        nonlocal module_tree_walks
        if node is tree:
            module_tree_walks += 1
        return original_walk(node)

    monkeypatch.setattr(ast, "walk", wrapped_walk)

    protocol: list[bool] = []
    imports = _source_import_scan._collect_imports(
        tree, ast_digest_admission=admission, _runtime_import_protocol=protocol
    )
    (uses_runtime_import_protocol,) = protocol

    assert module_tree_walks == 0
    assert "os" in imports
    # Executing os can replace MODULE_NAME before its store; releasing that
    # possible prior value can then rewrite the stored literal. Do not promote
    # the spelling to an exact static edge, but retain the dynamic protocol.
    assert "warnings" not in imports
    assert uses_runtime_import_protocol


def test_backend_ir_text_is_compact() -> None:
    text = CACHE_KEYS._backend_ir_text(
        {
            "functions": [
                {
                    "name": "main",
                    "return_abi": "value",
                    "ops": [{"kind": "ret", "args": []}],
                }
            ],
            "profile": {"hash": "abc"},
        }
    )
    assert "\n" not in text
    assert ": " not in text
    assert '"functions"' in text


def test_backend_ir_lease_streams_msgpack_without_json_bytes_helper(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setattr(
        CACHE_KEYS,
        "_backend_ir_bytes",
        lambda *args, **kwargs: (_ for _ in ()).throw(
            AssertionError("backend IR lease must not materialize bytes")
        ),
    )

    artifacts = tmp_path / "artifacts"
    monkeypatch.setenv("MOLT_EXT_ROOT", str(artifacts))
    ir = {
        "functions": [
            {
                "name": "main",
                "return_abi": "value",
                "ops": [{"kind": "ret_void"}],
            }
        ]
    }
    lease_path = BACKEND_EXECUTION._write_backend_ir_lease(
        tmp_path / "project", BackendIrProgram(ir, CACHE_KEYS.FunctionDigests())
    ).path

    assert lease_path.parent == artifacts.resolve() / "tmp" / "backend-ir-leases"
    assert lease_path.suffix == ".msgpack"
    payload = msgpack.unpackb(lease_path.read_bytes(), raw=False)
    assert msgpack.unpackb(payload["function_bodies"][0])["name"] == "main"


def _backend_ir_json_export_fixture() -> dict[Any, Any]:
    ops = [
        {"kind": "const", "out": f"v{index}", "value": index, "args": []}
        for index in range(64)
    ]
    return {
        "functions": [
            {
                "name": f"f{index}",
                "return_abi": "value",
                "params": ("self", "x"),
                "ops": [*ops, {"kind": "ret", "args": [f"v{index}"]}],
            }
            for index in range(3)
        ],
        "profile": {"hash": "abc", "samples": [1.5, float("inf"), None, True]},
        # Integer keys sort and encode as strings, as CPython's json does.
        "by_line": {2: "second", 1: "first"},
        "mixed": [b"\x01", (2, 3), {"members": {"b", "a"}}, [], " "],
        "const_bytes": b"\x00\xff",
        "const_complex": complex(1.0, -2.0),
        "ellipsis": ...,
        "pair": (1, "x"),
        "doc": 'é "\\',
        "empty": [],
        "none": None,
    }


def _prior_backend_ir_json_export_text(ir: Mapping[str, Any]) -> str:
    # Independent JSON export oracle: CPython's Python encoder, with the
    # canonical sorted keys that cache records require.
    buffer = io.StringIO()
    json.dump(
        ir,
        buffer,
        sort_keys=True,
        separators=(",", ":"),
        default=CACHE_KEYS._json_ir_default,
    )
    return buffer.getvalue()


def test_backend_ir_json_export_refuses_mixed_key_types() -> None:
    # Sorted keys have no order between int and str: refuse, never guess.
    ir = {"profile": {"hash": "abc", 1: []}}
    with pytest.raises(TypeError):
        CACHE_KEYS._write_backend_ir_text(io.StringIO(), ir)
    with pytest.raises(TypeError):
        CACHE_KEYS._backend_ir_text(ir)


def test_backend_ir_json_export_bytes_match_compact_json() -> None:
    ir = _backend_ir_json_export_fixture()
    expected = _prior_backend_ir_json_export_text(ir)

    buffer = io.StringIO()
    CACHE_KEYS._write_backend_ir_text(buffer, ir)

    assert buffer.getvalue().encode("ascii") == expected.encode("ascii")
    assert CACHE_KEYS._backend_ir_text(ir) == expected


def test_backend_ir_json_export_writes_one_c_encoded_element_at_a_time(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    ir = _backend_ir_json_export_fixture()
    expected = _prior_backend_ir_json_export_text(ir)
    encode = json.JSONEncoder(
        separators=(",", ":"), default=CACHE_KEYS._json_ir_default
    ).encode
    elements = [
        item
        for value in ir.values()
        for item in (value if isinstance(value, list) else [value])
    ]
    largest_element = max(len(encode(element)) for element in elements)
    monkeypatch.setattr(
        json.encoder,
        "_make_iterencode",
        lambda *args, **kwargs: (_ for _ in ()).throw(
            AssertionError("backend IR JSON export must use the C JSON encoder")
        ),
    )
    writes: list[str] = []

    class _RecordingHandle:
        def write(self, text: str) -> int:
            writes.append(text)
            return len(text)

    CACHE_KEYS._write_backend_ir_text(_RecordingHandle(), ir)

    assert "".join(writes) == expected
    # One element's text at a time: never the whole document, never per token.
    assert max(map(len, writes)) == largest_element < len(expected)
    assert len(writes) <= 2 + 5 * len(ir) + 2 * len(elements)


@pytest.mark.parametrize(
    "ir",
    [types.MappingProxyType({"functions": []}), {1: []}],
    ids=["non-dict-document", "non-str-top-level-key"],
)
def test_backend_ir_json_export_rejects_non_object_documents(ir: object) -> None:
    assert isinstance(ir, Mapping)
    with pytest.raises(TypeError):
        CACHE_KEYS._write_backend_ir_text(io.StringIO(), ir)


def test_link_fingerprint_reuses_inputs_digest_when_unchanged(tmp_path: Path) -> None:
    stub = tmp_path / "main_stub.c"
    obj = tmp_path / "output.o"
    runtime = tmp_path / "libmolt_runtime.a"
    stub.write_text("int main(void) { return 0; }\n", encoding="utf-8")
    obj.write_bytes(b"\x7fELFobject")
    runtime.write_bytes(b"archive")

    fingerprint = cli_link_fingerprints._link_fingerprint(
        project_root=tmp_path,
        inputs=[stub, obj, runtime],
        link_cmd=["clang", str(stub), str(obj), str(runtime), "-o", "app"],
    )
    assert fingerprint is not None

    reused = cli_link_fingerprints._link_fingerprint(
        project_root=tmp_path,
        inputs=[stub, obj, runtime],
        link_cmd=["clang", str(stub), str(obj), str(runtime), "-o", "app"],
        stored_fingerprint=fingerprint,
    )
    assert reused == fingerprint


def test_link_fingerprint_changes_when_link_command_changes(tmp_path: Path) -> None:
    stub = tmp_path / "main_stub.c"
    obj = tmp_path / "output.o"
    runtime = tmp_path / "libmolt_runtime.a"
    stub.write_text("int main(void) { return 0; }\n", encoding="utf-8")
    obj.write_bytes(b"\x7fELFobject")
    runtime.write_bytes(b"archive")

    first = cli_link_fingerprints._link_fingerprint(
        project_root=tmp_path,
        inputs=[stub, obj, runtime],
        link_cmd=["clang", str(stub), str(obj), str(runtime), "-o", "app"],
    )
    second = cli_link_fingerprints._link_fingerprint(
        project_root=tmp_path,
        inputs=[stub, obj, runtime],
        link_cmd=[
            "clang",
            "-fuse-ld=lld",
            str(stub),
            str(obj),
            str(runtime),
            "-o",
            "app",
        ],
    )
    assert first is not None
    assert second is not None
    assert first["hash"] != second["hash"]


def test_link_fingerprint_changes_when_role_specific_linker_identity_changes(
    tmp_path: Path,
) -> None:
    obj = tmp_path / "output.o"
    obj.write_bytes(b"object")
    command = ["clang", str(obj), "-fuse-ld=lld", "-o", "app"]
    first = cli_link_fingerprints._link_fingerprint(
        project_root=tmp_path,
        inputs=[obj],
        link_cmd=command,
        tool_facts=(
            {
                "role": "linker",
                "resolved": True,
                "path": "/llvm/bin/ld.lld",
                "version": "LLD 22.1.8",
                "sha256": "a" * 64,
            },
        ),
    )
    second = cli_link_fingerprints._link_fingerprint(
        project_root=tmp_path,
        inputs=[obj],
        link_cmd=command,
        tool_facts=(
            {
                "role": "linker",
                "resolved": True,
                "path": "/llvm/bin/ld.lld",
                "version": "LLD 22.1.8",
                "sha256": "b" * 64,
            },
        ),
        stored_fingerprint=first,
    )

    assert first is not None and second is not None
    assert first["hash"] != second["hash"]


def test_split_link_fingerprint_tracks_deploy_runtime_content(tmp_path: Path) -> None:
    app = tmp_path / "output.wasm"
    reloc_runtime = tmp_path / "molt_runtime_reloc.wasm"
    deploy_runtime = tmp_path / "molt_runtime.wasm"
    app.write_bytes(b"app")
    reloc_runtime.write_bytes(b"reloc")
    deploy_runtime.write_bytes(b"deploy-v1")
    command = [
        "wasm_link.py",
        "--runtime",
        str(reloc_runtime),
        "--runtime-shared",
        str(deploy_runtime),
    ]

    first = cli_link_fingerprints._link_fingerprint(
        project_root=tmp_path,
        inputs=[app, reloc_runtime, deploy_runtime],
        link_cmd=command,
    )
    deploy_runtime.write_bytes(b"deploy-v2")
    second = cli_link_fingerprints._link_fingerprint(
        project_root=tmp_path,
        inputs=[app, reloc_runtime, deploy_runtime],
        link_cmd=command,
        stored_fingerprint=first,
    )

    assert first is not None
    assert second is not None
    assert first["hash"] != second["hash"]


def test_link_receipt_failure_preserves_previous_output(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    output = tmp_path / "app"
    output.write_bytes(b"previous output")
    from molt import artifact_publication

    candidate = artifact_publication.staged_output_path(output)
    candidate.write_bytes(b"linked output")

    def raise_metadata_write(*args: object, **kwargs: object) -> Never:
        raise OSError("state volume read-only")

    monkeypatch.setattr(
        cli_link_fingerprints,
        "encode_exact",
        raise_metadata_write,
    )

    request = cli_link_fingerprints.FinalLinkReceiptRequest.from_fingerprint(
        tmp_path / "state" / "link.json",
        {
            "hash": "a" * 64,
            "rustc": None,
            "inputs_digest": None,
            "meta_digest": None,
        },
    )
    with pytest.raises(OSError, match="state volume read-only"):
        cli_link_fingerprints.publish_link_outputs(
            {"binary": (candidate, output)}, receipt=request
        )
    assert output.read_bytes() == b"previous output"
    assert candidate.read_bytes() == b"linked output"


def _write_shared_stdlib_test_contract(stdlib_obj: Path, cache_key: str) -> str:
    manifest = cli_backend_cache._shared_stdlib_manifest(
        cache_key=cache_key,
        target_triple=None,
        fingerprints=CACHE_KEYS.ObjectCacheFingerprints("test", "tooling"),
    )
    assert manifest is not None
    cli_backend_cache._stdlib_object_key_sidecar_path(stdlib_obj).write_text(
        f"{cache_key}\n", encoding="utf-8"
    )
    cli_backend_cache._stdlib_object_manifest_sidecar_path(stdlib_obj).write_text(
        manifest, encoding="utf-8"
    )
    cli_backend_cache._stdlib_object_partition_manifest_sidecar_path(
        stdlib_obj
    ).write_text(
        '{"body_hash":"test","function_count":1,"functions":["pyinit.sys"],"schema":"stdlib-partition-v3"}',
        encoding="utf-8",
    )
    cli_backend_cache._stdlib_object_digest_sidecar_path(stdlib_obj).write_text(
        molt_file_hashing._sha256_file(stdlib_obj) + "\n", encoding="utf-8"
    )
    return manifest


def test_prepare_native_link_includes_stdlib_object_in_link_fingerprint_inputs(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    output_obj = tmp_path / "output.o"
    output_obj.write_bytes(b"\x7fELFobject")
    runtime_lib = tmp_path / "libmolt_runtime.a"
    write_test_static_archive(runtime_lib, payload=b"archive")
    runtime_build_identity = write_test_native_link_manifest(runtime_lib)
    output_binary = tmp_path / "app"
    stdlib_obj = tmp_path / "stdlib.a"
    stdlib_obj.write_bytes(
        static_archive_bytes(
            native_relocatable_object(
                symbols=(compiled_execution_symbol("pyinit.sys"),)
            )
        )
    )
    stdlib_manifest = _write_shared_stdlib_test_contract(stdlib_obj, "stdlib-key")
    captured_inputs: list[Path] = []
    artifacts_root = tmp_path / "artifacts"
    artifacts_root.mkdir()

    def fake_link_fingerprint(
        *,
        project_root: Path,
        inputs: list[Path],
        link_cmd: list[str],
        tool_facts: Sequence[Mapping[str, object]] = (),
        stored_fingerprint: dict[str, object] | None = None,
        runtime_binding: NativeRuntimeCodegenBinding | None = None,
    ) -> dict[str, str | None]:
        del project_root, link_cmd, tool_facts, stored_fingerprint, runtime_binding
        captured_inputs[:] = inputs
        return {"hash": "fingerprint", "rustc": None, "inputs_digest": None}

    monkeypatch.setattr(
        cli_link_fingerprints, "_link_fingerprint", fake_link_fingerprint
    )
    prepared, error = cli_link_pipeline._prepare_native_link(
        output_artifact=output_obj,
        resolved_capability_policy=CapabilityManifest().resolve(),
        artifacts_root=artifacts_root,
        json_output=False,
        output_binary=output_binary,
        runtime_codegen_binding=native_codegen_binding(
            runtime_lib, runtime_build_identity
        ),
        target=resolve_native_target_spec(None),
        sysroot_path=None,
        profile="dev",
        project_root=tmp_path,
        diagnostics_enabled=False,
        phase_starts={},
        link_timeout=None,
        warnings=[],
        stdlib_obj_path=stdlib_obj,
        stdlib_object_cache_key="stdlib-key",
        stdlib_object_manifest=stdlib_manifest,
        source_digests=bytes(20),
    )

    assert error is None
    assert prepared is not None
    staged_stdlib = artifacts_root / "shared-stdlib-link" / stdlib_obj.name
    assert captured_inputs == [
        tmp_path / "artifacts" / "main_stub.c",
        output_obj,
        runtime_lib,
        stdlib_obj,
    ]
    assert not staged_stdlib.exists()


def test_prepare_native_link_rehashes_when_stdlib_object_contents_change(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    output_obj = tmp_path / "output.o"
    output_obj.write_bytes(b"\x7fELFobject")
    runtime_lib = tmp_path / "libmolt_runtime.a"
    write_test_static_archive(runtime_lib, payload=b"archive")
    runtime_build_identity = write_test_native_link_manifest(runtime_lib)
    output_binary = tmp_path / "app"
    stdlib_obj = tmp_path / "stdlib.a"
    stdlib_obj.write_bytes(
        static_archive_bytes(
            native_relocatable_object(
                symbols=(compiled_execution_symbol("pyinit.sys"),)
            )
        )
    )
    stdlib_manifest = _write_shared_stdlib_test_contract(stdlib_obj, "stdlib-key")
    artifacts_root = tmp_path / "artifacts"
    artifacts_root.mkdir()

    monkeypatch.setattr(
        cli_link_fingerprints, "_read_link_fingerprint", lambda path: None
    )
    monkeypatch.setattr(
        cli_link_pipeline,
        "_run_native_link_command",
        lambda **kwargs: subprocess.CompletedProcess(kwargs["link_cmd"], 0, "", ""),
    )

    first, first_error = cli_link_pipeline._prepare_native_link(
        output_artifact=output_obj,
        resolved_capability_policy=CapabilityManifest().resolve(),
        artifacts_root=artifacts_root,
        json_output=False,
        output_binary=output_binary,
        runtime_codegen_binding=native_codegen_binding(
            runtime_lib, runtime_build_identity
        ),
        target=resolve_native_target_spec(None),
        sysroot_path=None,
        profile="dev",
        project_root=tmp_path,
        diagnostics_enabled=False,
        phase_starts={},
        link_timeout=None,
        warnings=[],
        stdlib_obj_path=stdlib_obj,
        stdlib_object_cache_key="stdlib-key",
        stdlib_object_manifest=stdlib_manifest,
        source_digests=bytes(20),
    )
    assert first_error is None
    assert first is not None

    stdlib_obj.write_bytes(
        static_archive_bytes(
            native_relocatable_object(
                symbols=(
                    compiled_execution_symbol("pyinit.sys"),
                    compiled_execution_symbol("molt_second_generation"),
                )
            )
        )
    )
    _write_shared_stdlib_test_contract(stdlib_obj, "stdlib-key")

    second, second_error = cli_link_pipeline._prepare_native_link(
        output_artifact=output_obj,
        resolved_capability_policy=CapabilityManifest().resolve(),
        artifacts_root=artifacts_root,
        json_output=False,
        output_binary=output_binary,
        runtime_codegen_binding=native_codegen_binding(
            runtime_lib, runtime_build_identity
        ),
        target=resolve_native_target_spec(None),
        sysroot_path=None,
        profile="dev",
        project_root=tmp_path,
        diagnostics_enabled=False,
        phase_starts={},
        link_timeout=None,
        warnings=[],
        stdlib_obj_path=stdlib_obj,
        stdlib_object_cache_key="stdlib-key",
        stdlib_object_manifest=stdlib_manifest,
        source_digests=bytes(20),
    )
    assert second_error is None
    assert second is not None
    assert first.link_fingerprint["hash"] != second.link_fingerprint["hash"]


def test_prepare_native_link_uses_owned_stdlib_object_for_link_command(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    output_obj = tmp_path / "output.o"
    output_obj.write_bytes(b"\x7fELFobject")
    runtime_lib = tmp_path / "libmolt_runtime.a"
    write_test_static_archive(runtime_lib, payload=b"archive")
    runtime_build_identity = write_test_native_link_manifest(runtime_lib)
    output_binary = tmp_path / "app"
    stdlib_obj = tmp_path / "stdlib.a"
    stdlib_obj.write_bytes(
        static_archive_bytes(
            native_relocatable_object(
                symbols=(compiled_execution_symbol("pyinit.sys"),)
            )
        )
    )
    stdlib_manifest = _write_shared_stdlib_test_contract(stdlib_obj, "stdlib-key")
    artifacts_root = tmp_path / "artifacts"
    artifacts_root.mkdir()
    captured_link_cmd: list[str] = []

    monkeypatch.setattr(
        cli_link_fingerprints, "_read_link_fingerprint", lambda path: None
    )

    def fake_run_native_link_command(
        *,
        link_cmd: list[str],
        json_output: bool,
        link_timeout: float | None,
    ) -> subprocess.CompletedProcess[str]:
        del json_output, link_timeout
        captured_link_cmd[:] = link_cmd
        return subprocess.CompletedProcess(link_cmd, 0, "", "")

    monkeypatch.setattr(
        cli_link_pipeline, "_run_native_link_command", fake_run_native_link_command
    )

    prepared, error = cli_link_pipeline._prepare_native_link(
        output_artifact=output_obj,
        resolved_capability_policy=CapabilityManifest().resolve(),
        artifacts_root=artifacts_root,
        json_output=False,
        output_binary=output_binary,
        runtime_codegen_binding=native_codegen_binding(
            runtime_lib, runtime_build_identity
        ),
        target=resolve_native_target_spec(None),
        sysroot_path=None,
        profile="dev",
        project_root=tmp_path,
        diagnostics_enabled=False,
        phase_starts={},
        link_timeout=None,
        warnings=[],
        stdlib_obj_path=stdlib_obj,
        stdlib_object_cache_key="stdlib-key",
        stdlib_object_manifest=stdlib_manifest,
        source_digests=bytes(20),
    )

    assert error is None
    assert prepared is not None
    staged_stdlib = artifacts_root / "shared-stdlib-link" / stdlib_obj.name
    from molt.cli.native_link_plan import whole_archive_link_arguments
    from molt.compilation_target import resolve_link_dialect

    forced_stdlib = list(
        whole_archive_link_arguments(
            str(stdlib_obj), dialect=resolve_link_dialect(None)
        )
    )
    assert any(
        captured_link_cmd[index : index + len(forced_stdlib)] == forced_stdlib
        for index in range(len(captured_link_cmd))
    )
    # The executed link writes only the private stage. The published path may
    # appear once, as the name Apple ld signs that stage as.
    assert captured_link_cmd[captured_link_cmd.index("-o") + 1] == str(
        prepared.link_output
    )
    signed_as = (
        [captured_link_cmd.index("-final_output") + 2]
        if "-final_output" in captured_link_cmd
        else []
    )
    assert [
        index
        for index, argument in enumerate(captured_link_cmd)
        if argument == str(output_binary)
    ] == signed_as
    assert str(output_binary) in prepared.link_cmd
    assert not staged_stdlib.exists()


def test_stage_external_native_artifacts_prunes_extension_shim_candidates(
    native_archives: NativeArchiveFixtureCatalog,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    external_root, artifact_path, _manifest_path = _write_external_native_package(
        tmp_path,
        native_archives=native_archives,
        shim_source="value = 911\n",
    )
    monkeypatch.setenv("MOLT_EXTERNAL_STATIC_PACKAGES", "nativepkg")
    policy, error = cli_external_native._resolve_import_admission_policy(
        external_module_roots=(external_root,),
        program_module_roots=(),
        json_output=False,
    )
    assert error is None
    assert policy is not None
    plan, plan_errors = resolve_native_artifact_plan(
        external_module_roots=(external_root,),
        admitted_packages=policy.admitted_external_packages,
        target=None,
    )
    assert plan_errors == []
    assert plan is not None
    artifacts_root = tmp_path / "artifacts"
    artifacts_root.mkdir()
    runtime_root = artifacts_root / "external_static_packages" / plan.digest()
    stale_shim = runtime_root / "nativepkg" / "_native.a.molt.py"
    stale_shim.parent.mkdir(parents=True, exist_ok=True)
    stale_shim.write_text("stale facade\n", encoding="utf-8")

    staged_once = (
        cli_external_native._stage_external_package_native_artifacts_for_build(
            plan,
            artifacts_root=artifacts_root,
        )
    )

    assert artifact_path.with_name("_native.a.molt.py").is_file()
    assert len(staged_once) == 1
    assert not stale_shim.exists()
    assert stale_shim not in staged_once[0].staged_support_paths


def test_prepare_native_link_stages_external_native_artifacts_for_runtime_custody(
    native_archives: NativeArchiveFixtureCatalog,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    external_root, artifact_path, manifest_path = _write_external_native_package(
        tmp_path,
        native_archives=native_archives,
        shim_source="value = 911\n",
    )
    monkeypatch.setenv("MOLT_EXTERNAL_STATIC_PACKAGES", "nativepkg")
    policy, policy_error = cli_external_native._resolve_import_admission_policy(
        external_module_roots=(external_root,),
        program_module_roots=(),
        json_output=False,
    )
    assert policy_error is None
    assert policy is not None
    plan, plan_errors = resolve_native_artifact_plan(
        external_module_roots=(external_root,),
        admitted_packages=policy.admitted_external_packages,
        target=None,
    )
    assert plan_errors == []
    assert plan is not None
    output_obj = tmp_path / "output.o"
    output_obj.write_bytes(b"\x7fELFobject")
    runtime_lib = tmp_path / "libmolt_runtime.a"
    write_test_static_archive(runtime_lib, payload=b"archive")
    runtime_build_identity = write_test_native_link_manifest(runtime_lib)
    output_binary = tmp_path / "app"
    artifacts_root = tmp_path / "artifacts"
    artifacts_root.mkdir()
    captured_inputs: list[Path] = []
    captured_link_cmd: list[str] = []

    def fake_link_fingerprint(
        *,
        project_root: Path,
        inputs: list[Path],
        link_cmd: list[str],
        tool_facts: Sequence[Mapping[str, object]] = (),
        stored_fingerprint: dict[str, object] | None = None,
        runtime_binding: NativeRuntimeCodegenBinding | None = None,
    ) -> dict[str, str | None]:
        del project_root, link_cmd, tool_facts, stored_fingerprint, runtime_binding
        captured_inputs[:] = inputs
        return {"hash": "fingerprint", "rustc": None, "inputs_digest": None}

    def fake_run_native_link_command(
        *,
        link_cmd: list[str],
        json_output: bool,
        link_timeout: float | None,
    ) -> subprocess.CompletedProcess[str]:
        del json_output, link_timeout
        captured_link_cmd[:] = link_cmd
        return subprocess.CompletedProcess(link_cmd, 0, "", "")

    monkeypatch.setattr(
        cli_link_fingerprints, "_link_fingerprint", fake_link_fingerprint
    )
    monkeypatch.setattr(
        cli_link_fingerprints, "_read_link_fingerprint", lambda path: None
    )
    monkeypatch.setattr(
        cli_link_pipeline, "_run_native_link_command", fake_run_native_link_command
    )

    prepared, error = cli_link_pipeline._prepare_native_link(
        output_artifact=output_obj,
        resolved_capability_policy=CapabilityManifest().resolve(),
        artifacts_root=artifacts_root,
        json_output=False,
        output_binary=output_binary,
        runtime_codegen_binding=native_codegen_binding(
            runtime_lib, runtime_build_identity
        ),
        target=resolve_native_target_spec(None),
        sysroot_path=None,
        profile="dev",
        project_root=tmp_path,
        diagnostics_enabled=False,
        phase_starts={},
        link_timeout=None,
        warnings=[],
        native_artifact_plan=plan,
        source_digests=bytes(20),
    )

    assert error is None
    assert prepared is not None
    assert len(prepared.external_native_artifacts) == 1
    staged = prepared.external_native_artifacts[0]
    expected_runtime_root = artifacts_root / "external_static_packages" / plan.digest()
    assert staged.runtime_root == expected_runtime_root
    assert staged.staged_path == expected_runtime_root / "nativepkg" / "_native.a"
    assert (
        staged.staged_manifest_path
        == expected_runtime_root / "nativepkg" / "extension_manifest.json"
    )
    staged_init = expected_runtime_root / "nativepkg" / "__init__.py"
    staged_shim = expected_runtime_root / "nativepkg" / "_native.a.molt.py"
    assert staged.staged_path.read_bytes() == artifact_path.read_bytes()
    assert json.loads(staged.staged_manifest_path.read_text(encoding="utf-8")) == (
        json.loads(manifest_path.read_text(encoding="utf-8"))
    )
    assert staged_init.read_text(encoding="utf-8").startswith(
        "import nativepkg._native"
    )
    assert not staged_shim.exists()
    assert staged.staged_path in captured_inputs
    assert staged.staged_manifest_path in captured_inputs
    assert staged_init in captured_inputs
    assert staged_shim not in captured_inputs
    stub_content = prepared.stub_path.read_text(encoding="utf-8")
    assert json.dumps(str(expected_runtime_root.resolve())) in stub_content
    native_main_start = stub_content.index("int main")
    assert stub_content.index(
        "molt_set_runtime_module_roots();", native_main_start
    ) < stub_content.index("molt_runtime_init();", native_main_start)
    staged_archive = str(staged.staged_path.resolve())
    if sys.platform == "win32":
        assert f"/WHOLEARCHIVE:{staged_archive}" in captured_link_cmd
    elif sys.platform == "darwin":
        position = captured_link_cmd.index(staged_archive)
        assert captured_link_cmd[position - 3 : position] == [
            "-Xlinker",
            "-force_load",
            "-Xlinker",
        ]
    else:
        assert staged_archive in captured_link_cmd
    assert str(staged.staged_manifest_path) not in captured_link_cmd


def test_render_native_main_stub_embeds_runtime_module_roots_before_init(
    tmp_path: Path,
) -> None:
    runtime_root = tmp_path / "artifacts" / "external_static_packages" / "digest"

    stub_content = cli_native_main_stub._render_native_main_stub(
        resolved_capability_policy=CapabilityManifest().resolve(),
        runtime_module_roots=(runtime_root,),
        source_digests=bytes(20),
    )

    assert "static void molt_set_runtime_module_roots()" in stub_content
    assert json.dumps(str(runtime_root.resolve())) in stub_content
    assert 'getenv("MOLT_MODULE_ROOTS")' in stub_content
    assert 'setenv("MOLT_MODULE_ROOTS", roots, 1)' in stub_content
    native_main_start = stub_content.index("int main")
    assert stub_content.index(
        "molt_set_runtime_module_roots();", native_main_start
    ) < stub_content.index("molt_runtime_init();", native_main_start)


# The name is older than the digests: the stub once registered the sources themselves.
def test_render_native_main_stub_registers_compiled_sources_before_init() -> None:
    # Tracebacks show a line of the program's own source without `fs.read` only
    # for the bytes that the build compiled; the stub carries their digests.
    digests = bytes(range(256))[:52]
    stub_content = cli_native_main_stub._render_native_main_stub(
        resolved_capability_policy=CapabilityManifest().resolve(),
        source_digests=digests,
    )

    array = stub_content[stub_content.index("molt_module_source_digests[] = {") :]
    array = array[array.index("{") + 1 : array.index("};")]
    assert bytes(int(byte) for byte in re.findall(r"\d+", array)) == digests
    for entry in ("int main", "int wmain"):
        start = stub_content.index(entry)
        assert stub_content.index(
            "molt_module_ready, molt_module_source_digests);", start
        ) < stub_content.index("molt_runtime_init();", start)


def test_prepare_native_link_rejects_external_native_artifact_checksum_drift(
    native_archives: NativeArchiveFixtureCatalog,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    external_root, artifact_path, _manifest_path = _write_external_native_package(
        tmp_path,
        native_archives=native_archives,
    )
    monkeypatch.setenv("MOLT_EXTERNAL_STATIC_PACKAGES", "nativepkg")
    policy, policy_error = cli_external_native._resolve_import_admission_policy(
        external_module_roots=(external_root,),
        program_module_roots=(),
        json_output=False,
    )
    assert policy_error is None
    assert policy is not None
    plan, plan_errors = resolve_native_artifact_plan(
        external_module_roots=(external_root,),
        admitted_packages=policy.admitted_external_packages,
        target=None,
    )
    assert plan_errors == []
    assert plan is not None
    artifact_path.write_bytes(b"mutated-after-validation")
    output_obj = tmp_path / "output.o"
    output_obj.write_bytes(b"\x7fELFobject")
    runtime_lib = tmp_path / "libmolt_runtime.a"
    write_test_static_archive(runtime_lib, payload=b"archive")
    artifacts_root = tmp_path / "artifacts"
    artifacts_root.mkdir()

    prepared, error = cli_link_pipeline._prepare_native_link(
        output_artifact=output_obj,
        resolved_capability_policy=CapabilityManifest().resolve(),
        artifacts_root=artifacts_root,
        json_output=False,
        output_binary=tmp_path / "app",
        runtime_codegen_binding=native_codegen_binding(
            runtime_lib, RUNTIME_BUILD_IDENTITY
        ),
        target=resolve_native_target_spec(None),
        sysroot_path=None,
        profile="dev",
        project_root=tmp_path,
        diagnostics_enabled=False,
        phase_starts={},
        link_timeout=None,
        warnings=[],
        native_artifact_plan=plan,
        source_digests=bytes(20),
    )

    assert prepared is None
    assert error == 2
    stderr = capsys.readouterr().err
    assert "Failed to stage external native artifacts" in stderr
    assert "checksum changed before staging" in stderr
    staged_path = (
        artifacts_root
        / "external_static_packages"
        / plan.digest()
        / "nativepkg"
        / "_native.a"
    )
    assert not staged_path.exists()


def test_build_native_link_success_data_reports_external_native_artifacts(
    tmp_path: Path,
) -> None:
    runtime_root = tmp_path / "artifacts" / "external_static_packages" / "digest"
    staged = cli_models._StagedExternalPackageNativeArtifact(
        package="nativepkg",
        module="nativepkg._native",
        runtime_root=runtime_root,
        source_path=tmp_path / "site" / "nativepkg" / "_native.a",
        source_manifest_path=(
            tmp_path / "site" / "nativepkg" / "extension_manifest.json"
        ),
        staged_path=runtime_root / "nativepkg" / "_native.a",
        staged_manifest_path=runtime_root / "nativepkg" / "extension_manifest.json",
        staged_support_paths=(runtime_root / "nativepkg" / "_native.a.molt.py",),
        extension_sha256="e" * 64,
        manifest_sha256="m" * 64,
        capabilities=("module.extension.exec",),
        abi_tag="molt_abi1",
        target_triple="x86_64-unknown-linux-gnu",
        platform_tag="x86_64_unknown_linux_gnu",
        runtime_linkage="static_link",
        artifact_kind="static_archive",
        link_requirements=SourceExtensionLinkRequirements("x86_64-unknown-linux-gnu"),
    )

    data = cli_build_results._build_native_link_success_data(
        target=admit_target("native"),
        target_triple=None,
        source_path=tmp_path / "demo.py",
        output_binary=tmp_path / "app",
        deterministic=False,
        trusted=False,
        resolved_capability_policy=CapabilityManifest().resolve(),
        capabilities_source=None,
        sysroot_path=None,
        cache_info={},
        emit_mode="bin",
        profile="dev",
        native_arch_perf_enabled=False,
        output_obj=tmp_path / "output.o",
        stub_path=tmp_path / "main_stub.c",
        runtime_lib=tmp_path / "libmolt_runtime.a",
        link_skipped=False,
        external_native_artifacts=(staged,),
    )

    assert data["artifacts"]["external_static_packages_root"] == str(runtime_root)
    assert data["artifacts"]["external_native_artifact_0"] == str(staged.staged_path)
    assert data["artifacts"]["external_native_artifact_0_manifest"] == str(
        staged.staged_manifest_path
    )
    assert data["external_native_artifacts"] == [staged.json_payload()]


@pytest.fixture
def no_cargo_native_link_deps(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr(
        NATIVE_LINK_COMMAND,
        "_collect_cargo_native_link_deps",
        lambda _runtime_lib, **_kwargs: SimpleNamespace(flags=(), verify=lambda: None),
    )


def test_build_native_link_plan_does_not_read_ambient_stdlib_env(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    no_cargo_native_link_deps: None,
) -> None:
    output_obj = tmp_path / "output.o"
    stub_path = tmp_path / "main_stub.c"
    runtime_lib = tmp_path / "libmolt_runtime.a"
    output_binary = tmp_path / "app"
    ambient_stdlib = tmp_path / "ambient.stdlib.o"
    output_obj.write_bytes(b"\x7fELFobject")
    stub_path.write_text("int main(void) { return 0; }\n", encoding="utf-8")
    write_test_static_archive(runtime_lib, payload=b"archive")
    ambient_stdlib.write_bytes(b"stdlib")

    monkeypatch.setenv("CC", "clang")
    monkeypatch.setenv("MOLT_STDLIB_OBJ", str(ambient_stdlib))

    link_plan = NATIVE_LINK_COMMAND._build_native_link_plan(
        output_obj=output_obj,
        stub_path=stub_path,
        runtime_lib=runtime_lib,
        output_binary=output_binary,
        target=resolve_native_target_spec(None),
        sysroot_path=None,
        profile="dev",
        runtime_build_identity=RUNTIME_BUILD_IDENTITY,
        stdlib_obj_path=None,
    )

    assert str(ambient_stdlib) not in link_plan.command


def test_linux_release_link_omits_safe_icf_without_capable_linker(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    no_cargo_native_link_deps: None,
) -> None:
    output_obj = tmp_path / "output.o"
    stub_path = tmp_path / "main_stub.c"
    runtime_lib = tmp_path / "libmolt_runtime.a"
    output_binary = tmp_path / "app"
    output_obj.write_bytes(b"\x7fELFobject")
    stub_path.write_text("int main(void) { return 0; }\n", encoding="utf-8")
    write_test_static_archive(runtime_lib, payload=b"archive")
    clang = tmp_path / "clang"
    clang.write_bytes(b"tool")

    monkeypatch.setenv("CC", str(clang))
    monkeypatch.setattr(
        NATIVE_LINK_COMMAND, "llvm_named_tool_candidates", lambda *_names, **_kwargs: ()
    )
    monkeypatch.setattr(
        NATIVE_LINK_COMMAND, "llvm_linker_candidates", lambda *_args, **_kwargs: ()
    )

    link_plan = NATIVE_LINK_COMMAND._build_native_link_plan(
        output_obj=output_obj,
        stub_path=stub_path,
        runtime_lib=runtime_lib,
        output_binary=output_binary,
        target=resolve_native_target_spec(None, host_platform="linux"),
        sysroot_path=None,
        profile="release",
        runtime_build_identity=RUNTIME_BUILD_IDENTITY,
        stdlib_obj_path=None,
        host_platform="linux",
    )

    assert link_plan.linker_hint is None
    assert "-Wl,--icf=safe" not in link_plan.command


def test_linux_link_places_source_extension_archives_in_runtime_group(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    no_cargo_native_link_deps: None,
) -> None:
    output_obj = tmp_path / "output.o"
    stub_path = tmp_path / "main_stub.c"
    runtime_lib = tmp_path / "libmolt_runtime.a"
    output_binary = tmp_path / "app"
    output_obj.write_bytes(b"\x7fELFobject")
    stub_path.write_text("int main(void) { return 0; }\n", encoding="utf-8")
    write_test_static_archive(runtime_lib, payload=b"archive")
    extension_archive = tmp_path / "libextension.a"
    extension_archive.write_bytes(b"extension")
    clang = tmp_path / "clang"
    clang.write_bytes(b"tool")

    monkeypatch.setenv("CC", str(clang))
    monkeypatch.setattr(
        NATIVE_LINK_COMMAND, "llvm_named_tool_candidates", lambda *_names, **_kwargs: ()
    )

    link_plan = NATIVE_LINK_COMMAND._build_native_link_plan(
        output_obj=output_obj,
        stub_path=stub_path,
        runtime_lib=runtime_lib,
        output_binary=output_binary,
        target=resolve_native_target_spec(
            None, host_platform="linux", host_arch="x86_64"
        ),
        sysroot_path=None,
        profile="release",
        runtime_build_identity=RUNTIME_BUILD_IDENTITY,
        stdlib_obj_path=None,
        external_link_requirements=(
            SourceExtensionLinkRequirements(
                "x86_64-unknown-linux-gnu",
                items=(
                    source_extension_link_file(
                        extension_archive,
                        loading=SourceExtensionLinkLoadingPolicy.ALL_MEMBERS,
                    ),
                ),
                retained_symbols=("PyInit_extension",),
            ),
        ),
        host_platform="linux",
    )

    start = link_plan.command.index("-Wl,--start-group")
    end = link_plan.command.index("-Wl,--end-group")
    assert (
        start
        < link_plan.command.index(str(extension_archive.resolve()))
        < link_plan.command.index(str(runtime_lib))
        < end
    )
    assert "--whole-archive" in link_plan.command[start:end]
    assert "-Wl,--undefined=PyInit_extension" in link_plan.command
    assert "-Wl,--export-dynamic" not in link_plan.command
    assert not (tmp_path / ".molt_version.ver").exists()
    version_text = link_plan.sidecars[0].content.decode("utf-8")
    assert "molt_*" not in version_text
    assert "_Py_NoneStruct; Py_None;" in version_text


def test_darwin_link_force_loads_each_source_extension_archive_without_runtime_exports(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    no_cargo_native_link_deps: None,
) -> None:
    output_obj = tmp_path / "output.o"
    stub_path = tmp_path / "main_stub.c"
    runtime_lib = tmp_path / "libmolt_runtime.a"
    output_binary = tmp_path / "app"
    output_obj.write_bytes(b"Mach-O object")
    stub_path.write_text("int main(void) { return 0; }\n", encoding="utf-8")
    write_test_static_archive(runtime_lib, payload=b"archive")
    extension_archives = (
        tmp_path / "libextension_core.a",
        tmp_path / "libextension_helpers.a",
    )
    for archive in extension_archives:
        archive.write_bytes(b"extension")
    # An explicit SDK needs no Darwin selector, so this plan runs on any host.
    sdk = write_test_darwin_sdk(tmp_path / "SDK")
    monkeypatch.setenv("SDKROOT", str(sdk))
    monkeypatch.delenv("DEVELOPER_DIR", raising=False)

    monkeypatch.setenv("CC", "clang")
    monkeypatch.setattr(
        NATIVE_LINK_COMMAND, "llvm_named_tool_candidates", lambda *_names, **_kwargs: ()
    )

    # Explicit extension frameworks stay loaded under dylib dead stripping.
    external_link_arguments = ("-Wl,-needed_framework,Accelerate",)
    external_link_requirements = (
        SourceExtensionLinkRequirements(
            "aarch64-apple-darwin",
            items=(
                *(
                    source_extension_link_file(
                        archive, loading=SourceExtensionLinkLoadingPolicy.ALL_MEMBERS
                    )
                    for archive in extension_archives
                ),
                SourceExtensionLinkProvider(
                    SourceExtensionLinkProviderKind.FRAMEWORK,
                    "Accelerate",
                ),
            ),
        ),
    )
    link_plan = NATIVE_LINK_COMMAND._build_native_link_plan(
        output_obj=output_obj,
        stub_path=stub_path,
        runtime_lib=runtime_lib,
        output_binary=output_binary,
        target=resolve_native_target_spec(
            None, host_platform="darwin", host_arch="arm64"
        ),
        sysroot_path=None,
        profile="release",
        runtime_build_identity=RUNTIME_BUILD_IDENTITY,
        stdlib_obj_path=None,
        external_link_requirements=external_link_requirements,
        host_platform="darwin",
    )

    force_load_arguments = tuple(
        argument
        for archive in extension_archives
        for argument in ("-Xlinker", "-force_load", "-Xlinker", str(archive.resolve()))
    )
    start = link_plan.command.index(str(extension_archives[0].resolve())) - 3
    expected_link_arguments = (
        *force_load_arguments,
        *external_link_arguments,
        str(runtime_lib),
    )
    assert link_plan.command[start : start + len(expected_link_arguments)] == (
        expected_link_arguments
    )
    assert link_plan.command.count(str(runtime_lib)) == 1
    assert link_plan.command[link_plan.command.index("-isysroot") + 1] == str(
        sdk.resolve()
    )
    assert not any("export_dynamic" in argument for argument in link_plan.command)
    assert not (tmp_path / ".molt_exports.exp").exists()
    assert link_plan.sidecars[0].content == b"_main\n"


def test_linux_release_link_selects_lld_without_icf_for_fn_identity(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    no_cargo_native_link_deps: None,
) -> None:
    output_obj = tmp_path / "output.o"
    stub_path = tmp_path / "main_stub.c"
    runtime_lib = tmp_path / "libmolt_runtime.a"
    output_binary = tmp_path / "app"
    output_obj.write_bytes(b"\x7fELFobject")
    stub_path.write_text("int main(void) { return 0; }\n", encoding="utf-8")
    write_test_static_archive(runtime_lib, payload=b"archive")
    clang = tmp_path / "clang"
    clang.write_bytes(b"tool")

    monkeypatch.setenv("CC", str(clang))
    monkeypatch.setattr(
        NATIVE_LINK_COMMAND, "llvm_named_tool_candidates", lambda *_args, **_kwargs: ()
    )
    monkeypatch.setattr(
        NATIVE_LINK_COMMAND,
        "llvm_linker_candidates",
        lambda *_args, **_kwargs: (Path("/usr/bin/ld.lld"),),
    )

    link_plan = NATIVE_LINK_COMMAND._build_native_link_plan(
        output_obj=output_obj,
        stub_path=stub_path,
        runtime_lib=runtime_lib,
        output_binary=output_binary,
        target=resolve_native_target_spec(None, host_platform="linux"),
        sysroot_path=None,
        profile="release",
        runtime_build_identity=RUNTIME_BUILD_IDENTITY,
        stdlib_obj_path=None,
        host_platform="linux",
    )

    assert link_plan.linker_hint == "lld"
    assert "-fuse-ld=lld" in link_plan.command
    assert "-Wl,--icf=none" in link_plan.command


def test_windows_link_omits_icf_for_fn_identity(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    no_cargo_native_link_deps: None,
) -> None:
    output_obj = tmp_path / "output.obj"
    stub_path = tmp_path / "main_stub.c"
    runtime_lib = tmp_path / "molt_runtime.lib"
    output_binary = tmp_path / "app.exe"
    output_obj.write_bytes(b"COFFobject")
    stub_path.write_text("int main(void) { return 0; }\n", encoding="utf-8")
    write_test_static_archive(runtime_lib, payload=b"archive")

    monkeypatch.setenv("CC", "clang")
    monkeypatch.setattr(
        NATIVE_LINK_COMMAND, "llvm_named_tool_candidates", lambda *_names, **_kwargs: ()
    )

    link_plan = NATIVE_LINK_COMMAND._build_native_link_plan(
        output_obj=output_obj,
        stub_path=stub_path,
        runtime_lib=runtime_lib,
        output_binary=output_binary,
        target=resolve_native_target_spec(None, host_platform="win32"),
        sysroot_path=None,
        profile="release",
        runtime_build_identity=RUNTIME_BUILD_IDENTITY,
        stdlib_obj_path=None,
        host_platform="win32",
    )

    assert "-Wl,/OPT:REF" in link_plan.command
    assert "-Wl,/OPT:NOICF" in link_plan.command
    assert not any(argument.startswith("-l") for argument in link_plan.command)


def test_windows_link_force_loads_source_extension_archives_without_wildcard_exports(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    no_cargo_native_link_deps: None,
) -> None:
    output_obj = tmp_path / "output.obj"
    stub_path = tmp_path / "main_stub.c"
    runtime_lib = tmp_path / "molt_runtime.lib"
    output_binary = tmp_path / "app.exe"
    output_obj.write_bytes(b"COFFobject")
    stub_path.write_text("int main(void) { return 0; }\n", encoding="utf-8")
    write_test_static_archive(runtime_lib, payload=b"archive")
    extension_archive = tmp_path / "extension.lib"
    extension_archive.write_bytes(b"extension")

    monkeypatch.setenv("CC", "clang")
    monkeypatch.setattr(
        NATIVE_LINK_COMMAND, "llvm_named_tool_candidates", lambda *_names, **_kwargs: ()
    )
    link_plan = NATIVE_LINK_COMMAND._build_native_link_plan(
        output_obj=output_obj,
        stub_path=stub_path,
        runtime_lib=runtime_lib,
        output_binary=output_binary,
        target=resolve_native_target_spec(
            None, host_platform="win32", host_arch="x86_64"
        ),
        sysroot_path=None,
        profile="release",
        runtime_build_identity=RUNTIME_BUILD_IDENTITY,
        stdlib_obj_path=None,
        external_link_requirements=(
            SourceExtensionLinkRequirements(
                "x86_64-pc-windows-msvc",
                items=(
                    source_extension_link_file(
                        extension_archive,
                        loading=SourceExtensionLinkLoadingPolicy.ALL_MEMBERS,
                    ),
                ),
                retained_symbols=("PyInit_extension",),
            ),
        ),
        host_platform="win32",
    )

    assert f"/WHOLEARCHIVE:{extension_archive.resolve()}" in link_plan.command
    assert "-Wl,/INCLUDE:PyInit_extension" in link_plan.command
    def_path = tmp_path / ".molt_exports.def"
    assert f"/DEF:{def_path}" in link_plan.command
    assert not def_path.exists()
    assert link_plan.sidecars[0].content.decode("utf-8") == (
        "EXPORTS\n"
        "_Py_NoneStruct=Py_None\n"
        "_Py_NotImplementedStruct=Py_NotImplementedSentinel\n"
        "_Py_EllipsisObject=Py_EllipsisObject\n"
    )


def test_windows_gnu_link_uses_gnu_system_lib_flags(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    no_cargo_native_link_deps: None,
) -> None:
    output_obj = tmp_path / "output.obj"
    stub_path = tmp_path / "main_stub.c"
    runtime_lib = tmp_path / "molt_runtime.lib"
    output_binary = tmp_path / "app.exe"
    output_obj.write_bytes(b"COFFobject")
    stub_path.write_text("int main(void) { return 0; }\n", encoding="utf-8")
    write_test_static_archive(runtime_lib, payload=b"archive")

    monkeypatch.setattr(
        NATIVE_LINK_COMMAND,
        "llvm_named_tool_candidates",
        lambda *names, **_kwargs: (Path("zig"),) if "zig" in names else (),
    )

    link_plan = NATIVE_LINK_COMMAND._build_native_link_plan(
        output_obj=output_obj,
        stub_path=stub_path,
        runtime_lib=runtime_lib,
        output_binary=output_binary,
        target=resolve_native_target_spec("x86_64-pc-windows-gnu"),
        sysroot_path=None,
        profile="release",
        runtime_build_identity=RUNTIME_BUILD_IDENTITY,
        stdlib_obj_path=None,
    )

    assert link_plan.normalized_target == "x86_64-windows-gnu"
    assert not any(argument.startswith("-l") for argument in link_plan.command)


def test_windows_native_object_output_rejects_archive_masquerading_as_object(
    tmp_path: Path,
) -> None:
    output_obj = tmp_path / "out.obj"
    output_obj.write_bytes(b"!<arch>\n")
    artifact, failure = cli_link_pipeline._prepare_native_object_artifact(
        output_artifact=output_obj,
        stdlib_obj_path=None,
        json_output=True,
        target=resolve_native_target_spec("x86_64-pc-windows-msvc"),
    )
    assert artifact is None
    assert failure is not None
    assert output_obj.read_bytes() == b"!<arch>\n"


_PAYLOAD_KEY_FINGERPRINTS = CACHE_KEYS.ObjectCacheFingerprints(
    compiler="compiler-fixture", tooling="tooling-fixture"
)


def _payload_digest_cache_key(
    payload_digest: str,
    *,
    target: str,
    target_triple: str | None,
    variant: str,
    schema_version: str,
) -> str:
    suffix = target_triple or target
    if variant:
        suffix = f"{suffix}:{variant}"
    digest = hashlib.sha256()
    digest.update(b"payload-digest-v1")
    digest.update(b"|")
    digest.update(payload_digest.encode("utf-8"))
    digest.update(b"|")
    digest.update(suffix.encode("utf-8"))
    digest.update(b"|")
    digest.update(b"compiler-fixture")
    digest.update(b"|")
    digest.update(b"tooling-fixture")
    digest.update(b"|")
    digest.update(schema_version.encode("utf-8"))
    return digest.hexdigest()


def test_cache_keys_use_payload_digest_authority() -> None:
    ir = {
        "functions": [
            {"name": "zeta", "ops": []},
            {"name": "alpha", "ops": []},
        ],
        "profile": {"hash": "abc"},
        "runtime_feedback": {"hot_functions": ["alpha"]},
    }
    module_payload_ir = CACHE_KEYS._cache_ir_payload_ir(ir)
    backend_payload_ir = CACHE_KEYS._cache_backend_payload_ir(ir)
    module_text = json.dumps(
        module_payload_ir,
        sort_keys=True,
        separators=(",", ":"),
        default=CACHE_KEYS._json_ir_default,
    )
    backend_text = json.dumps(
        backend_payload_ir,
        sort_keys=True,
        separators=(",", ":"),
        default=CACHE_KEYS._json_ir_default,
    )
    assert module_text.index('"name":"alpha"') < module_text.index('"name":"zeta"')
    assert backend_text.index('"name":"alpha"') < backend_text.index('"name":"zeta"')
    assert '"top_level_extras_digest"' in backend_text
    module_payload_digest = CACHE_KEYS._cache_payload_digest(module_payload_ir)
    backend_payload_digest = CACHE_KEYS._cache_payload_digest(backend_payload_ir)
    assert CACHE_KEYS._cache_key(
        ir,
        admit_target("native"),
        None,
        "variant",
        fingerprints=_PAYLOAD_KEY_FINGERPRINTS,
    ) == _payload_digest_cache_key(
        module_payload_digest,
        target="native",
        target_triple=None,
        variant="variant",
        schema_version=CACHE_KEYS._CACHE_KEY_SCHEMA_VERSION,
    )
    assert CACHE_KEYS._function_cache_key(
        ir,
        admit_target("native"),
        None,
        "variant",
        fingerprints=_PAYLOAD_KEY_FINGERPRINTS,
    ) == _payload_digest_cache_key(
        backend_payload_digest,
        target="native",
        target_triple=None,
        variant="variant",
        schema_version=CACHE_KEYS._FUNCTION_CACHE_KEY_SCHEMA_VERSION,
    )


def test_frontend_parallel_layer_result_take_releases_result_map() -> None:
    layer_state = cli_frontend_parallel._fresh_frontend_parallel_layer_state()
    result = {"ok": True, "functions": [{"name": "pkg__module", "ops": []}]}
    layer_state.results["pkg"] = result

    assert (
        cli_frontend_parallel._take_frontend_parallel_layer_result(layer_state, "pkg")
        is result
    )
    assert "pkg" not in layer_state.results
    assert (
        cli_frontend_parallel._take_frontend_parallel_layer_result(layer_state, "pkg")
        is None
    )


def test_shared_module_resolution_cache_canonicalizes_absolute_alias_once(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    target = tmp_path / "target.py"
    target.write_text("VALUE = 1\n", encoding="utf-8")
    path = tmp_path / "module.py"
    try:
        path.symlink_to(target)
    except OSError as exc:
        pytest.skip(f"symlinks unavailable: {exc}")
    cache = cli_module_resolution._ModuleResolutionCache()
    original_resolve = Path.resolve
    calls = 0

    def wrapped_resolve(self: Path, *args: object, **kwargs: object) -> Path:
        nonlocal calls
        calls += 1
        return original_resolve(self, *args, **kwargs)

    monkeypatch.setattr(
        Path, "resolve", current_thread_only(wrapped_resolve, original_resolve)
    )
    assert cache.resolved_path(path) == target
    first_calls = calls
    assert first_calls > 0
    assert cache.resolved_path(path) == target
    assert calls == first_calls


def test_shared_module_resolution_cache_resolves_relative_paths(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.chdir(tmp_path)
    rel_path = Path("pkg") / "module.py"
    rel_path.parent.mkdir()
    rel_path.write_text("VALUE = 1\n", encoding="utf-8")
    resolved_path = rel_path.resolve()
    cache = cli_module_resolution._ModuleResolutionCache()
    original_resolve = Path.resolve
    calls = 0

    def wrapped_resolve(self: Path, *args: object, **kwargs: object) -> Path:
        nonlocal calls
        calls += 1
        return original_resolve(self, *args, **kwargs)

    monkeypatch.setattr(
        Path, "resolve", current_thread_only(wrapped_resolve, original_resolve)
    )
    assert cache.resolved_path(rel_path) == resolved_path
    first_calls = calls
    assert first_calls > 0
    assert cache.resolved_path(rel_path) == resolved_path
    assert calls == first_calls


def test_source_content_sha256_reuses_persistent_hash_after_process_cache_clear(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    module_path = tmp_path / "pkg" / "mod.py"
    module_path.parent.mkdir()
    module_path.write_text("VALUE = 1\n", encoding="utf-8")
    monkeypatch.setenv("MOLT_CACHE", str(tmp_path / "cache"))
    _clear_molt_home_caches()
    real_sha256_file = cli_module_source._sha256_file
    hash_calls = 0

    def counting_sha256_file(path: Path) -> str:
        nonlocal hash_calls
        hash_calls += 1
        return real_sha256_file(path)

    monkeypatch.setattr(cli_module_source, "_sha256_file", counting_sha256_file)

    first_hash = cli_module_source._source_content_sha256(module_path)
    assert first_hash is not None
    assert hash_calls == 1

    cli_module_source._source_content_sha256_cached.cache_clear()
    second_hash = cli_module_source._source_content_sha256(module_path)

    assert second_hash == first_hash
    stat = module_path.stat()
    stat_identity_is_strong = cli_module_source._source_hash_stat_identity_is_strong(
        ctime_ns=stat.st_ctime_ns,
        inode=stat.st_ino,
    )
    assert hash_calls == (1 if stat_identity_is_strong else 2)


def test_source_content_sha256_rehashes_preserved_mtime_content_change(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    module_path = tmp_path / "pkg" / "mod.py"
    module_path.parent.mkdir()
    module_path.write_text("VALUE = 1\n", encoding="utf-8")
    original = module_path.stat()
    monkeypatch.setenv("MOLT_CACHE", str(tmp_path / "cache"))
    _clear_molt_home_caches()
    real_sha256_file = cli_module_source._sha256_file
    hash_calls = 0

    def counting_sha256_file(path: Path) -> str:
        nonlocal hash_calls
        hash_calls += 1
        return real_sha256_file(path)

    monkeypatch.setattr(cli_module_source, "_sha256_file", counting_sha256_file)

    first_hash = cli_module_source._source_content_sha256(module_path)
    assert first_hash is not None
    assert hash_calls == 1

    _rewrite_preserving_mtime(module_path, "VALUE = 2\n", original)
    cli_module_source._source_content_sha256_cached.cache_clear()
    second_hash = cli_module_source._source_content_sha256(module_path)

    assert second_hash is not None
    assert second_hash != first_hash
    assert hash_calls == 2


def test_source_hash_cache_ignores_device_renumbering(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    if os.name == "nt":
        pytest.skip("Windows source hashes always read content")
    source = tmp_path / "source.py"
    content = b"VALUE = 1\n"
    source.write_bytes(content)
    metadata = source.stat()
    fields = list(metadata)
    fields[stat.ST_DEV] += 6
    renumbered = os.stat_result(
        fields,
        {
            "st_atime_ns": metadata.st_atime_ns,
            "st_mtime_ns": metadata.st_mtime_ns,
            "st_ctime_ns": metadata.st_ctime_ns,
        },
    )
    cache = tmp_path / "cache"
    monkeypatch.setenv("MOLT_CACHE", str(cache))
    _clear_molt_home_caches()
    hash_file = cli_module_source._sha256_file
    calls = []

    def counted(path: Path) -> str:
        calls.append(path)
        return hash_file(path)

    monkeypatch.setattr(cli_module_source, "_sha256_file", counted)
    first = cli_module_source._source_content_sha256(source, metadata)
    cli_module_source._source_content_sha256_cached.cache_clear()
    assert cli_module_source._source_content_sha256(source, renumbered) == first
    assert first == hashlib.sha256(content).hexdigest()
    assert calls == [source]
    (row,) = (cache / "source_hash_cache" / "v3").rglob("*.json")
    payload = json.loads(row.read_text(encoding="utf-8"))
    assert not {"device", "volume", "file_id"}.intersection(payload)


@pytest.mark.parametrize("field", ["ctime", "mode"])
def test_source_hash_cache_rehashes_suspicious_or_changed_metadata(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, field: str
) -> None:
    source = tmp_path / "source.py"
    source.write_bytes(b"VALUE = 1\n")
    original = source.stat()
    monkeypatch.setenv("MOLT_CACHE", str(tmp_path / "cache"))
    _clear_molt_home_caches()
    hash_file = cli_module_source._sha256_file
    calls = []

    def counted(path: Path) -> str:
        calls.append(path)
        return hash_file(path)

    monkeypatch.setattr(cli_module_source, "_sha256_file", counted)
    first = cli_module_source._source_content_sha256(source, original)
    cli_module_source._source_content_sha256_cached.cache_clear()
    values = list(original)
    if field == "mode":
        values[stat.ST_MODE] = original.st_mode ^ stat.S_IWUSR
    changed = os.stat_result(
        values,
        {
            "st_atime_ns": original.st_atime_ns,
            "st_mtime_ns": original.st_mtime_ns,
            "st_ctime_ns": 0 if field == "ctime" else original.st_ctime_ns,
        },
    )
    assert cli_module_source._source_content_sha256(source, changed) == first
    assert calls == [source, source]


def test_resolved_artifact_hash_key_is_cached(tmp_path: Path) -> None:
    artifact = tmp_path / "dist" / "output.o"
    ARTIFACT_STATE._resolved_artifact_hash_key.cache_clear()

    first = ARTIFACT_STATE._resolved_artifact_hash_key(str(artifact))
    second = ARTIFACT_STATE._resolved_artifact_hash_key(str(artifact))

    info = ARTIFACT_STATE._resolved_artifact_hash_key.cache_info()
    assert first == second
    assert info.hits >= 1
    assert info.currsize >= 1


def test_backend_source_memo_follows_compiler_across_application_state(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    artifact = tmp_path / "dist" / "backend"
    monkeypatch.setenv("MOLT_EXT_ROOT", os.fspath(tmp_path / "shared"))
    monkeypatch.setenv("MOLT_CACHE", os.fspath(tmp_path / "left" / "cache"))
    monkeypatch.setenv("MOLT_BUILD_STATE_DIR", os.fspath(tmp_path / "left" / "state"))
    ARTIFACT_STATE._resolved_artifact_hash_key.cache_clear()

    calls = 0
    original = ARTIFACT_STATE._resolved_artifact_hash_key

    def wrapped(path_str: str) -> str:
        nonlocal calls
        calls += 1
        return original(path_str)

    monkeypatch.setattr(
        ARTIFACT_STATE,
        "_resolved_artifact_hash_key",
        wrapped,
        raising=True,
    )

    first = cli_backend_binary._backend_fingerprint_path(tmp_path, artifact, "dev-fast")
    monkeypatch.setenv("MOLT_CACHE", os.fspath(tmp_path / "right" / "cache"))
    monkeypatch.setenv("MOLT_BUILD_STATE_DIR", os.fspath(tmp_path / "right" / "state"))
    second = cli_backend_binary._backend_fingerprint_path(
        tmp_path, artifact, "dev-fast"
    )

    info = original.cache_info()
    assert first == second
    assert calls == 1
    assert info.currsize >= 1
    assert first.is_relative_to(tmp_path / "shared")
    assert (
        cli_backend_binary._backend_fingerprint_path(
            tmp_path / "other-compiler", artifact, "dev-fast"
        )
        != first
    )


def test_artifact_state_path_is_cached(tmp_path: Path) -> None:
    artifact = tmp_path / "dist" / "output.o"
    ARTIFACT_STATE._artifact_state_path_cached.cache_clear()

    first = ARTIFACT_STATE._artifact_state_path(
        tmp_path,
        artifact,
        subdir="backend_fingerprints",
        stem_suffix="dev-fast",
        extension="fingerprint",
    )
    second = ARTIFACT_STATE._artifact_state_path(
        tmp_path,
        artifact,
        subdir="backend_fingerprints",
        stem_suffix="dev-fast",
        extension="fingerprint",
    )

    info = ARTIFACT_STATE._artifact_state_path_cached.cache_info()
    assert first == second
    assert info.hits >= 1
    assert info.currsize >= 1


def test_artifact_sync_state_path_uses_cached_artifact_state_path(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    artifact = tmp_path / "dist" / "output.o"
    ARTIFACT_STATE._artifact_state_path_cached.cache_clear()

    calls = 0
    original = ARTIFACT_STATE._artifact_state_path_cached

    def wrapped(
        build_state_root_str: str,
        artifact_path_str: str,
        artifact_name: str,
        subdir: str,
        stem_suffix: str,
        extension: str,
    ) -> Path:
        nonlocal calls
        calls += 1
        return original(
            build_state_root_str,
            artifact_path_str,
            artifact_name,
            subdir,
            stem_suffix,
            extension,
        )

    monkeypatch.setattr(
        ARTIFACT_STATE,
        "_artifact_state_path_cached",
        wrapped,
        raising=True,
    )

    first = cli_artifact_sync._artifact_sync_state_path(tmp_path, artifact)
    second = cli_artifact_sync._artifact_sync_state_path(tmp_path, artifact)

    info = original.cache_info()
    assert first == second
    assert calls == 2
    assert info.hits >= 1


@pytest.mark.usefixtures("developer_host_context")
def test_cargo_target_root_resolves_a_relative_override_against_the_cwd(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setenv("CARGO_TARGET_DIR", "external-target")
    monkeypatch.chdir(tmp_path)

    assert RUNTIME_PATHS._cargo_target_root(tmp_path / "project") == (
        Path.cwd() / "external-target"
    )


@pytest.mark.usefixtures("developer_host_context")
def test_cargo_target_root_uses_canonical_session_subdir_when_unset(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setenv("MOLT_SESSION_ID", "alpha/session:beta")

    target_root = RUNTIME_PATHS._cargo_target_root(tmp_path)

    assert (
        target_root
        == tmp_path / "target" / "sessions" / "alpha_session_b-575cb2aec94ffa27"
    )


@pytest.mark.usefixtures("developer_host_context")
def test_build_state_root_is_cached(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    RUNTIME_PATHS._build_state_root_cached.cache_clear()
    monkeypatch.delenv("MOLT_BUILD_STATE_DIR", raising=False)
    monkeypatch.setenv("CARGO_TARGET_DIR", "external-target")
    monkeypatch.chdir(tmp_path)

    first = RUNTIME_PATHS._build_state_root(tmp_path)
    second = RUNTIME_PATHS._build_state_root(tmp_path)

    info = RUNTIME_PATHS._build_state_root_cached.cache_info()
    expected = Path.cwd() / "external-target" / ".molt_state"
    assert first == second == expected
    assert info.hits >= 1
    assert info.currsize >= 1


@pytest.mark.usefixtures("developer_host_context")
def test_build_state_root_uses_canonical_session_target_when_unset(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.delenv("MOLT_BUILD_STATE_DIR", raising=False)
    monkeypatch.setenv("MOLT_SESSION_ID", "alpha/session:beta")

    state_root = RUNTIME_PATHS._build_state_root(tmp_path)

    assert state_root == (
        tmp_path
        / "target"
        / "sessions"
        / "alpha_session_b-575cb2aec94ffa27"
        / ".molt_state"
    )


@pytest.mark.usefixtures("developer_host_context")
def test_build_state_root_cache_tracks_session_id(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.delenv("MOLT_BUILD_STATE_DIR", raising=False)

    monkeypatch.setenv("MOLT_SESSION_ID", "alpha-session")
    alpha = RUNTIME_PATHS._build_state_root(tmp_path)

    monkeypatch.setenv("MOLT_SESSION_ID", "beta-session")
    beta = RUNTIME_PATHS._build_state_root(tmp_path)

    assert alpha == tmp_path / "target" / "sessions" / "alpha-session" / ".molt_state"
    assert beta == tmp_path / "target" / "sessions" / "beta-session" / ".molt_state"
    assert alpha != beta


@pytest.mark.parametrize("cargo_target", [None, "", "   "])
def test_backend_daemon_empty_cargo_target_uses_shared_default(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, cargo_target: str | None
) -> None:
    from molt.backend_daemon_custody import backend_daemon_root_from_env
    from molt.build_state_layout import build_state_root
    from molt.dx import checkout_component

    project = tmp_path / "repo"
    artifact = tmp_path / "canonical"
    monkeypatch.chdir(tmp_path)
    env = {"MOLT_EXT_ROOT": str(artifact)}
    if cargo_target is not None:
        env["CARGO_TARGET_DIR"] = cargo_target
    target = artifact / "target" / "checkouts" / checkout_component(project)
    expected = build_state_root(
        project_root=project, cargo_target=target, environment=env
    )
    assert (
        backend_daemon_root_from_env(env, project_root=project)
        == expected / "backend_daemon"
    )


def test_build_state_root_uses_override_relative_to_project_root(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    RUNTIME_PATHS._build_state_root_cached.cache_clear()
    monkeypatch.setenv("MOLT_BUILD_STATE_DIR", "state-dir")
    other = tmp_path / "other"
    other.mkdir()
    monkeypatch.chdir(other)

    state_root = RUNTIME_PATHS._build_state_root(tmp_path)

    assert state_root == (tmp_path / "state-dir")


@pytest.mark.usefixtures("developer_host_context")
def test_lock_check_cache_path_lives_in_the_project_cargo_target(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setenv("CARGO_TARGET_DIR", "external-target")
    monkeypatch.chdir(tmp_path)

    assert LOCKFILES._lock_check_cache_path(tmp_path, "cargo") == (
        Path.cwd() / "external-target" / "lock_checks" / "cargo.json"
    )

    monkeypatch.delenv("CARGO_TARGET_DIR")
    monkeypatch.setenv("MOLT_SESSION_ID", "lock-lane")
    assert LOCKFILES._lock_check_cache_path(tmp_path, "uv") == (
        tmp_path / "target" / "sessions" / "lock-lane" / "lock_checks" / "uv.json"
    )


def test_write_lock_check_cache_uses_unique_atomic_temp_sibling(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    path = LOCKFILES._lock_check_cache_path(tmp_path, "uv")
    original_replace = ATOMIC_IO.file_publication.durable_replace
    replaced_sources: list[Path] = []

    def record_replace(src: object, dst: object) -> None:
        assert Path(dst) == path
        replaced_sources.append(Path(src))
        original_replace(src, dst)

    monkeypatch.setattr(ATOMIC_IO.file_publication, "durable_replace", record_replace)

    inputs = {"uv.lock": {"size": 1, "mtime_ns": 2}}
    LOCKFILES._write_lock_check_cache(tmp_path, "uv", inputs)
    LOCKFILES._write_lock_check_cache(tmp_path, "uv", inputs)

    assert len(replaced_sources) == 2
    assert replaced_sources[0] != replaced_sources[1]
    assert all(
        source.parent == path.parent and source.name.endswith(".tmp")
        for source in replaced_sources
    )
    assert LOCKFILES._is_lock_check_cache_valid(tmp_path, "uv", inputs)
    assert not path.with_suffix(path.suffix + ".tmp").exists()
    assert list(path.parent.glob(".*.tmp")) == []


def test_validate_shared_stdlib_cache_contract_ignores_runtime_mtime_for_retention(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    project_root = tmp_path / "project"
    project_root.mkdir()
    (project_root / "Cargo.toml").write_text("[workspace]\n", encoding="utf-8")
    stdlib_object = tmp_path / "stdlib_shared.o"
    stdlib_object.write_text("stdlib", encoding="utf-8")
    explicit_runtime = tmp_path / "explicit-target" / "release" / "libmolt_runtime.a"
    explicit_runtime.parent.mkdir(parents=True)
    explicit_runtime.write_text("runtime", encoding="utf-8")
    removed: list[Path] = []

    monkeypatch.setenv("MOLT_SESSION_ID", "alpha/session:beta")
    monkeypatch.setenv("CARGO_TARGET_DIR", str(tmp_path / "explicit-target"))
    monkeypatch.setattr(
        cli_backend_cache,
        "_remove_shared_stdlib_cache_artifacts",
        lambda path: removed.append(path),
    )
    _set_stale_mtime(stdlib_object, ns_offset=2_000_000_000)
    _set_stale_mtime(explicit_runtime, ns_offset=3_000_000_000)

    cli_backend_cache._validate_shared_stdlib_cache_contract(
        stdlib_object, project_root
    )

    assert removed == []
    assert stdlib_object.exists()


def test_clean_delegates_to_canonical_artifact_cleanup(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setattr(cli_maintenance, "compiler_source_root", lambda: tmp_path)
    monkeypatch.setattr(
        cli_maintenance,
        "_require_molt_root",
        lambda _root, _json_output, _command: None,
    )
    cleanup_tool = tmp_path / "tools" / "artifact_cleanup.py"
    cleanup_tool.parent.mkdir(parents=True)
    cleanup_tool.write_text("# test cleanup tool marker\n", encoding="utf-8")
    calls: list[list[str]] = []

    class FakeArtifactCleanup:
        @staticmethod
        def main(argv: list[str]) -> int:
            calls.append(list(argv))
            return 0

    monkeypatch.setitem(
        cli_maintenance.clean.__globals__,
        "_load_artifact_cleanup_module",
        lambda _root: FakeArtifactCleanup,
    )

    exit_code = cli_maintenance.clean(
        json_output=True,
        verbose=True,
        apply=True,
        kill_processes=True,
        extra_paths=["tmp/custom-cache/"],
        list_paths=True,
    )

    assert exit_code == 0
    assert calls == [
        [
            "--repo-root",
            str(tmp_path),
            "--apply",
            "--kill-processes",
            "--list-paths",
            "--json",
            "--verbose",
            "--extra-path",
            "tmp/custom-cache/",
        ]
    ]


def test_clean_defaults_to_canonical_dry_run(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setattr(cli_maintenance, "compiler_source_root", lambda: tmp_path)
    monkeypatch.setattr(
        cli_maintenance,
        "_require_molt_root",
        lambda _root, _json_output, _command: None,
    )
    cleanup_tool = tmp_path / "tools" / "artifact_cleanup.py"
    cleanup_tool.parent.mkdir(parents=True)
    cleanup_tool.write_text("# test cleanup tool marker\n", encoding="utf-8")
    calls: list[list[str]] = []

    class FakeArtifactCleanup:
        @staticmethod
        def main(argv: list[str]) -> int:
            calls.append(list(argv))
            return 0

    monkeypatch.setitem(
        cli_maintenance.clean.__globals__,
        "_load_artifact_cleanup_module",
        lambda _root: FakeArtifactCleanup,
    )

    exit_code = cli_maintenance.clean()

    assert exit_code == 0
    assert calls == [["--repo-root", str(tmp_path)]]


def test_verify_cargo_lock_uses_workspace_member_manifests_only(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    root_manifest = tmp_path / "Cargo.toml"
    root_manifest.write_text(
        "[workspace]\n"
        'members = ["runtime/molt-runtime", "runtime/molt-backend"]\n'
        'resolver = "2"\n',
        encoding="utf-8",
    )
    (tmp_path / "Cargo.lock").write_text("# lock\n", encoding="utf-8")
    runtime_manifest = tmp_path / "runtime" / "molt-runtime" / "Cargo.toml"
    runtime_manifest.parent.mkdir(parents=True)
    runtime_manifest.write_text(
        '[package]\nname = "molt-runtime"\nversion = "0.1.0"\n', encoding="utf-8"
    )
    backend_manifest = tmp_path / "runtime" / "molt-backend" / "Cargo.toml"
    backend_manifest.parent.mkdir(parents=True)
    backend_manifest.write_text(
        '[package]\nname = "molt-backend"\nversion = "0.1.0"\n', encoding="utf-8"
    )
    stray_manifest = tmp_path / "scratch" / "Cargo.toml"
    stray_manifest.parent.mkdir(parents=True)
    stray_manifest.write_text(
        '[package]\nname = "scratch"\nversion = "0.1.0"\n', encoding="utf-8"
    )

    captured: dict[str, list[Path]] = {}

    monkeypatch.setattr(
        LOCKFILES,
        "find_executable",
        lambda name, **_kwargs: Path("/usr/bin/cargo") if name == "cargo" else None,
    )
    monkeypatch.setattr(
        LOCKFILES,
        "_lock_check_inputs",
        lambda project_root, paths: captured.setdefault("paths", list(paths)) or {},
    )
    monkeypatch.setattr(
        LOCKFILES, "_is_lock_check_cache_valid", lambda *args, **kwargs: True
    )

    assert LOCKFILES._verify_cargo_lock(tmp_path) is None
    assert "paths" in captured
    assert root_manifest in captured["paths"]
    assert runtime_manifest in captured["paths"]
    assert backend_manifest in captured["paths"]
    assert tmp_path / "Cargo.lock" in captured["paths"]
    assert stray_manifest not in captured["paths"]
    assert len(captured["paths"]) == 4


def test_build_lock_dir_is_cached(tmp_path: Path) -> None:
    cli_build_locks._build_lock_dir_cached.cache_clear()

    build_state_root = RUNTIME_PATHS._build_state_root(tmp_path)
    first = cli_build_locks._build_lock_dir_cached(str(tmp_path), str(build_state_root))
    second = cli_build_locks._build_lock_dir_cached(
        str(tmp_path), str(build_state_root)
    )

    info = cli_build_locks._build_lock_dir_cached.cache_info()
    assert first == second == (build_state_root / "build_locks")
    assert info.hits >= 1
    assert info.currsize >= 1


def test_build_lock_is_shared_for_explicit_target_root(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    RUNTIME_PATHS._build_state_root_cached.cache_clear()
    cli_build_locks._build_lock_dir_cached.cache_clear()
    monkeypatch.delenv("MOLT_EXT_ROOT", raising=False)
    monkeypatch.delenv("MOLT_BUILD_STATE_DIR", raising=False)
    target_root = tmp_path / "shared-target"
    monkeypatch.setenv("CARGO_TARGET_DIR", str(target_root))

    monkeypatch.setenv("MOLT_SESSION_ID", "alpha-session")
    with cli_build_locks._build_lock(tmp_path, "runtime.dev-fast.native"):
        alpha_lock = (
            target_root / ".molt_state" / "build_locks" / "runtime.dev-fast.native.lock"
        )
        assert alpha_lock.exists()

    monkeypatch.setenv("MOLT_SESSION_ID", "beta-session")
    with cli_build_locks._build_lock(tmp_path, "runtime.dev-fast.native"):
        beta_lock = (
            target_root / ".molt_state" / "build_locks" / "runtime.dev-fast.native.lock"
        )
        assert beta_lock.exists()

    assert alpha_lock == beta_lock
    assert not (
        target_root
        / ".molt_state"
        / "build_locks"
        / "runtime.dev-fast.native.alpha-session.lock"
    ).exists()
    assert not (
        target_root
        / ".molt_state"
        / "build_locks"
        / "runtime.dev-fast.native.beta-session.lock"
    ).exists()


@pytest.mark.usefixtures("developer_host_context")
def test_build_lock_directory_is_session_isolated_when_target_root_is_default(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    RUNTIME_PATHS._build_state_root_cached.cache_clear()
    cli_build_locks._build_lock_dir_cached.cache_clear()
    monkeypatch.delenv("MOLT_BUILD_STATE_DIR", raising=False)

    monkeypatch.setenv("MOLT_SESSION_ID", "alpha-session")
    with cli_build_locks._build_lock(tmp_path, "runtime.dev-fast.native"):
        alpha_lock = (
            tmp_path
            / "target"
            / "sessions"
            / "alpha-session"
            / ".molt_state"
            / "build_locks"
            / "runtime.dev-fast.native.lock"
        )
        assert alpha_lock.exists()

    monkeypatch.setenv("MOLT_SESSION_ID", "beta-session")
    with cli_build_locks._build_lock(tmp_path, "runtime.dev-fast.native"):
        beta_lock = (
            tmp_path
            / "target"
            / "sessions"
            / "beta-session"
            / ".molt_state"
            / "build_locks"
            / "runtime.dev-fast.native.lock"
        )
        assert beta_lock.exists()

    assert alpha_lock != beta_lock


@pytest.mark.usefixtures("developer_host_context")
def test_backend_bin_path_is_cached(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    BACKEND_EXECUTION._backend_bin_path_cached.cache_clear()
    monkeypatch.setenv("CARGO_TARGET_DIR", "external-target")
    monkeypatch.chdir(tmp_path)

    first = BACKEND_EXECUTION._backend_bin_path(tmp_path, "dev-fast")
    second = BACKEND_EXECUTION._backend_bin_path(tmp_path, "dev-fast")

    info = BACKEND_EXECUTION._backend_bin_path_cached.cache_info()
    exe_suffix = ".exe" if os.name == "nt" else ""
    expected = (
        Path.cwd()
        / "external-target"
        / "dev-fast"
        / f"molt-backend.native_backend{exe_suffix}"
    )
    assert first == second == expected
    assert info.hits >= 1
    assert info.currsize >= 1


def test_cargo_profile_dir_is_cached() -> None:
    cargo_profile_directory.cache_clear()

    first = cargo_profile_directory("dev")
    second = cargo_profile_directory("dev")

    info = cargo_profile_directory.cache_info()
    assert first == second == "debug"
    assert info.hits >= 1
    assert info.currsize >= 1


def test_resolve_env_path_is_cached(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    cli_env_paths._resolve_env_path_cached.cache_clear()
    monkeypatch.setenv("MOLT_TEST_PATH", "relative-root")
    monkeypatch.chdir(tmp_path)

    first = cli_env_paths._resolve_env_path("MOLT_TEST_PATH", tmp_path / "fallback")
    second = cli_env_paths._resolve_env_path("MOLT_TEST_PATH", tmp_path / "fallback")

    info = cli_env_paths._resolve_env_path_cached.cache_info()
    expected = Path.cwd() / "relative-root"
    assert first == second == expected
    assert info.hits >= 1
    assert info.currsize >= 1


def test_default_molt_cache_is_cached(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    molt_default_paths._default_user_state_cached.cache_clear()
    monkeypatch.setenv("MOLT_CACHE", str(tmp_path / "cache-root"))

    first = molt_default_paths._default_molt_cache()
    second = molt_default_paths._default_molt_cache()

    info = molt_default_paths._default_user_state_cached.cache_info()
    assert first == second == (tmp_path / "cache-root")
    assert info.hits >= 1
    assert info.currsize >= 1


def test_default_molt_home_is_cached(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    molt_default_paths._default_molt_home_cached.cache_clear()
    monkeypatch.setenv("MOLT_HOME", str(tmp_path / "home-root"))

    first = molt_default_paths._default_molt_home()
    second = molt_default_paths._default_molt_home()

    info = molt_default_paths._default_molt_home_cached.cache_info()
    assert first == second == (tmp_path / "home-root")
    assert info.hits >= 1
    assert info.currsize >= 1


def test_default_molt_bin_is_cached(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    molt_default_paths._default_molt_bin_cached.cache_clear()
    monkeypatch.setenv("MOLT_BIN", str(tmp_path / "bin-root"))

    first = molt_default_paths._default_molt_bin()
    second = molt_default_paths._default_molt_bin()

    info = molt_default_paths._default_molt_bin_cached.cache_info()
    assert first == second == (tmp_path / "bin-root")
    assert info.hits >= 1
    assert info.currsize >= 1


def test_safe_output_base_is_cached() -> None:
    cli_build_output_layout._safe_output_base.cache_clear()

    first = cli_build_output_layout._safe_output_base("hello/world.py")
    second = cli_build_output_layout._safe_output_base("hello/world.py")

    info = cli_build_output_layout._safe_output_base.cache_info()
    assert first == second == "hello_world.py"
    assert info.hits >= 1
    assert info.currsize >= 1


def test_default_build_base_is_cached(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    cli_build_output_layout._default_build_base_cached.cache_clear()
    monkeypatch.setenv("MOLT_CACHE", str(tmp_path / "cache-root"))

    first = cli_build_output_layout._default_build_base()
    second = cli_build_output_layout._default_build_base()

    info = cli_build_output_layout._default_build_base_cached.cache_info()
    # Build intermediates live in the compile cache, under its retention.
    assert first == second == (tmp_path / "cache-root" / "build")
    assert info.hits >= 1
    assert info.currsize >= 1


def test_resolve_cache_root_is_cached(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    cli_build_output_layout._resolve_cache_root_cached.cache_clear()

    first = cli_build_output_layout._resolve_cache_root(tmp_path, "cache-dir")
    second = cli_build_output_layout._resolve_cache_root(tmp_path, "cache-dir")

    info = cli_build_output_layout._resolve_cache_root_cached.cache_info()
    assert first == second == (tmp_path / "cache-dir")
    assert info.hits >= 1
    assert info.currsize >= 1


def test_resolve_out_dir_is_cached(tmp_path: Path) -> None:
    cli_build_output_layout._resolve_out_dir_cached.cache_clear()

    first = cli_build_output_layout._resolve_out_dir(tmp_path, "dist")
    second = cli_build_output_layout._resolve_out_dir(tmp_path, "dist")

    info = cli_build_output_layout._resolve_out_dir_cached.cache_info()
    assert first == second == (tmp_path / "dist")
    assert info.hits >= 1
    assert info.currsize >= 1


def test_resolve_sysroot_is_cached(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    cli_build_output_layout._resolve_sysroot_cached.cache_clear()
    monkeypatch.setenv("MOLT_SYSROOT", "sdk-root")

    first = cli_build_output_layout._resolve_sysroot(tmp_path, None)
    second = cli_build_output_layout._resolve_sysroot(tmp_path, None)

    info = cli_build_output_layout._resolve_sysroot_cached.cache_info()
    assert first == second == (tmp_path / "sdk-root")
    assert info.hits >= 1
    assert info.currsize >= 1


@pytest.mark.usefixtures("developer_host_context")
def test_runtime_lib_path_is_cached(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    RUNTIME_PATHS._runtime_lib_path_cached.cache_clear()
    monkeypatch.setenv("CARGO_TARGET_DIR", "external-target")
    monkeypatch.chdir(tmp_path)

    first = RUNTIME_PATHS._runtime_lib_path(tmp_path, "dev-fast", None)
    second = RUNTIME_PATHS._runtime_lib_path(tmp_path, "dev-fast", None)

    info = RUNTIME_PATHS._runtime_lib_path_cached.cache_info()
    expected = (
        Path.cwd()
        / "external-target"
        / "dev-fast"
        / RUNTIME_PATHS._runtime_lib_archive_name("micro", None)
    )
    assert first == second == expected
    assert info.hits >= 1
    assert info.currsize >= 1


@pytest.mark.usefixtures("developer_host_context")
def test_runtime_lib_path_includes_target_triple(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setenv("CARGO_TARGET_DIR", "external-target")
    monkeypatch.chdir(tmp_path)

    runtime_lib = RUNTIME_PATHS._runtime_lib_path(
        tmp_path, "release", "aarch64-apple-darwin"
    )

    assert runtime_lib == (
        Path.cwd()
        / "external-target"
        / "aarch64-apple-darwin"
        / "release"
        / "libmolt_runtime.stdlib_micro.a"
    )


@pytest.fixture
def isolated_frontend_state(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    # A session-local lowering record is named by module, not path, and the
    # default state root and shared tier are common to every test on one
    # Cargo target; parallel tests that lower `pkg` would read each other's.
    monkeypatch.setenv("MOLT_BUILD_STATE_DIR", str(tmp_path / "build-state"))
    monkeypatch.setenv("MOLT_CACHE", str(tmp_path / "molt-cache"))


@pytest.mark.usefixtures("isolated_frontend_state")
def test_persisted_module_lowering_roundtrip_respects_context_digest(
    tmp_path: Path,
) -> None:
    module_path = tmp_path / "pkg.py"
    module_path.write_text("x = ...\n", encoding="utf-8")
    context_digest = cli_module_cache._module_lowering_context_digest(
        {"module": "pkg", "v": 1}
    )
    assert context_digest is not None
    result = {
        "body_selection": {"kind": "complete_source", "roots": []},
        "function_metadata": {},
        "functions": [],
        "func_code_ids": {},
        "local_classes": {},
        "timings": {"visit_s": 1.0, "lower_s": 2.0, "total_s": 3.0},
        "default_marker": Ellipsis,
    }

    cli_module_cache._write_persisted_module_lowering(
        module_path,
        module_name="m",
        source_lease=cli_module_source._ModuleSourceLease.path_backed(module_path),
        context_digest=context_digest,
        result=result,
    )

    cached = cli_module_cache._read_persisted_module_lowering(
        module_path,
        body_selection=ModuleBodySelection("complete_source"),
        source_lease=cli_module_source._ModuleSourceLease.path_backed(module_path),
        module_name="pkg",
        context_digest=context_digest,
    )
    assert cached is not None
    assert cached["default_marker"] is Ellipsis

    miss = cli_module_cache._read_persisted_module_lowering(
        module_path,
        body_selection=ModuleBodySelection("complete_source"),
        source_lease=cli_module_source._ModuleSourceLease.path_backed(module_path),
        module_name="pkg",
        context_digest="other",
    )
    assert miss is None


@pytest.mark.usefixtures("isolated_frontend_state")
def test_module_lowering_reuses_inline_source_across_output_paths(tmp_path):
    source = "VALUE = 1\n"
    first, second = (
        tmp_path / "run-a/pkg.py",
        tmp_path / "run-b/pkg.py",
    )

    def context(path):
        return cli_module_cache._module_lowering_context_digest_for_module(
            "pkg",
            path,
            source_lease=cli_module_source._ModuleSourceLease.inline(path, source),
            logical_source_path="/program/pkg.py",
            module_execution_kind="imported",
            is_package=True,
            known_classes_snapshot={},
            type_hint_policy="ignore",
            type_facts=None,
            enable_phi=True,
            known_modules={"pkg"},
            stdlib_allowlist=(),
            module_functions={},
            module_dep_closures={"pkg": frozenset({"pkg"})},
            module_chunking=False,
            module_chunk_max_ops=0,
            module_source_role="user",
            namespace_premise=None,
        )

    first_key, second_key = context(first), context(second)
    assert first_key is not None and first_key == second_key
    cli_module_cache._write_persisted_module_lowering(
        first,
        module_name="m",
        source_lease=cli_module_source._ModuleSourceLease.inline(first, source),
        context_digest=first_key,
        result={
            "body_selection": {"kind": "complete_source", "roots": []},
            "functions": [],
            "function_metadata": {},
            "value": 42,
        },
    )
    loaded = cli_module_cache._read_persisted_module_lowering(
        second,
        body_selection=ModuleBodySelection("complete_source"),
        source_lease=cli_module_source._ModuleSourceLease.inline(second, source),
        module_name="pkg",
        context_digest=second_key,
    )
    assert loaded is not None and loaded["value"] == 42


@pytest.mark.usefixtures("isolated_frontend_state")
def test_persisted_module_lowering_rejects_a_payload_it_does_not_own(
    tmp_path: Path,
) -> None:
    module_path = tmp_path / "pkg.py"
    module_path.write_text("x = 1\n", encoding="utf-8")
    context_digest = cli_module_cache._module_lowering_context_digest(
        {"module": "pkg", "v": 1}
    )
    assert context_digest is not None
    result = {
        "body_selection": {"kind": "complete_source", "roots": []},
        "function_metadata": {},
        "functions": [
            {
                "name": "pyinit.pkg",
                "params": [],
                "return_abi": "void",
                "ops": [
                    {
                        "kind": "call",
                        "s_value": "pkg__init_metadata",
                        "args": [],
                        "out": "v0",
                    }
                ],
            }
        ],
        "func_code_ids": {},
        "local_classes": {},
        "timings": {"visit_s": 0.0, "lower_s": 0.0, "total_s": 0.0},
    }

    # A persisted payload must be the module's own lowering: each function
    # names its owner, and one owned by nothing (or another module) is refused.
    issue = cli_module_cache._module_lowering_payload_issue("pkg", result["functions"])
    assert issue is not None
    assert "owned by None" in issue
    assert (
        cli_module_cache._module_lowering_payload_issue(
            "pkg", [{**result["functions"][0], "module": "pkg"}]
        )
        is None
    )

    cli_module_cache._write_persisted_module_lowering(
        module_path,
        module_name="m",
        source_lease=cli_module_source._ModuleSourceLease.path_backed(module_path),
        context_digest=context_digest,
        result=result,
    )

    assert (
        cli_module_cache._read_persisted_module_lowering(
            module_path,
            body_selection=ModuleBodySelection("complete_source"),
            source_lease=cli_module_source._ModuleSourceLease.path_backed(module_path),
            module_name="pkg",
            context_digest=context_digest,
        )
        is None
    )


@pytest.mark.usefixtures("isolated_frontend_state")
def test_persisted_module_lowering_tracks_source_content(
    tmp_path: Path,
) -> None:
    module_path = tmp_path / "pkg.py"
    module_path.write_text("x = 1\n", encoding="utf-8")
    original = module_path.stat()
    context_digest = cli_module_cache._module_lowering_context_digest(
        {"module": "pkg", "v": 1}
    )
    assert context_digest is not None

    cli_module_cache._write_persisted_module_lowering(
        module_path,
        module_name="m",
        source_lease=cli_module_source._ModuleSourceLease.path_backed(module_path),
        context_digest=context_digest,
        result={
            "body_selection": {"kind": "complete_source", "roots": []},
            "function_metadata": {},
            "functions": [],
            "func_code_ids": {},
            "local_classes": {},
            "timings": {"visit_s": 0.0, "lower_s": 0.0, "total_s": 0.0},
        },
    )

    _rewrite_preserving_mtime(module_path, "x = 2\n", original)

    assert (
        cli_module_cache._read_persisted_module_lowering(
            module_path,
            body_selection=ModuleBodySelection("complete_source"),
            source_lease=cli_module_source._ModuleSourceLease.path_backed(module_path),
            module_name="pkg",
            context_digest=context_digest,
        )
        is None
    )


@pytest.mark.usefixtures("isolated_frontend_state")
def test_persisted_module_lowering_decodes_once_per_hit(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    module_path = tmp_path / "pkg.py"
    module_path.write_text("x = 1\n", encoding="utf-8")
    context_digest = cli_module_cache._module_lowering_context_digest(
        {"module": "pkg", "v": 1}
    )
    assert context_digest is not None
    cli_module_cache._write_persisted_module_lowering(
        module_path,
        module_name="m",
        source_lease=cli_module_source._ModuleSourceLease.path_backed(module_path),
        context_digest=context_digest,
        result={
            "body_selection": {"kind": "complete_source", "roots": []},
            "function_metadata": {},
            "functions": [],
            "func_code_ids": {},
            "local_classes": {},
            "timings": {"visit_s": 0.0, "lower_s": 0.0, "total_s": 0.0},
        },
    )

    decode_calls = []
    decode = cli_module_cache.decode_lowering_record

    def observed_decode(payload):
        decode_calls.append(payload)
        return decode(payload)

    monkeypatch.setattr(cli_module_cache, "decode_lowering_record", observed_decode)
    first = cli_module_cache._read_persisted_module_lowering(
        module_path,
        body_selection=ModuleBodySelection("complete_source"),
        source_lease=cli_module_source._ModuleSourceLease.path_backed(module_path),
        module_name="pkg",
        context_digest=context_digest,
    )

    second = cli_module_cache._read_persisted_module_lowering(
        module_path,
        body_selection=ModuleBodySelection("complete_source"),
        source_lease=cli_module_source._ModuleSourceLease.path_backed(module_path),
        module_name="pkg",
        context_digest=context_digest,
    )

    assert len(decode_calls) == 2 and decode_calls[0] == decode_calls[1]
    assert first is not None and second is not None
    assert first == second
    assert first is not second


@pytest.mark.usefixtures("isolated_frontend_state")
def test_persisted_module_lowering_returns_isolated_mutable_results(
    tmp_path: Path,
) -> None:
    module_path = tmp_path / "pkg.py"
    module_path.write_text("x = 1\n", encoding="utf-8")
    context_digest = cli_module_cache._module_lowering_context_digest(
        {"module": "pkg", "v": 1}
    )
    assert context_digest is not None
    cli_module_cache._write_persisted_module_lowering(
        module_path,
        module_name="m",
        source_lease=cli_module_source._ModuleSourceLease.path_backed(module_path),
        context_digest=context_digest,
        result={
            "body_selection": {"kind": "complete_source", "roots": []},
            "function_metadata": {},
            "functions": [
                {
                    "name": "pyinit.pkg",
                    "module": "pkg",
                    "params": [],
                    "return_abi": "void",
                    "ops": [
                        {
                            "kind": "code_slot_set",
                            "s_value": "pyinit.pkg",
                            "args": ["code", "globals"],
                        }
                    ],
                }
            ],
            "func_code_ids": {"pyinit.pkg": 0},
            "local_classes": {},
            "timings": {"visit_s": 0.0, "lower_s": 0.0, "total_s": 0.0},
        },
    )

    first = cli_module_cache._read_persisted_module_lowering(
        module_path,
        body_selection=ModuleBodySelection("complete_source"),
        source_lease=cli_module_source._ModuleSourceLease.path_backed(module_path),
        module_name="pkg",
        context_digest=context_digest,
    )
    second = cli_module_cache._read_persisted_module_lowering(
        module_path,
        body_selection=ModuleBodySelection("complete_source"),
        source_lease=cli_module_source._ModuleSourceLease.path_backed(module_path),
        module_name="pkg",
        context_digest=context_digest,
    )

    assert first is not None
    assert second is not None
    first["functions"][0]["ops"][0]["s_value"] = "different_owner"
    first["func_code_ids"]["pyinit.pkg"] = 99
    assert second["functions"][0]["ops"][0]["s_value"] == "pyinit.pkg"
    assert second["func_code_ids"] == {"pyinit.pkg": 0}


def test_finalize_backend_ir_pads_truncated_param_types() -> None:
    ir = BACKEND_IR._finalize_backend_ir(
        functions=[
            {
                "name": "pkg__f",
                "params": ["s", "x", "kw"],
                "param_types": ["Any"],
                "return_abi": "value",
                "ops": [],
            }
        ],
        pgo_profile_summary=None,
        runtime_feedback_summary=None,
    )

    fn = ir["functions"][0]
    assert fn["params"] == ["s", "x", "kw"]
    assert fn["param_types"] == ["Any", "i64", "i64"]


@pytest.mark.usefixtures("isolated_frontend_state")
@pytest.mark.parametrize(
    ("params", "param_types"),
    [(["s", "x", "kw"], ["Any"]), (["s"], None), (None, [])],
)
def test_persisted_module_lowering_rejects_incomplete_parameter_declarations(
    tmp_path: Path,
    params: list[str] | None,
    param_types: list[str] | None,
) -> None:
    module_path = tmp_path / "pkg.py"
    module_path.write_text("x = 1\n", encoding="utf-8")
    context_digest = cli_module_cache._module_lowering_context_digest(
        {"module": "pkg", "v": 1}
    )
    assert context_digest is not None
    cli_module_cache._write_persisted_module_lowering(
        module_path,
        module_name="m",
        source_lease=cli_module_source._ModuleSourceLease.path_backed(module_path),
        context_digest=context_digest,
        result={
            "body_selection": {"kind": "complete_source", "roots": []},
            "function_metadata": {},
            "functions": [
                {
                    "name": "pkg__f",
                    "params": params,
                    "param_types": param_types,
                    "return_abi": "value",
                    "ops": [],
                }
            ],
            "func_code_ids": {},
            "local_classes": {},
            "timings": {"visit_s": 0.0, "lower_s": 0.0, "total_s": 0.0},
        },
    )

    cached = cli_module_cache._read_persisted_module_lowering(
        module_path,
        body_selection=ModuleBodySelection("complete_source"),
        source_lease=cli_module_source._ModuleSourceLease.path_backed(module_path),
        module_name="pkg",
        context_digest=context_digest,
    )

    assert cached is None


def test_frontend_lowering_cache_summary_attests_hits_and_relowered_work() -> None:
    summary = cli_build_diagnostics._frontend_lowering_cache_summary(
        {
            "worker_timings": [
                {
                    "module": "cached",
                    "mode": "parallel_cache_hit",
                    "exec_ms": 0.0,
                    "reused_ms": 1250.0,
                },
                {
                    "module": "serial_cached",
                    "mode": "serial_cache_hit",
                    "exec_ms": 0.0,
                    "reused_ms": 750.0,
                },
                {
                    "module": "relowered",
                    "mode": "parallel",
                    "exec_ms": 500.0,
                },
                {
                    "module": "rust_owned",
                    "mode": "rust_module_initializer",
                    "exec_ms": 1000.0,
                },
            ]
        }
    )

    assert summary == {
        "hits": 2,
        "misses": 1,
        "observed": 3,
        "hit_rate": 0.666667,
        "reused_s": 2.0,
        "relowered_s": 0.5,
        "message": (
            "lowering cache: 2/3 hits (hit_rate=0.667), "
            "2.000000s reused / 0.500000s re-lowered"
        ),
    }


@pytest.fixture
def import_schedule(
    tmp_path: Path, host_syntax_facts: cli_syntax_facts.SyntaxFactsProducer
) -> ProgramLoweringPlan:
    """One repeated import, a transitive dependency and an independent sibling."""
    entry = tmp_path / "main.py"
    entry.write_bytes(b"import alpha\nimport beta\nimport alpha\n")
    (tmp_path / "alpha.py").write_bytes(b"import leaf\n")
    (tmp_path / "beta.py").touch()
    (tmp_path / "leaf.py").touch()
    plan = cli_module_graph.discover_filesystem(
        _DEFAULT_TARGET_PYTHON_VERSION, entry, [("program", tmp_path)]
    ).lowering
    assert plan is not None
    return plan


def test_reverse_module_dependencies_maps_dependents_once(
    import_schedule: ProgramLoweringPlan,
) -> None:
    # For each provider edit the consumer now observes the transitive closure.
    plan = import_schedule
    assert plan.dependency_edges == 3
    dependents: dict[str, list[str]] = {name: [] for name in plan.closure_names}
    for job in plan.modules:
        for slot in plan.closures[job.closure].modules:
            provider = plan.closure_names[slot]
            if provider != job.name:
                dependents[provider].append(job.name)
    assert {k: sorted(v) for k, v in dependents.items()} == {
        "alpha": ["main"],
        "beta": ["main"],
        "leaf": ["alpha", "main"],
        "main": [],
    }


def test_build_frontend_module_costs_precomputes_source_and_dep_costs(
    import_schedule: ProgramLoweringPlan,
) -> None:
    assert {job.name: job.cost for job in import_schedule.modules} == {
        "main": 38 + 2 * 512,
        "alpha": 12 + 512,
        "beta": 1,
        "leaf": 1,
    }


def test_module_dependencies_from_imports_resolves_direct_graph_edges() -> None:
    module_graph = {
        "main": Path("/tmp/main.py"),
        "alpha": Path("/tmp/alpha.py"),
        "beta": Path("/tmp/beta.py"),
        "warnings": Path("/tmp/warnings.py"),
    }

    deps = cli_module_dependencies._module_dependencies_from_imports(
        "main",
        module_graph,
        ["alpha.helper", "beta", "molt.stdlib.warnings"],
    )

    assert deps == {"alpha", "beta", "warnings"}


def test_module_lowering_context_payload_ignores_unrelated_declarations(
    tmp_path: Path,
) -> None:
    module_path = tmp_path / "main.py"
    module_path.write_text("pass\n", encoding="utf-8")
    source_lease = cli_module_source._ModuleSourceLease.path_backed(module_path)
    payload = cli_module_cache._module_lowering_context_payload(
        "main",
        module_path,
        source_lease=source_lease,
        logical_source_path="/tmp/main.py",
        module_execution_kind="imported",
        known_classes_snapshot={},
        type_hint_policy="ignore",
        type_facts=None,
        enable_phi=True,
        known_modules={"main", "alpha", "beta"},
        stdlib_allowlist=set(),
        module_functions={
            "main": {"run": module_function("run", unambiguous_symbol=False)},
            "alpha": {
                "helper": module_function(
                    "helper",
                    kind=FunctionKind.GENERATOR,
                    parameter_count=1,
                    unambiguous_symbol=False,
                )
            },
            "beta": {
                "unused": module_function(
                    "unused", parameter_count=2, unambiguous_symbol=False
                )
            },
        },
        module_dep_closures={
            "main": frozenset({"alpha", "main"}),
            "alpha": frozenset({"alpha"}),
            "beta": frozenset({"beta"}),
        },
        module_chunking=False,
        module_chunk_max_ops=0,
        known_modules_sorted=("alpha", "beta", "main"),
        stdlib_allowlist_sorted=(),
        module_source_role="user",
        namespace_premise=None,
    )

    assert payload is not None
    assert set(payload["module_functions"]) == {"main", "alpha"}
    assert "beta" not in payload["module_functions"]


def test_module_lowering_context_payload_tracks_frontend_tooling_fingerprint(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    module_path = tmp_path / "main.py"
    module_path.write_text("pass\n", encoding="utf-8")
    source_lease = cli_module_source._ModuleSourceLease.path_backed(module_path)
    kwargs = dict(
        module_name="main",
        module_path=module_path,
        logical_source_path="/tmp/main.py",
        module_execution_kind="imported",
        known_classes_snapshot={},
        type_hint_policy="ignore",
        type_facts=None,
        enable_phi=True,
        known_modules={"main"},
        stdlib_allowlist=set(),
        module_functions={},
        module_dep_closures={"main": frozenset({"main"})},
        module_chunking=False,
        module_chunk_max_ops=0,
    )

    monkeypatch.setattr(
        cli_module_cache, "_frontend_semantic_tooling_fingerprint", lambda: "tool-a"
    )
    payload_a = cli_module_cache._module_lowering_context_payload(
        source_lease=source_lease,
        **kwargs,
        module_source_role="user",
        namespace_premise=None,
    )
    monkeypatch.setattr(
        cli_module_cache, "_frontend_semantic_tooling_fingerprint", lambda: "tool-b"
    )
    payload_b = cli_module_cache._module_lowering_context_payload(
        source_lease=source_lease,
        **kwargs,
        module_source_role="user",
        namespace_premise=None,
    )

    assert payload_a is not None
    assert payload_b is not None
    assert payload_a["compiler_fingerprint"] == "tool-a"
    assert payload_b["compiler_fingerprint"] == "tool-b"
    assert cli_module_cache._module_lowering_context_digest(
        payload_a
    ) != cli_module_cache._module_lowering_context_digest(payload_b)


def test_module_lowering_context_payload_scopes_known_modules_and_hot_functions(
    tmp_path: Path,
) -> None:
    module_path = tmp_path / "main.py"
    module_path.write_text("pass\n", encoding="utf-8")
    source_lease = cli_module_source._ModuleSourceLease.path_backed(module_path)
    payload = cli_module_cache._module_lowering_context_payload(
        "main",
        module_path,
        source_lease=source_lease,
        logical_source_path="/tmp/main.py",
        module_execution_kind="imported",
        known_classes_snapshot={},
        type_hint_policy="ignore",
        type_facts=None,
        enable_phi=True,
        known_modules={"main", "alpha", "beta", "unrelated"},
        stdlib_allowlist=set(),
        module_functions={},
        module_chunking=False,
        module_chunk_max_ops=0,
        known_modules_sorted=("alpha", "beta", "main", "unrelated"),
        stdlib_allowlist_sorted=(),
        module_dep_closures={"main": frozenset({"main", "alpha", "beta"})},
        module_source_role="user",
        namespace_premise=None,
    )

    assert payload is not None
    assert tuple(payload["known_modules"]) == ("alpha", "beta", "main")


def test_module_lowering_context_payload_scopes_known_classes(tmp_path: Path) -> None:
    module_path = tmp_path / "main.py"
    module_path.write_text("pass\n", encoding="utf-8")
    source_lease = cli_module_source._ModuleSourceLease.path_backed(module_path)
    payload = cli_module_cache._module_lowering_context_payload(
        "main",
        module_path,
        source_lease=source_lease,
        logical_source_path="/tmp/main.py",
        module_execution_kind="imported",
        known_classes_snapshot={
            ClassId("main", "MainClass"): {"fields": {}},
            ClassId("alpha", "DepClass"): {"fields": {}},
            ClassId("unrelated", "UnrelatedClass"): {"fields": {}},
        },
        type_hint_policy="ignore",
        type_facts=None,
        enable_phi=True,
        known_modules={"main", "alpha", "unrelated"},
        stdlib_allowlist=set(),
        module_functions={},
        module_chunking=False,
        module_chunk_max_ops=0,
        known_modules_sorted=("alpha", "main", "unrelated"),
        stdlib_allowlist_sorted=(),
        module_dep_closures={"main": frozenset({"main", "alpha"})},
        module_source_role="user",
        namespace_premise=None,
    )

    assert payload is not None
    assert set(payload["known_classes"]) == {
        ClassId("main", "MainClass"),
        ClassId("alpha", "DepClass"),
    }
    assert ClassId("unrelated", "UnrelatedClass") not in payload["known_classes"]


def test_module_worker_payload_scopes_parallel_lowering_inputs() -> None:
    payload = cli_module_cache._module_worker_payload(
        "main",
        module_path=Path("/tmp/main.py"),
        logical_source_path="/tmp/main.py",
        source_lease=cli_module_source._ModuleSourceLease.inline(
            Path("/tmp/main.py"), "import alpha\n"
        ),
        type_hint_policy="ignore",
        module_execution_kind="imported",
        type_facts=None,
        enable_phi=True,
        known_modules=("alpha", "main", "unrelated"),
        known_classes_snapshot={
            ClassId("main", "MainClass"): {"fields": {}},
            ClassId("alpha", "DepClass"): {"fields": {}},
            ClassId("unrelated", "UnrelatedClass"): {"fields": {}},
        },
        stdlib_allowlist_sorted=("json",),
        module_functions={
            "main": {"run": module_function("run", unambiguous_symbol=False)},
            "alpha": {
                "helper": module_function(
                    "helper",
                    kind=FunctionKind.GENERATOR,
                    parameter_count=1,
                    unambiguous_symbol=False,
                )
            },
            "unrelated": {
                "unused": module_function("unused", unambiguous_symbol=False)
            },
        },
        module_chunking=False,
        module_chunk_max_ops=0,
        module_dep_closures={"main": frozenset({"main", "alpha"})},
        module_source_role="user",
        namespace_premise=None,
    )

    assert payload["known_modules"] == ["alpha", "main"]
    assert set(payload["known_classes"]) == {
        ClassId("main", "MainClass"),
        ClassId("alpha", "DepClass"),
    }
    assert set(payload["module_functions"]) == {"main", "alpha"}
    assert payload["module_source_role"] == "user"
    assert "source" not in payload
    assert payload["source_lease"]["kind"] == "inline"


def test_module_worker_payload_reuses_prebuilt_stdlib_allowlist() -> None:
    stdlib_allowlist_payload = ["json"]
    payload = cli_module_cache._module_worker_payload(
        "main",
        module_path=Path("/tmp/main.py"),
        logical_source_path="/tmp/main.py",
        source_lease=cli_module_source._ModuleSourceLease.inline(
            Path("/tmp/main.py"), "VALUE = 1\n"
        ),
        type_hint_policy="ignore",
        module_execution_kind="imported",
        type_facts=None,
        enable_phi=True,
        known_modules=("main",),
        known_classes_snapshot={},
        stdlib_allowlist_sorted=("json",),
        stdlib_allowlist_payload=stdlib_allowlist_payload,
        module_functions={},
        module_chunking=False,
        module_chunk_max_ops=0,
        module_dep_closures={"main": frozenset({"main"})},
        module_source_role="user",
        namespace_premise=None,
    )

    assert payload["stdlib_allowlist"] is stdlib_allowlist_payload


def test_build_scoped_known_classes_snapshot_precomputes_parallel_views() -> None:
    scoped = cli_module_cache._build_scoped_known_classes_snapshot(
        {"main", "alpha"},
        module_dep_closures={
            "main": frozenset({"main", "alpha"}),
            "alpha": frozenset({"alpha"}),
        },
        known_classes_snapshot={
            ClassId("main", "MainClass"): {"fields": {}},
            ClassId("alpha", "DepClass"): {"fields": {}},
            ClassId("unrelated", "UnrelatedClass"): {"fields": {}},
            ClassId("unrelated", "MainClass"): {"fields": {}},
        },
    )

    assert set(scoped["main"]) == {
        ClassId("main", "MainClass"),
        ClassId("alpha", "DepClass"),
    }
    assert set(scoped["alpha"]) == {ClassId("alpha", "DepClass")}


def test_scoped_known_classes_view_reuses_precomputed_snapshot() -> None:
    scoped = {
        "main": {
            ClassId("main", "MainClass"): {"fields": {}},
            ClassId("alpha", "DepClass"): {"fields": {}},
        }
    }

    resolved = cli_module_cache._scoped_known_classes_view(
        "main",
        known_classes_snapshot={
            ClassId("main", "MainClass"): {"fields": {}},
            ClassId("alpha", "DepClass"): {"fields": {}},
        },
        module_dep_closures={"main": frozenset({"main", "alpha"})},
        scoped_known_classes_by_module=scoped,
    )

    assert resolved is scoped["main"]


def test_worker_source_lease_rejects_path_drift(tmp_path: Path) -> None:
    module_path = tmp_path / "main.py"
    module_path.write_text("VALUE = 1\n", encoding="utf-8")
    lease = cli_module_source._ModuleSourceLease.path_backed(module_path)
    module_path.write_text("VALUE = 100\n", encoding="utf-8")

    result = cli_frontend_worker._frontend_lower_module_worker(
        cli_module_cache._module_worker_payload(
            "main",
            module_path=module_path,
            logical_source_path=str(module_path),
            source_lease=lease,
            type_hint_policy="ignore",
            module_execution_kind="imported",
            type_facts=None,
            enable_phi=True,
            known_modules=("main",),
            known_classes_snapshot={},
            stdlib_allowlist_sorted=(),
            module_functions={},
            module_chunking=False,
            module_chunk_max_ops=0,
            module_dep_closures={"main": frozenset({"main"})},
            module_source_role="user",
            namespace_premise=None,
        )
    )

    assert result["ok"] is False
    assert "source generation changed" in result["error"]


def test_module_lowering_context_payload_scopes_type_facts(tmp_path: Path) -> None:
    module_path = tmp_path / "main.py"
    module_path.write_text("pass\n", encoding="utf-8")
    source_lease = cli_module_source._ModuleSourceLease.path_backed(module_path)
    type_facts = TypeFacts(
        modules={
            "main": ModuleFacts(
                globals={"VALUE": Fact(type="int", trust="trusted")},
                functions={
                    "run": FunctionFacts(
                        locals={"x": Fact(type="int", trust="trusted")}
                    )
                },
            ),
            "alpha": ModuleFacts(
                globals={"DEP": Fact(type="str", trust="trusted")},
            ),
            "unrelated": ModuleFacts(
                globals={"NOPE": Fact(type="bytes", trust="trusted")},
            ),
        }
    )

    payload = cli_module_cache._module_lowering_context_payload(
        "main",
        module_path,
        source_lease=source_lease,
        logical_source_path="/tmp/main.py",
        module_execution_kind="imported",
        known_classes_snapshot={},
        type_hint_policy="trust",
        type_facts=type_facts,
        enable_phi=True,
        known_modules={"main", "alpha", "unrelated"},
        stdlib_allowlist=set(),
        module_functions={},
        module_chunking=False,
        module_chunk_max_ops=0,
        known_modules_sorted=("alpha", "main", "unrelated"),
        stdlib_allowlist_sorted=(),
        module_dep_closures={"main": frozenset({"main", "alpha"})},
        module_source_role="user",
        namespace_premise=None,
    )

    assert payload is not None
    scoped = payload["type_facts"]
    assert isinstance(scoped, dict)
    assert set(scoped["modules"]) == {"main", "alpha"}


def test_module_worker_payload_scopes_type_facts() -> None:
    type_facts = TypeFacts(
        modules={
            "main": ModuleFacts(globals={"VALUE": Fact(type="int", trust="trusted")}),
            "alpha": ModuleFacts(globals={"DEP": Fact(type="str", trust="trusted")}),
            "unrelated": ModuleFacts(
                globals={"NOPE": Fact(type="bytes", trust="trusted")}
            ),
        }
    )

    payload = cli_module_cache._module_worker_payload(
        "main",
        module_path=Path("/tmp/main.py"),
        logical_source_path="/tmp/main.py",
        source_lease=cli_module_source._ModuleSourceLease.inline(
            Path("/tmp/main.py"), "import alpha\n"
        ),
        type_hint_policy="trust",
        module_execution_kind="imported",
        type_facts=type_facts,
        enable_phi=True,
        known_modules=("alpha", "main", "unrelated"),
        known_classes_snapshot={},
        stdlib_allowlist_sorted=("json",),
        module_functions={},
        module_chunking=False,
        module_chunk_max_ops=0,
        module_dep_closures={"main": frozenset({"main", "alpha"})},
        module_source_role="user",
        namespace_premise=None,
    )

    scoped = payload["type_facts"]
    assert isinstance(scoped, TypeFacts)
    assert set(scoped.modules) == {"main", "alpha"}


def test_build_scoped_lowering_inputs_projects_only_requested_modules() -> None:
    type_facts = TypeFacts(
        modules={
            "main": ModuleFacts(globals={"VALUE": Fact(type="int", trust="trusted")}),
            "alpha": ModuleFacts(globals={"DEP": Fact(type="str", trust="trusted")}),
            "unrelated": ModuleFacts(
                globals={"NOPE": Fact(type="bytes", trust="trusted")}
            ),
        }
    )

    scopes = cli_module_cache._build_scoped_lowering_inputs(
        {"main", "alpha", "unrelated"},
        module_dep_closures={
            "main": frozenset({"main", "alpha"}),
            "alpha": frozenset({"alpha"}),
        },
        known_modules={"main", "alpha", "unrelated", "nativepkg._native"},
        type_facts=type_facts,
    )

    main = scopes.for_module("main")
    alpha = scopes.for_module("alpha")
    assert main is not None and alpha is not None
    assert main is scopes.for_module("main")
    assert scopes.for_module("unknown") is None
    assert main.known_modules == ("alpha", "main", "nativepkg._native")
    assert alpha.known_modules == ("alpha", "nativepkg._native")
    assert main.type_facts is not None
    assert set(main.type_facts.modules) == {"main", "alpha"}


def test_scoped_lowering_input_view_reuses_admitted_scope() -> None:
    type_facts = TypeFacts(
        modules={
            "main": ModuleFacts(globals={"VALUE": Fact(type="int", trust="trusted")}),
            "alpha": ModuleFacts(globals={"DEP": Fact(type="str", trust="trusted")}),
        }
    )
    scoped_lowering_inputs = cli_module_cache._build_scoped_lowering_inputs(
        {"main", "alpha"},
        module_dep_closures={
            "main": frozenset({"main", "alpha"}),
            "alpha": frozenset({"alpha"}),
        },
        known_modules={"main", "alpha", "nativepkg._native"},
        type_facts=type_facts,
    )

    scoped_view = cli_module_cache._scoped_lowering_input_view(
        "main",
        known_modules={"main", "alpha"},
        module_functions={
            "main": {"run": module_function("run", unambiguous_symbol=False)},
            "alpha": {
                "helper": module_function(
                    "helper",
                    kind=FunctionKind.GENERATOR,
                    parameter_count=1,
                    unambiguous_symbol=False,
                )
            },
        },
        type_facts=type_facts,
        module_dep_closures={
            "main": frozenset({"main", "alpha"}),
            "alpha": frozenset({"alpha"}),
        },
        scoped_lowering_inputs=scoped_lowering_inputs,
        known_modules_sorted=("alpha", "main", "nativepkg._native"),
    )

    admitted = scoped_lowering_inputs.for_module("main")
    assert admitted is not None
    assert scoped_view.known_modules is admitted.known_modules
    assert scoped_view.type_facts is admitted.type_facts
    assert set(scoped_view.module_functions) == {"main", "alpha"}
    assert scoped_view.known_modules_payload == [
        "alpha",
        "main",
        "nativepkg._native",
    ]
    assert scoped_view.known_modules_set == frozenset(
        {"alpha", "main", "nativepkg._native"}
    )


def test_scoped_lowering_input_view_keeps_native_artifact_modules_without_bundle() -> (
    None
):
    scoped_view = cli_module_cache._scoped_lowering_input_view(
        "main",
        known_modules={"main", "alpha", "nativepkg._native"},
        module_functions={},
        type_facts=None,
        module_dep_closures={
            "main": frozenset({"main", "alpha"}),
            "alpha": frozenset({"alpha"}),
        },
        known_modules_sorted=("alpha", "main", "nativepkg._native"),
        source_modules=("alpha", "main"),
    )

    assert scoped_view.known_modules == (
        "alpha",
        "main",
        "nativepkg._native",
    )


def test_scoped_lowering_input_view_carries_native_callable_exports() -> None:
    native_callable_exports = {
        "nativepkg.ndimage.distance_transform_edt": {
            "module": "nativepkg.ndimage",
            "name": "distance_transform_edt",
            "binding": "direct_symbol",
            "abi": "molt.forward_f32_v1",
            "symbol": "molt_nativepkg_ndimage_distance_transform_edt",
        },
        "unrelatedpkg.run": {
            "module": "unrelatedpkg",
            "name": "run",
            "binding": "module_attr",
            "abi": "molt.object_call_v1",
        },
    }

    scoped_view = cli_module_cache._scoped_lowering_input_view(
        "main",
        known_modules={"main", "nativepkg.ndimage"},
        direct_call_modules={"main"},
        module_functions={},
        native_callable_exports=native_callable_exports,
        type_facts=None,
        module_dep_closures={
            "main": frozenset({"main", "nativepkg.ndimage"}),
            "nativepkg.ndimage": frozenset({"nativepkg.ndimage"}),
        },
        known_modules_sorted=("main", "nativepkg.ndimage"),
        source_modules=("main", "nativepkg.ndimage"),
    )

    assert scoped_view.direct_call_modules == ("main",)
    assert scoped_view.direct_call_modules_payload == ["main"]
    assert scoped_view.native_callable_exports == {
        "nativepkg.ndimage.distance_transform_edt": {
            "module": "nativepkg.ndimage",
            "name": "distance_transform_edt",
            "binding": "direct_symbol",
            "abi": "molt.forward_f32_v1",
            "symbol": "molt_nativepkg_ndimage_distance_transform_edt",
        }
    }
    assert scoped_view.native_callable_exports_payload == (
        scoped_view.native_callable_exports
    )


def test_scoped_lowering_input_view_carries_native_python_exports() -> None:
    scoped_view = cli_module_cache._scoped_lowering_input_view(
        "main",
        known_modules={"main", "nativepkg.ndimage"},
        direct_call_modules={"main"},
        module_functions={},
        native_python_exports={
            "nativepkg.ndimage.distance_transform_edt",
            "unrelatedpkg.run",
        },
        type_facts=None,
        module_dep_closures={
            "main": frozenset({"main", "nativepkg.ndimage"}),
            "nativepkg.ndimage": frozenset({"nativepkg.ndimage"}),
        },
        known_modules_sorted=("main", "nativepkg.ndimage"),
        source_modules=("main", "nativepkg.ndimage"),
    )

    assert scoped_view.native_python_exports == (
        "nativepkg.ndimage.distance_transform_edt",
    )
    assert scoped_view.native_python_exports_payload == [
        "nativepkg.ndimage.distance_transform_edt"
    ]
    assert scoped_view.native_python_exports_set == frozenset(
        {"nativepkg.ndimage.distance_transform_edt"}
    )


def test_module_lowering_context_payload_reuses_precomputed_scoped_inputs(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    module_path = tmp_path / "main.py"
    module_path.write_text("pass\n", encoding="utf-8")
    source_lease = cli_module_source._ModuleSourceLease.path_backed(module_path)
    scoped_inputs = cli_models._ScopedLoweringInputView(
        body_selection=ModuleBodySelection("complete_source"),
        known_modules=("alpha", "main"),
        module_functions={
            "main": {"run": module_function("run", unambiguous_symbol=False)}
        },
        native_python_exports=("alpha.native_call",),
        type_facts=None,
    )
    monkeypatch.setattr(
        cli_module_cache,
        "_scoped_lowering_input_view",
        lambda *args, **kwargs: (_ for _ in ()).throw(
            AssertionError("unexpected scoped lowering recompute")
        ),
    )

    payload = cli_module_cache._module_lowering_context_payload(
        "main",
        module_path,
        source_lease=source_lease,
        logical_source_path="/tmp/main.py",
        module_execution_kind="imported",
        known_classes_snapshot={},
        type_hint_policy="ignore",
        type_facts=None,
        enable_phi=True,
        known_modules={"main", "alpha"},
        stdlib_allowlist=set(),
        module_functions={},
        module_chunking=False,
        module_chunk_max_ops=0,
        module_dep_closures={"main": frozenset({"main", "alpha"})},
        scoped_inputs=scoped_inputs,
        module_source_role="user",
        namespace_premise=None,
    )

    assert payload is not None
    assert tuple(payload["known_modules"]) == ("alpha", "main")
    assert set(payload["module_functions"]) == {"main"}
    assert tuple(payload["native_python_exports"]) == ("alpha.native_call",)


def test_module_worker_payload_reuses_precomputed_scoped_inputs(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    scoped_inputs = cli_models._ScopedLoweringInputView(
        body_selection=ModuleBodySelection("complete_source"),
        known_modules=("alpha", "main"),
        module_functions={
            "main": {"run": module_function("run", unambiguous_symbol=False)}
        },
        native_python_exports=("alpha.native_call",),
        type_facts=None,
    )
    monkeypatch.setattr(
        cli_module_cache,
        "_scoped_lowering_input_view",
        lambda *args, **kwargs: (_ for _ in ()).throw(
            AssertionError("unexpected scoped lowering recompute")
        ),
    )

    payload = cli_module_cache._module_worker_payload(
        "main",
        module_path=Path("/tmp/main.py"),
        logical_source_path="/tmp/main.py",
        source_lease=cli_module_source._ModuleSourceLease.inline(
            Path("/tmp/main.py"), "import alpha\n"
        ),
        type_hint_policy="ignore",
        module_execution_kind="imported",
        type_facts=None,
        enable_phi=True,
        known_modules=("alpha", "main"),
        known_classes_snapshot={},
        stdlib_allowlist_sorted=("json",),
        module_functions={},
        module_chunking=False,
        module_chunk_max_ops=0,
        module_dep_closures={"main": frozenset({"main", "alpha"})},
        scoped_inputs=scoped_inputs,
        module_source_role="user",
        namespace_premise=None,
    )

    assert payload["known_modules"] == ["alpha", "main"]
    assert set(payload["module_functions"]) == {"main"}
    assert payload["native_python_exports"] == ["alpha.native_call"]


@pytest.mark.usefixtures("isolated_frontend_state")
def test_load_cached_module_lowering_result_reuses_precomputed_views(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    module_path = tmp_path / "alpha.py"
    module_path.write_text("VALUE = 1\n", encoding="utf-8")
    context_digest = cli_module_cache._module_lowering_context_digest(
        {"module": "alpha", "v": 1}
    )
    assert context_digest is not None

    cli_module_cache._write_persisted_module_lowering(
        module_path,
        module_name="m",
        source_lease=cli_module_source._ModuleSourceLease.path_backed(module_path),
        context_digest=context_digest,
        result={
            "body_selection": {"kind": "complete_source", "roots": []},
            "function_metadata": {},
            "functions": [],
            "func_code_ids": {},
            "local_classes": {},
            "timings": {"visit_s": 0.0, "lower_s": 0.0, "total_s": 0.0},
        },
    )

    monkeypatch.setattr(
        cli_module_cache,
        "_module_lowering_context_payload",
        lambda *args, **kwargs: (_ for _ in ()).throw(
            AssertionError("unexpected context payload recompute")
        ),
    )

    result = cli_module_cache._load_cached_module_lowering_result(
        tmp_path,
        "alpha",
        module_path,
        source_lease=cli_module_source._ModuleSourceLease.path_backed(module_path),
        logical_source_path=str(module_path),
        module_execution_kind="imported",
        is_package=False,
        known_classes_snapshot={},
        type_hint_policy="ignore",
        type_facts=None,
        enable_phi=True,
        known_modules={"alpha"},
        stdlib_allowlist=set(),
        module_functions={},
        module_dep_closures={"alpha": frozenset({"alpha"})},
        module_chunking=False,
        module_chunk_max_ops=0,
        context_digest=context_digest,
        scoped_inputs=cli_models._ScopedLoweringInputView(
            body_selection=ModuleBodySelection("complete_source"),
            known_modules=("alpha",),
            module_functions={},
            type_facts=None,
        ),
        scoped_known_classes={},
        module_source_role="user",
        namespace_premise=None,
    )

    assert result is not None
    assert result["functions"] == []


def test_module_lowering_context_digest_for_module_reuses_precomputed_views(
    tmp_path: Path,
) -> None:
    module_path = tmp_path / "main.py"
    module_path.write_text("pass\n", encoding="utf-8")
    source_lease = cli_module_source._ModuleSourceLease.path_backed(module_path)
    digest = cli_module_cache._module_lowering_context_digest_for_module(
        "main",
        module_path,
        source_lease=source_lease,
        logical_source_path="/tmp/main.py",
        module_execution_kind="imported",
        known_classes_snapshot={},
        type_hint_policy="ignore",
        type_facts=None,
        enable_phi=True,
        known_modules={"main", "alpha"},
        stdlib_allowlist=set(),
        module_functions={},
        module_chunking=False,
        module_chunk_max_ops=0,
        module_dep_closures={"main": frozenset({"main", "alpha"})},
        scoped_inputs=cli_models._ScopedLoweringInputView(
            body_selection=ModuleBodySelection("complete_source"),
            known_modules=("alpha", "main"),
            module_functions={},
            type_facts=None,
        ),
        scoped_known_classes={},
        module_source_role="user",
        namespace_premise=None,
    )

    assert digest is not None
    assert digest.body_selection == ModuleBodySelection("complete_source")
    assert len(digest.digest) == 64


def test_module_lowering_context_digest_includes_native_callable_exports(
    tmp_path: Path,
) -> None:
    module_path = tmp_path / "main.py"
    module_path.write_text("pass\n", encoding="utf-8")
    source_lease = cli_module_source._ModuleSourceLease.path_backed(module_path)
    common: dict[str, object] = {
        "logical_source_path": "/tmp/main.py",
        "module_execution_kind": "imported",
        "known_classes_snapshot": {},
        "type_hint_policy": "ignore",
        "type_facts": None,
        "enable_phi": True,
        "known_modules": {"main", "nativepkg.ndimage"},
        "direct_call_modules": {"main"},
        "stdlib_allowlist": set(),
        "module_functions": {},
        "module_chunking": False,
        "module_chunk_max_ops": 0,
        "module_dep_closures": {
            "main": frozenset({"main", "nativepkg.ndimage"}),
            "nativepkg.ndimage": frozenset({"nativepkg.ndimage"}),
        },
    }
    export_a = {
        "nativepkg.ndimage.distance_transform_edt": {
            "module": "nativepkg.ndimage",
            "name": "distance_transform_edt",
            "binding": "direct_symbol",
            "abi": "molt.forward_f32_v1",
            "symbol": "molt_symbol_a",
        }
    }
    export_b = {
        "nativepkg.ndimage.distance_transform_edt": {
            "module": "nativepkg.ndimage",
            "name": "distance_transform_edt",
            "binding": "direct_symbol",
            "abi": "molt.forward_f32_v1",
            "symbol": "molt_symbol_b",
        }
    }

    digest_a = cli_module_cache._module_lowering_context_digest_for_module(
        "main",
        module_path,
        source_lease=source_lease,
        native_callable_exports=export_a,
        **common,
        module_source_role="user",
        namespace_premise=None,
    )
    digest_b = cli_module_cache._module_lowering_context_digest_for_module(
        "main",
        module_path,
        source_lease=source_lease,
        native_callable_exports=export_b,
        **common,
        module_source_role="user",
        namespace_premise=None,
    )

    assert digest_a is not None
    assert digest_b is not None
    assert digest_a != digest_b

    roles: tuple[ModuleSourceRole, ...] = ("user", "stdlib")
    role_digests = {
        role: cli_module_cache._module_lowering_context_digest_for_module(
            "main",
            module_path,
            source_lease=source_lease,
            native_callable_exports=export_a,
            module_source_role=role,
            **common,
            namespace_premise=None,
        )
        for role in roles
    }
    assert role_digests["user"] == digest_a
    assert all(digest is not None for digest in role_digests.values())
    assert len(set(role_digests.values())) == len(roles)


def test_module_lowering_context_digest_includes_native_python_exports(
    tmp_path: Path,
) -> None:
    module_path = tmp_path / "main.py"
    module_path.write_text("pass\n", encoding="utf-8")
    source_lease = cli_module_source._ModuleSourceLease.path_backed(module_path)
    common: dict[str, object] = {
        "logical_source_path": "/tmp/main.py",
        "module_execution_kind": "imported",
        "known_classes_snapshot": {},
        "type_hint_policy": "ignore",
        "type_facts": None,
        "enable_phi": True,
        "known_modules": {"main", "nativepkg.ndimage"},
        "direct_call_modules": {"main"},
        "stdlib_allowlist": set(),
        "module_functions": {},
        "module_chunking": False,
        "module_chunk_max_ops": 0,
        "module_dep_closures": {
            "main": frozenset({"main", "nativepkg.ndimage"}),
            "nativepkg.ndimage": frozenset({"nativepkg.ndimage"}),
        },
    }

    digest_a = cli_module_cache._module_lowering_context_digest_for_module(
        "main",
        module_path,
        source_lease=source_lease,
        native_python_exports={"nativepkg.ndimage.distance_transform_edt"},
        **common,
        module_source_role="user",
        namespace_premise=None,
    )
    digest_b = cli_module_cache._module_lowering_context_digest_for_module(
        "main",
        module_path,
        source_lease=source_lease,
        native_python_exports={"nativepkg.ndimage.gaussian_filter"},
        **common,
        module_source_role="user",
        namespace_premise=None,
    )

    assert digest_a is not None
    assert digest_b is not None
    assert digest_a != digest_b


def test_module_lowering_context_digest_includes_target_sys_platform(
    tmp_path: Path,
) -> None:
    module_path = tmp_path / "main.py"
    module_path.write_text("pass\n", encoding="utf-8")
    source_lease = cli_module_source._ModuleSourceLease.path_backed(module_path)
    common: dict[str, object] = {
        "logical_source_path": "/tmp/main.py",
        "module_execution_kind": "imported",
        "known_classes_snapshot": {},
        "type_hint_policy": "ignore",
        "type_facts": None,
        "enable_phi": True,
        "known_modules": {"main", "sys"},
        "direct_call_modules": {"main"},
        "stdlib_allowlist": set(),
        "module_functions": {},
        "module_chunking": False,
        "module_chunk_max_ops": 0,
        "module_dep_closures": {
            "main": frozenset({"main", "sys"}),
            "sys": frozenset({"sys"}),
        },
    }

    digest_wasm = cli_module_cache._module_lowering_context_digest_for_module(
        "main",
        module_path,
        source_lease=source_lease,
        target_sys_platform="wasm",
        **common,
        module_source_role="user",
        namespace_premise=None,
    )
    digest_darwin = cli_module_cache._module_lowering_context_digest_for_module(
        "main",
        module_path,
        source_lease=source_lease,
        target_sys_platform="darwin",
        **common,
        module_source_role="user",
        namespace_premise=None,
    )

    assert digest_wasm is not None
    assert digest_darwin is not None
    assert digest_wasm != digest_darwin


def test_module_lowering_context_digest_includes_scoped_execution_kind(
    tmp_path: Path,
) -> None:
    module_path = tmp_path / "main.py"
    module_path.write_text(
        "from helpers import cpu_profile\ndef run():\n    return cpu_profile('x')\n",
        encoding="utf-8",
    )
    common: dict[str, object] = {
        "logical_source_path": str(module_path),
        "module_execution_kind": "imported",
        "known_classes_snapshot": {},
        "type_hint_policy": "ignore",
        "type_facts": None,
        "enable_phi": True,
        "known_modules": {"main", "helpers"},
        "stdlib_allowlist": set(),
        "module_chunking": False,
        "module_chunk_max_ops": 0,
        "module_dep_closures": {"main": frozenset({"main", "helpers"})},
    }

    sync_digest = cli_module_cache._module_lowering_context_digest_for_module(
        "main",
        module_path,
        source_lease=cli_module_source._ModuleSourceLease.path_backed(module_path),
        module_functions={
            "helpers": {
                "cpu_profile": module_function("cpu_profile", unambiguous_symbol=False)
            }
        },
        **common,
        module_source_role="user",
        namespace_premise=None,
    )
    gen_digest = cli_module_cache._module_lowering_context_digest_for_module(
        "main",
        module_path,
        source_lease=cli_module_source._ModuleSourceLease.path_backed(module_path),
        module_functions={
            "helpers": {
                "cpu_profile": module_function(
                    "cpu_profile", kind=FunctionKind.GENERATOR, unambiguous_symbol=False
                )
            }
        },
        **common,
        module_source_role="user",
        namespace_premise=None,
    )

    assert sync_digest is not None
    assert gen_digest is not None
    assert sync_digest != gen_digest


def test_module_lowering_context_digest_ignores_type_facts_metadata_noise(
    tmp_path: Path,
) -> None:
    module_path = tmp_path / "main.py"
    module_path.write_text("pass\n", encoding="utf-8")
    source_lease = cli_module_source._ModuleSourceLease.path_backed(module_path)
    facts_a = TypeFacts(
        created_at="2026-04-09T00:00:00Z",
        tool="facts-a",
        strict=True,
        modules={
            "main": ModuleFacts(
                globals={"VALUE": Fact(type="int", trust="trusted")},
            )
        },
    )
    facts_b = TypeFacts(
        created_at="2026-04-10T00:00:00Z",
        tool="facts-b",
        strict=True,
        modules={
            "main": ModuleFacts(
                globals={"VALUE": Fact(type="int", trust="trusted")},
            )
        },
    )

    digest_a = cli_module_cache._module_lowering_context_digest_for_module(
        "main",
        module_path,
        source_lease=source_lease,
        logical_source_path="/tmp/main.py",
        module_execution_kind="imported",
        known_classes_snapshot={},
        type_hint_policy="trust",
        type_facts=facts_a,
        enable_phi=True,
        known_modules={"main"},
        stdlib_allowlist=set(),
        module_functions={},
        module_chunking=False,
        module_chunk_max_ops=0,
        module_dep_closures={"main": frozenset({"main"})},
        scoped_inputs=cli_models._ScopedLoweringInputView(
            body_selection=ModuleBodySelection("complete_source"),
            known_modules=("main",),
            module_functions={},
            type_facts=facts_a,
        ),
        scoped_known_classes={},
        module_source_role="user",
        namespace_premise=None,
    )
    digest_b = cli_module_cache._module_lowering_context_digest_for_module(
        "main",
        module_path,
        source_lease=source_lease,
        logical_source_path="/tmp/main.py",
        module_execution_kind="imported",
        known_classes_snapshot={},
        type_hint_policy="trust",
        type_facts=facts_b,
        enable_phi=True,
        known_modules={"main"},
        stdlib_allowlist=set(),
        module_functions={},
        module_chunking=False,
        module_chunk_max_ops=0,
        module_dep_closures={"main": frozenset({"main"})},
        scoped_inputs=cli_models._ScopedLoweringInputView(
            body_selection=ModuleBodySelection("complete_source"),
            known_modules=("main",),
            module_functions={},
            type_facts=facts_b,
        ),
        scoped_known_classes={},
        module_source_role="user",
        namespace_premise=None,
    )

    assert digest_a is not None
    assert len(digest_a.digest) == 64
    assert digest_a == digest_b


@pytest.mark.usefixtures("host_syntax_facts")
@pytest.mark.long_pole
@pytest.mark.usefixtures("real_syntax_facts_producer")
def test_parallel_build_reuses_cached_lowering_across_parallel_builds(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    project = tmp_path / "project"
    project.mkdir()
    (project / "pyproject.toml").write_text(
        '[project]\nname = "demo"\nversion = "0.1.0"\n', encoding="utf-8"
    )
    entry = project / "main.py"
    entry.write_text(
        "from __future__ import division\n"
        "import alpha\nimport beta\nprint(alpha.VALUE + beta.VALUE)\n",
        encoding="utf-8",
    )
    (project / "alpha.py").write_text(
        "from __future__ import division\nVALUE = 1\n", encoding="utf-8"
    )
    (project / "beta.py").write_text(
        "from __future__ import division\nVALUE = 2\n", encoding="utf-8"
    )

    build_state_root = tmp_path / "build-state"
    cache_root = tmp_path / "cache"
    backend_bin = tmp_path / "fake-backend"
    backend_bin.write_text("", encoding="utf-8")

    monkeypatch.setenv("MOLT_PROJECT_ROOT", str(ROOT))
    monkeypatch.setenv("CARGO_TARGET_DIR", str(build_state_root / "cargo-target"))
    monkeypatch.setenv("MOLT_CACHE", str(cache_root))
    monkeypatch.setattr(cli_build_inputs, "_find_project_root", lambda start: project)
    # Declare the capacity required by this parallel scheduling oracle.
    monkeypatch.setenv("MOLT_FRONTEND_PARALLEL_MODULES", "2")
    monkeypatch.setenv(host_capacity.MEMORY_SLICE_ENV, str(4 * 1024**3))
    monkeypatch.setattr(host_capacity, "cpu_count", lambda: 4)
    monkeypatch.setattr(
        host_capacity, "_probe_memory_bytes", lambda: (8 * 1024**3, 6 * 1024**3)
    )
    monkeypatch.setenv("MOLT_FRONTEND_PARALLEL_MIN_MODULES", "2")
    monkeypatch.setenv("MOLT_FRONTEND_PARALLEL_MIN_PREDICTED_COST", "0")
    monkeypatch.setenv("MOLT_FRONTEND_PARALLEL_TARGET_COST_PER_WORKER", "1")
    monkeypatch.setattr(cli_backend_compile, "_backend_daemon_enabled", lambda: False)
    monkeypatch.setattr(
        cli_backend_compile, "_backend_bin_path", lambda *args, **kwargs: backend_bin
    )
    monkeypatch.setattr(
        cli_backend_binary, "_ensure_backend_binary", _fake_backend_ensure_success
    )
    _install_fake_backend_compile(monkeypatch)

    submit_calls = 0

    class _FakeFuture:
        def __init__(self, payload: dict[str, object]) -> None:
            self._payload = payload

        def result(self) -> dict[str, object]:
            return cli_frontend_worker._frontend_lower_module_worker(self._payload)

    class _FakeExecutor:
        def __init__(
            self,
            *,
            max_workers: int,
            mp_context: BaseContext,
            initializer: Callable[..., object] | None = None,
            initargs: tuple[object, ...] = (),
        ) -> None:
            assert max_workers == 2
            self.max_workers = max_workers
            assert mp_context.get_start_method() == "spawn"
            # Its in-process worker starts the way a pool worker does.
            if initializer is not None:
                initializer(*initargs)

        def __enter__(self) -> "_FakeExecutor":
            return self

        def __exit__(
            self,
            exc_type: object,
            exc: object,
            tb: object,
        ) -> bool:
            return False

        def shutdown(self, wait: bool = True, cancel_futures: bool = False) -> None:
            del wait, cancel_futures

        def submit(self, fn: object, payload: dict[str, object]) -> _FakeFuture:
            nonlocal submit_calls
            submit_calls += 1
            assert fn is cli_frontend_worker._frontend_lower_module_worker
            return _FakeFuture(payload)

    monkeypatch.setattr(cli_frontend_execution, "ProcessPoolExecutor", _FakeExecutor)
    first_stdout = io.StringIO()
    with contextlib.redirect_stdout(first_stdout):
        rc = cli_build_command.build(
            BuildRequest(
                file_path=str(entry),
                emit="obj",
                output=str(tmp_path / "first.o"),
                profile="dev",
                deterministic=False,
                json_output=True,
                diagnostics=True,
            )
        )
    assert rc == 0, first_stdout.getvalue()
    first_submit_calls = submit_calls
    assert first_submit_calls >= 2

    submit_calls = 0
    second_stdout = io.StringIO()
    with contextlib.redirect_stdout(second_stdout):
        rc = cli_build_command.build(
            BuildRequest(
                file_path=str(entry),
                emit="obj",
                output=str(tmp_path / "second.o"),
                profile="dev",
                deterministic=False,
                json_output=True,
                diagnostics=True,
            )
        )
    assert rc == 0, second_stdout.getvalue()
    assert 0 <= submit_calls < first_submit_calls

    payload = json.loads(second_stdout.getvalue())
    compile_diagnostics = payload["data"]["compile_diagnostics"]
    lowering_cache = compile_diagnostics["frontend_lowering_cache"]
    assert lowering_cache["hits"] > 0
    assert lowering_cache["message"].startswith("lowering cache: ")
    worker_modes = {
        item["mode"]
        for item in compile_diagnostics["frontend_parallel"]["worker_timings"]
    }
    assert "parallel_cache_hit" in worker_modes
    cache_hit_items = [
        item
        for item in compile_diagnostics["frontend_parallel"]["worker_timings"]
        if item["mode"] == "parallel_cache_hit"
    ]
    assert cache_hit_items
    assert all(item["exec_ms"] == 0.0 for item in cache_hit_items)
    assert any(item.get("reused_ms", 0.0) >= 0.0 for item in cache_hit_items)


@pytest.mark.usefixtures("host_syntax_facts")
@pytest.mark.usefixtures("isolated_frontend_state")
@pytest.mark.long_pole
@pytest.mark.usefixtures("real_syntax_facts_producer")
@pytest.mark.parametrize("rust_initializers", [False, True], ids=["python", "rust"])
def test_parallel_build_reuses_dependent_cache_after_stable_interface_change(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, rust_initializers: bool
) -> None:
    project = tmp_path / "project"
    project.mkdir()
    (project / "pyproject.toml").write_text(
        '[project]\nname = "demo"\nversion = "0.1.0"\n', encoding="utf-8"
    )
    # Keep two Python dependents at the same depth even when Rust owns both leaves.
    entry = project / "driver.py"
    entry.write_text("import main\nimport peer\n", encoding="utf-8")
    for module, op in (("main", "+"), ("peer", "-")):
        (project / f"{module}.py").write_text(
            "from __future__ import division\n"
            f"import alpha\nimport beta\nprint(alpha.VALUE {op} beta.VALUE)\n",
            encoding="utf-8",
        )
    alpha = project / "alpha.py"
    # A non-annotation future feature requires the Python worker.
    prefix = "" if rust_initializers else "from __future__ import division\n"
    alpha.write_text(f"{prefix}VALUE = 1\n", encoding="utf-8")
    (project / "beta.py").write_text(f"{prefix}VALUE = 2\n", encoding="utf-8")

    build_state_root = tmp_path / "build-state"
    cache_root = tmp_path / "cache"
    backend_bin = tmp_path / "fake-backend"
    backend_bin.write_text("", encoding="utf-8")

    monkeypatch.setenv("MOLT_PROJECT_ROOT", str(ROOT))
    monkeypatch.setenv("CARGO_TARGET_DIR", str(build_state_root / "cargo-target"))
    monkeypatch.setenv("MOLT_CACHE", str(cache_root))
    monkeypatch.setattr(cli_build_inputs, "_find_project_root", lambda start: project)
    # Declare the capacity required by this parallel scheduling oracle.
    monkeypatch.setenv("MOLT_FRONTEND_PARALLEL_MODULES", "2")
    monkeypatch.setenv(host_capacity.MEMORY_SLICE_ENV, str(4 * 1024**3))
    monkeypatch.setattr(host_capacity, "cpu_count", lambda: 4)
    monkeypatch.setattr(
        host_capacity, "_probe_memory_bytes", lambda: (8 * 1024**3, 6 * 1024**3)
    )
    monkeypatch.setenv("MOLT_FRONTEND_PARALLEL_MIN_MODULES", "2")
    monkeypatch.setenv("MOLT_FRONTEND_PARALLEL_MIN_PREDICTED_COST", "0")
    monkeypatch.setenv("MOLT_FRONTEND_PARALLEL_TARGET_COST_PER_WORKER", "1")
    monkeypatch.setattr(cli_backend_compile, "_backend_daemon_enabled", lambda: False)
    monkeypatch.setattr(
        cli_backend_compile, "_backend_bin_path", lambda *args, **kwargs: backend_bin
    )
    monkeypatch.setattr(
        cli_backend_binary, "_ensure_backend_binary", _fake_backend_ensure_success
    )
    _install_fake_backend_compile(monkeypatch)

    class _FakeFuture:
        def __init__(self, payload: dict[str, object]) -> None:
            self._payload = payload

        def result(self) -> dict[str, object]:
            return cli_frontend_worker._frontend_lower_module_worker(self._payload)

    class _FakeExecutor:
        def __init__(
            self,
            *,
            max_workers: int,
            mp_context: BaseContext,
            initializer: Callable[..., object] | None = None,
            initargs: tuple[object, ...] = (),
        ) -> None:
            assert max_workers == 2
            self.max_workers = max_workers
            assert mp_context.get_start_method() == "spawn"
            # Its in-process worker starts the way a pool worker does.
            if initializer is not None:
                initializer(*initargs)

        def __enter__(self) -> "_FakeExecutor":
            return self

        def __exit__(
            self,
            exc_type: object,
            exc: object,
            tb: object,
        ) -> bool:
            return False

        def shutdown(self, wait: bool = True, cancel_futures: bool = False) -> None:
            del wait, cancel_futures

        def submit(self, fn: object, payload: dict[str, object]) -> _FakeFuture:
            assert fn is cli_frontend_worker._frontend_lower_module_worker
            return _FakeFuture(payload)

    monkeypatch.setattr(cli_frontend_execution, "ProcessPoolExecutor", _FakeExecutor)

    first_stdout = io.StringIO()
    with contextlib.redirect_stdout(first_stdout):
        rc = cli_build_command.build(
            BuildRequest(
                file_path=str(entry),
                emit="obj",
                output=str(tmp_path / "first.o"),
                profile="dev",
                deterministic=False,
                json_output=True,
                diagnostics=True,
            )
        )
    assert rc == 0, first_stdout.getvalue()

    alpha.write_text(f"{prefix}VALUE = 10\n", encoding="utf-8")

    def forbidden_executor(**_: object) -> None:
        pytest.fail("a single cache miss must not start a frontend worker pool")

    monkeypatch.setattr(
        cli_frontend_execution, "ProcessPoolExecutor", forbidden_executor
    )

    second_stdout = io.StringIO()
    with contextlib.redirect_stdout(second_stdout):
        rc = cli_build_command.build(
            BuildRequest(
                file_path=str(entry),
                emit="obj",
                output=str(tmp_path / "second.o"),
                profile="dev",
                deterministic=False,
                json_output=True,
                diagnostics=True,
            )
        )
    assert rc == 0, second_stdout.getvalue()

    payload = json.loads(second_stdout.getvalue())
    compile_diagnostics = payload["data"]["compile_diagnostics"]
    worker_modes_by_module = {
        item["module"]: item["mode"]
        for item in compile_diagnostics["frontend_parallel"]["worker_timings"]
    }

    if rust_initializers:
        parallel = compile_diagnostics["frontend_parallel"]
        assert {"alpha", "beta"} <= set(parallel["rust_module_initializer_owners"])
        assert worker_modes_by_module["alpha"] == "rust_module_initializer"
        assert worker_modes_by_module["beta"] == "rust_module_initializer"
    else:
        assert worker_modes_by_module["alpha"] == "serial"
    assert worker_modes_by_module["main"] == "parallel_cache_hit"
    assert worker_modes_by_module["peer"] == "parallel_cache_hit"


@pytest.mark.usefixtures("host_syntax_facts")
@pytest.mark.long_pole
@pytest.mark.usefixtures("real_syntax_facts_producer")
def test_parallel_build_allows_scoped_type_facts(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    project = tmp_path / "project"
    project.mkdir()
    (project / "pyproject.toml").write_text(
        '[project]\nname = "demo"\nversion = "0.1.0"\n', encoding="utf-8"
    )
    entry = project / "main.py"
    entry.write_text(
        "from __future__ import division\n"
        "import alpha\nimport beta\nprint(alpha.VALUE + beta.VALUE)\n",
        encoding="utf-8",
    )
    (project / "alpha.py").write_text(
        "from __future__ import division\nVALUE = 1\n", encoding="utf-8"
    )
    (project / "beta.py").write_text(
        "from __future__ import division\nVALUE = 2\n", encoding="utf-8"
    )

    build_state_root = tmp_path / "build-state"
    cache_root = tmp_path / "cache"
    backend_bin = tmp_path / "fake-backend"
    backend_bin.write_text("", encoding="utf-8")

    monkeypatch.setenv("MOLT_PROJECT_ROOT", str(ROOT))
    monkeypatch.setenv("CARGO_TARGET_DIR", str(build_state_root / "cargo-target"))
    monkeypatch.setenv("MOLT_CACHE", str(cache_root))
    monkeypatch.setattr(cli_build_inputs, "_find_project_root", lambda start: project)
    # Declare the capacity required by this parallel scheduling oracle.
    monkeypatch.setenv("MOLT_FRONTEND_PARALLEL_MODULES", "2")
    monkeypatch.setenv(host_capacity.MEMORY_SLICE_ENV, str(4 * 1024**3))
    monkeypatch.setattr(host_capacity, "cpu_count", lambda: 4)
    monkeypatch.setattr(
        host_capacity, "_probe_memory_bytes", lambda: (8 * 1024**3, 6 * 1024**3)
    )
    monkeypatch.setenv("MOLT_FRONTEND_PARALLEL_MIN_MODULES", "2")
    monkeypatch.setenv("MOLT_FRONTEND_PARALLEL_MIN_PREDICTED_COST", "0")
    monkeypatch.setenv("MOLT_FRONTEND_PARALLEL_TARGET_COST_PER_WORKER", "1")
    monkeypatch.setattr(cli_backend_compile, "_backend_daemon_enabled", lambda: False)
    monkeypatch.setattr(
        cli_backend_compile, "_backend_bin_path", lambda *args, **kwargs: backend_bin
    )
    monkeypatch.setattr(
        cli_backend_binary, "_ensure_backend_binary", _fake_backend_ensure_success
    )
    _install_fake_backend_compile(monkeypatch)

    captured_payloads: list[dict[str, object]] = []

    class _FakeFuture:
        def __init__(self, payload: dict[str, object]) -> None:
            self._payload = payload

        def result(self) -> dict[str, object]:
            return cli_frontend_worker._frontend_lower_module_worker(self._payload)

    class _FakeExecutor:
        def __init__(
            self,
            *,
            max_workers: int,
            mp_context: BaseContext,
            initializer: Callable[..., object] | None = None,
            initargs: tuple[object, ...] = (),
        ) -> None:
            assert max_workers == 2
            self.max_workers = max_workers
            assert mp_context.get_start_method() == "spawn"
            # Its in-process worker starts the way a pool worker does.
            if initializer is not None:
                initializer(*initargs)

        def __enter__(self) -> "_FakeExecutor":
            return self

        def __exit__(self, exc_type: object, exc: object, tb: object) -> bool:
            return False

        def shutdown(self, wait: bool = True, cancel_futures: bool = False) -> None:
            del wait, cancel_futures

        def submit(self, fn: object, payload: dict[str, object]) -> _FakeFuture:
            assert fn is cli_frontend_worker._frontend_lower_module_worker
            captured_payloads.append(payload)
            return _FakeFuture(payload)

    monkeypatch.setattr(cli_frontend_execution, "ProcessPoolExecutor", _FakeExecutor)

    type_facts = TypeFacts(
        modules={
            "main": ModuleFacts(globals={"ENTRY": Fact(type="int", trust="trusted")}),
            "alpha": ModuleFacts(globals={"VALUE": Fact(type="int", trust="trusted")}),
            "beta": ModuleFacts(globals={"VALUE": Fact(type="int", trust="trusted")}),
            "unrelated": ModuleFacts(
                globals={"NOPE": Fact(type="bytes", trust="trusted")}
            ),
        }
    )
    facts_path = tmp_path / "type_facts.json"
    facts_path.write_text(json.dumps(type_facts.to_dict()), encoding="utf-8")

    stdout = io.StringIO()
    with contextlib.redirect_stdout(stdout):
        rc = cli_build_command.build(
            BuildRequest(
                file_path=str(entry),
                emit="obj",
                output=str(tmp_path / "typed.o"),
                type_facts_path=str(facts_path),
                profile="dev",
                deterministic=False,
                json_output=True,
                diagnostics=True,
                type_hint_policy="trust",
            )
        )

    assert rc == 0, stdout.getvalue()
    assert captured_payloads, stdout.getvalue()
    for payload in captured_payloads:
        scoped = payload["type_facts"]
        assert isinstance(scoped, TypeFacts)
        assert "unrelated" not in scoped.modules
    compile_diagnostics = json.loads(stdout.getvalue())["data"]["compile_diagnostics"]
    assert compile_diagnostics["frontend_parallel"]["enabled"] is True
    assert compile_diagnostics["frontend_parallel"]["reason"] == "enabled"


@pytest.mark.usefixtures("host_syntax_facts")
@pytest.mark.usefixtures("real_syntax_facts_producer", "developer_host_context")
def test_build_one_shot_backend_compile_uses_ir_file_lease(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    import tempfile

    monkeypatch.setattr(tempfile, "tempdir", str(tmp_path))
    project = tmp_path / "project"
    project.mkdir()
    (project / "pyproject.toml").write_text(
        '[project]\nname = "demo"\nversion = "0.1.0"\n', encoding="utf-8"
    )
    entry = project / "main.py"
    entry.write_text("print('ok')\n", encoding="utf-8")

    build_state_root = tmp_path / "build-state"
    cache_root = tmp_path / "cache"
    backend_bin = tmp_path / "fake-backend"
    backend_bin.write_text("", encoding="utf-8")

    artifacts = tmp_path / "artifacts"
    monkeypatch.setenv("MOLT_EXT_ROOT", str(artifacts))
    monkeypatch.setenv("MOLT_PROJECT_ROOT", str(ROOT))
    monkeypatch.setenv("CARGO_TARGET_DIR", str(build_state_root / "cargo-target"))
    monkeypatch.setenv("MOLT_CACHE", str(cache_root))
    monkeypatch.setattr(cli_build_inputs, "_find_project_root", lambda start: project)
    monkeypatch.setenv("MOLT_FRONTEND_PARALLEL_MODULES", "0")
    monkeypatch.setattr(cli_backend_compile, "_backend_daemon_enabled", lambda: False)
    monkeypatch.setattr(
        cli_backend_compile, "_backend_bin_path", lambda *args, **kwargs: backend_bin
    )
    monkeypatch.setattr(
        cli_backend_binary, "_ensure_backend_binary", _fake_backend_ensure_success
    )
    backend_inputs: list[bytes | None] = []
    backend_ir_files: list[Path] = []
    _install_fake_backend_compile(
        monkeypatch,
        backend_inputs=backend_inputs,
        backend_ir_files=backend_ir_files,
    )

    rc = cli_build_command.build(
        BuildRequest(
            file_path=str(entry),
            emit="obj",
            output=str(tmp_path / "out.o"),
            profile="dev",
            deterministic=False,
            json_output=False,
        )
    )

    captured = capsys.readouterr()
    assert rc == 0, captured.out + captured.err
    assert len(backend_inputs) == 1
    assert backend_inputs[0] is None
    assert len(backend_ir_files) == 1
    assert backend_ir_files[0].parent == (
        artifacts.resolve() / "tmp" / "backend-ir-leases"
    )
    assert not backend_ir_files[0].exists()


@pytest.mark.usefixtures("host_syntax_facts")
@pytest.mark.usefixtures("real_syntax_facts_producer")
def test_build_skips_daemon_preflight_when_socket_exists(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    project = tmp_path / "project"
    project.mkdir()
    (project / "pyproject.toml").write_text(
        '[project]\nname = "demo"\nversion = "0.1.0"\n', encoding="utf-8"
    )
    entry = project / "main.py"
    entry.write_text("print('ok')\n", encoding="utf-8")

    build_state_root = tmp_path / "build-state"
    cache_root = tmp_path / "cache"
    backend_bin = tmp_path / "fake-backend"
    backend_bin.write_text("", encoding="utf-8")
    daemon_socket = tmp_path / "daemon.sock"
    daemon_socket.write_text("", encoding="utf-8")

    monkeypatch.setenv("MOLT_PROJECT_ROOT", str(ROOT))
    monkeypatch.setenv("CARGO_TARGET_DIR", str(build_state_root / "cargo-target"))
    monkeypatch.setenv("MOLT_CACHE", str(cache_root))
    monkeypatch.setattr(cli_build_inputs, "_find_project_root", lambda start: project)
    monkeypatch.setenv("MOLT_FRONTEND_PARALLEL_MODULES", "0")
    monkeypatch.setattr(cli_backend_compile, "_backend_daemon_enabled", lambda: True)
    monkeypatch.setattr(
        cli_backend_compile, "_backend_bin_path", lambda *args, **kwargs: backend_bin
    )
    monkeypatch.setattr(
        cli_backend_binary, "_ensure_backend_binary", _fake_backend_ensure_success
    )
    monkeypatch.setattr(
        cli_backend_compile,
        "_backend_daemon_socket_path",
        lambda *args, **kwargs: daemon_socket,
    )
    # _start_backend_daemon is always called now (socket existence is
    # checked internally).  Stub it to report the daemon as ready.
    monkeypatch.setattr(
        cli_backend_compile,
        "_start_backend_daemon",
        lambda *args, **kwargs: True,
    )
    _install_fake_backend_compile(monkeypatch)

    compile_calls = 0

    def fake_compile_with_backend_daemon(
        socket_path: Path,
        **kwargs: object,
    ) -> _BackendDaemonCompileResult:
        nonlocal compile_calls
        compile_calls += 1
        assert socket_path == daemon_socket
        backend_output = cast(Path, kwargs["backend_output"])
        backend_output.parent.mkdir(parents=True, exist_ok=True)
        backend_output.write_bytes(native_relocatable_object(symbols=("molt_main",)))
        return _BackendDaemonCompileResult(
            ok=True,
            error=None,
            health=None,
            cached=False,
            cache_tier=None,
            output_written=True,
            output_exists=True,
        )

    monkeypatch.setattr(
        cli_backend_compile,
        "_compile_with_backend_daemon",
        fake_compile_with_backend_daemon,
    )

    stdout = io.StringIO()
    with contextlib.redirect_stdout(stdout):
        rc = cli_build_command.build(
            BuildRequest(
                file_path=str(entry),
                emit="obj",
                output=str(tmp_path / "out.o"),
                profile="dev",
                deterministic=False,
                json_output=True,
                diagnostics=True,
            )
        )

    assert rc == 0, stdout.getvalue()
    assert compile_calls == 1


@pytest.mark.usefixtures("host_syntax_facts")
@pytest.mark.usefixtures("real_syntax_facts_producer")
def test_build_emit_obj_does_not_route_stdlib_object_env_from_helper(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    project = tmp_path / "project"
    project.mkdir()
    (project / "pyproject.toml").write_text(
        '[project]\nname = "demo"\nversion = "0.1.0"\n', encoding="utf-8"
    )
    entry = project / "main.py"
    entry.write_text("print('ok')\n", encoding="utf-8")

    build_state_root = tmp_path / "build-state"
    cache_root = tmp_path / "cache"
    backend_bin = tmp_path / "fake-backend"
    backend_bin.write_text("", encoding="utf-8")

    def unexpected_stdlib_object_cache_path(*args: object, **kwargs: object) -> Path:
        pytest.fail("Explicit object output must not request a shared stdlib artifact")

    monkeypatch.setenv("MOLT_PROJECT_ROOT", str(ROOT))
    monkeypatch.setenv("CARGO_TARGET_DIR", str(build_state_root / "cargo-target"))
    monkeypatch.setenv("MOLT_CACHE", str(cache_root))
    partition_env = {
        "MOLT_STDLIB_OBJ": str(cache_root / "ambient-stdlib.o"),
        "MOLT_STDLIB_CACHE_KEY": "ambient-key",
        "MOLT_STDLIB_CACHE_MANIFEST": '{"cache_key":"ambient-key"}',
        "MOLT_STDLIB_MODULES": '["ambient_mod"]',
    }
    for key, value in partition_env.items():
        monkeypatch.setenv(key, value)
    monkeypatch.setattr(cli_build_inputs, "_find_project_root", lambda start: project)
    monkeypatch.setenv("MOLT_FRONTEND_PARALLEL_MODULES", "0")
    monkeypatch.setattr(cli_backend_compile, "_backend_daemon_enabled", lambda: False)
    monkeypatch.setattr(
        cli_backend_compile, "_backend_bin_path", lambda *args, **kwargs: backend_bin
    )
    monkeypatch.setattr(
        cli_backend_binary, "_ensure_backend_binary", _fake_backend_ensure_success
    )
    monkeypatch.setattr(
        cli_backend_cache_setup,
        "_stdlib_object_cache_path",
        unexpected_stdlib_object_cache_path,
    )
    seen_envs: list[dict[str, str] | None] = []
    _install_fake_backend_compile(monkeypatch, seen_envs=seen_envs)

    rc = cli_build_command.build(
        BuildRequest(
            file_path=str(entry),
            emit="obj",
            output=str(tmp_path / "out.o"),
            profile="dev",
            deterministic=False,
            json_output=False,
        )
    )

    captured = capsys.readouterr()
    assert rc == 0, captured.out + captured.err
    assert seen_envs and seen_envs[0] is not None
    seen_backend_env = seen_envs[0]
    assert partition_env.keys().isdisjoint(seen_backend_env)


def test_stdlib_object_cache_path_tracks_build_variant(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    ambient_cache_root = tmp_path / "ambient-cache"
    explicit_cache_root = tmp_path / "explicit-cache"
    monkeypatch.setenv("MOLT_CACHE", str(ambient_cache_root))

    base = cli_backend_cache._stdlib_object_cache_path(
        explicit_cache_root / "program.o", "a" * 64
    )
    same = cli_backend_cache._stdlib_object_cache_path(
        explicit_cache_root / "program.o", "a" * 64
    )
    changed = cli_backend_cache._stdlib_object_cache_path(
        explicit_cache_root / "program.o", "b" * 64
    )

    assert base is not None
    assert same == base
    assert changed is not None
    assert changed != base
    assert base == explicit_cache_root / "shared-stdlib" / ("a" * 64) / "stdlib.a"
    assert not base.parent.exists()
    assert not ambient_cache_root.exists()
    assert base.suffix == ".a"


def test_read_module_source_decodes_captured_utf8_without_reopening(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    source_path = tmp_path / "fast_utf8.py"
    source_path.write_text("value = 'hello'\n", encoding="utf-8")

    def fail_open(path: Path):  # type: ignore[no-untyped-def]
        raise AssertionError(f"tokenize.open should not run for {path}")

    monkeypatch.setattr(cli_module_source.tokenize, "open", fail_open)
    assert cli_module_source._read_module_source(source_path) == "value = 'hello'\n"


def test_read_module_source_decodes_captured_encoding_cookie(
    tmp_path: Path,
) -> None:
    source_path = tmp_path / "latin1_source.py"
    source_path.write_bytes(
        "# -*- coding: latin-1 -*-\nname = 'caf\xe9'\n".encode("latin-1")
    )
    assert (
        cli_module_source._read_module_source(source_path)
        == "# -*- coding: latin-1 -*-\nname = 'café'\n"
    )


def _compile_with_backend_daemon_non_wasm(
    socket_path: Path,
    *,
    ir: dict[str, object],
    backend_output: Path,
    synced_output: Path | None = None,
    target_triple: str | None,
    cache_key: str | None,
    function_cache_key: str | None,
    config_digest: str | None,
    skip_module_output_if_synced: bool = False,
    skip_function_output_if_synced: bool = False,
    stdlib_object_path: Path | None = None,
    stdlib_object_cache_key: str | None = None,
    stdlib_object_manifest: str | None = None,
    stdlib_modules_json: str | None = None,
    timeout: float | None,
    daemon_identity: BACKEND_EXECUTION._BackendDaemonIdentity | None = None,
) -> _BackendDaemonCompileResult:
    return BACKEND_EXECUTION._compile_with_backend_daemon(
        socket_path,
        project_root=backend_output.parent,
        program=BackendIrProgram(ir, CACHE_KEYS.FunctionDigests()),
        backend_output=backend_output,
        synced_output=synced_output,
        artifact_contract=resolve_backend_artifact_contract(
            target=admit_target(target_triple or "native"), emit_mode="bin"
        ),
        cache_key=cache_key,
        function_cache_key=function_cache_key,
        config_digest=config_digest,
        skip_module_output_if_synced=skip_module_output_if_synced,
        skip_function_output_if_synced=skip_function_output_if_synced,
        stdlib_object_path=stdlib_object_path,
        stdlib_object_cache_key=stdlib_object_cache_key,
        stdlib_object_manifest=stdlib_object_manifest,
        stdlib_modules_json=stdlib_modules_json,
        timeout=timeout,
        daemon_identity=daemon_identity,
        native_runtime_codegen_binding=transport_codegen_binding(
            backend_output.parent / "runtime-transport"
        ),
        request_environment=os.environ,
    )


def _test_backend_daemon_identity(
    pid: int,
    *,
    socket_path: Path,
    project_root: Path,
    backend_bin: Path | None = None,
    cargo_profile: str = "dev-fast",
    config_digest: str | None = None,
    slot_digest: str | None = None,
) -> BACKEND_EXECUTION._BackendDaemonIdentity:
    return BACKEND_EXECUTION._BackendDaemonIdentity(
        pid=pid,
        socket_path=socket_path,
        project_root=project_root,
        cargo_profile=cargo_profile,
        config_digest=config_digest,
        slot_digest=None
        if slot_digest is None
        else BACKEND_DAEMON_CUSTODY.BackendDaemonSlotDigest(slot_digest),
        backend_bin=backend_bin or project_root / "target" / "debug" / "molt-backend",
        created_at=1_700_000_000.0,
        started_at_ns=1_700_000_000_000_000_000 + pid,
        command=None,
    )


def _stub_backend_daemon_harness(monkeypatch: pytest.MonkeyPatch) -> None:
    class _NoopExecutionContext:
        def __init__(self, env: dict[str, str]) -> None:
            self.env = dict(env)

        def process_group_kwargs(self) -> dict[str, object]:
            return {}

        def start_repo_sentinel(self, *args: object, **kwargs: object) -> object:
            del args, kwargs
            return contextlib.nullcontext()

    class _NoopHarness:
        class HarnessExecutionContext:
            @staticmethod
            def from_env(
                prefix: str,
                env: dict[str, str],
                *,
                repo_root: Path,
            ) -> _NoopExecutionContext:
                del prefix, repo_root
                return _NoopExecutionContext(env)

    monkeypatch.setattr(
        BACKEND_EXECUTION,
        "_load_cli_harness_memory_guard",
        lambda project_root: _NoopHarness(),
    )


@pytest.mark.usefixtures("host_syntax_facts")
# Exercise the function-local import in pinned 3.12 collections and argparse.
# Their 3.15 sources also contain lazy imports, a separate discovery contract.
@pytest.mark.parametrize(
    ("module_name", "relative_path", "qualname", "required", "excluded"),
    [
        (
            "collections",
            "collections/__init__.py",
            ("UserDict", "copy"),
            {"copy"},
            {"warnings", "re"},
        ),
        (
            "email.message",
            "email/message.py",
            ("MIMEPart", "__init__"),
            {"email.policy"},
            {"email.generator"},
        ),
        (
            "argparse",
            "argparse.py",
            ("HelpFormatter", "_split_lines"),
            {"textwrap"},
            set(),
        ),
        (
            "unittest.case",
            "unittest/case.py",
            ("TestCase", "assertLogs"),
            {"unittest._log"},
            set(),
        ),
    ],
)
def test_source_owned_stdlib_body_scan_retains_exact_deferred_imports(
    module_name: str,
    relative_path: str,
    qualname: tuple[str, ...],
    required: set[str],
    excluded: set[str],
) -> None:
    from molt.compiler_analysis.python_source_keys import python_node_source_key

    target = TargetPythonVersion(3, 12, 0)
    lib = cli_module_graph._upstream_lib(target).lib
    tree_source = (lib / relative_path).read_text(encoding="utf-8")
    tree = ast.parse(tree_source)
    owner = tree
    for name in qualname:
        owner = next(
            node
            for node in owner.body
            if isinstance(node, (ast.ClassDef, ast.FunctionDef)) and node.name == name
        )
    initial = _source_import_scan._collect_imports_for_graph(
        tree,
        module_name=module_name,
        is_package=relative_path.endswith("__init__.py"),
        target_python=target,
        import_scan_mode="module_init",
        ast_digest_admission=seeded_admission(
            tree_source,
            tree,
            target_python=target,
            module_name=module_name,
            is_package=relative_path.endswith("__init__.py"),
        ),
    )
    body = _source_import_scan._collect_imports_for_graph(
        tree,
        module_name=module_name,
        is_package=relative_path.endswith("__init__.py"),
        target_python=target,
        import_scan_mode="module_init",
        source_owner=python_node_source_key(owner),
        ast_digest_admission=seeded_admission(
            tree_source,
            tree,
            target_python=target,
            module_name=module_name,
            is_package=relative_path.endswith("__init__.py"),
        ),
    )
    assert required.isdisjoint(
        set(initial.imports) | set(initial.dynamic_relative_import_candidates)
    )
    selected = set(body.imports) | set(body.dynamic_relative_import_candidates)
    assert required <= selected
    assert excluded.isdisjoint(selected)


@pytest.mark.usefixtures("host_syntax_facts")
def test_stdlib_module_init_scan_excludes_lazy_regex_and_struct_edges() -> None:
    # Check both sides of the boundary. Pinned CPython eagerly imports
    # several dependencies which the former bundled modules deferred.
    lib = cli_module_graph._upstream_lib(_DEFAULT_TARGET_PYTHON_VERSION).lib
    bundled = cli_module_resolution._stdlib_root_path()
    for root, module_name, required, excluded in (
        (lib, "glob", {"re"}, set()),
        (lib, "importlib.metadata", {"email", "re"}, {"csv", "zipfile"}),
        (lib, "importlib.metadata._text", {"re"}, set()),
        (lib, "logging.config", {"re", "struct"}, set()),
        (bundled, "typing_extensions", set(), {"re"}),
        (lib, "unittest", set(), {"re"}),
        (lib, "warnings", set(), {"re"}),
        (lib, "_py_warnings", set(), {"re"}),
        (lib, "gettext", set(), {"re", "struct"}),
    ):
        path = root.joinpath(*module_name.split(".")).with_suffix(".py")
        if not path.exists():
            path = root.joinpath(*module_name.split("."), "__init__.py")
        tree_source = path.read_text(encoding="utf-8")
        tree = ast.parse(tree_source)
        projection = _source_import_scan._collect_imports_for_graph(
            tree,
            module_name=module_name,
            is_package=path.name == "__init__.py",
            import_scan_mode="module_init",
            ast_digest_admission=seeded_admission(
                tree_source,
                tree,
                module_name=module_name,
                is_package=path.name == "__init__.py",
            ),
        )
        imports = set(projection.imports) | set(
            projection.dynamic_relative_import_candidates
        )
        if module_name == "importlib.metadata":
            # Prior imports can mutate package metadata. Keep lexical candidates
            # for graph discovery without granting runtime import custody.
            assert projection.requires_runtime_package_anchor
            assert (
                "importlib.metadata._functools"
                in projection.dynamic_relative_import_candidates
            )
            with pytest.raises(
                UnresolvedStaticImportError,
                match="requires explicit runtime import custody",
            ):
                _source_import_scan._collect_imports(
                    tree,
                    module_name=module_name,
                    is_package=True,
                    import_scan_mode="module_init",
                )
        assert required <= imports, (module_name, required - imports)
        assert imports.isdisjoint(excluded), (
            f"{module_name} module-init imports leaked {sorted(imports & excluded)}"
        )


def test_build_reason_summary_is_stable() -> None:
    reasons = {
        "a": {"entry_closure"},
        "b": {"entry_closure", "core_closure"},
        "c": {"core_closure"},
    }
    summary = cli_build_diagnostics._build_reason_summary(reasons)
    assert summary == {"core_closure": 2, "entry_closure": 2}


def test_build_diagnostics_enabled_from_env(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setenv("MOLT_BUILD_DIAGNOSTICS", "1")
    assert cli_build_diagnostics._build_diagnostics_enabled()
    monkeypatch.setenv("MOLT_BUILD_DIAGNOSTICS", "0")
    assert not cli_build_diagnostics._build_diagnostics_enabled()


def test_build_allocation_diagnostics_enabled_from_env(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setenv("MOLT_BUILD_ALLOCATIONS", "1")
    assert cli_build_diagnostics._build_allocation_diagnostics_enabled()
    monkeypatch.setenv("MOLT_BUILD_ALLOCATIONS", "0")
    assert not cli_build_diagnostics._build_allocation_diagnostics_enabled()


def test_resolve_build_diagnostics_verbosity_aliases() -> None:
    assert cli_build_diagnostics._resolve_build_diagnostics_verbosity(None) == "default"
    assert (
        cli_build_diagnostics._resolve_build_diagnostics_verbosity("brief") == "summary"
    )
    assert (
        cli_build_diagnostics._resolve_build_diagnostics_verbosity("verbose") == "full"
    )
    assert (
        cli_build_diagnostics._resolve_build_diagnostics_verbosity("unknown")
        == "default"
    )


def test_phase_duration_map_orders_by_start() -> None:
    durations = cli_build_diagnostics._phase_duration_map(
        {"module_graph": 2.0, "resolve_entry": 1.0}, ended_at=10.0
    )
    assert durations["resolve_entry"] == 1.0
    assert durations["module_graph"] == 8.0


def test_resolve_build_diagnostics_path_relative_and_absolute(tmp_path: Path) -> None:
    rel = cli_build_diagnostics._resolve_build_diagnostics_path("diag.json", tmp_path)
    assert rel == tmp_path / "diag.json"
    abs_path = tmp_path / "absolute_diag.json"
    resolved_abs = cli_build_diagnostics._resolve_build_diagnostics_path(
        str(abs_path), tmp_path
    )
    assert resolved_abs == abs_path


def test_resolve_frontend_parallel_module_workers_from_env(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setattr(
        cli_frontend_parallel.host_capacity,
        "worker_count_from_samples",
        lambda **_kwargs: 6,
    )
    monkeypatch.delenv("MOLT_FRONTEND_PARALLEL_MODULES", raising=False)
    assert cli_frontend_parallel._resolve_frontend_parallel_module_workers() == 6

    monkeypatch.setenv("MOLT_FRONTEND_PARALLEL_MODULES", "0")
    assert cli_frontend_parallel._resolve_frontend_parallel_module_workers() == 0

    monkeypatch.setenv("MOLT_FRONTEND_PARALLEL_MODULES", "3")
    assert cli_frontend_parallel._resolve_frontend_parallel_module_workers() == 3

    monkeypatch.setenv("MOLT_FRONTEND_PARALLEL_MODULES", "auto")
    assert cli_frontend_parallel._resolve_frontend_parallel_module_workers() == 6


def test_choose_frontend_parallel_layer_workers_applies_policy_gates() -> None:
    decision = cli_frontend_parallel._choose_frontend_parallel_layer_workers(
        candidates=["a", "b"],
        module_source_role_by_module=dict.fromkeys(["a", "b"], "user"),
        module_costs=dict.fromkeys("ab", 4.0),
        max_workers=8,
        min_modules=3,
        min_predicted_cost=1.0,
        target_cost_per_worker=10.0,
    )
    assert decision["enabled"] is False
    assert decision["reason"] == "layer_module_count_below_min"

    decision = cli_frontend_parallel._choose_frontend_parallel_layer_workers(
        candidates=["a", "b", "c"],
        module_source_role_by_module=dict.fromkeys(["a", "b", "c"], "user"),
        module_costs=dict.fromkeys("abc", 4.0),
        max_workers=8,
        min_modules=2,
        min_predicted_cost=100_000.0,
        target_cost_per_worker=10.0,
    )
    assert decision["enabled"] is False
    assert decision["reason"] == "layer_predicted_cost_below_min"


def test_choose_frontend_parallel_layer_workers_scales_workers_by_cost() -> None:
    decision = cli_frontend_parallel._choose_frontend_parallel_layer_workers(
        candidates=["a", "b", "c", "d"],
        module_source_role_by_module=dict.fromkeys(["a", "b", "c", "d"], "user"),
        module_costs=dict.fromkeys("abcd", 40512.0),
        max_workers=6,
        min_modules=2,
        min_predicted_cost=1.0,
        target_cost_per_worker=50_000.0,
    )
    assert decision["enabled"] is True
    assert int(decision["workers"]) == 4


def test_serial_schedule_costs_only_source_jobs() -> None:
    details: list[dict[str, object]] = []
    serial = cli_frontend_parallel
    serial._append_frontend_serial_disabled_layer_detail(
        details,
        module_order=["bad", "valid"],
        serial_layer_state=serial._fresh_frontend_parallel_layer_state(),
        syntax_error_modules={
            "bad": cli_models.ModuleSyntaxErrorInfo(
                "SyntaxError", ("invalid syntax",), ()
            )
        },
        frontend_module_costs={"valid": 19.0},
        module_source_role_by_module={"bad": "stdlib", "valid": "user"},
        frontend_parallel_config=serial._resolve_frontend_parallel_config(
            module_count=1
        ),
        serial_layer_started_ns=0,
    )
    assert details[0]["module_count"] == 2
    assert details[0]["candidate_count"] == 1
    assert details[0]["predicted_cost_total"] == 19.0
    assert details[0]["stdlib_candidates"] == 0
    with pytest.raises(KeyError, match="missing"):
        serial._frontend_layer_static_metrics(
            ["missing"],
            frontend_module_costs={},
            module_source_role_by_module={"missing": "user"},
        )


def test_upstream_library_sources_own_their_bodies(tmp_path: Path) -> None:
    """The library half of a build is decided by the source's provider, never
    by the module's name: every body of the pinned Lib and of Molt's own
    providers is library, and a molt package module outside them is not."""
    upstream = tmp_path / "Lib"
    provider_root = cli_module_resolution._stdlib_root_path()
    metadata = cli_module_graph._build_module_graph_metadata(
        {
            "warnings": upstream / "warnings.py",
            "traceback": upstream / "traceback.py",
            "_weakref": provider_root / "_weakref.py",
            "molt.gpu.tensor": provider_root.parent / "gpu" / "tensor.py",
            "signal": tmp_path / "app" / "signal.py",
        },
        frontend_module_costs=dict.fromkeys(
            ("warnings", "traceback", "_weakref", "molt.gpu.tensor", "signal"), 1.0
        ),
        entry_module="app",
        entry_execution_kind="script",
        namespace_portions_by_module={},
        stdlib_root=provider_root,
        upstream_root=upstream,
    )
    assert cli_backend_cache._stdlib_modules(metadata) == {
        "warnings",
        "traceback",
        "_weakref",
    }


def test_build_module_graph_metadata_bundles_related_views(tmp_path: Path) -> None:
    module_graph = {
        "app_entry": tmp_path / "app.py",
        "pkg": tmp_path / "pkg" / "__init__.py",
    }
    metadata = cli_module_graph._build_module_graph_metadata(
        module_graph,
        entry_module="app_entry",
        entry_execution_kind="script",
        namespace_portions_by_module={"ns": (str(tmp_path / "ns"),)},
        frontend_module_costs={"app_entry": 524.0, "pkg": 1.0},
        stdlib_root=cli_module_resolution._stdlib_root_path(),
    )

    assert metadata.logical_source_path_by_module["pkg"] == str(module_graph["pkg"])
    assert metadata.namespace_portions_by_module == {"ns": (str(tmp_path / "ns"),)}
    assert "ns" not in metadata.logical_source_path_by_module
    assert metadata.module_is_package_by_module["pkg"] is True
    assert metadata.module_execution_kind_by_module == {
        "app_entry": "script",
        "pkg": "imported",
    }
    assert metadata.module_source_role_by_module == {
        "app_entry": "user",
        "pkg": "user",
    }
    assert metadata.frontend_module_costs["app_entry"] == 12.0 + 512.0


def test_module_lowering_metadata_view_reuses_precomputed_maps(tmp_path: Path) -> None:
    module_path = tmp_path / "pkg.py"
    module_path.write_text("VALUE = 1\n", encoding="utf-8")
    metadata = cli_module_graph._build_module_graph_metadata(
        {"pkg": module_path},
        frontend_module_costs={"pkg": 1.0},
        entry_module="pkg",
        entry_execution_kind="module",
        namespace_portions_by_module={},
        stdlib_root=cli_module_resolution._stdlib_root_path(),
    )

    view = cli_module_cache._module_lowering_metadata_view(
        "pkg",
        module_graph_metadata=metadata,
    )

    assert view.logical_source_path == str(module_path)
    assert view.is_package is False
    assert view.module_execution_kind == "module"
    assert view.module_source_role == "user"


def test_module_lowering_execution_view_bundles_metadata_and_scoped_state(
    tmp_path: Path,
) -> None:
    module_path = tmp_path / "main.py"
    module_path.write_text("import alpha\n", encoding="utf-8")
    metadata = cli_module_graph._build_module_graph_metadata(
        {"main": module_path, "alpha": tmp_path / "alpha.py"},
        frontend_module_costs={"main": 1.0, "alpha": 1.0},
        entry_module="main",
        entry_execution_kind="script",
        namespace_portions_by_module={},
        stdlib_root=cli_module_resolution._stdlib_root_path(),
    )
    execution_view = cli_module_cache._module_lowering_execution_view(
        "main",
        module_graph_metadata=metadata,
        known_modules={"main", "alpha"},
        module_functions={
            "main": {"run": module_function("run", unambiguous_symbol=False)}
        },
        type_facts=None,
        known_classes_snapshot={ClassId("main", "MainClass"): {"fields": {}}},
        module_dep_closures={"main": frozenset({"main", "alpha"})},
        known_modules_sorted=("alpha", "main"),
    )

    assert execution_view.metadata.logical_source_path == str(module_path)
    assert execution_view.scoped_inputs.known_modules == ("alpha", "main")
    assert execution_view.scoped_inputs.module_functions["main"]["run"].kind == "sync"
    assert set(execution_view.scoped_known_classes) == {ClassId("main", "MainClass")}


def test_choose_frontend_parallel_layer_workers_uses_precomputed_costs_and_flags() -> (
    None
):
    decision = cli_frontend_parallel._choose_frontend_parallel_layer_workers(
        candidates=["a", "b", "warnings"],
        module_costs={"a": 40000.0, "b": 40000.0, "warnings": 40000.0},
        module_source_role_by_module={"a": "user", "b": "user", "warnings": "stdlib"},
        max_workers=8,
        min_modules=2,
        min_predicted_cost=1.0,
        target_cost_per_worker=50000.0,
    )

    assert decision["enabled"] is True
    assert decision["workers"] == 3
    assert decision["stdlib_candidates"] == 1


def test_frontend_lower_module_worker_smoke(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    module_path = tmp_path / "worker_module.py"
    source = "class Deferred:\n    value: int\n"
    parsed_targets: list[tuple[int, int]] = []

    def parse_for_target(
        source_text: str,
        *,
        filename: str,
        target_python: TargetPythonVersion,
    ) -> ast.AST:
        parsed_targets.append(target_python.feature_version)
        return ast.parse(source_text, filename=filename)

    monkeypatch.setattr(
        cli_frontend_worker, "_parse_source_for_target", parse_for_target
    )
    payload = {
        "body_selection": {"kind": "complete_source", "roots": []},
        "module_name": "worker_module",
        "module_path": str(module_path),
        "source_lease": cli_module_source._ModuleSourceLease.inline(
            module_path, source
        ).worker_payload(),
        "type_hint_policy": "ignore",
        "module_execution_kind": "imported",
        "namespace_premise": None,
        "entry_module": None,
        "enable_phi": True,
        "known_modules": ["worker_module"],
        "direct_call_modules": ["worker_module"],
        "known_classes": {},
        "stdlib_allowlist": [],
        "module_functions": {},
        "module_chunking": False,
        "module_chunk_max_ops": 0,
        "target_python": "3.14",
        "module_source_role": "user",
    }
    result = cli_frontend_worker._frontend_lower_module_worker(payload)
    assert result["ok"] is True
    assert isinstance(result["functions"], list)
    assert isinstance(result["func_code_ids"], dict)
    assert isinstance(result["timings"]["total_s"], float)
    assert any("__annotate__" in function["name"] for function in result["functions"])
    assert parsed_targets == [(3, 14)]
    worker = result["worker"]
    assert isinstance(worker["pid"], int)
    assert worker["started_ns"] > 0
    assert worker["finished_ns"] >= worker["started_ns"]


def test_prepare_frontend_lowering_config_uses_tighter_native_chunk_default(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    source_path = tmp_path / "entry.py"
    source_path.write_text("print('ok')\n", encoding="utf-8")
    monkeypatch.delenv("MOLT_MODULE_CHUNK_OPS", raising=False)
    monkeypatch.delenv("MOLT_WASM_MODULE_CHUNK_OPS", raising=False)

    config, failure = cli_frontend_pipeline._prepare_frontend_lowering_config(
        analysis=prepare_entry_analysis(source_path),
        type_facts_path=None,
        type_hint_policy="ignore",
        module_graph={"entry": source_path},
        source_path=source_path,
        json_output=False,
        warnings=[],
        known_modules={"entry"},
        direct_call_modules={"entry"},
        native_callable_exports={},
        frontend_parallel_details={},
        frontend_phase_timeout=None,
    )

    assert failure is None
    assert config is not None
    assert config.module_chunking is True
    assert config.module_chunk_max_ops == 1400


def test_prepare_frontend_lowering_config_keeps_guarded_policy_for_external_imports(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    source_path = tmp_path / "entry.py"
    source_path.write_text(
        "from scipy.ndimage import distance_transform_edt\n", encoding="utf-8"
    )
    warnings: list[str] = []

    def fail_collect(*args: object, **kwargs: object) -> None:
        raise AssertionError("ty/type-fact collection must not run")

    monkeypatch.setattr(
        cli_frontend_pipeline._typecheck,
        "_run_ty_check",
        fail_collect,
    )

    config, failure = cli_frontend_pipeline._prepare_frontend_lowering_config(
        analysis=prepare_entry_analysis(source_path),
        type_facts_path=None,
        type_hint_policy="check",
        module_graph={"entry": source_path},
        source_path=source_path,
        json_output=True,
        warnings=warnings,
        known_modules={"entry", "scipy", "scipy.ndimage"},
        direct_call_modules={"entry"},
        native_callable_exports={},
        frontend_parallel_details={},
        frontend_phase_timeout=None,
    )

    assert failure is None
    assert config is not None
    assert config.type_facts is None
    assert warnings == []


def test_duration_ms_from_ns_clamps_and_converts() -> None:
    assert cli_build_diagnostics._duration_ms_from_ns(1_000_000, 2_500_000) == 1.5
    assert cli_build_diagnostics._duration_ms_from_ns(5, 4) == 0.0
    assert cli_build_diagnostics._duration_ms_from_ns("bad", 10) == 0.0


def test_emit_build_diagnostics_includes_frontend_parallel_layer_counters(
    capsys: pytest.CaptureFixture[str],
) -> None:
    cli_build_diagnostics._emit_build_diagnostics(
        diagnostics={
            "total_sec": 1.25,
            "frontend_parallel": {
                "enabled": True,
                "workers": 4,
                "mode": "process_pool",
                "reason": "enabled",
                "policy": {
                    "min_modules": 2,
                    "min_predicted_cost": 32768.0,
                    "target_cost_per_worker": 65536.0,
                },
                "layers": [
                    {
                        "index": 0,
                        "mode": "parallel",
                        "policy_reason": "enabled",
                        "module_count": 3,
                        "candidate_count": 3,
                        "workers": 3,
                        "queue_ms_total": 4.5,
                        "wait_ms_total": 2.0,
                        "exec_ms_total": 9.0,
                    }
                ],
                "worker_summary": {
                    "count": 3,
                    "queue_ms_total": 4.5,
                    "queue_ms_max": 2.5,
                    "wait_ms_total": 2.0,
                    "wait_ms_max": 1.0,
                    "exec_ms_total": 9.0,
                    "exec_ms_max": 4.0,
                },
            },
        },
        diagnostics_path=None,
        json_output=False,
    )
    stderr = capsys.readouterr().err
    assert "frontend_parallel.policy: min_modules=2" in stderr
    assert "- frontend_parallel.layers: 1" in stderr
    assert "frontend_parallel.layer.1: mode=parallel" in stderr
    assert "frontend_parallel.worker_ms: count=3" in stderr


def test_capture_build_allocation_diagnostics_returns_top_sites() -> None:
    tracemalloc.start(5)
    try:
        payload = cli_build_diagnostics._capture_build_allocation_diagnostics(top_n=3)
    finally:
        tracemalloc.stop()
    assert payload is not None
    assert isinstance(payload["current_bytes"], int)
    assert isinstance(payload["peak_bytes"], int)
    assert len(payload["top"]) <= 3


def test_emit_build_diagnostics_prints_allocation_summary(
    capsys: pytest.CaptureFixture[str],
) -> None:
    cli_build_diagnostics._emit_build_diagnostics(
        diagnostics={
            "total_sec": 1.0,
            "allocations": {
                "current_bytes": 1024,
                "peak_bytes": 4096,
                "top": [
                    {
                        "file": "src/molt/cli/__init__.py",
                        "line": 123,
                        "size_bytes": 2048,
                        "count": 7,
                    }
                ],
            },
        },
        diagnostics_path=None,
        json_output=False,
        verbosity="full",
    )
    stderr = capsys.readouterr().err
    assert "- alloc.current_bytes: 1024" in stderr
    assert "- alloc.peak_bytes: 4096" in stderr
    assert "alloc.top.1: src/molt/cli/__init__.py:123 size_bytes=2048 count=7" in stderr


def test_emit_build_diagnostics_summary_omits_hotspot_details(
    capsys: pytest.CaptureFixture[str],
) -> None:
    cli_build_diagnostics._emit_build_diagnostics(
        diagnostics={
            "total_sec": 1.25,
            "frontend_parallel": {
                "enabled": True,
                "workers": 4,
                "mode": "process_pool",
                "reason": "enabled",
                "policy": {
                    "min_modules": 2,
                    "min_predicted_cost": 32768.0,
                    "target_cost_per_worker": 65536.0,
                },
                "layers": [
                    {
                        "index": 0,
                        "mode": "parallel",
                        "module_count": 3,
                        "candidate_count": 3,
                        "workers": 3,
                        "queue_ms_total": 4.5,
                        "wait_ms_total": 2.0,
                        "exec_ms_total": 9.0,
                    }
                ],
                "worker_summary": {
                    "count": 3,
                    "queue_ms_total": 4.5,
                    "queue_ms_max": 2.5,
                    "wait_ms_total": 2.0,
                    "wait_ms_max": 1.0,
                    "exec_ms_total": 9.0,
                    "exec_ms_max": 4.0,
                },
            },
        },
        diagnostics_path=None,
        json_output=False,
        verbosity="summary",
    )
    stderr = capsys.readouterr().err
    assert "Build diagnostics:" in stderr
    assert "- frontend_parallel: enabled=True workers=4 mode=process_pool" in stderr
    assert "frontend_parallel.layer.1:" not in stderr
    assert "frontend_parallel.worker_ms:" not in stderr


def test_emit_build_diagnostics_full_prints_extended_hotspots(
    capsys: pytest.CaptureFixture[str],
) -> None:
    cli_build_diagnostics._emit_build_diagnostics(
        diagnostics={
            "frontend_module_timings_top": [
                {
                    "module": f"pkg.mod_{idx}",
                    "total_s": float(idx),
                    "visit_s": 0.1,
                    "lower_s": 0.2,
                }
                for idx in range(12)
            ]
        },
        diagnostics_path=None,
        json_output=False,
        verbosity="full",
    )
    stderr = capsys.readouterr().err
    assert "frontend.hotspot.10: pkg.mod_9" in stderr
    assert "frontend.hotspot.12: pkg.mod_11" in stderr


def test_module_name_from_path_outside_module_roots_uses_stem(tmp_path: Path) -> None:
    script = tmp_path / "outside_script.py"
    script.write_text("print('ok')\n", encoding="utf-8")
    roots_root = tmp_path / "module_roots"
    stdlib_root = roots_root / "stdlib"
    roots = [roots_root / "project", roots_root / "src"]
    assert (
        cli_module_resolution._module_name_from_path(script, roots, stdlib_root)
        == "outside_script"
    )


def test_expand_module_chain_ignores_invalid_module_names() -> None:
    assert cli_module_dependencies._expand_module_chain("pkg.sub") == ["pkg", "pkg.sub"]
    assert cli_module_dependencies._expand_module_chain("") == []
    assert cli_module_dependencies._expand_module_chain("/.Volumes.bad.mod") == []


def test_resolve_backend_profile_defaults_to_production_compiler(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setenv("MOLT_BACKEND_PROFILE", "")
    profile, error = cli_cargo_profiles._resolve_backend_profile()
    assert profile == "release"
    assert error is None


def test_resolve_backend_profile_env_override_and_validation(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    cli_cargo_profiles._resolve_backend_profile_cached.cache_clear()
    monkeypatch.setenv("MOLT_BACKEND_PROFILE", "release")
    profile, error = cli_cargo_profiles._resolve_backend_profile()
    assert profile == "release"
    assert error is None

    monkeypatch.setenv("MOLT_BACKEND_PROFILE", "invalid")
    profile, error = cli_cargo_profiles._resolve_backend_profile()
    assert profile == "release"
    assert error == "Invalid MOLT_BACKEND_PROFILE value: invalid"


def test_resolve_cargo_profile_name_defaults_and_validation(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    cli_cargo_profiles._resolve_cargo_profile_name_cached.cache_clear()
    monkeypatch.delenv("MOLT_DEV_CARGO_PROFILE", raising=False)
    profile, error = cli_cargo_profiles._resolve_cargo_profile_name("dev")
    assert profile == "dev-fast"
    assert error is None

    monkeypatch.setenv("MOLT_DEV_CARGO_PROFILE", "my-dev_1")
    profile, error = cli_cargo_profiles._resolve_cargo_profile_name("dev")
    assert profile == "my-dev_1"
    assert error is None

    monkeypatch.setenv("MOLT_DEV_CARGO_PROFILE", "bad profile")
    profile, error = cli_cargo_profiles._resolve_cargo_profile_name("dev")
    assert profile == "dev-fast"
    assert error == "Invalid MOLT_DEV_CARGO_PROFILE value: bad profile"


def test_resolve_backend_cargo_profile_name_defaults_and_validation(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    cli_cargo_profiles._resolve_backend_cargo_profile_name_cached.cache_clear()
    monkeypatch.delenv("MOLT_DEV_BACKEND_CARGO_PROFILE", raising=False)
    monkeypatch.delenv("MOLT_DEV_CARGO_PROFILE", raising=False)
    profile, error = cli_cargo_profiles._resolve_backend_cargo_profile_name("dev")
    assert profile == "dev-fast"
    assert error is None

    monkeypatch.delenv("MOLT_RELEASE_BACKEND_CARGO_PROFILE", raising=False)
    monkeypatch.delenv("MOLT_RELEASE_CARGO_PROFILE", raising=False)
    profile, error = cli_cargo_profiles._resolve_backend_cargo_profile_name("release")
    assert profile == "release"
    assert error is None

    monkeypatch.setenv("MOLT_RELEASE_CARGO_PROFILE", "release-iter")
    profile, error = cli_cargo_profiles._resolve_backend_cargo_profile_name("release")
    assert profile == "release"
    assert error is None

    monkeypatch.setenv("MOLT_RELEASE_BACKEND_CARGO_PROFILE", "backend-prod")
    profile, error = cli_cargo_profiles._resolve_backend_cargo_profile_name("release")
    assert profile == "backend-prod"
    assert error is None

    monkeypatch.setenv("MOLT_RELEASE_BACKEND_CARGO_PROFILE", "bad profile")
    profile, error = cli_cargo_profiles._resolve_backend_cargo_profile_name("release")
    assert profile == "release"
    assert error == "Invalid MOLT_RELEASE_BACKEND_CARGO_PROFILE value: bad profile"


def test_backend_daemon_retryable_error_classification() -> None:
    assert BACKEND_EXECUTION._backend_daemon_retryable_error(
        "backend daemon returned empty response"
    )
    assert BACKEND_EXECUTION._backend_daemon_retryable_error(
        "unsupported protocol version 9"
    )
    assert BACKEND_EXECUTION._backend_daemon_retryable_error(
        "backend daemon connection failed: timeout"
    )
    assert BACKEND_EXECUTION._backend_daemon_retryable_error(
        "backend daemon died while request was in flight"
    )
    assert not BACKEND_EXECUTION._backend_daemon_retryable_error(
        "backend daemon failed to compile job"
    )


def test_a_refused_daemon_response_reports_its_reason_or_the_violation() -> None:
    # The daemon names each failed job in `error`; the reader reports it.
    job, error = BACKEND_EXECUTION._backend_daemon_first_job(
        {
            "ok": False,
            "jobs": [{"id": "job0", "ok": False, "message": "panicked: x"}],
            "error": "job0: panicked: x",
        }
    )
    assert job is None
    assert error == "job0: panicked: x"
    # A refusal without a reason is a protocol violation, never a default.
    job, error = BACKEND_EXECUTION._backend_daemon_first_job({"ok": False, "jobs": []})
    assert job is None
    assert error is not None
    assert error.startswith(
        "backend daemon protocol violation: a refused response gave no reason:"
    )
    assert '"ok": false' in error


def test_backend_daemon_request_payload_bytes_is_unbounded() -> None:
    payload = {
        "version": BACKEND_DAEMON_PROTOCOL_VERSION,
        "jobs": [{"id": "x", "ir_path": "x" * 4096}],
    }
    data, err = BACKEND_EXECUTION._backend_daemon_request_payload_bytes(payload)
    assert isinstance(data, bytes)
    assert data.endswith(b"\n")
    assert b": " not in data
    assert b", " not in data
    assert err is None


def test_backend_daemon_start_timeout_defaults_to_finite_bound(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.delenv("MOLT_BACKEND_DAEMON_START_TIMEOUT", raising=False)
    assert cli_backend_daemon_startup._backend_daemon_start_timeout() == 120.0


def test_backend_daemon_start_timeout_accepts_env_override(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setenv("MOLT_BACKEND_DAEMON_START_TIMEOUT", "2.5")
    assert cli_backend_daemon_startup._backend_daemon_start_timeout() == 2.5


def test_backend_daemon_start_timeout_can_be_unbounded_explicitly(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setenv("MOLT_BACKEND_DAEMON_START_TIMEOUT", "0")
    assert cli_backend_daemon_startup._backend_daemon_start_timeout() is None


def test_backend_daemon_spawn_probe_timeout_is_capped() -> None:
    assert cli_backend_daemon_startup._backend_daemon_spawn_probe_timeout(2.0) == 0.25
    assert cli_backend_daemon_startup._backend_daemon_spawn_probe_timeout(0.1) == 0.1
    assert cli_backend_daemon_startup._backend_daemon_spawn_probe_timeout(None) == 0.25


def test_start_backend_daemon_leaves_warming_process_running(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    backend_bin = tmp_path / "molt-backend"
    backend_bin.write_text("backend", encoding="utf-8")
    socket_path = tmp_path / "daemon.sock"
    identity_path = tmp_path / "daemon.identity.json"
    log_path = tmp_path / "daemon.log"
    wait_timeouts: list[float | None] = []
    terminated: list[int] = []
    removed: list[Path] = []

    class _FakePopen:
        pid = 4321

        def poll(self) -> int | None:  # subprocess.Popen API
            return None

    _stub_backend_daemon_harness(monkeypatch)
    monkeypatch.setattr(
        BACKEND_EXECUTION,
        "_backend_daemon_identity_path",
        lambda *args, **kwargs: identity_path,
    )
    monkeypatch.setattr(
        BACKEND_EXECUTION, "_backend_daemon_log_path", lambda *args, **kwargs: log_path
    )
    monkeypatch.setattr(
        BACKEND_EXECUTION, "_unix_socket_path_exceeds_limit", lambda path: False
    )
    monkeypatch.setattr(
        BACKEND_EXECUTION,
        "_backend_daemon_process_command",
        lambda pid: f"{backend_bin} --daemon --socket {socket_path}",
    )
    monkeypatch.setattr(
        BACKEND_EXECUTION, "_read_backend_daemon_identity", lambda *args, **kwargs: None
    )
    monkeypatch.setattr(
        BACKEND_EXECUTION,
        "_sweep_orphaned_backend_daemon_locks_once",
        lambda *args, **kwargs: None,
    )

    def fake_wait_until_ready(
        *args: object, **kwargs: object
    ) -> tuple[bool, dict[str, object] | None]:
        del args
        wait_timeouts.append(cast(float | None, kwargs.get("ready_timeout")))
        return False, None

    monkeypatch.setattr(
        BACKEND_EXECUTION, "_backend_daemon_wait_until_ready", fake_wait_until_ready
    )
    install_module_view(
        monkeypatch,
        "subprocess",
        subprocess,
        BACKEND_EXECUTION,
        Popen=lambda *args, **kwargs: _FakePopen(),
    )
    monkeypatch.setattr(
        BACKEND_EXECUTION._daemon_custody,
        "terminate_backend_daemon_identity",
        lambda identity, **kwargs: terminated.append(identity.pid),
    )
    monkeypatch.setattr(
        BACKEND_EXECUTION,
        "_remove_backend_daemon_identity",
        lambda path: removed.append(path),
    )

    assert (
        BACKEND_EXECUTION._start_backend_daemon(
            backend_bin,
            socket_path,
            cargo_profile="dev-fast",
            project_root=tmp_path,
            slot_digest=None,
            config_digest=None,
            startup_timeout=2.0,
            backend_env={},  # Fake process owns no outer guard scratch or suite lease.
            json_output=True,
            warnings=[],
        )
        is False
    )
    assert wait_timeouts == [0.25]
    payload = json.loads(identity_path.read_text(encoding="utf-8"))
    assert payload["pid"] == 4321
    assert payload["socket_path"] == str(socket_path)
    assert terminated == []
    assert removed == []


def test_start_backend_daemon_trusts_verified_busy_socket_with_live_pid(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    backend_bin = tmp_path / "molt-backend"
    backend_bin.write_text("backend", encoding="utf-8")
    socket_path = tmp_path / "daemon.sock"
    socket_path.write_text("", encoding="utf-8")
    identity_path = tmp_path / "daemon.identity.json"
    log_path = tmp_path / "daemon.log"
    existing_identity = _test_backend_daemon_identity(
        1234,
        socket_path=socket_path,
        project_root=tmp_path,
        backend_bin=backend_bin,
    )
    wait_timeouts: list[float | None] = []
    terminated: list[int] = []
    removed: list[Path] = []
    ready_calls = 0

    class _FakePopen:
        pid = 4321

        def poll(self) -> int | None:  # subprocess.Popen API
            return None

    _stub_backend_daemon_harness(monkeypatch)
    monkeypatch.setattr(
        BACKEND_EXECUTION,
        "_sweep_orphaned_backend_daemon_locks_once",
        lambda *args, **kwargs: None,
    )
    monkeypatch.setattr(
        BACKEND_EXECUTION,
        "_backend_daemon_identity_path",
        lambda *args, **kwargs: identity_path,
    )
    monkeypatch.setattr(
        BACKEND_EXECUTION, "_backend_daemon_log_path", lambda *args, **kwargs: log_path
    )
    monkeypatch.setattr(
        BACKEND_EXECUTION, "_unix_socket_path_exceeds_limit", lambda path: False
    )
    monkeypatch.setattr(
        BACKEND_EXECUTION,
        "_backend_daemon_process_command",
        lambda pid: f"{backend_bin} --daemon --socket {socket_path}",
    )
    monkeypatch.setattr(
        BACKEND_EXECUTION,
        "_read_backend_daemon_identity",
        lambda *args, **kwargs: existing_identity,
    )
    monkeypatch.setattr(
        BACKEND_EXECUTION,
        "_backend_daemon_identity_matches_context",
        lambda identity, **kwargs: True,
    )
    monkeypatch.setattr(
        BACKEND_EXECUTION,
        "_backend_daemon_identity_is_verified",
        lambda identity, **kwargs: True,
    )
    monkeypatch.setattr(
        BACKEND_EXECUTION,
        "_sweep_orphaned_backend_daemon_locks_once",
        lambda *args, **kwargs: None,
    )

    def fake_wait_until_ready(
        *args: object, **kwargs: object
    ) -> tuple[bool, dict[str, object] | None]:
        nonlocal ready_calls
        del args
        ready_calls += 1
        wait_timeouts.append(cast(float | None, kwargs.get("ready_timeout")))
        return False, None

    monkeypatch.setattr(
        BACKEND_EXECUTION, "_backend_daemon_wait_until_ready", fake_wait_until_ready
    )
    install_module_view(
        monkeypatch,
        "subprocess",
        subprocess,
        BACKEND_EXECUTION,
        Popen=lambda *args, **kwargs: _FakePopen(),
    )
    monkeypatch.setattr(
        BACKEND_EXECUTION._daemon_custody,
        "terminate_backend_daemon_identity",
        lambda identity, **kwargs: terminated.append(identity.pid),
    )
    monkeypatch.setattr(
        BACKEND_EXECUTION,
        "_remove_backend_daemon_identity",
        lambda path: removed.append(path),
    )

    assert (
        BACKEND_EXECUTION._start_backend_daemon(
            backend_bin,
            socket_path,
            cargo_profile="dev-fast",
            project_root=tmp_path,
            slot_digest=None,
            config_digest=None,
            startup_timeout=2.0,
            backend_env={},  # Fake process owns no outer guard scratch or suite lease.
            json_output=True,
            warnings=[],
        )
        is True
    )
    assert wait_timeouts[0] == 0.25
    assert ready_calls == 1
    assert terminated == []
    assert removed == []


def test_start_backend_daemon_never_stops_a_socketless_daemon(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    # The daemon unlinked its socket when it retired, on request or when idle,
    # and finishes the connections it accepted.
    backend_bin = tmp_path / "molt-backend"
    backend_bin.write_text("backend", encoding="utf-8")
    socket_path = tmp_path / "daemon.sock"
    identity_path = tmp_path / "daemon.identity.json"
    log_path = tmp_path / "daemon.log"
    existing_identity = _test_backend_daemon_identity(
        1234,
        socket_path=socket_path,
        project_root=tmp_path,
        backend_bin=backend_bin,
    )
    terminated: list[int] = []
    removed: list[Path] = []

    class _FakePopen:
        pid = 4321

        def poll(self) -> int | None:  # subprocess.Popen API
            return None

    _stub_backend_daemon_harness(monkeypatch)
    for name, value in {
        "_sweep_orphaned_backend_daemon_locks_once": lambda *args, **kwargs: None,
        "_backend_daemon_identity_path": lambda *args, **kwargs: identity_path,
        "_backend_daemon_log_path": lambda *args, **kwargs: log_path,
        "_unix_socket_path_exceeds_limit": lambda path: False,
        "_backend_daemon_process_command": (
            lambda pid: f"{backend_bin} --daemon --socket {socket_path}"
        ),
        "_read_backend_daemon_identity": lambda *args, **kwargs: existing_identity,
        "_backend_daemon_identity_matches_context": lambda identity, **kwargs: True,
        "_backend_daemon_identity_is_verified": lambda identity, **kwargs: True,
        "_backend_daemon_wait_until_ready": lambda *args, **kwargs: (False, None),
        "_remove_backend_daemon_identity": lambda path: removed.append(path),
    }.items():
        monkeypatch.setattr(BACKEND_EXECUTION, name, value)
    monkeypatch.setattr(
        BACKEND_EXECUTION._daemon_custody,
        "terminate_backend_daemon_identity",
        lambda identity, **kwargs: terminated.append(identity.pid),
    )
    install_module_view(
        monkeypatch,
        "subprocess",
        subprocess,
        BACKEND_EXECUTION,
        Popen=lambda *args, **kwargs: _FakePopen(),
    )

    BACKEND_EXECUTION._start_backend_daemon(
        backend_bin,
        socket_path,
        cargo_profile="dev-fast",
        project_root=tmp_path,
        slot_digest=None,
        config_digest=None,
        startup_timeout=2.0,
        backend_env={},  # Fake process owns no outer guard scratch or suite lease.
        json_output=True,
        warnings=[],
    )

    assert terminated == [], "a draining daemon was stopped"
    assert identity_path not in removed
    successor = json.loads(identity_path.read_text(encoding="utf-8"))
    assert successor["pid"] == 4321, "the successor's identity replaces the record"


def test_start_backend_daemon_ignores_foreign_socket_dir_entries(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    import tempfile

    backend_bin = tmp_path / "molt-backend"
    backend_bin.write_text("backend", encoding="utf-8")
    build_state_root = tmp_path / "target" / ".molt_state"
    wait_timeouts: list[float | None] = []

    identity_path = (
        build_state_root / "backend_daemon" / "molt-backend.dev-fast.identity.json"
    )
    log_path = build_state_root / "backend_daemon" / "molt-backend.dev-fast.log"

    class _FakePopen:
        pid = 4321

        def poll(self) -> int | None:  # subprocess.Popen API
            return None

    def fake_wait_until_ready(
        *args: object, **kwargs: object
    ) -> tuple[bool, dict[str, object] | None]:
        del args
        wait_timeouts.append(cast(float | None, kwargs.get("ready_timeout")))
        return True, None

    spawn_calls: list[list[str]] = []

    def fake_popen(cmd: list[str], **kwargs: object) -> _FakePopen:
        spawn_calls.append(cmd)
        return _FakePopen()

    _stub_backend_daemon_harness(monkeypatch)
    monkeypatch.setattr(
        BACKEND_EXECUTION,
        "_backend_daemon_identity_path",
        lambda *args, **kwargs: identity_path,
    )
    monkeypatch.setattr(
        BACKEND_EXECUTION, "_backend_daemon_log_path", lambda *args, **kwargs: log_path
    )
    monkeypatch.setattr(
        BACKEND_EXECUTION, "_unix_socket_path_exceeds_limit", lambda path: False
    )
    monkeypatch.setattr(
        BACKEND_EXECUTION,
        "_backend_daemon_process_command",
        lambda pid: f"{backend_bin} --daemon --socket {socket_path}",
    )
    monkeypatch.setattr(
        BACKEND_EXECUTION, "_read_backend_daemon_identity", lambda *args, **kwargs: None
    )
    monkeypatch.setattr(
        BACKEND_EXECUTION, "_backend_daemon_wait_until_ready", fake_wait_until_ready
    )
    install_module_view(
        monkeypatch, "subprocess", subprocess, BACKEND_EXECUTION, Popen=fake_popen
    )

    with tempfile.TemporaryDirectory(
        prefix="moltbd-test-", dir=tempfile.gettempdir()
    ) as sockdir:
        socket_dir = Path(sockdir)
        socket_path = socket_dir / "moltbd.current.sock"

        for idx in range(3):
            (socket_dir / f"moltbd.foreign{idx}.sock").write_text("", encoding="utf-8")

        assert (
            BACKEND_EXECUTION._start_backend_daemon(
                backend_bin,
                socket_path,
                cargo_profile="dev-fast",
                project_root=tmp_path,
                slot_digest=None,
                config_digest=None,
                startup_timeout=2.0,
                backend_env={},  # Fake process owns no outer guard scratch or suite lease.
                json_output=True,
                warnings=[],
            )
            is True
        )

        backend_spawn_calls = [cmd for cmd in spawn_calls if cmd[0] == str(backend_bin)]
        assert backend_spawn_calls == [
            [str(backend_bin), "--daemon", "--socket", str(socket_path)]
        ]
        assert wait_timeouts == [0.25]
        assert not socket_path.with_suffix(".redirect").exists()
        for idx in range(3):
            assert (socket_dir / f"moltbd.foreign{idx}.sock").exists()


def test_start_backend_daemon_refuses_to_kill_unverified_stale_identity(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    project_root = tmp_path / "project"
    project_root.mkdir()
    backend_bin = project_root / "target" / "debug" / "molt-backend"
    backend_bin.parent.mkdir(parents=True)
    backend_bin.write_text("backend", encoding="utf-8")
    socket_path = tmp_path / "daemon.sock"
    identity_path = tmp_path / "daemon.identity.json"
    log_path = tmp_path / "daemon.log"
    existing_identity = _test_backend_daemon_identity(
        1234,
        socket_path=socket_path,
        project_root=project_root,
        backend_bin=backend_bin,
    )
    removed: list[Path] = []
    warnings: list[str] = []

    class _FakePopen:
        pid = 4321

        def poll(self) -> int | None:  # subprocess.Popen API
            return None

    _stub_backend_daemon_harness(monkeypatch)
    monkeypatch.setattr(
        BACKEND_EXECUTION,
        "_sweep_orphaned_backend_daemon_locks_once",
        lambda *args, **kwargs: None,
    )
    monkeypatch.setattr(
        BACKEND_EXECUTION,
        "_backend_daemon_identity_path",
        lambda *args, **kwargs: identity_path,
    )
    monkeypatch.setattr(
        BACKEND_EXECUTION, "_backend_daemon_log_path", lambda *args, **kwargs: log_path
    )
    monkeypatch.setattr(
        BACKEND_EXECUTION, "_unix_socket_path_exceeds_limit", lambda path: False
    )
    monkeypatch.setattr(
        BACKEND_EXECUTION,
        "_read_backend_daemon_identity",
        lambda *args, **kwargs: existing_identity,
    )
    monkeypatch.setattr(
        BACKEND_EXECUTION,
        "_backend_daemon_identity_is_verified",
        lambda identity, **kwargs: False,
    )
    monkeypatch.setattr(
        BACKEND_EXECUTION._daemon_custody,
        "terminate_backend_daemon_identity",
        lambda identity, **kwargs: (_ for _ in ()).throw(
            AssertionError("unverified identity must not be killed")
        ),
    )
    monkeypatch.setattr(
        BACKEND_EXECUTION,
        "_remove_backend_daemon_identity",
        lambda path: removed.append(path),
    )
    monkeypatch.setattr(
        BACKEND_EXECUTION,
        "_backend_daemon_wait_until_ready",
        lambda *args, **kwargs: (True, None),
    )
    monkeypatch.setattr(
        BACKEND_EXECUTION,
        "_backend_daemon_process_command",
        lambda pid: f"{backend_bin} --daemon --socket {socket_path}",
    )
    install_module_view(
        monkeypatch,
        "subprocess",
        subprocess,
        BACKEND_EXECUTION,
        Popen=lambda *args, **kwargs: _FakePopen(),
    )

    assert (
        BACKEND_EXECUTION._start_backend_daemon(
            backend_bin,
            socket_path,
            cargo_profile="dev-fast",
            project_root=project_root,
            slot_digest=None,
            config_digest=None,
            startup_timeout=2.0,
            backend_env={},  # Fake process owns no outer guard scratch or suite lease.
            json_output=True,
            warnings=warnings,
        )
        is True
    )
    assert removed == [identity_path]
    # The daemon exited and its socket is gone: a clean retirement, not an issue.
    assert warnings == []


def _stub_backend_binary_ensure(
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
    *,
    order: list[str] | None = None,
) -> Path:
    backend_bin = tmp_path / "target" / "dev-fast" / "molt-backend"
    monkeypatch.setattr(
        cli_backend_compile,
        "_backend_bin_path",
        lambda *args, **kwargs: backend_bin,
    )

    def fake_ensure_backend_binary(*args: object, **kwargs: object):
        del args, kwargs
        if order is not None:
            order.append("backend_binary")
        backend_bin.parent.mkdir(parents=True, exist_ok=True)
        backend_bin.write_text("backend", encoding="utf-8")
        return cli_backend_binary._BackendBinaryEnsureResult(
            ok=True, binary=backend_bin
        )

    monkeypatch.setattr(
        cli_backend_binary,
        "_ensure_backend_binary",
        fake_ensure_backend_binary,
    )
    return backend_bin


@pytest.mark.parametrize("mode", ["native", "linked", "split"])
def test_prepare_backend_setup_materializes_backend_before_cache_key(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    mode: Literal["native", "linked", "split"],
) -> None:
    from molt.cli import runtime_wasm_validation
    from molt.cli.runtime_wasm_pair_build import _PreparedRuntimeWasmPair
    from molt.cli.runtime_wasm_generation import (
        RuntimeWasmCodegenUse,
        bind_runtime_wasm_codegen,
    )
    from tests.runtime_build_identity_helper import wasm_validator_discovery

    is_wasm = mode != "native"
    split_runtime = mode == "split"
    codegen_use = (
        RuntimeWasmCodegenUse.LINKED
        if mode == "linked"
        else RuntimeWasmCodegenUse.DEPLOYED_RUNTIME
    )
    # Backend/cache ordering assumes the WASM validator prerequisite is admitted.
    discovery = wasm_validator_discovery(tmp_path)
    monkeypatch.setattr(
        runtime_wasm_validation, "require_pinned_tool", lambda _name: discovery
    )
    runtime_state = cli_models._RuntimeArtifactState(runtime_lib=tmp_path / "runtime.a")
    output_artifact = tmp_path / ("output.wasm" if is_wasm else "output.a")
    call_order: list[str] = []
    backend_bin = _stub_backend_binary_ensure(monkeypatch, tmp_path, order=call_order)

    binding = runtime_wasm_codegen_binding_fixture(tmp_path) if is_wasm else None
    if binding is not None:
        binding = bind_runtime_wasm_codegen(binding.generation, None, use=codegen_use)

    def prepare_runtime(
        state: cli_models._RuntimeArtifactState, **kwargs: object
    ) -> _PreparedRuntimeWasmPair:
        assert kwargs["bind_for_codegen"] is True
        assert kwargs["codegen_use"] is codegen_use
        assert kwargs["verify_before_materialization"] is True
        call_order.append("runtime_plan")

        def bind_runtime() -> bool:
            call_order.append("runtime_binding")
            state.runtime_wasm_codegen_binding = binding
            return True

        return _PreparedRuntimeWasmPair(bind_runtime)

    monkeypatch.setattr(
        cli_backend_compile, "_prepare_runtime_wasm_pair", prepare_runtime
    )
    # The fixture runtime defines no callables; the LLVM wasm32 lane's binding
    # of them is proven by its own tests.
    monkeypatch.setattr(
        cli_backend_compile,
        "wasm_runtime_callable_binding",
        lambda *_args, **_kwargs: None,
    )

    empty_module_graph_metadata = cli_models._ModuleGraphMetadata(
        logical_source_path_by_module={},
        namespace_portions_by_module={},
        module_is_package_by_module={},
        module_execution_kind_by_module={},
        frontend_module_costs={},
        module_source_role_by_module={},
        namespace_premise_by_module={},
        demanded_callables_by_module={},
    )
    monkeypatch.setattr(
        cli_backend_compile,
        "_initialize_runtime_artifact_state",
        lambda **kwargs: runtime_state,
    )
    monkeypatch.setattr(
        cli_backend_compile,
        "_stage_runtime_callable_symbols_for_native_codegen",
        lambda *args, **kwargs: (call_order.append("runtime_callables") or "", None),
    )
    monkeypatch.setattr(
        cli_backend_compile,
        "_maybe_start_native_runtime_lib_ready_async",
        lambda *args, **kwargs: None,
    )

    def fake_prepare_backend_cache_setup(
        **kwargs: object,
    ) -> cli_models._BackendCacheSetup:
        assert kwargs["runtime_wasm_codegen_digest"] == (
            binding.semantic_digest if binding is not None else ""
        )
        contract = kwargs["artifact_contract"]
        assert isinstance(contract, BackendArtifactContract)
        assert contract.is_wasm is is_wasm
        assert "wasm_layout" not in kwargs
        call_order.append("cache_setup")
        assert backend_bin.exists()
        assert not identify_backend_binary(backend_bin).startswith("missing:")
        return cli_models._BackendCacheSetup(
            backend_environment={},
            artifact_contract=contract,
            cache_enabled=True,
            cache_key="module-cache",
            function_cache_key=None,
            cache_path=tmp_path / "module-cache.o",
            function_cache_path=None,
            stdlib_object_path=None,
            stdlib_object_cache_key=None,
            cache_candidates=(("module", tmp_path / "module-cache.o"),),
            cache_hit=False,
            cache_hit_tier=None,
        )

    monkeypatch.setattr(
        cli_backend_cache_setup,
        "_prepare_backend_cache_setup",
        fake_prepare_backend_cache_setup,
    )

    prepared_backend_setup, backend_setup_error = (
        cli_backend_compile._prepare_backend_setup(
            function_digests=FunctionDigests(),
            split_runtime=split_runtime,
            is_wasm=is_wasm,
            emit_mode="wasm" if is_wasm else "bin",
            molt_root=tmp_path,
            runtime_cargo_profile="dev",
            target_triple=None,
            json_output=True,
            cargo_timeout=1.0,
            target=admit_target("wasm" if is_wasm else "native"),
            profile="dev",
            backend_cargo_profile="dev-fast",
            # An LLVM wasm32 object is published linked or split.
            linked=is_wasm,
            project_root=tmp_path,
            cache_dir=None,
            output_artifact=output_artifact,
            warnings=[],
            cache=True,
            ir={"functions": []},
            entry_module="__main__",
            module_graph_metadata=empty_module_graph_metadata,
            target_python=TARGET_PYTHON._DEFAULT_TARGET_PYTHON_VERSION,
            codegen=CodegenSelection(backend="llvm" if is_wasm else "cranelift"),
            rust_cpu=RustCpuPolicy.BASELINE,
        )
    )

    assert backend_setup_error is None
    assert prepared_backend_setup is not None
    assert prepared_backend_setup.backend_bin == backend_bin
    assert call_order == [
        "runtime_callables",
        *(["runtime_plan"] if is_wasm else []),
        "backend_binary",
        *(["runtime_binding"] if is_wasm else []),
        "cache_setup",
    ]


def test_prepare_backend_setup_stages_runtime_callables_before_native_cache_hit(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    runtime_lib = tmp_path / "libmolt_runtime.a"
    symbols_file = tmp_path / "libmolt_runtime.a.intrinsics.txt"
    symbols_file.write_text(
        "molt_importlib_import_transaction\nmolt_len\n", encoding="utf-8"
    )
    output_artifact = tmp_path / "output.o"
    ensure_calls: list[Path | None] = []
    cache_setup_kwargs: list[dict[str, object]] = []
    empty_module_graph_metadata = cli_models._ModuleGraphMetadata(
        logical_source_path_by_module={},
        namespace_portions_by_module={},
        module_is_package_by_module={},
        module_execution_kind_by_module={},
        frontend_module_costs={},
        module_source_role_by_module={},
        namespace_premise_by_module={},
        demanded_callables_by_module={},
    )
    _stub_backend_binary_ensure(monkeypatch, tmp_path)

    monkeypatch.setattr(
        cli_backend_compile,
        "_initialize_runtime_artifact_state",
        lambda **kwargs: cli_models._RuntimeArtifactState(runtime_lib=runtime_lib),
    )

    def fake_prepare_backend_cache_setup(
        **kwargs: object,
    ) -> cli_models._BackendCacheSetup:
        cache_setup_kwargs.append(dict(kwargs))
        return cli_models._BackendCacheSetup(
            backend_environment={},
            artifact_contract=resolve_backend_artifact_contract(
                target=admit_target("native"), emit_mode="obj"
            ),
            cache_enabled=True,
            cache_key="module-cache",
            function_cache_key=None,
            cache_path=tmp_path / "module-cache.o",
            function_cache_path=None,
            stdlib_object_path=None,
            stdlib_object_cache_key=None,
            cache_candidates=(("module", tmp_path / "module-cache.o"),),
            cache_hit=True,
            cache_hit_tier="module",
        )

    monkeypatch.setattr(
        cli_backend_cache_setup,
        "_prepare_backend_cache_setup",
        fake_prepare_backend_cache_setup,
    )

    def fake_ensure_runtime_lib_ready(runtime_state: object, **kwargs: object) -> bool:
        assert isinstance(runtime_state, cli_models._RuntimeArtifactState)
        ensure_calls.append(runtime_state.runtime_lib)
        if not runtime_lib.exists():
            write_test_static_archive(runtime_lib, payload=b"runtime")
        runtime_state.native_runtime_build_identity = RUNTIME_BUILD_IDENTITY
        runtime_state.native_runtime_generation = native_runtime_generation_fixture(
            runtime_state.runtime_lib,
            RUNTIME_BUILD_IDENTITY,
            consume=kwargs.get("consume"),
        )
        return True

    monkeypatch.setattr(
        RUNTIME_NATIVE_BUILD, "_ensure_runtime_lib_ready", fake_ensure_runtime_lib_ready
    )
    monkeypatch.setattr(
        RUNTIME_CALLABLE_SYMBOLS,
        "_ensure_native_runtime_lib_ready_for_codegen",
        fake_ensure_runtime_lib_ready,
    )
    monkeypatch.setattr(
        RUNTIME_CALLABLE_SYMBOLS,
        "_runtime_callable_symbols_file",
        lambda runtime_lib_path, **_kwargs: (
            _runtime_callable_projection_fixture(symbols_file),
            None,
        ),
    )
    monkeypatch.setattr(
        cli_backend_compile,
        "_maybe_start_native_runtime_lib_ready_async",
        lambda *args, **kwargs: None,
    )

    prepared_backend_setup, backend_setup_error = (
        cli_backend_compile._prepare_backend_setup(
            function_digests=FunctionDigests(),
            split_runtime=False,
            is_wasm=False,
            emit_mode="bin",
            molt_root=tmp_path,
            runtime_cargo_profile="dev",
            target_triple=None,
            json_output=True,
            cargo_timeout=1.0,
            target=admit_target("native"),
            profile="dev",
            backend_cargo_profile="dev",
            linked=False,
            project_root=tmp_path,
            cache_dir=None,
            output_artifact=output_artifact,
            warnings=[],
            cache=True,
            ir={"functions": []},
            entry_module="__main__",
            module_graph_metadata=empty_module_graph_metadata,
            target_python=TARGET_PYTHON._DEFAULT_TARGET_PYTHON_VERSION,
            codegen=CodegenSelection(),
            rust_cpu=RustCpuPolicy.BASELINE,
        )
    )

    assert backend_setup_error is None
    assert prepared_backend_setup is not None
    assert prepared_backend_setup.cache_hit is True
    assert ensure_calls == [runtime_lib]
    assert (
        prepared_backend_setup.runtime_state.native_runtime_codegen_binding.callable_symbols.path
        == symbols_file
    )
    assert cache_setup_kwargs[0]["native_runtime_codegen_binding"].semantic_digest == (
        _runtime_callable_projection_fixture(symbols_file).semantic_digest
    )


def test_prepare_backend_setup_stages_runtime_callables_before_native_cache_miss(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    runtime_lib = tmp_path / "libmolt_runtime.a"
    symbols_file = tmp_path / "libmolt_runtime.a.intrinsics.txt"
    symbols_file.write_text("molt_len\n", encoding="utf-8")
    output_artifact = tmp_path / "output.o"
    ensure_calls: list[Path | None] = []
    cache_setup_kwargs: list[dict[str, object]] = []
    empty_module_graph_metadata = cli_models._ModuleGraphMetadata(
        logical_source_path_by_module={},
        namespace_portions_by_module={},
        module_is_package_by_module={},
        module_execution_kind_by_module={},
        frontend_module_costs={},
        module_source_role_by_module={},
        namespace_premise_by_module={},
        demanded_callables_by_module={},
    )
    _stub_backend_binary_ensure(monkeypatch, tmp_path)

    monkeypatch.setattr(
        cli_backend_compile,
        "_initialize_runtime_artifact_state",
        lambda **kwargs: cli_models._RuntimeArtifactState(runtime_lib=runtime_lib),
    )

    def fake_prepare_backend_cache_setup(
        **kwargs: object,
    ) -> cli_models._BackendCacheSetup:
        cache_setup_kwargs.append(dict(kwargs))
        return cli_models._BackendCacheSetup(
            backend_environment={},
            artifact_contract=resolve_backend_artifact_contract(
                target=admit_target("native"), emit_mode="obj"
            ),
            cache_enabled=True,
            cache_key="module-cache",
            function_cache_key=None,
            cache_path=tmp_path / "module-cache.o",
            function_cache_path=None,
            stdlib_object_path=None,
            stdlib_object_cache_key=None,
            cache_candidates=(("module", tmp_path / "module-cache.o"),),
            cache_hit=False,
            cache_hit_tier=None,
        )

    monkeypatch.setattr(
        cli_backend_cache_setup,
        "_prepare_backend_cache_setup",
        fake_prepare_backend_cache_setup,
    )

    def fake_ensure_runtime_lib_ready(runtime_state: object, **kwargs: object) -> bool:
        assert isinstance(runtime_state, cli_models._RuntimeArtifactState)
        ensure_calls.append(runtime_state.runtime_lib)
        if not runtime_lib.exists():
            write_test_static_archive(runtime_lib, payload=b"runtime")
        runtime_state.native_runtime_build_identity = RUNTIME_BUILD_IDENTITY
        runtime_state.native_runtime_generation = native_runtime_generation_fixture(
            runtime_state.runtime_lib,
            RUNTIME_BUILD_IDENTITY,
            consume=kwargs.get("consume"),
        )
        return True

    monkeypatch.setattr(
        RUNTIME_NATIVE_BUILD, "_ensure_runtime_lib_ready", fake_ensure_runtime_lib_ready
    )
    monkeypatch.setattr(
        RUNTIME_CALLABLE_SYMBOLS,
        "_ensure_native_runtime_lib_ready_for_codegen",
        fake_ensure_runtime_lib_ready,
    )
    monkeypatch.setattr(
        RUNTIME_CALLABLE_SYMBOLS,
        "_runtime_callable_symbols_file",
        lambda runtime_lib_path, **_kwargs: (
            _runtime_callable_projection_fixture(symbols_file),
            None,
        ),
    )
    monkeypatch.setattr(
        cli_backend_compile,
        "_maybe_start_native_runtime_lib_ready_async",
        lambda *args, **kwargs: None,
    )

    prepared_backend_setup, backend_setup_error = (
        cli_backend_compile._prepare_backend_setup(
            function_digests=FunctionDigests(),
            split_runtime=False,
            is_wasm=False,
            emit_mode="bin",
            molt_root=tmp_path,
            runtime_cargo_profile="dev",
            target_triple=None,
            json_output=True,
            cargo_timeout=1.0,
            target=admit_target("native"),
            profile="dev",
            backend_cargo_profile="dev",
            linked=False,
            project_root=tmp_path,
            cache_dir=None,
            output_artifact=output_artifact,
            warnings=[],
            cache=True,
            ir={"functions": []},
            entry_module="__main__",
            module_graph_metadata=empty_module_graph_metadata,
            target_python=TARGET_PYTHON._DEFAULT_TARGET_PYTHON_VERSION,
            codegen=CodegenSelection(),
            rust_cpu=RustCpuPolicy.BASELINE,
        )
    )

    assert backend_setup_error is None
    assert prepared_backend_setup is not None
    assert prepared_backend_setup.cache_hit is False
    assert ensure_calls == [runtime_lib]
    assert cache_setup_kwargs[0]["native_runtime_codegen_binding"].semantic_digest == (
        _runtime_callable_projection_fixture(symbols_file).semantic_digest
    )


def test_prepare_backend_setup_uses_runtime_callable_digest_instead_of_native_async(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    runtime_lib = tmp_path / "libmolt_runtime.a"
    symbols_file = tmp_path / "libmolt_runtime.a.intrinsics.txt"
    symbols_file.write_text("molt_len\n", encoding="utf-8")
    output_artifact = tmp_path / "output.o"
    scheduled: list[tuple[Path | None, str | None, str, frozenset[str]]] = []
    cache_setup_kwargs: list[dict[str, object]] = []
    empty_module_graph_metadata = cli_models._ModuleGraphMetadata(
        logical_source_path_by_module={},
        namespace_portions_by_module={},
        module_is_package_by_module={},
        module_execution_kind_by_module={},
        frontend_module_costs={},
        module_source_role_by_module={},
        namespace_premise_by_module={},
        demanded_callables_by_module={},
    )
    _stub_backend_binary_ensure(monkeypatch, tmp_path)

    monkeypatch.setattr(
        cli_backend_compile,
        "_initialize_runtime_artifact_state",
        lambda **kwargs: cli_models._RuntimeArtifactState(runtime_lib=runtime_lib),
    )

    def fake_prepare_backend_cache_setup(
        **kwargs: object,
    ) -> cli_models._BackendCacheSetup:
        cache_setup_kwargs.append(dict(kwargs))
        return cli_models._BackendCacheSetup(
            backend_environment={},
            artifact_contract=resolve_backend_artifact_contract(
                target=admit_target("native"), emit_mode="obj"
            ),
            cache_enabled=True,
            cache_key="module-cache",
            function_cache_key=None,
            cache_path=tmp_path / "module-cache.o",
            function_cache_path=None,
            stdlib_object_path=None,
            stdlib_object_cache_key=None,
            cache_candidates=(("module", tmp_path / "module-cache.o"),),
            cache_hit=False,
            cache_hit_tier=None,
        )

    monkeypatch.setattr(
        cli_backend_cache_setup,
        "_prepare_backend_cache_setup",
        fake_prepare_backend_cache_setup,
    )

    def fake_ensure_runtime_lib_ready(runtime_state: object, **kwargs: object) -> bool:
        assert isinstance(runtime_state, cli_models._RuntimeArtifactState)
        if not runtime_lib.exists():
            write_test_static_archive(runtime_lib, payload=b"runtime")
        runtime_state.native_runtime_build_identity = RUNTIME_BUILD_IDENTITY
        runtime_state.native_runtime_generation = native_runtime_generation_fixture(
            runtime_state.runtime_lib,
            RUNTIME_BUILD_IDENTITY,
            consume=kwargs.get("consume"),
        )
        return True

    monkeypatch.setattr(
        RUNTIME_NATIVE_BUILD, "_ensure_runtime_lib_ready", fake_ensure_runtime_lib_ready
    )
    monkeypatch.setattr(
        RUNTIME_CALLABLE_SYMBOLS,
        "_ensure_native_runtime_lib_ready_for_codegen",
        fake_ensure_runtime_lib_ready,
    )
    monkeypatch.setattr(
        RUNTIME_CALLABLE_SYMBOLS,
        "_runtime_callable_symbols_file",
        lambda runtime_lib_path, **_kwargs: (
            _runtime_callable_projection_fixture(symbols_file),
            None,
        ),
    )
    monkeypatch.setattr(
        cli_backend_compile,
        "_maybe_start_native_runtime_lib_ready_async",
        lambda runtime_state, **kwargs: scheduled.append(
            (
                runtime_state.runtime_lib,
                cast(str | None, kwargs["target_triple"]),
                cast(str, kwargs["runtime_cargo_profile"]),
                frozenset(cast(set[str], kwargs["resolved_modules"])),
            )
        ),
    )

    prepared_backend_setup, backend_setup_error = (
        cli_backend_compile._prepare_backend_setup(
            function_digests=FunctionDigests(),
            split_runtime=False,
            is_wasm=False,
            emit_mode="bin",
            molt_root=tmp_path,
            runtime_cargo_profile="release-fast",
            target_triple=None,
            json_output=True,
            cargo_timeout=1.0,
            target=admit_target("native"),
            profile="release",
            backend_cargo_profile="release-fast",
            linked=False,
            project_root=tmp_path,
            cache_dir=None,
            output_artifact=output_artifact,
            warnings=[],
            cache=True,
            ir={"functions": []},
            entry_module="__main__",
            module_graph_metadata=empty_module_graph_metadata,
            target_python=TARGET_PYTHON._DEFAULT_TARGET_PYTHON_VERSION,
            resolved_modules={"__main__", "json"},
            codegen=CodegenSelection(),
            rust_cpu=RustCpuPolicy.BASELINE,
        )
    )

    assert backend_setup_error is None
    assert prepared_backend_setup is not None
    assert scheduled == []
    assert cache_setup_kwargs[0]["native_runtime_codegen_binding"].semantic_digest == (
        _runtime_callable_projection_fixture(symbols_file).semantic_digest
    )


def test_prepare_backend_setup_stages_runtime_callables_for_object_emit_without_async(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    runtime_lib = tmp_path / "libmolt_runtime.a"
    symbols_file = tmp_path / "libmolt_runtime.a.intrinsics.txt"
    symbols_file.write_text("molt_len\n", encoding="utf-8")
    output_artifact = tmp_path / "output.o"
    scheduled: list[Path | None] = []
    ensure_calls: list[Path | None] = []
    cache_setup_kwargs: list[dict[str, object]] = []
    empty_module_graph_metadata = cli_models._ModuleGraphMetadata(
        logical_source_path_by_module={},
        namespace_portions_by_module={},
        module_is_package_by_module={},
        module_execution_kind_by_module={},
        frontend_module_costs={},
        module_source_role_by_module={},
        namespace_premise_by_module={},
        demanded_callables_by_module={},
    )
    _stub_backend_binary_ensure(monkeypatch, tmp_path)

    monkeypatch.setattr(
        cli_backend_compile,
        "_initialize_runtime_artifact_state",
        lambda **kwargs: cli_models._RuntimeArtifactState(runtime_lib=runtime_lib),
    )
    monkeypatch.setattr(
        cli_backend_cache_setup,
        "_prepare_backend_cache_setup",
        lambda **kwargs: (
            cache_setup_kwargs.append(dict(kwargs))
            or cli_models._BackendCacheSetup(
                backend_environment={},
                artifact_contract=resolve_backend_artifact_contract(
                    target=admit_target("native"), emit_mode="obj"
                ),
                cache_enabled=True,
                cache_key="module-cache",
                function_cache_key=None,
                cache_path=tmp_path / "module-cache.o",
                function_cache_path=None,
                stdlib_object_path=None,
                stdlib_object_cache_key=None,
                cache_candidates=(("module", tmp_path / "module-cache.o"),),
                cache_hit=False,
                cache_hit_tier=None,
            )
        ),
    )

    def fake_ensure_runtime_lib_ready(runtime_state: object, **kwargs: object) -> bool:
        assert isinstance(runtime_state, cli_models._RuntimeArtifactState)
        ensure_calls.append(runtime_state.runtime_lib)
        if not runtime_lib.exists():
            write_test_static_archive(runtime_lib, payload=b"runtime")
        runtime_state.native_runtime_build_identity = RUNTIME_BUILD_IDENTITY
        runtime_state.native_runtime_generation = native_runtime_generation_fixture(
            runtime_state.runtime_lib,
            RUNTIME_BUILD_IDENTITY,
            consume=kwargs.get("consume"),
        )
        return True

    monkeypatch.setattr(
        RUNTIME_NATIVE_BUILD, "_ensure_runtime_lib_ready", fake_ensure_runtime_lib_ready
    )
    monkeypatch.setattr(
        RUNTIME_CALLABLE_SYMBOLS,
        "_ensure_native_runtime_lib_ready_for_codegen",
        fake_ensure_runtime_lib_ready,
    )
    monkeypatch.setattr(
        RUNTIME_CALLABLE_SYMBOLS,
        "_runtime_callable_symbols_file",
        lambda runtime_lib_path, **_kwargs: (
            _runtime_callable_projection_fixture(symbols_file),
            None,
        ),
    )
    monkeypatch.setattr(
        cli_backend_compile,
        "_maybe_start_native_runtime_lib_ready_async",
        lambda runtime_state, **kwargs: scheduled.append(runtime_state.runtime_lib),
    )

    prepared_backend_setup, backend_setup_error = (
        cli_backend_compile._prepare_backend_setup(
            function_digests=FunctionDigests(),
            split_runtime=False,
            is_wasm=False,
            emit_mode="obj",
            molt_root=tmp_path,
            runtime_cargo_profile="release-fast",
            target_triple=None,
            json_output=True,
            cargo_timeout=1.0,
            target=admit_target("native"),
            profile="release",
            backend_cargo_profile="release-fast",
            linked=False,
            project_root=tmp_path,
            cache_dir=None,
            output_artifact=output_artifact,
            warnings=[],
            cache=True,
            ir={"functions": []},
            entry_module="__main__",
            module_graph_metadata=empty_module_graph_metadata,
            target_python=TARGET_PYTHON._DEFAULT_TARGET_PYTHON_VERSION,
            resolved_modules={"__main__"},
            codegen=CodegenSelection(),
            rust_cpu=RustCpuPolicy.BASELINE,
        )
    )

    assert backend_setup_error is None
    assert prepared_backend_setup is not None
    assert ensure_calls == [runtime_lib]
    assert scheduled == []
    assert (
        prepared_backend_setup.runtime_state.native_runtime_codegen_binding.callable_symbols.path
        == symbols_file
    )
    assert cache_setup_kwargs[0]["native_runtime_codegen_binding"].semantic_digest == (
        _runtime_callable_projection_fixture(symbols_file).semantic_digest
    )


def test_initialize_runtime_artifact_state_assigns_native_object_runtime_lib(
    tmp_path: Path,
) -> None:
    state = RUNTIME_BUILD._initialize_runtime_artifact_state(
        is_wasm=False,
        emit_mode="obj",
        molt_root=tmp_path,
        runtime_cargo_profile="release-fast",
        target_triple=None,
        stdlib_profile="micro",
        rust_cpu=RustCpuPolicy.BASELINE,
    )

    assert state.runtime_lib == RUNTIME_PATHS._runtime_lib_path(
        tmp_path,
        "release-fast",
        None,
        stdlib_profile="micro",
    )


def test_ensure_native_runtime_lib_ready_for_codegen_awaits_async_future(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    class FakeFuture:
        def __init__(self) -> None:
            self.calls = 0

        def done(self) -> bool:
            return False

        def result(self) -> bool:
            self.calls += 1
            return True

    fake_future = FakeFuture()
    runtime_state = cli_models._RuntimeArtifactState(
        runtime_lib=tmp_path / "libmolt_runtime.a",
        runtime_lib_ready_future=fake_future,
        native_runtime_build_identity=RUNTIME_BUILD_IDENTITY,
        native_runtime_generation=native_runtime_generation_fixture(
            tmp_path / "libmolt_runtime.a", RUNTIME_BUILD_IDENTITY
        ),
    )
    monkeypatch.setattr(
        RUNTIME_NATIVE_BUILD,
        "_ensure_runtime_lib_ready",
        lambda *args, **kwargs: (_ for _ in ()).throw(
            AssertionError("sync runtime build should not run when async future exists")
        ),
    )
    phase_starts: dict[str, float] = {}

    ready = RUNTIME_NATIVE_BUILD._ensure_native_runtime_lib_ready_for_codegen(
        runtime_state,
        target_triple=None,
        json_output=True,
        runtime_cargo_profile="release-fast",
        molt_root=tmp_path,
        cargo_timeout=1.0,
        diagnostics_enabled=False,
        phase_starts=phase_starts,
    )

    assert ready is True
    assert fake_future.calls == 1


def test_ensure_native_runtime_lib_ready_for_codegen_passes_resolved_modules(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    runtime_state = cli_models._RuntimeArtifactState(
        runtime_lib=tmp_path / "libmolt_runtime.a"
    )
    captured: list[frozenset[str]] = []

    def fake_ensure_runtime_lib_ready(runtime_state, **kwargs) -> bool:
        captured.append(frozenset(cast(set[str], kwargs["resolved_modules"])))
        runtime_state.native_runtime_build_identity = RUNTIME_BUILD_IDENTITY
        runtime_state.native_runtime_generation = native_runtime_generation_fixture(
            runtime_state.runtime_lib,
            RUNTIME_BUILD_IDENTITY,
            consume=kwargs.get("consume"),
        )
        return True

    monkeypatch.setattr(
        RUNTIME_NATIVE_BUILD,
        "_ensure_runtime_lib_ready",
        fake_ensure_runtime_lib_ready,
    )

    ready = RUNTIME_NATIVE_BUILD._ensure_native_runtime_lib_ready_for_codegen(
        runtime_state,
        target_triple=None,
        json_output=True,
        runtime_cargo_profile="release-fast",
        molt_root=tmp_path,
        cargo_timeout=1.0,
        diagnostics_enabled=False,
        phase_starts={},
        resolved_modules={"json", "socket"},
    )

    assert ready is True
    assert captured == [frozenset({"json", "socket"})]


def test_prepare_backend_runtime_context_closes_native_exports_for_atomic_pair(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    runtime_state = cli_models._RuntimeArtifactState()
    prepared_backend_setup = cli_models._PreparedBackendSetup(
        backend="native",
        runtime_state=runtime_state,
        backend_bin=tmp_path / "molt-backend",
        cache_setup=cli_models._BackendCacheSetup(
            backend_environment={},
            artifact_contract=resolve_backend_artifact_contract(
                target=admit_target("native"), emit_mode="obj"
            ),
            cache_enabled=True,
            cache_key=None,
            function_cache_key=None,
            cache_path=None,
            function_cache_path=None,
            stdlib_object_path=None,
            stdlib_object_cache_key=None,
            cache_candidates=(),
            cache_hit=False,
            cache_hit_tier=None,
        ),
        cache_hit=False,
        cache_hit_tier=None,
        cache_key=None,
        function_cache_key=None,
        cache_path=None,
        function_cache_path=None,
        stdlib_object_path=None,
        cache_candidates=[],
    )
    captured: list[tuple[str, frozenset[str], frozenset[str], frozenset[str]]] = []

    monkeypatch.setattr(
        cli_backend_compile,
        "_ensure_runtime_wasm_both",
        lambda runtime_state, **kwargs: (
            captured.append(
                (
                    "both",
                    frozenset(cast(set[str], kwargs["resolved_modules"])),
                    frozenset(cast(set[str], kwargs["required_link_features"])),
                    frozenset(cast(set[str], kwargs["required_exports"])),
                )
            )
            or True
        ),
    )
    native_plan = cast(
        cli_models._ExternalPackageNativeArtifactPlan,
        types.SimpleNamespace(
            runtime_export_symbols=lambda: frozenset({"PyTuple_New"})
        ),
    )

    runtime_context, failure = cli_backend_compile._prepare_backend_runtime_context(
        profile="dev",
        prepared_backend_setup=prepared_backend_setup,
        is_wasm_freestanding=False,
        json_output=True,
        runtime_cargo_profile="dev-fast",
        cargo_timeout=1.0,
        molt_root=tmp_path,
        stdlib_profile="micro",
        resolved_modules={"asyncio", "ssl"},
        required_link_features=frozenset({"molt_gpu_primitives"}),
        native_artifact_plan=native_plan,
    )

    assert failure is None
    assert runtime_context is not None
    assert runtime_context.ensure_runtime_wasm_both({"molt_sub"}) is True
    assert captured == [
        (
            "both",
            frozenset({"asyncio", "ssl"}),
            frozenset({"molt_gpu_primitives"}),
            frozenset({"molt_sub", "PyTuple_New"}),
        ),
    ]


def test_prepare_backend_runtime_context_reuses_setup_callable_symbols_digest(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    runtime_state = cli_models._RuntimeArtifactState(
        runtime_lib=tmp_path / "libmolt_runtime.a"
    )
    cache_setup = cli_models._BackendCacheSetup(
        backend_environment={},
        artifact_contract=resolve_backend_artifact_contract(
            target=admit_target("native"), emit_mode="obj"
        ),
        cache_enabled=True,
        cache_key=None,
        function_cache_key=None,
        cache_path=None,
        function_cache_path=None,
        stdlib_object_path=None,
        stdlib_object_cache_key=None,
        cache_candidates=(),
        cache_hit=False,
        cache_hit_tier=None,
    )
    prepared_backend_setup = cli_models._PreparedBackendSetup(
        backend="native",
        runtime_state=runtime_state,
        backend_bin=tmp_path / "molt-backend",
        cache_setup=cache_setup,
        cache_hit=False,
        cache_hit_tier=None,
        cache_key=None,
        function_cache_key=None,
        cache_path=None,
        function_cache_path=None,
        stdlib_object_path=None,
        cache_candidates=[],
        runtime_callable_symbols_digest="a" * 64,
    )

    monkeypatch.setattr(
        cli_backend_compile,
        "_stage_runtime_callable_symbols_for_native_codegen",
        lambda *args, **kwargs: (_ for _ in ()).throw(
            AssertionError("unexpected callable-symbol restaging")
        ),
    )

    runtime_context, failure = cli_backend_compile._prepare_backend_runtime_context(
        profile="dev",
        prepared_backend_setup=prepared_backend_setup,
        is_wasm_freestanding=False,
        json_output=True,
        runtime_cargo_profile="dev-fast",
        cargo_timeout=1.0,
        molt_root=tmp_path,
        stdlib_profile="micro",
        resolved_modules={"builtins"},
    )

    assert failure is None
    assert runtime_context is not None
    assert runtime_context.runtime_state is runtime_state


def test_prepare_backend_runtime_context_stages_callable_symbols_without_setup_digest(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    runtime_state = cli_models._RuntimeArtifactState(
        runtime_lib=tmp_path / "libmolt_runtime.a"
    )
    cache_setup = cli_models._BackendCacheSetup(
        backend_environment={},
        artifact_contract=resolve_backend_artifact_contract(
            target=admit_target("native"), emit_mode="obj"
        ),
        cache_enabled=True,
        cache_key=None,
        function_cache_key=None,
        cache_path=None,
        function_cache_path=None,
        stdlib_object_path=None,
        stdlib_object_cache_key=None,
        cache_candidates=(),
        cache_hit=False,
        cache_hit_tier=None,
    )
    prepared_backend_setup = cli_models._PreparedBackendSetup(
        backend="native",
        runtime_state=runtime_state,
        backend_bin=tmp_path / "molt-backend",
        cache_setup=cache_setup,
        cache_hit=False,
        cache_hit_tier=None,
        cache_key=None,
        function_cache_key=None,
        cache_path=None,
        function_cache_path=None,
        stdlib_object_path=None,
        cache_candidates=[],
    )
    sentinel_failure = object()
    captured: list[frozenset[str]] = []

    monkeypatch.setattr(
        cli_backend_compile,
        "_stage_runtime_callable_symbols_for_native_codegen",
        lambda *args, **kwargs: (
            captured.append(frozenset(cast(set[str], kwargs["resolved_modules"])))
            or "",
            sentinel_failure,
        ),
    )

    runtime_context, failure = cli_backend_compile._prepare_backend_runtime_context(
        profile="dev",
        prepared_backend_setup=prepared_backend_setup,
        is_wasm_freestanding=False,
        json_output=True,
        runtime_cargo_profile="dev-fast",
        cargo_timeout=1.0,
        molt_root=tmp_path,
        stdlib_profile="micro",
        resolved_modules={"builtins", "sys"},
    )

    assert runtime_context is None
    assert failure is sentinel_failure
    assert captured == [frozenset({"builtins", "sys"})]


def test_runtime_compile_key_is_stable_across_user_import_graph(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setattr(RUNTIME_WASM_BUILD_SPEC, "_cargo_build_env", lambda: {})
    common = dict(
        reloc=False,
        cargo_profile="dev-fast",
        simd_enabled=True,
        freestanding=False,
        stdlib_profile="micro",
        required_link_features=frozenset(),
    )
    first = RUNTIME_WASM_BUILD_SPEC._compute_runtime_wasm_build_spec(
        tmp_path,
        "runtime.wasm",
        build_profile="release",
        resolved_modules={"json"},
        required_exports={"runtime_init"},
        **common,
    )
    second = RUNTIME_WASM_BUILD_SPEC._compute_runtime_wasm_build_spec(
        tmp_path,
        "runtime.wasm",
        build_profile="release",
        resolved_modules={"ssl"},
        required_exports={"fast_list_append"},
        **common,
    )
    assert first.cargo_rustflags == second.cargo_rustflags
    assert first.fingerprint_features == second.fingerprint_features
    features = frozenset(first.fingerprint_features)
    assert {"stdlib_micro", "no-default-features"} <= features
    assert (
        cli_runtime_features.profile_link_features(
            "micro", target=_target("wasm32-wasip1")
        )
        <= features
    )
    assert "stdlib_serial" not in features
    assert "stdlib_net" not in features


def test_runtime_artifact_fingerprint_match_fails_closed_without_stored_fingerprint(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    artifact = tmp_path / "runtime.wasm"
    artifact.write_bytes(b"\0asm\x01\0\0\0")
    fingerprint_path = tmp_path / "missing.fingerprint"

    assert (
        RUNTIME_FINGERPRINTS._runtime_artifact_fingerprint_matches(
            artifact,
            {"hash": "expected"},
            fingerprint_path,
            environment=ProcessEnvironment(os.environ),
            require_artifact_digest=True,
        )
        is False
    )


# Any 64-hex value is a valid runtime integrity-pin key; the real key is the
# runtime fingerprint meta digest (resolved profile/feature identity).
_TEST_RUNTIME_META_DIGEST = "ab" * 32


def test_reloc_runtime_wasm_exports_runtime_owned_gpu_intrinsics(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setattr(RUNTIME_WASM_BUILD_SPEC, "_cargo_build_env", lambda: {})
    spec = RUNTIME_WASM_BUILD_SPEC._compute_runtime_wasm_build_spec(
        tmp_path,
        "runtime_reloc.wasm",
        build_profile="release",
        reloc=True,
        cargo_profile="dev-fast",
        simd_enabled=True,
        freestanding=False,
        stdlib_profile="micro",
        resolved_modules={"molt.gpu.tensor"},
        required_exports=None,
        required_link_features=frozenset(),
    )
    assert "link-arg=--import-memory" not in spec.cargo_rustflags
    assert "link-arg=--import-table" not in spec.cargo_rustflags
    gpu_export = (
        "link-arg=--export-if-defined="
        f"{compiled_execution_symbol('molt_gpu_matmul_contiguous')}"
    )
    assert gpu_export not in spec.cargo_rustflags
    assert gpu_export in spec.runtime_exports


def _install_fake_wasm_link_runner(
    monkeypatch: pytest.MonkeyPatch,
    *,
    fixture_root: RuntimeFixtureRoot,
    molt_root: Path,
    app_input_paths: tuple[Path, ...],
    link_calls: list[list[str]] | None = None,
    linked_bytes: bytes = b"\0asm\x01\0\0\0",
    app_bytes: bytes | None = None,
) -> dict[Path, SourceExtensionLinkRequirements]:
    plans: dict[Path, SourceExtensionLinkRequirements] = {}
    # wasm-ld reads the link tool's import allowlist directly, so the parent
    # binds it as a producer input. The fixture root carries the real file.
    allowlist = molt_root / "tools" / "wasm_allowed_imports.txt"
    allowlist_bytes = (
        Path(__file__).resolve().parents[2] / "tools" / "wasm_allowed_imports.txt"
    ).read_bytes()
    # A second runner over the same root (an interleaving rival) must not
    # replace the file a deployment already admitted.
    if not allowlist.is_file() or allowlist.read_bytes() != allowlist_bytes:
        allowlist.parent.mkdir(parents=True, exist_ok=True)
        allowlist.write_bytes(allowlist_bytes)

    # These deployment/link-plan tests replace external tool execution. Admit
    # only their declared, independently valid empty module inputs; this fixture
    # does not claim to exercise the attested structural validator.
    def validate_empty_app(path: Path) -> None:
        assert path in app_input_paths
        assert path.read_bytes() == b"\0asm\x01\0\0\0"

    monkeypatch.setattr(
        cli_non_native_output, "_validate_wasm_structural", validate_empty_app
    )
    # This child is mocked, but its scanner remains a real content input.
    # The shared native-image fixture proves custody, not scanner behavior.
    scanner = fixture_root.native_executable("molt-wasm-facts")
    # This same fixture owns the substituted link process and its file-backed
    # selected image. The bytes prove input custody, not execution of a real SDK.
    linker = fixture_root.native_executable("mock-tools/wasm-ld")
    linker_identity = cli_non_native_output.wasm_toolchain.WasmLinkerIdentity(
        linker,
        "fixture-selected-linker",
        "fixture-selected-linker",
        hashlib.sha256(linker.read_bytes()).hexdigest(),
    )
    monkeypatch.setattr(
        cli_non_native_output.wasm_toolchain,
        "resolve_wasm_linker",
        lambda _compiler_root: linker_identity,
    )
    from molt.toolchain_identity import stable_regular_file_identity

    sdk_archives = tuple(
        stable_regular_file_identity(
            fixture_root.native_executable(f"mock-tools/{archive}"),
            label="fixture WASI SDK archive",
        )
        for archive in ("libc.a", "libclang_rt.builtins.a")
    )
    monkeypatch.setattr(
        cli_non_native_output.wasm_link_inputs,
        "wasm_side_module_sdk_archives",
        lambda: sdk_archives,
    )
    optimizer_fact = mock_wasm_optimizer_cache_fact(fixture_root)
    monkeypatch.setattr(
        cli_non_native_output, "wasm_optimizer_cache_fact", lambda: optimizer_fact
    )

    def fake_run(
        cmd: list[str],
        **kwargs: object,
    ) -> subprocess.CompletedProcess[str]:
        del kwargs
        command = list(cmd)
        plan = None
        if "--native-link-plan" in command:
            plan_path = Path(command[command.index("--native-link-plan") + 1])
            plan = plans[plan_path] = read_source_extension_link_plan(
                plan_path,
                expected_target_triple="wasm32-unknown-unknown"
                if "--freestanding" in command
                else "wasm32-wasip1",
            )
        if "--output" not in command and "--split-runtime" not in command:
            return subprocess.CompletedProcess(command, 0, "", "")
        assert command[command.index("--wasm-facts-scanner") + 1] == str(scanner)
        expected_inputs = [
            (Path(command[index + 1]), command[index + 2])
            for index, argument in enumerate(command)
            if argument == "--expected-input"
        ]
        assert scanner.resolve() in {path for path, _digest in expected_inputs}
        assert (linker.resolve(), linker_identity.sha256) in expected_inputs
        selected_linker = command.index("--wasm-linker")
        assert command[selected_linker + 1 : selected_linker + 3] == [
            str(linker),
            str(linker.resolve()),
        ]
        assert allowlist.resolve() in {path for path, _digest in expected_inputs}
        for archive in sdk_archives:
            assert ((archive.path, archive.sha256) in expected_inputs) == (
                "--split-runtime" in command
            )
        for path, digest in expected_inputs:
            assert digest == hashlib.sha256(path.read_bytes()).hexdigest()
        if link_calls is not None:
            link_calls.append(command)
        valid_wasm = b"\0asm\x01\0\0\0"
        from molt import artifact_publication

        payloads: dict[str, tuple[Path, bytes]] = {}
        if "--output" in command:
            output_path = Path(command[command.index("--output") + 1])
            output_path.parent.mkdir(parents=True, exist_ok=True)
            payloads["linked"] = (output_path, linked_bytes)
        if "--split-runtime" in command:
            split_dir = Path(command[command.index("--split-output-dir") + 1])
            split_dir.mkdir(parents=True, exist_ok=True)
            shared_runtime = Path(command[command.index("--runtime-shared") + 1])
            payloads.update(
                app=(
                    split_dir / "app.wasm",
                    app_bytes if app_bytes is not None else valid_wasm,
                ),
                runtime=(split_dir / "molt_runtime.wasm", shared_runtime.read_bytes()),
            )
        payloads.update(
            mock_wasm_optimizer_publications(
                command,
                {role: value for role, value in payloads.items() if role == "linked"},
                optimizer_fact,
            )
        )
        candidates = {}
        for role, (final, payload) in payloads.items():
            stage = artifact_publication.staged_output_path(final)
            stage.write_bytes(payload)
            candidates[role] = (stage, final)
        if plan is not None and plan.items:
            # This fixture replaces the external linker, including its receipt.
            # It proves command-plan transport and atomic publication, not C-API
            # extraction. Real member admission is covered by
            # test_link_selection_admission.py; do not bypass the consumer check.
            from molt.cli.link_selection_admission import (
                LINK_SELECTION_SCHEMA,
                link_selection_policy,
                write_link_selection,
            )
            from molt.link_outputs import link_selection_path

            assert not plan.providers
            inputs = []
            for index, item in enumerate(plan.inputs):
                content = Path(item.path).read_bytes()
                assert hashlib.sha256(content).hexdigest() == item.sha256
                inputs.append(
                    {
                        "input_index": index,
                        "sha256": item.sha256,
                        "members": [] if content.startswith(b"!<arch>\n") else None,
                    }
                )
            selection = {
                "schema": LINK_SELECTION_SCHEMA,
                "selection": "extracted-before-dead-stripping",
                **link_selection_policy(),
                "inputs": inputs,
            }
            roles = {role: selection for role in ("linked", "app") if role in payloads}
            selection_anchor = payloads["linked" if "--output" in command else "app"][0]
            final = link_selection_path(selection_anchor)
            stage = artifact_publication.staged_output_path(final)
            write_link_selection(stage, roles)
            candidates["selection"] = (stage, final)
        request = (
            cli_link_fingerprints.FinalLinkReceiptRequest.read(
                Path(command[command.index("--link-receipt-request") + 1])
            )
            if "--link-receipt-request" in command
            else None
        )
        cli_link_fingerprints.publish_link_outputs(candidates, receipt=request)
        return subprocess.CompletedProcess(command, 0, "", "")

    monkeypatch.setattr(cli_non_native_output, "_run_completed_command", fake_run)
    monkeypatch.setattr(
        cli_non_native_output,
        "local_python_import_closure",
        lambda _root, _entries, *, cache_root, reuse_resolved_queries: (
            LocalPythonSourceClosure(
                paths=(),
                source_sha256={},
                content_digest=hashlib.sha256(b"").hexdigest(),
                source_bytes=0,
            )
        ),
    )
    return plans


def _write_split_runtime_vfs_support(molt_root: Path) -> None:
    wasm_root = molt_root / "wasm"
    wasm_root.mkdir(parents=True, exist_ok=True)
    canonical_wasm_root = ROOT / "wasm"
    graph_name = "browser_asset_graph.generated.json"
    graph_bytes = (canonical_wasm_root / graph_name).read_bytes()
    (wasm_root / graph_name).write_bytes(graph_bytes)
    graph = json.loads(graph_bytes)
    for asset in graph["assets"]:
        destination = wasm_root / asset
        destination.parent.mkdir(parents=True, exist_ok=True)
        destination.write_bytes((canonical_wasm_root / asset).read_bytes())


def _prepared_runtime_pair_state(
    shared: Path, reloc: Path
) -> cli_models._RuntimeArtifactState:
    from molt.cli.runtime_wasm_generation import SourceRuntimeWasmGeneration
    from molt.toolchain_identity import stable_regular_file_identity
    from tests.runtime_build_identity_helper import (
        runtime_build_identity,
        runtime_cargo_environment_inputs,
    )

    manifest = shared.with_name("molt_runtime.generation.json")
    manifest.write_text("{}\n", encoding="utf-8")
    return cli_models._RuntimeArtifactState(
        runtime_wasm_pair=SourceRuntimeWasmGeneration(
            shared=shared,
            reloc=reloc,
            manifest=manifest,
            shared_identity=runtime_build_identity("shared", "prepared"),
            reloc_identity=runtime_build_identity("reloc", "prepared"),
            receipt_identity=stable_regular_file_identity(
                manifest, label="fixture runtime receipt"
            ),
            shared_member_identity=stable_regular_file_identity(
                shared, label="fixture runtime"
            ),
            reloc_member_identity=stable_regular_file_identity(
                reloc, label="fixture reloc runtime"
            ),
            cargo_environment=runtime_cargo_environment_inputs(),
            payload={},
        ),
    )


@pytest.mark.usefixtures("host_syntax_facts")
def test_prepare_non_native_build_result_skips_unchanged_linked_wasm_relink(
    isolated_molt_cache: Path,
    runtime_fixture_root: RuntimeFixtureRoot,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    from molt import build_record
    from molt.default_paths import shared_stdlib_cache_entry
    from molt.toolchain_identity import stable_regular_file_identity

    archive_dir, _lock = shared_stdlib_cache_entry(isolated_molt_cache, "a" * 64)
    archive_dir.mkdir(parents=True)
    stdlib_archive = archive_dir / "stdlib.a"
    stdlib_archive.write_bytes(static_archive_bytes(b"first"))

    output_wasm = tmp_path / "out" / "output.wasm"
    output_wasm.parent.mkdir(parents=True, exist_ok=True)
    output_wasm.write_bytes(b"\0asm\x01\0\0\0")
    linked_wasm = tmp_path / "out" / "output_linked.wasm"
    runtime_wasm = tmp_path / "runtime" / "molt_runtime.wasm"
    runtime_wasm.parent.mkdir(parents=True, exist_ok=True)
    runtime_wasm.write_bytes(b"\0asm\x01\0\0\0runtime")
    runtime_reloc_wasm = tmp_path / "runtime" / "molt_runtime_reloc.wasm"
    runtime_reloc_wasm.write_bytes(b"\0asm\x01\0\0\0reloc")
    molt_root = tmp_path / "source"
    wasm_link = molt_root / "tools" / "wasm_link.py"
    wasm_link.parent.mkdir(parents=True, exist_ok=True)
    wasm_link.write_text("# linker\n", encoding="utf-8")
    # Materialize a tooling module within the admitted checkout source.
    deployment_source = molt_root / "src" / "molt" / "cli" / "non_native_output.py"
    deployment_source.parent.mkdir(parents=True)
    deployment_source.write_text("# deployment\n", encoding="utf-8")
    link_calls: list[list[str]] = []

    linked_bytes = b"\0asm\x01\0\0\0\x00\x03\x01xA"
    _install_fake_wasm_link_runner(
        monkeypatch,
        molt_root=molt_root,
        fixture_root=runtime_fixture_root,
        link_calls=link_calls,
        linked_bytes=linked_bytes,
        app_input_paths=(output_wasm, tmp_path / "relocated" / "output.wasm"),
    )
    closure_digests: dict[Path, str] = {}

    def capture_closure(
        root: Path,
        seeds: tuple[Path, ...],
        *,
        cache_root: Path,
        reuse_resolved_queries: bool,
    ) -> LocalPythonSourceClosure:
        assert cache_root != isolated_molt_cache
        assert reuse_resolved_queries
        closure = local_python_import_closure(
            root, seeds, cache_root=isolated_molt_cache
        )
        (seed,) = seeds
        assert closure.paths == (seed,)
        closure_digests[seed] = closure.content_digest
        return closure

    monkeypatch.setattr(
        cli_non_native_output,
        "local_python_import_closure",
        capture_closure,
    )
    fingerprints: list[dict[str, Any]] = []
    real_link_fingerprint = cli_link_fingerprints._link_fingerprint

    def capture_link_fingerprint(
        *,
        project_root: Path,
        inputs: list[Path],
        link_cmd: list[str],
        tool_facts: Sequence[Mapping[str, object]] = (),
        stored_fingerprint: dict[str, object] | None = None,
        runtime_binding: NativeRuntimeCodegenBinding | None = None,
        observed_inputs: Mapping[str, build_record.StableRegularFileObservation]
        | None = None,
    ) -> dict[str, str | None] | None:
        assert wasm_link not in inputs
        by_role = {fact["role"]: fact for fact in tool_facts if "role" in fact}
        optimizer = [fact for fact in tool_facts if fact.get("tool") == "wasm-opt"]
        assert len(optimizer) == 1
        assert set(optimizer[0]) == {"tool", "sha256", "binaryen_version"}
        assert by_role["wasm-link-source-closure"] == {
            "role": "wasm-link-source-closure",
            "content_digest": closure_digests[wasm_link],
            "imports": "isolated-source",
        }
        assert (
            by_role["wasm-deployment"]["source_digest"]
            == closure_digests[deployment_source]
        )
        assert by_role["wasm-native-link-plan"]["role"] == "wasm-native-link-plan"
        assert "--native-link-plan" not in link_cmd
        assert "--runtime-generation" not in link_cmd
        assert "--runtime-family-digest" not in link_cmd
        assert runtime_wasm not in inputs
        assert runtime_reloc_wasm in inputs
        assert observed_inputs is not None
        observation = observed_inputs[str(runtime_reloc_wasm)]
        assert observation.identity.path == runtime_reloc_wasm
        assert runtime_state.runtime_wasm_pair is not None
        assert (
            observation.identity
            is runtime_state.runtime_wasm_pair.reloc_member_identity
        )
        result = real_link_fingerprint(
            project_root=project_root,
            inputs=inputs,
            link_cmd=link_cmd,
            tool_facts=tool_facts,
            stored_fingerprint=stored_fingerprint,
            runtime_binding=runtime_binding,
            observed_inputs=observed_inputs,
        )
        if result is not None:
            fingerprints.append(result)
        return result

    monkeypatch.setattr(
        cli_link_fingerprints, "_link_fingerprint", capture_link_fingerprint
    )
    runtime_state = _prepared_runtime_pair_state(runtime_wasm, runtime_reloc_wasm)

    admission_calls: list[set[str] | None] = []
    admission_ok = True

    def admit_pair(required=None):
        admission_calls.append(required)
        return admission_ok

    common_kwargs = {
        "is_wasm": True,
        "is_wasm_freestanding": False,
        "linked": True,
        "require_linked": False,
        "linked_output_path": linked_wasm,
        "output_artifact": output_wasm,
        "json_output": True,
        "resolved_capability_policy": CapabilityManifest().resolve(),
        "runtime_state": runtime_state,
        "ensure_runtime_wasm_both": admit_pair,
        "runtime_cargo_profile": "dev-fast",
        "molt_root": molt_root,
        "split_runtime": False,
        "precompile": False,
        "wasm_facts_scanner": tmp_path / "molt-wasm-facts",
        "app_export_contract_path": empty_app_export_contract(tmp_path, "app"),
        "stdlib_archive": stdlib_archive,
        "source_digests": bytes(20),
    }

    # A checkout cannot borrow deployment source from another tree.
    monkeypatch.delenv("MOLT_BUNDLE_ROOT", raising=False)
    unrelated_source, source_error = (
        cli_non_native_output._prepare_non_native_build_result(
            validate_inputs=lambda: None, **common_kwargs
        )
    )
    assert unrelated_source is None and source_error is not None
    assert "Python tooling source is outside project root" in capsys.readouterr().out
    assert link_calls == []
    monkeypatch.setattr(cli_non_native_output, "__file__", str(deployment_source))

    # This fixture admits an independent empty Wasm module. Use the real
    # backend publication that moves those validated bytes to the linker.
    from molt.cli import runtime_wasm_validation

    contract = BackendArtifactContract(BackendArtifactKind.WASM_OBJECT)
    original = output_wasm.read_bytes()
    assert original == b"\0asm\x01\0\0\0"
    emitted = tmp_path / "backend-output.wasm"
    emitted.write_bytes(original)

    def validate_fixture_app(path: Path) -> str | None:
        return None if path.read_bytes() == original else "unexpected app bytes"

    with monkeypatch.context() as publication:
        publication.setattr(
            runtime_wasm_validation,
            "_reusable_wasm_artifact_validation_error",
            validate_fixture_app,
        )
        result = cli_backend_cache._stage_backend_output_and_caches(
            tmp_path,
            emitted,
            output_wasm,
            cache_path=None,
            cache_key=None,
            stdlib_object_cache_key=None,
            function_cache_path=None,
            warnings=[],
            artifact_contract=contract,
        )
    assert result.error is None and result.validation is not None
    validation = result.validation

    def repeated_validation(path: Path) -> str:
        pytest.fail(f"backend proof was ignored for {path}")

    common_kwargs["output_validation"] = validation
    with monkeypatch.context() as transfer:
        transfer.setattr(
            cli_non_native_output, "_validate_wasm_structural", repeated_validation
        )
        # A byte-distinct, structurally valid module cannot borrow the proof.
        output_wasm.write_bytes(original + b"\0\x01\0")
        rejected_app, rejected_app_err = (
            cli_non_native_output._prepare_non_native_build_result(
                validate_inputs=lambda: None, **common_kwargs
            )
        )
        assert rejected_app is None and rejected_app_err is not None
        assert "application bytes differ from validated backend output" in (
            capsys.readouterr().out
        )
        assert not linked_wasm.exists() and not link_calls
        if os.name != "nt":
            other = tmp_path / "same-bytes.wasm"
            other.write_bytes(original)
            output_wasm.unlink()
            output_wasm.symlink_to(other)
            rejected_alias, alias_error = (
                cli_non_native_output._prepare_non_native_build_result(
                    validate_inputs=lambda: None, **common_kwargs
                )
            )
            assert rejected_alias is None and alias_error is not None
            assert "not one stable regular file" in capsys.readouterr().out
            assert not linked_wasm.exists() and not link_calls
            output_wasm.unlink()
        output_wasm.write_bytes(original)
    monkeypatch.setattr(
        cli_non_native_output, "_validate_wasm_structural", repeated_validation
    )

    first_phase_starts: dict[str, float] = {"backend_cache_write": 0.0}
    with build_record.recording(tmp_path / "recording") as ledger:
        first, first_err = cli_non_native_output._prepare_non_native_build_result(
            validate_inputs=lambda: None,
            **common_kwargs,
            phase_starts=first_phase_starts,
        )
    build_record.resolve_observed(ledger, (isolated_molt_cache,))
    assert str(stdlib_archive) not in ledger.files
    allowlist = wasm_link.with_name("wasm_allowed_imports.txt")
    assert (
        ledger.files[str(allowlist)].sha256
        == hashlib.sha256(allowlist.read_bytes()).hexdigest()
    )
    assert first_err is None
    assert first is not None
    assert len(link_calls) == 1
    # The link is its own diagnostics phase, started after the cache write and
    # closed by the publish marker, so its wall time is never charged to
    # backend_cache_write.
    assert (
        0.0
        < first_phase_starts["wasm_link_prepare"]
        <= first_phase_starts["wasm_link"]
        <= first_phase_starts["wasm_publish"]
    )
    first_cmd = link_calls[0]
    linked_output_arg = Path(first_cmd[first_cmd.index("--output") + 1])
    assert first_cmd[:8] == [
        sys.executable,
        "-I",
        "-B",
        "-X",
        f"pycache_prefix={linked_output_arg.parent / 'bytecode'}",
        str(wasm_link),
        "--runtime",
        str(runtime_reloc_wasm),
    ]
    assert first_cmd[first_cmd.index("--stdlib-archive") + 1] == str(stdlib_archive)
    assert [
        str(stdlib_archive),
        hashlib.sha256(stdlib_archive.read_bytes()).hexdigest(),
    ] in [
        first_cmd[index + 1 : index + 3]
        for index, argument in enumerate(first_cmd)
        if argument == "--expected-input"
    ]
    assert "--runtime-shared" not in first_cmd
    assert first_cmd[first_cmd.index("--runtime-generation") + 1] == str(
        runtime_state.runtime_wasm_pair.manifest
    )
    assert first_cmd[first_cmd.index("--runtime-family-digest") + 1] == (
        runtime_state.runtime_wasm_pair.reloc_identity.family_digest
    )
    assert first_cmd[first_cmd.index("--runtime-receipt-role") + 1] == "source-build"
    assert first_cmd[first_cmd.index("--runtime-receipt-sha256") + 1] == (
        runtime_state.runtime_wasm_pair.receipt_identity.sha256
    )
    assert first_cmd[first_cmd.index("--input") + 1] == str(output_wasm)
    assert linked_output_arg != linked_wasm
    assert linked_output_arg.name == linked_wasm.name
    assert not linked_output_arg.exists()
    assert "--link-receipt-request" not in first_cmd
    optimize_index = first_cmd.index("--optimize")
    assert first_cmd[optimize_index : optimize_index + 4] == [
        "--optimize",
        "--optimize-level",
        "Oz",
        "--preserve-debug-sections",
    ]

    # Private workspaces issue a fresh projection for each identical build.
    moved = tmp_path / "next-projection" / "stdlib.a"
    moved.parent.mkdir()
    stdlib_archive.rename(moved)
    common_kwargs["stdlib_archive"] = moved
    second_phase_starts: dict[str, float] = {}
    second, second_err = cli_non_native_output._prepare_non_native_build_result(
        validate_inputs=lambda: None, **common_kwargs, phase_starts=second_phase_starts
    )
    assert second_err is None
    assert second is not None
    assert len(link_calls) == 1
    # A skipped relink runs no link, so it claims no link phase.
    assert "wasm_link" not in second_phase_starts

    if os.name != "nt":
        alias = tmp_path / "alias.a"
        alias.symlink_to(moved)
        rejected, error = cli_non_native_output._prepare_non_native_build_result(
            validate_inputs=lambda: None, **{**common_kwargs, "stdlib_archive": alias}
        )
        assert rejected is None and error is not None and len(link_calls) == 1
        assert "not one stable regular file" in capsys.readouterr().out

    # Changed receipt coordinates do not relink equal, freshly admitted members.
    prior_admissions = len(admission_calls)
    previous = runtime_state.runtime_wasm_pair.manifest
    current = previous.with_name("republished-" + previous.name)
    current.write_bytes(previous.read_bytes() + b"\n")
    runtime_state.runtime_wasm_pair = replace(
        runtime_state.runtime_wasm_pair,
        manifest=current,
        receipt_identity=stable_regular_file_identity(
            current, label="new fixture runtime receipt"
        ),
    )
    republished, republished_err = (
        cli_non_native_output._prepare_non_native_build_result(
            validate_inputs=lambda: None, **common_kwargs
        )
    )
    assert republished_err is None and republished is not None
    assert len(link_calls) == 1
    assert len(admission_calls) == prior_admissions + 1
    admission_ok = False
    rejected, rejected_err = cli_non_native_output._prepare_non_native_build_result(
        validate_inputs=lambda: None, **common_kwargs
    )
    assert rejected is None and rejected_err is not None
    assert len(admission_calls) == prior_admissions + 2
    assert len(link_calls) == 1
    admission_ok = True

    fingerprint_path = cli_link_fingerprints._link_fingerprint_path(
        output_wasm.with_name("manifest.json")
    )
    receipt = cli_link_fingerprints._read_link_fingerprint(fingerprint_path)
    assert receipt is not None
    assert set(receipt["outputs"]) == {"linked", "manifest", "optimizer"}
    assert receipt["outputs"]["linked"]["path"] == str(linked_wasm.resolve())
    for record in receipt["outputs"].values():
        assert (
            record["identity"]["sha256"]
            == hashlib.sha256(Path(record["path"]).read_bytes()).hexdigest()
        )

    # An input timestamp is a metadata hint, not a reason to discard identical bytes.
    source_stat = output_wasm.stat()
    os.utime(
        output_wasm,
        ns=(source_stat.st_atime_ns, source_stat.st_mtime_ns + 1_000_000_000),
    )
    touched, touched_err = cli_non_native_output._prepare_non_native_build_result(
        validate_inputs=lambda: None, **common_kwargs
    )
    assert touched_err is None and touched is not None
    assert len(link_calls) == 1

    # A same-size, same-mtime replacement of a published output fails the
    # receipt; the content-addressed link result republishes the exact bytes
    # without running the linker again.
    linked_stat = linked_wasm.stat()
    assert linked_wasm.read_bytes() == linked_bytes
    linked_wasm.write_bytes(linked_bytes[:-1] + b"B")
    os.utime(
        linked_wasm,
        ns=(linked_stat.st_atime_ns, linked_stat.st_mtime_ns),
    )
    tampered, tampered_err = cli_non_native_output._prepare_non_native_build_result(
        validate_inputs=lambda: None, **common_kwargs
    )
    assert tampered_err is None and tampered is not None
    assert len(link_calls) == 1
    assert linked_wasm.read_bytes() == linked_bytes

    # Byte-generation identity belongs to metadata, so unchanged binary inputs
    # cannot reuse a link built by different captured compiler tooling.
    wasm_link.write_text("# updated linker\n", encoding="utf-8")
    third, third_err = cli_non_native_output._prepare_non_native_build_result(
        validate_inputs=lambda: None, **common_kwargs
    )
    assert third_err is None and third is not None
    assert len(link_calls) == 2
    # Invocation-private transport never changes semantic input identity.
    assert fingerprints[0]["hash"] == fingerprints[-2]["hash"]
    assert fingerprints[-2]["meta_digest"] != fingerprints[-1]["meta_digest"]
    assert fingerprints[-2]["hash"] != fingerprints[-1]["hash"]

    # The linked deployment reuses its output without the shared file.
    runtime_wasm.unlink()
    linked_only, linked_only_err = (
        cli_non_native_output._prepare_non_native_build_result(
            validate_inputs=lambda: None, **common_kwargs
        )
    )
    assert linked_only_err is None and linked_only is not None
    assert len(link_calls) == 2

    # A fresh output directory with the same inputs reuses the same result.
    relocated_output = tmp_path / "relocated" / "output.wasm"
    relocated_output.parent.mkdir()
    relocated_output.write_bytes(output_wasm.read_bytes())
    relocated, relocated_err = cli_non_native_output._prepare_non_native_build_result(
        validate_inputs=lambda: None,
        **{
            **common_kwargs,
            "output_artifact": relocated_output,
            "linked_output_path": relocated_output.with_name(linked_wasm.name),
        },
    )
    assert relocated_err is None and relocated is not None
    assert len(link_calls) == 2
    assert relocated_output.with_name(linked_wasm.name).read_bytes() == linked_bytes

    # A change to the accepted reloc bytes forces a new link. A change after
    # admission fails before the previous output is replaced.
    saved = runtime_reloc_wasm.stat()
    reloc_bytes = runtime_reloc_wasm.read_bytes()
    runtime_reloc_wasm.write_bytes(reloc_bytes[:-1] + bytes([reloc_bytes[-1] ^ 1]))
    os.utime(runtime_reloc_wasm, ns=(saved.st_atime_ns, saved.st_mtime_ns))
    changed, changed_err = cli_non_native_output._prepare_non_native_build_result(
        validate_inputs=lambda: None, **common_kwargs
    )
    assert changed is None and changed_err is not None
    assert len(link_calls) == 2
    runtime_state.runtime_wasm_pair = replace(
        runtime_state.runtime_wasm_pair,
        reloc_member_identity=stable_regular_file_identity(
            runtime_reloc_wasm, label="new fixture reloc runtime"
        ),
    )
    relinked, relinked_err = cli_non_native_output._prepare_non_native_build_result(
        validate_inputs=lambda: None, **common_kwargs
    )
    assert relinked_err is None and relinked is not None
    assert len(link_calls) == 3

    saved = moved.stat()
    moved.write_bytes(static_archive_bytes(b"other"))
    os.utime(moved, ns=(saved.st_atime_ns, saved.st_mtime_ns))
    changed, error = cli_non_native_output._prepare_non_native_build_result(
        validate_inputs=lambda: None, **common_kwargs
    )
    assert changed is not None and error is None and len(link_calls) == 4
    assert fingerprints[-1]["hash"] != fingerprints[-2]["hash"]

    moved.write_bytes(b"!<arch>\ncorrupt")
    broken, error = cli_non_native_output._prepare_non_native_build_result(
        validate_inputs=lambda: None, **common_kwargs
    )
    assert broken is None and error is not None and len(link_calls) == 4


@pytest.mark.parametrize(
    "fail_after_rival,change_source", [(False, False), (True, False), (False, True)]
)
def test_wasm_deployment_interleaving_keeps_producer_bytes_and_policy_together(
    isolated_molt_cache: Path,
    runtime_fixture_root: RuntimeFixtureRoot,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    fail_after_rival: bool,
    change_source: bool,
) -> None:
    output = tmp_path / "out" / "output.wasm"
    output.parent.mkdir()
    output.write_bytes(b"\0asm\x01\0\0\0")
    runtime = tmp_path / "runtime"
    runtime.mkdir()
    shared = runtime / "molt_runtime.wasm"
    reloc = runtime / "molt_runtime_reloc.wasm"
    shared.write_bytes(output.read_bytes())
    reloc.write_bytes(output.read_bytes())
    _write_split_runtime_vfs_support(tmp_path)
    policy_a = CapabilityManifest().resolve()
    policy_b = CapabilityManifest(allow=["fs.bundle.read"]).resolve(tier="safe")
    payload_a = output.read_bytes() + b"\x00\x03\x01xA"
    payload_b = output.read_bytes() + b"\x00\x03\x01xB"
    _install_fake_wasm_link_runner(
        monkeypatch,
        molt_root=tmp_path,
        fixture_root=runtime_fixture_root,
        linked_bytes=payload_a,
        app_bytes=payload_a,
        app_input_paths=(output,),
    )
    common = dict(
        is_wasm=True,
        linked=True,
        require_linked=False,
        linked_output_path=output.with_name("output_linked.wasm"),
        output_artifact=output,
        json_output=True,
        runtime_state=_prepared_runtime_pair_state(shared, reloc),
        ensure_runtime_wasm_both=lambda _required=None: True,
        runtime_cargo_profile="dev-fast",
        molt_root=tmp_path,
        split_runtime=True,
        wasm_facts_scanner=tmp_path / "molt-wasm-facts",
        app_export_contract_path=empty_app_export_contract(tmp_path, "app"),
        source_digests=bytes(20),
    )
    real_exports = cli_non_native_output._app_export_manifest
    generation_type = cli_non_native_output.WasmDeploymentGeneration
    real_write = generation_type.stage_payload
    rival_published = False
    rival_bytes: dict[Path, bytes] = {}
    receipt_path = cli_link_fingerprints._link_fingerprint_path(
        output.with_name("manifest.json")
    )

    def derive_exports(
        contract: dict[str, object], candidate: Path, **kwargs: bool
    ) -> dict[str, object]:
        nonlocal rival_published
        assert candidate != output.with_name("app.wasm")
        if not rival_published:
            rival_published = True
            with monkeypatch.context() as rival:
                # The fake linker gives the rival different bytes for the same
                # inputs, so the rival owns its own link result cache; a real
                # link of equal inputs would share one result.
                rival.setenv("MOLT_CACHE", str(tmp_path / "rival-molt-cache"))
                _install_fake_wasm_link_runner(
                    rival,
                    molt_root=tmp_path,
                    fixture_root=runtime_fixture_root,
                    linked_bytes=payload_b,
                    app_bytes=payload_b,
                    app_input_paths=(output,),
                )
                prepared, error = (
                    cli_non_native_output._prepare_non_native_build_result(
                        validate_inputs=lambda: None,
                        **common,
                        resolved_capability_policy=policy_b,
                    )
                )
                assert error is None and prepared is not None
            receipt = cli_link_fingerprints._read_link_fingerprint(receipt_path)
            assert receipt is not None
            rival_bytes.update(
                {
                    Path(item["path"]): Path(item["path"]).read_bytes()
                    for item in receipt["outputs"].values()
                }
            )
            rival_bytes[receipt_path] = receipt_path.read_bytes()
            assert output.with_name("app.wasm").read_bytes() == payload_b
            manifest = json.loads(
                output.with_name("manifest.json").read_text(encoding="utf-8")
            )
            assert (
                manifest["launch"]["environment"]["MOLT_CAPABILITY_POLICY_DIGEST"]
                == policy_b.digest()
            )
            assert (
                manifest["modules"]["app"]["sha256"]
                == hashlib.sha256(payload_b).hexdigest()
            )
            if change_source:
                asset = (
                    tmp_path
                    / "wasm"
                    / cli_non_native_output.TARGET_FEATURE_MANIFEST_ASSET_NAME
                )
                asset.write_bytes(asset.read_bytes() + b"\n")
        return real_exports(contract, candidate, **kwargs)

    def write_asset(
        generation: cli_non_native_output.WasmDeploymentGeneration,
        role: str,
        payload: bytes,
    ) -> None:
        if role.startswith("asset:") and fail_after_rival and rival_bytes:
            raise OSError("injected producer A loader staging failure")
        real_write(generation, role, payload)

    monkeypatch.setattr(cli_non_native_output, "_app_export_manifest", derive_exports)
    monkeypatch.setattr(generation_type, "stage_payload", write_asset)
    prepared, error = cli_non_native_output._prepare_non_native_build_result(
        validate_inputs=lambda: None, **common, resolved_capability_policy=policy_a
    )
    assert rival_published
    if fail_after_rival or change_source:
        assert prepared is None and error is not None
        assert {path: path.read_bytes() for path in rival_bytes} == rival_bytes
        expected_payload, expected_policy = payload_b, policy_b
    else:
        assert prepared is not None and error is None
        expected_payload, expected_policy = payload_a, policy_a
    receipt = cli_link_fingerprints._read_link_fingerprint(receipt_path)
    assert receipt is not None
    manifest = json.loads(output.with_name("manifest.json").read_text(encoding="utf-8"))
    assert output.with_name("app.wasm").read_bytes() == expected_payload
    assert (
        manifest["launch"]["environment"]["MOLT_CAPABILITY_POLICY_DIGEST"]
        == expected_policy.digest()
    )
    assert (
        manifest["modules"]["app"]["sha256"]
        == hashlib.sha256(expected_payload).hexdigest()
    )
    for record in receipt["outputs"].values():
        assert (
            cli_link_fingerprints.artifact_content_identity(Path(record["path"]))
            == record["identity"]
        )
    assert not list(output.parent.glob("*.tmp"))


def test_prepare_non_native_build_result_keeps_shared_runtime_canonical_for_linked_wasm(
    isolated_molt_cache: Path,
    runtime_fixture_root: RuntimeFixtureRoot,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    isolate_import = compiled_execution_symbol("molt_isolate_import")
    output_wasm = tmp_path / "out" / "output.wasm"
    output_wasm.parent.mkdir(parents=True, exist_ok=True)
    output_wasm.write_bytes(b"\0asm\x01\0\0\0")
    linked_wasm = tmp_path / "out" / "output_linked.wasm"
    runtime_wasm = tmp_path / "runtime" / "molt_runtime.wasm"
    runtime_wasm.parent.mkdir(parents=True, exist_ok=True)
    runtime_wasm.write_bytes(b"\0asm\x01\0\0\0runtime")
    runtime_reloc_wasm = tmp_path / "runtime" / "molt_runtime_reloc.wasm"
    runtime_reloc_wasm.write_bytes(b"\0asm\x01\0\0\0reloc")
    vfs_support = tmp_path / "wasm" / "molt_vfs_browser.js"
    vfs_support.parent.mkdir(parents=True, exist_ok=True)
    vfs_support.write_text("globalThis.MoltVfs = class {};\n", encoding="utf-8")
    pair_required: list[frozenset[str]] = []

    _install_fake_wasm_link_runner(
        monkeypatch,
        molt_root=tmp_path,
        fixture_root=runtime_fixture_root,
        app_input_paths=(output_wasm,),
    )

    def collect_import_names(path: Path, module_name: str) -> set[str]:
        del path
        if module_name == "molt_runtime":
            return {"alloc", "molt_fast_list_append"}
        if module_name == "env":
            return {isolate_import}
        return set()

    monkeypatch.setattr(
        cli_non_native_output,
        "_collect_wasm_module_import_names",
        collect_import_names,
    )

    def linked_export_signatures(
        _path: Path,
        *,
        export_name_prefix: str | None = None,
        export_names: object = None,
    ) -> dict[str, dict[str, object]]:
        signatures = {
            "molt_runtime_execution_enter": {"params": [], "result": "i64"},
            "molt_runtime_execution_leave": {"params": ["i64"], "result": None},
            "molt_runtime_shutdown": {"params": [], "result": "i64"},
            isolate_import: {"params": ["i64", "i64"], "result": "i64"},
            "molt_not_an_abi_export": {"params": [], "result": None},
        }
        if export_name_prefix is not None:
            return {
                name: signature
                for name, signature in signatures.items()
                if name.startswith(export_name_prefix)
            }
        selected = set(export_names or ())
        return {name: signatures[name] for name in selected if name in signatures}

    monkeypatch.setattr(
        cli_non_native_output,
        "_wasm_export_function_signatures",
        linked_export_signatures,
    )

    prepared, err = cli_non_native_output._prepare_non_native_build_result(
        validate_inputs=lambda: None,
        is_wasm=True,
        is_wasm_freestanding=False,
        linked=True,
        require_linked=False,
        linked_output_path=linked_wasm,
        output_artifact=output_wasm,
        json_output=True,
        resolved_capability_policy=CapabilityManifest().resolve(),
        runtime_state=_prepared_runtime_pair_state(runtime_wasm, runtime_reloc_wasm),
        ensure_runtime_wasm_both=lambda required=None: (
            pair_required.append(frozenset(required or set())) or True
        ),
        runtime_cargo_profile="dev-fast",
        molt_root=tmp_path,
        split_runtime=False,
        precompile=False,
        wasm_facts_scanner=tmp_path / "molt-wasm-facts",
        app_export_contract_path=empty_app_export_contract(tmp_path, "app"),
        source_digests=bytes(20),
    )

    assert err is None
    assert prepared is not None
    # The production code now forwards the required runtime exports
    # (discovered by _collect_wasm_module_import_names) to the atomic pair
    # authority so both members are built from the same closed export set.
    assert pair_required == [frozenset({"alloc", "molt_fast_list_append"})]
    linked_manifest = json.loads(
        (output_wasm.parent / "manifest.json").read_text(encoding="utf-8")
    )
    assert linked_manifest["mode"] == "linked"
    assert linked_manifest["abi"]["runtime_imports"]["names"] == [
        "runtime_execution_enter",
        "runtime_execution_leave",
        "runtime_shutdown",
    ]
    assert linked_manifest["abi"]["runtime_imports"]["export_names"] == {
        "runtime_execution_enter": "molt_runtime_execution_enter",
        "runtime_execution_leave": "molt_runtime_execution_leave",
        "runtime_shutdown": "molt_runtime_shutdown",
        "attached_context": "molt_attached_context",
        "compiled_execution_enter": "molt_compiled_execution_enter",
        "compiled_execution_leave": "molt_compiled_execution_leave",
    }
    assert linked_manifest["abi"]["linked_self_imports"] == [isolate_import]
    assert linked_manifest["modules"]["linked"] == {
        "path": linked_wasm.name,
        "size": linked_wasm.stat().st_size,
        "sha256": hashlib.sha256(linked_wasm.read_bytes()).hexdigest(),
    }
    assert prepared.artifacts["manifest"] == str(output_wasm.parent / "manifest.json")


@pytest.mark.parametrize("explicit_linked", [False, True])
def test_prepare_non_native_build_result_split_runtime_reuses_shared_runtime_surface(
    isolated_molt_cache: Path,
    runtime_fixture_root: RuntimeFixtureRoot,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    explicit_linked: bool,
) -> None:
    from molt.cli.wasm_link_cache import _default_wasm_link_cache

    output_wasm = tmp_path / "out" / "output.wasm"
    output_wasm.parent.mkdir(parents=True, exist_ok=True)
    output_wasm.write_bytes(b"\0asm\x01\0\0\0")
    linked_wasm = tmp_path / "out" / "output_linked.wasm"
    runtime_wasm = tmp_path / "runtime" / "molt_runtime.wasm"
    runtime_wasm.parent.mkdir(parents=True, exist_ok=True)
    runtime_wasm.write_bytes(b"\0asm\x01\0\0\0\x00\x08\x07runtime")
    runtime_reloc_wasm = tmp_path / "runtime" / "molt_runtime_reloc.wasm"
    runtime_reloc_wasm.write_bytes(b"\0asm\x01\0\0\0reloc")
    _write_split_runtime_vfs_support(tmp_path)
    native_callable_symbol = "molt_nativepkg_ndimage_distance_transform_edt"
    package_dir = tmp_path / "site" / "nativepkg"
    package_dir.mkdir(parents=True)
    package_init = package_dir / "__init__.py"
    package_init.write_text("VALUE = 1\n", encoding="utf-8")
    package_init_sha = hashlib.sha256(package_init.read_bytes()).hexdigest()
    artifact_path = package_dir / "_ndimage.molt.wasm"
    artifact_bytes = b"\0asm\x01\0\0\0native"
    artifact_path.write_bytes(artifact_bytes)
    dependency_path = package_dir / "__molt_link__" / "source" / "libdependency.a"
    dependency_path.parent.mkdir(parents=True)
    dependency_bytes = b"dependency-archive"
    dependency_path.write_bytes(dependency_bytes)
    dependency_relative = dependency_path.relative_to(package_dir).as_posix()
    dependency_sha = hashlib.sha256(dependency_bytes).hexdigest()
    manifest_path = package_dir / "extension_manifest.json"
    manifest_bytes = b'{"runtime_linkage":"static_link"}\n'
    manifest_path.write_bytes(manifest_bytes)
    native_artifact_plan = _ExternalPackageNativeArtifactPlan(
        artifacts=(
            _ExternalPackageNativeArtifact(
                package="nativepkg",
                module="nativepkg._ndimage",
                package_dir=package_dir,
                path=artifact_path,
                manifest_path=manifest_path,
                extension_sha256=hashlib.sha256(artifact_bytes).hexdigest(),
                manifest_sha256=hashlib.sha256(manifest_bytes).hexdigest(),
                capabilities=(),
                abi_tag="molt_abi1",
                target_triple="wasm32-wasip1",
                platform_tag="wasm32_wasip1",
                runtime_linkage="static_link",
                artifact_kind="wasm_relocatable_object",
                link_requirements=SourceExtensionLinkRequirements(
                    "wasm32-wasip1",
                    items=(
                        SourceExtensionLinkInput(
                            dependency_relative,
                            dependency_sha,
                        ),
                    ),
                    retained_symbols=("PyInit__ndimage",),
                ),
                support_file_sha256=(("nativepkg/__init__.py", package_init_sha),),
                callable_exports=(
                    _ExternalNativeCallableExport(
                        module="nativepkg.ndimage",
                        name="distance_transform_edt",
                        binding="direct_symbol",
                        abi="molt.forward_f32_v1",
                        symbol=native_callable_symbol,
                        deterministic=True,
                    ),
                ),
            ),
        )
    )
    pair_required: list[frozenset[str]] = []
    link_calls: list[list[str]] = []
    link_fingerprint_inputs: list[Path] = []

    native_plans = _install_fake_wasm_link_runner(
        monkeypatch,
        molt_root=tmp_path,
        fixture_root=runtime_fixture_root,
        link_calls=link_calls,
        app_input_paths=(output_wasm,),
    )
    real_link_fingerprint = cli_link_fingerprints._link_fingerprint

    def capture_link_fingerprint(**kwargs: Any) -> dict[str, Any]:
        link_fingerprint_inputs.extend(cast(list[Path], kwargs["inputs"]))
        return real_link_fingerprint(**kwargs)

    monkeypatch.setattr(
        cli_link_fingerprints,
        "_link_fingerprint",
        capture_link_fingerprint,
    )

    def collect_import_names(path: Path, module_name: str) -> set[str]:
        if module_name == "molt_runtime":
            return {"alloc", "molt_fast_list_append"}
        if module_name == "env" and path.name == "molt_runtime.wasm":
            return {"molt_gpu_webgpu_dispatch_host", "molt_log_host"}
        if module_name == "env":
            return {"molt_log_host"}
        return set()

    monkeypatch.setattr(
        cli_non_native_output,
        "_collect_wasm_module_import_names",
        collect_import_names,
    )
    monkeypatch.setattr(
        cli_non_native_output, "_wasm_import_minima", lambda _path: (1, 1)
    )
    monkeypatch.setattr(
        cli_non_native_output,
        "_runtime_import_result_kinds_from_manifest",
        lambda _names, *, runtime_export_signatures=None: {},
    )
    monkeypatch.setattr(
        cli_non_native_output,
        "_runtime_import_signatures_from_manifest",
        lambda _names, *, runtime_export_signatures=None: {},
    )
    monkeypatch.setattr(
        cli_non_native_output,
        "_wasm_export_function_signatures",
        lambda *args, **kwargs: {},
    )
    resolved_policy = CapabilityManifest(allow=["fs.bundle.read"]).resolve(tier="safe")

    common_kwargs = dict(
        is_wasm=True,
        is_wasm_freestanding=False,
        linked=explicit_linked,
        require_linked=False,
        linked_output_path=linked_wasm if explicit_linked else None,
        output_artifact=output_wasm,
        json_output=True,
        resolved_capability_policy=resolved_policy,
        runtime_state=_prepared_runtime_pair_state(runtime_wasm, runtime_reloc_wasm),
        ensure_runtime_wasm_both=lambda required=None: (
            pair_required.append(frozenset(required or set())) or True
        ),
        runtime_cargo_profile="dev-fast",
        molt_root=tmp_path,
        split_runtime=True,
        precompile=False,
        wasm_facts_scanner=tmp_path / "molt-wasm-facts",
        app_export_contract_path=empty_app_export_contract(tmp_path, "app"),
        native_artifact_plan=native_artifact_plan,
        source_digests=bytes(20),
    )
    prepared, err = cli_non_native_output._prepare_non_native_build_result(
        validate_inputs=lambda: None, **common_kwargs
    )

    assert err is None
    assert prepared is not None
    assert pair_required == [frozenset({"alloc", "molt_fast_list_append"})]
    assert len(link_calls) == 1
    link_cmd = link_calls[0]
    assert ("--output" in link_cmd) is explicit_linked
    assert ("linked_wasm" in prepared.artifacts) is explicit_linked
    assert linked_wasm.exists() is explicit_linked
    assert prepared.consumer_output == output_wasm.parent / "app.wasm"
    assert link_cmd[link_cmd.index("--runtime-shared") + 1] == str(runtime_wasm)
    assert runtime_wasm in link_fingerprint_inputs
    plan_path = Path(link_cmd[link_cmd.index("--native-link-plan") + 1])
    native_plan = native_plans[plan_path]
    assert not plan_path.exists()
    staged_native_input = Path(native_plan.inputs[0].path)
    assert staged_native_input.exists()
    assert staged_native_input != artifact_path
    assert staged_native_input.read_bytes() == artifact_bytes
    assert "external_static_packages" in staged_native_input.parts
    assert native_plan.retained_symbols == (
        "PyInit__ndimage",
        "molt_nativepkg_ndimage_distance_transform_edt",
    )
    staged_dependency = Path(native_plan.inputs[1].path)
    assert staged_dependency != dependency_path
    assert staged_dependency.read_bytes() == dependency_bytes
    assert staged_dependency in link_fingerprint_inputs
    assert prepared.artifacts is not None
    assert prepared.artifacts["external_native_artifact_0"] == str(staged_native_input)
    assert "bundle_tar" in prepared.artifacts
    bundle_tar = Path(prepared.artifacts["bundle_tar"])
    assert bundle_tar.exists()
    with tarfile.open(bundle_tar) as tar:
        bundle_names = set(tar.getnames())
        assert "nativepkg/__init__.py" in bundle_names
        assert "nativepkg/extension_manifest.json" in bundle_names
        assert "nativepkg/_ndimage.molt.wasm" not in bundle_names
        bundle_manifest = json.loads(tar.extractfile("__manifest__.json").read())
    assert bundle_manifest["files"]
    manifest = json.loads(
        (output_wasm.parent / "manifest.json").read_text(encoding="utf-8")
    )
    assert manifest["modules"]["app"] == {
        "path": "app.wasm",
        "size": (output_wasm.parent / "app.wasm").stat().st_size,
        "sha256": hashlib.sha256(
            (output_wasm.parent / "app.wasm").read_bytes()
        ).hexdigest(),
    }
    assert manifest["modules"]["runtime"] == {
        "path": "molt_runtime.wasm",
        "size": (output_wasm.parent / "molt_runtime.wasm").stat().st_size,
        "sha256": hashlib.sha256(
            (output_wasm.parent / "molt_runtime.wasm").read_bytes()
        ).hexdigest(),
    }
    assert (output_wasm.parent / "browser_gpu_dispatch.js").exists()
    assert (output_wasm.parent / "browser_gpu_worker.js").exists()
    assert (output_wasm.parent / "browser_target_features.js").exists()
    assert manifest["assets"]["browser_gpu_dispatch"]["path"] == (
        "browser_gpu_dispatch.js"
    )
    assert manifest["assets"]["browser_gpu_worker"]["path"] == "browser_gpu_worker.js"
    assert manifest["assets"]["browser_target_features"]["path"] == (
        "browser_target_features.js"
    )
    assert manifest["assets"]["target_feature_constants"]["path"] == (
        "target_feature_constants.generated.js"
    )
    assert (
        output_wasm.parent / manifest["assets"]["target_feature_constants"]["path"]
    ).exists()
    target_feature_asset = manifest["assets"]["target_feature_manifest"]
    assert target_feature_asset["path"] == "target_feature_manifest.json"
    assert len(target_feature_asset["sha256"]) == 64
    assert (output_wasm.parent / target_feature_asset["path"]).exists()
    target_features = manifest["target_features"]
    assert target_features["authority"] == "target_feature_manifest"
    assert target_features["profile"] == "wasm-browser-webgpu"
    assert target_features["manifest_asset"] == target_feature_asset
    assert target_features["required_host_imports"]["webgpu"] == [
        "molt_gpu_webgpu_dispatch_host"
    ]
    assert target_features["browser_probes"]["webgpu"]["required"] is True
    assert "webgpu.api" in target_features["gated_features"]
    assert "webnn.graph" in target_features["excluded_features"]
    assert manifest["assets"]["bundle"]["path"] == "bundle.tar"
    assert manifest["assets"]["bundle"]["file_count"] == len(bundle_manifest["files"])
    assert manifest["launch"]["environment"] == resolved_policy.to_env_vars()
    assert "capability_policy" not in manifest
    assert "capability_policy_digest" not in manifest
    assert (
        manifest["launch"]["environment"]["MOLT_CAPABILITY_POLICY_DIGEST"]
        == resolved_policy.digest()
    )
    assert (output_wasm.parent / "worker.js").is_file()
    assert (
        f'"compatibility_date": "{cli_non_native_output.WASM_WORKER_COMPATIBILITY_DATE}"'
        in (output_wasm.parent / "wrangler.jsonc").read_text(encoding="utf-8")
    )
    native_callables = manifest["abi"]["browser_embed"]["native_callables"]
    assert native_callables["module"] == "molt_native"
    assert native_callables["symbols"] == {}

    receipt_path = cli_link_fingerprints._link_fingerprint_path(
        output_wasm.with_name("manifest.json")
    )
    receipt = cli_link_fingerprints._read_link_fingerprint(receipt_path)
    assert receipt is not None
    selection_anchor = (
        linked_wasm if explicit_linked else output_wasm.parent / "app.wasm"
    )
    outputs = {
        "app": output_wasm.parent / "app.wasm",
        "runtime": output_wasm.parent / "molt_runtime.wasm",
        "selection": selection_anchor.with_name(
            selection_anchor.name + ".molt-link-selection.json"
        ),
    }
    if explicit_linked:
        outputs["linked"] = linked_wasm
    assert outputs["runtime"].read_bytes() == runtime_wasm.read_bytes()
    [cached_link] = (_default_wasm_link_cache() / "final_link").rglob("metadata.json")
    cached_roles = json.loads(cached_link.read_text(encoding="utf-8"))["roles"]
    expected_cached_roles = set(outputs) - {"runtime"}
    if explicit_linked:
        expected_cached_roles.add("optimizer")
    assert set(cached_roles) == expected_cached_roles
    assert {member.name for member in (cached_link.parent / "roles").iterdir()} == set(
        cached_roles
    )
    assert ("linked" in receipt["outputs"]) is explicit_linked
    assert "app_optimizer" not in receipt["outputs"]
    assert set(outputs) < set(receipt["outputs"])
    selection = json.loads(outputs["selection"].read_text(encoding="utf-8"))
    assert selection["schema"] == "molt.link-member-selection.v1"
    assert set(selection["roles"]) == (
        {"linked", "app"} if explicit_linked else {"app"}
    )
    for role in selection["roles"].values():
        assert (
            role["selection_policy"]
            == cli_non_native_output.link_selection_policy()["selection_policy"]
        )
        assert [item["sha256"] for item in role["inputs"]] == [
            item.sha256 for item in native_plan.inputs
        ]
    assert {
        "manifest",
        "worker_js",
        "wrangler_config",
        "bundle_tar",
        "target_features",
    } <= set(receipt["outputs"])
    outputs.update(
        {
            role: Path(record["path"])
            for role, record in receipt["outputs"].items()
            if role
            in {
                "manifest",
                "worker_js",
                "wrangler_config",
                "bundle_tar",
                "target_features",
            }
        }
    )

    # Admission checks the complete receipt under custody; no unlocked public
    # semantic rechecks or deployment rewrites follow a cache hit.
    before_reuse = {
        Path(record["path"]): Path(record["path"]).stat().st_mtime_ns
        for record in receipt["outputs"].values()
    }

    def repeat_build() -> None:
        result, failure = cli_non_native_output._prepare_non_native_build_result(
            validate_inputs=lambda: None, **common_kwargs
        )
        assert failure is None and result is not None

    repeat_build()
    assert len(link_calls) == 1
    assert {path: path.stat().st_mtime_ns for path in before_reuse} == before_reuse

    def cache_matches() -> bool:
        return cli_link_fingerprints._link_outputs_match(
            outputs={
                role: Path(record["path"])
                for role, record in receipt["outputs"].items()
            },
            fingerprint=receipt["fingerprint"],
            receipt_path=receipt_path,
        )

    # Sweep every role's admission without rebuilding the entire deployment for
    # every corrupt byte. Then prove the actual CLI repair path once below.
    for path in outputs.values():
        original = path.read_bytes()
        stat = path.stat()
        path.unlink()
        assert not cache_matches()
        path.write_bytes(original[:-1] + bytes([original[-1] ^ 1]))
        os.utime(path, ns=(stat.st_atime_ns, stat.st_mtime_ns))
        assert not cache_matches()
        path.write_bytes(original)
        os.utime(path, ns=(stat.st_atime_ns, stat.st_mtime_ns))
    assert cache_matches()
    manifest_bytes = outputs["manifest"].read_bytes()
    outputs["manifest"].unlink()
    outputs["runtime"].unlink()
    repeat_build()
    # Publication recovery restores the admitted final-link result and rebuilds
    # its deployment metadata without paying for another linker invocation.
    assert len(link_calls) == 1
    assert outputs["runtime"].read_bytes() == runtime_wasm.read_bytes()
    assert outputs["manifest"].read_bytes() == manifest_bytes
    assert cache_matches()


def test_external_package_bundle_is_independent_of_absolute_source_roots(
    tmp_path: Path,
) -> None:
    bundles = []
    for name in ("first-checkout", "second-checkout"):
        root = tmp_path / name
        package = root / "pkg"
        package.mkdir(parents=True)
        (package / "__init__.py").write_bytes(b"VALUE = 1\n")
        output = tmp_path / f"{name}.tar"
        manifest = cli_non_native_output._write_external_static_packages_bundle(
            (root,), output
        )
        assert manifest is not None and set(manifest) == {"files", "total_bytes"}
        bundles.append(output.read_bytes())
    assert bundles[0] == bundles[1]
    from tools.wasm_bundle import create_bundle

    standalone = tmp_path / "standalone.tar"
    assert create_bundle(root, standalone) == manifest
    assert standalone.read_bytes() == bundles[0]


def test_prepare_non_native_build_result_split_runtime_relinks_stale_native_app(
    isolated_molt_cache: Path,
    runtime_fixture_root: RuntimeFixtureRoot,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    output_wasm = tmp_path / "out" / "output.wasm"
    output_wasm.parent.mkdir(parents=True, exist_ok=True)
    output_wasm.write_bytes(b"\0asm\x01\0\0\0")
    linked_wasm = tmp_path / "out" / "output_linked.wasm"
    linked_wasm.write_bytes(b"\0asm\x01\0\0\0")
    app_wasm = output_wasm.parent / "app.wasm"
    app_wasm.write_bytes(b"\0asm\x01\0\0\0")
    cached_runtime_wasm = output_wasm.parent / "molt_runtime.wasm"
    cached_runtime_wasm.write_bytes(b"\0asm\x01\0\0\0")
    runtime_wasm = tmp_path / "runtime" / "molt_runtime.wasm"
    runtime_wasm.parent.mkdir(parents=True, exist_ok=True)
    runtime_wasm.write_bytes(b"\0asm\x01\0\0\0runtime")
    runtime_reloc_wasm = tmp_path / "runtime" / "molt_runtime_reloc.wasm"
    runtime_reloc_wasm.write_bytes(b"\0asm\x01\0\0\0reloc")
    _write_split_runtime_vfs_support(tmp_path)
    package_dir = tmp_path / "site" / "nativepkg"
    package_dir.mkdir(parents=True)
    package_init = package_dir / "__init__.py"
    package_init.write_text("VALUE = 1\n", encoding="utf-8")
    artifact_path = package_dir / "_ndimage.molt.wasm"
    artifact_bytes = b"\0asm\x01\0\0\0native"
    artifact_path.write_bytes(artifact_bytes)
    manifest_path = package_dir / "extension_manifest.json"
    manifest_bytes = b'{"runtime_linkage":"static_link"}\n'
    manifest_path.write_bytes(manifest_bytes)
    native_artifact_plan = _ExternalPackageNativeArtifactPlan(
        artifacts=(
            _ExternalPackageNativeArtifact(
                package="nativepkg",
                module="nativepkg._ndimage",
                package_dir=package_dir,
                path=artifact_path,
                manifest_path=manifest_path,
                extension_sha256=hashlib.sha256(artifact_bytes).hexdigest(),
                manifest_sha256=hashlib.sha256(manifest_bytes).hexdigest(),
                capabilities=(),
                abi_tag="molt_abi1",
                target_triple="wasm32-wasip1",
                platform_tag="wasm32_wasip1",
                runtime_linkage="static_link",
                artifact_kind="wasm_relocatable_object",
                link_requirements=SourceExtensionLinkRequirements("wasm32-wasip1"),
                support_file_sha256=(
                    (
                        "nativepkg/__init__.py",
                        hashlib.sha256(package_init.read_bytes()).hexdigest(),
                    ),
                ),
            ),
        )
    )
    link_calls: list[list[str]] = []

    _install_fake_wasm_link_runner(
        monkeypatch,
        molt_root=tmp_path,
        fixture_root=runtime_fixture_root,
        link_calls=link_calls,
        app_input_paths=(output_wasm,),
    )

    def collect_import_names(path: Path, module_name: str) -> set[str]:
        if module_name == "molt_runtime":
            return {"alloc"}
        if module_name == "molt_native" and path.name == "app.wasm" and not link_calls:
            return {"PyInit__nd_image"}
        return set()

    monkeypatch.setattr(
        cli_non_native_output,
        "_collect_wasm_module_import_names",
        collect_import_names,
    )
    monkeypatch.setattr(
        cli_non_native_output, "_wasm_import_minima", lambda _path: (1, 1)
    )
    monkeypatch.setattr(
        cli_non_native_output,
        "_runtime_import_result_kinds_from_manifest",
        lambda _names, *, runtime_export_signatures=None: {},
    )
    monkeypatch.setattr(
        cli_non_native_output,
        "_runtime_import_signatures_from_manifest",
        lambda _names, *, runtime_export_signatures=None: {},
    )
    monkeypatch.setattr(
        cli_non_native_output,
        "_wasm_export_function_signatures",
        lambda *args, **kwargs: {},
    )
    monkeypatch.setattr(
        cli_non_native_output, "_generate_split_worker_js", lambda **kwargs: "// worker"
    )

    prepared, err = cli_non_native_output._prepare_non_native_build_result(
        validate_inputs=lambda: None,
        is_wasm=True,
        is_wasm_freestanding=False,
        linked=True,
        require_linked=False,
        linked_output_path=linked_wasm,
        output_artifact=output_wasm,
        json_output=True,
        resolved_capability_policy=CapabilityManifest().resolve(),
        runtime_state=_prepared_runtime_pair_state(runtime_wasm, runtime_reloc_wasm),
        ensure_runtime_wasm_both=lambda required=None: True,
        runtime_cargo_profile="dev-fast",
        molt_root=tmp_path,
        split_runtime=True,
        precompile=False,
        wasm_facts_scanner=tmp_path / "molt-wasm-facts",
        app_export_contract_path=empty_app_export_contract(tmp_path, "app"),
        native_artifact_plan=native_artifact_plan,
        source_digests=bytes(20),
    )

    assert err is None
    assert prepared is not None
    assert len(link_calls) == 1
    link_cmd = link_calls[0]
    assert "--split-runtime" in link_cmd
    assert "--native-link-plan" in link_cmd


def test_prepare_non_native_build_result_uses_runtime_cpython_abi_provider(
    isolated_molt_cache: Path,
    runtime_fixture_root: RuntimeFixtureRoot,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    output_wasm = tmp_path / "out" / "output.wasm"
    output_wasm.parent.mkdir(parents=True, exist_ok=True)
    output_wasm.write_bytes(b"\0asm\x01\0\0\0")

    linked_wasm = tmp_path / "out" / "output_linked.wasm"
    runtime_wasm = tmp_path / "runtime" / "molt_runtime.wasm"
    runtime_wasm.parent.mkdir(parents=True, exist_ok=True)
    runtime_wasm.write_bytes(b"\0asm\x01\0\0\0runtime")
    runtime_reloc_wasm = tmp_path / "runtime" / "molt_runtime_reloc.wasm"
    runtime_reloc_wasm.write_bytes(b"\0asm\x01\0\0\0reloc")
    package_dir = tmp_path / "site" / "nativepkg"
    package_dir.mkdir(parents=True)
    artifact_path = package_dir / "_multiarray_umath.molt.wasm"
    artifact_bytes = b"\0asm\x01\0\0\0native"
    artifact_path.write_bytes(artifact_bytes)
    manifest_path = package_dir / "extension_manifest.json"
    manifest_bytes = b'{"runtime_linkage":"static_link"}\n'
    manifest_path.write_bytes(manifest_bytes)
    cpython_abi_provider = tmp_path / "target" / "libmolt_cpython_abi.a"
    cpython_abi_provider.parent.mkdir(parents=True)
    cpython_abi_provider.write_bytes(static_archive_bytes(b"provider"))
    from tests.runtime_build_identity_helper import runtime_wasi_c_abi_plan

    c_abi_plan = runtime_wasi_c_abi_plan(runtime_fixture_root)
    libc_provider = c_abi_plan.path("libc")
    compiler_rt_provider = c_abi_plan.path("compiler_rt")
    libcxx_provider = tmp_path / "wasi-sysroot" / "eh" / "libc++.a"
    libcxxabi_provider = tmp_path / "wasi-sysroot" / "eh" / "libc++abi.a"
    libunwind_provider = tmp_path / "wasi-sysroot" / "eh" / "libunwind.a"
    libcxx_provider.parent.mkdir(parents=True)
    libcxx_provider.write_bytes(static_archive_bytes(b"libcxx"))
    libcxxabi_provider.write_bytes(static_archive_bytes(b"libcxxabi"))
    libunwind_provider.write_bytes(static_archive_bytes(b"libunwind"))
    native_artifact_plan = _ExternalPackageNativeArtifactPlan(
        artifacts=(
            _ExternalPackageNativeArtifact(
                package="nativepkg",
                module="nativepkg.core._multiarray_umath",
                package_dir=package_dir,
                path=artifact_path,
                manifest_path=manifest_path,
                extension_sha256=hashlib.sha256(artifact_bytes).hexdigest(),
                manifest_sha256=hashlib.sha256(manifest_bytes).hexdigest(),
                capabilities=(),
                abi_tag="molt_abi1",
                target_triple="wasm32-wasip1",
                platform_tag="wasm32_wasip1",
                runtime_linkage="static_link",
                artifact_kind="wasm_relocatable_object",
                link_requirements=SourceExtensionLinkRequirements("wasm32-wasip1"),
                abi_symbols=(
                    _ExternalNativeAbiSymbol(
                        symbol="printf",
                        status="external_link",
                        primitive_class="wasm_libc_link_import",
                        source="undefined_symbols",
                    ),
                    _ExternalNativeAbiSymbol(
                        symbol="molt_cpython_abi_date_from_date",
                        status="external_link",
                        primitive_class="molt_cpython_abi_link_import",
                        source="undefined_symbols",
                    ),
                    _ExternalNativeAbiSymbol(
                        symbol="__trunctfdf2",
                        status="external_link",
                        primitive_class="wasm_compiler_rt_link_import",
                        source="undefined_symbols",
                    ),
                    _ExternalNativeAbiSymbol(
                        symbol="_ZNSt3__212__next_primeEm",
                        status="external_link",
                        primitive_class="wasm_libcxx_link_import",
                        source="undefined_symbols",
                    ),
                ),
                c_api_symbols=(
                    _ExternalNativeCapiSymbol(
                        symbol="PyErr_Format",
                        status="cpython_abi_link",
                        primitive_class="exceptions",
                        source="undefined_symbols",
                    ),
                ),
            ),
        )
    )
    link_calls: list[list[str]] = []
    pair_required: list[set[str]] = []
    native_plans = _install_fake_wasm_link_runner(
        monkeypatch,
        molt_root=tmp_path,
        fixture_root=runtime_fixture_root,
        link_calls=link_calls,
        app_input_paths=(output_wasm,),
    )
    monkeypatch.setattr(
        cli_non_native_output,
        "_collect_wasm_module_import_names",
        lambda _path, _module_name: set(),
    )

    sdk_selections = []

    def selected_sdk():
        sdk_selections.append(c_abi_plan)
        return c_abi_plan

    def selected_cxx(*, plan):
        assert plan is c_abi_plan
        return (libcxx_provider, libcxxabi_provider, libunwind_provider)

    monkeypatch.setattr(wasm_link_inputs, "resolve_wasi_c_abi_plan", selected_sdk)
    monkeypatch.setattr(
        wasm_link_inputs,
        "wasm_cxx_runtime_archives",
        selected_cxx,
        raising=True,
    )

    prepared, err = cli_non_native_output._prepare_non_native_build_result(
        validate_inputs=lambda: None,
        is_wasm=True,
        is_wasm_freestanding=False,
        linked=True,
        require_linked=False,
        linked_output_path=linked_wasm,
        output_artifact=output_wasm,
        json_output=True,
        resolved_capability_policy=CapabilityManifest().resolve(),
        runtime_state=_prepared_runtime_pair_state(runtime_wasm, runtime_reloc_wasm),
        ensure_runtime_wasm_both=lambda required=None: (
            pair_required.append(set(required or ())) or True
        ),
        runtime_cargo_profile="release-fast",
        molt_root=tmp_path,
        split_runtime=False,
        precompile=False,
        wasm_facts_scanner=tmp_path / "molt-wasm-facts",
        app_export_contract_path=empty_app_export_contract(tmp_path, "app"),
        native_artifact_plan=native_artifact_plan,
        source_digests=bytes(20),
    )

    assert err is None
    assert sdk_selections == [c_abi_plan]
    assert prepared is not None
    assert len(link_calls) == 1
    link_cmd = link_calls[0]
    plan_path = Path(link_cmd[link_cmd.index("--native-link-plan") + 1])
    native_plan = native_plans[plan_path]
    assert not plan_path.exists()
    native_inputs = [Path(item.path) for item in native_plan.inputs]
    assert cpython_abi_provider not in native_inputs
    assert libc_provider in native_inputs
    assert compiler_rt_provider in native_inputs
    assert libcxx_provider in native_inputs
    assert libcxxabi_provider in native_inputs
    assert libunwind_provider in native_inputs
    assert pair_required == [{"PyErr_Format", "molt_cpython_abi_date_from_date"}]
    staged_native_inputs = [
        path for path in native_inputs if "external_static_packages" in path.parts
    ]
    assert len(staged_native_inputs) == 1
    assert staged_native_inputs[0].read_bytes() == artifact_bytes


def test_prepare_non_native_build_result_split_runtime_uses_runtime_cpython_abi(
    isolated_molt_cache: Path,
    runtime_fixture_root: RuntimeFixtureRoot,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    output_wasm = tmp_path / "out" / "output.wasm"
    output_wasm.parent.mkdir(parents=True, exist_ok=True)
    output_wasm.write_bytes(b"\0asm\x01\0\0\0")

    linked_wasm = tmp_path / "out" / "output_linked.wasm"
    runtime_wasm = tmp_path / "runtime" / "molt_runtime.wasm"
    runtime_wasm.parent.mkdir(parents=True, exist_ok=True)
    runtime_wasm.write_bytes(b"\0asm\x01\0\0\0\x00\x08\x07runtime")
    runtime_reloc_wasm = tmp_path / "runtime" / "molt_runtime_reloc.wasm"
    runtime_reloc_wasm.write_bytes(b"\0asm\x01\0\0\0reloc")
    _write_split_runtime_vfs_support(tmp_path)
    package_dir = tmp_path / "site" / "nativepkg"
    package_dir.mkdir(parents=True)
    artifact_path = package_dir / "_multiarray_umath.molt.wasm"
    artifact_bytes = b"\0asm\x01\0\0\0native"
    artifact_path.write_bytes(artifact_bytes)
    manifest_path = package_dir / "extension_manifest.json"
    manifest_bytes = b'{"runtime_linkage":"static_link"}\n'
    manifest_path.write_bytes(manifest_bytes)
    cpython_abi_provider = tmp_path / "target" / "libmolt_cpython_abi.a"
    cpython_abi_provider.parent.mkdir(parents=True)
    cpython_abi_provider.write_bytes(static_archive_bytes(b"provider"))
    from tests.runtime_build_identity_helper import runtime_wasi_c_abi_plan

    c_abi_plan = runtime_wasi_c_abi_plan(runtime_fixture_root)
    libc_provider = c_abi_plan.path("libc")
    compiler_rt_provider = c_abi_plan.path("compiler_rt")
    native_artifact_plan = _ExternalPackageNativeArtifactPlan(
        artifacts=(
            _ExternalPackageNativeArtifact(
                package="nativepkg",
                module="nativepkg.core._multiarray_umath",
                package_dir=package_dir,
                path=artifact_path,
                manifest_path=manifest_path,
                extension_sha256=hashlib.sha256(artifact_bytes).hexdigest(),
                manifest_sha256=hashlib.sha256(manifest_bytes).hexdigest(),
                capabilities=(),
                abi_tag="molt_abi1",
                target_triple="wasm32-wasip1",
                platform_tag="wasm32_wasip1",
                runtime_linkage="static_link",
                artifact_kind="wasm_relocatable_object",
                link_requirements=SourceExtensionLinkRequirements("wasm32-wasip1"),
                abi_symbols=(
                    _ExternalNativeAbiSymbol(
                        symbol="printf",
                        status="external_link",
                        primitive_class="wasm_libc_link_import",
                        source="undefined_symbols",
                    ),
                    _ExternalNativeAbiSymbol(
                        symbol="molt_cpython_abi_date_from_date",
                        status="external_link",
                        primitive_class="molt_cpython_abi_link_import",
                        source="undefined_symbols",
                    ),
                    _ExternalNativeAbiSymbol(
                        symbol="__trunctfdf2",
                        status="external_link",
                        primitive_class="wasm_compiler_rt_link_import",
                        source="undefined_symbols",
                    ),
                ),
                c_api_symbols=(
                    _ExternalNativeCapiSymbol(
                        symbol="PyErr_Format",
                        status="cpython_abi_link",
                        primitive_class="exceptions",
                        source="undefined_symbols",
                    ),
                ),
            ),
        )
    )
    link_calls: list[list[str]] = []
    pair_required: list[set[str]] = []
    native_plans = _install_fake_wasm_link_runner(
        monkeypatch,
        molt_root=tmp_path,
        fixture_root=runtime_fixture_root,
        link_calls=link_calls,
        app_input_paths=(output_wasm,),
    )
    monkeypatch.setattr(
        cli_non_native_output,
        "_collect_wasm_module_import_names",
        lambda _path, _module_name: set(),
    )

    monkeypatch.setattr(
        wasm_link_inputs, "resolve_wasi_c_abi_plan", lambda **kw: c_abi_plan
    )

    prepared, err = cli_non_native_output._prepare_non_native_build_result(
        validate_inputs=lambda: None,
        is_wasm=True,
        is_wasm_freestanding=False,
        linked=True,
        require_linked=False,
        linked_output_path=linked_wasm,
        output_artifact=output_wasm,
        json_output=True,
        resolved_capability_policy=CapabilityManifest().resolve(),
        runtime_state=_prepared_runtime_pair_state(runtime_wasm, runtime_reloc_wasm),
        ensure_runtime_wasm_both=lambda required=None: (
            pair_required.append(set(required or ())) or True
        ),
        runtime_cargo_profile="release-fast",
        molt_root=tmp_path,
        split_runtime=True,
        precompile=False,
        wasm_facts_scanner=tmp_path / "molt-wasm-facts",
        app_export_contract_path=empty_app_export_contract(tmp_path, "app"),
        native_artifact_plan=native_artifact_plan,
        source_digests=bytes(20),
    )

    assert err is None
    assert prepared is not None
    assert len(link_calls) == 1
    link_cmd = link_calls[0]
    assert "--split-runtime" in link_cmd
    plan_path = Path(link_cmd[link_cmd.index("--native-link-plan") + 1])
    native_plan = native_plans[plan_path]
    assert not plan_path.exists()
    native_inputs = [Path(item.path) for item in native_plan.inputs]
    assert cpython_abi_provider not in native_inputs
    assert libc_provider in native_inputs
    assert compiler_rt_provider in native_inputs
    assert pair_required == [{"PyErr_Format", "molt_cpython_abi_date_from_date"}]
    staged_native_inputs = [
        path for path in native_inputs if "external_static_packages" in path.parts
    ]
    assert len(staged_native_inputs) == 1
    assert staged_native_inputs[0].read_bytes() == artifact_bytes


def test_static_link_inputs_do_not_infer_loading_from_support_suffixes(
    tmp_path: Path,
) -> None:
    artifact_path = tmp_path / "pkg" / "_native.molt.wasm"
    manifest_path = tmp_path / "pkg" / "_native.molt.wasm.extension_manifest.json"
    support_archive = tmp_path / "pkg" / "_native_support.a"
    support_python = tmp_path / "pkg" / "__init__.py"
    for path in (artifact_path, manifest_path, support_archive, support_python):
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(b"x")
    staged = _StagedExternalPackageNativeArtifact(
        package="nativepkg",
        module="nativepkg._native",
        runtime_root=tmp_path,
        source_path=artifact_path,
        source_manifest_path=manifest_path,
        staged_path=artifact_path,
        staged_manifest_path=manifest_path,
        staged_support_paths=(support_archive, support_python),
        extension_sha256="0" * 64,
        manifest_sha256="1" * 64,
        capabilities=(),
        abi_tag="molt_abi1",
        target_triple="wasm32-wasip1",
        platform_tag="wasm32_wasip1",
        runtime_linkage="static_link",
        artifact_kind="wasm_relocatable_object",
        link_requirements=SourceExtensionLinkRequirements("wasm32-wasip1"),
    )

    plan = cli_external_native._external_native_link_requirements(
        (staged,),
        target_triple="wasm32-wasip1",
    )
    assert tuple(Path(item.path) for item in plan.inputs) == (artifact_path,)
    explicit = replace(
        staged,
        link_requirements=SourceExtensionLinkRequirements(
            "wasm32-wasip1",
            (source_extension_link_file(support_archive),),
        ),
    )
    plan = cli_external_native._external_native_link_requirements(
        (explicit,),
        target_triple="wasm32-wasip1",
    )
    assert tuple(Path(item.path) for item in plan.inputs) == (
        artifact_path,
        support_archive,
    )


def test_browser_native_callable_manifest_is_import_driven(tmp_path: Path) -> None:
    native_callable_symbol = "molt_nativepkg_ndimage_distance_transform_edt"
    object_call_symbol = "molt_nativepkg_ndimage_label"
    object_callargs_symbol = "molt_nativepkg_ndimage_gaussian_filter"
    pyinit_symbol = "PyInit__ndimage"
    package_dir = tmp_path / "site" / "nativepkg"
    package_dir.mkdir(parents=True)
    artifact_path = package_dir / "_ndimage.molt.wasm"
    artifact_bytes = b"\0asm\x01\0\0\0native"
    artifact_path.write_bytes(artifact_bytes)
    manifest_path = package_dir / "extension_manifest.json"
    manifest_bytes = b'{"runtime_linkage":"static_link"}\n'
    manifest_path.write_bytes(manifest_bytes)
    native_artifact_plan = _ExternalPackageNativeArtifactPlan(
        artifacts=(
            _ExternalPackageNativeArtifact(
                package="nativepkg",
                module="nativepkg._ndimage",
                package_dir=package_dir,
                path=artifact_path,
                manifest_path=manifest_path,
                extension_sha256=hashlib.sha256(artifact_bytes).hexdigest(),
                manifest_sha256=hashlib.sha256(manifest_bytes).hexdigest(),
                capabilities=(),
                abi_tag="molt_abi1",
                target_triple="wasm32-wasip1",
                platform_tag="wasm32_wasip1",
                runtime_linkage="static_link",
                artifact_kind="wasm_relocatable_object",
                link_requirements=SourceExtensionLinkRequirements("wasm32-wasip1"),
                init_symbol=pyinit_symbol,
                callable_exports=(
                    _ExternalNativeCallableExport(
                        module="nativepkg.ndimage",
                        name="distance_transform_edt",
                        binding="direct_symbol",
                        abi="molt.forward_f32_v1",
                        symbol=native_callable_symbol,
                        deterministic=True,
                    ),
                    _ExternalNativeCallableExport(
                        module="nativepkg.ndimage",
                        name="label",
                        binding="direct_symbol",
                        abi="molt.object_call_v1",
                        symbol=object_call_symbol,
                        arity=1,
                        deterministic=True,
                    ),
                    _ExternalNativeCallableExport(
                        module="nativepkg.ndimage",
                        name="gaussian_filter",
                        binding="direct_symbol",
                        abi="molt.object_callargs_v1",
                        symbol=object_callargs_symbol,
                        deterministic=True,
                    ),
                ),
            ),
        )
    )

    empty_manifest = cli_non_native_output._browser_native_callable_manifest(
        native_artifact_plan,
        required_symbols=(),
    )
    required_manifest = cli_non_native_output._browser_native_callable_manifest(
        native_artifact_plan,
        required_symbols={native_callable_symbol},
    )
    object_manifest = cli_non_native_output._browser_native_callable_manifest(
        native_artifact_plan,
        required_symbols={object_call_symbol},
    )
    callargs_manifest = cli_non_native_output._browser_native_callable_manifest(
        native_artifact_plan,
        required_symbols={object_callargs_symbol},
    )
    pyinit_manifest = cli_non_native_output._browser_native_callable_manifest(
        native_artifact_plan,
        required_symbols={pyinit_symbol},
    )

    assert empty_manifest == {"module": "molt_native", "symbols": {}}
    symbol_payload = required_manifest["symbols"][native_callable_symbol]
    assert symbol_payload["abi"] == "molt.forward_f32_v1"
    assert symbol_payload["signature"] == {
        "params": ["bytes.float32"],
        "result": "bytes.float32",
    }
    assert symbol_payload["exports"][0]["qualified_name"] == (
        "nativepkg.ndimage.distance_transform_edt"
    )
    object_payload = object_manifest["symbols"][object_call_symbol]
    assert object_payload["abi"] == "molt.object_call_v1"
    assert object_payload["signature"] == {
        "params": ["molt.value..."],
        "result": "molt.value",
    }
    assert object_payload["exports"][0]["qualified_name"] == "nativepkg.ndimage.label"
    callargs_payload = callargs_manifest["symbols"][object_callargs_symbol]
    assert callargs_payload["abi"] == "molt.object_callargs_v1"
    assert callargs_payload["signature"] == {
        "params": ["molt.callargs"],
        "result": "molt.value",
    }
    assert callargs_payload["exports"][0]["qualified_name"] == (
        "nativepkg.ndimage.gaussian_filter"
    )
    pyinit_payload = pyinit_manifest["symbols"][pyinit_symbol]
    assert pyinit_payload["abi"] == "molt.pyinit_module_v1"
    assert pyinit_payload["signature"] == {
        "params": [],
        "result": "molt.pyobject_ptr",
    }
    assert pyinit_payload["exports"][0]["kind"] == "extension_init"
    assert pyinit_payload["exports"][0]["qualified_name"] == "nativepkg._ndimage"


def test_prepare_non_native_build_result_split_runtime_rejects_unbacked_native_import(
    isolated_molt_cache: Path,
    runtime_fixture_root: RuntimeFixtureRoot,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    output_wasm = tmp_path / "out" / "output.wasm"
    output_wasm.parent.mkdir(parents=True, exist_ok=True)
    output_wasm.write_bytes(b"\0asm\x01\0\0\0")
    linked_wasm = tmp_path / "out" / "output_linked.wasm"
    runtime_wasm = tmp_path / "runtime" / "molt_runtime.wasm"
    runtime_wasm.parent.mkdir(parents=True, exist_ok=True)
    runtime_wasm.write_bytes(b"\0asm\x01\0\0\0runtime")
    runtime_reloc_wasm = tmp_path / "runtime" / "molt_runtime_reloc.wasm"
    runtime_reloc_wasm.write_bytes(b"\0asm\x01\0\0\0reloc")
    _write_split_runtime_vfs_support(tmp_path)
    missing_symbol = "molt_nativepkg_missing"

    _install_fake_wasm_link_runner(
        monkeypatch,
        molt_root=tmp_path,
        fixture_root=runtime_fixture_root,
        app_input_paths=(output_wasm,),
    )

    def collect_import_names(path: Path, module_name: str) -> set[str]:
        del path
        if module_name == "molt_runtime":
            return {"alloc"}
        if module_name == "molt_native":
            return {missing_symbol}
        return set()

    monkeypatch.setattr(
        cli_non_native_output,
        "_collect_wasm_module_import_names",
        collect_import_names,
    )
    monkeypatch.setattr(
        cli_non_native_output, "_wasm_import_minima", lambda _path: (1, 1)
    )
    monkeypatch.setattr(
        cli_non_native_output,
        "_runtime_import_result_kinds_from_manifest",
        lambda _names, *, runtime_export_signatures=None: {},
    )
    monkeypatch.setattr(
        cli_non_native_output,
        "_runtime_import_signatures_from_manifest",
        lambda _names, *, runtime_export_signatures=None: {},
    )
    monkeypatch.setattr(
        cli_non_native_output,
        "_wasm_export_function_signatures",
        lambda *args, **kwargs: {},
    )
    monkeypatch.setattr(
        cli_non_native_output, "_generate_split_worker_js", lambda **kwargs: "// worker"
    )

    prepared, err = cli_non_native_output._prepare_non_native_build_result(
        validate_inputs=lambda: None,
        is_wasm=True,
        is_wasm_freestanding=False,
        linked=True,
        require_linked=False,
        linked_output_path=linked_wasm,
        output_artifact=output_wasm,
        json_output=False,
        resolved_capability_policy=CapabilityManifest().resolve(),
        runtime_state=_prepared_runtime_pair_state(runtime_wasm, runtime_reloc_wasm),
        ensure_runtime_wasm_both=lambda required=None: True,
        runtime_cargo_profile="dev-fast",
        molt_root=tmp_path,
        split_runtime=True,
        precompile=False,
        wasm_facts_scanner=tmp_path / "molt-wasm-facts",
        app_export_contract_path=empty_app_export_contract(tmp_path, "app"),
        native_artifact_plan=_EMPTY_EXTERNAL_PACKAGE_NATIVE_ARTIFACT_PLAN,
        source_digests=bytes(20),
    )

    assert prepared is None
    assert err == 2
    captured = capsys.readouterr()
    assert "Split-runtime native callable manifest invalid" in captured.err
    assert missing_symbol in captured.err


def test_prepare_non_native_build_result_split_runtime_does_not_export_runtime_table_refs(
    isolated_molt_cache: Path,
    runtime_fixture_root: RuntimeFixtureRoot,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    output_wasm = tmp_path / "out" / "output.wasm"
    output_wasm.parent.mkdir(parents=True, exist_ok=True)
    output_wasm.write_bytes(b"\0asm\x01\0\0\0")
    linked_wasm = tmp_path / "out" / "output_linked.wasm"
    runtime_wasm = tmp_path / "runtime" / "molt_runtime.wasm"
    runtime_wasm.parent.mkdir(parents=True, exist_ok=True)
    runtime_wasm.write_bytes(b"\0asm\x01\0\0\0runtime")
    runtime_reloc_wasm = tmp_path / "runtime" / "molt_runtime_reloc.wasm"
    runtime_reloc_wasm.write_bytes(b"\0asm\x01\0\0\0reloc")
    _write_split_runtime_vfs_support(tmp_path)

    _install_fake_wasm_link_runner(
        monkeypatch,
        molt_root=tmp_path,
        fixture_root=runtime_fixture_root,
        app_input_paths=(output_wasm,),
    )

    def collect_import_names(path: Path, module_name: str) -> set[str]:
        del path
        if module_name == "molt_runtime":
            return {"alloc", "molt_fast_list_append"}
        return set()

    monkeypatch.setattr(
        cli_non_native_output,
        "_collect_wasm_module_import_names",
        collect_import_names,
    )
    monkeypatch.setattr(
        cli_non_native_output, "_wasm_import_minima", lambda _path: (1, 1)
    )
    monkeypatch.setattr(
        cli_non_native_output,
        "_runtime_import_result_kinds_from_manifest",
        lambda _names, *, runtime_export_signatures=None: {},
    )
    monkeypatch.setattr(
        cli_non_native_output,
        "_runtime_import_signatures_from_manifest",
        lambda _names, *, runtime_export_signatures=None: {},
    )
    monkeypatch.setattr(
        cli_non_native_output,
        "_wasm_export_function_signatures",
        lambda *args, **kwargs: {},
    )
    monkeypatch.setattr(
        cli_non_native_output, "_generate_split_worker_js", lambda **kwargs: "// worker"
    )
    assert not hasattr(cli_non_native_output, "_export_wasm_table_refs")

    prepared, err = cli_non_native_output._prepare_non_native_build_result(
        validate_inputs=lambda: None,
        is_wasm=True,
        is_wasm_freestanding=False,
        linked=True,
        require_linked=False,
        linked_output_path=linked_wasm,
        output_artifact=output_wasm,
        json_output=True,
        resolved_capability_policy=CapabilityManifest().resolve(),
        runtime_state=_prepared_runtime_pair_state(runtime_wasm, runtime_reloc_wasm),
        ensure_runtime_wasm_both=lambda required=None: True,
        runtime_cargo_profile="dev-fast",
        molt_root=tmp_path,
        split_runtime=True,
        precompile=False,
        wasm_facts_scanner=tmp_path / "molt-wasm-facts",
        app_export_contract_path=empty_app_export_contract(tmp_path, "app"),
        source_digests=bytes(20),
    )

    assert err is None
    assert prepared is not None


def _runtime_export_fixture(exports: Mapping[str, int]) -> bytes:
    """Real definitions with explicit physical i64 arities, independent of ABI tables."""
    count = wasm_artifact._write_wasm_varuint(len(exports))
    types = bytearray(count)
    functions = bytearray(count)
    names = bytearray(count)
    bodies = bytearray(count)
    for index, (name, arity) in enumerate(exports.items()):
        types.extend(b"\x60" + wasm_artifact._write_wasm_varuint(arity))
        types.extend(b"\x7e" * arity + b"\x01\x7e")
        functions.extend(wasm_artifact._write_wasm_varuint(index))
        names.extend(wasm_artifact._write_wasm_string(name) + b"\x00")
        names.extend(wasm_artifact._write_wasm_varuint(index))
        bodies.extend(b"\x04\x00\x42\x00\x0b")  # no locals, i64.const 0, end
    return wasm_artifact._build_wasm_sections(
        [
            (1, bytes(types)),
            (3, bytes(functions)),
            (7, bytes(names)),
            (10, bytes(bodies)),
        ]
    )


def test_runtime_wasm_exports_satisfy_required_surface(tmp_path: Path) -> None:
    wasm = tmp_path / "runtime.wasm"
    append = compiled_execution_symbol("molt_fast_list_append")
    free = compiled_execution_symbol("molt_resource_on_free")
    # Physical parameters are context + (list, value) and context + resource.
    wasm.write_bytes(_runtime_export_fixture({append: 3, free: 2}))
    assert RUNTIME_WASM_VALIDATION._runtime_wasm_exports_satisfy(
        wasm, {"molt_fast_list_append", "molt_resource_on_free"}
    )
    assert not RUNTIME_WASM_VALIDATION._runtime_wasm_exports_satisfy(
        wasm, {"molt_fast_list_append", "molt_dict_getitem"}
    )
    # A physical name cannot hide the omitted context, and an obsolete raw
    # name cannot satisfy the current ABI even with the current parameter count.
    for invalid in ({append: 2, free: 2}, {"molt_fast_list_append": 3, free: 2}):
        wasm.write_bytes(_runtime_export_fixture(invalid))
        assert RUNTIME_WASM_VALIDATION._runtime_wasm_missing_exports(
            wasm, {"molt_fast_list_append", "molt_resource_on_free"}
        ) == {append}


def test_runtime_wasm_exports_require_canonical_browser_surface(tmp_path: Path) -> None:
    wasm = tmp_path / "runtime_fallbacks.wasm"
    exports = {
        compiled_execution_symbol(name): arity
        for name, arity in (
            ("molt_call_bind_ic", 4),
            ("molt_callargs_new", 3),
            ("molt_callargs_push_pos", 3),
            ("molt_dict_getitem_borrowed", 3),
            ("molt_dict_set", 4),
            ("molt_resource_on_allocate", 2),
            ("molt_resource_on_free", 2),
            ("molt_tuple_getitem_borrowed", 3),
        )
    }
    wasm.write_bytes(_runtime_export_fixture(exports))
    required = {
        "molt_fast_dict_get",
        "molt_fast_list_append",
        "molt_fast_str_join",
        "molt_dict_getitem",
        "molt_dict_setitem",
        "molt_tuple_getitem",
        "molt_resource_on_allocate",
        "molt_resource_on_free",
    }
    missing = {
        compiled_execution_symbol(name)
        for name in required - {"molt_resource_on_allocate", "molt_resource_on_free"}
    }
    assert not RUNTIME_WASM_VALIDATION._runtime_wasm_exports_satisfy(wasm, required)
    assert (
        RUNTIME_WASM_VALIDATION._runtime_wasm_missing_exports(wasm, required) == missing
    )
    # Adding the exact six producers admits the same runtime image. The old
    # substitutes remain present, so presence alone cannot explain the result.
    exports.update(
        (compiled_execution_symbol(name), arity)
        for name, arity in (
            ("molt_fast_dict_get", 4),
            ("molt_fast_list_append", 3),
            ("molt_fast_str_join", 3),
            ("molt_dict_getitem", 3),
            ("molt_dict_setitem", 4),
            ("molt_tuple_getitem", 3),
        )
    )
    wasm.write_bytes(_runtime_export_fixture(exports))
    assert RUNTIME_WASM_VALIDATION._runtime_wasm_exports_satisfy(wasm, required)
    assert (
        RUNTIME_WASM_VALIDATION._runtime_wasm_missing_exports(wasm, required) == set()
    )


def test_runtime_wasm_resource_exports_are_not_satisfied_by_browser_fallbacks(
    tmp_path: Path,
) -> None:
    wasm = tmp_path / "runtime_missing_resource_exports.wasm"
    wasm.write_bytes(
        _runtime_export_fixture(
            {
                compiled_execution_symbol("molt_call_bind_ic"): 4,
                compiled_execution_symbol("molt_callargs_new"): 3,
                compiled_execution_symbol("molt_callargs_push_pos"): 3,
            }
        )
    )
    required = {"molt_resource_on_allocate", "molt_resource_on_free"}
    assert not RUNTIME_WASM_VALIDATION._runtime_wasm_exports_satisfy(wasm, required)
    assert RUNTIME_WASM_VALIDATION._runtime_wasm_missing_exports(wasm, required) == {
        compiled_execution_symbol(name) for name in required
    }


def test_run_subprocess_captured_to_tempfiles_emits_keepalive(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    monkeypatch.setenv("MOLT_SUBPROCESS_KEEPALIVE_SEC", "0.01")
    result = COMMAND_RUNTIME._run_subprocess_captured_to_tempfiles(
        [
            sys.executable,
            "-c",
            "import time; print('ok'); time.sleep(0.3)",
        ],
        # Generous bound: the guarded spawn chain pays several interpreter
        # startups, so a tight timeout flakes under parallel build load.
        # The keepalive assertion only needs the 0.3s sleep to outlast the
        # 0.01s keepalive interval.
        timeout=30.0,
        progress_label="Tempfile helper",
    )
    assert result.returncode == 0
    assert result.stdout.decode("utf-8").strip() == "ok"
    assert "Tempfile helper: still running" in capsys.readouterr().err


@pytest.mark.usefixtures("host_syntax_facts")
@pytest.mark.parametrize("diagnostics_enabled", [False, True])
def test_run_backend_pipeline_defers_native_runtime_readiness_until_after_codegen(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    diagnostics_enabled: bool,
) -> None:
    runtime_lib = tmp_path / "libmolt_runtime.a"
    output_artifact = tmp_path / "output.o"
    output_binary = tmp_path / "app"
    call_order: list[str] = []

    build_preamble = cli_models._PreparedBuildPreamble(
        diagnostics_path_spec="",
        diagnostics_enabled=diagnostics_enabled,
        resolved_diagnostics_verbosity="brief",
        allocation_diagnostics_enabled=False,
        frontend_timing_raw="",
        frontend_timing_enabled=False,
        frontend_timing_threshold=0.0,
        frontend_module_timings=[],
        frontend_parallel_details={},
        diagnostics_start=0.0,
        phase_starts={},
        backend_daemon_health=None,
        backend_daemon_cached=None,
        backend_daemon_cache_tier=None,
        backend_daemon_config_digest=None,
        module_reasons={},
        stdlib_root=tmp_path,
        warnings=[],
        rust_cpu=RustCpuPolicy.BASELINE,
    )
    build_roots = cli_models._PreparedBuildRoots(
        cwd_root=tmp_path,
        project_root=tmp_path,
        molt_root=tmp_path,
        sysroot_path=None,
    )
    build_config = cli_models._PreparedBuildConfig(
        pgo_profile_summary=None,
        pgo_profile_path=None,
        runtime_feedback_summary=None,
        runtime_feedback_path=None,
        pgo_profile_payload=None,
        runtime_feedback_payload=None,
        cargo_timeout=1.0,
        backend_timeout=1.0,
        link_timeout=1.0,
        frontend_phase_timeout=1.0,
        backend_profile="dev",
        runtime_cargo_profile="release",
        backend_cargo_profile="dev",
        resolved_capability_policy=CapabilityManifest().resolve(),
        capabilities_source=None,
        target_python=TARGET_PYTHON._DEFAULT_TARGET_PYTHON_VERSION,
        target_sys_platform=None,
        codegen=CodegenSelection(),
    )
    resolved_entry = cli_models._ResolvedBuildEntry(
        source_path=tmp_path / "main.py",
        entry_module="__main__",
        module_roots=[tmp_path],
        entry_tree=ast.parse("print('hi')\n"),
        target_python=TARGET_PYTHON._DEFAULT_TARGET_PYTHON_VERSION,
    )
    output_layout = cli_build_output_layout._BuildOutputLayout(
        is_wasm=False,
        is_wasm_freestanding=False,
        split_runtime=False,
        linked=False,
        target_triple=None,
        emit_mode="bin",
        output_artifact=output_artifact,
        output_binary=output_binary,
        linked_output_path=None,
        emit_ir_path=None,
        facts_target=_target(None),
    )
    empty_module_graph_metadata = cli_models._ModuleGraphMetadata(
        logical_source_path_by_module={},
        namespace_portions_by_module={},
        module_is_package_by_module={},
        module_execution_kind_by_module={},
        frontend_module_costs={},
        module_source_role_by_module={},
        namespace_premise_by_module={},
        demanded_callables_by_module={},
    )
    frontend_run_ticket = cli_models._PreparedFrontendRunTicket(
        module_order=[],
        module_layers=[],
        frontend_parallel_config=cli_models._FrontendParallelConfig(
            workers=0,
            min_modules=0,
            min_predicted_cost=0.0,
            target_cost_per_worker=0.0,
            stdlib_min_cost_scale=0.0,
            enabled=False,
            reason="disabled",
            worker_resources=_FrontendWorkerResourceDecision(
                workers=0,
                selection_source="test_disabled",
                requested_workers=0,
                cpu_count=1,
                total_memory_bytes=None,
                available_memory_bytes=None,
                memory_ceiling=0,
            ),
        ),
        frontend_parallel_layers=[],
        frontend_parallel_worker_timings=[],
        frontend_parallel_details={},
        frontend_layer_execution_context=_FrontendLayerExecutionContext(
            syntax_error_modules={},
            module_graph={},
            module_source_catalog=cli_module_source._ModuleSourceCatalog(leases={}),
            project_root=tmp_path,
            type_hint_policy="check",
            type_facts=None,
            enable_phi=False,
            known_modules=set(),
            direct_call_modules=set(),
            stdlib_allowlist=set(),
            module_functions={},
            native_callable_exports={},
            native_python_exports=(),
            source_modules=(),
            module_chunk_max_ops=0,
            known_modules_sorted=(),
            stdlib_allowlist_sorted=(),
            module_dep_closures={},
            module_graph_metadata=empty_module_graph_metadata,
            module_chunking=False,
            scoped_lowering_inputs=None,
            known_classes={},
            frontend_phase_timeout=None,
            target_python=TARGET_PYTHON._DEFAULT_TARGET_PYTHON_VERSION,
            target_sys_platform=None,
        ),
        frontend_layer_runtime_hooks=_FrontendLayerRuntimeHooks(
            warnings=[],
            frontend_parallel_details={},
            record_frontend_parallel_worker_timing=lambda **kwargs: {},
            record_frontend_timing=lambda *args, **kwargs: None,
            integrate_module_frontend_result=lambda *args, **kwargs: None,
            fail=lambda *args, **kwargs: None,
            json_output=True,
            run_serial_frontend_lower=lambda *args, **kwargs: (None, None, None),
        ),
    )
    frontend_bundle = cli_frontend_pipeline._PreparedFrontendPipelineBundle(
        prepared_frontend_run_ticket=frontend_run_ticket,
        module_graph={},
        module_source_catalog=cli_module_source._ModuleSourceCatalog({}),
        runtime_import_dispatch_roots=set(),
        stdlib_allowlist=set(),
        spawn_enabled=False,
        output_layout=output_layout,
        known_modules=set(),
        module_order=(),
        integration_state=cli_models._FrontendIntegrationState(
            functions=[], known_classes={}
        ),
        build_diagnostics_payload=lambda: (None, None),
        record_binary_image_analysis=lambda *args, **kwargs: None,
        artifacts_root=tmp_path,
        native_artifact_plan=cli_models._EMPTY_EXTERNAL_PACKAGE_NATIVE_ARTIFACT_PLAN,
    )

    analysis_owners = []
    analysis = cli_backend_pipeline._backend_ir_analysis_cache
    cached_analysis = analysis._cached_backend_ir_binary_image_analysis_payload

    def observed_analysis(**kwargs):
        analysis_owners.append(kwargs["function_digests"])
        return cached_analysis(**kwargs)

    monkeypatch.setattr(
        analysis, "_cached_backend_ir_binary_image_analysis_payload", observed_analysis
    )

    def fake_prepare_backend_setup(
        **kwargs: object,
    ) -> tuple[cli_models._PreparedBackendSetup, None]:
        assert isinstance(kwargs["function_digests"], FunctionDigests)
        if diagnostics_enabled:
            assert analysis_owners == [kwargs["function_digests"]]
        else:
            assert analysis_owners == []
        call_order.append("backend_setup")
        runtime_state = cli_models._RuntimeArtifactState(runtime_lib=runtime_lib)
        cache_setup = cli_models._BackendCacheSetup(
            backend_environment={},
            artifact_contract=resolve_backend_artifact_contract(
                target=admit_target("native"), emit_mode="obj"
            ),
            cache_enabled=True,
            cache_key="module-cache",
            function_cache_key=None,
            cache_path=tmp_path / "module-cache.o",
            function_cache_path=None,
            stdlib_object_path=None,
            stdlib_object_cache_key=None,
            cache_candidates=(("module", tmp_path / "module-cache.o"),),
            cache_hit=False,
            cache_hit_tier=None,
        )
        return (
            cli_models._PreparedBackendSetup(
                backend="native",
                runtime_state=runtime_state,
                backend_bin=tmp_path / "molt-backend",
                cache_setup=cache_setup,
                cache_hit=False,
                cache_hit_tier=None,
                cache_key=cache_setup.cache_key,
                function_cache_key=cache_setup.function_cache_key,
                cache_path=cache_setup.cache_path,
                function_cache_path=cache_setup.function_cache_path,
                stdlib_object_path=cache_setup.stdlib_object_path,
                cache_candidates=list(cache_setup.cache_candidates),
            ),
            None,
        )

    monkeypatch.setattr(
        cli_backend_compile, "_prepare_backend_setup", fake_prepare_backend_setup
    )
    monkeypatch.setattr(
        cli_backend_compile,
        "_prepare_backend_runtime_context",
        lambda **kwargs: (
            cli_models._PreparedBackendRuntimeContext(
                runtime_state=kwargs["prepared_backend_setup"].runtime_state,
                backend_bin=kwargs["prepared_backend_setup"].backend_bin,
                runtime_lib=runtime_lib,
                ensure_runtime_wasm_both=lambda required=None: True,
                cache_setup=kwargs["prepared_backend_setup"].cache_setup,
                cache_hit=False,
                cache_hit_tier=None,
                cache_key="module-cache",
                function_cache_key=None,
                cache_path=tmp_path / "module-cache.o",
                function_cache_path=None,
                stdlib_object_path=None,
            ),
            None,
        ),
    )
    monkeypatch.setattr(
        cli_backend_compile,
        "_prepare_backend_compile",
        lambda **kwargs: (
            call_order.append("backend_compile")
            or cli_models._PreparedBackendCompile(
                cache_enabled=True,
                cache_hit=False,
                cache_hit_tier=None,
                backend_daemon_cached=None,
                backend_daemon_cache_tier=None,
                backend_daemon_health=None,
                backend_daemon_config_digest=None,
            ),
            None,
        ),
    )
    monkeypatch.setattr(
        cli_backend_output_pipeline,
        "_ensure_native_runtime_lib_ready_before_link",
        lambda runtime_state, **kwargs: call_order.append("runtime_ready") or False,
    )

    def fake_prepare_native_link(
        **kwargs: object,
    ) -> tuple[None, dict[str, object] | None]:
        del kwargs
        call_order.append("native_link")
        pytest.fail("native link should not run after runtime readiness failure")

    monkeypatch.setattr(
        cli_link_pipeline, "_prepare_native_link", fake_prepare_native_link
    )

    result = cli_backend_pipeline._run_backend_pipeline(
        prepared_build_preamble=build_preamble,
        prepared_build_roots=build_roots,
        prepared_build_config=build_config,
        resolved_build_entry=resolved_entry,
        prepared_frontend_pipeline_bundle=frontend_bundle,
        prepared_backend_ir=_PreparedBackendIR(
            ir={"functions": []}, module_registry=build_module_registry(())
        ),
        profile="dev",
        json_output=True,
        target=admit_target("native"),
        cache_dir=None,
        cache=True,
        cache_report=False,
        deterministic=False,
        trusted=False,
        verbose=False,
        require_linked=False,
        wasm_opt_level="Oz",
        precompile=False,
        snapshot=False,
        stdlib_profile="micro",
    )

    assert result == 2
    assert call_order == [
        "backend_setup",
        "backend_compile",
        "runtime_ready",
    ]


def test_prepare_backend_dispatch_surfaces_backend_ensure_detail_in_json(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    backend_bin = tmp_path / "molt-backend"
    detail = (
        "Backend cargo build failed (exit 101):\n"
        "error: duplicate symbol: PyMemoryView_FromMemory"
    )

    monkeypatch.setattr(
        cli_backend_compile, "_backend_bin_path", lambda *args, **kwargs: backend_bin
    )
    monkeypatch.setattr(
        cli_backend_binary,
        "_ensure_backend_binary",
        lambda *args, **kwargs: cli_backend_binary._BackendBinaryEnsureResult(
            ok=False,
            detail=detail,
            returncode=101,
            phase="backend_cargo_build",
        ),
    )

    prepared, err = cli_backend_compile._prepare_backend_dispatch(
        backend_environment=CodegenSelection().environment(os.environ, profile="dev"),
        native_runtime_codegen_binding=_native_dispatch_binding_fixture(
            tmp_path / "dispatch-runtime"
        ),
        is_wasm=False,
        deterministic=False,
        profile="dev",
        cargo_timeout=1.0,
        molt_root=tmp_path,
        target_triple=None,
        backend_cargo_profile="release-fast",
        diagnostics_enabled=False,
        phase_starts={},
        json_output=True,
        backend_daemon_config_digest=None,
        warnings=[],
        codegen=CodegenSelection(),
        rust_cpu=RustCpuPolicy.BASELINE,
    )

    assert prepared is None
    assert err == 2
    payload = json.loads(capsys.readouterr().out)
    assert payload["errors"] == [detail]


def test_ensure_backend_binary_uses_native_feature_for_native(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    runtime_fixture_root: RuntimeFixtureRoot,
) -> None:
    stub_compiler_admission(monkeypatch)
    write_compiler_source(tmp_path)
    exe_suffix = ".exe" if os.name == "nt" else ""
    backend_bin = (
        tmp_path / "target" / "dev-fast" / f"molt-backend.native_backend{exe_suffix}"
    )
    cargo_output = backend_bin.with_name(f"molt-backend{exe_suffix}")
    fingerprint = {
        "hash": "a" * 64,
        "rustc": "rustc",
        "inputs_digest": "b" * 64,
        "meta_digest": "c" * 64,
    }
    seen_features: list[tuple[str, ...]] = []
    build_cmds: list[list[str]] = []

    def fake_backend_fingerprint(*args: object, **kwargs: object) -> dict[str, str]:
        del args
        seen_features.append(cast(tuple[str, ...], kwargs["backend_features"]))
        return dict(fingerprint)

    def fake_run_cargo(
        plan: RuntimeCargoPlan, **kwargs: object
    ) -> subprocess.CompletedProcess[str]:
        del kwargs
        plan.verify()
        cmd = list(plan.command)
        build_cmds.append(list(cmd))
        runtime_fixture_root.native_executable(
            cargo_output.relative_to(tmp_path).as_posix()
        )
        return subprocess.CompletedProcess(
            cmd, 0, compiler_cargo_stdout(tmp_path, cargo_output, plan.environment), ""
        )

    monkeypatch.setattr(
        cli_backend_binary, "_backend_fingerprint", fake_backend_fingerprint
    )
    monkeypatch.setattr(cli_backend_binary, "_run_resolved_cargo_plan", fake_run_cargo)
    monkeypatch.setattr(
        cli_backend_binary,
        "_run_subprocess_captured_to_tempfiles",
        lambda cmd, **kwargs: subprocess.CompletedProcess(cmd, 0, b"", b""),
    )

    assert cli_backend_binary._ensure_backend_binary(
        backend_bin,
        cargo_timeout=1.0,
        json_output=True,
        cargo_profile="dev-fast",
        project_root=tmp_path,
        backend_features=("native-backend",),
        rust_cpu=RustCpuPolicy.BASELINE,
    )
    # A cold build keys the store lookup, re-reads it under the lock and
    # proves after Cargo that the sources did not change.
    assert seen_features == [("native-backend",)] * 3
    assert build_cmds == [
        [
            "cargo",
            "build",
            "--locked",
            "--message-format=json-render-diagnostics",
            "--package",
            "molt-backend",
            "--bin",
            "molt-backend",
            "--profile",
            "dev-fast",
            "--no-default-features",
            "--features",
            "native-backend",
        ]
    ]


def test_ensure_backend_binary_rebuild_does_not_signal_verified_daemons(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    runtime_fixture_root: RuntimeFixtureRoot,
) -> None:
    stub_compiler_admission(monkeypatch)
    write_compiler_source(tmp_path)
    backend_bin = tmp_path / "target" / "dev-fast" / "molt-backend.native_backend"
    daemon_root = tmp_path / "target" / ".molt_state" / "backend_daemon"
    daemon_root.mkdir(parents=True)
    socket_path = tmp_path / "daemon.sock"
    identity_path = daemon_root / "molt-backend.dev-fast.deadbeef.identity.json"
    identity = _test_backend_daemon_identity(
        4321,
        socket_path=socket_path,
        project_root=tmp_path,
        backend_bin=backend_bin,
    )
    BACKEND_EXECUTION._write_backend_daemon_identity(identity_path, identity)
    fingerprint = {
        "hash": "a" * 64,
        "rustc": "rustc",
        "inputs_digest": "b" * 64,
        "meta_digest": "c" * 64,
    }

    def fake_run_cargo(
        plan: RuntimeCargoPlan, **kwargs: object
    ) -> subprocess.CompletedProcess[str]:
        del kwargs
        plan.verify()
        cmd = list(plan.command)
        exe_suffix = ".exe" if os.name == "nt" else ""
        cargo_backend_bin = backend_bin.parent / f"molt-backend{exe_suffix}"
        runtime_fixture_root.native_executable(
            cargo_backend_bin.relative_to(tmp_path).as_posix()
        )
        return subprocess.CompletedProcess(
            cmd,
            0,
            compiler_cargo_stdout(tmp_path, cargo_backend_bin, plan.environment),
            "",
        )

    monkeypatch.setattr(
        cli_backend_binary, "_backend_fingerprint", lambda *args, **kwargs: fingerprint
    )
    monkeypatch.setattr(cli_backend_binary, "_run_resolved_cargo_plan", fake_run_cargo)
    install_module_view(
        monkeypatch,
        "os",
        os,
        cli_backend_binary,
        kill=lambda pid, sig: (_ for _ in ()).throw(
            AssertionError("backend rebuild must not signal live daemons")
        ),
    )
    monkeypatch.setattr(
        cli_backend_binary,
        "_run_subprocess_captured_to_tempfiles",
        lambda cmd, **kwargs: subprocess.CompletedProcess(cmd, 0, b"", b""),
    )

    assert cli_backend_binary._ensure_backend_binary(
        backend_bin,
        cargo_timeout=1.0,
        json_output=True,
        cargo_profile="dev-fast",
        project_root=tmp_path,
        backend_features=("native-backend",),
        rust_cpu=RustCpuPolicy.BASELINE,
    )
    assert identity_path.exists()


def test_ensure_backend_binary_enables_wasm_feature_for_wasm(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    runtime_fixture_root: RuntimeFixtureRoot,
) -> None:
    stub_compiler_admission(monkeypatch)
    write_compiler_source(tmp_path)
    exe_suffix = ".exe" if os.name == "nt" else ""
    backend_bin = (
        tmp_path
        / "target"
        / "dev-fast"
        / f"molt-backend.llvm_native_backend{exe_suffix}"
    )
    fingerprint = {
        "hash": "a" * 64,
        "rustc": "rustc",
        "inputs_digest": "b" * 64,
        "meta_digest": "c" * 64,
    }
    seen_features: list[tuple[str, ...]] = []
    build_cmds: list[list[str]] = []

    def fake_backend_fingerprint(*args: object, **kwargs: object) -> dict[str, str]:
        del args
        seen_features.append(cast(tuple[str, ...], kwargs["backend_features"]))
        return dict(fingerprint)

    def fake_run_cargo(
        plan: RuntimeCargoPlan, **kwargs: object
    ) -> subprocess.CompletedProcess[str]:
        del kwargs
        plan.verify()
        cmd = list(plan.command)
        build_cmds.append(list(cmd))
        exe_suffix = ".exe" if os.name == "nt" else ""
        cargo_output = backend_bin.parent / f"molt-backend{exe_suffix}"
        runtime_fixture_root.native_executable(
            cargo_output.relative_to(tmp_path).as_posix()
        )
        return subprocess.CompletedProcess(
            cmd, 0, compiler_cargo_stdout(tmp_path, cargo_output, plan.environment), ""
        )

    monkeypatch.setattr(
        cli_backend_binary, "_backend_fingerprint", fake_backend_fingerprint
    )
    monkeypatch.setattr(cli_backend_binary, "_run_resolved_cargo_plan", fake_run_cargo)
    monkeypatch.setattr(
        cli_backend_binary,
        "_run_subprocess_captured_to_tempfiles",
        lambda cmd, **kwargs: subprocess.CompletedProcess(cmd, 0, b"", b""),
    )

    assert cli_backend_binary._ensure_backend_binary(
        backend_bin,
        cargo_timeout=1.0,
        json_output=True,
        cargo_profile="dev-fast",
        project_root=tmp_path,
        backend_features=("probe-backend",),
        rust_cpu=RustCpuPolicy.BASELINE,
    )
    # A cold build keys the store lookup, re-reads it under the lock and
    # proves after Cargo that the sources did not change.
    assert seen_features == [("probe-backend",)] * 3
    assert build_cmds == [
        [
            "cargo",
            "build",
            "--locked",
            "--message-format=json-render-diagnostics",
            "--package",
            "molt-backend",
            "--bin",
            "molt-backend",
            "--profile",
            "dev-fast",
            "--no-default-features",
            "--features",
            "probe-backend",
        ]
    ]


def test_ensure_backend_binary_runs_cargo_beside_an_attested_cargo_output(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """An attested earlier Cargo output is never published without a build.

    Its build left no reads to prove that the identity covers them, so a store
    miss runs Cargo (design 56, section 2.8).
    """
    stub_compiler_admission(monkeypatch)
    target_dir = tmp_path / "target"
    monkeypatch.setenv("CARGO_TARGET_DIR", str(target_dir))
    exe_suffix = ".exe" if os.name == "nt" else ""
    backend_bin = (
        target_dir / "dev-fast" / f"molt-backend.llvm_native_backend{exe_suffix}"
    )
    cargo_output = target_dir / "dev-fast" / f"molt-backend{exe_suffix}"
    backend_source = tmp_path / "runtime" / "molt-backend" / "src" / "lib.rs"
    backend_source.parent.mkdir(parents=True, exist_ok=True)
    backend_source.write_text("// backend source\n", encoding="utf-8")
    _set_stale_mtime(backend_source)
    cargo_output.parent.mkdir(parents=True, exist_ok=True)
    cargo_output.write_text(
        "#!/bin/sh\n"
        'while [ "$#" -gt 0 ]; do\n'
        '  if [ "$1" = "--output" ]; then\n'
        "    shift\n"
        "    printf '\\000asm\\001\\000\\000\\000' > \"$1\"\n"
        "  fi\n"
        "  shift || exit 0\n"
        "done\n"
        "exit 0\n",
        encoding="utf-8",
    )
    cargo_output.chmod(0o755)
    fingerprint = {
        "hash": "a" * 64,
        "rustc": "rustc",
        "inputs_digest": "b" * 64,
        "meta_digest": "c" * 64,
    }
    RUNTIME_FINGERPRINTS._write_runtime_fingerprint(
        cli_backend_binary._backend_fingerprint_path(
            tmp_path, cargo_output, "dev-fast"
        ),
        fingerprint,
        cargo_environment=compiler_environment_inputs(),
        artifact=cargo_output,
    )
    build_cmds: list[list[str]] = []

    monkeypatch.setattr(
        cli_backend_binary,
        "_backend_fingerprint",
        lambda *args, **kwargs: dict(fingerprint),
    )
    monkeypatch.setattr(
        cli_backend_binary,
        "_run_resolved_cargo_plan",
        lambda cmd, **kwargs: (
            build_cmds.append(list(cmd))
            or subprocess.CompletedProcess(cmd, 1, "", "unexpected rebuild")
        ),
    )
    monkeypatch.setattr(
        cli_backend_binary,
        "_run_subprocess_captured_to_tempfiles",
        lambda cmd, **kwargs: subprocess.CompletedProcess(cmd, 0, b"", b""),
    )

    result = cli_backend_binary._ensure_backend_binary(
        backend_bin,
        cargo_timeout=1.0,
        json_output=True,
        cargo_profile="dev-fast",
        project_root=tmp_path,
        backend_features=("probe-backend",),
        rust_cpu=RustCpuPolicy.BASELINE,
    )
    assert not result and result.phase == "backend_cargo_build"
    assert len(build_cmds) == 1
    store = cli_backend_binary.host_tool_store(tmp_path)
    assert not store.root.exists() or not list(store.root.glob("*/*/*"))


def test_ensure_backend_binary_fails_when_feature_rebuild_emits_no_binary(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    stub_compiler_admission(monkeypatch)
    backend_bin = tmp_path / "target" / "dev-fast" / "molt-backend.llvm_native_backend"
    fingerprint = {
        "hash": "a" * 64,
        "rustc": "rustc",
        "inputs_digest": "b" * 64,
        "meta_digest": "c" * 64,
    }

    def fake_backend_fingerprint(*args: object, **kwargs: object) -> dict[str, str]:
        del args, kwargs
        return dict(fingerprint)

    def fake_run_cargo(
        cmd: list[str], **kwargs: object
    ) -> subprocess.CompletedProcess[str]:
        del cmd, kwargs
        return subprocess.CompletedProcess(["cargo", "build"], 0, "", "")

    monkeypatch.setattr(
        cli_backend_binary, "_backend_fingerprint", fake_backend_fingerprint
    )
    monkeypatch.setattr(cli_backend_binary, "_run_resolved_cargo_plan", fake_run_cargo)

    assert not cli_backend_binary._ensure_backend_binary(
        backend_bin,
        cargo_timeout=1.0,
        json_output=True,
        cargo_profile="dev-fast",
        project_root=tmp_path,
        backend_features=("probe-backend",),
        rust_cpu=RustCpuPolicy.BASELINE,
    )


def test_browser_deploy_profile_owns_canonical_wasm_publication_defaults() -> None:
    defaults = cli_build_output_layout._DEPLOY_PROFILE_DEFAULTS["browser"]
    assert defaults["wasm_profile"] == "auto"
    assert defaults["split_runtime"] is True


def test_browser_deploy_profile_enables_split_runtime_publication(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    entry = tmp_path / "main.py"
    entry.write_text("print('ok')\n", encoding="utf-8")
    seen: list[bool] = []

    def fake_build(request: BuildRequest) -> int:
        seen.append(request.split_runtime)
        return 0

    monkeypatch.setattr(cli_build_command, "build", fake_build)
    monkeypatch.setenv("PYTHONHASHSEED", "0")
    monkeypatch.setattr(
        sys,
        "argv",
        ["molt", "build", "--target", "wasm", "--profile", "browser", str(entry)],
    )

    assert entrypoint.main() == 0
    assert seen == [True]


def test_wasm_optimizer_level_follows_build_intent_and_explicit_override(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    entry = tmp_path / "main.py"
    entry.write_text("print('ok')\n", encoding="utf-8")
    seen: list[str | None] = []

    def fake_build(request: BuildRequest) -> int:
        seen.append(request.wasm_opt_level)
        return 0

    monkeypatch.setattr(cli_build_command, "build", fake_build)
    monkeypatch.setenv("PYTHONHASHSEED", "0")
    commands = (
        [
            "molt",
            "build",
            "--target",
            "wasm",
            "--profile",
            "browser",
            "--build-profile",
            "dev",
            str(entry),
        ],
        ["molt", "build", "--target", "wasm", "--profile", "browser", str(entry)],
        ["molt", "build", "--target", "wasm", "--profile", "wasi", str(entry)],
        [
            "molt",
            "build",
            "--target",
            "wasm",
            "--build-profile",
            "dev",
            "--wasm-opt-level",
            "O4",
            str(entry),
        ],
    )
    for command in commands:
        monkeypatch.setattr(sys, "argv", command)
        assert entrypoint.main() == 0

    assert seen == [None, "Oz", "O3", "O4"]


def test_build_cli_defaults_to_auto_wasm_profile(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    entry = tmp_path / "main.py"
    entry.write_text("print('ok')\n", encoding="utf-8")
    seen_profiles: list[str | None] = []

    def fake_build(request: BuildRequest) -> int:
        seen_profiles.append(request.wasm_profile)
        return 0

    monkeypatch.setattr(cli_build_command, "build", fake_build)
    monkeypatch.setenv("PYTHONHASHSEED", "0")
    monkeypatch.setattr(
        sys,
        "argv",
        ["molt", "build", "--target", "wasm", str(entry)],
    )

    assert entrypoint.main() == 0
    assert seen_profiles == ["auto"]


def test_build_cli_defaults_to_auto_stdlib_profile(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    entry = tmp_path / "main.py"
    entry.write_text("print('ok')\n", encoding="utf-8")
    seen_profiles: list[str | None] = []

    def fake_build(request: BuildRequest) -> int:
        seen_profiles.append(request.stdlib_profile)
        return 0

    monkeypatch.setattr(cli_build_command, "build", fake_build)
    monkeypatch.setenv("PYTHONHASHSEED", "0")
    monkeypatch.setattr(sys, "argv", ["molt", "build", str(entry)])

    assert entrypoint.main() == 0
    # The CLI hands the unresolved "auto" intent to the build; the build
    # pipeline resolves it to a runtime tier from the import graph.
    assert seen_profiles == [cli_config_resolution.AUTO_STDLIB_PROFILE]


def test_build_cli_keeps_deploy_stdlib_profile_auto_intent(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    entry = tmp_path / "main.py"
    entry.write_text("print('ok')\n", encoding="utf-8")
    seen_profiles: list[str | None] = []

    def fake_build(request: BuildRequest) -> int:
        seen_profiles.append(request.stdlib_profile)
        return 0

    monkeypatch.setattr(cli_build_command, "build", fake_build)
    monkeypatch.setenv("PYTHONHASHSEED", "0")

    for profile in ("browser", "cloudflare", "fastly", "wasi"):
        monkeypatch.setattr(
            sys,
            "argv",
            ["molt", "build", "--target", "wasm", "--profile", profile, str(entry)],
        )
        assert entrypoint.main() == 0

    assert seen_profiles == [
        cli_config_resolution.AUTO_STDLIB_PROFILE,
        cli_config_resolution.AUTO_STDLIB_PROFILE,
        cli_config_resolution.AUTO_STDLIB_PROFILE,
        cli_config_resolution.AUTO_STDLIB_PROFILE,
    ]


def _fix_wrapper_build_driver(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr(
        cli_wrapper_build, "_build_driver", lambda: (sys.executable, "-m", "molt.cli")
    )


def test_build_scopes_pipeline_env_updates(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    entry = tmp_path / "main.py"
    entry.write_text("print('ok')\n", encoding="utf-8")
    cleared_keys = {
        "MOLT_AUDIT_ENABLED",
        "MOLT_AUDIT_SINK",
        "MOLT_AUDIT_OUTPUT",
        "MOLT_IO_MODE",
        "MOLT_PORTABLE",
    }
    for key in cleared_keys:
        monkeypatch.delenv(key, raising=False)
    monkeypatch.setenv("MOLT_STDLIB_PROFILE", "micro")
    monkeypatch.setenv("MOLT_WASM_PROFILE", "pure")

    rc = cli_build_command.build(
        BuildRequest(
            file_path=str(entry),
            module="demo.main",
            target=admit_target("wasm"),
            portable=True,
            split_runtime=True,
            wasm_profile="full",
            stdlib_profile="full",
            audit_log="jsonl:stderr",
            io_mode="virtual",
            json_output=True,
        )
    )

    assert rc != 0
    assert os.environ["MOLT_STDLIB_PROFILE"] == "micro"
    assert os.environ["MOLT_WASM_PROFILE"] == "pure"
    assert all(key not in os.environ for key in cleared_keys)


def test_run_script_uses_build_resolved_entry_for_package_override_file(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    project = tmp_path / "project"
    pkg_dir = project / "pkg"
    pkg_dir.mkdir(parents=True)
    (project / "pyproject.toml").write_text(
        '[project]\nname = "demo"\nversion = "0.1.0"\n', encoding="utf-8"
    )
    entry = pkg_dir / "__main__.py"
    entry.write_text('__package__ = "pkg"\nprint("ok")\n', encoding="utf-8")
    output_binary = tmp_path / "bin" / "pkg_molt"
    output_binary.parent.mkdir(parents=True)
    output_binary.write_text("", encoding="utf-8")
    payload = cli_output.json_payload(
        "build",
        "ok",
        data={
            "output": str(output_binary),
            "consumer_output": str(output_binary),
            "build_products": reported_launch_products(output_binary),
        },
    )

    run_cmds: list[list[str]] = []

    def fake_run_completed_command(
        cmd: list[str], **kwargs: object
    ) -> subprocess.CompletedProcess[str]:
        del kwargs
        return subprocess.CompletedProcess(cmd, 0, json.dumps(payload), "")

    def fake_run_command(cmd: list[str], **kwargs: object) -> _TimedResult:
        del kwargs
        run_cmds.append(list(cmd))
        return _TimedResult(0, "", "", 0.0)

    monkeypatch.setattr(cli_commands, "_find_project_root", lambda start: project)
    monkeypatch.setattr(cli_commands, "compiler_source_root", lambda: ROOT)
    _fix_wrapper_build_driver(monkeypatch)
    monkeypatch.setattr(
        cli_wrapper_build, "_run_completed_command", fake_run_completed_command
    )
    # molt run starts every built program through one timed run.
    monkeypatch.setattr(cli_commands, "_run_command_timed", fake_run_command)

    rc = cli_commands.run_script(
        str(entry),
        None,
        [],
        json_output=False,
    )

    assert rc == 0
    assert run_cmds
    assert Path(run_cmds[0][0]).name == "pkg_molt"


@pytest.mark.parametrize("competing_publication", [False, True])
def test_run_script_uses_build_json_output_for_binary_path(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
    competing_publication: bool,
) -> None:
    project = tmp_path / "project"
    project.mkdir()
    entry = project / "demo.py"
    entry.write_text("print('ok')\n", encoding="utf-8")
    (project / "pyproject.toml").write_text(
        '[project]\nname = "demo"\nversion = "0.1.0"\n', encoding="utf-8"
    )
    consumer_output = tmp_path / "dist" / "custom_binary"
    consumer_output.parent.mkdir(parents=True)
    consumer_output.write_text("", encoding="utf-8")
    payload = cli_output.json_payload(
        "build",
        "ok",
        data={
            "output": str(consumer_output),
            "consumer_output": str(consumer_output),
            "build_products": reported_launch_products(consumer_output),
        },
    )
    build_cmds: list[list[str]] = []
    run_cmds: list[list[str]] = []

    def fake_run_completed_command(
        cmd: list[str], **kwargs: object
    ) -> subprocess.CompletedProcess[str]:
        del kwargs
        build_cmds.append(list(cmd))
        if competing_publication:
            replacement = consumer_output.with_name("replacement")
            replacement.write_bytes(b"another successful build")
            replacement.replace(consumer_output)
        return subprocess.CompletedProcess(cmd, 0, json.dumps(payload), "")

    def fake_run_command(cmd: list[str], **kwargs: object) -> _TimedResult:
        del kwargs
        run_cmds.append(list(cmd))
        return _TimedResult(0, "", "", 0.0)

    monkeypatch.setattr(cli_commands, "_find_project_root", lambda start: project)
    monkeypatch.setattr(cli_commands, "compiler_source_root", lambda: ROOT)
    _fix_wrapper_build_driver(monkeypatch)
    monkeypatch.setattr(
        cli_wrapper_build, "_run_completed_command", fake_run_completed_command
    )
    # molt run starts every built program through one timed run.
    monkeypatch.setattr(cli_commands, "_run_command_timed", fake_run_command)

    rc = cli_commands.run_script(
        str(entry),
        None,
        [],
        json_output=False,
    )

    assert build_cmds == [
        [
            sys.executable,
            "-m",
            "molt.cli",
            "build",
            "--json",
            str(entry),
        ]
    ]
    if competing_publication:
        assert rc != 0
        assert run_cmds == []
        assert "Build product changed after publication" in capsys.readouterr().err
    else:
        assert rc == 0
        assert run_cmds == [[str(consumer_output)]]


def test_run_script_replays_build_messages_and_warnings_in_non_json_mode(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    project = tmp_path / "project"
    project.mkdir()
    entry = project / "demo.py"
    entry.write_text("print('ok')\n", encoding="utf-8")
    (project / "pyproject.toml").write_text(
        '[project]\nname = "demo"\nversion = "0.1.0"\n', encoding="utf-8"
    )
    consumer_output = tmp_path / "dist" / "custom_binary"
    consumer_output.parent.mkdir(parents=True)
    consumer_output.write_text("", encoding="utf-8")
    payload = cli_output.json_payload(
        "build",
        "ok",
        data={
            "output": str(consumer_output),
            "consumer_output": str(consumer_output),
            "build_products": reported_launch_products(consumer_output),
            "messages": [f"Successfully built {consumer_output}"],
            "stdout": "linker note\n",
            "compile_diagnostics": {"total_sec": 0.125, "module_count": 1},
        },
        warnings=["cache reused"],
    )

    def fake_run_completed_command(
        cmd: list[str], **kwargs: object
    ) -> subprocess.CompletedProcess[str]:
        del kwargs
        return subprocess.CompletedProcess(cmd, 0, json.dumps(payload), "")

    monkeypatch.setattr(cli_commands, "_find_project_root", lambda start: project)
    monkeypatch.setattr(cli_commands, "compiler_source_root", lambda: ROOT)
    _fix_wrapper_build_driver(monkeypatch)
    monkeypatch.setattr(
        cli_wrapper_build, "_run_completed_command", fake_run_completed_command
    )
    monkeypatch.setattr(
        cli_commands,
        "_run_command_timed",
        lambda cmd, **kwargs: _TimedResult(0, "", "", 0.0),
    )

    rc = cli_commands.run_script(
        str(entry),
        None,
        [],
        json_output=False,
    )

    assert rc == 0
    captured = capsys.readouterr()
    assert f"Successfully built {consumer_output}" in captured.err
    assert "Warning: cache reused" in captured.err
    assert "Build diagnostics:" in captured.err
    # Standard output belongs to the program that runs.
    assert "linker note" in captured.err
    assert captured.out == ""


def test_run_script_surfaces_nested_build_error_detail_in_non_json_mode(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    project = tmp_path / "project"
    project.mkdir()
    entry = project / "demo.py"
    entry.write_text("print('ok')\n", encoding="utf-8")
    (project / "pyproject.toml").write_text(
        '[project]\nname = "demo"\nversion = "0.1.0"\n', encoding="utf-8"
    )
    payload = cli_output.json_payload(
        "build",
        "error",
        data={
            "stderr": "ld: unresolved symbol",
            "stdout": "backend retry log",
        },
        errors=["Linking failed"],
    )

    def fake_run_completed_command(
        cmd: list[str], **kwargs: object
    ) -> subprocess.CompletedProcess[str]:
        del kwargs
        return subprocess.CompletedProcess(cmd, 1, json.dumps(payload), "")

    monkeypatch.setattr(cli_commands, "_find_project_root", lambda start: project)
    monkeypatch.setattr(cli_commands, "compiler_source_root", lambda: ROOT)
    _fix_wrapper_build_driver(monkeypatch)
    monkeypatch.setattr(
        cli_wrapper_build, "_run_completed_command", fake_run_completed_command
    )

    rc = cli_commands.run_script(
        str(entry),
        None,
        [],
        json_output=False,
    )

    assert rc == 1
    captured = capsys.readouterr()
    assert "Linking failed" in captured.err
    assert "ld: unresolved symbol" in captured.err
    assert "backend retry log" in captured.err


@pytest.mark.parametrize("split_runtime", [False, True])
def test_run_script_cross_wasm_honors_build_json_output(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    split_runtime: bool,
) -> None:
    project = tmp_path / "project"
    project.mkdir()
    entry = project / "demo.py"
    entry.write_text("print('ok')\n", encoding="utf-8")
    (project / "pyproject.toml").write_text(
        '[project]\nname = "demo"\nversion = "0.1.0"\n', encoding="utf-8"
    )
    out_dir = tmp_path / "out"
    out_dir.mkdir()
    output_wasm = out_dir / "output.wasm"
    application = out_dir / ("app.wasm" if split_runtime else "output_linked.wasm")
    runtime = out_dir / "molt_runtime.wasm"
    manifest = out_dir / "manifest.json"
    wasm_bytes = _wasm_exporting_i64_unary_symbol("molt_main")
    output_wasm.write_bytes(wasm_bytes)

    def module_descriptor(path: Path) -> dict[str, object]:
        path.write_bytes(wasm_bytes)
        return {
            "path": path.name,
            "size": len(wasm_bytes),
            "sha256": hashlib.sha256(wasm_bytes).hexdigest(),
        }

    module = "app" if split_runtime else "linked"
    modules = {module: module_descriptor(application)}
    artifacts = {"wasm": str(output_wasm), "manifest": str(manifest)}
    if split_runtime:
        modules["runtime"] = module_descriptor(runtime)
        artifacts.update(app_wasm=str(application), runtime_wasm=str(runtime))
    else:
        artifacts["linked_wasm"] = str(application)
    manifest_payload = {
        "version": WASM_EXECUTION_MANIFEST_VERSION,
        "launch": wasm_execution_launch(),
        "mode": "split-runtime" if split_runtime else "linked",
        "modules": modules,
    }
    manifest.write_text(json.dumps(manifest_payload), encoding="utf-8")
    payload = cli_output.json_payload(
        "build",
        "ok",
        data={
            "output": str(output_wasm),
            "consumer_output": str(application),
            "artifacts": artifacts,
            "build_products": reported_launch_products(
                application, {role: Path(value) for role, value in artifacts.items()}
            ),
        },
    )
    seen_cmds: list[list[str]] = []
    pythonpath_root = tmp_path / "pythonpath"
    pythonpath_root.mkdir()

    def fake_run_completed_command(
        cmd: list[str], **kwargs: object
    ) -> subprocess.CompletedProcess[str]:
        seen_cmds.append(list(cmd))
        if cmd[:4] == [sys.executable, "-m", "molt.cli", "build"]:
            env = cast(ProcessEnvironment, kwargs["env"])
            assert env["PYTHONPATH"].split(os.pathsep) == [
                str(pythonpath_root),
                str(ROOT / "src"),
            ]
            return subprocess.CompletedProcess(cmd, 0, json.dumps(payload), "")
        # The Node process itself is outside this wrapper contract. Check
        # that its input is the same byte-bound manifest returned by the build.
        assert cmd[2:4] == [
            "--manifest-sha256",
            hashlib.sha256(manifest.read_bytes()).hexdigest(),
        ]
        assert Path(cmd[4]) == manifest
        selected = json.loads(Path(cmd[4]).read_text(encoding="utf-8"))
        assert selected == manifest_payload
        for member in selected["modules"].values():
            content = (manifest.parent / member["path"]).read_bytes()
            assert len(content) == member["size"]
            assert hashlib.sha256(content).hexdigest() == member["sha256"]
        return subprocess.CompletedProcess(cmd, 0, "", "")

    monkeypatch.setattr(cli_commands, "_find_project_root", lambda start: project)
    monkeypatch.setattr(cli_commands, "compiler_source_root", lambda: ROOT)
    _fix_wrapper_build_driver(monkeypatch)
    monkeypatch.setattr(
        cli_wrapper_build, "_run_completed_command", fake_run_completed_command
    )
    monkeypatch.setattr(
        cli_process_execution, "_run_completed_command", fake_run_completed_command
    )
    node_path = tmp_path / "node runtime"
    monkeypatch.setattr(
        cli_commands,
        "resolve_node_runtime",
        lambda **kwargs: NodeRuntime(node_path, "24.0.0", 24),
    )
    monkeypatch.setenv("PYTHONPATH", str(pythonpath_root))

    selection = ["--split-runtime"] if split_runtime else []
    rc = cli_commands._run_script_cross(
        admit_target("wasm"),
        str(entry),
        None,
        ["--sample", "value"],
        build_args=["--respect-pythonpath", "--out-dir", str(out_dir), *selection],
        json_output=False,
    )

    assert rc == 0
    link_flags = (
        ["--no-linked", "--no-require-linked"]
        if split_runtime
        else ["--linked", "--require-linked"]
    )
    assert seen_cmds[0] == [
        sys.executable,
        "-m",
        "molt.cli",
        "build",
        "--json",
        "--target",
        "wasm",
        "--respect-pythonpath",
        "--out-dir",
        str(out_dir),
        *selection,
        *link_flags,
        str(entry),
    ]
    assert seen_cmds[1] == [
        str(node_path),
        str(ROOT / "wasm" / "run_wasm.js"),
        "--manifest-sha256",
        hashlib.sha256(manifest.read_bytes()).hexdigest(),
        str(manifest),
        "--sample",
        "value",
    ]


@pytest.mark.parametrize(
    "build_args",
    [
        ["--no-linked"],
        ["--no-require-linked"],
        ["--split-runtime", "--require-linked"],
        ["--target", "native"],
        ["--target=wasm-freestanding"],
    ],
)
def test_wasm_run_rejects_incompatible_build_flags(build_args: list[str]) -> None:
    with pytest.raises(ValueError, match="molt run --target wasm"):
        cli_commands._wasm_run_build_plan(build_args)


def test_wasm_run_rejects_unavailable_node_before_build(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    project = tmp_path / "project"
    project.mkdir()
    entry = project / "demo.py"
    entry.write_text("print('ok')\n", encoding="utf-8")
    (project / "pyproject.toml").write_text(
        '[project]\nname = "demo"\nversion = "0.1.0"\n', encoding="utf-8"
    )
    monkeypatch.setattr(cli_commands, "_find_project_root", lambda start: project)
    monkeypatch.setattr(cli_commands, "compiler_source_root", lambda: ROOT)

    def unavailable(**kwargs: object) -> NodeRuntime:
        raise NodeRuntimeError("MOLT_NODE_BIN is invalid")

    monkeypatch.setattr(cli_commands, "resolve_node_runtime", unavailable)
    monkeypatch.setattr(
        cli_commands,
        "_run_wrapper_build",
        lambda **kwargs: pytest.fail(
            "unavailable Node must fail before compiler build"
        ),
    )

    rc = cli_commands._run_script_cross(
        admit_target("wasm"), str(entry), None, [], json_output=False
    )

    assert rc != 0
    output = capsys.readouterr()
    assert "MOLT_NODE_BIN is invalid" in output.out + output.err


def test_deploy_cloudflare_uses_build_json_bundle_root(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    project = tmp_path / "project"
    project.mkdir()
    entry = project / "demo.py"
    entry.write_text("print('ok')\n", encoding="utf-8")
    (project / "pyproject.toml").write_text(
        '[project]\nname = "demo"\nversion = "0.1.0"\n', encoding="utf-8"
    )
    bundle_root = tmp_path / "dist" / "worker"
    bundle_root.mkdir(parents=True)
    wrangler_config = bundle_root / "wrangler.jsonc"
    wrangler_config.write_text('{"name":"demo"}\n', encoding="utf-8")
    payload = cli_output.json_payload(
        "build",
        "ok",
        data={
            "output": str(bundle_root / "app.wasm"),
            "consumer_output": str(bundle_root / "app.wasm"),
            "bundle_root": str(bundle_root),
            "artifacts": {"wrangler_config": str(wrangler_config)},
        },
    )
    seen_calls: list[tuple[list[str], Path | None]] = []

    def fake_run_completed_command(
        cmd: list[str], **kwargs: object
    ) -> subprocess.CompletedProcess[str]:
        seen_calls.append((list(cmd), cast(Path | None, kwargs.get("cwd"))))
        if cmd[:4] == [sys.executable, "-m", "molt.cli", "build"]:
            return subprocess.CompletedProcess(cmd, 0, json.dumps(payload), "")
        return subprocess.CompletedProcess(cmd, 0, "", "")

    def fake_run_command(cmd: list[str], **kwargs: object) -> int:
        seen_calls.append((list(cmd), cast(Path | None, kwargs.get("cwd"))))
        return 0

    monkeypatch.setattr(cli_commands, "_find_project_root", lambda start: project)
    monkeypatch.setattr(cli_commands, "compiler_source_root", lambda: ROOT)
    _fix_wrapper_build_driver(monkeypatch)
    monkeypatch.setattr(
        cli_wrapper_build, "_run_completed_command", fake_run_completed_command
    )
    monkeypatch.setattr(cli_commands, "_run_command", fake_run_command)
    original_which = shutil.which
    install_module_view(
        monkeypatch,
        "shutil",
        shutil,
        cli_commands,
        which=lambda name, *, path=None: (
            f"/usr/bin/{name}"
            if name == "wrangler"
            else original_which(name, path=path)
        ),
    )

    rc = cli_commands._deploy(
        "cloudflare",
        str(entry),
        None,
        None,
        None,
        None,
        "",
        False,
        [],
        False,
        False,
    )

    assert rc == 0
    assert seen_calls[0][0] == [
        sys.executable,
        "-m",
        "molt.cli",
        "build",
        "--json",
        "--target",
        "wasm",
        "--profile",
        "cloudflare",
        "--split-runtime",
        str(entry),
    ]
    assert seen_calls[1] == (
        ["/usr/bin/wrangler", "deploy", "--config", str(wrangler_config)],
        bundle_root,
    )


def test_run_script_reports_run_command_on_resolution_failure_json(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    project = tmp_path / "project"
    project.mkdir()
    (project / "pyproject.toml").write_text(
        '[project]\nname = "demo"\nversion = "0.1.0"\n', encoding="utf-8"
    )

    monkeypatch.setattr(cli_commands, "_find_project_root", lambda start: project)

    rc = cli_commands.run_script(
        None,
        "missing_module",
        [],
        json_output=True,
    )

    assert rc == 2
    payload = json.loads(capsys.readouterr().out)
    assert payload["command"] == "run"
    assert payload["errors"] == ["Entry module not found: missing_module"]


def test_run_script_cross_reports_run_command_on_resolution_failure_json(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    project = tmp_path / "project"
    project.mkdir()
    (project / "pyproject.toml").write_text(
        '[project]\nname = "demo"\nversion = "0.1.0"\n', encoding="utf-8"
    )

    monkeypatch.setattr(cli_commands, "_find_project_root", lambda start: project)

    rc = cli_commands._run_script_cross(
        admit_target("wasm"),
        None,
        "missing_module",
        [],
        json_output=True,
    )

    assert rc == 2
    payload = json.loads(capsys.readouterr().out)
    assert payload["command"] == "run"
    assert payload["errors"] == ["Entry module not found: missing_module"]


def test_deploy_reports_deploy_command_on_resolution_failure_json(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    project = tmp_path / "project"
    project.mkdir()
    (project / "pyproject.toml").write_text(
        '[project]\nname = "demo"\nversion = "0.1.0"\n', encoding="utf-8"
    )

    monkeypatch.setattr(cli_commands, "_find_project_root", lambda start: project)

    rc = cli_commands._deploy(
        "cloudflare",
        None,
        "missing_module",
        None,
        None,
        None,
        "",
        False,
        [],
        True,
        False,
    )

    assert rc == 2
    payload = json.loads(capsys.readouterr().out)
    assert payload["command"] == "deploy"
    assert payload["errors"] == ["Entry module not found: missing_module"]


def test_native_backend_compile_routes_stdlib_object_env(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    project_root = tmp_path / "project"
    project_root.mkdir()
    output_artifact = project_root / "build" / "main.a"
    backend_bin = tmp_path / "backend-bin"
    artifacts_root = tmp_path / "artifacts"
    stdlib_object_path = project_root / "build" / "main.stdlib.a"
    entry_module = "pkg.app"
    captured_envs: list[dict[str, str] | None] = []

    ambient_partition_metadata = {
        "MOLT_STDLIB_CACHE_KEY": "ambient-key",
        "MOLT_STDLIB_CACHE_MANIFEST": '{"cache_key":"ambient-key"}',
        "MOLT_STDLIB_MODULES": '["ambient_mod"]',
    }
    for key, value in ambient_partition_metadata.items():
        monkeypatch.setenv(key, value)

    def fake_run_subprocess_captured_to_tempfiles(
        cmd: list[str], **kwargs: object
    ) -> subprocess.CompletedProcess[bytes]:
        env = cast(dict[str, str] | None, kwargs.get("env"))
        captured_envs.append(env)
        assert env is not None
        assert "MOLT_STDLIB_OBJ" in env
        assert (
            cmd[cmd.index("--target-triple") + 1]
            == resolve_backend_artifact_contract(
                target=admit_target("native"), emit_mode="bin"
            ).target_triple
        )
        assert "--ir-file" in cmd
        assert kwargs.get("input") is None
        output_path = Path(cmd[cmd.index("--output") + 1])
        output_path.parent.mkdir(parents=True, exist_ok=True)
        output_path.write_bytes(
            static_archive_bytes(native_relocatable_object(symbols=("molt_main",)))
        )
        write_one_shot_origin(cmd)
        return subprocess.CompletedProcess(cmd, 0, b"", b"")

    monkeypatch.setattr(
        cli_backend_compile,
        "_run_subprocess_captured_to_tempfiles",
        fake_run_subprocess_captured_to_tempfiles,
    )

    result, error = cli_backend_compile._execute_backend_compile(
        native_runtime_codegen_binding=_native_dispatch_binding_fixture(
            tmp_path / "dispatch-runtime"
        ),
        cache=False,
        cache_path=None,
        function_cache_path=None,
        artifacts_root=artifacts_root,
        is_wasm=False,
        diagnostics_enabled=False,
        phase_starts={},
        daemon_ready=False,
        daemon_socket=None,
        project_root=project_root,
        output_artifact=output_artifact,
        cache_key=None,
        function_cache_key=None,
        cache_setup=cli_models._BackendCacheSetup(
            backend_environment={},
            artifact_contract=resolve_backend_artifact_contract(
                target=admit_target("native"), emit_mode="bin"
            ),
            cache_enabled=False,
            cache_key=None,
            function_cache_key=None,
            cache_path=None,
            function_cache_path=None,
            stdlib_object_path=stdlib_object_path,
            stdlib_object_cache_key=None,
            cache_candidates=(),
            cache_hit=False,
            cache_hit_tier=None,
        ),
        backend_daemon_slot_digest=None,
        backend_daemon_config_digest=None,
        program=BackendIrProgram({"functions": []}, CACHE_KEYS.FunctionDigests()),
        json_output=False,
        warnings=[],
        verbose=False,
        backend_bin=backend_bin,
        backend_env=dict(os.environ),
        backend_timeout=None,
        molt_root=project_root,
        backend_cargo_profile="dev-fast",
        entry_module=entry_module,
        _ensure_backend_ir_lease=lambda: BACKEND_EXECUTION._write_backend_ir_lease(
            project_root,
            BackendIrProgram({"functions": []}, CACHE_KEYS.FunctionDigests()),
            bind_input=True,
        ),
        cache_hit=False,
        backend_daemon_cached=None,
        backend_daemon_cache_tier=None,
        backend_daemon_health=None,
        codegen=CodegenSelection(),
    )

    assert error is None
    assert result is not None
    assert captured_envs and captured_envs[0] is not None
    stdlib_obj = captured_envs[0]["MOLT_STDLIB_OBJ"]
    assert stdlib_obj == str(stdlib_object_path)
    assert stdlib_obj != str(output_artifact)
    assert captured_envs[0]["MOLT_ENTRY_MODULE"] == entry_module
    assert ambient_partition_metadata.keys().isdisjoint(captured_envs[0])


def test_native_backend_compile_overrides_stale_ambient_partition_env(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    project_root = tmp_path / "project"
    project_root.mkdir()
    output_artifact = project_root / "build" / "main.a"
    backend_bin = tmp_path / "backend-bin"
    artifacts_root = tmp_path / "artifacts"
    stdlib_object_path = project_root / "build" / "main.stdlib.a"
    entry_module = "pkg.app"
    captured_envs: list[dict[str, str] | None] = []

    monkeypatch.setenv("MOLT_STDLIB_OBJ", str(tmp_path / "ambient.stdlib.o"))
    monkeypatch.setenv("MOLT_STDLIB_CACHE_KEY", "ambient-key")
    monkeypatch.setenv("MOLT_STDLIB_CACHE_MANIFEST", '{"cache_key":"ambient-key"}')
    monkeypatch.setenv("MOLT_STDLIB_MODULES", '["ambient_mod"]')
    monkeypatch.setenv("MOLT_ENTRY_MODULE", "ambient.entry")

    def fake_run_subprocess_captured_to_tempfiles(
        cmd: list[str], **kwargs: object
    ) -> subprocess.CompletedProcess[str]:
        env = cast(dict[str, str] | None, kwargs.get("env"))
        captured_envs.append(env)
        assert env is not None
        output_path = Path(cmd[cmd.index("--output") + 1])
        output_path.parent.mkdir(parents=True, exist_ok=True)
        output_path.write_bytes(
            static_archive_bytes(native_relocatable_object(symbols=("molt_main",)))
        )
        write_one_shot_origin(cmd)
        return subprocess.CompletedProcess(cmd, 0, b"", b"")

    monkeypatch.setattr(
        cli_backend_compile,
        "_run_subprocess_captured_to_tempfiles",
        fake_run_subprocess_captured_to_tempfiles,
    )

    result, error = cli_backend_compile._execute_backend_compile(
        native_runtime_codegen_binding=_native_dispatch_binding_fixture(
            tmp_path / "dispatch-runtime"
        ),
        cache=False,
        cache_path=None,
        function_cache_path=None,
        artifacts_root=artifacts_root,
        is_wasm=False,
        diagnostics_enabled=False,
        phase_starts={},
        daemon_ready=False,
        daemon_socket=None,
        project_root=project_root,
        output_artifact=output_artifact,
        cache_key=None,
        function_cache_key=None,
        cache_setup=cli_models._BackendCacheSetup(
            backend_environment={},
            artifact_contract=resolve_backend_artifact_contract(
                target=admit_target("native"), emit_mode="bin"
            ),
            cache_enabled=False,
            cache_key=None,
            function_cache_key=None,
            cache_path=None,
            function_cache_path=None,
            stdlib_object_path=stdlib_object_path,
            stdlib_object_cache_key="real-key",
            stdlib_object_manifest='{"cache_key":"real-key"}',
            cache_candidates=(),
            cache_hit=False,
            cache_hit_tier=None,
            stdlib_modules_json='["builtins","sys"]',
        ),
        backend_daemon_slot_digest=None,
        backend_daemon_config_digest=None,
        program=BackendIrProgram({"functions": []}, CACHE_KEYS.FunctionDigests()),
        json_output=False,
        warnings=[],
        verbose=False,
        backend_bin=backend_bin,
        backend_env=dict(os.environ),
        backend_timeout=None,
        molt_root=project_root,
        backend_cargo_profile="dev-fast",
        entry_module=entry_module,
        _ensure_backend_ir_lease=lambda: BACKEND_EXECUTION._write_backend_ir_lease(
            project_root,
            BackendIrProgram({"functions": []}, CACHE_KEYS.FunctionDigests()),
            bind_input=True,
        ),
        cache_hit=False,
        backend_daemon_cached=None,
        backend_daemon_cache_tier=None,
        backend_daemon_health=None,
        codegen=CodegenSelection(),
    )

    assert error is None
    assert result is not None
    assert captured_envs and captured_envs[0] is not None
    env = captured_envs[0]
    assert env["MOLT_STDLIB_OBJ"] == str(stdlib_object_path)
    assert env["MOLT_STDLIB_CACHE_KEY"] == "real-key"
    assert env["MOLT_STDLIB_CACHE_MANIFEST"] == '{"cache_key":"real-key"}'
    assert env["MOLT_STDLIB_MODULES"] == '["builtins","sys"]'
    assert env["MOLT_ENTRY_MODULE"] == entry_module


def test_native_backend_compile_clears_stale_partition_env_without_split(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    project_root = tmp_path / "project"
    project_root.mkdir()
    output_artifact = project_root / "build" / "main.o"
    backend_bin = tmp_path / "backend-bin"
    artifacts_root = tmp_path / "artifacts"
    captured_envs: list[dict[str, str] | None] = []

    monkeypatch.setenv("MOLT_STDLIB_OBJ", str(tmp_path / "ambient.stdlib.o"))
    monkeypatch.setenv("MOLT_STDLIB_CACHE_KEY", "ambient-key")
    monkeypatch.setenv("MOLT_STDLIB_CACHE_MANIFEST", '{"cache_key":"ambient-key"}')
    monkeypatch.setenv("MOLT_STDLIB_MODULES", '["ambient_mod"]')
    monkeypatch.setenv("MOLT_ENTRY_MODULE", "ambient.entry")

    def fake_run_subprocess_captured_to_tempfiles(
        cmd: list[str], **kwargs: object
    ) -> subprocess.CompletedProcess[str]:
        env = cast(dict[str, str] | None, kwargs.get("env"))
        captured_envs.append(env)
        assert env is not None
        output_path = Path(cmd[cmd.index("--output") + 1])
        output_path.parent.mkdir(parents=True, exist_ok=True)
        output_path.write_bytes(native_relocatable_object(symbols=("molt_main",)))
        write_one_shot_origin(cmd)
        return subprocess.CompletedProcess(cmd, 0, b"", b"")

    monkeypatch.setattr(
        cli_backend_compile,
        "_run_subprocess_captured_to_tempfiles",
        fake_run_subprocess_captured_to_tempfiles,
    )

    result, error = cli_backend_compile._execute_backend_compile(
        native_runtime_codegen_binding=_native_dispatch_binding_fixture(
            tmp_path / "dispatch-runtime"
        ),
        cache=False,
        cache_path=None,
        function_cache_path=None,
        artifacts_root=artifacts_root,
        is_wasm=False,
        diagnostics_enabled=False,
        phase_starts={},
        daemon_ready=False,
        daemon_socket=None,
        project_root=project_root,
        output_artifact=output_artifact,
        cache_key=None,
        function_cache_key=None,
        cache_setup=cli_models._BackendCacheSetup(
            backend_environment={},
            artifact_contract=resolve_backend_artifact_contract(
                target=admit_target("native"), emit_mode="obj"
            ),
            cache_enabled=False,
            cache_key=None,
            function_cache_key=None,
            cache_path=None,
            function_cache_path=None,
            stdlib_object_path=None,
            stdlib_object_cache_key=None,
            cache_candidates=(),
            cache_hit=False,
            cache_hit_tier=None,
            stdlib_modules_json=None,
        ),
        backend_daemon_slot_digest=None,
        backend_daemon_config_digest=None,
        program=BackendIrProgram({"functions": []}, CACHE_KEYS.FunctionDigests()),
        json_output=False,
        warnings=[],
        verbose=False,
        backend_bin=backend_bin,
        backend_env=dict(os.environ),
        backend_timeout=None,
        molt_root=project_root,
        backend_cargo_profile="dev-fast",
        entry_module="pkg.app",
        _ensure_backend_ir_lease=lambda: BACKEND_EXECUTION._write_backend_ir_lease(
            project_root,
            BackendIrProgram({"functions": []}, CACHE_KEYS.FunctionDigests()),
            bind_input=True,
        ),
        cache_hit=False,
        backend_daemon_cached=None,
        backend_daemon_cache_tier=None,
        backend_daemon_health=None,
        codegen=CodegenSelection(),
    )

    assert error is None
    assert result is not None
    assert captured_envs and captured_envs[0] is not None
    env = captured_envs[0]
    assert "MOLT_STDLIB_OBJ" not in env
    assert "MOLT_STDLIB_CACHE_KEY" not in env
    assert "MOLT_STDLIB_CACHE_MANIFEST" not in env
    assert "MOLT_STDLIB_MODULES" not in env
    assert env["MOLT_ENTRY_MODULE"] == "pkg.app"


@pytest.mark.parametrize(
    "returncode,verbose,json_output,replace_header",
    [
        (returncode, verbose, json_output, False)
        for returncode in (0, 7)
        for verbose in (False, True)
        for json_output in (False, True)
    ]
    + [(0, False, True, True)],
)
def test_backend_compile_stages_one_shot_output_into_cache(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
    returncode: int,
    verbose: bool,
    json_output: bool,
    replace_header: bool,
) -> None:
    project_root = tmp_path / "project"
    project_root.mkdir()
    artifacts_root = tmp_path / "artifacts"
    output_artifact = project_root / "dist" / "output.wasm"
    cache_path = project_root / ".molt_cache" / "cache-key.wasm"
    function_cache_path = project_root / ".molt_cache" / "fn-cache-key.wasm"
    backend_bin = tmp_path / "backend-bin"
    seen_output_paths: list[Path] = []
    artifact_bytes = _wasm_exporting_i64_unary_symbol("molt_main")
    program = BackendIrProgram({"functions": []}, CACHE_KEYS.FunctionDigests())

    def prepare_lease() -> backend_ir_transport.BackendIrLease:
        return BACKEND_EXECUTION._write_backend_ir_lease(
            project_root, program, bind_input=True
        )

    monkeypatch.setenv("MOLT_EXT_ROOT", str(artifacts_root))

    def fake_run_subprocess_captured_to_tempfiles(
        cmd: list[str], **kwargs: object
    ) -> subprocess.CompletedProcess[bytes]:
        del kwargs
        output_path = Path(cmd[cmd.index("--output") + 1])
        seen_output_paths.append(output_path)
        output_path.parent.mkdir(parents=True, exist_ok=True)
        output_path.write_bytes(artifact_bytes)
        if replace_header:
            lease = Path(cmd[cmd.index("--ir-file") + 1])
            payload = msgpack.unpackb(lease.read_bytes(), raw=False)
            payload["profile"] = {"version": "replaced"}
            lease.write_bytes(msgpack.packb(payload, use_bin_type=True))
        write_one_shot_origin(cmd)
        return subprocess.CompletedProcess(
            cmd, returncode, b"backend-stdout-marker\n", b"backend-stderr-marker\n"
        )

    monkeypatch.setattr(
        cli_backend_compile,
        "_run_subprocess_captured_to_tempfiles",
        fake_run_subprocess_captured_to_tempfiles,
    )

    result, error = cli_backend_compile._execute_backend_compile(
        cache=True,
        cache_path=cache_path,
        function_cache_path=function_cache_path,
        artifacts_root=artifacts_root,
        is_wasm=True,
        diagnostics_enabled=False,
        phase_starts={},
        daemon_ready=False,
        daemon_socket=None,
        project_root=project_root,
        output_artifact=output_artifact,
        cache_key="cache-key",
        function_cache_key="fn-cache-key",
        cache_setup=cli_models._BackendCacheSetup(
            backend_environment={},
            artifact_contract=resolve_backend_artifact_contract(
                target=admit_target("wasm"), emit_mode="wasm"
            ),
            cache_enabled=True,
            cache_key="cache-key",
            function_cache_key="fn-cache-key",
            cache_path=cache_path,
            function_cache_path=function_cache_path,
            stdlib_object_path=None,
            stdlib_object_cache_key=None,
            cache_candidates=(
                ("module", cache_path),
                ("function", function_cache_path),
            ),
            cache_hit=False,
            cache_hit_tier=None,
        ),
        backend_daemon_slot_digest=None,
        backend_daemon_config_digest=None,
        entry_module="pkg.app",
        program=program,
        json_output=json_output,
        warnings=[],
        verbose=verbose,
        backend_bin=backend_bin,
        backend_env={},
        backend_timeout=None,
        molt_root=project_root,
        backend_cargo_profile="dev-fast",
        _ensure_backend_ir_lease=prepare_lease,
        cache_hit=False,
        backend_daemon_cached=None,
        backend_daemon_cache_tier=None,
        backend_daemon_health=None,
        codegen=CodegenSelection(backend="llvm"),
        native_runtime_codegen_binding=transport_codegen_binding(
            project_root / "runtime-transport"
        ),
    )

    captured = capsys.readouterr()
    visible = int(not json_output and (verbose or returncode != 0))
    assert captured.out.count("backend-stdout-marker") == visible
    assert captured.err.count("backend-stderr-marker") == visible
    if returncode:
        assert error == returncode
        assert result is None
        assert not output_artifact.exists()
        assert not cache_path.exists()
        assert not function_cache_path.exists()
        if json_output:
            json.loads(captured.out)
            assert "backend-stderr-marker" in captured.out
        return
    if replace_header:
        assert error == 2
        assert result is None
        assert "different consumed input assembly" in captured.out
        assert not output_artifact.exists()
        assert not cache_path.exists()
        assert not function_cache_path.exists()
        return
    assert error is None
    assert result is not None
    assert seen_output_paths
    assert seen_output_paths[0] != cache_path
    assert seen_output_paths[0].parent == artifacts_root
    assert output_artifact.read_bytes() == artifact_bytes
    assert cache_path.read_bytes() == artifact_bytes
    assert function_cache_path.read_bytes() == artifact_bytes


def test_execute_backend_compile_defers_full_daemon_request_encode_until_probe_miss(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    project_root = tmp_path / "project"
    project_root.mkdir()
    artifacts_root = tmp_path / "artifacts"
    output_artifact = project_root / "build" / "main.a"
    cache_path = project_root / ".molt_cache" / "cache-key.a"
    function_cache_path = project_root / ".molt_cache" / "fn-cache-key.a"
    stdlib_object_path = project_root / "build" / "main.stdlib.a"
    request_encode_calls: list[tuple[bool, bool]] = []
    daemon_request_bytes: list[bytes | None] = []

    def fake_request_bytes(**kwargs: object) -> tuple[bytes | None, str | None]:
        request_encode_calls.append(
            (
                isinstance(kwargs["source"], ProbeJobSource),
                isinstance(kwargs["source"], LeaseJobSource),
            )
        )
        return (
            json.dumps(
                {"version": BACKEND_DAEMON_PROTOCOL_VERSION, "jobs": [{"id": "job0"}]}
            ).encode("utf-8")
            + b"\n",
            None,
        )

    def fake_compile_with_backend_daemon(
        socket_path: Path,
        **kwargs: object,
    ) -> _BackendDaemonCompileResult:
        assert socket_path == tmp_path / "daemon.sock"
        daemon_request_bytes.append(cast(bytes | None, kwargs.get("request_bytes")))
        backend_output = cast(Path, kwargs["backend_output"])
        backend_output.parent.mkdir(parents=True, exist_ok=True)
        backend_output.write_bytes(
            static_archive_bytes(native_relocatable_object(symbols=("molt_main",)))
        )
        return _BackendDaemonCompileResult(
            True,
            None,
            {"pid": 42},
            True,
            "module",
            True,
            True,
        )

    monkeypatch.setattr(
        cli_backend_compile,
        "_compile_with_backend_daemon",
        fake_compile_with_backend_daemon,
    )

    result, error = cli_backend_compile._execute_backend_compile(
        native_runtime_codegen_binding=_native_dispatch_binding_fixture(
            tmp_path / "dispatch-runtime"
        ),
        cache=True,
        cache_path=cache_path,
        function_cache_path=function_cache_path,
        artifacts_root=artifacts_root,
        is_wasm=False,
        diagnostics_enabled=False,
        phase_starts={},
        daemon_ready=True,
        daemon_socket=tmp_path / "daemon.sock",
        project_root=project_root,
        output_artifact=output_artifact,
        cache_key="cache-key",
        function_cache_key="fn-cache-key",
        cache_setup=cli_models._BackendCacheSetup(
            backend_environment={},
            artifact_contract=resolve_backend_artifact_contract(
                target=admit_target("native"), emit_mode="bin"
            ),
            cache_enabled=True,
            cache_key="cache-key",
            function_cache_key="fn-cache-key",
            cache_path=cache_path,
            function_cache_path=function_cache_path,
            stdlib_object_path=stdlib_object_path,
            stdlib_object_cache_key="stdlib-cache-key",
            cache_candidates=(
                ("module", cache_path),
                ("function", function_cache_path),
            ),
            cache_hit=False,
            cache_hit_tier=None,
        ),
        backend_daemon_slot_digest=None,
        backend_daemon_config_digest="digest123",
        entry_module="pkg.app",
        program=BackendIrProgram(
            {"functions": [{"name": "heavy"}]}, CACHE_KEYS.FunctionDigests()
        ),
        json_output=False,
        warnings=[],
        verbose=False,
        backend_bin=tmp_path / "backend-bin",
        backend_env=dict(os.environ),
        backend_timeout=None,
        molt_root=project_root,
        backend_cargo_profile="dev-fast",
        _ensure_backend_ir_lease=lambda: backend_ir_transport.BackendIrLease(
            project_root / "tmp" / "ir.msgpack"
        ),
        cache_hit=False,
        backend_daemon_cached=None,
        backend_daemon_cache_tier=None,
        backend_daemon_health=None,
        codegen=CodegenSelection(),
    )

    assert error is None
    assert result is not None
    assert request_encode_calls == []
    assert daemon_request_bytes == [None]
    assert result.backend_daemon_cached is True
    assert result.backend_daemon_cache_tier == "module"


def test_execute_backend_compile_keeps_probe_path_across_daemon_restart(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    project_root = tmp_path / "project"
    project_root.mkdir()
    artifacts_root = tmp_path / "artifacts"
    output_artifact = project_root / "build" / "main.o"
    cache_path = project_root / ".molt_cache" / "cache-key.o"
    function_cache_path = project_root / ".molt_cache" / "fn-cache-key.o"
    request_encode_calls: list[tuple[bool, bool]] = []
    daemon_request_bytes: list[bytes | None] = []
    compile_attempts = 0
    restart_calls = 0

    def fake_request_bytes(**kwargs: object) -> tuple[bytes | None, str | None]:
        request_encode_calls.append(
            (
                isinstance(kwargs["source"], ProbeJobSource),
                isinstance(kwargs["source"], LeaseJobSource),
            )
        )
        return (
            json.dumps(
                {"version": BACKEND_DAEMON_PROTOCOL_VERSION, "jobs": [{"id": "job0"}]}
            ).encode("utf-8")
            + b"\n",
            None,
        )

    def fake_compile_with_backend_daemon(
        socket_path: Path,
        **kwargs: object,
    ) -> _BackendDaemonCompileResult:
        nonlocal compile_attempts
        assert socket_path == tmp_path / "daemon.sock"
        compile_attempts += 1
        daemon_request_bytes.append(cast(bytes | None, kwargs.get("request_bytes")))
        if compile_attempts == 1:
            return _BackendDaemonCompileResult(
                False,
                "backend daemon connection failed: boom",
                None,
                None,
                None,
                True,
                False,
            )
        backend_output = cast(Path, kwargs["backend_output"])
        backend_output.parent.mkdir(parents=True, exist_ok=True)
        backend_output.write_bytes(native_relocatable_object(symbols=("molt_main",)))
        return _BackendDaemonCompileResult(
            True,
            None,
            {"pid": 42},
            True,
            "module",
            True,
            True,
        )

    def fake_start_backend_daemon(*args: object, **kwargs: object) -> bool:
        nonlocal restart_calls
        restart_calls += 1
        assert args[1] == tmp_path / "daemon.sock"
        return True

    monkeypatch.setattr(
        cli_backend_compile,
        "_compile_with_backend_daemon",
        fake_compile_with_backend_daemon,
    )
    monkeypatch.setattr(
        cli_backend_compile, "_start_backend_daemon", fake_start_backend_daemon
    )

    result, error = cli_backend_compile._execute_backend_compile(
        native_runtime_codegen_binding=_native_dispatch_binding_fixture(
            tmp_path / "dispatch-runtime"
        ),
        cache=True,
        cache_path=cache_path,
        function_cache_path=function_cache_path,
        artifacts_root=artifacts_root,
        is_wasm=False,
        diagnostics_enabled=False,
        phase_starts={},
        daemon_ready=True,
        daemon_socket=tmp_path / "daemon.sock",
        project_root=project_root,
        output_artifact=output_artifact,
        cache_key="cache-key",
        function_cache_key="fn-cache-key",
        cache_setup=cli_models._BackendCacheSetup(
            backend_environment={},
            artifact_contract=resolve_backend_artifact_contract(
                target=admit_target("native"), emit_mode="obj"
            ),
            cache_enabled=True,
            cache_key="cache-key",
            function_cache_key="fn-cache-key",
            cache_path=cache_path,
            function_cache_path=function_cache_path,
            stdlib_object_path=None,
            stdlib_object_cache_key=None,
            cache_candidates=(
                ("module", cache_path),
                ("function", function_cache_path),
            ),
            cache_hit=False,
            cache_hit_tier=None,
        ),
        backend_daemon_slot_digest=None,
        backend_daemon_config_digest="digest123",
        entry_module="pkg.app",
        program=BackendIrProgram(
            {"functions": [{"name": "heavy"}]}, CACHE_KEYS.FunctionDigests()
        ),
        json_output=False,
        warnings=[],
        verbose=False,
        backend_bin=tmp_path / "backend-bin",
        backend_env=dict(os.environ),
        backend_timeout=None,
        molt_root=project_root,
        backend_cargo_profile="dev-fast",
        _ensure_backend_ir_lease=lambda: backend_ir_transport.BackendIrLease(
            project_root / "tmp" / "ir.msgpack"
        ),
        cache_hit=False,
        backend_daemon_cached=None,
        backend_daemon_cache_tier=None,
        backend_daemon_health=None,
        codegen=CodegenSelection(),
    )

    assert error is None
    assert result is not None
    assert compile_attempts == 2
    assert restart_calls == 1
    assert request_encode_calls == []
    assert daemon_request_bytes == [None, None]
    assert result.backend_daemon_cached is True
    assert result.backend_daemon_cache_tier == "module"


def test_execute_backend_compile_does_not_retry_after_full_daemon_request(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    project_root = tmp_path / "project"
    project_root.mkdir()
    artifacts_root = tmp_path / "artifacts"
    output_artifact = project_root / "build" / "main.o"
    compile_attempts = 0
    restart_calls = 0
    one_shot_calls = 0

    def fake_compile_with_backend_daemon(
        socket_path: Path,
        **kwargs: object,
    ) -> _BackendDaemonCompileResult:
        nonlocal compile_attempts
        assert socket_path == tmp_path / "daemon.sock"
        program = cast(BackendIrProgram, kwargs["program"])
        assert program.digests == (
            BackendIrProgram(
                {"functions": [{"name": "heavy"}]}, CACHE_KEYS.FunctionDigests()
            ).digests
        )
        compile_attempts += 1
        return _BackendDaemonCompileResult(
            False,
            "backend daemon connection failed: timed out",
            {"pid": 42},
            None,
            None,
            True,
            False,
            True,
        )

    def fake_start_backend_daemon(*args: object, **kwargs: object) -> bool:
        nonlocal restart_calls
        del args, kwargs
        restart_calls += 1
        return True

    def fake_run_subprocess_captured_to_tempfiles(
        cmd: list[str], **kwargs: object
    ) -> subprocess.CompletedProcess[bytes]:
        nonlocal one_shot_calls
        del cmd, kwargs
        one_shot_calls += 1
        return subprocess.CompletedProcess([], 0, b"", b"")

    monkeypatch.setattr(
        cli_backend_compile,
        "_compile_with_backend_daemon",
        fake_compile_with_backend_daemon,
    )
    monkeypatch.setattr(
        cli_backend_compile, "_start_backend_daemon", fake_start_backend_daemon
    )
    monkeypatch.setattr(
        cli_backend_compile,
        "_run_subprocess_captured_to_tempfiles",
        fake_run_subprocess_captured_to_tempfiles,
    )

    result, error = cli_backend_compile._execute_backend_compile(
        native_runtime_codegen_binding=_native_dispatch_binding_fixture(
            tmp_path / "dispatch-runtime"
        ),
        cache=False,
        cache_path=None,
        function_cache_path=None,
        artifacts_root=artifacts_root,
        is_wasm=False,
        diagnostics_enabled=False,
        phase_starts={},
        daemon_ready=True,
        daemon_socket=tmp_path / "daemon.sock",
        project_root=project_root,
        output_artifact=output_artifact,
        cache_key=None,
        function_cache_key=None,
        cache_setup=cli_models._BackendCacheSetup(
            backend_environment={},
            artifact_contract=resolve_backend_artifact_contract(
                target=admit_target("native"), emit_mode="obj"
            ),
            cache_enabled=False,
            cache_key=None,
            function_cache_key=None,
            cache_path=None,
            function_cache_path=None,
            stdlib_object_path=None,
            stdlib_object_cache_key=None,
            cache_candidates=(),
            cache_hit=False,
            cache_hit_tier=None,
        ),
        backend_daemon_slot_digest=None,
        backend_daemon_config_digest="digest123",
        entry_module="pkg.app",
        program=BackendIrProgram(
            {"functions": [{"name": "heavy"}]}, CACHE_KEYS.FunctionDigests()
        ),
        json_output=True,
        warnings=[],
        verbose=False,
        backend_bin=tmp_path / "backend-bin",
        backend_env=dict(os.environ),
        backend_timeout=None,
        molt_root=project_root,
        backend_cargo_profile="dev-fast",
        _ensure_backend_ir_lease=lambda: backend_ir_transport.BackendIrLease(
            project_root / "tmp" / "ir.msgpack"
        ),
        cache_hit=False,
        backend_daemon_cached=None,
        backend_daemon_cache_tier=None,
        backend_daemon_health=None,
        codegen=CodegenSelection(),
    )

    assert result is None
    assert error == 2
    payload = json.loads(capsys.readouterr().out)
    assert payload["errors"] == [
        "Backend daemon compile failed: backend daemon connection failed: timed out"
    ]
    assert compile_attempts == 1
    assert restart_calls == 0
    assert one_shot_calls == 0


def test_execute_backend_compile_fails_closed_after_daemon_failure(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    project_root = tmp_path / "project"
    project_root.mkdir()
    artifacts_root = tmp_path / "artifacts"
    output_artifact = project_root / "build" / "main.o"
    one_shot_calls = 0

    def fake_compile_with_backend_daemon(
        socket_path: Path,
        **kwargs: object,
    ) -> _BackendDaemonCompileResult:
        assert socket_path == tmp_path / "daemon.sock"
        return _BackendDaemonCompileResult(
            False,
            "backend daemon compile request failed: rss limit exceeded",
            {"pid": 42},
            None,
            None,
            True,
            False,
        )

    def fake_run_subprocess_captured_to_tempfiles(
        cmd: list[str], **kwargs: object
    ) -> subprocess.CompletedProcess[bytes]:
        nonlocal one_shot_calls
        del cmd, kwargs
        one_shot_calls += 1
        return subprocess.CompletedProcess([], 0, b"", b"")

    monkeypatch.setattr(
        cli_backend_compile,
        "_compile_with_backend_daemon",
        fake_compile_with_backend_daemon,
    )
    monkeypatch.setattr(
        cli_backend_compile,
        "_run_subprocess_captured_to_tempfiles",
        fake_run_subprocess_captured_to_tempfiles,
    )

    result, error = cli_backend_compile._execute_backend_compile(
        native_runtime_codegen_binding=_native_dispatch_binding_fixture(
            tmp_path / "dispatch-runtime"
        ),
        cache=False,
        cache_path=None,
        function_cache_path=None,
        artifacts_root=artifacts_root,
        is_wasm=False,
        diagnostics_enabled=False,
        phase_starts={},
        daemon_ready=True,
        daemon_socket=tmp_path / "daemon.sock",
        project_root=project_root,
        output_artifact=output_artifact,
        cache_key=None,
        function_cache_key=None,
        cache_setup=cli_models._BackendCacheSetup(
            backend_environment={},
            artifact_contract=resolve_backend_artifact_contract(
                target=admit_target("native"), emit_mode="obj"
            ),
            cache_enabled=False,
            cache_key=None,
            function_cache_key=None,
            cache_path=None,
            function_cache_path=None,
            stdlib_object_path=None,
            stdlib_object_cache_key=None,
            cache_candidates=(),
            cache_hit=False,
            cache_hit_tier=None,
        ),
        backend_daemon_slot_digest=None,
        backend_daemon_config_digest="digest123",
        entry_module="pkg.app",
        program=BackendIrProgram(
            {"functions": [{"name": "heavy"}]}, CACHE_KEYS.FunctionDigests()
        ),
        json_output=True,
        warnings=[],
        verbose=False,
        backend_bin=tmp_path / "backend-bin",
        backend_env=dict(os.environ),
        backend_timeout=None,
        molt_root=project_root,
        backend_cargo_profile="dev-fast",
        _ensure_backend_ir_lease=lambda: backend_ir_transport.BackendIrLease(
            project_root / "tmp" / "ir.msgpack"
        ),
        cache_hit=False,
        backend_daemon_cached=None,
        backend_daemon_cache_tier=None,
        backend_daemon_health=None,
        codegen=CodegenSelection(),
    )

    assert result is None
    assert error == 2
    payload = json.loads(capsys.readouterr().out)
    assert payload["status"] == "error"
    assert payload["errors"] == [
        "Backend daemon compile failed: backend daemon compile request failed: rss limit exceeded"
    ]
    assert one_shot_calls == 0


def test_execute_backend_compile_verbose_prints_only_fresh_daemon_log(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    project_root = tmp_path / "project"
    project_root.mkdir()
    artifacts_root = tmp_path / "artifacts"
    output_artifact = project_root / "build" / "main.o"
    log_path = tmp_path / "daemon.log"
    log_path.write_text("old stdlib compile line\n", encoding="utf-8")

    monkeypatch.setattr(
        cli_backend_compile,
        "_backend_daemon_log_path",
        lambda *args, **kwargs: log_path,
    )

    def fake_compile_with_backend_daemon(
        socket_path: Path,
        **kwargs: object,
    ) -> _BackendDaemonCompileResult:
        assert socket_path == tmp_path / "daemon.sock"
        with log_path.open("a", encoding="utf-8") as handle:
            handle.write("fresh incremental compile line\n")
        backend_output = cast(Path, kwargs["backend_output"])
        backend_output.parent.mkdir(parents=True, exist_ok=True)
        backend_output.write_bytes(native_relocatable_object(symbols=("molt_main",)))
        return _BackendDaemonCompileResult(
            True,
            None,
            {"pid": 42},
            False,
            None,
            True,
            True,
        )

    monkeypatch.setattr(
        cli_backend_compile,
        "_compile_with_backend_daemon",
        fake_compile_with_backend_daemon,
    )

    result, error = cli_backend_compile._execute_backend_compile(
        native_runtime_codegen_binding=_native_dispatch_binding_fixture(
            tmp_path / "dispatch-runtime"
        ),
        cache=False,
        cache_path=None,
        function_cache_path=None,
        artifacts_root=artifacts_root,
        is_wasm=False,
        diagnostics_enabled=False,
        phase_starts={},
        daemon_ready=True,
        daemon_socket=tmp_path / "daemon.sock",
        project_root=project_root,
        output_artifact=output_artifact,
        cache_key=None,
        function_cache_key=None,
        cache_setup=cli_models._BackendCacheSetup(
            backend_environment={},
            artifact_contract=resolve_backend_artifact_contract(
                target=admit_target("native"), emit_mode="obj"
            ),
            cache_enabled=False,
            cache_key=None,
            function_cache_key=None,
            cache_path=None,
            function_cache_path=None,
            stdlib_object_path=None,
            stdlib_object_cache_key=None,
            cache_candidates=(),
            cache_hit=False,
            cache_hit_tier=None,
        ),
        backend_daemon_slot_digest=None,
        backend_daemon_config_digest="digest123",
        entry_module="pkg.app",
        program=BackendIrProgram(
            {"functions": [{"name": "changed"}]}, CACHE_KEYS.FunctionDigests()
        ),
        json_output=False,
        warnings=[],
        verbose=True,
        backend_bin=tmp_path / "backend-bin",
        backend_env=dict(os.environ),
        backend_timeout=None,
        molt_root=project_root,
        backend_cargo_profile="dev-fast",
        _ensure_backend_ir_lease=lambda: backend_ir_transport.BackendIrLease(
            project_root / "tmp" / "ir.msgpack"
        ),
        cache_hit=False,
        backend_daemon_cached=None,
        backend_daemon_cache_tier=None,
        backend_daemon_health=None,
        codegen=CodegenSelection(),
    )

    assert error is None
    assert result is not None
    stderr = capsys.readouterr().err
    assert "fresh incremental compile line" in stderr
    assert "old stdlib compile line" not in stderr


def test_execute_backend_compile_rejects_unsynced_daemon_output_skip(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    project_root = tmp_path / "project"
    project_root.mkdir()
    artifacts_root = tmp_path / "artifacts"
    output_artifact = project_root / "build" / "main.o"
    output_artifact.parent.mkdir(parents=True, exist_ok=True)
    output_artifact.write_bytes(native_relocatable_object(symbols=("stale_main",)))

    monkeypatch.setattr(
        cli_backend_compile,
        "_compile_with_backend_daemon",
        lambda socket_path, **kwargs: _BackendDaemonCompileResult(
            True,
            None,
            {"pid": 42},
            False,
            "module",
            False,
            False,
        ),
    )

    result, error = cli_backend_compile._execute_backend_compile(
        native_runtime_codegen_binding=_native_dispatch_binding_fixture(
            tmp_path / "dispatch-runtime"
        ),
        cache=True,
        cache_path=project_root / ".molt_cache" / "cache-key.o",
        function_cache_path=None,
        artifacts_root=artifacts_root,
        is_wasm=False,
        diagnostics_enabled=False,
        phase_starts={},
        daemon_ready=True,
        daemon_socket=tmp_path / "daemon.sock",
        project_root=project_root,
        output_artifact=output_artifact,
        cache_key="cache-key",
        function_cache_key=None,
        cache_setup=cli_models._BackendCacheSetup(
            backend_environment={},
            artifact_contract=resolve_backend_artifact_contract(
                target=admit_target("native"), emit_mode="obj"
            ),
            cache_enabled=True,
            cache_key="cache-key",
            function_cache_key=None,
            cache_path=project_root / ".molt_cache" / "cache-key.o",
            function_cache_path=None,
            stdlib_object_path=None,
            stdlib_object_cache_key=None,
            cache_candidates=(
                ("module", project_root / ".molt_cache" / "cache-key.o"),
            ),
            cache_hit=False,
            cache_hit_tier=None,
        ),
        backend_daemon_slot_digest=None,
        backend_daemon_config_digest="digest123",
        entry_module="pkg.app",
        program=BackendIrProgram(
            {"functions": [{"name": "heavy"}]}, CACHE_KEYS.FunctionDigests()
        ),
        json_output=True,
        warnings=[],
        verbose=False,
        backend_bin=tmp_path / "backend-bin",
        backend_env=dict(os.environ),
        backend_timeout=None,
        molt_root=project_root,
        backend_cargo_profile="dev-fast",
        _ensure_backend_ir_lease=lambda: backend_ir_transport.BackendIrLease(
            project_root / "tmp" / "ir.msgpack"
        ),
        cache_hit=False,
        backend_daemon_cached=None,
        backend_daemon_cache_tier=None,
        backend_daemon_health=None,
        codegen=CodegenSelection(),
    )

    assert result is None
    assert error == 2
    captured = capsys.readouterr()
    assert "skipped output write without a synced-artifact contract" in captured.out


@pytest.mark.parametrize("emit_mode", ["bin", "obj"])
@pytest.mark.parametrize("shared_stdlib", [False, True])
def test_backend_daemon_compile_request_partition_env_obeys_artifact_contract(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    emit_mode: str,
    shared_stdlib: bool,
) -> None:
    # The explicit contract, not the filename suffix, determines output kind.
    backend_output = tmp_path / "output.o"
    stdlib_object_path = tmp_path / "build" / "main.stdlib.o"
    partition_env = {
        "MOLT_STDLIB_OBJ": str(stdlib_object_path),
        "MOLT_STDLIB_CACHE_KEY": "stdlib-cache-key",
        "MOLT_STDLIB_CACHE_MANIFEST": '{"cache_key":"stdlib-cache-key"}',
        "MOLT_STDLIB_MODULES": (
            '["importlib","importlib_machinery","importlib_util","sys"]'
        ),
    }
    for key in partition_env:
        monkeypatch.setenv(key, "stale-ambient-value")
    monkeypatch.setenv("MOLT_ENTRY_MODULE", "ambient.entry")
    request_bytes, error = BACKEND_EXECUTION._backend_daemon_compile_request_bytes(
        source=LeaseJobSource(ir_path=str(Path("backend-ir.msgpack"))),
        backend_output=backend_output,
        artifact_contract=resolve_backend_artifact_contract(
            target=admit_target("native"), emit_mode=emit_mode
        ),
        cache_key="module-cache",
        function_cache_key="function-cache",
        config_digest="digest123",
        skip_module_output_if_synced=False,
        skip_function_output_if_synced=False,
        entry_module="pkg.app",
        stdlib_object_path=stdlib_object_path if shared_stdlib else None,
        stdlib_object_cache_key=(
            partition_env["MOLT_STDLIB_CACHE_KEY"] if shared_stdlib else None
        ),
        stdlib_object_manifest=(
            partition_env["MOLT_STDLIB_CACHE_MANIFEST"] if shared_stdlib else None
        ),
        stdlib_modules_json=(
            partition_env["MOLT_STDLIB_MODULES"] if shared_stdlib else None
        ),
        native_runtime_codegen_binding=transport_codegen_binding(
            tmp_path / "runtime-transport"
        ),
        request_environment=os.environ,
    )

    if emit_mode == "obj" and shared_stdlib:
        assert request_bytes is None
        assert error == (
            "Shared stdlib extraction requires native archive or wasm32 application output"
        )
        return

    assert error is None
    assert request_bytes is not None
    payload = json.loads(request_bytes)
    assert payload["jobs"][0]["native_output_kind"] == (
        "archive" if emit_mode == "bin" else "object"
    )
    env = payload["env"]
    assert env["MOLT_ENTRY_MODULE"] == "pkg.app"
    if shared_stdlib:
        assert {key: env[key] for key in partition_env} == partition_env
    else:
        assert partition_env.keys().isdisjoint(env)


def test_backend_daemon_compile_request_can_use_path_backed_ir_lease(
    tmp_path: Path,
) -> None:
    backend_output = tmp_path / "output.o"
    ir_path = tmp_path / "backend-ir.msgpack"
    ir_path.write_bytes(
        msgpack.packb(
            {"function_bodies": [], "function_digests": b""}, use_bin_type=True
        )
    )

    request_bytes, error = BACKEND_EXECUTION._backend_daemon_compile_request_bytes(
        source=LeaseJobSource(ir_path=str(ir_path)),
        backend_output=backend_output,
        artifact_contract=resolve_backend_artifact_contract(
            target=admit_target("native"), emit_mode="obj"
        ),
        cache_key="module-cache",
        function_cache_key="function-cache",
        config_digest="digest123",
        skip_module_output_if_synced=False,
        skip_function_output_if_synced=False,
        native_runtime_codegen_binding=transport_codegen_binding(
            tmp_path / "runtime-transport"
        ),
        request_environment=os.environ,
    )

    assert error is None
    assert request_bytes is not None
    job = json.loads(request_bytes)["jobs"][0]
    assert job["source"]["ir_path"] == str(ir_path)
    assert "ir" not in job


@pytest.mark.parametrize("probe", [False, True])
def test_backend_daemon_compile_request_selects_exact_compile_or_probe_state(
    tmp_path: Path,
    probe: bool,
) -> None:
    request_bytes, error = BACKEND_EXECUTION._backend_daemon_compile_request_bytes(
        source=(
            ProbeJobSource(function_digests=("cd" * 32))
            if probe
            else LeaseJobSource(ir_path=str(tmp_path / "backend-ir.msgpack"))
        ),
        backend_output=tmp_path / "output.o",
        artifact_contract=resolve_backend_artifact_contract(
            target=admit_target("native"), emit_mode="obj"
        ),
        cache_key="module-cache",
        function_cache_key="function-cache",
        config_digest="digest123",
        skip_module_output_if_synced=False,
        skip_function_output_if_synced=False,
        native_runtime_codegen_binding=transport_codegen_binding(
            tmp_path / "runtime-transport"
        ),
        request_environment=os.environ,
    )

    assert error is None
    assert request_bytes is not None
    payload = json.loads(request_bytes)
    assert payload["version"] == BACKEND_DAEMON_PROTOCOL_VERSION
    job = payload["jobs"][0]
    assert "ir" not in job
    assert (job["source"]["kind"] == "lease") is not probe
    assert (job["source"]["kind"] == "probe") is probe
    if probe:
        assert job["source"]["kind"] == "probe"
        assert job["source"]["function_digests"] == "cd" * 32
    else:
        assert job["source"]["ir_path"] == str(tmp_path / "backend-ir.msgpack")
        assert "function_digests" not in job


def test_backend_daemon_compile_request_includes_batch_op_budget_env(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    backend_output = tmp_path / "output.a"
    monkeypatch.setenv("MOLT_BACKEND_BATCH_OP_BUDGET", "16384")

    request_bytes, error = BACKEND_EXECUTION._backend_daemon_compile_request_bytes(
        source=LeaseJobSource(ir_path=str(Path("backend-ir.msgpack"))),
        backend_output=backend_output,
        artifact_contract=resolve_backend_artifact_contract(
            target=admit_target("native"), emit_mode="bin"
        ),
        cache_key="module-cache",
        function_cache_key="function-cache",
        config_digest="digest123",
        skip_module_output_if_synced=False,
        skip_function_output_if_synced=False,
        entry_module="pkg.app",
        stdlib_object_path=tmp_path / "cache" / "main.stdlib.a",
        native_runtime_codegen_binding=transport_codegen_binding(
            tmp_path / "runtime-transport"
        ),
        request_environment=os.environ,
    )

    assert error is None
    assert request_bytes is not None
    payload = json.loads(request_bytes)
    assert payload["jobs"][0]["native_output_kind"] == "archive"
    assert payload["env"]["MOLT_BACKEND_BATCH_OP_BUDGET"] == "16384"


def test_backend_daemon_compile_request_includes_resource_env_without_codegen_digest(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    backend_output = tmp_path / "output.o"
    baseline_digest = BACKEND_EXECUTION._backend_codegen_env_digest(is_wasm=False)
    monkeypatch.setenv("MOLT_BACKEND_MEMORY_AVAILABLE_GB", "18")
    monkeypatch.setenv("MOLT_BACKEND_TREE_SLICE_BYTES", "123456789")
    monkeypatch.setenv("MOLT_BACKEND_MAX_PROCESS_RSS_GB", "18")
    monkeypatch.setenv("MOLT_BACKEND_MEMORY_RESERVE_GB", "4")
    monkeypatch.setenv("RAYON_NUM_THREADS", "2")

    request_bytes, error = BACKEND_EXECUTION._backend_daemon_compile_request_bytes(
        source=LeaseJobSource(ir_path=str(Path("backend-ir.msgpack"))),
        backend_output=backend_output,
        artifact_contract=resolve_backend_artifact_contract(
            target=admit_target("native"), emit_mode="obj"
        ),
        cache_key="module-cache",
        function_cache_key="function-cache",
        config_digest="digest123",
        skip_module_output_if_synced=False,
        skip_function_output_if_synced=False,
        native_runtime_codegen_binding=transport_codegen_binding(
            tmp_path / "runtime-transport"
        ),
        request_environment=os.environ,
    )

    assert error is None
    assert request_bytes is not None
    payload = json.loads(request_bytes)
    assert payload["env"]["MOLT_BACKEND_MEMORY_AVAILABLE_GB"] == "18"
    assert payload["env"]["MOLT_BACKEND_TREE_SLICE_BYTES"] == "123456789"
    assert payload["env"]["MOLT_BACKEND_MAX_PROCESS_RSS_GB"] == "18"
    assert payload["env"]["MOLT_BACKEND_MEMORY_RESERVE_GB"] == "4"
    assert payload["env"]["RAYON_NUM_THREADS"] == "2"
    assert (
        BACKEND_EXECUTION._backend_codegen_env_digest(is_wasm=False) == baseline_digest
    )


def test_compare_uses_build_profile_flag_for_nested_build(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    project = tmp_path / "project"
    project.mkdir()
    (project / "pyproject.toml").write_text(
        '[project]\nname = "demo"\nversion = "0.1.0"\n', encoding="utf-8"
    )
    entry = project / "main.py"
    entry.write_text("print('ok')\n", encoding="utf-8")
    built_binary = project / "build" / "main_molt"
    built_binary.parent.mkdir(parents=True, exist_ok=True)
    built_binary.write_text("", encoding="utf-8")

    seen_cmds: list[list[str]] = []

    def fake_run_command_timed(cmd: list[str], **kwargs: object) -> _TimedResult:
        del kwargs
        seen_cmds.append(list(cmd))
        if len(seen_cmds) == 1:
            return _TimedResult(0, "ok\n", "", 0.01, descendants_closed=True)
        if len(seen_cmds) == 2:
            return _TimedResult(
                0,
                json.dumps({"data": {"output": str(built_binary)}}),
                "",
                0.02,
                descendants_closed=True,
            )
        return _TimedResult(0, "ok\n", "", 0.01, descendants_closed=True)

    monkeypatch.setattr(cli_commands, "_find_project_root", lambda start: project)
    monkeypatch.setattr(cli_commands, "compiler_source_root", lambda: ROOT)
    _fix_wrapper_build_driver(monkeypatch)
    monkeypatch.setattr(
        cli_commands,
        "resolve_python_selector",
        lambda exe, **_kwargs: ("python3",),
    )
    from molt.python_interpreter import PythonInterpreter
    from molt.python_environment_location import _active_environment_prefix

    monkeypatch.setattr(
        cli_commands,
        "probe_python_command",
        lambda command, **kwargs: PythonInterpreter(
            tuple(command),
            "oracle-python",
            # The oracle matches the build's default target (target_python).
            f"{_DEFAULT_TARGET_PYTHON_VERSION.short}.0",
            "CPython",
        ),
    )
    monkeypatch.setattr(
        cli_commands, "_resolve_binary_output", lambda output: built_binary
    )
    monkeypatch.setattr(cli_commands, "_run_command_timed", fake_run_command_timed)
    from molt import process_guard

    monkeypatch.setattr(process_guard, "run_completed_command", fake_run_command_timed)

    rc = cli_commands.compare(
        str(entry),
        None,
        "python3",
        [],
        build_profile="dev",
    )

    assert rc == 0
    assert seen_cmds[1] == [
        sys.executable,
        "-B",
        "-X",
        f"pycache_prefix={_active_environment_prefix() / 'bytecode'}",
        "-m",
        "molt.cli",
        "build",
        "--json",
        "--build-profile",
        "dev",
        str(entry),
    ]


def test_backend_daemon_enabled_is_cached(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    cli_backend_daemon_config._backend_daemon_enabled_cached.cache_clear()
    monkeypatch.setenv("MOLT_BACKEND_DAEMON", "1")

    first = cli_backend_daemon_config._backend_daemon_enabled()
    second = cli_backend_daemon_config._backend_daemon_enabled()

    info = cli_backend_daemon_config._backend_daemon_enabled_cached.cache_info()
    assert first is (os.name == "posix")
    assert second is first
    assert info.hits >= 1
    assert info.currsize >= 1


def test_resolve_wasm_cargo_profile_is_cached(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    RUNTIME_WASM_BUILD_POLICY._resolve_wasm_cargo_profile_cached.cache_clear()
    monkeypatch.setenv("MOLT_WASM_CARGO_PROFILE", "")

    first = RUNTIME_WASM_BUILD_POLICY._resolve_wasm_cargo_profile("release")
    second = RUNTIME_WASM_BUILD_POLICY._resolve_wasm_cargo_profile("release")

    info = RUNTIME_WASM_BUILD_POLICY._resolve_wasm_cargo_profile_cached.cache_info()
    assert first == second == "wasm-release"
    assert info.hits >= 1
    assert info.currsize >= 1


def test_backend_codegen_env_inputs_follow_current_values(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setenv("MOLT_BACKEND_REGALLOC_ALGORITHM", "single_pass")
    first = BACKEND_EXECUTION._backend_codegen_env_inputs()
    monkeypatch.setenv("MOLT_BACKEND_REGALLOC_ALGORITHM", "backtracking")
    second = BACKEND_EXECUTION._backend_codegen_env_inputs()
    assert first["MOLT_BACKEND_REGALLOC_ALGORITHM"] == "single_pass"
    assert second["MOLT_BACKEND_REGALLOC_ALGORITHM"] == "backtracking"


def test_backend_codegen_env_digest_tracks_codegen_knobs(
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
) -> None:
    baseline_native = BACKEND_EXECUTION._backend_codegen_env_digest(is_wasm=False)
    monkeypatch.setenv("MOLT_BACKEND_REGALLOC_ALGORITHM", "single_pass")
    native_changed = BACKEND_EXECUTION._backend_codegen_env_digest(is_wasm=False)
    assert native_changed != baseline_native

    baseline_native = BACKEND_EXECUTION._backend_codegen_env_digest(is_wasm=False)
    monkeypatch.setenv("MOLT_BACKEND", "llvm")
    native_backend_changed = BACKEND_EXECUTION._backend_codegen_env_digest(
        is_wasm=False
    )
    assert native_backend_changed != baseline_native

    # A wasm32 job is a native job: native code generation settings key it.
    baseline_wasm = BACKEND_EXECUTION._backend_codegen_env_digest(is_wasm=True)
    monkeypatch.setenv("MOLT_BACKEND_OPT_LEVEL", "speed_and_size")
    wasm_changed = BACKEND_EXECUTION._backend_codegen_env_digest(is_wasm=True)
    assert wasm_changed != baseline_wasm

    linker_a = tmp_path / "ld-a"
    linker_b = tmp_path / "ld-b"
    linker_a.write_text("a", encoding="utf-8")
    linker_b.write_text("b", encoding="utf-8")
    monkeypatch.delenv("MOLT_BACKEND_OPT_LEVEL", raising=False)
    monkeypatch.delenv("MOLT_BACKEND", raising=False)
    baseline_native = BACKEND_EXECUTION._backend_codegen_env_digest(is_wasm=False)
    monkeypatch.setenv("MOLT_LINKER", str(linker_a))
    native_linker_a = BACKEND_EXECUTION._backend_codegen_env_digest(is_wasm=False)
    monkeypatch.setenv("MOLT_LINKER", str(linker_b))
    native_linker_b = BACKEND_EXECUTION._backend_codegen_env_digest(is_wasm=False)
    # Final-link selection belongs to the link fingerprint, not object
    # codegen. A linker change must not invalidate reusable compiler output.
    assert native_linker_a == baseline_native
    assert native_linker_b == native_linker_a
    link_a = cli_link_fingerprints._link_fingerprint(
        project_root=tmp_path, inputs=[], link_cmd=[str(linker_a)]
    )
    link_b = cli_link_fingerprints._link_fingerprint(
        project_root=tmp_path, inputs=[], link_cmd=[str(linker_b)]
    )
    assert link_a is not None and link_b is not None
    assert link_a["hash"] != link_b["hash"]


def test_backend_daemon_socket_path_follows_process_settings_only(
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
) -> None:
    monkeypatch.delenv("MOLT_BACKEND_DAEMON_SOCKET", raising=False)
    compiler_env = {"MOLT_BACKEND_COMPILER_FINGERPRINT": "a" * 64}
    BACKEND_EXECUTION._backend_daemon_paths_cached.cache_clear()
    digest_a = BACKEND_EXECUTION._backend_daemon_config_digest(
        tmp_path, "dev-fast", env=compiler_env
    )
    # Codegen settings travel in each request, so one daemon serves both.
    shared = BACKEND_EXECUTION._backend_daemon_config_digest(
        tmp_path,
        "dev-fast",
        env={**compiler_env, "MOLT_BACKEND_MIN_FUNCTION_ALIGNMENT_LOG2": "2"},
    )
    assert shared == digest_a
    # Another compiler is another process.
    digest_b = BACKEND_EXECUTION._backend_daemon_config_digest(
        tmp_path, "dev-fast", env={"MOLT_BACKEND_COMPILER_FINGERPRINT": "b" * 64}
    )
    assert digest_a != digest_b

    socket_a = BACKEND_EXECUTION._backend_daemon_socket_path(
        tmp_path, "dev-fast", config_digest=digest_a
    )
    socket_b = BACKEND_EXECUTION._backend_daemon_socket_path(
        tmp_path, "dev-fast", config_digest=digest_b
    )
    assert socket_a != socket_b

    linker_a = tmp_path / "ld-a"
    linker_b = tmp_path / "ld-b"
    linker_a.write_text("a", encoding="utf-8")
    linker_b.write_text("b", encoding="utf-8")
    linker_digest_a = BACKEND_EXECUTION._backend_daemon_config_digest(
        tmp_path, "dev-fast", env={**compiler_env, "MOLT_LINKER": str(linker_a)}
    )
    linker_digest_b = BACKEND_EXECUTION._backend_daemon_config_digest(
        tmp_path, "dev-fast", env={**compiler_env, "MOLT_LINKER": str(linker_b)}
    )
    # The backend daemon produces objects; it does not own final-link policy.
    assert linker_digest_a == linker_digest_b


def test_backend_daemon_config_digest_ignores_request_batch_op_budget(
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
) -> None:
    monkeypatch.delenv("MOLT_BACKEND_DAEMON_SOCKET", raising=False)
    BACKEND_EXECUTION._backend_daemon_paths_cached.cache_clear()
    digest_a = BACKEND_EXECUTION._backend_daemon_config_digest(tmp_path, "dev-fast")
    monkeypatch.setenv("MOLT_BACKEND_BATCH_OP_BUDGET", "8192")
    digest_b = BACKEND_EXECUTION._backend_daemon_config_digest(tmp_path, "dev-fast")

    assert digest_a == digest_b


def test_backend_daemon_config_digest_tracks_backend_freshness(
    tmp_path: Path,
) -> None:
    backend_bin = tmp_path / "molt-backend"
    backend_bin.write_bytes(b"compiler-a")
    compiler_env = {"MOLT_BACKEND_COMPILER_FINGERPRINT": "a" * 64}

    def digest() -> str:
        return BACKEND_EXECUTION._backend_daemon_config_digest(
            tmp_path,
            "dev-fast",
            backend_bin=backend_bin,
            env=compiler_env,
        )

    original = digest()
    _set_stale_mtime(backend_bin, ns_offset=3_000_000_000)
    assert digest() == original

    # Byte changes invalidate reuse even when size and mtime are preserved.
    prior = backend_bin.stat()
    backend_bin.write_bytes(b"compiler-b")
    os.utime(backend_bin, ns=(prior.st_atime_ns, prior.st_mtime_ns))
    changed_binary = digest()
    assert changed_binary != original

    # Compiler source/build admission is carried by its semantic fingerprint.
    compiler_env["MOLT_BACKEND_COMPILER_FINGERPRINT"] = "b" * 64
    assert digest() != changed_binary


def test_backend_daemon_config_digest_tracks_compiler_content_fingerprints(
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
) -> None:
    monkeypatch.setattr(
        BACKEND_EXECUTION, "_cache_fingerprint", lambda **_kwargs: "compiler-a"
    )
    digest_a = BACKEND_EXECUTION._backend_daemon_config_digest(tmp_path, "dev-fast")
    slot_a = BACKEND_EXECUTION._backend_daemon_slot_digest(tmp_path, "dev-fast")

    monkeypatch.setattr(
        BACKEND_EXECUTION, "_cache_fingerprint", lambda **_kwargs: "compiler-b"
    )
    digest_b = BACKEND_EXECUTION._backend_daemon_config_digest(tmp_path, "dev-fast")

    # A new compiler is a new generation of the same slot.
    assert digest_a != digest_b
    assert BACKEND_EXECUTION._backend_daemon_slot_digest(tmp_path, "dev-fast") == slot_a

    # A build passes its admitted compiler in the backend environment; the
    # slot must not see it either, or a compiler edit starts a second slot
    # and the old daemon idles for its timeout (HF-998).
    def by_env(fingerprint: str) -> tuple[str, str]:
        env = {"MOLT_BACKEND_COMPILER_FINGERPRINT": fingerprint}
        return (
            BACKEND_EXECUTION._backend_daemon_config_digest(
                tmp_path, "dev-fast", env=env
            ),
            BACKEND_EXECUTION._backend_daemon_slot_digest(
                tmp_path, "dev-fast", env=env
            ),
        )

    (config_a, env_slot_a), (config_b, env_slot_b) = by_env("a" * 64), by_env("b" * 64)
    assert config_a != config_b
    assert env_slot_a == env_slot_b


def test_backend_daemon_identity_ignores_frontend_source(
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
) -> None:
    # The daemon runs no frontend code and every artifact key it caches binds
    # the IR payload, so a frontend edit must not start a new daemon (HF-998).
    import molt.cli.cache_fingerprints as cache_fingerprints

    monkeypatch.setattr(
        BACKEND_EXECUTION, "_cache_fingerprint", lambda **_kwargs: "compiler"
    )
    monkeypatch.setattr(cache_fingerprints, "_cache_tooling_fingerprint", lambda: "a")
    before = (
        BACKEND_EXECUTION._backend_daemon_config_digest(tmp_path, "dev-fast"),
        BACKEND_EXECUTION._backend_daemon_slot_digest(tmp_path, "dev-fast"),
    )
    monkeypatch.setattr(cache_fingerprints, "_cache_tooling_fingerprint", lambda: "b")
    after = (
        BACKEND_EXECUTION._backend_daemon_config_digest(tmp_path, "dev-fast"),
        BACKEND_EXECUTION._backend_daemon_slot_digest(tmp_path, "dev-fast"),
    )
    assert before == after


@pytest.mark.parametrize(
    "change",
    ["profile", "features", "target", "suite_lease", "session"],
)
def test_backend_daemon_slot_separates_concurrent_daemons(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path, change: str
) -> None:
    # Daemons that may serve at the same time (another profile, feature set,
    # target, test-suite lease or session) are different slots, so a
    # successor never retires them.
    monkeypatch.setenv("MOLT_SESSION_ID", "session-a")

    def slot(
        *,
        profile: str = "dev-fast",
        env: Mapping[str, str] | None = None,
        target: str | None = None,
        features: tuple[str, ...] = ("native-backend",),
    ) -> str:
        return BACKEND_EXECUTION._backend_daemon_slot_digest(
            tmp_path,
            profile,
            env={} if env is None else env,
            target_triple=target,
            backend_features=features,
        )

    base = slot()
    if change == "profile":
        other = slot(profile="release")
    elif change == "features":
        other = slot(features=("native-backend", "free-threaded"))
    elif change == "target":
        other = slot(target="wasm32-wasip1")
    elif change == "suite_lease":
        other = slot(env={"MOLT_BACKEND_DAEMON_SUITE_LEASE": "/lease"})
    else:
        monkeypatch.setenv("MOLT_SESSION_ID", "session-b")
        other = slot()
    assert other != base


def test_backend_daemon_config_digest_custodies_backend_features(
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
) -> None:
    seen: list[tuple[str, ...]] = []

    def fingerprint(**kwargs: object) -> str:
        features = tuple(kwargs["backend_features"])  # type: ignore[arg-type]
        seen.append(features)
        return "compiler-" + ",".join(features)

    monkeypatch.setattr(BACKEND_EXECUTION, "_cache_fingerprint", fingerprint)
    default = BACKEND_EXECUTION._backend_daemon_config_digest(
        tmp_path,
        "dev-fast",
        backend_features=("native-backend",),
    )
    free_threaded = BACKEND_EXECUTION._backend_daemon_config_digest(
        tmp_path,
        "dev-fast",
        backend_features=("native-backend", "free-threaded"),
    )

    assert default != free_threaded
    assert seen == [
        ("native-backend",),
        ("native-backend", "free-threaded"),
    ]


def test_backend_daemon_paths_are_cached(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    monkeypatch.delenv("MOLT_BACKEND_DAEMON_SOCKET", raising=False)
    monkeypatch.delenv("MOLT_BACKEND_DAEMON_SOCKET_DIR", raising=False)
    BACKEND_EXECUTION._backend_daemon_paths_cached.cache_clear()

    first = BACKEND_EXECUTION._backend_daemon_socket_path(
        tmp_path, "dev-fast", config_digest="abc"
    )
    second = BACKEND_EXECUTION._backend_daemon_socket_path(
        tmp_path, "dev-fast", config_digest="abc"
    )

    info = BACKEND_EXECUTION._backend_daemon_paths_cached.cache_info()
    assert first == second
    assert info.hits >= 1
    assert info.currsize >= 1


def test_backend_daemon_log_and_pid_paths_reuse_cached_bundle(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    monkeypatch.delenv("MOLT_BACKEND_DAEMON_SOCKET", raising=False)
    monkeypatch.delenv("MOLT_BACKEND_DAEMON_SOCKET_DIR", raising=False)
    monkeypatch.setenv("MOLT_SESSION_ID", "alpha-session")
    BACKEND_EXECUTION._backend_daemon_paths_cached.cache_clear()

    log_path = BACKEND_EXECUTION._backend_daemon_log_path(tmp_path, "dev-fast")
    identity_path = BACKEND_EXECUTION._backend_daemon_identity_path(
        tmp_path, "dev-fast"
    )

    info = BACKEND_EXECUTION._backend_daemon_paths_cached.cache_info()
    assert log_path.name.startswith("molt-backend.dev-fast.alpha-session.")
    assert log_path.suffix == ".log"
    assert identity_path.name.startswith("molt-backend.dev-fast.alpha-session.")
    assert identity_path.name.endswith(".identity.json")
    assert log_path.parent == identity_path.parent
    assert info.hits >= 1


def test_backend_daemon_log_and_pid_paths_are_session_isolated(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    monkeypatch.delenv("MOLT_BACKEND_DAEMON_SOCKET", raising=False)
    monkeypatch.delenv("MOLT_BACKEND_DAEMON_SOCKET_DIR", raising=False)
    BACKEND_EXECUTION._backend_daemon_paths_cached.cache_clear()

    monkeypatch.setenv("MOLT_SESSION_ID", "alpha-session")
    alpha_log = BACKEND_EXECUTION._backend_daemon_log_path(tmp_path, "dev-fast")
    alpha_identity = BACKEND_EXECUTION._backend_daemon_identity_path(
        tmp_path, "dev-fast"
    )

    BACKEND_EXECUTION._backend_daemon_paths_cached.cache_clear()
    monkeypatch.setenv("MOLT_SESSION_ID", "beta-session")
    beta_log = BACKEND_EXECUTION._backend_daemon_log_path(tmp_path, "dev-fast")
    beta_identity = BACKEND_EXECUTION._backend_daemon_identity_path(
        tmp_path, "dev-fast"
    )

    assert alpha_log != beta_log
    assert alpha_identity != beta_identity
    assert alpha_log.parent == alpha_identity.parent
    assert beta_log.parent == beta_identity.parent
    assert alpha_log.parent.name == "backend_daemon"
    assert beta_log.parent.name == "backend_daemon"
    assert "alpha-session" in alpha_log.name
    assert "beta-session" in beta_log.name
    assert "alpha-session" in alpha_identity.name
    assert "beta-session" in beta_identity.name


def test_backend_daemon_paths_allow_missing_session_id(tmp_path: Path) -> None:
    BACKEND_EXECUTION._backend_daemon_paths_cached.cache_clear()

    socket_path, log_path, identity_path = (
        BACKEND_EXECUTION._backend_daemon_paths_cached(
            os.fspath(tmp_path),
            "dev-fast",
            "digest123",
            "",
            None,
            os.fspath(tmp_path / "build-state"),
            os.fspath(tmp_path / "tmp"),
            session_id=None,
        )
    )

    assert socket_path.name.startswith("moltbd.")
    assert socket_path.suffix == ".sock"
    assert log_path.name.startswith("molt-backend.dev-fast.")
    assert log_path.suffix == ".log"
    assert identity_path.name.startswith("molt-backend.dev-fast.")
    assert identity_path.name.endswith(".identity.json")


@pytest.mark.skipif(os.name == "nt", reason="daemon sockets use unix paths")
def test_backend_daemon_paths_fallback_to_short_socket_dir_for_deep_temp_roots(
    tmp_path: Path,
) -> None:
    BACKEND_EXECUTION._backend_daemon_paths_cached.cache_clear()
    deep_tempdir = tmp_path / ("deep-" + "a" * 160)

    socket_path, _log_path, _pid_path = BACKEND_EXECUTION._backend_daemon_paths_cached(
        os.fspath(tmp_path),
        "dev-fast",
        "digest123",
        "",
        None,
        os.fspath(tmp_path / "build-state"),
        os.fspath(deep_tempdir),
        session_id="alpha-session",
    )

    assert socket_path.name.startswith("moltbd.")
    assert socket_path.suffix == ".sock"
    assert not os.fspath(socket_path).startswith(os.fspath(deep_tempdir))
    assert len(os.fsencode(socket_path)) < 104


@pytest.mark.skipif(os.name == "nt", reason="daemon sockets use unix paths")
def test_start_backend_daemon_rejects_overlong_unix_socket_paths(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    backend_bin = tmp_path / "molt-backend"
    backend_bin.write_text("backend", encoding="utf-8")
    socket_path = tmp_path / ("sock-" + "a" * 140)
    warnings: list[str] = []
    popen_called = False

    def fake_popen(*args: object, **kwargs: object) -> object:
        nonlocal popen_called
        popen_called = True
        raise AssertionError("daemon should not spawn for an overlong unix socket path")

    install_module_view(
        monkeypatch, "subprocess", subprocess, BACKEND_EXECUTION, Popen=fake_popen
    )

    ok = BACKEND_EXECUTION._start_backend_daemon(
        backend_bin,
        socket_path,
        cargo_profile="dev-fast",
        project_root=tmp_path,
        slot_digest=None,
        config_digest=None,
        startup_timeout=2.0,
        json_output=True,
        warnings=warnings,
    )

    assert ok is False
    assert popen_called is False
    assert warnings
    assert "unix socket path" in warnings[0].lower()


def test_function_cache_key_tracks_top_level_ir_extras() -> None:
    ir_base = {"functions": [{"name": "f", "ops": []}], "profile": None}
    ir_extra_a = {
        "profile": None,
        "functions": [{"name": "f", "ops": []}],
        "meta": {"x": 1},
    }
    ir_extra_b = {
        "functions": [{"name": "f", "ops": []}],
        "meta": {"x": 1},
        "profile": None,
    }
    key_base = CACHE_KEYS._function_cache_key(
        ir_base,
        admit_target("native"),
        None,
        "variant",
        fingerprints=_PAYLOAD_KEY_FINGERPRINTS,
    )
    key_extra_a = CACHE_KEYS._function_cache_key(
        ir_extra_a,
        admit_target("native"),
        None,
        "variant",
        fingerprints=_PAYLOAD_KEY_FINGERPRINTS,
    )
    key_extra_b = CACHE_KEYS._function_cache_key(
        ir_extra_b,
        admit_target("native"),
        None,
        "variant",
        fingerprints=_PAYLOAD_KEY_FINGERPRINTS,
    )
    assert key_extra_a != key_base
    assert key_extra_a == key_extra_b


def _daemon_fixture_origin(data: bytes, output: Path) -> dict[str, object]:
    """Independent byte oracle at the actual transport boundary."""
    job = json.loads(data)["jobs"][0]
    consumed = (
        Path(job["source"]["ir_path"]).read_bytes()
        if job["source"]["kind"] == "lease"
        else b"prior consumed fixture"
    )

    def identity(content: bytes) -> dict[str, object]:
        return {"sha256": hashlib.sha256(content).hexdigest(), "size": len(content)}

    return {
        "schema": "molt.backend-emission-origin.v2",
        "producer": {"kind": "daemon", "process_id": 42, "scope": None},
        "input": {
            "schema": "molt.addressed-program-input.v1",
            "lease": identity(consumed),
            "function_digests": msgpack.unpackb(consumed, raw=False)[
                "function_digests"
            ].hex()
            if job["source"]["kind"] == "lease"
            else "",
        },
        "output": identity(output.read_bytes()),
        "codegen": {"kind": "in-process", "process_id": 42},
        "late_tir": {"digest": "0" * 64, "passes_fired": []},
    }


def test_compile_with_backend_daemon_surfaces_cache_telemetry(
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
) -> None:
    backend_output = tmp_path / "output.o"
    captured_payload: dict[str, object] = {}

    def _fake_request(
        socket_path: Path,
        data: bytes,
        *,
        timeout: float | None,
        daemon_identity: object | None = None,
        project_root: Path | None = None,
    ) -> tuple[dict[str, object], None]:
        del socket_path, timeout, daemon_identity, project_root
        captured_payload.update(json.loads(data))
        backend_output.write_bytes(b"\x7fELF")
        return (
            {
                "ok": True,
                "jobs": [
                    {
                        "origin": _daemon_fixture_origin(data, backend_output),
                        "id": "job0",
                        "ok": True,
                        "cached": True,
                        "cache_tier": "function",
                        "output_written": True,
                    }
                ],
                "health": {"pid": 42, "cache_hits": 1, "cache_misses": 0},
            },
            None,
        )

    monkeypatch.setattr(
        BACKEND_EXECUTION, "_backend_daemon_request_bytes", _fake_request
    )
    result = _compile_with_backend_daemon_non_wasm(
        Path("/tmp/fake.sock"),
        ir={"functions": []},
        backend_output=backend_output,
        target_triple=None,
        cache_key=None,
        function_cache_key=None,
        config_digest="digest123",
        skip_module_output_if_synced=False,
        skip_function_output_if_synced=False,
        timeout=0.1,
    )
    assert result.ok is True
    assert result.cached is True
    assert result.cache_tier == "function"
    assert result.output_written is True
    assert result.output_exists is True
    assert captured_payload.get("config_digest") == "digest123"
    assert "include_health" not in captured_payload


def test_compile_with_backend_daemon_allows_cached_hit_without_output_write(
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
) -> None:
    backend_output = tmp_path / "temporary-output.o"
    retained_output = tmp_path / "retained-output.o"
    retained_output.write_bytes(b"previous emitted output")
    captured_payload: dict[str, object] = {}

    def _fake_request(
        socket_path: Path,
        data: bytes,
        *,
        timeout: float | None,
        daemon_identity: object | None = None,
        project_root: Path | None = None,
    ) -> tuple[dict[str, object], None]:
        del socket_path, timeout, daemon_identity, project_root
        captured_payload.update(json.loads(data))
        return (
            {
                "ok": True,
                "jobs": [
                    {
                        "origin": _daemon_fixture_origin(data, retained_output),
                        "id": "job0",
                        "ok": True,
                        "cached": True,
                        "cache_tier": "module",
                        "output_written": False,
                    }
                ],
                "health": {"pid": 42, "cache_hits": 1, "cache_misses": 0},
            },
            None,
        )

    monkeypatch.setattr(
        BACKEND_EXECUTION, "_backend_daemon_request_bytes", _fake_request
    )
    result = _compile_with_backend_daemon_non_wasm(
        Path("/tmp/fake.sock"),
        ir={"functions": []},
        backend_output=backend_output,
        synced_output=retained_output,
        target_triple=None,
        cache_key=None,
        function_cache_key=None,
        config_digest="digest123",
        skip_module_output_if_synced=True,
        skip_function_output_if_synced=False,
        timeout=0.1,
    )

    assert result.ok is True
    assert result.cached is True
    assert result.cache_tier == "module"
    assert result.output_written is False
    assert result.output_exists is True
    assert "include_health" not in captured_payload

    assert not backend_output.exists()


def test_compile_with_backend_daemon_accepts_response_without_health(
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
) -> None:
    backend_output = tmp_path / "output.o"
    captured_payload: dict[str, object] = {}

    def _fake_request(
        socket_path: Path,
        data: bytes,
        *,
        timeout: float | None,
        daemon_identity: object | None = None,
        project_root: Path | None = None,
    ) -> tuple[dict[str, object], None]:
        del socket_path, timeout, daemon_identity, project_root
        captured_payload.update(json.loads(data))
        if captured_payload["jobs"][0]["source"]["kind"] == "probe":
            return {
                "ok": True,
                "jobs": [
                    {
                        "ok": True,
                        "needs_ir": True,
                        "missing_functions": [],
                        "output_written": False,
                    }
                ],
            }, None
        backend_output.write_bytes(b"\x7fELF")
        return (
            {
                "ok": True,
                "jobs": [
                    {
                        "origin": _daemon_fixture_origin(data, backend_output),
                        "id": "job0",
                        "ok": True,
                        "cached": False,
                        "cache_tier": None,
                        "output_written": True,
                    }
                ],
            },
            None,
        )

    monkeypatch.setattr(
        BACKEND_EXECUTION, "_backend_daemon_request_bytes", _fake_request
    )
    result = _compile_with_backend_daemon_non_wasm(
        Path("/tmp/fake.sock"),
        ir={"functions": []},
        backend_output=backend_output,
        target_triple=None,
        cache_key=None,
        function_cache_key=None,
        config_digest="digest123",
        skip_module_output_if_synced=False,
        skip_function_output_if_synced=False,
        timeout=0.1,
    )

    assert result.ok is True
    assert result.health is None
    assert result.output_exists is True
    assert "include_health" not in captured_payload
    assert backend_output.exists()
    assert captured_payload["jobs"][0]["skip_module_output_if_synced"] is False
    assert captured_payload["jobs"][0]["skip_function_output_if_synced"] is False


def test_compile_with_backend_daemon_surfaces_failed_job_message_from_response(
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
) -> None:
    backend_output = tmp_path / "output.o"
    daemon_message = (
        "failed to compile native application object: native variable "
        "representation mismatch for tmp"
    )

    def _fake_request(
        socket_path: Path,
        data: bytes,
        *,
        timeout: float | None,
        daemon_identity: object | None = None,
        project_root: Path | None = None,
    ) -> tuple[dict[str, object], None]:
        del socket_path, data, timeout, daemon_identity, project_root
        return (
            {
                "ok": False,
                "error": f"job0: {daemon_message}",
                "jobs": [
                    {
                        "id": "job0",
                        "ok": False,
                        "message": daemon_message,
                    }
                ],
                "health": {"pid": 42},
            },
            None,
        )

    monkeypatch.setattr(
        BACKEND_EXECUTION, "_backend_daemon_request_bytes", _fake_request
    )
    result = _compile_with_backend_daemon_non_wasm(
        Path("/tmp/fake.sock"),
        ir={"functions": []},
        backend_output=backend_output,
        target_triple=None,
        cache_key=None,
        function_cache_key=None,
        config_digest="digest123",
        skip_module_output_if_synced=False,
        skip_function_output_if_synced=False,
        timeout=0.1,
    )

    assert result.ok is False
    assert result.error == f"job0: {daemon_message}"
    assert result.health == {"pid": 42}


def test_compile_with_backend_daemon_surfaces_failed_job_message_after_probe_miss(
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
) -> None:
    backend_output = tmp_path / "output.o"
    daemon_message = (
        "failed to compile native application object: native variable "
        "representation mismatch for cached_tmp"
    )
    request_count = 0

    def _fake_request(
        socket_path: Path,
        data: bytes,
        *,
        timeout: float | None,
        daemon_identity: object | None = None,
        project_root: Path | None = None,
    ) -> tuple[dict[str, object], None]:
        nonlocal request_count
        del socket_path, data, timeout, daemon_identity, project_root
        request_count += 1
        if request_count == 1:
            return (
                {
                    "ok": True,
                    "jobs": [
                        {
                            "id": "job0",
                            "ok": True,
                            "cached": False,
                            "output_written": False,
                            "needs_ir": True,
                            "missing_functions": [0],
                        }
                    ],
                },
                None,
            )
        return (
            {
                "ok": False,
                "error": f"job0: {daemon_message}",
                "jobs": [
                    {
                        "id": "job0",
                        "ok": False,
                        "message": daemon_message,
                    }
                ],
                "health": {"pid": 43},
            },
            None,
        )

    monkeypatch.setattr(
        BACKEND_EXECUTION, "_backend_daemon_request_bytes", _fake_request
    )
    result = _compile_with_backend_daemon_non_wasm(
        Path("/tmp/fake.sock"),
        ir={"functions": [{"name": "heavy"}]},
        backend_output=backend_output,
        target_triple=None,
        cache_key="module-cache",
        function_cache_key=None,
        config_digest="digest123",
        skip_module_output_if_synced=False,
        skip_function_output_if_synced=False,
        timeout=0.1,
    )

    assert request_count == 2
    assert result.ok is False
    assert result.error == f"job0: {daemon_message}"
    assert result.health == {"pid": 43}
    assert result.full_request_sent is True


def test_compile_with_backend_daemon_lazily_encodes_full_request_once(
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
) -> None:
    backend_output = tmp_path / "output.o"
    encoded_payloads: list[dict[str, object]] = []
    leases: list[Path] = []
    original_encode = BACKEND_EXECUTION._backend_daemon_request_payload_bytes

    def record_encode(payload: dict[str, object]) -> tuple[bytes | None, str | None]:
        encoded_payloads.append(payload)
        return original_encode(payload)

    def _fake_request(
        socket_path: Path,
        data: bytes,
        *,
        timeout: float | None,
        daemon_identity: object | None = None,
        project_root: Path | None = None,
    ) -> tuple[dict[str, object], None]:
        del socket_path, timeout, daemon_identity, project_root
        payload = json.loads(data)
        assert payload == encoded_payloads[-1]
        job = payload["jobs"][0]
        assert "ir" not in job
        assert job["cache_key"] == job["function_cache_key"] == ""
        if job["source"]["kind"] == "probe":
            # The probe names the (empty) program; nothing is resident.
            assert job["source"]["function_digests"] == ""
            return (
                {
                    "ok": True,
                    "jobs": [
                        {
                            "id": "job0",
                            "ok": True,
                            "needs_ir": True,
                            "missing_functions": [],
                        }
                    ],
                },
                None,
            )
        assert job["native_output_kind"] == "archive"
        assert (
            job["target_triple"]
            == resolve_backend_artifact_contract(
                target=admit_target("native"), emit_mode="bin"
            ).target_triple
        )
        lease = Path(job["source"]["ir_path"])
        assert msgpack.unpackb(lease.read_bytes(), raw=False) == {
            "function_bodies": [],
            "function_digests": b"",
        }
        leases.append(lease)
        backend_output.write_bytes(b"\x7fELF")
        return (
            {
                "ok": True,
                "jobs": [
                    {
                        "origin": _daemon_fixture_origin(data, backend_output),
                        "id": "job0",
                        "ok": True,
                        "cached": False,
                        "output_written": True,
                    }
                ],
            },
            None,
        )

    monkeypatch.setattr(
        BACKEND_EXECUTION, "_backend_daemon_request_payload_bytes", record_encode
    )
    monkeypatch.setattr(
        BACKEND_EXECUTION, "_backend_daemon_request_bytes", _fake_request
    )
    result = _compile_with_backend_daemon_non_wasm(
        Path("/tmp/fake.sock"),
        ir={"functions": []},
        backend_output=backend_output,
        target_triple=None,
        cache_key=None,
        function_cache_key=None,
        config_digest=None,
        skip_module_output_if_synced=False,
        skip_function_output_if_synced=False,
        timeout=0.1,
    )

    assert result.ok is True
    assert result.output_written is True
    assert result.output_exists is True
    # One probe, then one lease request; each payload is encoded once.
    assert len(encoded_payloads) == 2
    assert len(leases) == 1 and not leases[0].exists()


def test_compile_with_backend_daemon_probes_cache_without_ir_on_hit(
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
) -> None:
    backend_output = tmp_path / "output.o"
    seen_payloads: list[dict[str, object]] = []

    class _FakeSocket:
        def __init__(self) -> None:
            self._chunks: list[bytes] = []

        def __enter__(self) -> "_FakeSocket":
            return self

        def __exit__(self, exc_type: object, exc: object, tb: object) -> bool:
            return False

        def settimeout(self, timeout: float) -> None:
            assert timeout == 0.1

        def connect(self, address: str) -> None:
            assert address == str(Path("/tmp/fake.sock"))

        def sendall(self, data: bytes) -> None:
            payload = json.loads(data)
            seen_payloads.append(payload)
            backend_output.write_bytes(b"\x7fELF")
            self._chunks = [
                json.dumps(
                    {
                        "ok": True,
                        "jobs": [
                            {
                                "origin": _daemon_fixture_origin(data, backend_output),
                                "id": "job0",
                                "ok": True,
                                "cached": True,
                                "cache_tier": "module",
                                "output_written": True,
                            }
                        ],
                    }
                ).encode("utf-8")
                + b"\n"
            ]

        def shutdown(self, how: int) -> None:
            assert how in (socket.SHUT_WR,)

        def recv_into(self, buffer: memoryview) -> int:
            if not self._chunks:
                return 0
            chunk = self._chunks.pop(0)
            buffer[: len(chunk)] = chunk
            return len(chunk)

        def close(self) -> None:
            return None

    _enable_fake_backend_daemon_unix_socket(monkeypatch)
    monkeypatch.setattr(BACKEND_EXECUTION.socket, "socket", lambda *args: _FakeSocket())
    result = _compile_with_backend_daemon_non_wasm(
        Path("/tmp/fake.sock"),
        ir={"functions": [{"name": "heavy"}]},
        backend_output=backend_output,
        target_triple=None,
        cache_key="module-cache",
        function_cache_key="function-cache",
        config_digest="digest123",
        skip_module_output_if_synced=False,
        skip_function_output_if_synced=False,
        timeout=0.1,
    )

    assert result.ok is True
    assert len(seen_payloads) == 1
    assert seen_payloads[0]["jobs"][0]["source"]["kind"] == "probe"
    assert "ir" not in seen_payloads[0]["jobs"][0]


def test_compile_with_backend_daemon_retries_with_ir_after_probe_miss(
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
) -> None:
    backend_output = tmp_path / "output.a"
    stdlib_object_path = tmp_path / "cache" / "main.stdlib.a"
    stdlib_object_path.parent.mkdir(parents=True)
    stdlib_object_path.write_bytes(
        static_archive_bytes(
            native_relocatable_object(
                symbols=(compiled_execution_symbol("pyinit.sys"),)
            )
        )
    )
    stdlib_manifest = _write_shared_stdlib_test_contract(
        stdlib_object_path, "stdlib-cache-key"
    )
    seen_payloads: list[dict[str, object]] = []
    ir_lease_paths: list[Path] = []
    connects = 0

    class _FakeSocket:
        def __init__(self) -> None:
            self._chunks: list[bytes] = []

        def __enter__(self) -> "_FakeSocket":
            return self

        def __exit__(self, exc_type: object, exc: object, tb: object) -> bool:
            return False

        def settimeout(self, timeout: float) -> None:
            assert timeout == 0.1

        def connect(self, address: str) -> None:
            nonlocal connects
            connects += 1
            assert address == str(Path("/tmp/fake.sock"))

        def sendall(self, data: bytes) -> None:
            payload = json.loads(data)
            seen_payloads.append(payload)
            if len(seen_payloads) == 1:
                response = {
                    "ok": True,
                    "jobs": [
                        {
                            "id": "job0",
                            "ok": True,
                            "cached": False,
                            "output_written": False,
                            "needs_ir": True,
                            "missing_functions": [0],
                        }
                    ],
                }
            else:
                job = cast(dict[str, object], payload["jobs"][0])
                assert "ir" not in job
                ir_path = Path(cast(str, job["source"]["ir_path"]))
                lease = msgpack.unpackb(ir_path.read_bytes(), raw=False)
                assert [msgpack.unpackb(body) for body in lease["function_bodies"]] == [
                    {"name": "heavy"}
                ]
                ir_lease_paths.append(ir_path)
                backend_output.write_bytes(
                    static_archive_bytes(
                        native_relocatable_object(symbols=("molt_main",))
                    )
                )
                response = {
                    "ok": True,
                    "jobs": [
                        {
                            "origin": _daemon_fixture_origin(data, backend_output),
                            "id": "job0",
                            "ok": True,
                            "cached": False,
                            "output_written": True,
                        }
                    ],
                }
            self._chunks = [json.dumps(response).encode("utf-8") + b"\n"]

        def shutdown(self, how: int) -> None:
            assert how in (socket.SHUT_WR,)

        def recv_into(self, buffer: memoryview) -> int:
            if not self._chunks:
                return 0
            chunk = self._chunks.pop(0)
            buffer[: len(chunk)] = chunk
            return len(chunk)

        def close(self) -> None:
            return None

    _enable_fake_backend_daemon_unix_socket(monkeypatch)
    monkeypatch.setattr(BACKEND_EXECUTION.socket, "socket", lambda *args: _FakeSocket())
    result = _compile_with_backend_daemon_non_wasm(
        Path("/tmp/fake.sock"),
        ir={"functions": [{"name": "heavy"}]},
        backend_output=backend_output,
        target_triple=None,
        cache_key="module-cache",
        function_cache_key="function-cache",
        config_digest="digest123",
        skip_module_output_if_synced=False,
        skip_function_output_if_synced=False,
        stdlib_object_path=stdlib_object_path,
        stdlib_object_cache_key="stdlib-cache-key",
        stdlib_object_manifest=stdlib_manifest,
        stdlib_modules_json='["importlib","importlib_machinery","importlib_util","sys"]',
        timeout=0.1,
    )

    assert result.ok is True
    assert len(seen_payloads) == 2
    assert connects == 2
    assert all(
        payload["jobs"][0]["native_output_kind"] == "archive"
        for payload in seen_payloads
    )
    assert seen_payloads[0]["jobs"][0]["source"]["kind"] == "probe"
    assert seen_payloads[0]["jobs"][0]["source"]["function_digests"] == (
        CACHE_KEYS.function_records.function_body_digest(
            msgpack.packb({"name": "heavy"})
        ).hex()
    )
    assert "ir" not in seen_payloads[0]["jobs"][0]
    assert seen_payloads[0]["env"]["MOLT_STDLIB_OBJ"] == str(stdlib_object_path)
    assert seen_payloads[0]["env"]["MOLT_STDLIB_CACHE_KEY"] == "stdlib-cache-key"
    assert seen_payloads[0]["env"]["MOLT_STDLIB_CACHE_MANIFEST"] == stdlib_manifest
    assert (
        seen_payloads[0]["env"]["MOLT_STDLIB_MODULES"]
        == '["importlib","importlib_machinery","importlib_util","sys"]'
    )
    second_job = cast(dict[str, object], seen_payloads[1]["jobs"][0])
    assert "ir" not in second_job
    assert Path(cast(str, second_job["source"]["ir_path"])) == ir_lease_paths[0]
    assert seen_payloads[1]["env"]["MOLT_STDLIB_OBJ"] == str(stdlib_object_path)
    assert seen_payloads[1]["env"]["MOLT_STDLIB_CACHE_KEY"] == "stdlib-cache-key"
    assert seen_payloads[1]["env"]["MOLT_STDLIB_CACHE_MANIFEST"] == stdlib_manifest
    assert (
        seen_payloads[1]["env"]["MOLT_STDLIB_MODULES"]
        == '["importlib","importlib_machinery","importlib_util","sys"]'
    )
    assert not ir_lease_paths[0].exists()


def test_compile_with_backend_daemon_probes_when_the_shared_stdlib_archive_is_missing(
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
) -> None:
    # The daemon owns shared-stdlib cache admission; the client always asks it
    # which bodies it lacks before writing a lease (HF-516).
    backend_output = tmp_path / "output.o"
    stdlib_object_path = tmp_path / "cache" / "missing.stdlib.o"
    seen_payloads: list[dict[str, object]] = []

    def _fake_request(
        socket_path: Path,
        data: bytes,
        *,
        timeout: float | None,
        daemon_identity: object | None = None,
        project_root: Path | None = None,
    ) -> tuple[dict[str, object], None]:
        del socket_path, timeout, daemon_identity, project_root
        payload = json.loads(data)
        seen_payloads.append(payload)
        job = payload["jobs"][0]
        assert "ir" not in job
        assert payload["env"]["MOLT_STDLIB_OBJ"] == str(stdlib_object_path)
        assert payload["env"]["MOLT_STDLIB_CACHE_KEY"] == "stdlib-cache-key"
        assert payload["env"]["MOLT_STDLIB_CACHE_MANIFEST"] == (
            '{"cache_key":"stdlib-cache-key"}'
        )
        assert payload["env"]["MOLT_STDLIB_MODULES"] == '["sys"]'
        if job["source"]["kind"] == "probe":
            return (
                {
                    "ok": True,
                    "jobs": [
                        {
                            "id": "job0",
                            "ok": True,
                            "needs_ir": True,
                            "missing_functions": [0],
                        }
                    ],
                },
                None,
            )
        lease = msgpack.unpackb(Path(job["source"]["ir_path"]).read_bytes(), raw=False)
        assert [msgpack.unpackb(body) for body in lease["function_bodies"]] == [
            {"name": "heavy"}
        ]
        backend_output.write_bytes(b"\x7fELF")
        return (
            {
                "ok": True,
                "jobs": [
                    {
                        "id": "job0",
                        "ok": True,
                        "cached": False,
                        "output_written": True,
                        "origin": _daemon_fixture_origin(data, backend_output),
                    }
                ],
            },
            None,
        )

    monkeypatch.setattr(
        BACKEND_EXECUTION, "_backend_daemon_request_bytes", _fake_request
    )
    result = _compile_with_backend_daemon_non_wasm(
        Path("/tmp/fake.sock"),
        ir={"functions": [{"name": "heavy"}]},
        backend_output=backend_output,
        target_triple=None,
        cache_key="module-cache",
        function_cache_key="function-cache",
        config_digest="digest123",
        skip_module_output_if_synced=False,
        skip_function_output_if_synced=False,
        stdlib_object_path=stdlib_object_path,
        stdlib_object_cache_key="stdlib-cache-key",
        stdlib_object_manifest='{"cache_key":"stdlib-cache-key"}',
        stdlib_modules_json='["sys"]',
        timeout=0.1,
    )

    assert result.ok is True, result.error
    assert [
        bool((p["jobs"][0]["source"]["kind"] == "probe")) for p in seen_payloads
    ] == [
        True,
        False,
    ]
    ir_path = Path(cast(str, seen_payloads[1]["jobs"][0]["source"]["ir_path"]))
    assert not ir_path.exists()


def test_compile_with_backend_daemon_defers_full_encode_until_probe_miss(
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
) -> None:
    backend_output = tmp_path / "output.o"
    calls: list[tuple[bool, bool]] = []

    original = BACKEND_EXECUTION._backend_daemon_compile_request_bytes

    def wrapped_compile_request_bytes(
        **kwargs: object,
    ) -> tuple[bytes | None, str | None]:
        calls.append(
            (
                isinstance(kwargs["source"], ProbeJobSource),
                isinstance(kwargs["source"], LeaseJobSource),
            )
        )
        return original(**kwargs)

    class _FakeSocket:
        def __init__(self) -> None:
            self._chunks: list[bytes] = []

        def __enter__(self) -> "_FakeSocket":
            return self

        def __exit__(self, exc_type: object, exc: object, tb: object) -> bool:
            return False

        def settimeout(self, timeout: float) -> None:
            assert timeout == 0.1

        def connect(self, address: str) -> None:
            assert address == str(Path("/tmp/fake.sock"))

        def sendall(self, data: bytes) -> None:
            payload = json.loads(data)
            if payload["jobs"][0]["source"]["kind"] == "probe":
                backend_output.write_bytes(b"\x7fELF")
                response = {
                    "ok": True,
                    "jobs": [
                        {
                            "origin": _daemon_fixture_origin(data, backend_output),
                            "id": "job0",
                            "ok": True,
                            "cached": True,
                            "cache_tier": "module",
                            "output_written": True,
                        }
                    ],
                }
                self._chunks = [json.dumps(response).encode("utf-8") + b"\n"]
                return
            raise AssertionError("full IR request should not be sent on cache hit")

        def shutdown(self, how: int) -> None:
            assert how in (socket.SHUT_WR,)

        def recv_into(self, buffer: memoryview) -> int:
            if not self._chunks:
                return 0
            chunk = self._chunks.pop(0)
            buffer[: len(chunk)] = chunk
            return len(chunk)

        def close(self) -> None:
            return None

    monkeypatch.setattr(
        BACKEND_EXECUTION,
        "_backend_daemon_compile_request_bytes",
        wrapped_compile_request_bytes,
    )
    _enable_fake_backend_daemon_unix_socket(monkeypatch)
    monkeypatch.setattr(BACKEND_EXECUTION.socket, "socket", lambda *args: _FakeSocket())
    result = _compile_with_backend_daemon_non_wasm(
        Path("/tmp/fake.sock"),
        ir={"functions": [{"name": "heavy"}]},
        backend_output=backend_output,
        target_triple=None,
        cache_key="module-cache",
        function_cache_key="function-cache",
        config_digest="digest123",
        skip_module_output_if_synced=False,
        skip_function_output_if_synced=False,
        timeout=0.1,
    )

    assert result.ok is True
    assert calls == [(True, False)]


def test_compile_with_backend_daemon_fails_fast_when_daemon_dies_mid_request(
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
) -> None:
    backend_output = tmp_path / "output.o"

    class _FakeSocket:
        def __enter__(self) -> "_FakeSocket":
            return self

        def __exit__(self, exc_type: object, exc: object, tb: object) -> bool:
            return False

        def settimeout(self, timeout: float) -> None:
            assert timeout == 1.0

        def connect(self, address: str) -> None:
            assert address == str(tmp_path / "daemon.sock")

        def sendall(self, data: bytes) -> None:
            payload = json.loads(data)
            assert payload["jobs"][0]["id"] == "job0"

        def shutdown(self, how: int) -> None:
            assert how == socket.SHUT_WR

        def recv_into(self, buffer: memoryview) -> int:
            raise socket.timeout("timed out")

    socket_path = tmp_path / "daemon.sock"
    daemon_identity = _test_backend_daemon_identity(
        1234,
        socket_path=socket_path,
        project_root=tmp_path,
    )

    _enable_fake_backend_daemon_unix_socket(monkeypatch)
    monkeypatch.setattr(BACKEND_EXECUTION.socket, "socket", lambda *args: _FakeSocket())
    monkeypatch.setattr(
        BACKEND_EXECUTION,
        "_backend_daemon_identity_is_verified",
        lambda identity, **kwargs: False,
    )

    result = _compile_with_backend_daemon_non_wasm(
        socket_path,
        ir={"functions": []},
        backend_output=backend_output,
        target_triple=None,
        cache_key=None,
        function_cache_key=None,
        config_digest="digest123",
        skip_module_output_if_synced=False,
        skip_function_output_if_synced=False,
        timeout=None,
        daemon_identity=daemon_identity,
    )

    assert result.ok is False
    assert result.error == "backend daemon died while request was in flight"


def test_compile_with_backend_daemon_reports_missing_output_in_result(
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
) -> None:
    def _fake_request(
        socket_path: Path,
        data: bytes,
        *,
        timeout: float | None,
        daemon_identity: object | None = None,
        project_root: Path | None = None,
    ) -> tuple[dict[str, object], None]:
        del socket_path, data, timeout, daemon_identity, project_root
        return (
            {
                "ok": True,
                "jobs": [
                    {
                        "id": "job0",
                        "ok": True,
                        "output_written": True,
                    }
                ],
            },
            None,
        )

    monkeypatch.setattr(
        BACKEND_EXECUTION, "_backend_daemon_request_bytes", _fake_request
    )
    result = _compile_with_backend_daemon_non_wasm(
        Path("/tmp/fake.sock"),
        ir={"functions": []},
        backend_output=tmp_path / "definitely-missing-output.o",
        target_triple=None,
        cache_key=None,
        function_cache_key=None,
        config_digest=None,
        skip_module_output_if_synced=False,
        skip_function_output_if_synced=False,
        timeout=0.1,
    )

    assert result.ok is False
    assert result.error == "backend daemon reported success but output is missing"
    assert result.output_written is True
    assert result.output_exists is False


def test_backend_daemon_request_bytes_accumulates_partial_chunks(
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
) -> None:
    sent: list[bytes] = []

    class _FakeSocket:
        def __enter__(self) -> "_FakeSocket":
            return self

        def __exit__(self, exc_type: object, exc: object, tb: object) -> bool:
            return False

        def settimeout(self, timeout: float) -> None:
            assert timeout == 0.25

        def connect(self, address: str) -> None:
            assert address == str(tmp_path / "daemon.sock")

        def sendall(self, data: bytes) -> None:
            sent.append(data)

        def shutdown(self, how: int) -> None:
            assert how == socket.SHUT_WR

        def recv_into(self, buffer: memoryview) -> int:
            assert len(buffer) == 65536
            if not hasattr(self, "_chunks"):
                self._chunks = [b'{"ok":', b'true,"pong":false}', b""]
            chunk = self._chunks.pop(0)
            buffer[: len(chunk)] = chunk
            return len(chunk)

    _enable_fake_backend_daemon_unix_socket(monkeypatch)
    monkeypatch.setattr(BACKEND_EXECUTION.socket, "socket", lambda *args: _FakeSocket())

    response, err = BACKEND_EXECUTION._backend_daemon_request_bytes(
        tmp_path / "daemon.sock",
        _BACKEND_DAEMON_VERSION_REQUEST_BYTES,
        timeout=0.25,
    )

    assert err is None
    assert response == {"ok": True, "pong": False}
    assert sent == [_BACKEND_DAEMON_VERSION_REQUEST_BYTES]


def test_backend_daemon_request_bytes_waits_while_live_daemon_is_still_compiling(
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
) -> None:
    sent: list[bytes] = []
    identity_checks: list[int] = []
    socket_path = tmp_path / "daemon.sock"
    daemon_identity = _test_backend_daemon_identity(
        4321,
        socket_path=socket_path,
        project_root=tmp_path,
    )

    class _FakeSocket:
        def __enter__(self) -> "_FakeSocket":
            return self

        def __exit__(self, exc_type: object, exc: object, tb: object) -> bool:
            return False

        def settimeout(self, timeout: float) -> None:
            assert timeout == 1.0

        def connect(self, address: str) -> None:
            assert address == str(socket_path)

        def sendall(self, data: bytes) -> None:
            sent.append(data)

        def shutdown(self, how: int) -> None:
            assert how == socket.SHUT_WR

        def recv_into(self, buffer: memoryview) -> int:
            if not hasattr(self, "_steps"):
                self._steps = [
                    socket.timeout("still compiling"),
                    socket.timeout("still compiling"),
                    b'{"ok":true,"pong":false}',
                    b"",
                ]
            step = self._steps.pop(0)
            if isinstance(step, BaseException):
                raise step
            buffer[: len(step)] = step
            return len(step)

    def fake_identity_verified(
        identity: BACKEND_EXECUTION._BackendDaemonIdentity,
        **kwargs: object,
    ) -> bool:
        assert kwargs == {"allow_health_probe": False}
        identity_checks.append(identity.pid)
        return True

    _enable_fake_backend_daemon_unix_socket(monkeypatch)
    monkeypatch.setattr(BACKEND_EXECUTION.socket, "socket", lambda *args: _FakeSocket())
    monkeypatch.setattr(
        BACKEND_EXECUTION,
        "_backend_daemon_identity_is_verified",
        fake_identity_verified,
    )

    response, err = BACKEND_EXECUTION._backend_daemon_request_bytes(
        socket_path,
        _BACKEND_DAEMON_VERSION_REQUEST_BYTES,
        timeout=None,
        daemon_identity=daemon_identity,
    )

    assert err is None
    assert response == {"ok": True, "pong": False}
    assert sent == [_BACKEND_DAEMON_VERSION_REQUEST_BYTES]
    assert identity_checks == [4321, 4321]


def test_backend_daemon_request_bytes_rejects_whitespace_only_response(
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
) -> None:
    class _FakeSocket:
        def __enter__(self) -> "_FakeSocket":
            return self

        def __exit__(self, exc_type: object, exc: object, tb: object) -> bool:
            return False

        def settimeout(self, timeout: float) -> None:
            assert timeout == 0.25

        def connect(self, address: str) -> None:
            assert address == str(tmp_path / "daemon.sock")

        def sendall(self, data: bytes) -> None:
            assert data == _BACKEND_DAEMON_VERSION_REQUEST_BYTES

        def shutdown(self, how: int) -> None:
            assert how == socket.SHUT_WR

        def recv_into(self, buffer: memoryview) -> int:
            assert len(buffer) == 65536
            if not hasattr(self, "_chunks"):
                self._chunks = [b" \n\t", b""]
            chunk = self._chunks.pop(0)
            buffer[: len(chunk)] = chunk
            return len(chunk)

    _enable_fake_backend_daemon_unix_socket(monkeypatch)
    monkeypatch.setattr(BACKEND_EXECUTION.socket, "socket", lambda *args: _FakeSocket())

    response, err = BACKEND_EXECUTION._backend_daemon_request_bytes(
        tmp_path / "daemon.sock",
        _BACKEND_DAEMON_VERSION_REQUEST_BYTES,
        timeout=0.25,
    )

    assert response is None
    assert err == "backend daemon returned empty response"


def test_backend_daemon_request_bytes_reports_empty_response_with_identity_provenance(
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
) -> None:
    socket_path = tmp_path / "daemon.sock"
    identity = _test_backend_daemon_identity(
        4321,
        socket_path=socket_path,
        project_root=tmp_path,
        config_digest="digest123",
    )
    log_path = BACKEND_EXECUTION._backend_daemon_log_path(
        tmp_path,
        "dev-fast",
        config_digest="digest123",
    )
    log_path.write_text(
        "MOLT_BACKEND(daemon): compiling stdlib batch 35/35\n"
        "MOLT_BACKEND(daemon): compiling user function batch 8/41\n",
        encoding="utf-8",
    )

    class _FakeSocket:
        def __enter__(self) -> "_FakeSocket":
            return self

        def __exit__(self, exc_type: object, exc: object, tb: object) -> bool:
            return False

        def settimeout(self, timeout: float) -> None:
            assert timeout == 0.25

        def connect(self, address: str) -> None:
            assert address == str(socket_path)

        def sendall(self, data: bytes) -> None:
            assert data == _BACKEND_DAEMON_VERSION_REQUEST_BYTES

        def shutdown(self, how: int) -> None:
            assert how == socket.SHUT_WR

        def recv_into(self, buffer: memoryview) -> int:
            assert len(buffer) == 65536
            return 0

    _enable_fake_backend_daemon_unix_socket(monkeypatch)
    monkeypatch.setattr(BACKEND_EXECUTION.socket, "socket", lambda *args: _FakeSocket())
    monkeypatch.setattr(
        BACKEND_EXECUTION,
        "_backend_daemon_identity_is_verified",
        lambda identity, **kwargs: False,
    )

    response, err = BACKEND_EXECUTION._backend_daemon_request_bytes(
        socket_path,
        _BACKEND_DAEMON_VERSION_REQUEST_BYTES,
        timeout=0.25,
        daemon_identity=identity,
    )

    assert response is None
    assert err is not None
    assert "backend daemon returned empty response" in err
    assert "pid=4321" in err
    assert "verified_live=false" in err
    assert f"socket={socket_path}" in err
    assert f"log={log_path}" in err
    assert "compiling stdlib batch 35/35" in err
    assert "compiling user function batch 8/41" in err


def test_backend_daemon_request_bytes_ignores_redirect_file(
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
) -> None:
    sent: list[bytes] = []
    socket_path = tmp_path / "daemon.sock"
    socket_path.with_suffix(".redirect").write_text(
        str(tmp_path / "foreign.sock"), encoding="utf-8"
    )

    class _FakeSocket:
        def __enter__(self) -> "_FakeSocket":
            return self

        def __exit__(self, exc_type: object, exc: object, tb: object) -> bool:
            return False

        def settimeout(self, timeout: float) -> None:
            assert timeout == 0.25

        def connect(self, address: str) -> None:
            assert address == str(socket_path)

        def sendall(self, data: bytes) -> None:
            sent.append(data)

        def shutdown(self, how: int) -> None:
            assert how == socket.SHUT_WR

        def recv_into(self, buffer: memoryview) -> int:
            assert len(buffer) == 65536
            if not hasattr(self, "_chunks"):
                self._chunks = [b'{"ok":true}', b""]
            chunk = self._chunks.pop(0)
            buffer[: len(chunk)] = chunk
            return len(chunk)

    _enable_fake_backend_daemon_unix_socket(monkeypatch)
    monkeypatch.setattr(BACKEND_EXECUTION.socket, "socket", lambda *args: _FakeSocket())

    response, err = BACKEND_EXECUTION._backend_daemon_request_bytes(
        socket_path,
        _BACKEND_DAEMON_VERSION_REQUEST_BYTES,
        timeout=0.25,
    )

    assert err is None
    assert response == {"ok": True}
    assert sent == [_BACKEND_DAEMON_VERSION_REQUEST_BYTES]


def test_orphaned_backend_daemon_sweep_removes_dead_identity_and_legacy_pid(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    canonical_root = tmp_path / "target" / ".molt_state"
    daemon_root = canonical_root / "backend_daemon"
    daemon_root.mkdir(parents=True)
    legacy_pid_path = daemon_root / "molt-backend.dev-fast.alpha.legacy.pid"
    legacy_pid_path.write_text("9999\n", encoding="utf-8")
    backend_bin = tmp_path / "target" / "debug" / "molt-backend"
    socket_path = tmp_path / "daemon.sock"
    socket_path.write_text("", encoding="utf-8")
    identity_path = daemon_root / "molt-backend.dev-fast.alpha.deadbeef.identity.json"
    identity = _test_backend_daemon_identity(
        4321,
        socket_path=socket_path,
        project_root=tmp_path,
        backend_bin=backend_bin,
    )
    BACKEND_EXECUTION._write_backend_daemon_identity(identity_path, identity)
    alive = {4321: False}

    elsewhere = tmp_path / "elsewhere"
    elsewhere.mkdir()
    monkeypatch.chdir(elsewhere)
    monkeypatch.setattr(
        BACKEND_EXECUTION, "_build_state_root", lambda project_root: canonical_root
    )
    monkeypatch.setattr(
        molt_process_model, "pid_alive", lambda pid: alive.get(pid, False)
    )
    monkeypatch.setattr(
        BACKEND_EXECUTION,
        "_backend_daemon_process_command",
        lambda pid: f"{backend_bin} --daemon --socket {socket_path}",
    )

    cleaned = BACKEND_EXECUTION._sweep_orphaned_backend_daemon_locks(
        tmp_path,
        include_other_sessions=False,
    )

    assert cleaned == 2
    assert not identity_path.exists()
    assert not legacy_pid_path.exists()


def test_orphaned_backend_daemon_sweep_keeps_a_dead_daemons_successor_socket(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    canonical_root = tmp_path / "target" / ".molt_state"
    daemon_root = canonical_root / "backend_daemon"
    daemon_root.mkdir(parents=True)
    backend_bin = tmp_path / "target" / "debug" / "molt-backend"
    # The daemon retired and exited; a successor bound the same path.
    socket_path = tmp_path / "daemon.sock"
    socket_path.write_text("", encoding="utf-8")
    identity_path = daemon_root / "molt-backend.dev-fast.alpha.deadbeef.identity.json"
    identity = _test_backend_daemon_identity(
        4321,
        socket_path=socket_path,
        project_root=tmp_path,
        backend_bin=backend_bin,
    )
    BACKEND_EXECUTION._write_backend_daemon_identity(identity_path, identity)
    monkeypatch.setattr(
        BACKEND_EXECUTION, "_build_state_root", lambda project_root: canonical_root
    )
    monkeypatch.setattr(molt_process_model, "pid_alive", lambda pid: False)

    cleaned = BACKEND_EXECUTION._sweep_orphaned_backend_daemon_locks(
        tmp_path,
        include_other_sessions=False,
    )

    assert cleaned == 1
    assert not identity_path.exists()
    assert socket_path.exists(), "the successor daemon's socket was removed"


def test_sweep_orphaned_backend_daemon_locks_removes_dead_and_unverified_identity(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setenv("MOLT_EXT_ROOT", str(tmp_path / "artifacts"))
    monkeypatch.delenv("MOLT_BUILD_STATE_DIR", raising=False)
    project_root = tmp_path / "proj"
    project_root.mkdir()
    own_state = BACKEND_EXECUTION.build_state_root(
        project_root=project_root,
        cargo_target=project_root / "target",
        environment=os.environ,
    )
    own_root = own_state / "backend_daemon"
    own_root.mkdir(parents=True)
    sibling_target = project_root / "target" / "sessions" / "agent-x"
    sibling_target.mkdir(parents=True)
    sibling_root = (
        BACKEND_EXECUTION.build_state_root(
            project_root=project_root,
            cargo_target=sibling_target,
            environment=os.environ,
        )
        / "backend_daemon"
    )
    sibling_root.mkdir(parents=True)

    backend_bin = project_root / "target" / "debug" / "molt-backend"
    dead_identity_file = own_root / "molt-backend.dev-fast.dead.aaaa.identity.json"
    dead_socket = tmp_path / "actual-dead-daemon.sock"
    dead_socket.write_text("", encoding="utf-8")
    BACKEND_EXECUTION._write_backend_daemon_identity(
        dead_identity_file,
        _test_backend_daemon_identity(
            99999,
            socket_path=dead_socket,
            project_root=project_root,
            backend_bin=backend_bin,
        ),
    )

    sibling_dead = sibling_root / "molt-backend.release-fast.gone.bbbb.identity.json"
    BACKEND_EXECUTION._write_backend_daemon_identity(
        sibling_dead,
        _test_backend_daemon_identity(
            88888,
            socket_path=tmp_path / "sibling-dead.sock",
            project_root=project_root,
            backend_bin=backend_bin,
            cargo_profile="release-fast",
        ),
    )

    live_identity_file = own_root / "molt-backend.dev-fast.live.cccc.identity.json"
    BACKEND_EXECUTION._write_backend_daemon_identity(
        live_identity_file,
        _test_backend_daemon_identity(
            4242,
            socket_path=tmp_path / "live-daemon.sock",
            project_root=project_root,
            backend_bin=backend_bin,
        ),
    )

    unverified_identity_file = (
        own_root / "molt-backend.dev-fast.foreign.dddd.identity.json"
    )
    BACKEND_EXECUTION._write_backend_daemon_identity(
        unverified_identity_file,
        _test_backend_daemon_identity(
            5252,
            socket_path=tmp_path / "foreign-daemon.sock",
            project_root=project_root,
            backend_bin=backend_bin,
        ),
    )

    malformed = own_root / "molt-backend.dev-fast.bad.eeee.identity.json"
    malformed.write_text("not-json\n", encoding="utf-8")

    legacy_pid_file = own_root / "molt-backend.dev-fast.legacy.ffff.pid"
    legacy_pid_file.write_text("4242\n", encoding="utf-8")

    monkeypatch.setattr(
        BACKEND_EXECUTION,
        "_build_state_root",
        lambda root: own_state,
    )

    def fake_pid_alive(pid: int) -> bool:
        return pid in {4242, 5252}

    monkeypatch.setattr(molt_process_model, "pid_alive", fake_pid_alive)
    monkeypatch.setattr(
        BACKEND_EXECUTION,
        "_backend_daemon_identity_process_matches",
        lambda identity: identity.pid == 4242,
    )

    cleaned = BACKEND_EXECUTION._sweep_orphaned_backend_daemon_locks(project_root)
    assert cleaned == 5

    assert not dead_identity_file.exists()
    # The sweep cannot tell a crashed daemon's socket from a successor's; the
    # next start at that path probes it before removing it.
    assert dead_socket.exists()
    assert not sibling_dead.exists()
    assert not unverified_identity_file.exists()
    assert not malformed.exists()
    assert not legacy_pid_file.exists()
    assert live_identity_file.exists()


def test_sweep_projects_only_known_canonical_sibling_control_roots(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    from molt.build_state_layout import build_state_root

    project = tmp_path / "repo"
    sibling_target = project / "target" / "sessions" / "agent-x"
    sibling_target.mkdir(parents=True)
    artifact = tmp_path / "canonical"
    monkeypatch.setenv("MOLT_EXT_ROOT", str(artifact))
    monkeypatch.delenv("MOLT_BUILD_STATE_DIR", raising=False)
    monkeypatch.setattr(
        BACKEND_EXECUTION,
        "_build_state_root",
        lambda _root: artifact / "tmp" / "build-control" / "own",
    )
    sibling = (
        build_state_root(
            project_root=project,
            cargo_target=sibling_target,
            environment=os.environ,
        )
        / "backend_daemon"
    )
    sibling.mkdir(parents=True)
    stale = sibling / "stale.pid"
    stale.write_text("0\n", encoding="utf-8")
    unknown = artifact / "tmp" / "build-control" / "unknown" / "backend_daemon"
    unknown.mkdir(parents=True)
    foreign = unknown / "foreign.pid"
    foreign.write_text("0\n", encoding="utf-8")

    assert BACKEND_EXECUTION._sweep_orphaned_backend_daemon_locks(project) == 1
    assert not stale.exists()
    assert foreign.exists()


def test_rotate_backend_daemon_log_if_large_rotates_above_threshold(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    log_path = tmp_path / "daemon.log"
    monkeypatch.setenv("MOLT_BACKEND_DAEMON_LOG_MAX_BYTES", "16")
    log_path.write_bytes(b"x" * 64)
    cli_backend_daemon_logs._rotate_backend_daemon_log_if_large(log_path)
    assert not log_path.exists()
    assert (log_path.with_name("daemon.log.old")).exists()


def test_rotate_backend_daemon_log_if_large_keeps_small_log(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    log_path = tmp_path / "daemon.log"
    monkeypatch.setenv("MOLT_BACKEND_DAEMON_LOG_MAX_BYTES", "1024")
    log_path.write_bytes(b"under-threshold")
    cli_backend_daemon_logs._rotate_backend_daemon_log_if_large(log_path)
    assert log_path.exists()
    assert log_path.read_bytes() == b"under-threshold"
    assert not (log_path.with_name("daemon.log.old")).exists()


def test_backend_daemon_log_tail_mark_and_since_are_bounded(tmp_path: Path) -> None:
    log_path = tmp_path / "daemon.log"
    log_path.write_text("one\ntwo\nthree\n", encoding="utf-8")

    assert (
        cli_backend_daemon_logs._backend_daemon_log_tail(log_path, max_lines=2)
        == "two\nthree"
    )
    mark = cli_backend_daemon_logs._backend_daemon_log_mark(log_path)

    with log_path.open("a", encoding="utf-8") as handle:
        handle.write("four\n")

    assert cli_backend_daemon_logs._backend_daemon_log_since(log_path, mark) == "four"
    truncated = cli_backend_daemon_logs._backend_daemon_log_since(
        log_path, 0, max_bytes=9
    )
    assert truncated is not None
    assert truncated.startswith(
        f"...(daemon log relay dropped bytes 0-14 of {log_path};"
    )
    assert "four" in truncated


def test_backend_daemon_log_interval_excludes_concurrent_appends(
    tmp_path: Path,
) -> None:
    log_path = tmp_path / "daemon.log"
    log_path.write_bytes(b"one\ntwo\nthree\n")

    def open_after_append(mode: str):
        with log_path.open("ab") as writer:
            writer.write(b"another request\n" * 100)
        return log_path.open(mode)

    observed_log = SimpleNamespace(stat=log_path.stat, open=open_after_append)
    relayed = cli_backend_daemon_logs._backend_daemon_log_since(
        observed_log, 0, max_bytes=11
    )
    assert relayed is not None
    marker, _, text = relayed.partition("\n")
    assert marker.startswith("...(daemon log relay dropped bytes 0-4 of ")
    assert text == "two\nthree"


def test_backend_daemon_log_tail_bounds_file_bytes(tmp_path: Path) -> None:
    log_path = tmp_path / "daemon.log"
    budget = cli_backend_daemon_logs._BACKEND_DAEMON_VERBOSE_LOG_MAX_BYTES
    with log_path.open("wb") as writer:
        writer.seek(4 * budget)
        writer.write(b"\nrecent one\nrecent two\n")
    read_bytes = []

    class Reader(io.BufferedReader):
        def read(self, size: int = -1) -> bytes:
            data = super().read(size)
            read_bytes.append(len(data))
            return data

    def read_text(**kwargs):
        text = log_path.read_text(**kwargs)
        read_bytes.append(len(text.encode("utf-8")))
        return text

    observed_log = SimpleNamespace(
        stat=log_path.stat,
        open=lambda mode: Reader(log_path.open(mode, buffering=0)),
        read_text=read_text,
    )
    assert (
        cli_backend_daemon_logs._backend_daemon_log_tail(observed_log, max_lines=2)
        == "recent one\nrecent two"
    )
    assert read_bytes and sum(read_bytes) <= budget


def test_backend_daemon_output_sync_track_artifact_state(
    tmp_path: Path,
) -> None:
    output_artifact = tmp_path / "dist" / "output.o"
    output_artifact.parent.mkdir(parents=True)
    output_artifact.write_bytes(native_relocatable_object(symbols=("molt_main",)))
    state_path = cli_artifact_sync._artifact_sync_state_path(tmp_path, output_artifact)
    state_path.parent.mkdir(parents=True, exist_ok=True)
    cli_artifact_sync._write_artifact_sync_state(
        state_path,
        source_key=cli_backend_cache._backend_artifact_source_key(
            "module-key",
            stdlib_object_cache_key=None,
            artifact_contract=resolve_backend_artifact_contract(
                target=admit_target("native"), emit_mode="obj"
            ),
        ),
        tier="module",
        artifact=output_artifact,
    )

    synced = cli_backend_cache._backend_daemon_output_sync(
        tmp_path,
        output_artifact,
        artifact_contract=resolve_backend_artifact_contract(
            target=admit_target("native"), emit_mode="obj"
        ),
        cache_key="module-key",
        function_cache_key="function-key",
    )

    assert synced is not None and synced.tier == "module"


def test_backend_daemon_output_sync_uses_known_sync_state_without_reread(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    output_artifact = tmp_path / "dist" / "output.o"
    output_artifact.parent.mkdir(parents=True)
    output_artifact.write_bytes(native_relocatable_object(symbols=("molt_main",)))
    state_path = cli_artifact_sync._artifact_sync_state_path(tmp_path, output_artifact)
    state_path.parent.mkdir(parents=True, exist_ok=True)
    cli_artifact_sync._write_artifact_sync_state(
        state_path,
        source_key=cli_backend_cache._backend_artifact_source_key(
            "module-key",
            stdlib_object_cache_key=None,
            artifact_contract=resolve_backend_artifact_contract(
                target=admit_target("native"), emit_mode="obj"
            ),
        ),
        tier="module",
        artifact=output_artifact,
    )
    state = cli_artifact_sync._read_artifact_sync_state(state_path)
    assert state is not None
    output_stat = output_artifact.stat()

    def fail_read(path: Path) -> dict[str, object] | None:
        raise AssertionError(f"unexpected sync-state read: {path}")

    monkeypatch.setattr(BACKEND_CACHE, "_read_artifact_sync_state", fail_read)

    synced = cli_backend_cache._backend_daemon_output_sync(
        tmp_path,
        output_artifact,
        artifact_contract=resolve_backend_artifact_contract(
            target=admit_target("native"), emit_mode="obj"
        ),
        cache_key="module-key",
        function_cache_key="function-key",
        state_path=state_path,
        state=state,
        output_stat=output_stat,
    )

    assert synced is not None and synced.tier == "module"


def test_backend_daemon_output_sync_rejects_missing_shared_stdlib(
    tmp_path: Path,
) -> None:
    output_artifact = tmp_path / "dist" / "output.o"
    output_artifact.parent.mkdir(parents=True)
    output_artifact.write_bytes(
        static_archive_bytes(native_relocatable_object(symbols=("molt_main",)))
    )
    state_path = cli_artifact_sync._artifact_sync_state_path(tmp_path, output_artifact)
    state_path.parent.mkdir(parents=True, exist_ok=True)
    cli_artifact_sync._write_artifact_sync_state(
        state_path,
        source_key=cli_backend_cache._backend_artifact_source_key(
            "module-key",
            stdlib_object_cache_key=None,
            artifact_contract=resolve_backend_artifact_contract(
                target=admit_target("native"), emit_mode="bin"
            ),
        ),
        tier="module",
        artifact=output_artifact,
    )

    synced = cli_backend_cache._backend_daemon_output_sync(
        tmp_path,
        output_artifact,
        artifact_contract=resolve_backend_artifact_contract(
            target=admit_target("native"), emit_mode="bin"
        ),
        cache_key="module-key",
        function_cache_key="function-key",
        stdlib_object_path=tmp_path / "cache" / "stdlib_shared_test.o",
        stdlib_object_cache_key="stdlib-key",
    )

    assert synced is None


def test_read_artifact_sync_state_reuses_process_cache(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    output_artifact = tmp_path / "dist" / "output.o"
    output_artifact.parent.mkdir(parents=True)
    output_artifact.write_bytes(b"artifact")
    state_path = cli_artifact_sync._artifact_sync_state_path(tmp_path, output_artifact)
    state_path.parent.mkdir(parents=True, exist_ok=True)
    cli_artifact_sync._ARTIFACT_SYNC_STATE_CACHE.clear()
    cli_artifact_sync._write_artifact_sync_state(
        state_path,
        source_key="module-key",
        tier="module",
        artifact=output_artifact,
    )

    first = cli_artifact_sync._read_artifact_sync_state(state_path)
    observed = output_artifact.stat()
    assert first == {
        "version": 5,
        "source_key": "module-key",
        "tier": "module",
        "size": len(b"artifact"),
        "sha256": hashlib.sha256(b"artifact").hexdigest(),
        "generation": [
            observed.st_ino,
            observed.st_mode,
            observed.st_size,
            observed.st_mtime_ns,
            observed.st_ctime_ns,
        ],
        "emission_origin": None,
    }

    def fail_read_text(*args: object, **kwargs: object) -> str:
        raise AssertionError("unexpected sync-state file read")

    monkeypatch.setattr(Path, "read_text", fail_read_text)
    second = cli_artifact_sync._read_artifact_sync_state(state_path)

    assert first == second
    assert first is second
    assert second is not None
    assert second["source_key"] == "module-key"


def test_read_cached_json_object_reuses_same_payload_instance(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    cache_path = tmp_path / "cache" / "payload.json"
    cache_path.parent.mkdir(parents=True, exist_ok=True)
    cli_json_cache._PERSISTED_JSON_OBJECT_CACHE.clear()
    cli_json_cache._write_cached_json_object(cache_path, {"version": 1, "hash": "abc"})

    first = cli_json_cache._read_cached_json_object(cache_path)

    def fail_capture(*args: object, **kwargs: object) -> str:
        raise AssertionError("unexpected cached-json file read")

    monkeypatch.setattr(cli_json_cache, "capture_stable_regular_file", fail_capture)
    second = cli_json_cache._read_cached_json_object(cache_path)

    assert first == second
    assert first is second
    assert second is not None
    assert second["hash"] == "abc"


def test_write_cached_json_object_creates_parent_directories(tmp_path: Path) -> None:
    cache_path = tmp_path / "nested" / "cache" / "payload.json"
    cli_json_cache._PERSISTED_JSON_OBJECT_CACHE.clear()

    cli_json_cache._write_cached_json_object(cache_path, {"version": 1, "hash": "abc"})

    assert cache_path.exists()
    assert json.loads(cache_path.read_text(encoding="utf-8")) == {
        "version": 1,
        "hash": "abc",
    }


@pytest.mark.parametrize("raw", [b"not JSON", b"\xff", b"[]"])
def test_malformed_cache_candidate_memo_avoids_repeated_reads(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, raw: bytes
) -> None:
    cache_path = tmp_path / "candidate.json"
    cache_path.write_bytes(raw)
    assert cli_json_cache._read_cached_json_object(cache_path) is None

    def unexpected(*_args, **_kwargs):
        raise AssertionError("unchanged malformed candidate must remain a memo miss")

    monkeypatch.setattr(cli_json_cache, "capture_stable_regular_file", unexpected)
    assert cli_json_cache._read_cached_json_object(cache_path) is None


def test_cache_candidate_cap_applies_before_warm_lookup(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    cache_path = tmp_path / "candidate.json"
    cache_path.write_bytes(b'{"key":1}')
    assert cli_json_cache._read_cached_json_object(cache_path) == {"key": 1}

    def unexpected(*_args, **_kwargs):
        raise AssertionError("warm cap refusal must not read the candidate")

    monkeypatch.setattr(cli_json_cache, "capture_stable_regular_file", unexpected)
    assert cli_json_cache._read_cached_json_object(cache_path, max_bytes=8) is None
    assert cache_path not in cli_json_cache._PERSISTED_JSON_OBJECT_CACHE


def test_cache_candidate_cap_uses_captured_size_under_stale_hint(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    cache_path = tmp_path / "candidate.json"
    cache_path.write_bytes(b"{}")
    hint = cache_path.lstat()
    capture = cli_json_cache.capture_stable_regular_file

    def grow_before_capture(path, **kwargs):
        path.write_bytes(b'{"key":"larger captured generation"}')
        return capture(path, **kwargs)

    monkeypatch.setattr(
        cli_json_cache, "capture_stable_regular_file", grow_before_capture
    )
    assert cli_json_cache._read_cached_json_object(cache_path) == {
        "key": "larger captured generation"
    }
    lstat = Path.lstat

    def stale_hint(path):
        return hint if path == cache_path else lstat(path)

    monkeypatch.setattr(Path, "lstat", stale_hint)
    assert cli_json_cache._read_cached_json_object(cache_path, max_bytes=2) is None


def test_cache_publication_invalidates_own_payload_before_peer_read(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    cache_path = tmp_path / "candidate.json"
    cli_json_cache._write_cached_json_object(cache_path, {"owner": "old"})
    assert cli_json_cache._read_cached_json_object(cache_path) == {"owner": "old"}
    write = cli_json_cache._atomic_write_json

    def peer_replaces_after_write(path, payload, **kwargs):
        write(path, payload, **kwargs)
        peer = path.with_suffix(".peer")
        peer.write_bytes(b'{"owner":"peer"}')
        peer.replace(path)

    monkeypatch.setattr(cli_json_cache, "_atomic_write_json", peer_replaces_after_write)
    cli_json_cache._write_cached_json_object(cache_path, {"owner": "ours"})
    assert cache_path not in cli_json_cache._PERSISTED_JSON_OBJECT_CACHE
    assert cli_json_cache._read_cached_json_object(cache_path) == {"owner": "peer"}


def test_source_hash_cache_invalid_utf8_is_a_miss(tmp_path: Path) -> None:
    cache_path = tmp_path / "source-hash.json"
    cache_path.write_bytes(b"\xff")
    assert cli_module_source._read_source_hash_cache_payload(cache_path) is None


@pytest.mark.parametrize("malformation", ["utf8", "nesting", "integer-limit"])
@pytest.mark.parametrize(
    "reader", ["generic", "source-hash", "tooling", "receipt", "partition", "symbols"]
)
def test_optional_cache_json_decode_failures_are_misses(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    reader: str,
    malformation: str,
) -> None:
    from molt.cli import python_source_closure as tooling

    if malformation == "utf8":
        raw = b"\xff"
        error = UnicodeDecodeError
    elif malformation == "nesting":
        # CPython's C decoder limit need not equal Python's recursion limit.
        depth = 10_000
        raw = b'{"value":' + b"[" * depth + b"0" + b"]" * depth + b"}"
        error = RecursionError
    else:
        limit = sys.get_int_max_str_digits()
        if limit == 0:
            pytest.skip("host interpreter explicitly disables decimal decode limits")
        raw = b'{"value":' + b"1" * (limit + 1) + b"}"
        error = ValueError
    # The independent parser establishes that these bytes actually exercise the
    # exception family, rather than a cache schema or non-object rejection.
    with pytest.raises(error):
        json.loads(raw)

    monkeypatch.setenv("MOLT_CACHE", str(tmp_path / "cache"))
    _clear_molt_home_caches()
    object_path = tmp_path / "stdlib.a"
    cache_path = (
        tooling.python_source_closure_cache_path(tmp_path)
        if reader == "tooling"
        else BACKEND_CACHE._stdlib_object_partition_manifest_sidecar_path(object_path)
        if reader == "partition"
        else BACKEND_CACHE._stdlib_object_symbol_contract_sidecar_path(object_path)
        if reader == "symbols"
        else tmp_path / "candidate.json"
    )
    cache_path.parent.mkdir(parents=True, exist_ok=True)
    cache_path.write_bytes(raw)
    if reader == "generic":
        assert cli_json_cache._read_cached_json_object(cache_path) is None

        def unexpected(*_args, **_kwargs):
            raise AssertionError("malformed candidate must reuse the memoized miss")

        monkeypatch.setattr(cli_json_cache, "capture_stable_regular_file", unexpected)
        assert cli_json_cache._read_cached_json_object(cache_path) is None
    elif reader == "source-hash":
        assert cli_module_source._read_source_hash_cache_payload(cache_path) is None
    elif reader == "tooling":
        assert tooling._read_graph_cache(tmp_path) == ({}, True)
    elif reader == "receipt":
        assert cli_artifact_sync._read_artifact_sync_state(cache_path) is None
    elif reader == "partition":
        assert BACKEND_CACHE._read_shared_stdlib_partition_facts(object_path) is None
    else:
        digest = hashlib.sha256(b"fixture").hexdigest()
        assert not BACKEND_CACHE._shared_stdlib_symbol_contract_matches(
            object_path,
            stdlib_object_cache_key=digest,
            stdlib_object_manifest="fixture-manifest",
            stdlib_modules=("molt_main",),
            object_digest=digest,
            partition_manifest_digest=digest,
            target_triple="x86_64-unknown-linux-gnu",
        )


def test_atomic_write_text_failure_preserves_existing_destination(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    cache_path = tmp_path / "cache" / "payload.json"
    cache_path.parent.mkdir(parents=True)
    cache_path.write_text('{"version":0}\n', encoding="utf-8")

    def fail_replace(src: object, dst: object) -> None:
        del src, dst
        raise OSError("simulated atomic replace failure")

    monkeypatch.setattr(ATOMIC_IO.file_publication, "durable_replace", fail_replace)

    with pytest.raises(OSError, match="simulated atomic replace failure"):
        ATOMIC_IO._atomic_write_text(cache_path, '{"version":1}\n')

    assert cache_path.read_text(encoding="utf-8") == '{"version":0}\n'
    assert list(cache_path.parent.glob(f".{cache_path.name}.*.tmp")) == []


def test_atomic_write_bytes_failure_preserves_existing_destination(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    artifact_path = tmp_path / "cache" / "payload.bin"
    artifact_path.parent.mkdir(parents=True)
    artifact_path.write_bytes(b"old")

    def fail_replace(src: object, dst: object) -> None:
        del src, dst
        raise OSError("simulated atomic replace failure")

    monkeypatch.setattr(ATOMIC_IO.file_publication, "durable_replace", fail_replace)

    with pytest.raises(OSError, match="simulated atomic replace failure"):
        ATOMIC_IO._atomic_write_bytes(artifact_path, b"new")

    assert artifact_path.read_bytes() == b"old"
    assert list(artifact_path.parent.glob(f".{artifact_path.name}.*.tmp")) == []


def test_emitted_ir_preserves_exact_backend_control_flow(tmp_path: Path) -> None:
    # These IDs deliberately overlap across distinct label/state domains. An
    # emitter which renumbers just jump/check/label silently breaks the handler
    # and suspension references, even though its JSON still parses.
    ir = {
        "functions": [
            {
                "name": "poll",
                "return_abi": "value",
                "params": ["frame"],
                "ops": [
                    {"kind": "state_switch", "state_targets": [[37, 81]]},
                    {"kind": "try_start", "value": 42},
                    {
                        "kind": "check_exception",
                        "exception_edge": "origin",
                        "value": 42,
                    },
                    {
                        "kind": "async_work_poll",
                        "exception_edge": "origin",
                        "value": 42,
                    },
                    {"kind": "state_set", "value": 37},
                    {"kind": "ret", "args": ["frame"]},
                    {"kind": "state_label", "value": 81},
                    {"kind": "try_end", "value": 42},
                    {"kind": "label", "value": 42},
                    {"kind": "jump", "value": 81},
                ],
            }
        ],
        "module_registry": {"init_symbols": ["init"]},
    }
    original = json.loads(json.dumps(ir))
    output = tmp_path / "backend-input.json"
    assert (
        BACKEND_IR._write_emitted_ir(output, ir, validate_inputs=lambda: None) is None
    )
    assert json.loads(output.read_text(encoding="utf-8")) == original
    assert ir == original


def test_publication_sidecar_writers_use_atomic_temp_siblings(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    original_replace = ATOMIC_IO.file_publication.durable_replace
    replaced_paths: list[tuple[Path, Path]] = []

    def record_replace(src: object, dst: object) -> None:
        src_path = Path(src)
        dst_path = Path(dst)
        replaced_paths.append((src_path, dst_path))
        original_replace(src, dst)

    monkeypatch.setattr(ATOMIC_IO.file_publication, "durable_replace", record_replace)

    wasm_path = tmp_path / "wasm" / "app.wasm"
    wasm_path.parent.mkdir(parents=True)
    wasm_path.write_bytes(b"\0asm")
    generated_text_path = tmp_path / "generated" / "module.py"
    ATOMIC_IO._write_text_if_changed(generated_text_path, "value = 1\n")

    diagnostics_path = tmp_path / "logs" / "diagnostics.json"
    cli_build_diagnostics._emit_build_diagnostics(
        diagnostics={"total_sec": 1.0},
        diagnostics_path=diagnostics_path,
        json_output=True,
    )

    emitted_ir_path = tmp_path / "logs" / "ir.json"
    assert (
        BACKEND_IR._write_emitted_ir(
            emitted_ir_path,
            {"functions": [{"name": "main", "return_abi": "value", "ops": []}]},
            validate_inputs=lambda: None,
        )
        is None
    )

    cli_non_native_output._generate_snapshot_header(
        output_wasm=wasm_path,
        target_profile="edge",
        resolved_capability_policy=CapabilityManifest(
            allow=["fs.bundle.read"]
        ).resolve(),
        verbose=False,
    )

    validate_summary_path = tmp_path / "logs" / "validate.json"
    ATOMIC_IO._write_json_sidecar(validate_summary_path, {"ok": True})

    signature_path = tmp_path / "dist" / "pkg.sig"
    ATOMIC_IO._atomic_write_bytes(signature_path, b"signature")

    expected_dests = {
        generated_text_path,
        diagnostics_path,
        emitted_ir_path,
        wasm_path.parent / "molt.snapshot.json",
        validate_summary_path,
        signature_path,
    }
    assert {dst for _src, dst in replaced_paths} == expected_dests
    assert all(
        src.parent == dst.parent
        and src.name.startswith(".molt-write-")
        and src.name.endswith(".tmp")
        for src, dst in replaced_paths
    )
    assert list(tmp_path.rglob(".*.tmp")) == []


def test_persisted_json_and_sync_writers_use_atomic_temp_siblings(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    cache_path = tmp_path / "cache" / "payload.json"
    state_path = tmp_path / "cache" / "state.json"
    artifact_path = tmp_path / "cache" / "artifact.o"
    artifact_path.parent.mkdir(parents=True, exist_ok=True)
    artifact_path.write_bytes(b"artifact")
    original_replace = ATOMIC_IO.file_publication.atomic_replace
    replaced_paths: list[tuple[Path, Path]] = []

    def record_replace(
        src: object,
        dst: object,
        *,
        durability=ATOMIC_IO.file_publication.PublicationDurability.DURABLE,
    ) -> None:
        src_path = Path(src)
        dst_path = Path(dst)
        if src_path in {cache_path, state_path}:
            raise AssertionError(f"direct destination replace source: {src_path}")
        replaced_paths.append((src_path, dst_path))
        original_replace(src, dst, durability=durability)

    monkeypatch.setattr(ATOMIC_IO.file_publication, "atomic_replace", record_replace)

    cli_json_cache._write_cached_json_object(cache_path, {"version": 1, "hash": "abc"})
    cli_artifact_sync._write_artifact_sync_state(
        state_path, source_key="abc", tier="module", artifact=artifact_path
    )

    assert json.loads(cache_path.read_text(encoding="utf-8"))["hash"] == "abc"
    assert json.loads(state_path.read_text(encoding="utf-8"))["source_key"] == "abc"
    assert {dst for _src, dst in replaced_paths} == {cache_path, state_path}
    assert all(
        src.name.startswith(".") and src.name.endswith(".tmp")
        for src, _dst in replaced_paths
    )
    assert list(cache_path.parent.glob(".*.tmp")) == []


def test_source_hash_cache_write_uses_unique_atomic_temp_siblings(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    cache_path = tmp_path / "cache" / "source.json"
    original_replace = ATOMIC_IO.file_publication.atomic_replace
    replaced_sources: list[Path] = []

    def record_replace(src: object, dst: object, *, durability) -> None:
        assert Path(dst) == cache_path
        assert (
            durability
            is ATOMIC_IO.file_publication.PublicationDurability.RECONSTRUCTIBLE
        )
        replaced_sources.append(Path(src))
        original_replace(src, dst, durability=durability)

    monkeypatch.setattr(ATOMIC_IO.file_publication, "atomic_replace", record_replace)

    cli_module_source._write_source_hash_cache_payload(cache_path, {"hash": "a"})
    cli_module_source._write_source_hash_cache_payload(cache_path, {"hash": "b"})

    assert json.loads(cache_path.read_text(encoding="utf-8")) == {"hash": "b"}
    assert len(replaced_sources) == 2
    assert replaced_sources[0] != replaced_sources[1]
    assert all(
        path.parent == cache_path.parent and path.name.endswith(".tmp")
        for path in replaced_sources
    )
    assert not (cache_path.parent / "source.json.tmp").exists()
    assert list(cache_path.parent.glob(".*.tmp")) == []


def test_shared_cache_lock_is_cache_rooted_and_session_independent(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    cache_root = tmp_path / "cache"
    explicit_cache_root = tmp_path / "explicit-cache"
    env_cache_root = tmp_path / "env-cache"
    monkeypatch.setenv("MOLT_CACHE", str(cache_root))
    molt_default_paths._default_user_state_cached.cache_clear()
    from molt.file_locks import _shared_cache_lock

    monkeypatch.setenv("MOLT_SESSION_ID", "session-a")
    with _shared_cache_lock("compile.abc123"):
        assert (cache_root / "locks" / "compile.abc123.lock").exists()

    monkeypatch.setenv("MOLT_SESSION_ID", "session-b")
    with _shared_cache_lock("compile.abc123"):
        assert (cache_root / "locks" / "compile.abc123.lock").exists()

    assert not (cache_root / "locks" / "compile.abc123.session-a.lock").exists()
    assert not (cache_root / "locks" / "compile.abc123.session-b.lock").exists()

    monkeypatch.setenv("MOLT_CACHE", str(env_cache_root))
    molt_default_paths._default_user_state_cached.cache_clear()
    with _shared_cache_lock("compile.explicit", cache_root=explicit_cache_root):
        assert (explicit_cache_root / "locks" / "compile.explicit.lock").exists()
    assert not (env_cache_root / "locks" / "compile.explicit.lock").exists()


def test_read_cached_artifact_keeps_invalid_shared_cache_entry(tmp_path: Path) -> None:
    cache_path = tmp_path / "vendor" / "artifact.whl"
    cache_path.parent.mkdir(parents=True)
    cache_path.write_bytes(b"invalid")

    assert cli_deps._read_cached_artifact(cache_path, "0" * 64) is None
    assert cache_path.read_bytes() == b"invalid"


def test_write_cached_artifact_uses_unique_atomic_temp_sibling(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    cache_path = tmp_path / "vendor" / "artifact.whl"
    replaced_sources: list[Path] = []
    original_replace = ATOMIC_IO.file_publication.durable_replace

    def record_replace(src: object, dst: object) -> None:
        assert Path(dst) == cache_path
        replaced_sources.append(Path(src))
        original_replace(src, dst)

    monkeypatch.setattr(ATOMIC_IO.file_publication, "durable_replace", record_replace)

    cli_deps._write_cached_artifact(cache_path, b"first")
    cli_deps._write_cached_artifact(cache_path, b"second")

    assert cache_path.read_bytes() == b"second"
    assert len(replaced_sources) == 2
    assert replaced_sources[0] != replaced_sources[1]
    assert all(
        path.parent == cache_path.parent and path.name.endswith(".tmp")
        for path in replaced_sources
    )
    assert not (cache_path.parent / "artifact.whl.tmp").exists()
    assert list(cache_path.parent.glob(".*.tmp")) == []


def test_replace_directory_tree_from_source_publishes_prepared_tree(
    tmp_path: Path,
) -> None:
    src = tmp_path / "src"
    dest = tmp_path / "dest"
    src.mkdir()
    dest.mkdir()
    (src / "new.txt").write_text("new", encoding="utf-8")
    (dest / "old.txt").write_text("old", encoding="utf-8")

    cli_non_native_output._replace_directory_tree_from_source(src, dest)

    assert not (dest / "old.txt").exists()
    assert (dest / "new.txt").read_text(encoding="utf-8") == "new"
    assert list(tmp_path.glob(".dest.*.tmp")) == []
    assert list(tmp_path.glob(".dest.*.old")) == []

    wrapper_src = tmp_path / "wrapper-src"
    wrapper_dest = tmp_path / "wrapper-dest"
    wrapper_src.mkdir()
    wrapper_dest.mkdir()
    (wrapper_src / "wrapped.txt").write_text("wrapped", encoding="utf-8")

    cli_deps._replace_directory_tree_from_source(wrapper_src, wrapper_dest)

    assert (wrapper_dest / "wrapped.txt").read_text(encoding="utf-8") == "wrapped"


def test_replace_directory_tree_from_source_restores_previous_tree_on_publish_failure(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    src = tmp_path / "src"
    dest = tmp_path / "dest"
    src.mkdir()
    dest.mkdir()
    (src / "new.txt").write_text("new", encoding="utf-8")
    (dest / "old.txt").write_text("old", encoding="utf-8")
    original_replace = os.replace

    def fail_temp_publish(src_arg: object, dst_arg: object) -> None:
        src_path = Path(src_arg)
        if src_path.name.startswith(".dest.") and src_path.name.endswith(".tmp"):
            raise OSError("publish failed")
        original_replace(src_arg, dst_arg)

    install_module_view(
        monkeypatch, "os", os, cli_non_native_output, replace=fail_temp_publish
    )

    with pytest.raises(OSError, match="publish failed"):
        cli_non_native_output._replace_directory_tree_from_source(src, dest)

    assert (dest / "old.txt").read_text(encoding="utf-8") == "old"
    assert not (dest / "new.txt").exists()
    assert list(tmp_path.glob(".dest.*.tmp")) == []
    assert list(tmp_path.glob(".dest.*.old")) == []


def test_stage_backend_output_and_caches_promotes_module_cache(
    tmp_path: Path,
) -> None:
    backend_output = tmp_path / "backend.o"
    backend_output.write_bytes(native_relocatable_object(symbols=("molt_main",)))
    output_artifact = tmp_path / "dist" / "output.o"
    cache_path = tmp_path / "cache" / "module.o"
    function_cache_path = tmp_path / "cache" / "function.o"
    warnings: list[str] = []

    err = cli_backend_cache._stage_backend_output_and_caches(
        tmp_path,
        backend_output,
        output_artifact,
        artifact_contract=resolve_backend_artifact_contract(
            target=admit_target("native"), emit_mode="obj"
        ),
        cache_path=cache_path,
        cache_key="module-key",
        stdlib_object_cache_key=None,
        function_cache_path=function_cache_path,
        warnings=warnings,
    ).error

    assert err is None
    assert warnings == []
    assert output_artifact.read_bytes() == native_relocatable_object(
        symbols=("molt_main",)
    )
    assert cache_path.read_bytes() == native_relocatable_object(symbols=("molt_main",))
    assert function_cache_path.read_bytes() == native_relocatable_object(
        symbols=("molt_main",)
    )
    assert not backend_output.exists()


def test_stage_backend_output_and_caches_refuses_an_evictable_cache_as_required_output(
    tmp_path: Path,
) -> None:
    cache_path = tmp_path / "cache" / "module.o"
    cache_path.parent.mkdir(parents=True)
    cache_path.write_bytes(native_relocatable_object(symbols=("molt_main",)))
    output_artifact = tmp_path / "dist" / "output.o"
    function_cache_path = tmp_path / "cache" / "function.o"
    warnings: list[str] = []

    err = cli_backend_cache._stage_backend_output_and_caches(
        tmp_path,
        cache_path,
        output_artifact,
        artifact_contract=resolve_backend_artifact_contract(
            target=admit_target("native"), emit_mode="obj"
        ),
        cache_path=cache_path,
        cache_key="module-key",
        stdlib_object_cache_key=None,
        function_cache_path=function_cache_path,
        warnings=warnings,
    ).error

    assert err is not None and "must be build-owned" in err
    assert warnings == []
    assert cache_path.read_bytes() == native_relocatable_object(symbols=("molt_main",))
    assert not output_artifact.exists()
    assert not function_cache_path.exists()


def test_stage_backend_output_and_caches_preserves_existing_module_cache(
    tmp_path: Path,
) -> None:
    new_artifact = native_relocatable_object(symbols=("new_module",))
    cached_artifact = native_relocatable_object(symbols=("cached_module",))
    backend_output = tmp_path / "backend.o"
    backend_output.write_bytes(new_artifact)
    output_artifact = tmp_path / "dist" / "output.o"
    cache_path = tmp_path / "cache" / "module.o"
    cache_path.parent.mkdir(parents=True)
    cache_path.write_bytes(cached_artifact)
    warnings: list[str] = []

    err = cli_backend_cache._stage_backend_output_and_caches(
        tmp_path,
        backend_output,
        output_artifact,
        artifact_contract=resolve_backend_artifact_contract(
            target=admit_target("native"), emit_mode="obj"
        ),
        cache_path=cache_path,
        cache_key="module-key",
        stdlib_object_cache_key=None,
        function_cache_path=None,
        warnings=warnings,
    ).error

    assert err is not None and "conflicting content" in err
    assert warnings == []
    assert cache_path.read_bytes() == cached_artifact
    assert not output_artifact.exists()
    assert backend_output.read_bytes() == new_artifact


def test_stage_backend_output_and_caches_preserves_existing_function_cache(
    tmp_path: Path,
) -> None:
    new_artifact = native_relocatable_object(symbols=("new_module",))
    cached_artifact = native_relocatable_object(symbols=("cached_function",))
    backend_output = tmp_path / "backend.o"
    backend_output.write_bytes(new_artifact)
    output_artifact = tmp_path / "dist" / "output.o"
    cache_path = tmp_path / "cache" / "module.o"
    function_cache_path = tmp_path / "cache" / "function.o"
    function_cache_path.parent.mkdir(parents=True)
    function_cache_path.write_bytes(cached_artifact)
    warnings: list[str] = []

    err = cli_backend_cache._stage_backend_output_and_caches(
        tmp_path,
        backend_output,
        output_artifact,
        artifact_contract=resolve_backend_artifact_contract(
            target=admit_target("native"), emit_mode="obj"
        ),
        cache_path=cache_path,
        cache_key="module-key",
        stdlib_object_cache_key=None,
        function_cache_path=function_cache_path,
        warnings=warnings,
    ).error

    assert err is None
    assert len(warnings) == 1 and "conflicting content" in warnings[0]
    assert cache_path.read_bytes() == new_artifact
    assert output_artifact.read_bytes() == new_artifact
    assert function_cache_path.read_bytes() == cached_artifact
    assert not backend_output.exists()


def test_stage_backend_output_and_caches_skips_output_recopy_when_module_key_is_synced(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    backend_output = tmp_path / "backend.o"
    backend_output.write_bytes(native_relocatable_object(symbols=("molt_main",)))
    output_artifact = tmp_path / "dist" / "output.o"
    output_artifact.parent.mkdir(parents=True)
    output_artifact.write_bytes(native_relocatable_object(symbols=("molt_main",)))
    cache_path = tmp_path / "cache" / "module.o"
    function_cache_path = tmp_path / "cache" / "function.o"
    warnings: list[str] = []

    state_path = cli_artifact_sync._artifact_sync_state_path(tmp_path, output_artifact)
    state_path.parent.mkdir(parents=True, exist_ok=True)
    cli_artifact_sync._write_artifact_sync_state(
        state_path,
        source_key=cli_backend_cache._backend_artifact_source_key(
            "module-key",
            stdlib_object_cache_key=None,
            artifact_contract=resolve_backend_artifact_contract(
                target=admit_target("native"), emit_mode="obj"
            ),
        ),
        tier="module",
        artifact=output_artifact,
    )
    original_copy = ATOMIC_IO._atomic_copy_file

    def fail_copy(src: Path, dst: Path, *, expected_sha256=None, observed=None) -> None:
        if dst == output_artifact:
            raise AssertionError(f"unexpected output sync {src} -> {dst}")
        original_copy(src, dst, expected_sha256=expected_sha256, observed=observed)

    monkeypatch.setattr(cli_backend_cache, "_atomic_copy_file", fail_copy)

    err = cli_backend_cache._stage_backend_output_and_caches(
        tmp_path,
        backend_output,
        output_artifact,
        artifact_contract=resolve_backend_artifact_contract(
            target=admit_target("native"), emit_mode="obj"
        ),
        cache_path=cache_path,
        cache_key="module-key",
        stdlib_object_cache_key=None,
        function_cache_path=function_cache_path,
        warnings=warnings,
    ).error

    assert err is None
    assert warnings == []
    assert output_artifact.read_bytes() == native_relocatable_object(
        symbols=("molt_main",)
    )
    assert cache_path.read_bytes() == native_relocatable_object(symbols=("molt_main",))
    assert function_cache_path.read_bytes() == native_relocatable_object(
        symbols=("molt_main",)
    )
    assert not backend_output.exists()


def test_stage_backend_output_and_caches_skips_state_rewrite_when_synced(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    backend_output = tmp_path / "backend.o"
    backend_output.write_bytes(native_relocatable_object(symbols=("molt_main",)))
    output_artifact = tmp_path / "dist" / "output.o"
    output_artifact.parent.mkdir(parents=True)
    output_artifact.write_bytes(native_relocatable_object(symbols=("molt_main",)))
    cache_path = tmp_path / "cache" / "module.o"
    warnings: list[str] = []

    state_path = cli_artifact_sync._artifact_sync_state_path(tmp_path, output_artifact)
    state_path.parent.mkdir(parents=True, exist_ok=True)
    cli_artifact_sync._write_artifact_sync_state(
        state_path,
        source_key=cli_backend_cache._backend_artifact_source_key(
            "module-key",
            stdlib_object_cache_key=None,
            artifact_contract=resolve_backend_artifact_contract(
                target=admit_target("native"), emit_mode="obj"
            ),
        ),
        tier="module",
        artifact=output_artifact,
    )

    def fail_write(*args: object, **kwargs: object) -> None:
        raise AssertionError("unexpected sync state rewrite")

    monkeypatch.setattr(BACKEND_CACHE, "_write_artifact_sync_state", fail_write)

    err = cli_backend_cache._stage_backend_output_and_caches(
        tmp_path,
        backend_output,
        output_artifact,
        artifact_contract=resolve_backend_artifact_contract(
            target=admit_target("native"), emit_mode="obj"
        ),
        cache_path=cache_path,
        cache_key="module-key",
        stdlib_object_cache_key=None,
        function_cache_path=None,
        warnings=warnings,
    ).error

    assert err is None
    assert warnings == []
    assert output_artifact.read_bytes() == native_relocatable_object(
        symbols=("molt_main",)
    )
    assert cache_path.read_bytes() == native_relocatable_object(symbols=("molt_main",))
    assert not backend_output.exists()


def test_stage_backend_output_and_caches_uses_known_sync_state_without_reread(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    backend_output = tmp_path / "backend.o"
    backend_output.write_bytes(native_relocatable_object(symbols=("molt_main",)))
    output_artifact = tmp_path / "dist" / "output.o"
    output_artifact.parent.mkdir(parents=True)
    output_artifact.write_bytes(native_relocatable_object(symbols=("molt_main",)))
    cache_path = tmp_path / "cache" / "module.o"
    warnings: list[str] = []
    contract = resolve_backend_artifact_contract(
        target=admit_target("native"), emit_mode="obj"
    )
    state_path = cli_artifact_sync._artifact_sync_state_path(tmp_path, output_artifact)
    cli_artifact_sync._write_artifact_sync_state(
        state_path,
        source_key=cli_backend_cache._backend_artifact_source_key(
            "module-key", stdlib_object_cache_key=None, artifact_contract=contract
        ),
        tier="module",
        artifact=output_artifact,
    )
    state = cli_artifact_sync._read_artifact_sync_state(state_path)

    def fail_read(path: Path) -> dict[str, object] | None:
        raise AssertionError(f"unexpected sync-state read: {path}")

    monkeypatch.setattr(BACKEND_CACHE, "_read_artifact_sync_state", fail_read)

    err = cli_backend_cache._stage_backend_output_and_caches(
        tmp_path,
        backend_output,
        output_artifact,
        artifact_contract=resolve_backend_artifact_contract(
            target=admit_target("native"), emit_mode="obj"
        ),
        cache_path=cache_path,
        cache_key="module-key",
        stdlib_object_cache_key=None,
        function_cache_path=None,
        warnings=warnings,
        output_already_synced=True,
        state_path=state_path,
        state=state,
    ).error

    assert err is None
    assert warnings == []
    assert output_artifact.read_bytes() == native_relocatable_object(
        symbols=("molt_main",)
    )
    assert cache_path.read_bytes() == native_relocatable_object(symbols=("molt_main",))
    assert not backend_output.exists()


def test_stage_backend_output_and_caches_isolates_mutable_output_from_immutable_cache(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    backend_output = tmp_path / "backend.o"
    backend_output.write_bytes(native_relocatable_object(symbols=("molt_main",)))
    output_artifact = tmp_path / "dist" / "output.o"
    cache_path = tmp_path / "cache" / "module.o"
    function_cache_path = tmp_path / "cache" / "function.o"
    warnings: list[str] = []
    copies: list[tuple[Path, Path]] = []
    original_copy = BACKEND_CACHE._copy_verified_backend_artifact

    def record_copy(src: Path, dst: Path, *, identity):
        copies.append((src, dst))
        result = original_copy(src, dst, identity=identity)
        assert not src.samefile(dst)
        return result

    monkeypatch.setattr(BACKEND_CACHE, "_copy_verified_backend_artifact", record_copy)

    err = cli_backend_cache._stage_backend_output_and_caches(
        tmp_path,
        backend_output,
        output_artifact,
        artifact_contract=resolve_backend_artifact_contract(
            target=admit_target("native"), emit_mode="obj"
        ),
        cache_path=cache_path,
        cache_key="module-key",
        stdlib_object_cache_key=None,
        function_cache_path=function_cache_path,
        warnings=warnings,
    ).error

    assert err is None
    assert warnings == []
    assert output_artifact.read_bytes() == native_relocatable_object(
        symbols=("molt_main",)
    )
    assert cache_path.read_bytes() == native_relocatable_object(symbols=("molt_main",))
    assert function_cache_path.read_bytes() == native_relocatable_object(
        symbols=("molt_main",)
    )
    assert (backend_output, output_artifact) in copies
    assert (cache_path, output_artifact) not in copies
    output_artifact.write_bytes(b"mutated user output")
    assert cache_path.read_bytes() == native_relocatable_object(symbols=("molt_main",))
    assert function_cache_path.read_bytes() == native_relocatable_object(
        symbols=("molt_main",)
    )


def test_stage_backend_output_and_caches_without_cache_moves_output(
    tmp_path: Path,
) -> None:
    backend_output = tmp_path / "backend.o"
    backend_output.write_bytes(native_relocatable_object(symbols=("molt_main",)))
    output_artifact = tmp_path / "dist" / "output.o"
    warnings: list[str] = []

    err = cli_backend_cache._stage_backend_output_and_caches(
        tmp_path,
        backend_output,
        output_artifact,
        artifact_contract=resolve_backend_artifact_contract(
            target=admit_target("native"), emit_mode="obj"
        ),
        cache_path=None,
        cache_key=None,
        stdlib_object_cache_key=None,
        function_cache_path=None,
        warnings=warnings,
    ).error

    assert err is None
    assert warnings == []
    assert output_artifact.read_bytes() == native_relocatable_object(
        symbols=("molt_main",)
    )
    assert not backend_output.exists()


def test_stage_backend_output_and_caches_warns_on_function_cache_failure(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    backend_output = tmp_path / "backend.o"
    backend_output.write_bytes(native_relocatable_object(symbols=("molt_main",)))
    output_artifact = tmp_path / "dist" / "output.o"
    cache_path = tmp_path / "cache" / "module.o"
    function_cache_path = tmp_path / "cache" / "function.o"
    warnings: list[str] = []
    original = BACKEND_CACHE._publish_immutable_backend_cache_artifact

    def wrapped(
        src: Path,
        dst: Path,
        *,
        artifact_contract,
        warnings: list[str],
        identity=None,
        emission_origin=None,
        validation: BackendArtifactValidation | None = None,
    ):
        if dst == function_cache_path:
            raise OSError("link failed")
        return original(
            src,
            dst,
            artifact_contract=artifact_contract,
            warnings=warnings,
            identity=identity,
            emission_origin=emission_origin,
            validation=validation,
        )

    monkeypatch.setattr(
        BACKEND_CACHE,
        "_publish_immutable_backend_cache_artifact",
        wrapped,
    )

    err = cli_backend_cache._stage_backend_output_and_caches(
        tmp_path,
        backend_output,
        output_artifact,
        artifact_contract=resolve_backend_artifact_contract(
            target=admit_target("native"), emit_mode="obj"
        ),
        cache_path=cache_path,
        cache_key="module-key",
        stdlib_object_cache_key=None,
        function_cache_path=function_cache_path,
        warnings=warnings,
    ).error

    assert err is None
    assert output_artifact.read_bytes() == native_relocatable_object(
        symbols=("molt_main",)
    )
    assert cache_path.read_bytes() == native_relocatable_object(symbols=("molt_main",))
    assert warnings == ["Function cache write failed: link failed"]


def test_materialize_cached_backend_artifact_promotes_module_cache_from_function_hit(
    tmp_path: Path,
) -> None:
    candidate = tmp_path / "cache" / "function.o"
    candidate.parent.mkdir(parents=True)
    candidate.write_bytes(native_relocatable_object(symbols=("molt_main",)))
    output_artifact = tmp_path / "dist" / "output.o"
    cache_path = tmp_path / "cache" / "module.o"
    warnings: list[str] = []

    ok = cli_backend_cache._materialize_cached_backend_artifact(
        tmp_path,
        candidate,
        output_artifact,
        artifact_contract=resolve_backend_artifact_contract(
            target=admit_target("native"), emit_mode="obj"
        ),
        tier="function",
        stdlib_object_path=None,
        source_key="function-key",
        cache_path=cache_path,
        warnings=warnings,
    )

    assert ok is not None
    assert ok.emission_origin is None
    assert warnings == []
    assert output_artifact.read_bytes() == native_relocatable_object(
        symbols=("molt_main",)
    )
    assert cache_path.read_bytes() == native_relocatable_object(symbols=("molt_main",))


def test_backend_cache_artifact_path_uses_native_stdlib_context(
    tmp_path: Path,
) -> None:
    cache_root = tmp_path / "cache"
    native_contract = resolve_backend_artifact_contract(
        target=admit_target("native"), emit_mode="bin"
    )
    wasm_contract = resolve_backend_artifact_contract(
        target=admit_target("wasm"), emit_mode="wasm"
    )

    native_path = cli_backend_cache._backend_cache_artifact_path(
        cache_root,
        "function-key",
        artifact_contract=native_contract,
        stdlib_object_cache_key="stdlib-key",
    )
    wasm_path = cli_backend_cache._backend_cache_artifact_path(
        cache_root,
        "function-key",
        artifact_contract=wasm_contract,
        stdlib_object_cache_key=None,
    )

    assert (
        native_path
        == cache_root
        / f"function-key.artifact-{native_contract.cache_identity}.stdlib-stdlib-key{native_contract.suffix}"
    )
    assert (
        wasm_path
        == cache_root / f"function-key.artifact-{wasm_contract.cache_identity}.wasm"
    )


def test_try_cached_backend_candidates_promoted_function_hit_marks_module_synced(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    candidate = tmp_path / "cache" / "function.o"
    candidate.parent.mkdir(parents=True)
    candidate.write_bytes(native_relocatable_object(symbols=("molt_main",)))
    output_artifact = tmp_path / "dist" / "output.o"
    cache_path = tmp_path / "cache" / "module.o"
    warnings: list[str] = []
    monkeypatch.setattr(
        BACKEND_CACHE,
        "_is_valid_cached_backend_artifact",
        lambda path, *, artifact_contract: True,
    )

    hit = cli_backend_cache._try_cached_backend_candidates(
        project_root=tmp_path,
        cache_candidates=[("function", candidate)],
        output_artifact=output_artifact,
        artifact_contract=resolve_backend_artifact_contract(
            target=admit_target("native"), emit_mode="obj"
        ),
        cache_key="module-key",
        function_cache_key="function-key",
        cache_path=cache_path,
        stdlib_object_path=None,
        stdlib_object_cache_key=None,
        warnings=warnings,
    )

    assert hit is not None and hit.tier == "function"
    assert hit.emission_origin is None
    assert warnings == []
    synced = cli_backend_cache._backend_daemon_output_sync(
        tmp_path,
        output_artifact,
        artifact_contract=resolve_backend_artifact_contract(
            target=admit_target("native"), emit_mode="obj"
        ),
        cache_key="module-key",
        function_cache_key="function-key",
    )
    assert synced is not None and synced.tier == "module"


def test_try_cached_backend_candidates_promoted_native_function_hit_marks_context_module_synced(
    tmp_path: Path,
) -> None:
    candidate = tmp_path / "cache" / "function.stdlib-current.o"
    candidate.parent.mkdir(parents=True)
    candidate.write_bytes(
        static_archive_bytes(native_relocatable_object(symbols=("molt_main",)))
    )
    output_artifact = tmp_path / "dist" / "output.o"
    cache_path = tmp_path / "cache" / "module.stdlib-current.o"
    stdlib_object = tmp_path / "cache" / "stdlib_shared_current.o"
    stdlib_object.write_bytes(
        static_archive_bytes(
            native_relocatable_object(
                symbols=(compiled_execution_symbol("pyinit.sys"),)
            )
        )
    )
    stdlib_manifest = _write_shared_stdlib_test_contract(stdlib_object, "stdlib-key")
    warnings: list[str] = []

    hit = cli_backend_cache._try_cached_backend_candidates(
        project_root=tmp_path,
        cache_candidates=[("function", candidate)],
        output_artifact=output_artifact,
        artifact_contract=resolve_backend_artifact_contract(
            target=admit_target("native"), emit_mode="bin"
        ),
        cache_key="module-key",
        function_cache_key="function-key",
        cache_path=cache_path,
        stdlib_object_path=stdlib_object,
        stdlib_object_cache_key="stdlib-key",
        stdlib_object_manifest=stdlib_manifest,
        warnings=warnings,
    )

    assert hit is not None and hit.tier == "function"
    assert hit.emission_origin is None
    assert warnings == []
    synced = cli_backend_cache._backend_daemon_output_sync(
        tmp_path,
        output_artifact,
        artifact_contract=resolve_backend_artifact_contract(
            target=admit_target("native"), emit_mode="bin"
        ),
        cache_key="module-key",
        function_cache_key="function-key",
        stdlib_object_path=stdlib_object,
        stdlib_object_cache_key="stdlib-key",
        stdlib_object_manifest=stdlib_manifest,
    )
    assert synced is not None and synced.tier == "module"
    state = cli_artifact_sync._read_artifact_sync_state(
        cli_artifact_sync._artifact_sync_state_path(tmp_path, output_artifact)
    )
    assert cli_artifact_sync._artifact_sync_state_matches(
        state,
        source_key=cli_backend_cache._backend_artifact_source_key(
            "module-key",
            stdlib_object_cache_key="stdlib-key",
            artifact_contract=resolve_backend_artifact_contract(
                target=admit_target("native"), emit_mode="bin"
            ),
        ),
        tier="module",
        artifact=output_artifact,
    )
    assert not cli_artifact_sync._artifact_sync_state_matches(
        state,
        source_key=cli_backend_cache._backend_artifact_source_key(
            "module-key",
            stdlib_object_cache_key=None,
            artifact_contract=resolve_backend_artifact_contract(
                target=admit_target("native"), emit_mode="bin"
            ),
        ),
        tier="module",
        artifact=output_artifact,
    )


def test_try_cached_backend_candidates_preserves_invalid_candidate(
    tmp_path: Path,
) -> None:
    candidate = tmp_path / "cache" / "module.o"
    candidate.parent.mkdir(parents=True)
    candidate.write_bytes(b"")
    output_artifact = tmp_path / "dist" / "output.o"
    warnings: list[str] = []

    hit = cli_backend_cache._try_cached_backend_candidates(
        project_root=tmp_path,
        cache_candidates=[("module", candidate)],
        output_artifact=output_artifact,
        artifact_contract=resolve_backend_artifact_contract(
            target=admit_target("native"), emit_mode="obj"
        ),
        cache_key="module-key",
        function_cache_key=None,
        cache_path=candidate,
        stdlib_object_path=None,
        stdlib_object_cache_key=None,
        warnings=warnings,
    )

    assert hit is None
    assert candidate.exists()
    assert len(warnings) == 1 and "Cache candidate admission failed" in warnings[0]
    assert not output_artifact.exists()


def test_try_cached_backend_candidates_rejects_native_hit_without_shared_stdlib(
    tmp_path: Path,
) -> None:
    candidate = tmp_path / "cache" / "module.o"
    candidate.parent.mkdir(parents=True)
    candidate.write_bytes(
        static_archive_bytes(native_relocatable_object(symbols=("molt_main",)))
    )
    output_artifact = tmp_path / "dist" / "output.o"
    stdlib_object = tmp_path / "cache" / "stdlib_shared_test.o"
    warnings: list[str] = []

    hit = cli_backend_cache._try_cached_backend_candidates(
        project_root=tmp_path,
        cache_candidates=[("module", candidate)],
        output_artifact=output_artifact,
        artifact_contract=resolve_backend_artifact_contract(
            target=admit_target("native"), emit_mode="bin"
        ),
        cache_key="module-key",
        function_cache_key=None,
        cache_path=candidate,
        stdlib_object_path=stdlib_object,
        stdlib_object_cache_key="stdlib-key",
        warnings=warnings,
    )

    assert hit is None
    assert not output_artifact.exists()


def test_materialize_cached_backend_artifact_skips_recopy_when_synced(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    candidate = tmp_path / "cache" / "module.o"
    candidate.parent.mkdir(parents=True)
    candidate.write_bytes(native_relocatable_object(symbols=("molt_main",)))
    output_artifact = tmp_path / "dist" / "output.o"
    warnings: list[str] = []

    first = cli_backend_cache._materialize_cached_backend_artifact(
        tmp_path,
        candidate,
        output_artifact,
        artifact_contract=resolve_backend_artifact_contract(
            target=admit_target("native"), emit_mode="obj"
        ),
        tier="module",
        stdlib_object_path=None,
        source_key="module-key",
        cache_path=candidate,
        warnings=warnings,
    )
    assert first is not None and first.tier == "module"
    assert first.emission_origin is None

    def fail_copy(src: Path, dst: Path, *, expected_sha256=None, observed=None) -> None:
        raise AssertionError(f"unexpected copy {src} -> {dst}")

    monkeypatch.setattr(cli_backend_cache, "_atomic_copy_file", fail_copy)

    second = cli_backend_cache._materialize_cached_backend_artifact(
        tmp_path,
        candidate,
        output_artifact,
        artifact_contract=resolve_backend_artifact_contract(
            target=admit_target("native"), emit_mode="obj"
        ),
        tier="module",
        stdlib_object_path=None,
        source_key="module-key",
        cache_path=candidate,
        warnings=warnings,
    )
    assert second is not None and second.tier == "module"
    assert second.emission_origin is None
    assert warnings == []


def test_materialize_cached_backend_artifact_isolates_mutable_output_from_immutable_cache(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    candidate = tmp_path / "cache" / "module.o"
    candidate.parent.mkdir(parents=True)
    candidate.write_bytes(native_relocatable_object(symbols=("molt_main",)))
    output_artifact = tmp_path / "dist" / "output.o"
    warnings: list[str] = []
    copies: list[tuple[Path, Path]] = []
    original_copy = BACKEND_CACHE._copy_verified_backend_artifact

    def record_copy(src: Path, dst: Path, *, identity):
        copies.append((src, dst))
        result = original_copy(src, dst, identity=identity)
        assert not src.samefile(dst)
        return result

    monkeypatch.setattr(BACKEND_CACHE, "_copy_verified_backend_artifact", record_copy)

    ok = cli_backend_cache._materialize_cached_backend_artifact(
        tmp_path,
        candidate,
        output_artifact,
        artifact_contract=resolve_backend_artifact_contract(
            target=admit_target("native"), emit_mode="obj"
        ),
        tier="module",
        stdlib_object_path=None,
        source_key="module-key",
        cache_path=candidate,
        warnings=warnings,
    )

    assert ok is not None
    assert ok.emission_origin is None
    assert warnings == []
    assert output_artifact.read_bytes() == native_relocatable_object(
        symbols=("molt_main",)
    )
    assert (candidate, output_artifact) in copies
    output_artifact.write_bytes(b"mutated user output")
    assert candidate.read_bytes() == native_relocatable_object(symbols=("molt_main",))


def test_materialize_cached_backend_artifact_uses_known_sync_state_without_reread(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    candidate = tmp_path / "cache" / "module.o"
    candidate.parent.mkdir(parents=True)
    candidate.write_bytes(native_relocatable_object(symbols=("molt_main",)))
    output_artifact = tmp_path / "dist" / "output.o"
    output_artifact.parent.mkdir(parents=True)
    output_artifact.write_bytes(native_relocatable_object(symbols=("molt_main",)))
    state_path = cli_artifact_sync._artifact_sync_state_path(tmp_path, output_artifact)
    state_path.parent.mkdir(parents=True, exist_ok=True)
    cli_artifact_sync._write_artifact_sync_state(
        state_path,
        source_key="module-key",
        tier="module",
        artifact=output_artifact,
    )
    state = cli_artifact_sync._read_artifact_sync_state(state_path)
    assert state is not None
    output_stat = output_artifact.stat()
    warnings: list[str] = []

    original_read = BACKEND_CACHE._read_artifact_sync_state

    def fail_read(path: Path) -> dict[str, object] | None:
        if path == state_path:
            raise AssertionError(f"unexpected output sync-state read: {path}")
        # Immutable source origin is a distinct receipt required for reuse.
        return original_read(path)

    monkeypatch.setattr(BACKEND_CACHE, "_read_artifact_sync_state", fail_read)

    ok = cli_backend_cache._materialize_cached_backend_artifact(
        tmp_path,
        candidate,
        output_artifact,
        artifact_contract=resolve_backend_artifact_contract(
            target=admit_target("native"), emit_mode="obj"
        ),
        tier="module",
        stdlib_object_path=None,
        source_key="module-key",
        cache_path=candidate,
        warnings=warnings,
        state_path=state_path,
        state=state,
        output_stat=output_stat,
    )

    assert ok is not None
    assert ok.emission_origin is None
    assert warnings == []


def test_temporary_backend_output_path_uses_expected_suffix_and_cleans_up(
    tmp_path: Path,
) -> None:
    contract = resolve_backend_artifact_contract(
        target=admit_target("native"), emit_mode="obj"
    )
    with cli_backend_cache._temporary_backend_output_path(
        tmp_path,
        artifact_contract=contract,
    ) as path:
        assert path.suffix == contract.suffix
        assert not path.exists()
        path.write_bytes(b"artifact")
    assert not path.exists()

    with cli_backend_cache._temporary_backend_output_path(
        tmp_path,
        artifact_contract=resolve_backend_artifact_contract(
            target=admit_target("wasm"), emit_mode="wasm"
        ),
    ) as path:
        assert path.suffix == ".wasm"
        assert not path.exists()
        path.write_bytes(b"artifact")
    assert not path.exists()


def test_cached_backend_artifact_validity_guard(tmp_path: Path) -> None:
    wasm_bad = tmp_path / "bad.wasm"
    wasm_bad.write_bytes(b"not-wasm")
    assert not cli_backend_cache._is_valid_cached_backend_artifact(
        wasm_bad,
        artifact_contract=resolve_backend_artifact_contract(
            target=admit_target("wasm"), emit_mode="wasm"
        ),
    )

    wasm_good = tmp_path / "good.wasm"
    wasm_good.write_bytes(b"\x00asm\x01\x00\x00\x00")
    assert cli_backend_cache._is_valid_cached_backend_artifact(
        wasm_good,
        artifact_contract=resolve_backend_artifact_contract(
            target=admit_target("wasm"), emit_mode="wasm"
        ),
    )

    native_empty = tmp_path / "empty.o"
    native_empty.write_bytes(b"")
    assert not cli_backend_cache._is_valid_cached_backend_artifact(
        native_empty,
        artifact_contract=resolve_backend_artifact_contract(
            target=admit_target("native"), emit_mode="obj"
        ),
    )

    empty_c = tmp_path / "empty.c"
    empty_c.write_text("", encoding="utf-8")
    empty_object = tmp_path / "empty-object.o"
    run_cli_test_process(
        ["clang", "-c", str(empty_c), "-o", str(empty_object)],
        check=True,
        capture_output=True,
        text=True,
    )
    assert not cli_backend_cache._is_valid_cached_backend_artifact(
        empty_object,
        artifact_contract=resolve_backend_artifact_contract(
            target=admit_target("native"), emit_mode="obj"
        ),
    )

    native_c = tmp_path / "native.c"
    native_c.write_text("int foo(void){return 0;}\n", encoding="utf-8")
    native_nonempty = tmp_path / "nonempty.o"
    run_cli_test_process(
        ["clang", "-c", str(native_c), "-o", str(native_nonempty)],
        check=True,
        capture_output=True,
        text=True,
    )
    assert cli_backend_cache._is_valid_cached_backend_artifact(
        native_nonempty,
        artifact_contract=resolve_backend_artifact_contract(
            target=admit_target("native"), emit_mode="obj"
        ),
    )


def test_try_cached_backend_candidates_rejects_native_hit_with_unresolved_user_module_chunks(
    tmp_path: Path,
) -> None:
    candidate = _compile_c_object(
        tmp_path,
        "candidate",
        """
        extern void tkinter_phase0_core_semantics__molt_module_chunk_1(void);
        void molt_init_tkinter_phase0_core_semantics(void) {
            tkinter_phase0_core_semantics__molt_module_chunk_1();
        }
        """,
    )
    stdlib_object = _compile_c_object(
        tmp_path,
        "stdlib_shared",
        """
        void tkinter__molt_module_chunk_1(void) {}
        """,
    )
    cli_backend_cache._stdlib_object_key_sidecar_path(stdlib_object).write_text(
        "stdlib-key\n", encoding="utf-8"
    )
    stdlib_manifest = '{"cache_key":"stdlib-key"}'
    cli_backend_cache._stdlib_object_manifest_sidecar_path(stdlib_object).write_text(
        stdlib_manifest + "\n", encoding="utf-8"
    )
    cli_backend_cache._stdlib_object_partition_manifest_sidecar_path(
        stdlib_object
    ).write_text(
        '{"body_hash":"test","function_count":1,"functions":["pyinit.tkinter"],"schema":"stdlib-partition-v3"}\n',
        encoding="utf-8",
    )
    cli_backend_cache._stdlib_object_digest_sidecar_path(stdlib_object).write_text(
        molt_file_hashing._sha256_file(stdlib_object) + "\n", encoding="utf-8"
    )
    output_artifact = tmp_path / "dist" / "output.o"
    warnings: list[str] = []

    hit = cli_backend_cache._try_cached_backend_candidates(
        project_root=tmp_path,
        cache_candidates=[("module", candidate)],
        output_artifact=output_artifact,
        artifact_contract=resolve_backend_artifact_contract(
            target=admit_target("native"), emit_mode="bin"
        ),
        cache_key="module-key",
        function_cache_key=None,
        cache_path=candidate,
        stdlib_object_path=stdlib_object,
        stdlib_object_cache_key="stdlib-key",
        stdlib_object_manifest=stdlib_manifest,
        stdlib_modules=None,
        warnings=warnings,
    )

    assert hit is None
    assert not output_artifact.exists()


def test_shared_stdlib_cache_rejects_unresolved_stdlib_module_reference(
    tmp_path: Path,
) -> None:
    # Compiled symbols are not C identifiers; asm labels spell them.
    label_prefix = "_" if sys.platform == "darwin" else ""
    copy_symbol = label_prefix + compiled_execution_symbol("py.copy.copy")
    owner_symbol = label_prefix + compiled_execution_symbol(
        "py.collections.UserDict_copy"
    )
    stdlib_object = _compile_c_object(
        tmp_path,
        "stdlib_shared",
        f"""
        extern void copy_fn(void) __asm__("{copy_symbol}");
        void owner_fn(void) __asm__("{owner_symbol}");
        void owner_fn(void) {{
            copy_fn();
        }}
        """,
    )
    stdlib_object.write_bytes(static_archive_bytes(stdlib_object.read_bytes()))
    cli_backend_cache._stdlib_object_key_sidecar_path(stdlib_object).write_text(
        "stdlib-key\n", encoding="utf-8"
    )
    stdlib_manifest = '{"cache_key":"stdlib-key"}'
    cli_backend_cache._stdlib_object_manifest_sidecar_path(stdlib_object).write_text(
        stdlib_manifest + "\n", encoding="utf-8"
    )
    cli_backend_cache._stdlib_object_partition_manifest_sidecar_path(
        stdlib_object
    ).write_text(
        (
            '{"body_hash":"test","function_count":1,'
            '"functions":["py.collections.UserDict_copy"],'
            '"schema":"stdlib-partition-v3"}\n'
        ),
        encoding="utf-8",
    )
    cli_backend_cache._stdlib_object_digest_sidecar_path(stdlib_object).write_text(
        molt_file_hashing._sha256_file(stdlib_object) + "\n", encoding="utf-8"
    )

    # The shared object calls no application code, so an undefined compiled
    # symbol is a hole whatever the stdlib module set names.
    assert not cli_backend_cache._shared_stdlib_cache_matches_key_locked(
        stdlib_object,
        "stdlib-key",
        stdlib_object_manifest=stdlib_manifest,
        stdlib_modules={"collections"},
    )
    assert not cli_backend_cache._shared_stdlib_cache_matches_key_locked(
        stdlib_object,
        "stdlib-key",
        stdlib_object_manifest=stdlib_manifest,
        stdlib_modules={"collections", "copy"},
    )

    cli_backend_cache._validate_shared_stdlib_cache_contract(
        stdlib_object,
        tmp_path,
        "stdlib-key",
        expected_manifest=stdlib_manifest,
        stdlib_modules={"collections", "copy"},
    )

    assert not stdlib_object.exists()
    assert not cli_backend_cache._stdlib_object_key_sidecar_path(stdlib_object).exists()
    assert not cli_backend_cache._stdlib_object_manifest_sidecar_path(
        stdlib_object
    ).exists()
    assert not cli_backend_cache._stdlib_object_partition_manifest_sidecar_path(
        stdlib_object
    ).exists()


def test_backend_daemon_output_sync_rejects_synced_native_output_with_unresolved_user_module_chunks(
    tmp_path: Path,
) -> None:
    output_artifact = _compile_c_object(
        tmp_path,
        "synced_output",
        """
        extern void tkinter_phase0_core_semantics__molt_module_chunk_1(void);
        void molt_init_tkinter_phase0_core_semantics(void) {
            tkinter_phase0_core_semantics__molt_module_chunk_1();
        }
        """,
    )
    stdlib_object = _compile_c_object(
        tmp_path,
        "stdlib_shared",
        """
        void tkinter__molt_module_chunk_1(void) {}
        """,
    )
    cli_backend_cache._stdlib_object_key_sidecar_path(stdlib_object).write_text(
        "stdlib-key\n", encoding="utf-8"
    )
    stdlib_manifest = '{"cache_key":"stdlib-key"}'
    cli_backend_cache._stdlib_object_manifest_sidecar_path(stdlib_object).write_text(
        stdlib_manifest + "\n", encoding="utf-8"
    )
    cli_backend_cache._stdlib_object_partition_manifest_sidecar_path(
        stdlib_object
    ).write_text(
        '{"body_hash":"test","function_count":1,"functions":["pyinit.tkinter"],"schema":"stdlib-partition-v3"}\n',
        encoding="utf-8",
    )
    cli_backend_cache._stdlib_object_digest_sidecar_path(stdlib_object).write_text(
        molt_file_hashing._sha256_file(stdlib_object) + "\n", encoding="utf-8"
    )
    state_path = cli_artifact_sync._artifact_sync_state_path(tmp_path, output_artifact)
    state_path.parent.mkdir(parents=True, exist_ok=True)
    cli_artifact_sync._write_artifact_sync_state(
        state_path,
        source_key=cli_backend_cache._backend_artifact_source_key(
            "module-key",
            stdlib_object_cache_key="stdlib-key",
            artifact_contract=resolve_backend_artifact_contract(
                target=admit_target("native"), emit_mode="bin"
            ),
        ),
        tier="module",
        artifact=output_artifact,
    )

    synced = cli_backend_cache._backend_daemon_output_sync(
        tmp_path,
        output_artifact,
        artifact_contract=resolve_backend_artifact_contract(
            target=admit_target("native"), emit_mode="bin"
        ),
        cache_key="module-key",
        function_cache_key=None,
        stdlib_object_path=stdlib_object,
        stdlib_object_cache_key="stdlib-key",
        stdlib_object_manifest=stdlib_manifest,
        stdlib_modules=None,
    )

    assert synced is None


def test_backend_daemon_health_from_response_parses_int_fields() -> None:
    response = {
        "ok": True,
        "pong": True,
        "health": {
            "pid": 123,
            "uptime_ms": 456,
            "cache_entries": 2,
            "cache_bytes": 100,
            "requests_total": 7,
            "jobs_total": 9,
            "cache_hits": 4,
            "cache_misses": 5,
            "spawn_config_digest": "spawn-digest",
            "active_config_digest": "active-digest",
        },
    }
    health = BACKEND_EXECUTION._backend_daemon_health_from_response(response)
    assert isinstance(health, dict)
    assert health["pid"] == 123
    assert health["cache_entries"] == 2
    assert health["spawn_config_digest"] == "spawn-digest"
    assert health["active_config_digest"] == "active-digest"


def test_backend_daemon_identity_from_health_requires_spawn_digest(
    tmp_path: Path,
) -> None:
    socket_path = tmp_path / "daemon.sock"
    backend_bin = tmp_path / "molt-backend"

    assert (
        BACKEND_EXECUTION._backend_daemon_identity_from_health(
            {"pid": 1234, "spawn_config_digest": "old-digest"},
            socket_path=socket_path,
            project_root=tmp_path,
            cargo_profile="dev-fast",
            slot_digest=None,
            config_digest="new-digest",
            backend_bin=backend_bin,
        )
        is None
    )

    identity = BACKEND_EXECUTION._backend_daemon_identity_from_health(
        {"pid": 1234, "spawn_config_digest": "new-digest"},
        socket_path=socket_path,
        project_root=tmp_path,
        cargo_profile="dev-fast",
        slot_digest=None,
        config_digest="new-digest",
        backend_bin=backend_bin,
    )

    assert identity is not None
    assert identity.pid == 1234


def test_backend_daemon_ping_health_backcompat_without_health(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setattr(
        BACKEND_EXECUTION,
        "_backend_daemon_request",
        lambda socket_path, payload, timeout: ({"ok": True, "pong": True}, None),
    )
    ready, health = BACKEND_EXECUTION._backend_daemon_ping_health(
        Path("/tmp/fake.sock"), timeout=0.1
    )
    assert ready is True
    assert health is None


@pytest.mark.parametrize(
    ("protocol_version", "ready"),
    [
        (BACKEND_DAEMON_PROTOCOL_VERSION, True),
        (BACKEND_DAEMON_PROTOCOL_VERSION + 1, False),
    ],
    ids=["match", "adjacent-mismatch"],
)
def test_backend_daemon_is_ready_only_at_its_clients_protocol_version(
    monkeypatch: pytest.MonkeyPatch, protocol_version: int, ready: bool
) -> None:
    # A daemon of another compiler generation answers ping so a client can
    # see and retire it, but it cannot serve this client's jobs.
    monkeypatch.setattr(
        BACKEND_EXECUTION,
        "_backend_daemon_request",
        lambda socket_path, payload, timeout: (
            {
                "ok": True,
                "pong": True,
                "health": {"protocol_version": protocol_version},
            },
            None,
        ),
    )
    answered, _ = BACKEND_EXECUTION._backend_daemon_wait_until_ready(
        Path("/tmp/fake.sock"), ready_timeout=0.1, probe_timeout=0.1
    )
    assert answered is ready
    assert BACKEND_EXECUTION.backend_daemon_health(
        Path("/tmp/fake.sock"), timeout=0.1
    ) == {"protocol_version": protocol_version}


def test_retire_project_backend_daemons_retires_only_that_checkouts_live_daemons(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    project = tmp_path / "checkout"
    other = tmp_path / "other"
    daemon_root = tmp_path / "state" / "backend_daemon"
    daemon_root.mkdir(parents=True)

    def record(pid: int, root: Path, *, socket: bool) -> None:
        socket_path = tmp_path / f"{pid}.sock"
        if socket:
            socket_path.write_text("", encoding="utf-8")
        BACKEND_EXECUTION._write_backend_daemon_identity(
            daemon_root / f"molt-backend.dev-fast.{pid}.identity.json",
            _test_backend_daemon_identity(
                pid, socket_path=socket_path, project_root=root
            ),
        )

    record(1, project, socket=True)  # live: retired
    record(2, other, socket=True)  # another checkout's daemon
    record(3, project, socket=False)  # already retiring: its socket is gone
    record(4, project, socket=True)  # its pid now names another process
    retired: list[Path] = []
    monkeypatch.setattr(
        BACKEND_EXECUTION,
        "_backend_daemon_identity_is_verified",
        lambda identity, **kwargs: identity.pid != 4,
    )

    def retire(socket_path: Path, *, timeout: float | None) -> bool:
        retired.append(socket_path)
        return True

    monkeypatch.setattr(BACKEND_EXECUTION, "retire_backend_daemon", retire)

    pids = BACKEND_EXECUTION.retire_project_backend_daemons(
        project, {"MOLT_BUILD_STATE_DIR": str(tmp_path / "state")}
    )

    assert pids == (1,)
    assert retired == [tmp_path / "1.sock"]


def test_a_ready_successor_retires_only_older_generations_of_its_slot(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    project = tmp_path / "checkout"
    daemon_root = tmp_path / "state" / "backend_daemon"
    daemon_root.mkdir(parents=True)

    def record(
        pid: int, *, slot: str | None, config: str, root: Path = project
    ) -> None:
        socket_path = tmp_path / f"{pid}.sock"
        socket_path.write_text("", encoding="utf-8")
        BACKEND_EXECUTION._write_backend_daemon_identity(
            daemon_root / f"molt-backend.dev-fast.{pid}.identity.json",
            _test_backend_daemon_identity(
                pid,
                socket_path=socket_path,
                project_root=root,
                config_digest=config,
                slot_digest=slot,
            ),
        )

    record(1, slot="slot-a", config="old")  # superseded: retired
    record(2, slot="slot-a", config="new")  # the successor itself
    record(3, slot="slot-b", config="old")  # another slot: concurrent daemon
    record(4, slot=None, config="old")  # written before slots: idle rule
    record(5, slot="slot-a", config="old", root=tmp_path / "other")
    monkeypatch.setattr(
        BACKEND_EXECUTION,
        "_backend_daemon_identity_is_verified",
        lambda identity, **kwargs: True,
    )
    retired: list[Path] = []

    def retire(socket_path: Path, *, timeout: float | None) -> bool:
        retired.append(socket_path)
        return True

    monkeypatch.setattr(BACKEND_EXECUTION, "retire_backend_daemon", retire)

    pids = BACKEND_EXECUTION._retire_superseded_backend_daemons(
        daemon_root,
        project,
        slot_digest=BACKEND_DAEMON_CUSTODY.BackendDaemonSlotDigest("slot-a"),
        successor_config_digest="new",
    )

    assert pids == (1,)
    assert retired == [tmp_path / "1.sock"]


def test_daemon_identity_round_trips_its_slot(tmp_path: Path) -> None:
    path = tmp_path / "molt-backend.dev-fast.1.identity.json"
    identity = _test_backend_daemon_identity(
        1, socket_path=tmp_path / "1.sock", project_root=tmp_path, slot_digest="s"
    )
    BACKEND_EXECUTION._write_backend_daemon_identity(path, identity)
    assert BACKEND_EXECUTION._read_backend_daemon_identity(path) == identity


@pytest.mark.parametrize(
    ("response", "retired"),
    [
        ({"ok": True, "health": {"retiring": True, "active_jobs": 0}}, True),
        # A daemon that predates retirement answers with an error.
        ({"ok": False, "error": "missing jobs in request"}, False),
        # An acknowledgement without the retiring state proves nothing.
        ({"ok": True, "health": {"active_jobs": 0}}, False),
    ],
)
def test_retire_backend_daemon_requires_the_daemon_to_report_retiring(
    monkeypatch: pytest.MonkeyPatch, response: dict[str, Any], retired: bool
) -> None:
    sent: list[dict[str, Any]] = []

    def request(socket_path, payload, timeout):
        sent.append(payload)
        return response, None

    monkeypatch.setattr(BACKEND_EXECUTION, "_backend_daemon_request", request)
    assert (
        BACKEND_EXECUTION.retire_backend_daemon(Path("/tmp/fake.sock"), timeout=0.1)
        is retired
    )
    assert sent == [{"version": BACKEND_DAEMON_PROTOCOL_VERSION, "retire": True}]


def test_internal_batch_build_server_ping_shutdown_roundtrip() -> None:
    env = os.environ.copy()
    env["PYTHONPATH"] = "src"
    proc = subprocess.Popen(
        [sys.executable, "-m", "molt.cli", "internal-batch-build-server"],
        cwd=str(ROOT),
        env=env,
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        **cli_test_popen_kwargs(env),
    )
    try:
        assert proc.stdin is not None
        assert proc.stdout is not None
        proc.stdin.write(json.dumps({"id": 1, "op": "ping"}) + "\n")
        proc.stdin.flush()
        ping_response = json.loads(proc.stdout.readline())
        assert ping_response["ok"] is True
        assert ping_response["pong"] is True
        proc.stdin.write(json.dumps({"id": 2, "op": "shutdown"}) + "\n")
        proc.stdin.flush()
        shutdown_response = json.loads(proc.stdout.readline())
        assert shutdown_response["ok"] is True
        assert shutdown_response["shutdown"] is True
        proc.wait(timeout=5)
        assert proc.returncode == 0
    finally:
        close_cli_test_process_group(proc)


# ---------------------------------------------------------------------------
# C2.1  Cache identity encodes stdlib partition mode
# ---------------------------------------------------------------------------


def test_cache_variant_differs_when_stdlib_split_toggles(tmp_path: Path) -> None:
    """Prove that the cache key changes when stdlib partition mode is toggled.

    ``_prepare_backend_cache_setup`` builds a ``cache_variant`` that feeds into
    the cache key.  The variant includes ``stdlib_split=0`` vs ``stdlib_split=1``
    so a monolithic build can never hit a split-object cache entry (or vice-versa).
    """
    # Minimal IR that _cache_key can digest
    tiny_ir: dict = {
        "module": "__main__",
        "filename": "test.py",
        "ops": [],
        "functions": [],
        "classes": [],
        "constants": {},
        "imports": [],
    }

    warnings: list[str] = []
    module_graph_metadata = cli_models._ModuleGraphMetadata(
        logical_source_path_by_module={},
        namespace_portions_by_module={},
        module_is_package_by_module={},
        module_execution_kind_by_module={},
        frontend_module_costs={},
        module_source_role_by_module={"sys": "stdlib"},
        namespace_premise_by_module={},
        demanded_callables_by_module={},
    )
    common = dict(
        cache_enabled=True,
        ir=tiny_ir,
        target=admit_target("native"),
        profile="release",
        runtime_cargo_profile="release",
        backend_cargo_profile="release",
        is_wasm=False,
        linked=False,
        project_root=ROOT,
        cache_dir=str(tmp_path / "cache"),
        warnings=warnings,
        entry_module="__main__",
        module_graph_metadata=module_graph_metadata,
        target_python=TARGET_PYTHON._DEFAULT_TARGET_PYTHON_VERSION,
        codegen=CodegenSelection(),
        rust_cpu=RustCpuPolicy.BASELINE,
    )

    setup_split = cli_backend_cache_setup._prepare_backend_cache_setup(
        function_digests=FunctionDigests(),
        backend_bin=tmp_path / "molt-backend",
        emit_mode="bin",
        artifact_contract=resolve_backend_artifact_contract(
            target=admit_target("native"), emit_mode="bin"
        ),
        output_artifact=tmp_path / "dummy_split.a",
        **common,
    )

    setup_mono = cli_backend_cache_setup._prepare_backend_cache_setup(
        function_digests=FunctionDigests(),
        backend_bin=tmp_path / "molt-backend",
        emit_mode="obj",
        artifact_contract=resolve_backend_artifact_contract(
            target=admit_target("native"), emit_mode="obj"
        ),
        output_artifact=tmp_path / "dummy_mono.o",
        **common,
    )
    assert setup_split.stdlib_object_path is not None
    assert setup_mono.stdlib_object_path is None

    assert setup_split.cache_key is not None
    assert setup_mono.cache_key is not None
    assert setup_split.cache_key != setup_mono.cache_key, (
        "Cache keys must differ between stdlib-split and monolithic modes"
    )


@pytest.mark.parametrize(
    "requested_target",
    [None, " X86_64-UNKNOWN-LINUX-GNU ", "aarch64-apple-darwin"],
)
def test_prepare_backend_cache_setup_routes_stdlib_object_to_explicit_cache_dir(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, requested_target: str | None
) -> None:
    monkeypatch.setattr(
        "molt.native_target._host_target_triple",
        lambda **_kwargs: "x86_64-unknown-linux-gnu",
    )
    monkeypatch.setenv("MOLT_CACHE", str(tmp_path / "ambient-cache"))
    explicit_cache = tmp_path / "explicit-cache"
    tiny_ir: dict = {
        "module": "__main__",
        "filename": "test.py",
        "ops": [],
        "functions": [],
        "classes": [],
        "constants": {},
        "imports": [],
    }
    module_graph_metadata = cli_models._ModuleGraphMetadata(
        logical_source_path_by_module={},
        namespace_portions_by_module={},
        module_is_package_by_module={},
        module_execution_kind_by_module={},
        frontend_module_costs={},
        module_source_role_by_module={"sys": "stdlib"},
        namespace_premise_by_module={},
        demanded_callables_by_module={},
    )
    setup = cli_backend_cache_setup._prepare_backend_cache_setup(
        function_digests=FunctionDigests(),
        backend_bin=tmp_path / "molt-backend",
        cache_enabled=True,
        ir=tiny_ir,
        target=admit_target("native"),
        artifact_contract=resolve_backend_artifact_contract(
            target=admit_target(requested_target or "native"), emit_mode="bin"
        ),
        profile="dev",
        runtime_cargo_profile="dev-fast",
        backend_cargo_profile="dev-fast",
        emit_mode="bin",
        is_wasm=False,
        linked=False,
        project_root=ROOT,
        cache_dir=str(explicit_cache),
        output_artifact=tmp_path / "out.a",
        warnings=[],
        entry_module="__main__",
        module_graph_metadata=module_graph_metadata,
        target_python=TARGET_PYTHON._DEFAULT_TARGET_PYTHON_VERSION,
        codegen=CodegenSelection(),
        rust_cpu=RustCpuPolicy.BASELINE,
    )

    assert setup.cache_path is not None
    assert setup.stdlib_object_path is not None
    assert setup.cache_path.parent == explicit_cache
    assert setup.stdlib_cache_entry_path is not None
    assert (
        setup.stdlib_cache_entry_path.parent.parent == explicit_cache / "shared-stdlib"
    )
    # The build links the store entry in place; no build copy exists.
    assert setup.stdlib_object_path == setup.stdlib_cache_entry_path
    expected_target = (
        requested_target.strip().lower()
        if requested_target is not None
        else "x86_64-unknown-linux-gnu"
    )
    assert setup.artifact_contract.target_triple == expected_target
    assert setup.stdlib_object_manifest is not None
    assert json.loads(setup.stdlib_object_manifest)["target_triple"] == expected_target


@pytest.mark.parametrize(
    "requested_target",
    [None, " X86_64-UNKNOWN-LINUX-GNU ", "aarch64-apple-darwin"],
)
def test_prepare_backend_cache_setup_routes_no_cache_stdlib_object_to_explicit_cache_dir(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, requested_target: str | None
) -> None:
    monkeypatch.setattr(
        "molt.native_target._host_target_triple",
        lambda **_kwargs: "x86_64-unknown-linux-gnu",
    )
    monkeypatch.setenv("MOLT_CACHE", str(tmp_path / "ambient-cache"))
    explicit_cache = tmp_path / "explicit-cache"
    tiny_ir: dict = {
        "module": "__main__",
        "filename": "test.py",
        "ops": [],
        "functions": [],
        "classes": [],
        "constants": {},
        "imports": [],
    }
    module_graph_metadata = cli_models._ModuleGraphMetadata(
        logical_source_path_by_module={},
        namespace_portions_by_module={},
        module_is_package_by_module={},
        module_execution_kind_by_module={},
        frontend_module_costs={},
        module_source_role_by_module={"sys": "stdlib"},
        namespace_premise_by_module={},
        demanded_callables_by_module={},
    )
    setup = cli_backend_cache_setup._prepare_backend_cache_setup(
        function_digests=FunctionDigests(),
        backend_bin=tmp_path / "molt-backend",
        cache_enabled=False,
        ir=tiny_ir,
        target=admit_target("native"),
        artifact_contract=resolve_backend_artifact_contract(
            target=admit_target(requested_target or "native"), emit_mode="bin"
        ),
        profile="dev",
        runtime_cargo_profile="dev-fast",
        backend_cargo_profile="dev-fast",
        emit_mode="bin",
        is_wasm=False,
        linked=False,
        project_root=ROOT,
        cache_dir=str(explicit_cache),
        output_artifact=tmp_path / "out.a",
        warnings=[],
        entry_module="__main__",
        module_graph_metadata=module_graph_metadata,
        target_python=TARGET_PYTHON._DEFAULT_TARGET_PYTHON_VERSION,
        codegen=CodegenSelection(),
        rust_cpu=RustCpuPolicy.BASELINE,
    )

    assert setup.cache_path is None
    assert setup.stdlib_cache_entry_path is None
    assert setup.stdlib_object_path is not None
    assert (
        setup.stdlib_object_path
        == tmp_path / "shared-stdlib-link" / setup.stdlib_object_cache_key / "stdlib.a"
    )

    # ---------------------------------------------------------------------------
    # C2.2  Link fingerprint hashes stdlib partition artifact contents
    # ---------------------------------------------------------------------------
    expected_target = (
        requested_target.strip().lower()
        if requested_target is not None
        else "x86_64-unknown-linux-gnu"
    )
    assert setup.artifact_contract.target_triple == expected_target
    assert setup.stdlib_object_manifest is not None
    assert json.loads(setup.stdlib_object_manifest)["target_triple"] == expected_target


def test_link_fingerprint_changes_when_stdlib_artifact_content_changes(
    tmp_path: Path,
) -> None:
    """Prove that _link_fingerprint hashes file contents so that changing a
    stdlib partition artifact forces a relink."""
    user_obj = tmp_path / "user.o"
    user_obj.write_bytes(b"\x00ELF-user")

    stdlib_obj = tmp_path / "stdlib.o"
    stdlib_obj.write_bytes(b"\x00ELF-stdlib-v1")

    link_cmd = ["cc", "-o", "out", "user.o", "stdlib.o"]

    fp1 = cli_link_fingerprints._link_fingerprint(
        project_root=tmp_path,
        inputs=[user_obj, stdlib_obj],
        link_cmd=link_cmd,
    )

    # Mutate the stdlib artifact
    stdlib_obj.write_bytes(b"\x00ELF-stdlib-v2")

    fp2 = cli_link_fingerprints._link_fingerprint(
        project_root=tmp_path,
        inputs=[user_obj, stdlib_obj],
        link_cmd=link_cmd,
    )

    assert fp1 is not None and fp2 is not None
    assert fp1["hash"] != fp2["hash"], (
        "Link fingerprint must change when stdlib artifact content changes"
    )


def test_stdlib_partition_mode_changes_cache_identity():
    """Cache identity must differ when stdlib partition mode changes."""
    import sys

    sys.path.insert(0, "src")
    from molt.cli.backend_cache_setup import _build_cache_variant

    variant_mono = _build_cache_variant(
        profile="dev",
        runtime_cargo="debug",
        backend_cargo="debug",
        emit="bin",
        stdlib_split=False,
        codegen_env="x",
        linked=False,
        target_python=TARGET_PYTHON._DEFAULT_TARGET_PYTHON_VERSION,
        partition_mode=False,
    )
    variant_part = _build_cache_variant(
        profile="dev",
        runtime_cargo="debug",
        backend_cargo="debug",
        emit="bin",
        stdlib_split=False,
        codegen_env="x",
        linked=False,
        target_python=TARGET_PYTHON._DEFAULT_TARGET_PYTHON_VERSION,
        partition_mode=True,
    )
    assert variant_mono != variant_part, (
        "Cache variant must change when partition mode changes"
    )
    assert "partitioned" in variant_part
    assert "partitioned" not in variant_mono


def test_external_static_package_digest_changes_backend_cache_identity() -> None:
    variant_a = cli_backend_cache_setup._build_cache_variant(
        profile="dev",
        runtime_cargo="debug",
        backend_cargo="debug",
        emit="bin",
        stdlib_split=False,
        codegen_env="x",
        linked=False,
        target_python=TARGET_PYTHON._DEFAULT_TARGET_PYTHON_VERSION,
        external_static_packages_digest="a" * 64,
    )
    variant_b = cli_backend_cache_setup._build_cache_variant(
        profile="dev",
        runtime_cargo="debug",
        backend_cargo="debug",
        emit="bin",
        stdlib_split=False,
        codegen_env="x",
        linked=False,
        target_python=TARGET_PYTHON._DEFAULT_TARGET_PYTHON_VERSION,
        external_static_packages_digest="b" * 64,
    )

    assert variant_a != variant_b
    assert "external_static_packages=" in variant_a


def test_runtime_callable_symbol_digest_changes_backend_cache_identity() -> None:
    variant_a = cli_backend_cache_setup._build_cache_variant(
        profile="dev",
        runtime_cargo="debug",
        backend_cargo="debug",
        emit="bin",
        stdlib_split=True,
        codegen_env="x",
        linked=False,
        target_python=TARGET_PYTHON._DEFAULT_TARGET_PYTHON_VERSION,
        runtime_callable_symbols_digest="a" * 64,
    )
    variant_b = cli_backend_cache_setup._build_cache_variant(
        profile="dev",
        runtime_cargo="debug",
        backend_cargo="debug",
        emit="bin",
        stdlib_split=True,
        codegen_env="x",
        linked=False,
        target_python=TARGET_PYTHON._DEFAULT_TARGET_PYTHON_VERSION,
        runtime_callable_symbols_digest="b" * 64,
    )

    assert variant_a != variant_b
    assert "runtime_callables=" in variant_a


def test_backend_compiler_fingerprint_env_is_concurrent_compile_local(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    ambient_name = "MOLT_BACKEND_COMPILER_FINGERPRINT"
    monkeypatch.setenv(ambient_name, "ambient-must-not-move")
    barrier = threading.Barrier(2)

    def prepare(fingerprint: str) -> set[str]:
        barrier.wait(timeout=5.0)
        observed = {
            BACKEND_EXECUTION._backend_environment_with_compiler_fingerprint(
                {ambient_name: "stale", "COMPILE_LANE": fingerprint},
                fingerprint,
            )[ambient_name]
            for _ in range(1_000)
        }
        barrier.wait(timeout=5.0)
        return observed

    with ThreadPoolExecutor(max_workers=2) as executor:
        result_a = executor.submit(prepare, "compiler-a")
        result_b = executor.submit(prepare, "compiler-b")
        assert result_a.result(timeout=10.0) == {"compiler-a"}
        assert result_b.result(timeout=10.0) == {"compiler-b"}

    assert os.environ[ambient_name] == "ambient-must-not-move"


def test_concurrent_backend_dispatches_pin_fingerprint_in_each_daemon_env(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    ambient_name = "MOLT_BACKEND_COMPILER_FINGERPRINT"
    monkeypatch.setenv(ambient_name, "ambient-must-not-move")
    backend_bin = tmp_path / "molt-backend"
    backend_bin.write_bytes(b"backend")
    barrier = threading.Barrier(2)
    captured: dict[str, tuple[str, str, str, str]] = {}
    capture_lock = threading.Lock()

    monkeypatch.setattr(cli_backend_compile, "_backend_daemon_enabled", lambda: True)
    monkeypatch.setattr(
        cli_backend_compile,
        "_backend_daemon_config_digest",
        lambda *args, **kwargs: cast(Mapping[str, str], kwargs["env"])[ambient_name],
    )
    monkeypatch.setattr(
        cli_backend_compile,
        "_backend_daemon_socket_path",
        lambda *args, **kwargs: tmp_path / f"{kwargs['config_digest']}.sock",
    )
    monkeypatch.setattr(
        cli_backend_compile, "_backend_daemon_start_timeout", lambda: 1.0
    )
    monkeypatch.setattr(
        cli_backend_compile,
        "_build_lock",
        lambda *args, **kwargs: contextlib.nullcontext(),
    )

    def capture_daemon(*args: object, **kwargs: object) -> bool:
        env = cast(Mapping[str, str], kwargs["backend_env"])
        fingerprint = env[ambient_name]
        barrier.wait(timeout=5.0)
        with capture_lock:
            captured[fingerprint] = (
                env[ambient_name],
                env["SOURCE_DATE_EPOCH"],
                env["MOLT_BACKEND_OPT_LEVEL"],
                str(args[1]),
            )
        barrier.wait(timeout=5.0)
        return True

    monkeypatch.setattr(cli_backend_compile, "_start_backend_daemon", capture_daemon)

    def dispatch(fingerprint: str) -> str:
        prepared, error = cli_backend_compile._prepare_backend_dispatch(
            backend_environment=CodegenSelection().environment(
                os.environ, profile="release-size"
            ),
            native_runtime_codegen_binding=_native_dispatch_binding_fixture(
                tmp_path / "dispatch-runtime"
            ),
            is_wasm=False,
            deterministic=True,
            profile="release-size",
            cargo_timeout=1.0,
            molt_root=tmp_path,
            target_triple=None,
            backend_cargo_profile="release-fast",
            diagnostics_enabled=False,
            phase_starts={},
            json_output=True,
            backend_daemon_config_digest=None,
            warnings=[],
            backend_bin=backend_bin,
            backend_compiler_fingerprint=fingerprint,
            codegen=CodegenSelection(),
            rust_cpu=RustCpuPolicy.BASELINE,
        )
        assert error is None
        assert prepared is not None
        assert prepared.backend_env is not None
        return prepared.backend_env[ambient_name]

    with ThreadPoolExecutor(max_workers=2) as executor:
        result_a = executor.submit(dispatch, "compiler-a")
        result_b = executor.submit(dispatch, "compiler-b")
        assert result_a.result(timeout=10.0) == "compiler-a"
        assert result_b.result(timeout=10.0) == "compiler-b"

    assert captured == {
        "compiler-a": (
            "compiler-a",
            "315532800",
            "speed_and_size",
            str(tmp_path / "compiler-a.sock"),
        ),
        "compiler-b": (
            "compiler-b",
            "315532800",
            "speed_and_size",
            str(tmp_path / "compiler-b.sock"),
        ),
    }
    assert os.environ[ambient_name] == "ambient-must-not-move"


def test_backend_daemon_digest_rejects_cross_fingerprint_reuse(tmp_path: Path) -> None:
    env_a = {"MOLT_BACKEND_COMPILER_FINGERPRINT": "compiler-a"}
    env_b = {"MOLT_BACKEND_COMPILER_FINGERPRINT": "compiler-b"}
    digest_a = BACKEND_EXECUTION._backend_daemon_config_digest(
        tmp_path, "release-fast", env=env_a
    )
    digest_b = BACKEND_EXECUTION._backend_daemon_config_digest(
        tmp_path, "release-fast", env=env_b
    )

    assert digest_a != digest_b
    assert BACKEND_EXECUTION._backend_daemon_socket_path(
        tmp_path, "release-fast", config_digest=digest_a
    ) != BACKEND_EXECUTION._backend_daemon_socket_path(
        tmp_path, "release-fast", config_digest=digest_b
    )


@pytest.mark.parametrize(
    ("condition", "live"),
    [
        ("[*()]", False),
        ("{**{}}", False),
        ("2 == True", False),
        ("[__import__('condition_pkg')]", True),
    ],
)
def test_expression_result_reachability_preserves_condition_imports(
    condition: str, live: bool
):
    tree = ast.parse(
        f"if {condition}:\n    import selected_true\nelse:\n    import selected_false\n"
    )
    for mode in ("full", "module_init"):
        imports = _source_import_scan._collect_imports(tree, import_scan_mode=mode)
        assert ("selected_true" in imports) is live
        assert ("selected_false" in imports) is not live
        if "condition_pkg" in condition:
            assert "condition_pkg" in imports


@pytest.mark.parametrize("module", ["typing", "typing_extensions"])
@pytest.mark.parametrize("mode", ["full", "module_init"])
def test_type_checking_from_import_retains_runtime_closure(module: str, mode: str):
    tree = ast.parse(
        f"from {module} import TYPE_CHECKING\nif TYPE_CHECKING:\n    import dead\n"
    )
    imports = _source_import_scan._collect_imports(tree, import_scan_mode=mode)
    assert module in imports
    assert "dead" not in imports


@pytest.mark.parametrize("data_symbol", ["PyExc_TypeError", "errno"])
def test_external_native_artifact_plan_reads_data_requirements_from_linking_section(
    native_archives: NativeArchiveFixtureCatalog,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    data_symbol: str,
) -> None:
    # The sealed object needs PyLong_FromLong (a function import) and the
    # data object (a relocation, present only in the linking
    # section); the closure sidecar names both, and only both.
    monkeypatch.setattr(
        cli_external_native,
        "wasm_external_link_provider_symbol_classes",
        lambda _target_triple=None: {"errno": "wasm_libc_link_import"},
    )
    external_root = tmp_path / "site"
    _write_external_native_artifact(
        external_root,
        native_archives=native_archives,
        package="nativepkg",
        relative_module="ndimage._nd_image",
        artifact_name="_nd_image.molt.wasm",
        artifact_bytes=_wasm_extension_artifact(
            "nativepkg.ndimage._nd_image",
            "molt_nativepkg_placeholder",
            imports=("PyLong_FromLong",),
            undefined_data_symbols=(data_symbol,),
        ),
        manifest_overrides={
            "target_triple": "wasm32-wasip1",
            "platform_tag": "wasm32_wasip1",
            "runtime_linkage": "static_link",
            "artifact_kind": "wasm_relocatable_object",
            "object_closure": {
                "required_c_api_symbols": ["PyLong_FromLong"],
                "undefined_symbols": sorted([data_symbol, "PyLong_FromLong"]),
                "runtime_symbols": sorted(
                    ["PyLong_FromLong"]
                    + ([data_symbol] if data_symbol == "PyExc_TypeError" else [])
                ),
            },
        },
    )

    plan, errors = resolve_native_artifact_plan(
        external_module_roots=(external_root,),
        admitted_packages={"nativepkg"},
        target=admit_target("wasm"),
        required_modules={"nativepkg.ndimage._nd_image"},
    )

    assert errors == []
    assert plan is not None
    artifact = plan.artifacts[0]
    symbols = {
        item.symbol: item for item in (*artifact.c_api_symbols, *artifact.abi_symbols)
    }
    assert symbols[data_symbol].status == (
        "cpython_abi_link" if data_symbol == "PyExc_TypeError" else "external_link"
    )
    assert "undefined_symbols" in symbols[data_symbol].source


@pytest.mark.parametrize("package_symbol", ["npy_cabs", "shared_helper"])
def test_external_native_artifact_plan_resolves_symbols_from_package_sibling(
    native_archives: NativeArchiveFixtureCatalog,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    package_symbol: str,
) -> None:
    # Same-package binary definitions resolve both NumPy C-API and ordinary
    # native helpers; admission does not depend on a package/symbol-name special case.
    external_root = tmp_path / "site"
    monkeypatch.setattr(
        cli_external_native,
        "wasm_external_link_provider_symbol_classes",
        lambda _target_triple=None: {},
    )
    secondary_overrides = {
        "target_triple": "wasm32-wasip1",
        "platform_tag": "wasm32_wasip1",
        "runtime_linkage": "static_link",
        "artifact_kind": "wasm_relocatable_object",
        "object_closure": {
            "required_c_api_symbols": [],
            "undefined_symbols": [package_symbol],
        },
    }
    _write_external_native_artifact(
        external_root,
        native_archives=native_archives,
        package="nativepkg",
        relative_module="linalg._umath_linalg",
        artifact_name="_umath_linalg.molt.wasm",
        artifact_bytes=_wasm_extension_artifact(
            "nativepkg.linalg._umath_linalg",
            "molt_nativepkg_linalg",
            imports=(package_symbol,),
        ),
        manifest_overrides=secondary_overrides,
    )
    plan, errors = resolve_native_artifact_plan(
        external_module_roots=(external_root,),
        admitted_packages={"nativepkg"},
        target=admit_target("wasm"),
        required_modules={"nativepkg.linalg._umath_linalg"},
    )
    assert plan is None
    assert any(f"symbol {package_symbol!r} is missing" in error for error in errors)

    _write_external_native_artifact(
        external_root,
        native_archives=native_archives,
        package="nativepkg",
        relative_module="_core._multiarray_umath",
        artifact_name="_multiarray_umath.molt.wasm",
        artifact_bytes=_wasm_extension_artifact(
            "nativepkg._core._multiarray_umath", "molt_nativepkg_core", package_symbol
        ),
        manifest_overrides={
            "target_triple": "wasm32-wasip1",
            "platform_tag": "wasm32_wasip1",
            "runtime_linkage": "static_link",
            "artifact_kind": "wasm_relocatable_object",
            "object_closure": {
                "required_c_api_symbols": [],
                "undefined_symbols": [],
            },
        },
    )
    monkeypatch.setattr(
        cli_external_native,
        "wasm_external_link_provider_symbol_classes",
        lambda _target_triple=None: pytest.fail(
            "package provider must not scan WASI archives"
        ),
    )
    inspected: list[Path] = []
    inspect = cli_external_native._inspect_source_extension_artifact_symbols

    def capture_inspection(path: Path, **kwargs):
        inspected.append(path)
        return inspect(path, **kwargs)

    monkeypatch.setattr(
        cli_external_native,
        "_inspect_source_extension_artifact_symbols",
        capture_inspection,
    )
    plan, errors = resolve_native_artifact_plan(
        external_module_roots=(external_root,),
        admitted_packages={"nativepkg"},
        target=admit_target("wasm"),
        required_modules={"nativepkg.linalg._umath_linalg"},
    )
    assert errors == []
    assert plan is not None
    assert {artifact.module for artifact in plan.artifacts} == {
        "nativepkg.linalg._umath_linalg",
        "nativepkg._core._multiarray_umath",
    }
    assert len(inspected) == len(set(inspected)) == 2
    secondary = next(
        artifact
        for artifact in plan.artifacts
        if artifact.module == "nativepkg.linalg._umath_linalg"
    )
    symbols = {
        item.symbol: item for item in (*secondary.c_api_symbols, *secondary.abi_symbols)
    }
    assert symbols[package_symbol].status == "package_native"


def _write_package_symbol_wasm_artifact(
    external_root: Path,
    native_archives: NativeArchiveFixtureCatalog,
    module: str,
    *,
    functions: tuple[str, ...] = (),
    imports: tuple[str, ...] = (),
    defined_data: tuple[str, ...] = (),
    undefined_data: tuple[str, ...] = (),
    artifact_bytes: bytes | None = None,
    overrides: dict[str, Any] | None = None,
    package: str = "nativepkg",
) -> tuple[Path, Path]:
    return _write_external_native_artifact(
        external_root,
        native_archives=native_archives,
        package=package,
        relative_module=module,
        artifact_name=f"{module}.molt.wasm",
        artifact_bytes=(
            artifact_bytes
            if artifact_bytes is not None
            else _wasm_exporting_i64_unary_symbols(
                (f"PyInit_{module}", *functions),
                imports=imports,
                defined_data_symbols=defined_data,
                undefined_data_symbols=undefined_data,
            )
        ),
        manifest_overrides={
            "target_triple": "wasm32-wasip1",
            "platform_tag": "wasm32_wasip1",
            "runtime_linkage": "static_link",
            "artifact_kind": "wasm_relocatable_object",
            **(overrides or {}),
        },
    )


@pytest.mark.parametrize("cyclic", [False, True])
def test_external_native_package_symbol_closure_selects_transitive_providers(
    native_archives: NativeArchiveFixtureCatalog,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    cyclic: bool,
) -> None:
    monkeypatch.setattr(
        cli_external_native,
        "wasm_external_link_provider_symbol_classes",
        lambda _target_triple=None: pytest.fail(
            "package closure must not scan WASI archives"
        ),
    )
    root = tmp_path / "site"
    for module, function, imports in (
        ("consumer", "helper_a", ("helper_b",)),
        ("middle", "helper_b", ("helper_c",)),
        ("leaf", "helper_c", ("helper_a",) if cyclic else ()),
    ):
        _write_package_symbol_wasm_artifact(
            root, native_archives, module, functions=(function,), imports=imports
        )
    plan, errors = resolve_native_artifact_plan(
        external_module_roots=(root,),
        admitted_packages={"nativepkg"},
        target=admit_target("wasm"),
        required_modules={"nativepkg.consumer"},
    )
    assert errors == []
    assert plan is not None
    assert {artifact.module for artifact in plan.artifacts} == {
        "nativepkg.consumer",
        "nativepkg.middle",
        "nativepkg.leaf",
    }


@pytest.mark.parametrize(
    ("consumer_kind", "provider_kind"),
    [("data", "data"), ("data", "function"), ("function", "data")],
)
def test_external_native_package_symbol_closure_requires_exact_binary_kind(
    native_archives: NativeArchiveFixtureCatalog,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    consumer_kind: str,
    provider_kind: str,
) -> None:
    monkeypatch.setattr(
        cli_external_native,
        "wasm_external_link_provider_symbol_classes",
        lambda _target_triple=None: {},
    )
    root = tmp_path / "site"
    _write_package_symbol_wasm_artifact(
        root,
        native_archives,
        "consumer",
        imports=("shared_helper",) if consumer_kind == "function" else (),
        undefined_data=("shared_helper",) if consumer_kind == "data" else (),
    )
    _write_package_symbol_wasm_artifact(
        root,
        native_archives,
        "provider",
        functions=("shared_helper",) if provider_kind == "function" else (),
        defined_data=("shared_helper",) if provider_kind == "data" else (),
    )
    plan, errors = resolve_native_artifact_plan(
        external_module_roots=(root,),
        admitted_packages={"nativepkg"},
        target=admit_target("wasm"),
        required_modules={"nativepkg.consumer"},
    )
    if consumer_kind != provider_kind:
        assert plan is None
        assert any(
            "shared_helper" in error and "kind mismatch" in error for error in errors
        )
    else:
        assert errors == []
        assert plan is not None
        assert {artifact.module for artifact in plan.artifacts} == {
            "nativepkg.consumer",
            "nativepkg.provider",
        }


@pytest.mark.parametrize("mismatch", ["signature", "module"])
def test_external_native_package_symbol_closure_checks_function_import_contract(
    native_archives: NativeArchiveFixtureCatalog,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    mismatch: str,
) -> None:
    monkeypatch.setattr(
        cli_external_native,
        "wasm_external_link_provider_symbol_classes",
        lambda _target_triple=None: {},
    )
    root = tmp_path / "site"
    consumer = _wasm_extension_artifact(
        "nativepkg.consumer", imports=("shared_helper",)
    )
    provider = _wasm_extension_artifact("nativepkg.provider", "shared_helper")
    if mismatch == "signature":
        provider = wasm_artifact._build_wasm_sections(
            [
                (
                    section_id,
                    payload.replace(b"\x60\x01\x7e\x01\x7e", b"\x60\x01\x7f\x01\x7f")
                    if section_id == 1
                    else payload.replace(b"\x42\x00\x0b", b"\x41\x00\x0b")
                    if section_id == 10
                    else payload,
                )
                for section_id, payload in wasm_artifact.parse_wasm_sections(provider)
            ]
        )
    else:
        consumer = wasm_artifact._build_wasm_sections(
            [
                (
                    section_id,
                    payload.replace(b"\x03env", b"\x03bad")
                    if section_id == 2
                    else payload,
                )
                for section_id, payload in wasm_artifact.parse_wasm_sections(consumer)
            ]
        )
    _write_package_symbol_wasm_artifact(
        root, native_archives, "consumer", artifact_bytes=consumer
    )
    _write_package_symbol_wasm_artifact(
        root, native_archives, "provider", artifact_bytes=provider
    )
    plan, errors = resolve_native_artifact_plan(
        external_module_roots=(root,),
        admitted_packages={"nativepkg"},
        target=admit_target("wasm"),
        required_modules={"nativepkg.consumer"},
    )
    assert plan is None
    expected = "package provider has" if mismatch == "signature" else "module/kind"
    assert any("shared_helper" in error and expected in error for error in errors)


@pytest.mark.parametrize(
    "defect",
    ["target", "python", "abi", "package", "root", "digest", "closure", "ambiguous"],
)
def test_external_native_package_symbol_closure_rejects_invalid_provider(
    native_archives: NativeArchiveFixtureCatalog,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    defect: str,
) -> None:
    monkeypatch.setattr(
        cli_external_native,
        "wasm_external_link_provider_symbol_classes",
        lambda _target_triple=None: {},
    )
    root = tmp_path / "site"
    _write_package_symbol_wasm_artifact(
        root, native_archives, "consumer", imports=("shared_helper",)
    )
    overrides = {
        "target": {"target_triple": "wasm32-unknown-unknown"},
        "python": {"target_python": "py313"},
        "abi": {"abi_tag": "molt_abi2"},
    }.get(defect, {})
    provider_root = tmp_path / "other-site" if defect == "root" else root
    _, manifest_path = _write_package_symbol_wasm_artifact(
        provider_root,
        native_archives,
        "provider",
        functions=("shared_helper",),
        overrides=overrides,
        package="otherpkg" if defect == "package" else "nativepkg",
    )
    if defect in {"digest", "closure"}:
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
        if defect == "digest":
            manifest["extension_sha256"] = "0" * 64
        else:
            manifest["object_closure"]["defined_symbols"].remove("shared_helper")
        manifest_path.write_text(json.dumps(manifest), encoding="utf-8")
    if defect == "ambiguous":
        _write_package_symbol_wasm_artifact(
            root, native_archives, "duplicate", functions=("shared_helper",)
        )
    plan, errors = resolve_native_artifact_plan(
        external_module_roots=(root, provider_root) if defect == "root" else (root,),
        admitted_packages={"nativepkg", "otherpkg"},
        target=admit_target("wasm"),
        required_modules={"nativepkg.consumer"},
    )
    assert plan is None
    assert errors
    if defect == "ambiguous":
        assert any(
            "shared_helper" in error and "ambiguous providers" in error
            for error in errors
        )
    elif defect == "digest":
        assert any("extension_sha256 mismatch" in error for error in errors)
    elif defect == "closure":
        assert any("object_closure" in error for error in errors)
    else:
        assert any("symbol 'shared_helper' is missing" in error for error in errors)


@pytest.mark.parametrize(
    "symbol",
    [
        "PyLong_FromLong",
        "molt_alloc",
        compiled_execution_symbol("molt_alloc"),
        "molt_unregistered_runtime_helper",
    ],
)
def test_external_native_package_symbol_closure_rejects_runtime_authority_collision(
    native_archives: NativeArchiveFixtureCatalog,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    symbol: str,
) -> None:
    monkeypatch.setattr(
        cli_external_native,
        "wasm_external_link_provider_symbol_classes",
        lambda _target_triple=None: {},
    )
    root = tmp_path / "site"
    _write_package_symbol_wasm_artifact(
        root, native_archives, "consumer", imports=(symbol,)
    )
    _write_package_symbol_wasm_artifact(
        root, native_archives, "provider", functions=(symbol,)
    )
    plan, errors = resolve_native_artifact_plan(
        external_module_roots=(root,),
        admitted_packages={"nativepkg"},
        target=admit_target("wasm"),
        required_modules={"nativepkg.consumer"},
    )
    assert plan is None
    assert any(
        symbol in error and "collides with canonical" in error for error in errors
    )


def test_run_wrapper_build_anchors_relative_file_before_child_project_cwd(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    project = tmp_path / "project"
    caller = project / "scripts"
    caller.mkdir(parents=True)
    entry = caller / "demo.py"
    entry.write_bytes(b"print('caller')\n")
    (project / "demo.py").write_bytes(b"print('wrong-project-relative-entry')\n")
    monkeypatch.chdir(caller)
    _fix_wrapper_build_driver(monkeypatch)
    child_env = ProcessEnvironment({"MOLT_HERMETIC_MODULE_ROOTS": "1"})
    output = project / "program"
    child_entries: list[Path] = []

    def fake_run_completed_command(
        cmd: list[str], **kwargs: object
    ) -> subprocess.CompletedProcess[str]:
        assert kwargs["cwd"] == project
        assert kwargs["env"] == child_env
        child_entries.append(Path(cmd[-1]))
        output.write_bytes(b"published")
        payload = cli_output.json_payload(
            "build",
            "ok",
            data={
                "output": str(output),
                "build_products": reported_launch_products(output),
            },
        )
        return subprocess.CompletedProcess(cmd, 0, json.dumps(payload), "")

    monkeypatch.setattr(
        cli_wrapper_build, "_run_completed_command", fake_run_completed_command
    )
    contract, _, error = cli_wrapper_build._run_wrapper_build(
        file_path="demo.py",
        module=None,
        build_args=[],
        env=child_env,
        project_root=project,
        json_output=True,
        command="run",
        verbose=False,
    )
    assert error is None and contract is not None
    assert child_entries == [entry.absolute()]
    assert contract.consumer_output == output


@pytest.mark.parametrize(
    "split_runtime,explicit_linked,stage",
    [
        (False, True, "linked-validation"),
        (True, False, "facts-scan"),
        (True, False, "split-native-link"),
        (True, True, "facts-scan"),
        (True, True, "split-native-link"),
    ],
)
def test_failed_wasm_link_evidence_survives_private_deployment_cleanup(
    isolated_molt_cache: Path,
    runtime_fixture_root: RuntimeFixtureRoot,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    split_runtime: bool,
    explicit_linked: bool,
    stage: str,
) -> None:
    from tools.wasm_link_fact_provider import preserve_rejected_wasm

    output = tmp_path / "out" / "output.wasm"
    output.parent.mkdir()
    output.write_bytes(b"\0asm\x01\0\0\0")

    runtime_root = tmp_path / "runtime"
    runtime_root.mkdir()
    shared = runtime_root / "molt_runtime.wasm"
    reloc = runtime_root / "molt_runtime_reloc.wasm"
    shared.write_bytes(output.read_bytes())
    reloc.write_bytes(output.read_bytes())
    _write_split_runtime_vfs_support(tmp_path)
    _install_fake_wasm_link_runner(
        monkeypatch,
        molt_root=tmp_path,
        fixture_root=runtime_fixture_root,
        app_input_paths=(output,),
    )
    original_runner = cli_non_native_output._run_completed_command
    linked = output.with_name("output_linked.wasm")
    old_outputs = {
        linked: b"old-linked",
        output.with_name("manifest.json"): b"old-manifest",
    }
    if split_runtime:
        old_outputs.update(
            {
                output.with_name("app.wasm"): b"old-app",
                output.with_name("molt_runtime.wasm"): b"old-runtime",
            }
        )
    for destination, data in old_outputs.items():
        destination.write_bytes(data)
    kept: list[Path] = []
    generations: list[Path] = []
    rejected = b"\0asm\x01\0\0\0rejected-link-output"

    def rejected_link(
        command: list[str], **kwargs: object
    ) -> subprocess.CompletedProcess[str]:
        if "--wasm-facts-scanner" not in command:
            return original_runner(command, **kwargs)
        private_output = (
            Path(command[command.index("--output") + 1])
            if "--output" in command
            else Path(command[command.index("--split-output-dir") + 1]) / "app.wasm"
        )
        generations.append(private_output.parent)
        evidence_root = Path(command[command.index("--failure-evidence-dir") + 1])
        assert evidence_root == output.parent / "wasm-link-evidence"
        assert not evidence_root.is_relative_to(private_output.parent)
        kept.append(preserve_rejected_wasm(rejected, evidence_root, stage=stage))
        return subprocess.CompletedProcess(
            command, 1, "", f"rejected input kept at {kept[-1]}"
        )

    monkeypatch.setattr(cli_non_native_output, "_run_completed_command", rejected_link)
    prepared, error = cli_non_native_output._prepare_non_native_build_result(
        validate_inputs=lambda: None,
        is_wasm=True,
        linked=explicit_linked,
        require_linked=False,
        linked_output_path=linked if explicit_linked else None,
        output_artifact=output,
        json_output=True,
        runtime_state=_prepared_runtime_pair_state(shared, reloc),
        ensure_runtime_wasm_both=lambda _required=None: True,
        runtime_cargo_profile="dev-fast",
        molt_root=tmp_path,
        split_runtime=split_runtime,
        wasm_facts_scanner=tmp_path / "molt-wasm-facts",
        app_export_contract_path=empty_app_export_contract(tmp_path, "app"),
        resolved_capability_policy=CapabilityManifest().resolve(),
        source_digests=bytes(20),
    )
    assert prepared is None and error is not None
    assert len(kept) == len(generations) == 1
    assert not generations[0].exists()
    assert kept[0].read_bytes() == rejected
    assert {
        destination: destination.read_bytes() for destination in old_outputs
    } == old_outputs


@contextlib.contextmanager
def _real_frontend_fake_backend(
    project: Path,
    cache_root: Path,
    workers: int,
    host_syntax_facts: cli_syntax_facts.SyntaxFactsProducer,
    *,
    observe: Callable[[dict[str, Any], FunctionDigests], dict[str, object]]
    | None = None,
) -> Iterator[tuple[list[dict[str, object]], list[Path]]]:
    """Share the session's admitted compiler, keeping each build's records private."""
    from molt.default_paths import syntax_facts_store_root

    records: list[dict[str, object]] = []

    producer = replace(host_syntax_facts, store=syntax_facts_store_root(cache_root))
    backend_bin = project / "fixture-backend"
    if not backend_bin.exists():
        backend_bin.write_bytes(b"one unchanged backend image")
    with pytest.MonkeyPatch.context() as patch:
        patch.setenv("MOLT_PROJECT_ROOT", str(ROOT))
        patch.setenv("MOLT_CACHE", str(cache_root))
        patch.setenv("CARGO_TARGET_DIR", str(cache_root / "cargo-target"))
        patch.setattr(cli_build_inputs, "_find_project_root", lambda start: project)
        patch.setenv("MOLT_FRONTEND_PARALLEL_MODULES", str(workers))
        if workers:
            # Keep real admission and pool creation under declared test inputs.
            patch.setenv(host_capacity.MEMORY_SLICE_ENV, str(4 * 1024**3))
            patch.setattr(host_capacity, "cpu_count", lambda: 4)
            patch.setattr(
                host_capacity, "_probe_memory_bytes", lambda: (8 * 1024**3, 6 * 1024**3)
            )
        patch.setenv("MOLT_FRONTEND_PARALLEL_MIN_MODULES", "2")
        patch.setenv("MOLT_FRONTEND_PARALLEL_MIN_PREDICTED_COST", "0")
        patch.setenv("MOLT_FRONTEND_PARALLEL_TARGET_COST_PER_WORKER", "1")
        patch.setattr(cli_backend_compile, "_backend_daemon_enabled", lambda: False)
        patch.setattr(
            cli_backend_compile,
            "_backend_bin_path",
            lambda *args, **kwargs: backend_bin,
        )
        patch.setattr(
            cli_backend_binary,
            "_ensure_backend_binary",
            lambda backend_bin, *args, **kwargs: (
                cli_backend_binary._BackendBinaryEnsureResult(
                    ok=True,
                    cache_compiler_fingerprint="same-admitted-compiler",
                    binary=backend_bin,
                )
            ),
        )
        stub_compiler_admission(patch)
        backend_ir_files: list[Path] = []
        _install_fake_backend_compile(patch, backend_ir_files=backend_ir_files)
        patch.setattr(
            cli_frontend_pipeline,
            "build_syntax_facts_table",
            lambda **_kwargs: cli_syntax_facts.SyntaxFactsTable(lambda: producer),
        )
        prepare = cli_backend_cache_setup._prepare_backend_cache_setup

        def capture(**kwargs):
            result = prepare(**kwargs)
            if observe is None:
                return result
            # Observe the real final CLI IR and actual cache authority, including
            # on a warm backend hit. No test-side IR sorting or fake frontend.
            record = observe(kwargs["ir"], kwargs["function_digests"])
            record["actual_cache_key"] = result.cache_key
            record["actual_function_cache_key"] = result.function_cache_key
            assert record["actual_cache_key"] and record["actual_function_cache_key"]
            records.append(record)
            return result

        patch.setattr(cli_backend_cache_setup, "_prepare_backend_cache_setup", capture)
        yield records, backend_ir_files


def _assert_backend_reuse(
    cache: Mapping[str, Any], *, warm: bool, dispatches: int
) -> None:
    # The final CLI result includes the lookup under the compile lock. A reported
    # hit alone cannot show that the one-shot backend never ran.
    assert cache["enabled"] is True
    assert cache["hit"] is warm, f"expected backend cache hit={warm}"
    assert dispatches == (0 if warm else 1), f"backend dispatches={dispatches}"


def test_warm_backend_proof_rejects_a_miss_or_a_hidden_recompile() -> None:
    with pytest.raises(AssertionError, match="expected backend cache hit"):
        _assert_backend_reuse({"enabled": True, "hit": False}, warm=True, dispatches=0)
    with pytest.raises(AssertionError, match="backend dispatches"):
        _assert_backend_reuse({"enabled": True, "hit": True}, warm=True, dispatches=1)


@dataclass(frozen=True)
class _CliBuildEvidence:
    diagnostics: Mapping[str, object]
    initializers: dict[str, str]
    bodies: Counter[str]
    operations: Counter[str]


def _cli_build_diagnostics(
    project: Path,
    entry: str,
    output: str,
    backend_ir_files: Sequence[Path],
    *,
    warm: bool = False,
) -> _CliBuildEvidence:
    from molt.source_callable_bodies import (
        PublishedSourceFunction,
        SourceInitializerFacts,
    )

    before = len(backend_ir_files)
    initializers: dict[str, str] = {}
    bodies: Counter[str] = Counter()
    operations: Counter[str] = Counter()

    type Prepared = tuple[_PreparedBackendIR | None, cli_output.CliFailure | None]

    def observe[**P](prepare: Callable[P, Prepared]) -> Callable[P, Prepared]:
        def capture(*args: P.args, **kwargs: P.kwargs) -> Prepared:
            result = prepare(*args, **kwargs)
            if result[1] is not None:
                return result
            integration_state = kwargs["integration_state"]
            assert isinstance(integration_state, cli_models._FrontendIntegrationState)
            # Lowering runs inside prepare. Its original seeds include pruned
            # bodies and Python workers' Rust callables. Read only their headers.
            for seed in integration_state.function_digest_seeds:
                function = seed.function
                if not isinstance(function, PublishedSourceFunction):
                    continue
                module = function["module"]
                assert isinstance(module, str)
                bodies[module] += 1
                operations[module] += function.facts.op_count
                if isinstance(function.facts, SourceInitializerFacts):
                    assert module not in initializers, (
                        f"duplicate initializer for {module}"
                    )
                    initializers[module] = seed.digest.hex()
            return result

        return capture

    stdout = io.StringIO()
    with pytest.MonkeyPatch.context() as patch, contextlib.redirect_stdout(stdout):
        patch.setattr(
            BACKEND_IR, "_prepare_backend_ir", observe(BACKEND_IR._prepare_backend_ir)
        )
        result = cli_build_command.build(
            BuildRequest(
                file_path=str(project / entry),
                emit="obj",
                output=str(project / output),
                profile="dev",
                deterministic=False,
                json_output=True,
                diagnostics=True,
            )
        )
    if result != 0:
        raise AssertionError(
            f"{entry} build failed with {result} ({stdout.getvalue()[:800]})"
        )
    data = json.loads(stdout.getvalue())["data"]
    _assert_backend_reuse(
        data["cache"], warm=warm, dispatches=len(backend_ir_files) - before
    )
    return _CliBuildEvidence(
        data["compile_diagnostics"], initializers, bodies, operations
    )


def _assert_lowering_owners(
    evidence: _CliBuildEvidence,
    *,
    workers: int,
    required_rust: set[str],
    misses: set[str] | frozenset[str] = frozenset(),
    hits: set[str] | frozenset[str] = frozenset(),
) -> dict[str, str]:
    """Account for every module once. Only Python workers observe a cache."""
    diagnostics = evidence.diagnostics
    frontend = diagnostics["frontend_parallel"]
    assert isinstance(frontend, dict)
    assert frontend["workers"] == workers
    assert frontend["enabled"] is (workers > 0)

    # Start with the admitted plan. The initializer reports and timing rows
    # can all lose the same transitive module together.
    closure = diagnostics["binary_image_closure"]
    assert isinstance(closure, dict)
    planned = closure["compile_modules"]
    modules = set(planned)
    assert len(modules) == len(planned) == diagnostics["compile_module_count"]
    assert misses.isdisjoint(hits), "a Python module cannot both hit and miss"
    python_modules = misses | hits
    if outside := python_modules - modules:
        raise AssertionError(f"Unplanned Python owners {sorted(outside)[:5]}")
    rust_modules = modules - python_modules
    if missing := required_rust - rust_modules:
        raise AssertionError(f"missing Rust owners {sorted(missing)[:5]}")
    digests = frontend["rust_module_initializer_digests"]
    counts = frontend["rust_module_initializer_source_lowering"]
    for label, names in (
        ("digests", digests),
        ("owners", frontend["rust_module_initializer_owners"]),
        ("counts", counts),
    ):
        changed = rust_modules.symmetric_difference(names)
        if changed:
            raise AssertionError(
                f"Rust {label} differ from compile plan in {sorted(changed)[:5]}"
            )
        assert len(names) == len(rust_modules), f"duplicate Rust {label}"
    _assert_same_fields(evidence.initializers, digests, "admitted initializer digest")
    publication = frontend["source_body_publication"]
    assert publication["initializer_bodies"] == len(rust_modules)
    assert publication["source_bodies"] == evidence.bodies.total()
    for name, digest in digests.items():
        assert len(bytes.fromhex(digest)) == 32, (
            f"invalid initializer digest for {name}"
        )
        assert counts[name]["rust_bodies"] == evidence.bodies[name], name
        assert counts[name]["rust_ops"] == evidence.operations[name], name
        assert counts[name]["rust_modules"] == 1, name
        assert counts[name]["rust_module_initializers"] == 1, name
        assert counts[name]["rust_initializer_source_reparses"] == 0, name

    expected = dict.fromkeys(rust_modules, "rust_module_initializer")
    expected.update(dict.fromkeys(misses, "parallel" if workers else "serial_disabled"))
    expected.update(
        dict.fromkeys(hits, "parallel_cache_hit" if workers else "serial_cache_hit")
    )
    rows = frontend["worker_timings"]
    actual = {row["module"]: row["mode"] for row in rows}
    assert len(actual) == len(rows), "duplicate module lowering"
    _assert_same_fields(expected, actual, "module lowering owner or cache mode")

    lowering = frontend["source_lowering"]
    assert lowering["rust_modules"] == len(rust_modules)
    assert lowering["rust_module_initializers"] == len(rust_modules)
    assert lowering["rust_initializer_source_reparses"] == 0
    assert lowering["cached_modules"] == len(hits)
    for field, count in (
        ("python_module_initializers", len(python_modules)),
        ("python_modules_visited", len(misses)),
        ("cold_modules", len(misses)),
    ):
        assert lowering.get(field, 0) == count, field
    # A Python worker can admit Rust callable bodies on a miss. With no
    # misses, every Rust body and operation comes from the initializer rows.
    for field in ("rust_bodies", "rust_ops"):
        published = sum(row[field] for row in counts.values())
        if misses:
            assert lowering[field] >= published, field
        else:
            assert lowering[field] == published, field
    if not misses:
        assert lowering.get("python_bodies", 0) == lowering.get("python_ops", 0) == 0
    if python_modules:
        cache = diagnostics["frontend_lowering_cache"]
        assert isinstance(cache, dict)
        assert cache["observed"] == len(python_modules)
        assert cache["hits"] == len(hits) and cache["misses"] == len(misses)
    else:
        assert "frontend_lowering_cache" not in diagnostics, (
            "unexpected Python lowering"
        )
    return digests


def _assert_same_fields(
    first: Mapping[str, object], second: Mapping[str, object], context: str
) -> None:
    """Identify a changed module or wire format without dumping the entire IR."""
    changed = set(first) ^ set(second)
    changed.update(k for k in first.keys() & second.keys() if first[k] != second[k])
    if changed:
        raise AssertionError(
            f"{context} differs in {sorted(changed)[:5]} ({len(changed)} total)"
        )


def _capture_hashseed_cli_builds(
    project: Path,
    cache_root: Path,
    workers: int,
    output: str,
    host_syntax_facts: cli_syntax_facts.SyntaxFactsProducer,
    mixed: bool,
) -> dict[str, object]:
    """Real CLI/frontend/cache inputs; replace only native artifact production."""
    from tests.determinism.test_ir_determinism import _executable_ir_record

    def observe(ir: dict[str, Any], digests: FunctionDigests) -> dict[str, object]:
        return _executable_ir_record(ir, function_digests=digests)

    with _real_frontend_fake_backend(
        project, cache_root, workers, host_syntax_facts, observe=observe
    ) as (records, calls):
        cold = _cli_build_diagnostics(project, "main.py", output, calls)
        warm = _cli_build_diagnostics(project, "main.py", output, calls, warm=True)
    assert len(records) == 2
    _assert_same_fields(records[0], records[1], "cold and warm CLI output")
    leaves = {"alpha", "beta"} if mixed else set()
    required = {"__future__", "main", "alpha", "beta"} - leaves
    initializers = _assert_lowering_owners(
        cold, workers=workers, required_rust=required, misses=leaves
    )
    reused = _assert_lowering_owners(
        warm, workers=workers, required_rust=required, hits=leaves
    )
    _assert_same_fields(initializers, reused, "cold and warm initializer identity")
    return {"record": records[0], "initializers": initializers}


@pytest.mark.slow
@pytest.mark.long_pole
@pytest.mark.parametrize("mixed", [False, True], ids=["rust", "mixed"])
def test_programs_share_the_lowered_form_of_every_imported_module(
    tmp_path: Path,
    mixed: bool,
    host_syntax_facts: cli_syntax_facts.SyntaxFactsProducer,
) -> None:
    # The entry's name once entered every module's lowering identity, so each
    # new program re-lowered its whole import closure: 0 of 41 modules reused
    # between two copies of one subprocess program. Only the entry lowers anew.
    project = tmp_path / "project"
    project.mkdir()
    (project / "shared.py").write_text(
        "def value():\n    return 41 + 1\n", encoding="utf-8"
    )
    entry_text = "import shared\nprint(shared.value())\n"
    if mixed:
        # Non-annotation future features require the Python worker. Keep a
        # Rust-owned shared dependency underneath two real cache consumers.
        for name in ("left", "right"):
            (project / f"{name}.py").write_text(
                "from __future__ import division\nimport shared\nvalue = shared.value()\n",
                encoding="utf-8",
            )
        entry_text = (
            "from __future__ import division\nimport left\nimport right\n"
            "print(left.value + right.value)\n"
        )
    for name in ("first", "second"):
        (project / f"{name}.py").write_text(entry_text, encoding="utf-8")
    shared = {"__future__", "shared"}
    imports = {"left", "right"} if mixed else set()
    with _real_frontend_fake_backend(
        project, tmp_path / "cache", 0, host_syntax_facts
    ) as (_, calls):
        first = _assert_lowering_owners(
            _cli_build_diagnostics(project, "first.py", "first.o", calls),
            workers=0,
            required_rust=shared if mixed else shared | {"first"},
            misses=imports | {"first"} if mixed else set(),
        )
        second = _assert_lowering_owners(
            _cli_build_diagnostics(project, "second.py", "second.o", calls),
            workers=0,
            required_rust=shared if mixed else shared | {"second"},
            misses={"second"} if mixed else set(),
            hits=imports,
        )
        _assert_same_fields(
            {k: v for k, v in first.items() if k != "first"},
            {k: v for k, v in second.items() if k != "second"},
            "shared initializer identity across entry points",
        )
        if mixed:
            repeated = _cli_build_diagnostics(
                project, "second.py", "repeat.o", calls, warm=True
            )
            hits = imports | {"second"}
            repeat = _assert_lowering_owners(
                repeated, workers=0, required_rust=shared, hits=hits
            )
            _assert_same_fields(second, repeat, "repeated initializer identity")

            # Challenge the plan without naming any required Rust modules.
            def check_plan() -> None:
                _assert_lowering_owners(
                    repeated, workers=0, required_rust=set(), hits=hits
                )

            check_plan()
            frontend = repeated.diagnostics["frontend_parallel"]
            assert isinstance(frontend, dict)
            totals = frontend["source_lowering"]
            for field in ("python_module_initializers", "rust_ops"):
                totals[field] += 1
                with pytest.raises(AssertionError, match=field):
                    check_plan()
                totals[field] -= 1

            # Even consistent summaries can misreport the admitted work.
            work = frontend["rust_module_initializer_source_lowering"]["shared"]
            for field in ("rust_bodies", "rust_ops"):
                work[field] -= 1
                totals[field] -= 1
                with pytest.raises(AssertionError, match="shared"):
                    check_plan()
                work[field] += 1
                totals[field] += 1
            digests = frontend["rust_module_initializer_digests"]
            original = digests["shared"]
            digests["shared"] = bytes(32).hex()
            with pytest.raises(AssertionError, match="digest.*shared"):
                check_plan()
            digests["shared"] = original

            rows = frontend["worker_timings"]
            cached = next(row for row in rows if row["module"] in hits)
            cached["mode"] = "serial_disabled"
            with pytest.raises(AssertionError, match="cache mode"):
                check_plan()
            cached["mode"] = "serial_cache_hit"

            # Drop the transitive import from every owner projection,
            # including its share of the totals.
            del frontend["rust_module_initializer_digests"]["shared"]
            frontend["rust_module_initializer_owners"].remove("shared")
            omitted = frontend["rust_module_initializer_source_lowering"].pop("shared")
            for field, value in omitted.items():
                totals[field] -= value
            frontend["worker_timings"] = [
                row for row in rows if row["module"] != "shared"
            ]
            with pytest.raises(AssertionError, match="compile plan.*shared"):
                check_plan()


@pytest.mark.slow
@pytest.mark.long_pole
@pytest.mark.parametrize("workers", [0, 2])
def test_warm_module_products_reuse_serialized_ir(
    tmp_path: Path,
    workers: int,
    host_syntax_facts: cli_syntax_facts.SyntaxFactsProducer,
) -> None:

    project = tmp_path / "project"
    project.mkdir()
    (project / "main.py").write_text(
        "from collections import ChainMap\nprint(ChainMap({'x': 42})['x'])\n",
        encoding="utf-8",
    )
    # Compare the bytes the CLI sends, including the full lease. Keeping two
    # base64 copies of every serialization in pytest used over 18 GiB here.
    import filecmp
    import tempfile

    def observe(ir: dict[str, Any], digests: FunctionDigests) -> dict[str, object]:
        assert ir["functions"] and any(fn.get("ops") for fn in ir["functions"])
        for view in ("lease", "json"):
            path = Path(directory) / f"{view}-{len(records)}"
            if view == "lease":
                with path.open("wb") as binary:
                    BackendIrProgram(ir, digests).write(binary)
            else:
                with path.open("w", encoding="utf-8", newline="") as text:
                    CACHE_KEYS._write_backend_ir_text(text, ir)
            assert path.stat().st_size > 0
            if records:
                reference = path.with_name(f"{view}-0")
                assert filecmp.cmp(reference, path, shallow=False), (
                    f"cold and warm {view} differ "
                    f"({reference.stat().st_size} and {path.stat().st_size} bytes)"
                )
                path.unlink()
                reference.unlink()
        # The product identifies the payload by header and ordered body digests.
        # Re-encoding all functions in one Python JSON string adds another 2.4 GB.
        payload = CACHE_KEYS._cache_backend_payload_ir(ir)
        return {"cache_digest": CACHE_KEYS._cache_payload_digest(payload, digests)}

    with (
        tempfile.TemporaryDirectory(dir=tmp_path) as directory,
        _real_frontend_fake_backend(
            project, tmp_path / "cache", workers, host_syntax_facts, observe=observe
        ) as (records, calls),
    ):
        cold = _cli_build_diagnostics(project, "main.py", "program.o", calls)
        warm = _cli_build_diagnostics(project, "main.py", "program.o", calls, warm=True)
    assert len(records) == 2
    _assert_same_fields(records[0], records[1], "cold and warm cache identity")
    required = {
        "main",
        "collections",
        "__future__",
        "importlib._bootstrap_external",
        "operator",
    }
    _assert_same_fields(
        _assert_lowering_owners(cold, workers=workers, required_rust=required),
        _assert_lowering_owners(warm, workers=workers, required_rust=required),
        "cold and warm initializer identity",
    )


# Each frontend worker mode under two fixed and two independently random hash
# seeds. All eight cold/warm builds are compared: any seed- or worker-dependent
# production-byte/cache-key difference fails. Random seeds add coverage across runs.
_HASHSEED_BUILDS = (
    (0, "0"),
    (0, "1"),
    (2, "42"),
    (2, "12345"),
    (0, "random"),
    (0, "random"),
    (2, "random"),
    (2, "random"),
)


@pytest.mark.slow
@pytest.mark.long_pole
@pytest.mark.parametrize("mixed", [False, True], ids=["rust", "mixed"])
def test_cli_cold_warm_production_bytes_and_cache_keys_ignore_hashseed(
    tmp_path: Path,
    mixed: bool,
    host_syntax_facts: cli_syntax_facts.SyntaxFactsProducer,
) -> None:
    project = tmp_path / "project"
    project.mkdir()
    (project / "pyproject.toml").write_text(
        '[project]\nname="seed-proof"\nversion="0.1.0"\n', encoding="utf-8"
    )
    (project / "main.py").write_text(
        "import beta\nimport alpha\nprint(alpha.VALUE + beta.compute(4))\n",
        encoding="utf-8",
    )
    prefix = "from __future__ import division\n" if mixed else ""
    (project / "alpha.py").write_text(
        prefix + "LEFT, RIGHT, *TAIL = [1, 2, 3, 4]\nVALUE = LEFT + RIGHT + TAIL[0]\n",
        encoding="utf-8",
    )
    (project / "beta.py").write_text(
        prefix
        + "def compute(limit):\n    return sum([value := item * 2 for item in range(limit)])\n",
        encoding="utf-8",
    )

    def build(index: int) -> dict[str, dict[str, object]]:
        workers, seed = _HASHSEED_BUILDS[index]
        cache = tmp_path / f"cache-{index}"
        # Fresh interpreters inherit pytest's isolated storage and Cargo
        # selectors, but not its session fixture. Pass the admitted generation
        # and fingerprint, never the host's writable store or build environment.
        script = f"""
import json, sys
from pathlib import Path
sys.path[:0] = [{str(ROOT / "src")!r}, {str(ROOT)!r}]
from molt.cli.syntax_facts import SyntaxFactsProducer
from tests.cli.test_cli_import_collection import _capture_hashseed_cli_builds
producer = SyntaxFactsProducer(
    binary=Path({str(host_syntax_facts.binary)!r}),
    store=None,
    cache_compiler_fingerprint={host_syntax_facts.cache_compiler_fingerprint!r},
)
print(json.dumps(_capture_hashseed_cli_builds(
    Path({str(project)!r}), Path({str(cache)!r}), {workers}, "output-{index}.o", producer, {mixed!r}
)))
"""
        completed = run_cli_test_process(
            [sys.executable, "-c", script],
            cwd=ROOT,
            env={**os.environ, "PYTHONHASHSEED": seed},
            capture_output=True,
            text=True,
            timeout=180,
        )
        assert completed.returncode == 0, completed.stderr
        assert completed.stdout.strip()
        return json.loads(completed.stdout)

    first = build(0)
    with ThreadPoolExecutor(max_workers=3) as executor:
        rest = list(executor.map(build, range(1, len(_HASHSEED_BUILDS))))
    for (workers, seed), result in zip(_HASHSEED_BUILDS[1:], rest, strict=True):
        for field in ("initializers", "record"):
            _assert_same_fields(
                first[field],
                result[field],
                f"{field} with {workers} workers and seed {seed}",
            )


def test_frontend_semantic_fingerprint_ignores_hashseed(tmp_path: Path) -> None:
    """The declared producer set and its digest are seed-independent."""
    results = []
    for seed in ("0", "12345"):
        script = f"""
import json, os, sys
from pathlib import Path
sys.path[:0] = [{str(ROOT / "src")!r}, {str(ROOT)!r}]
os.environ["MOLT_CACHE"] = {str(tmp_path / f"cache-{seed}")!r}
from molt.cli import cache_fingerprints as fingerprints
snapshot = fingerprints._frontend_semantic_tooling_snapshot()
print(json.dumps({{"paths": [str(path) for path in snapshot.source_paths], "fingerprint": snapshot.fingerprint}}))
"""
        completed = run_cli_test_process(
            [sys.executable, "-c", script],
            cwd=ROOT,
            env={**os.environ, "PYTHONHASHSEED": seed},
            capture_output=True,
            text=True,
            timeout=120,
        )
        assert completed.returncode == 0, completed.stderr
        result = json.loads(completed.stdout)
        assert result["paths"], "the snapshot keyed no compiler source"
        results.append(result)
    assert results[0] == results[1]


@pytest.mark.parametrize("renumbered", [False, True])
@pytest.mark.parametrize("legacy_version", [1, 2])
def test_new_source_hash_namespace_starts_cold(tmp_path, renumbered, legacy_version):
    import hashlib
    import json
    from molt.cli import module_source

    source = tmp_path / "source.py"
    source.write_bytes(b"x = 1\n")
    metadata = source.stat()
    key = {
        "path": str(source),
        "size": metadata.st_size,
        "mtime_ns": metadata.st_mtime_ns,
        "ctime_ns": metadata.st_ctime_ns,
        "inode": metadata.st_ino,
        "device": metadata.st_dev + int(renumbered),
    }
    if legacy_version == 2:
        del key["inode"], key["device"]
        key.update(file_id=f"{metadata.st_ino:032x}", volume="apple-uuid:" + "1" * 32)
    digest = hashlib.sha256(
        json.dumps(key, sort_keys=True, separators=(",", ":")).encode()
    ).hexdigest()
    cache = tmp_path / "cache"
    namespace = cache / "source_hash_cache"
    if legacy_version == 2:
        namespace /= "v2"
    legacy = namespace / digest[:2] / (digest + ".json")
    legacy.parent.mkdir(parents=True)
    sha = hashlib.sha256(b"x = 1\n").hexdigest()
    legacy.write_text(
        json.dumps({"version": legacy_version, **key, "source_sha256": sha}),
        encoding="utf-8",
    )
    before = legacy.read_bytes()
    found = module_source._read_persistent_source_hash(
        cache,
        path_str=str(source),
        size=metadata.st_size,
        mtime_ns=metadata.st_mtime_ns,
        ctime_ns=metadata.st_ctime_ns,
        inode=metadata.st_ino,
        mode=metadata.st_mode,
    )
    assert found is None
    assert legacy.read_bytes() == before
    current = list((cache / "source_hash_cache" / "v3").rglob("*.json"))
    assert current == []


def test_module_frontend_generator_uses_scoped_inputs() -> None:
    gen = cli_frontend_worker._module_frontend_generator(
        module_name="main",
        logical_source_path="/tmp/main.py",
        module_execution_kind="script",
        type_hint_policy="ignore",
        enable_phi=True,
        stdlib_allowlist=("json",),
        module_chunking=False,
        module_chunk_max_ops=0,
        target_python=TARGET_PYTHON._parse_target_python_version("3.14"),
        scoped_inputs=cli_models._ScopedLoweringInputView(
            body_selection=ModuleBodySelection("complete_source"),
            known_modules=("alpha", "main"),
            module_functions={
                "main": {"run": module_function("run", unambiguous_symbol=False)}
            },
            native_python_exports=("alpha.native_call",),
            type_facts=None,
        ),
        scoped_known_classes={ClassId("main", "MainClass"): {"fields": {}}},
        target_sys_platform=None,
        module_source_role="user",
        namespace_premise=None,
    )

    assert gen.module_name == "main"
    assert gen.module_execution_kind == "script"
    assert gen.module_source_role == "user"
    assert gen.target_python == (3, 14)
    assert gen.eager_annotations is False
    assert gen.known_modules == {"alpha", "main"}
    assert gen.module_functions["main"]["run"].kind == "sync"
    assert gen.native_python_exports == {"alpha.native_call"}
    assert gen.classes == {ClassId("main", "MainClass"): {"fields": {}}}
