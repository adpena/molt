from __future__ import annotations

from molt.compiler_analysis.python_function_kind import ModuleFunctionIndex

from molt.compilation_target import Target, is_wasm_target
from molt.compiler_analysis.native_support_slice import ModuleBodySelection
from molt.compiler_analysis.python_imports import (
    SourceImportSite,
    ModuleSourceRole,
    SourceAllExports,
    _ImportScanRequests,
    _SourceImportBinding,
    _SourceValueDemand,
    _SourceValueSummary,
)

import ast
import hashlib
import json
import os
from concurrent.futures import Future
from dataclasses import asdict, dataclass, field
from enum import StrEnum
from pathlib import Path
from types import MappingProxyType
from typing import (
    Any,
    Callable,
    Collection,
    Final,
    Literal,
    Mapping,
    NamedTuple,
    Sequence,
    TYPE_CHECKING,
)

from molt.compiler_analysis.python_import_redirects import (
    UNKNOWN_IMPORT_REDIRECTS,
    ImportRedirects,
)
from molt.compiler_analysis.python_source_keys import (
    PythonSourceKey,
)
from molt.backend_environment import CodegenSelection
from molt.cli.output import CliFailure as _CliFailure
from molt.cli.rust_cpu_policy import RustCpuPolicy
from molt.cli.cache_fingerprints import _operation_resolved
from molt.cli.python_import_topology import PythonImportTopology
from molt.native_callable_exports import (
    NativeCallableExport as _ExternalNativeCallableExport,
    NativeCallableExportError,
    normalize_native_callable_export,
)
from molt.target_python import TargetPythonVersion
from molt.type_facts import TypeFacts
from molt.toolchain_identity import (
    StableRegularFileIdentity,
    StableRegularFileObservation,
)

if TYPE_CHECKING:
    from molt.backend_protocol_generated import ProgramLoweringPlan
    from molt.cli.module_cache import _ModuleLoweringContext
    from molt.durable_file_identity import StatToken
    from molt.cli.closed_world_bindings import ModuleNamespaceFacts
    from molt.tool_releases import ToolDiscovery
    from molt.backend_protocol import BackendEmissionOrigin
    from molt.cli.build_request import BuildProfile, TypeHintPolicy
    from molt.cli.link_input_observation import CompilationInputRecord
    from molt.cli.external_native import (
        _ExternalNativeAbiSymbol,
        _ExternalNativeCapiSymbol,
        _ExternalPackageNativeArtifact,
    )
    from molt.cli.frontend_execution import (
        _FrontendLayerExecutionContext,
        _FrontendLayerRuntimeHooks,
    )
    from molt.cli.frontend_parallel import _FrontendWorkerResourceDecision
    from molt.cli.runtime_native_build import (
        _NativeRuntimeBuildFailure,
        NativeRuntimeBuildInputs,
    )
    from molt.cli.runtime_wasm_failure import _RuntimeWasmBuildFailure
    from molt.cli.runtime_wasm_pair_build import _RuntimeWasmPairIdentity
    from molt.cli.function_records import FunctionDigestSeed
    from molt.frontend.module_publication import FunctionAssemblyMetadata
    from molt.compiler_analysis.python_namespace_graph import PythonNamespacePremise
    from molt.frontend.lowering.exception_lowering import (
        SyntaxErrorAttribute,
        SyntaxErrorName,
    )
    from molt.frontend import ClassId, ClassModel
    from molt.cli.backend_artifact_contract import (
        BackendArtifactContract,
        BackendArtifactValidation,
    )
    from molt.capability_manifest import ResolvedRuntimePolicy
    from molt.cli.runtime_identity_schema import RuntimeBuildIdentity
    from molt.cli.runtime_wasm_generation import (
        RuntimeWasmCodegenBinding,
        RuntimeWasmRelocGeneration,
    )
    from molt.cli.runtime_native_codegen import (
        NativeRuntimeCodegenBinding,
        RuntimeCallableBinding,
        WasmRuntimeCallableBinding,
    )
    from molt.cli.runtime_native_generation import NativeRuntimeGeneration
    from molt.cli.installed_runtime_contract import InstalledNativeAdmission
    from molt.cli.module_source import (
        _ModuleSourceCatalog,
        PythonSourceSnapshot,
    )
    from molt.cli.source_extension_link_requirements import (
        SourceExtensionLinkRequirements,
    )

BinaryImageKind = Literal[
    "entry_script",
    "entry_module",
    "entry_package",
    "project_entry_script",
    "project_entry_module",
    "project_entry_package",
]
BinaryImageClosureMode = Literal["reachable_only"]
ModuleExecutionKind = Literal["imported", "module", "script"]
BuildEntrySelectorOrigin = Literal["cli", "config", "legacy"]
BuildEntrySelectorTarget = Literal["file", "module"]


@dataclass(frozen=True)
class ModuleSyntaxErrorInfo:
    """Parser constructor arguments plus observable state changed afterward.

    Parser args contain only immutable literals and an optional location
    details tuple. Sparse overrides preserve attributes not represented by args.
    """

    exception_name: SyntaxErrorName
    args: tuple[object, ...]
    attribute_overrides: tuple[tuple[SyntaxErrorAttribute, object], ...]


class _CanonicalPackagePaths(tuple[Path, ...]):
    """Resolve search roots once; immutable authority updates reuse the value."""

    __slots__ = ()

    def __new__(cls, paths: tuple[Path, ...]) -> _CanonicalPackagePaths:
        if isinstance(paths, cls):
            return paths
        return super().__new__(
            cls, dict.fromkeys(_operation_resolved(path) for path in paths)
        )


class _CompleteImportScan(NamedTuple):
    source_requests: _ImportScanRequests
    imports: tuple[str, ...]
    source_executions: tuple[tuple[str | None, Path], ...]
    dynamic_relative_import_candidates: tuple[str, ...] = ()
    requires_runtime_package_anchor: bool = False
    source_demands: tuple[_SourceValueDemand, ...] = ()
    source_bindings: tuple[_SourceImportBinding, ...] = ()
    source_values: _SourceValueSummary = _SourceValueSummary()
    source_sites: tuple[SourceImportSite, ...] = ()
    star_exports: tuple[tuple[str, SourceAllExports], ...] = ()


@dataclass(frozen=True)
class PgoProfileSummary:
    version: str
    hash: str
    hot_functions: list[str]
    branch_counts: dict[str, dict[str, int]] | None = None
    call_counts: dict[str, int] | None = None
    loop_counts: dict[str, dict[str, float | int]] | None = None


@dataclass(frozen=True)
class RuntimeFeedbackSummary:
    schema_version: int
    hash: str
    hot_functions: list[str]


@dataclass(frozen=True, slots=True)
class _ScopedModuleLoweringInputs:
    known_modules: tuple[str, ...]
    direct_call_modules: tuple[str, ...]
    native_callable_exports: dict[str, dict[str, object]]
    native_python_exports: tuple[str, ...]
    body_selection: ModuleBodySelection
    type_facts: TypeFacts | None


@dataclass(frozen=True)
class _ScopedLoweringInputs:
    for_module: Callable[[str], _ScopedModuleLoweringInputs | None]
    body_selections: dict[str, ModuleBodySelection] = field(default_factory=dict)


@dataclass(frozen=True)
class _ScopedLoweringInputView:
    known_modules: tuple[str, ...]
    module_functions: ModuleFunctionIndex
    type_facts: TypeFacts | None
    direct_call_modules: tuple[str, ...] = ()
    native_callable_exports: dict[str, dict[str, Any]] = field(default_factory=dict)
    native_python_exports: tuple[str, ...] = ()
    body_selection: ModuleBodySelection = field(kw_only=True)
    known_modules_payload: list[str] = field(default_factory=list)
    known_modules_set: frozenset[str] = field(default_factory=frozenset)
    direct_call_modules_payload: list[str] = field(default_factory=list)
    direct_call_modules_set: frozenset[str] = field(default_factory=frozenset)
    native_callable_exports_payload: dict[str, dict[str, Any]] = field(
        default_factory=dict
    )
    native_python_exports_payload: list[str] = field(default_factory=list)
    native_python_exports_set: frozenset[str] = field(default_factory=frozenset)

    def __post_init__(self) -> None:
        if not self.known_modules_payload and self.known_modules:
            object.__setattr__(self, "known_modules_payload", list(self.known_modules))
        if not self.known_modules_set and self.known_modules:
            object.__setattr__(self, "known_modules_set", frozenset(self.known_modules))
        if not self.direct_call_modules_payload and self.direct_call_modules:
            object.__setattr__(
                self,
                "direct_call_modules_payload",
                list(self.direct_call_modules),
            )
        if not self.direct_call_modules_set and self.direct_call_modules:
            object.__setattr__(
                self,
                "direct_call_modules_set",
                frozenset(self.direct_call_modules),
            )
        if not self.native_callable_exports_payload and self.native_callable_exports:
            object.__setattr__(
                self,
                "native_callable_exports_payload",
                {
                    name: dict(self.native_callable_exports[name])
                    for name in sorted(self.native_callable_exports)
                },
            )
        if not self.native_python_exports_payload and self.native_python_exports:
            object.__setattr__(
                self,
                "native_python_exports_payload",
                list(self.native_python_exports),
            )
        if not self.native_python_exports_set and self.native_python_exports:
            object.__setattr__(
                self,
                "native_python_exports_set",
                frozenset(self.native_python_exports),
            )
        if not isinstance(self.body_selection, ModuleBodySelection):
            raise ValueError("lowering requires a module body selection")


@dataclass(frozen=True)
class _ModuleGraphMetadata:
    # Each lowered module's namespace premise and the callables its reached
    # code reads or demands, from the held lowering plan's rows.
    namespace_premise_by_module: Mapping[str, PythonNamespacePremise]
    demanded_callables_by_module: Mapping[str, frozenset[PythonSourceKey]]
    logical_source_path_by_module: Mapping[str, str]
    namespace_portions_by_module: Mapping[str, tuple[str, ...]]
    module_is_package_by_module: Mapping[str, bool]
    module_execution_kind_by_module: Mapping[str, ModuleExecutionKind]
    module_source_role_by_module: Mapping[str, ModuleSourceRole]
    frontend_module_costs: Mapping[str, float] | None


@dataclass(frozen=True)
class _BinaryImageScope:
    kind: BinaryImageKind
    selector_source: str
    entry_module: str
    source_path: Path
    project_root: Path
    module_roots: tuple[Path, ...]
    root_modules: tuple[str, ...] = ()
    closure_mode: BinaryImageClosureMode = "reachable_only"

    def __post_init__(self) -> None:
        object.__setattr__(self, "source_path", self.source_path.resolve())
        object.__setattr__(self, "project_root", self.project_root.resolve())
        object.__setattr__(
            self,
            "module_roots",
            # Search-root spelling has already been selected by the entry
            # authority (Windows keeps script-directory aliases).
            tuple(dict.fromkeys(root.absolute() for root in self.module_roots)),
        )
        if not self.root_modules:
            object.__setattr__(self, "root_modules", (self.entry_module,))
        else:
            object.__setattr__(
                self,
                "root_modules",
                tuple(dict.fromkeys(self.root_modules)),
            )

    @classmethod
    def from_entry(
        cls,
        *,
        kind: BinaryImageKind,
        selector_source: str,
        entry_module: str,
        source_path: Path,
        project_root: Path,
        module_roots: Sequence[Path],
    ) -> "_BinaryImageScope":
        return cls(
            kind=kind,
            selector_source=selector_source,
            entry_module=entry_module,
            source_path=source_path,
            project_root=project_root,
            module_roots=tuple(module_roots),
            root_modules=(entry_module,),
        )

    def diagnostic_payload(self) -> dict[str, Any]:
        return {
            "kind": self.kind,
            "selector_source": self.selector_source,
            "entry_module": self.entry_module,
            "source_path": os.fspath(self.source_path),
            "project_root": os.fspath(self.project_root),
            "module_roots": [os.fspath(root) for root in self.module_roots],
            "root_modules": list(self.root_modules),
            "closure_mode": self.closure_mode,
        }

    @property
    def entry_execution_kind(self) -> ModuleExecutionKind:
        return "script" if self.kind.endswith("entry_script") else "module"

    def with_root_modules(
        self,
        root_modules: Collection[str],
    ) -> "_BinaryImageScope":
        roots = tuple(dict.fromkeys(root_modules))
        if not roots:
            roots = (self.entry_module,)
        if roots == self.root_modules:
            return self
        return _BinaryImageScope(
            kind=self.kind,
            selector_source=self.selector_source,
            entry_module=self.entry_module,
            source_path=self.source_path,
            project_root=self.project_root,
            module_roots=self.module_roots,
            root_modules=roots,
            closure_mode=self.closure_mode,
        )


@dataclass(frozen=True)
class _FrontendModuleResultTimings:
    visit_s: float
    lower_s: float
    total_s: float
    cache_hit: bool = False
    reused_s: float = 0.0


@dataclass
class _FrontendParallelLayerState:
    results: dict[str, dict[str, Any]] = field(default_factory=dict)
    context_digests: dict[str, _ModuleLoweringContext] = field(default_factory=dict)
    worker_timings_by_module: dict[str, dict[str, Any]] = field(default_factory=dict)
    recorded_worker_timings: list[dict[str, Any]] = field(default_factory=list)
    fallback_reason: str | None = None


@dataclass(frozen=True)
class _FrontendParallelConfig:
    workers: int
    min_modules: int
    min_predicted_cost: float
    target_cost_per_worker: float
    stdlib_min_cost_scale: float
    enabled: bool
    reason: str
    worker_resources: _FrontendWorkerResourceDecision


@dataclass(frozen=True)
class _FrontendLayerPlan:
    candidates: tuple[str, ...]
    predicted_cost_total: float
    effective_min_predicted_cost: float
    stdlib_candidates: int
    workers: int
    policy_reason: str
    mode: str


@dataclass(frozen=True)
class _SerialFrontendLoweringContext:
    syntax_error_modules: Mapping[str, "ModuleSyntaxErrorInfo"]
    module_source_catalog: _ModuleSourceCatalog
    project_root: Path | None
    type_hint_policy: "TypeHintPolicy"
    type_facts: TypeFacts | None
    enable_phi: bool
    known_modules: Collection[str]
    direct_call_modules: Collection[str]
    stdlib_allowlist: Collection[str]
    module_functions: ModuleFunctionIndex
    native_callable_exports: Mapping[str, Mapping[str, Any]]
    native_python_exports: Collection[str]
    source_modules: Collection[str]
    module_chunking: bool
    module_chunk_max_ops: int
    known_modules_sorted: tuple[str, ...]
    stdlib_allowlist_sorted: tuple[str, ...]
    module_dep_closures: dict[str, frozenset[str]]
    scoped_lowering_inputs: "_ScopedLoweringInputs | None"
    module_graph_metadata: "_ModuleGraphMetadata"
    known_classes: Mapping[ClassId, ClassModel]
    frontend_phase_timeout: float | None
    target_python: TargetPythonVersion
    target_sys_platform: str | None


@dataclass(frozen=True)
class _SerialFrontendLoweringHooks:
    record_frontend_timing: Callable[..., None]
    fail: Callable[..., _CliFailure]
    json_output: bool


@dataclass
class _FrontendIntegrationState:
    functions: list[dict[str, Any]]
    known_classes: dict[ClassId, ClassModel]
    function_digest_seeds: list[FunctionDigestSeed] = field(default_factory=list)
    module_lowering_inputs: dict[str, _ModuleLoweringContext] = field(
        default_factory=dict
    )
    global_code_ids: dict[str, int] = field(default_factory=dict)
    function_metadata: dict[str, FunctionAssemblyMetadata] = field(default_factory=dict)
    # Class calls that keep the runtime class protocol, one line per site
    # (call_anatomy.md 4.5, "Constructors"); published with the closed-world
    # binding diagnostics, never kept as per-function assembly metadata.
    constructor_fallbacks: list[str] = field(default_factory=list)
    # Generic sites in Rust source bodies, by the class fact Rust lacks
    # (field_layout or call_target); HF-1188 owns their end.
    class_fact_declines: dict[str, int] = field(default_factory=dict)
    # HF-220: the module that owns each class statement symbol, and the first
    # module whose stamp or layout guard names each symbol.
    class_definition_owners: dict[str, str] = field(default_factory=dict)
    class_definition_references: dict[str, str] = field(default_factory=dict)
    # Each module's global slot layout from its source namespace declaration.
    global_layouts: dict[str, tuple[str, ...]] = field(default_factory=dict)
    # Each module's own function bodies, for the global slot stamps.
    module_functions: dict[str, list[dict[str, Any]]] = field(default_factory=dict)
    # Closed-world bindings (call_anatomy.md 4.5): each module's namespace
    # write facts (own deferred writes and its graph premise) and its
    # transitive import closure.
    module_namespace_facts: dict[str, ModuleNamespaceFacts] = field(
        default_factory=dict
    )
    module_dep_closures: Mapping[str, frozenset[str]] = field(default_factory=dict)
    # IdentityMask words per module from the lowering plan: the builtins its
    # global loads always find. The module registry carries them to the IR.
    module_builtins: Mapping[str, tuple[int, ...]] = field(default_factory=dict)
    # Who can change what an import yields (bedrock §13, D1); unverified
    # until the import plan supplies the graph's fact.
    import_redirects: ImportRedirects = UNKNOWN_IMPORT_REDIRECTS


@dataclass
class _RuntimeArtifactState:
    runtime_lib: Path | None = None
    # The admitted runtime receipt and its immutable selected members.
    runtime_wasm_pair: RuntimeWasmRelocGeneration | None = None
    runtime_wasm_codegen_binding: RuntimeWasmCodegenBinding | None = None
    runtime_wasm_build_inputs: _RuntimeWasmPairIdentity | None = None
    # One build operation's prerequisite discovery. Structural validation still
    # reattests the executable at each actual execution boundary.
    runtime_wasm_validator: ToolDiscovery | None = None
    extra_runtime_features: tuple[str, ...] = ()
    # The build's Rust CPU policy for the native runtime Cargo plan. WASM
    # runtimes always compile for their fixed baseline.
    rust_cpu: RustCpuPolicy = RustCpuPolicy.BASELINE
    native_runtime_build_identity: RuntimeBuildIdentity | None = None
    native_runtime_build_inputs: NativeRuntimeBuildInputs | None = None
    native_runtime_generation: NativeRuntimeGeneration | None = None
    native_runtime_codegen_binding: NativeRuntimeCodegenBinding | None = None
    # LLVM's wasm32 codegen reads the callable set of the relocatable runtime
    # it links against; the WASM backend needs none.
    wasm_runtime_callable_binding: WasmRuntimeCallableBinding | None = None
    # One build operation's installed-cell admission; codegen and final link
    # reuse it through its fences. None for source-checkout runtimes.
    installed_native_admission: InstalledNativeAdmission | None = None
    native_runtime_build_failure: _NativeRuntimeBuildFailure | None = None
    runtime_wasm_build_failure: _RuntimeWasmBuildFailure | None = None
    runtime_lib_ready_future: Future[bool] | None = None

    @property
    def runtime_callable_binding(self) -> RuntimeCallableBinding | None:
        """The callable set this build's code generation consumes."""
        if self.native_runtime_codegen_binding is not None:
            return self.native_runtime_codegen_binding
        return self.wasm_runtime_callable_binding

    def revoke_native_runtime_admission(self) -> None:
        """Revoke all authority to use this operation's native generation."""
        self.native_runtime_codegen_binding = None
        self.native_runtime_build_identity = None
        self.native_runtime_build_inputs = None
        self.native_runtime_generation = None
        self.installed_native_admission = None


_SharedStdlibCacheValidationToken = tuple[str, tuple[StableRegularFileIdentity, ...]]


@dataclass(frozen=True)
class _BackendCacheSetup:
    backend_environment: Mapping[str, str]
    artifact_contract: BackendArtifactContract
    cache_enabled: bool
    cache_key: str | None
    function_cache_key: str | None
    cache_path: Path | None
    function_cache_path: Path | None
    stdlib_object_path: Path | None
    stdlib_object_cache_key: str | None
    cache_candidates: tuple[tuple[str, Path], ...]
    cache_hit: bool
    cache_hit_tier: str | None
    stdlib_object_manifest: str | None = None
    stdlib_modules_json: str | None = None
    stdlib_modules: frozenset[str] = field(default_factory=frozenset)
    stdlib_contract_validation_token: _SharedStdlibCacheValidationToken | None = None
    stdlib_cache_entry_path: Path | None = None
    backend_emission_origin: BackendEmissionOrigin | None = None
    backend_binary_observation: StableRegularFileObservation | None = None
    output_validation: BackendArtifactValidation | None = None


@dataclass(frozen=True)
class _BuildDiagnosticsContext:
    diagnostics_enabled: bool
    diagnostics_start: float
    phase_starts: Mapping[str, float]
    image_scope: _BinaryImageScope | None
    binary_image_closure: Mapping[str, Any] | None
    binary_image_analysis: Mapping[str, Any] | None
    module_graph: Mapping[str, Path]
    module_graph_operation_counts: Mapping[str, int]
    module_reasons: Mapping[str, set[ModuleReason]]
    frontend_module_timings: Sequence[dict[str, Any]]
    allocation_diagnostics_enabled: bool
    frontend_parallel_details: Mapping[str, Any]
    profile: str
    backend_daemon_health: Mapping[str, Any] | None
    backend_daemon_cached: bool | None
    backend_daemon_cache_tier: str | None
    backend_daemon_config_digest: str | None
    diagnostics_path_spec: str | None
    artifacts_root: Path
    entry_module: str
    entry_path: Path
    module_graph_import_queries: Mapping[str, Mapping[str, object]] | None = None
    module_graph_stage_sec: Mapping[str, float] | None = None


@dataclass(frozen=True)
class _FrontendTimingRecorderConfig:
    enabled: bool
    raw: bool
    threshold: float
    json_output: bool


@dataclass(frozen=True)
class _ExternalNativeModuleAttrPublishSpec:
    provider_module: str
    attr: str


@dataclass(frozen=True)
class _ExternalNativeModuleInitSpec:
    module: str
    init_symbol: str = ""
    module_attr_exports: tuple[_ExternalNativeModuleAttrPublishSpec, ...] = ()
    direct_symbol_exports: tuple[_ExternalNativeCallableExport, ...] = ()
    alias_of: str = ""

    @property
    def is_extension(self) -> bool:
        return bool(self.init_symbol)

    @property
    def is_alias(self) -> bool:
        return bool(self.alias_of)


@dataclass(frozen=True)
class PinnedCPlan:
    """The reached standard library modules that Molt compiles from CPython's C.

    `digest` names the pinned text. `modules` is sorted and not empty.
    """

    release: str
    digest: str
    modules: tuple[str, ...]


@dataclass(frozen=True)
class PinnedCArchive:
    """The built archive: what the link takes, and what its objects ask for."""

    requirements: SourceExtensionLinkRequirements
    runtime_symbols: frozenset[str]


@dataclass(frozen=True)
class _ExternalPackageNativeArtifactPlan:
    artifacts: tuple[_ExternalPackageNativeArtifact, ...] = ()
    pinned_c: PinnedCPlan | None = None
    # Set once, before any runtime build reads the exports that it needs.
    pinned_c_archive: PinnedCArchive | None = None

    @property
    def links_native_code(self) -> bool:
        return bool(self.artifacts) or self.pinned_c is not None

    def digest_payload(self) -> dict[str, Any]:
        payload: dict[str, object] = {
            "artifacts": [artifact.digest_payload() for artifact in self.artifacts]
        }
        if self.pinned_c is not None:
            payload["pinned_c"] = asdict(self.pinned_c)
        return payload

    def runtime_export_symbols(self) -> frozenset[str]:
        """Exact runtime symbols required by the plan's native object closure.

        This is a property of the admitted package plan, not of its later
        staging location.  Keeping it here lets runtime build identity close
        before backend code generation needs the executable runtime layout and
        prevents the staged-artifact projection from becoming a second symbol
        authority.
        """
        symbols: set[str] = set()
        if self.pinned_c_archive is not None:
            symbols.update(self.pinned_c_archive.runtime_symbols)
        for artifact in self.artifacts:
            symbols.update(
                symbol.symbol
                for symbol in artifact.c_api_symbols
                if symbol.status == "cpython_abi_link"
            )
            symbols.update(
                symbol.symbol
                for symbol in artifact.abi_symbols
                if (symbol.status, symbol.primitive_class)
                in {
                    ("external_link", "molt_cpython_abi_link_import"),
                    ("runtime_backed", "wasm_runtime_import"),
                }
            )
        return frozenset(symbols)

    @staticmethod
    def _module_prefixes(name: str) -> set[str]:
        parts = name.split(".")
        return {".".join(parts[:idx]) for idx in range(1, len(parts) + 1)}

    @staticmethod
    def _capsule_module_name(capsule: str) -> str | None:
        parts = tuple(part for part in capsule.split(".") if part)
        if len(parts) < 2:
            return None
        return ".".join(parts[:-1])

    @classmethod
    def _artifact_capsule_alias_module_names(
        cls,
        artifact: _ExternalPackageNativeArtifact,
    ) -> tuple[str, ...]:
        alias_modules = {
            module_name
            for capsule in artifact.provided_capsules
            for module_name in (cls._capsule_module_name(capsule),)
            if module_name is not None and module_name != artifact.module
        }
        return tuple(sorted(alias_modules))

    @staticmethod
    def _support_init_module_names(
        artifact: _ExternalPackageNativeArtifact,
    ) -> set[str]:
        names: set[str] = set()
        for rel_path, _digest in artifact.support_file_sha256:
            parts = rel_path.replace("\\", "/").split("/")
            if not parts or parts[-1] != "__init__.py":
                continue
            module_parts = parts[:-1]
            if module_parts:
                names.add(".".join(module_parts))
        return names

    @staticmethod
    def _support_python_module_names(
        artifact: _ExternalPackageNativeArtifact,
    ) -> set[str]:
        names: set[str] = set()
        for rel_path, _digest in artifact.support_file_sha256:
            module_name = (
                _ExternalPackageNativeArtifactPlan._support_python_module_name(rel_path)
            )
            if module_name is not None:
                names.add(module_name)
        return names

    @staticmethod
    def _support_python_module_name(
        rel_path: str,
        *,
        include_init: bool = False,
    ) -> str | None:
        normalized = rel_path.replace("\\", "/")
        if not normalized.endswith(".py"):
            return None
        parts = normalized.split("/")
        if not parts:
            return None
        if parts[-1] == "__init__.py":
            if not include_init:
                return None
            module_parts = parts[:-1]
        else:
            module_parts = [*parts[:-1], parts[-1][:-3]]
        if not module_parts:
            return None
        return ".".join(module_parts)

    @classmethod
    def _artifact_base_module_names(
        cls,
        artifact: _ExternalPackageNativeArtifact,
    ) -> tuple[set[str], set[str]]:
        support_init_modules = cls._support_init_module_names(artifact)
        names = set(cls._module_prefixes(artifact.package))
        names.update(cls._module_prefixes(artifact.module))
        names.update(support_init_modules)
        for module_name in cls._artifact_capsule_alias_module_names(artifact):
            names.update(cls._module_prefixes(module_name))
        for module_name in cls._support_python_module_names(artifact):
            names.update(cls._module_prefixes(module_name))
        return names, support_init_modules

    @staticmethod
    def _package_source_root(
        package_dir: Path,
        package: str,
    ) -> Path:
        package_source_root = package_dir.resolve()
        package_parts = tuple(part for part in package.split(".") if part)
        if (
            package_parts
            and len(package_source_root.parts) >= len(package_parts)
            and tuple(package_source_root.parts[-len(package_parts) :]) == package_parts
        ):
            package_source_root = package_source_root.parents[len(package_parts) - 1]
        return package_source_root

    def support_sources(
        self,
    ) -> tuple[tuple[_ExternalPackageNativeArtifact, str, Path, str], ...]:
        """Each artifact's Python support sources: module, path and pinned digest.

        A package ``__init__.py`` is a support source only when native code
        imports that package by name.
        """
        sources: list[tuple[_ExternalPackageNativeArtifact, str, Path, str]] = []
        runtime_import_modules = self.runtime_python_import_module_names()
        for artifact in self.artifacts:
            package_source_root = self._package_source_root(
                artifact.package_dir,
                artifact.package,
            )
            for rel_path, digest in artifact.support_file_sha256:
                module_name = self._support_python_module_name(rel_path)
                if module_name is None:
                    init_module_name = self._support_python_module_name(
                        rel_path,
                        include_init=True,
                    )
                    module_name = (
                        init_module_name
                        if init_module_name in runtime_import_modules
                        else None
                    )
                if module_name is not None:
                    path = package_source_root / Path(rel_path.replace("\\", "/"))
                    sources.append((artifact, module_name, path.resolve(), digest))
        return tuple(sources)

    def runtime_python_imports(self) -> frozenset[str]:
        return frozenset(
            name
            for artifact in self.artifacts
            for name in artifact.runtime_python_imports
        )

    def runtime_python_import_module_names(self) -> frozenset[str]:
        return frozenset(
            name
            for artifact in self.artifacts
            for name in artifact.runtime_python_import_modules
        )

    def native_module_names(self) -> frozenset[str]:
        names: set[str] = set()
        for artifact in self.artifacts:
            base_names, support_init_modules = self._artifact_base_module_names(
                artifact
            )
            names.update(base_names)
            for exported_name in artifact.python_exports:
                parts = exported_name.split(".")
                names.update(".".join(parts[:idx]) for idx in range(1, len(parts)))
                if (
                    exported_name == artifact.package
                    or exported_name == artifact.module
                    or exported_name in support_init_modules
                ):
                    names.add(exported_name)
            exported_names = (
                export.qualified_name for export in artifact.callable_exports
            )
            for exported_name in exported_names:
                parts = exported_name.split(".")
                names.update(".".join(parts[:idx]) for idx in range(1, len(parts)))
            for export in artifact.callable_exports:
                if export.provider_module is not None:
                    names.update(self._module_prefixes(export.provider_module))
        return frozenset(names)

    def native_callable_export_names(self) -> frozenset[str]:
        return frozenset(
            export.qualified_name
            for artifact in self.artifacts
            for export in artifact.callable_exports
        )

    def native_python_export_names(self) -> frozenset[str]:
        return frozenset(
            export_name
            for artifact in self.artifacts
            for export_name in artifact.python_exports
        )

    def native_callable_exports_by_qualified_name(self) -> dict[str, dict[str, Any]]:
        exports, _conflicts = self._merged_native_callable_exports()
        return {
            export.qualified_name: export.digest_payload()
            for _origin_module, export in exports
        }

    @staticmethod
    def _native_callable_contract_display(
        export: _ExternalNativeCallableExport,
        *,
        effective_provider: str | None,
    ) -> str:
        return (
            f"binding={export.binding}, abi={export.abi}, "
            f"symbol={export.symbol!r}, provider={effective_provider!r}, "
            f"arity={export.arity!r}, effects={export.effects!r}, "
            f"deterministic={export.deterministic!r}"
        )

    def _merged_native_callable_exports(
        self,
    ) -> tuple[
        tuple[tuple[str, _ExternalNativeCallableExport], ...],
        tuple[str, ...],
    ]:
        qualified_contracts: dict[
            str,
            tuple[
                tuple[object, ...],
                str,
                str,
                _ExternalNativeCallableExport,
            ],
        ] = {}
        conflicts: list[str] = []
        for artifact in self.artifacts:
            for export in artifact.callable_exports:
                try:
                    normalized = normalize_native_callable_export(
                        export.digest_payload(),
                        qualified_name=export.qualified_name,
                    )
                except NativeCallableExportError as exc:
                    conflicts.append(
                        f"native callable export {export.qualified_name!r} is invalid: {exc}"
                    )
                    continue
                effective_provider = (
                    normalized.provider_module or artifact.module
                    if normalized.binding == "module_attr"
                    else None
                )
                contract = (
                    normalized.binding,
                    normalized.abi,
                    normalized.symbol,
                    effective_provider,
                    normalized.arity,
                    normalized.effects,
                    normalized.deterministic,
                )
                origin = f"{artifact.module} ({artifact.manifest_path})"
                prior = qualified_contracts.get(normalized.qualified_name)
                if prior is None:
                    qualified_contracts[normalized.qualified_name] = (
                        contract,
                        origin,
                        artifact.module,
                        normalized,
                    )
                elif prior[0] != contract:
                    prior_export = prior[3]
                    prior_effective_provider = (
                        prior_export.provider_module or prior[2]
                        if prior_export.binding == "module_attr"
                        else None
                    )
                    prior_display = self._native_callable_contract_display(
                        prior_export,
                        effective_provider=prior_effective_provider,
                    )
                    current_display = self._native_callable_contract_display(
                        normalized,
                        effective_provider=effective_provider,
                    )
                    conflicts.append(
                        f"native callable export {normalized.qualified_name!r} has "
                        f"conflicting declarations: {prior[1]} "
                        f"({prior_display}) and {origin} ({current_display})"
                    )

        symbol_contracts: dict[str, tuple[str, int, str]] = {}
        for qualified_name in sorted(qualified_contracts):
            export = qualified_contracts[qualified_name][3]
            if export.binding != "direct_symbol" or export.symbol is None:
                continue
            contract = (
                export.abi,
                export.wrapper_payload_arity,
                export.qualified_name,
            )
            prior = symbol_contracts.get(export.symbol)
            if prior is None:
                symbol_contracts[export.symbol] = contract
                continue
            if prior[:2] != contract[:2]:
                conflicts.append(
                    f"direct symbol {export.symbol!r} has conflicting callable "
                    f"contracts: {prior[2]} ({prior[0]}, arity={prior[1]}) and "
                    f"{contract[2]} ({contract[0]}, arity={contract[1]})"
                )
        merged = tuple(
            (
                qualified_contracts[name][2],
                qualified_contracts[name][3],
            )
            for name in sorted(qualified_contracts)
        )
        return merged, tuple(sorted(set(conflicts)))

    def native_callable_contract_conflicts(self) -> tuple[str, ...]:
        _exports, conflicts = self._merged_native_callable_exports()
        return conflicts

    def native_module_init_specs(self) -> tuple[_ExternalNativeModuleInitSpec, ...]:
        specs: dict[str, _ExternalNativeModuleInitSpec] = {}
        if self.pinned_c is not None:
            for module in self.pinned_c.modules:
                specs[module] = _ExternalNativeModuleInitSpec(
                    module=module, init_symbol=f"PyInit_{module}"
                )
        module_attr_exports: dict[str, set[_ExternalNativeModuleAttrPublishSpec]] = {}
        direct_symbol_exports: dict[str, set[_ExternalNativeCallableExport]] = {}
        merged_callable_exports, _conflicts = self._merged_native_callable_exports()
        for artifact in self.artifacts:
            names, _support_init_modules = self._artifact_base_module_names(artifact)
            capsule_alias_modules = self._artifact_capsule_alias_module_names(artifact)
            for exported_name in artifact.python_exports:
                parts = exported_name.split(".")
                names.update(".".join(parts[:idx]) for idx in range(1, len(parts)))
                if exported_name in {artifact.package, artifact.module}:
                    names.add(exported_name)
            for origin_module, export in merged_callable_exports:
                if origin_module != artifact.module:
                    continue
                parts = export.qualified_name.split(".")
                names.update(".".join(parts[:idx]) for idx in range(1, len(parts)))
                provider_module = export.provider_module or origin_module
                if export.binding == "module_attr":
                    names.update(self._module_prefixes(provider_module))
                if export.binding == "module_attr" and export.module != provider_module:
                    names.add(export.module)
                    module_attr_exports.setdefault(export.module, set()).add(
                        _ExternalNativeModuleAttrPublishSpec(
                            provider_module=provider_module,
                            attr=export.name,
                        )
                    )
                if export.binding == "direct_symbol":
                    names.add(export.module)
                    direct_symbol_exports.setdefault(export.module, set()).add(export)
            for name in names:
                if name == artifact.module and artifact.init_symbol:
                    specs[name] = _ExternalNativeModuleInitSpec(
                        module=name,
                        init_symbol=artifact.init_symbol,
                    )
                elif name not in specs:
                    specs[name] = _ExternalNativeModuleInitSpec(module=name)
            for alias_module in capsule_alias_modules:
                existing = specs.get(alias_module)
                if existing is not None and existing.is_extension:
                    continue
                specs[alias_module] = _ExternalNativeModuleInitSpec(
                    module=alias_module,
                    alias_of=artifact.module,
                )
            for runtime_module in artifact.runtime_python_import_modules:
                # Modules the extension imports dynamically at runtime must
                # be dispatchable by name through isolate import; the plain
                # spec supplies the dispatcher entry while the compiled
                # Python init (which always exists for these support-custody
                # modules) wins at function emission. Parent packages are
                # already covered by the artifact base-name expansion.
                if runtime_module not in specs:
                    specs[runtime_module] = _ExternalNativeModuleInitSpec(
                        module=runtime_module
                    )
        for module, exports in module_attr_exports.items():
            existing = specs.get(module, _ExternalNativeModuleInitSpec(module=module))
            specs[module] = _ExternalNativeModuleInitSpec(
                module=existing.module,
                init_symbol=existing.init_symbol,
                module_attr_exports=tuple(
                    sorted(exports, key=lambda item: (item.provider_module, item.attr))
                ),
                direct_symbol_exports=existing.direct_symbol_exports,
                alias_of=existing.alias_of,
            )
        for module, exports in direct_symbol_exports.items():
            existing = specs.get(module, _ExternalNativeModuleInitSpec(module=module))
            specs[module] = _ExternalNativeModuleInitSpec(
                module=existing.module,
                init_symbol=existing.init_symbol,
                module_attr_exports=existing.module_attr_exports,
                direct_symbol_exports=tuple(
                    sorted(exports, key=lambda item: item.qualified_name)
                ),
                alias_of=existing.alias_of,
            )
        return tuple(
            specs[name]
            for name in sorted(specs, key=lambda value: (value.count("."), value))
        )

    def digest(self) -> str:
        payload = json.dumps(
            self.digest_payload(),
            sort_keys=True,
            separators=(",", ":"),
        )
        return hashlib.sha256(payload.encode("utf-8")).hexdigest()


_EMPTY_EXTERNAL_PACKAGE_NATIVE_ARTIFACT_PLAN = _ExternalPackageNativeArtifactPlan()


@dataclass(frozen=True)
class _StagedExternalPackageNativeArtifact:
    package: str
    module: str
    runtime_root: Path
    source_path: Path
    source_manifest_path: Path
    staged_path: Path
    staged_manifest_path: Path
    staged_support_paths: tuple[Path, ...]
    extension_sha256: str
    manifest_sha256: str
    capabilities: tuple[str, ...]
    abi_tag: str
    target_triple: str
    platform_tag: str
    runtime_linkage: str
    artifact_kind: str
    link_requirements: SourceExtensionLinkRequirements
    staged_link_input_paths: tuple[Path, ...] = ()
    init_symbol: str = ""
    support_file_sha256: tuple[tuple[str, str], ...] = ()
    provided_capsules: tuple[str, ...] = ()
    required_capsules: tuple[str, ...] = ()
    python_exports: tuple[str, ...] = ()
    callable_exports: tuple[_ExternalNativeCallableExport, ...] = ()
    abi_symbols: tuple[_ExternalNativeAbiSymbol, ...] = ()
    c_api_symbols: tuple[_ExternalNativeCapiSymbol, ...] = ()

    def json_payload(self) -> dict[str, Any]:
        return {
            "package": self.package,
            "module": self.module,
            "runtime_root": str(self.runtime_root),
            "source_path": str(self.source_path),
            "source_manifest_path": str(self.source_manifest_path),
            "staged_path": str(self.staged_path),
            "staged_manifest_path": str(self.staged_manifest_path),
            "staged_support_paths": [str(path) for path in self.staged_support_paths],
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
            "staged_link_input_paths": [
                str(path) for path in self.staged_link_input_paths
            ],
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
class _ImportAdmissionPolicy:
    """Which discovered sources the build compiles.

    A source belongs to the deepest root that contains it. It is external when
    that root is an external root (MOLT_MODULE_ROOTS, --lib-path, PYTHONPATH,
    site-packages), and then only direct entry imports and admitted packages
    are compiled. Program roots hold the program's own source: the project,
    cwd, src and vendor roots, the root a script entry adds and the entry's
    top-level package (``_resolve_build_entry``). A program root wins over an
    external root that equals or contains it, so the entry's own package is
    never third-party code, wherever its root came from.
    """

    external_roots: tuple[Path, ...] = ()
    program_roots: tuple[Path, ...] = ()
    admitted_external_packages: frozenset[str] = frozenset()
    native_artifact_source_packages: frozenset[str] = frozenset()

    def __post_init__(self) -> None:
        program_roots = tuple(
            dict.fromkeys(root.resolve() for root in self.program_roots)
        )
        external_roots = tuple(
            root
            for root in dict.fromkeys(root.resolve() for root in self.external_roots)
            if root not in program_roots
        )
        admitted = frozenset(
            name.strip()
            for name in self.admitted_external_packages
            if name and name.strip()
        )
        native_artifact_source_packages = frozenset(
            name.strip()
            for name in self.native_artifact_source_packages
            if name and name.strip()
        )
        object.__setattr__(self, "external_roots", external_roots)
        object.__setattr__(self, "program_roots", program_roots)
        object.__setattr__(self, "admitted_external_packages", admitted)
        object.__setattr__(
            self,
            "native_artifact_source_packages",
            native_artifact_source_packages,
        )

    def digest_payload(self) -> dict[str, Any]:
        return {
            "external_roots": [str(root) for root in self.external_roots],
            "program_roots": [str(root) for root in self.program_roots],
            "admitted_external_packages": sorted(self.admitted_external_packages),
            "native_artifact_source_packages": sorted(
                self.native_artifact_source_packages
            ),
        }


@dataclass(frozen=True)
class _ResolvedBuildEntry:
    source_path: Path
    entry_module: str
    module_roots: list[Path]
    entry_tree: ast.Module
    target_python: TargetPythonVersion
    entry_snapshot: PythonSourceSnapshot | None = None
    import_topology: PythonImportTopology = field(default_factory=PythonImportTopology)
    module_root_aliases: tuple[tuple[str, Path], ...] = ()
    external_module_roots: tuple[Path, ...] = ()
    program_module_roots: tuple[Path, ...] = ()
    image_scope: _BinaryImageScope | None = None

    def __post_init__(self) -> None:
        if self.image_scope is None:
            object.__setattr__(
                self,
                "image_scope",
                _BinaryImageScope.from_entry(
                    kind="entry_script",
                    selector_source="legacy:entry",
                    entry_module=self.entry_module,
                    source_path=self.source_path,
                    project_root=self.source_path.parent,
                    module_roots=self.module_roots,
                ),
            )


class ModuleReason(StrEnum):
    """Why the import plan collected a module. Reachability roots derive from it.

    Each producer stamps a root value on the modules it names and the paired
    closure value on the modules those reach (doc 60 slice 1), so diagnostics
    and R3 name roots exactly.
    """

    ENTRY_ROOT = "entry_root"
    ENTRY_CLOSURE = "entry_closure"
    EXPLICIT_ROOT = "explicit_root"
    EXPLICIT_CLOSURE = "explicit_closure"
    RUNTIME_IMPORT_ROOT = "runtime_import_root"
    RUNTIME_IMPORT_CLOSURE = "runtime_import_closure"
    SPAWN_ROOT = "spawn_root"
    SPAWN_CLOSURE = "spawn_closure"
    CORE_REQUIRED = "core_required"
    CORE_CLOSURE = "core_closure"
    PACKAGE_PARENT = "package_parent"
    PACKAGE_PARENT_CLOSURE = "package_parent_closure"
    NATIVE_SUPPORT_SOURCE = "native_support_source"
    NATIVE_SUPPORT_SOURCE_CLOSURE = "native_support_source_closure"
    NATIVE_RUNTIME_PYTHON_IMPORT = "native_runtime_python_import"
    NATIVE_RUNTIME_PYTHON_IMPORT_CLOSURE = "native_runtime_python_import_closure"

    @property
    def closure(self) -> ModuleReason:
        """The value a root producer stamps on the modules its roots reach."""
        try:
            return _CLOSURE_OF_ROOT[self]
        except KeyError:
            raise ValueError(f"{self.value} is a closure reason, not a root") from None


# Each root reason and the closure reason its producer pairs with it: an
# explicit table, never derived from the spelling. A test proves it pairs every
# value of ModuleReason exactly once.
_CLOSURE_OF_ROOT: Final[Mapping[ModuleReason, ModuleReason]] = MappingProxyType(
    {
        ModuleReason.ENTRY_ROOT: ModuleReason.ENTRY_CLOSURE,
        ModuleReason.EXPLICIT_ROOT: ModuleReason.EXPLICIT_CLOSURE,
        ModuleReason.RUNTIME_IMPORT_ROOT: ModuleReason.RUNTIME_IMPORT_CLOSURE,
        ModuleReason.SPAWN_ROOT: ModuleReason.SPAWN_CLOSURE,
        ModuleReason.CORE_REQUIRED: ModuleReason.CORE_CLOSURE,
        ModuleReason.PACKAGE_PARENT: ModuleReason.PACKAGE_PARENT_CLOSURE,
        ModuleReason.NATIVE_SUPPORT_SOURCE: ModuleReason.NATIVE_SUPPORT_SOURCE_CLOSURE,
        ModuleReason.NATIVE_RUNTIME_PYTHON_IMPORT: (
            ModuleReason.NATIVE_RUNTIME_PYTHON_IMPORT_CLOSURE
        ),
    }
)


class RuntimeImportMachinery(StrEnum):
    """The import machinery the target's runtime runs; a target fact the import
    plan's roots depend on (doc 60 slice 1, R1).

    ``PYTHON``: the runtime falls back to the Python import machinery
    (``importlib``, path finders, ``zipimport``), so the plan roots it when a
    module imports. ``REGISTRY_ONLY``: the pure WASM profile strips the
    filesystem the path finders need; the runtime serves compiled modules from
    its registry, so the plan roots no machinery and refuses a program that
    needs it.
    """

    PYTHON = "python"
    REGISTRY_ONLY = "registry_only"

    @classmethod
    def for_build(
        cls, target: Target, wasm_profile: str | None
    ) -> "RuntimeImportMachinery":
        # The backend treats any spelling other than auto, full or pure as auto.
        if is_wasm_target(target) and (wasm_profile or "").strip().lower() == "pure":
            return cls.REGISTRY_ONLY
        return cls.PYTHON


@dataclass(frozen=True)
class _ImportPlan:
    """The program of one held filesystem revision (C2). The compiler's stage
    selects the sources, refused providers, namespace packages and native
    artifacts; each lowering row carries the scan facts its module needs.
    Every field here is a projection of that one answer."""

    image_scope: _BinaryImageScope
    stdlib_allowlist: frozenset[str]
    module_graph: Mapping[str, Path]
    # The raw bytes the stage held for each selected source.
    source_sha256: Mapping[str, str]
    syntax_error_modules: Mapping[str, ModuleSyntaxErrorInfo]
    lowering_plan: ProgramLoweringPlan
    runtime_import_dispatch_roots: frozenset[str]
    spawn_enabled: bool
    namespace_portions_by_module: Mapping[str, tuple[str, ...]]
    known_modules: frozenset[str]
    direct_call_modules: frozenset[str]
    declared_root_modules: frozenset[str]
    entry_reachable_modules: frozenset[str]
    runtime_support_modules: frozenset[str]
    stdlib_support_modules: frozenset[str]
    package_parent_modules: frozenset[str]
    module_graph_metadata: _ModuleGraphMetadata
    native_artifact_plan: _ExternalPackageNativeArtifactPlan
    import_redirects: ImportRedirects
    native_support_function_roots_by_module: Mapping[str, tuple[str, ...]] = field(
        default_factory=dict
    )

    @property
    def namespace_module_names(self) -> frozenset[str]:
        return frozenset(self.namespace_portions_by_module)

    @property
    def known_modules_sorted(self) -> tuple[str, ...]:
        return tuple(sorted(self.known_modules))

    @property
    def stdlib_allowlist_sorted(self) -> tuple[str, ...]:
        return tuple(sorted(self.stdlib_allowlist))

    def closure_payload(self) -> dict[str, Any]:
        return {
            "image": self.image_scope.diagnostic_payload(),
            "known_modules": sorted(self.known_modules),
            # The compiled set is the plan's source modules (doc 60 slice 1, R1).
            "compile_modules": sorted(self.direct_call_modules),
            "declared_root_modules": sorted(self.declared_root_modules),
            "entry_reachable_modules": sorted(self.entry_reachable_modules),
            "runtime_support_modules": sorted(self.runtime_support_modules),
            "stdlib_support_modules": sorted(self.stdlib_support_modules),
            "package_parent_modules": sorted(self.package_parent_modules),
            "runtime_import_dispatch_roots": sorted(self.runtime_import_dispatch_roots),
            "namespace_portions_by_module": {
                name: list(self.namespace_portions_by_module[name])
                for name in sorted(self.namespace_portions_by_module)
            },
            "spawn_enabled": self.spawn_enabled,
            "external_native_artifacts": self.native_artifact_plan.digest_payload(),
            "native_support_function_roots_by_module": {
                module: list(roots)
                for module, roots in sorted(
                    self.native_support_function_roots_by_module.items()
                )
            },
        }


@dataclass(frozen=True)
class _PreparedBuildConfig:
    pgo_profile_summary: PgoProfileSummary | None
    pgo_profile_path: Path | None
    runtime_feedback_summary: RuntimeFeedbackSummary | None
    runtime_feedback_path: Path | None
    pgo_profile_payload: dict[str, Any] | None
    runtime_feedback_payload: dict[str, Any] | None
    cargo_timeout: float | None
    backend_timeout: float | None
    link_timeout: float | None
    frontend_phase_timeout: float | None
    backend_profile: BuildProfile
    runtime_cargo_profile: str
    backend_cargo_profile: str
    resolved_capability_policy: ResolvedRuntimePolicy
    capabilities_source: str | None
    target_python: TargetPythonVersion
    target_sys_platform: str | None
    # The backend-process selection for this build; see CodegenSelection.
    codegen: CodegenSelection

    @property
    def capabilities_list(self) -> list[str]:
        return list(self.resolved_capability_policy.grants.capabilities)

    @property
    def capability_profiles(self) -> list[str]:
        return list(self.resolved_capability_policy.grants.profiles)

    @property
    def manifest_env_vars(self) -> dict[str, str]:
        return self.resolved_capability_policy.to_env_vars()


@dataclass(frozen=True)
class _PreparedBuildPreamble:
    diagnostics_path_spec: str
    diagnostics_enabled: bool
    resolved_diagnostics_verbosity: str
    allocation_diagnostics_enabled: bool
    frontend_timing_raw: str
    frontend_timing_enabled: bool
    frontend_timing_threshold: float
    frontend_module_timings: list[dict[str, Any]]
    frontend_parallel_details: dict[str, Any]
    diagnostics_start: float
    phase_starts: dict[str, float]
    backend_daemon_health: dict[str, Any] | None
    backend_daemon_cached: bool | None
    backend_daemon_cache_tier: str | None
    backend_daemon_config_digest: str | None
    module_reasons: dict[str, set[ModuleReason]]
    stdlib_root: Path
    warnings: list[str]
    rust_cpu: RustCpuPolicy


@dataclass(frozen=True)
class _PreparedBuildRoots:
    cwd_root: Path
    project_root: Path
    molt_root: Path
    sysroot_path: Path | None


@dataclass(frozen=True)
class _PreparedFrontendRunTicket:
    module_order: list[str]
    module_layers: list[list[str]]
    frontend_parallel_config: _FrontendParallelConfig
    frontend_parallel_layers: list[dict[str, Any]]
    frontend_parallel_worker_timings: list[dict[str, Any]]
    frontend_parallel_details: dict[str, Any]
    frontend_layer_execution_context: _FrontendLayerExecutionContext
    frontend_layer_runtime_hooks: _FrontendLayerRuntimeHooks


@dataclass(frozen=True)
class _PreparedBackendSetup:
    backend: str
    runtime_state: _RuntimeArtifactState
    backend_bin: Path
    cache_setup: _BackendCacheSetup
    cache_hit: bool
    cache_hit_tier: str | None
    cache_key: str | None
    function_cache_key: str | None
    cache_path: Path | None
    function_cache_path: Path | None
    stdlib_object_path: Path | None
    cache_candidates: list[tuple[str, Path]]
    runtime_callable_symbols_digest: str = ""
    backend_compiler_fingerprint: str | None = None


@dataclass(frozen=True)
class _PreparedBackendCompile:
    cache_enabled: bool
    cache_hit: bool
    cache_hit_tier: str | None
    backend_daemon_cached: bool | None
    backend_daemon_cache_tier: str | None
    backend_daemon_health: dict[str, Any] | None
    backend_daemon_config_digest: str | None
    backend_emission_origin: BackendEmissionOrigin | None = None
    output_validation: BackendArtifactValidation | None = None


@dataclass(frozen=True)
class _PreparedBackendRuntimeContext:
    runtime_state: _RuntimeArtifactState
    backend_bin: Path
    runtime_lib: Path | None
    ensure_runtime_wasm_both: Callable[[set[str] | frozenset[str] | None], bool]
    cache_setup: _BackendCacheSetup
    cache_hit: bool
    cache_hit_tier: str | None
    cache_key: str | None
    function_cache_key: str | None
    cache_path: Path | None
    function_cache_path: Path | None
    stdlib_object_path: Path | None
    backend_compiler_fingerprint: str | None = None


@dataclass(frozen=True)
class _PreparedNonNativeResult:
    primary_output: Path
    consumer_output: Path
    bundle_root: Path | None
    linked_output_path: Path | None
    success_messages: list[str]
    extra_fields: dict[str, Any]
    artifacts: dict[str, str] | None
    link_input_observation: CompilationInputRecord | None = None
    published_products: Mapping[str, Path] | None = None
    publication_tokens: Mapping[Path, StatToken] | None = None
