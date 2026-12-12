from __future__ import annotations

from molt.compiler_analysis.python_string_facts import (
    SourceStringArguments,
    encode_source_string_arguments,
)
from molt.compiler_analysis.native_support_slice import ModuleBodySelection
from molt.compiler_analysis.python_import_scan import SourceImportPurpose
from molt import compiler_process
from molt import input_report as _input_report
from molt.compiler_analysis.python_function_kind import FunctionKind
from molt.compiler_analysis.python_parameter_classes import (
    ParameterLiteralClass,
    UNMATCHED_ARGUMENT,
)
from molt.compiler_analysis.python_binding_facts import (
    PythonFunctionResult,
    PythonActivationPartition,
    PythonSourceCall,
    PythonSourceCallDispatch,
    PythonSourceCallableDeclaration,
    PythonSourceElement,
    PythonNativeInitializerSource,
    PythonSourceClass,
    ResolvedInitializer,
)

from contextlib import ExitStack
import hashlib
import os
import sys
from dataclasses import asdict
from molt.compiler_analysis.python_imports import (
    ImportScanMode,
    RuntimeCatalogDeferral,
    SourceImportSite,
    SourceImportCall,
    SourceAttributeWrite,
    SourceAllExports,
    SourceDemandPhase,
)
from collections import OrderedDict
from collections.abc import Callable, Mapping, MutableMapping
from concurrent.futures import ProcessPoolExecutor
from pathlib import Path
from itertools import pairwise
from threading import Lock
from typing import Any, NamedTuple, TypedDict, cast, get_args

from molt.cli.frontend_record_files import (
    FrontendRecord,
    frontend_record_files,
    record_digest,
)
from molt.exact_json import decode_frontend_payload, encode_frontend_payload
from molt.cli.owner_scans import (
    ResidentTransfer,
    encode_owner_record,
    is_owner_record,
    read_owner_record,
)
from molt.cli.source_record_store import SourceRecord, shared_source_records
from molt.cli.json_cache import SOURCE_ANALYSIS_CACHE_MAX_BYTES
from molt.cli.cache_fingerprints import (
    _SOURCE_TREE_FINGERPRINT_TRANSACTION,
    _frontend_semantic_tooling_fingerprint,
    _import_scan_tooling_fingerprint,
    _operation_resolved,
    _source_tree_fingerprint_transaction,
)
from molt.cli import module_source as _module_source
from molt.compiler_analysis.python_source_keys import (
    PythonSourceProjection,
    PythonSourceKey,
    PythonSourceLocations,
    decode_python_source_key,
    python_source_contains,
)
from molt.compiler_analysis.python_identity_catalog_generated import (
    PythonElementProtocol,
)
from molt.compiler_analysis.python_namespace_graph import PythonNamespacePremise
from molt.compiler_analysis.python_identity_catalog_generated import (
    ALL_INVALID_MEMBERS,
    INTRINSIC_NONE_WITHOUT_FEATURE,
    IMPORT_CALLABLES,
    PythonImportBehavior,
)
from molt.compiler_analysis.python_value_identity import (
    source_callable_mask,
    possible_runtime_import_call_identities,
)
from molt.compiler_analysis.python_namespace_writes import (
    SUMMARY_SCHEMA,
    PythonNamespaceSummary,
    decode_python_namespace_write,
    python_namespace_write_payload,
)
from molt.compiler_analysis.python_imports import (
    _ImportScanRequests,
    _SourceValueDemand,
    _SourceImportBinding,
    _SourceValueSummary,
    _StaticSourceExecutionRequest,
    _StaticSourcePath,
)
from molt.target_python import (
    TargetPythonVersion,
    _DEFAULT_TARGET_PYTHON_VERSION,
)
from molt import stdlib_intrinsic_policy as _intrinsic_policy
from molt.compiler_analysis.python_imports import (
    ImportResolutionError,
    ImportOperationKind,
    StaticValueKind,
    StaticMetadataValue,
    ModuleImportState,
    StaticImportPlan,
    StaticImportRequest,
)


def _source_argument_name(value: Any) -> int | str | None:
    if value is None or type(value) is str or type(value) is int and value >= 0:
        return value
    raise ValueError("invalid source call argument")


def _source_parameter_name(value: Any) -> str:
    if type(value) is not str:
        raise ValueError("invalid source parameter name")
    return value


def _source_cache_strings(value: Any) -> tuple[str, ...]:
    if not isinstance(value, list) or any(type(item) is not str for item in value):
        raise ValueError("invalid intrinsic source string sequence")
    return tuple(value)


def _source_cache_optional_string(value: Any) -> str | None:
    if value is not None and type(value) is not str:
        raise ValueError("invalid source selector")
    return value


def _source_native_slot(value: Any) -> int | None:
    if value is None or type(value) is int and value >= -1:
        return value
    raise ValueError("invalid native initializer input index")


def _source_cache_optional_strings(value: Any) -> tuple[str | None, ...]:
    if not isinstance(value, list):
        raise ValueError("invalid source selector sequence")
    return tuple(_source_cache_optional_string(item) for item in value)


def _source_cache_sorted_strings(value: Any) -> tuple[str, ...]:
    names = _source_cache_strings(value)
    if any(left >= right for left, right in pairwise(names)):
        raise ValueError("invalid sorted source string sequence")
    return names


def _source_cache_module_keys(value: Any) -> tuple[str, ...] | None:
    if value is None:
        return None
    keys = _source_cache_sorted_strings(value)
    if not keys:
        raise ValueError("invalid empty module cache key set")
    return keys


def _source_cache_bool(value: Any) -> bool:
    if type(value) is not bool:
        raise ValueError("invalid source cache boolean")
    return value


def _source_cache_list(value: Any) -> list[Any]:
    if not isinstance(value, list):
        raise ValueError("invalid source fact sequence")
    return value


def _source_cache_rows(value: Any, width: int) -> list[list[Any]]:
    rows = _source_cache_list(value)
    if any(not isinstance(row, list) or len(row) != width for row in rows):
        raise ValueError("invalid source fact rows")
    return rows


def _source_cache_origins(value: Any) -> frozenset[PythonSourceKey]:
    return frozenset(
        decode_python_source_key(item) for item in _source_cache_list(value)
    )


def _source_cache_record(value: Any, keys: set[str]) -> dict[str, Any]:
    if not isinstance(value, dict) or set(value) != keys:
        raise ValueError("invalid intrinsic source fact record")
    return value


def _source_cache_line(value: Any) -> int:
    if type(value) is not int or value < 1:
        raise ValueError("invalid intrinsic source line")
    return value


def _source_cache_pair(value: Any) -> tuple[str, str]:
    items = _source_cache_strings(value)
    if len(items) != 2:
        raise ValueError("invalid intrinsic source pair")
    return items[0], items[1]


def _source_cache_decode_plan(raw: Any) -> StaticImportPlan:
    item = _source_cache_record(raw, {"modules", "errors", "runtime", "execution"})
    errors = _source_cache_strings(item["errors"])
    if (
        any(error not in get_args(ImportResolutionError) for error in errors)
        or type(item["runtime"]) is not bool
        or type(item["execution"]) is not bool
    ):
        raise ValueError("invalid intrinsic import plan")
    return StaticImportPlan(
        _source_cache_strings(item["modules"]),
        cast(tuple[ImportResolutionError, ...], errors),
        item["runtime"],
        item["execution"],
    )


def _source_cache_metadata(raw: Any) -> StaticMetadataValue | None:
    if raw is None:
        return None
    item = _source_cache_record(raw, {"kind", "value"})
    if item["kind"] not in get_args(StaticValueKind) or (
        type(item["value"]) is not str
        if item["kind"] == "known"
        else item["value"] is not None
    ):
        raise ValueError("invalid import metadata")
    return StaticMetadataValue(item["kind"], item["value"])


def _source_cache_import_state(raw: Any) -> ModuleImportState | None:
    if raw is None:
        return None
    item = _source_cache_record(raw, {"package", "spec_parent", "name", "has_path"})
    package, spec_parent, name = (
        _source_cache_metadata(item[key]) for key in ("package", "spec_parent", "name")
    )
    if (
        package is None
        or spec_parent is None
        or name is None
        or (item["has_path"] is not None and type(item["has_path"]) is not bool)
    ):
        raise ValueError("invalid import state")
    return ModuleImportState(package, spec_parent, name, item["has_path"])


def _decode_source_request(raw):
    request = None
    if raw is not None:
        req = _source_cache_record(
            raw,
            {
                "kind",
                "name",
                "level",
                "fromlist",
                "package_argument",
                "globals_state",
                "globals_were_supplied",
                "level_is_invalid",
            },
        )
        if (
            req["kind"] not in get_args(ImportOperationKind)
            or type(req["name"]) is not str
            or type(req["level"]) is not int
            or type(req["globals_were_supplied"]) is not bool
            or type(req["level_is_invalid"]) is not bool
            or req["kind"] == "statement"
            and req["level"] < 0
        ):
            raise ValueError("invalid intrinsic import request")
        request = StaticImportRequest(
            req["kind"],
            req["name"],
            req["level"],
            _source_cache_strings(req["fromlist"]),
            _source_cache_metadata(req["package_argument"]),
            _source_cache_import_state(req["globals_state"]),
            req["globals_were_supplied"],
            req["level_is_invalid"],
        )
    return request


def _encode_source_plan(plan):
    return {
        "modules": list(plan.modules),
        "errors": list(plan.errors),
        "runtime": plan.requires_runtime,
        "execution": plan.requires_runtime_execution,
    }


def _decode_optional_source_key(raw):
    return None if raw is None else decode_python_source_key(raw)


def _encode_source_site(
    site: SourceImportSite, locations: PythonSourceLocations = PythonSourceLocations()
) -> dict[str, object]:
    return {
        "source": locations.key(site.source),
        "request": asdict(site.request) if site.request is not None else None,
        "plan": _encode_source_plan(site.plan),
        "owner_plan": _encode_source_plan(site.owner_plan),
        "bindings": site.bindings,
    }


def _decode_source_site(raw):
    item = _source_cache_record(
        raw,
        {"source", "request", "plan", "owner_plan", "bindings"},
    )
    request = _decode_source_request(item["request"])
    plan, owner = (
        _source_cache_decode_plan(item[name]) for name in ("plan", "owner_plan")
    )
    if request is None and (
        plan != StaticImportPlan((), (), True, True) or owner != plan
    ):
        raise ValueError("opaque import lost runtime obligation")
    if request is not None and not request.fromlist and plan != owner:
        raise ValueError("ordinary import has inconsistent owner plan")
    source = decode_python_source_key(item["source"])
    if not isinstance(item["bindings"], list):
        raise ValueError("invalid source import bindings")
    bindings = tuple(_source_cache_pair(pair) for pair in item["bindings"])
    if bindings and source[-1] != "ImportFrom":
        raise ValueError("export bindings lack from-import source")
    return SourceImportSite(
        source,
        request,
        plan,
        owner,
        bindings,
    )


def _decode_source_all(raw):
    item = _source_cache_record(raw, {"status", "names", "reason"})
    names = _source_cache_strings(item["names"])
    return SourceAllExports(item["status"], names, item["reason"])


def _encode_namespace_summary(
    summary: PythonNamespaceSummary,
    locations: PythonSourceLocations = PythonSourceLocations(),
) -> dict[str, Any]:
    return {
        "schema": SUMMARY_SCHEMA,
        "own_names": None if summary.own_names is None else sorted(summary.own_names),
        "foreign_writes": [
            python_namespace_write_payload(write, locations)
            for write in summary.foreign_writes
        ],
        "own_reflection_line": locations.line(summary.own_reflection_line),
        "own_namespace_line": locations.line(summary.own_namespace_line),
    }


def _validate_import_scan_namespace_summary(
    summary: PythonNamespaceSummary | None, *, source_owner: PythonSourceKey | None
) -> None:
    if source_owner is None:
        if summary is None:
            raise ValueError(
                "persisted module import scan requires a namespace summary"
            )
    elif summary is not None and (
        summary.own_names != frozenset()
        or summary.own_namespace_line
        or any(
            row.source_owner != source_owner or row.needs_binding_refinement
            for row in summary.foreign_writes
        )
    ):
        raise ValueError("deferred namespace refinement belongs to one completed body")


def _decode_namespace_summary(raw: Any) -> PythonNamespaceSummary:
    item = _source_cache_record(
        raw,
        {
            "schema",
            "own_names",
            "foreign_writes",
            "own_reflection_line",
            "own_namespace_line",
        },
    )
    if type(item["schema"]) is not int or item["schema"] != SUMMARY_SCHEMA:
        raise ValueError("invalid namespace summary schema")
    own_names = item["own_names"]
    if own_names is not None:
        own_names = frozenset(_source_cache_sorted_strings(own_names))
    line = item["own_reflection_line"]
    if type(line) is not int or line < 0 or (own_names is None) != (line > 0):
        raise ValueError("invalid namespace reflection line")
    writes = [
        decode_python_namespace_write(row)
        for row in _source_cache_list(item["foreign_writes"])
    ]
    if len(set(writes)) != len(writes):
        raise ValueError("repeated foreign namespace write")
    namespace_line = item["own_namespace_line"]
    if (
        type(namespace_line) is not int
        or namespace_line < 0
        or (line > 0 and not 0 < namespace_line <= line)
    ):
        raise ValueError("invalid namespace reach line")
    return PythonNamespaceSummary(own_names, tuple(writes), line, namespace_line)


def _encode_intrinsic_source_facts(
    facts: _intrinsic_policy.StdlibModuleIntrinsicFacts,
) -> dict[str, Any]:
    evidence = facts.import_evidence
    use = facts.intrinsic_use

    return {
        "status": facts.status,
        "private_imports": [list(item) for item in sorted(evidence.private_imports)],
        "used": sorted(use.used),
        "unread": [
            {"name": binding.name, "intrinsic": binding.intrinsic, "line": binding.line}
            for binding in use.unread_bindings
        ],
        "discarded": [list(item) for item in use.discarded],
        "facade": (
            [
                {
                    "export": binding.export_name,
                    "owner": binding.owner_module,
                    "imported": binding.imported_name,
                    "line": binding.line,
                }
                for binding in evidence.facade.bindings
            ]
            if evidence.facade is not None
            else None
        ),
    }


def _decode_intrinsic_source_facts(
    payload: object,
    path: Path,
    source_scan: _ImportScanRequests,
    namespace_summary: PythonNamespaceSummary,
) -> _intrinsic_policy.StdlibModuleIntrinsicFacts:
    """Admit only source facts; graph-resolved facade children are never stored.

    The raw namespace summary is the Rust producer's record, never persisted
    here a second time."""

    value = _source_cache_record(
        payload,
        {
            "status",
            "private_imports",
            "used",
            "unread",
            "discarded",
            "facade",
        },
    )
    if value["status"] not in (
        _intrinsic_policy.STATUS_INTRINSIC,
        _intrinsic_policy.STATUS_POLICY_GATE,
        _intrinsic_policy.STATUS_PYTHON_COMPILED,
        _intrinsic_policy.STATUS_STUB,
    ):
        raise ValueError("invalid intrinsic source status")
    if not isinstance(value["private_imports"], list):
        raise ValueError("invalid intrinsic private imports")
    private_imports = frozenset(
        _source_cache_pair(item) for item in value["private_imports"]
    )
    if not isinstance(value["unread"], list) or not isinstance(
        value["discarded"], list
    ):
        raise ValueError("invalid intrinsic use record")
    unread = []
    for raw in value["unread"]:
        item = _source_cache_record(raw, {"name", "intrinsic", "line"})
        if type(item["name"]) is not str or type(item["intrinsic"]) is not str:
            raise ValueError("invalid intrinsic binding")
        unread.append(
            _intrinsic_policy.StdlibIntrinsicBinding(
                item["name"], item["intrinsic"], _source_cache_line(item["line"])
            )
        )
    discarded = []
    for raw in value["discarded"]:
        if not isinstance(raw, list) or len(raw) != 2 or type(raw[0]) is not str:
            raise ValueError("invalid discarded intrinsic requirement")
        discarded.append((raw[0], _source_cache_line(raw[1])))
    use = _intrinsic_policy.StdlibModuleIntrinsicUse(
        frozenset(_source_cache_strings(value["used"])), tuple(unread), tuple(discarded)
    )

    facade = None
    if value["facade"] is not None:
        if not isinstance(value["facade"], list) or not value["facade"]:
            raise ValueError("invalid intrinsic facade")
        bindings = []
        for raw in value["facade"]:
            item = _source_cache_record(raw, {"export", "owner", "imported", "line"})
            if (
                type(item["export"]) is not str
                or type(item["imported"]) is not str
                or item["owner"] is not None
                and type(item["owner"]) is not str
                or type(item["line"]) is not int
                or item["line"] < 1
            ):
                raise ValueError("invalid intrinsic facade binding")
            bindings.append(
                _intrinsic_policy.StdlibFacadeBinding(
                    item["export"], item["owner"], item["imported"], item["line"]
                )
            )
        facade = _intrinsic_policy.StdlibFacadeEvidence(tuple(bindings))
    return _intrinsic_policy.StdlibModuleIntrinsicFacts(
        value["status"],
        _intrinsic_policy.StdlibModuleImportEvidence(
            path, source_scan, facade, private_imports
        ),
        use,
        namespace_summary,
    )


def _namespace_premise_cache_identity(
    premise: PythonNamespacePremise | None,
) -> dict[str, object] | None:
    if premise is None:
        return None
    return {
        "foreign_writes": (
            None if premise.foreign_writes is None else list(premise.foreign_writes)
        ),
        "member_writes": premise.member_writes,
        "entry_member_writes": premise.entry_member_writes,
        "noncanonical_imports": list(premise.noncanonical_imports),
        "opaque_activation_sources": (
            None
            if premise.opaque_activation_sources is None
            else list(premise.opaque_activation_sources)
        ),
        "namespace_reflected": premise.namespace_reflected,
        "code_rebinding": premise.code_rebinding,
        "escape_writes": [list(row) for row in premise.escape_writes],
        "instance_class_writer": premise.instance_class_writer,
        "frame_locals_writer": premise.frame_locals_writer,
        "cell_writer": premise.cell_writer,
        "normal_none_intrinsics": premise.normal_none_intrinsics,
        "exact_receivers": [list(row) for row in premise.exact_receivers],
        "resolved_initializers": [
            [row.initializer, row.owner, list(row.sites)]
            for row in premise.resolved_initializers
        ],
        "initializer_refusals": [
            [owner, reason] for owner, reason in premise.initializer_refusals
        ],
        "foreign_universe": (
            None
            if premise.foreign_universe is None
            else sorted(premise.foreign_universe)
        ),
    }


def _decode_namespace_premise_cache_identity(
    raw: Any,
) -> PythonNamespacePremise | None:
    if raw is None:
        return None
    item = _source_cache_record(
        raw,
        {
            "foreign_writes",
            "member_writes",
            "entry_member_writes",
            "noncanonical_imports",
            "opaque_activation_sources",
            "namespace_reflected",
            "code_rebinding",
            "escape_writes",
            "instance_class_writer",
            "frame_locals_writer",
            "cell_writer",
            "normal_none_intrinsics",
            "exact_receivers",
            "resolved_initializers",
            "initializer_refusals",
            "foreign_universe",
        },
    )
    foreign = item["foreign_writes"]
    if foreign is not None:
        foreign = _source_cache_sorted_strings(foreign)
    raw_universe = item["foreign_universe"]
    universe = (
        None
        if raw_universe is None
        else frozenset(_source_cache_sorted_strings(raw_universe))
    )
    if universe is not None and (foreign is None or not universe.issuperset(foreign)):
        raise ValueError("invalid namespace premise name universe")
    normal_none = item["normal_none_intrinsics"]
    if (
        type(normal_none) is not int
        or normal_none < 0
        or normal_none & ~sum(INTRINSIC_NONE_WITHOUT_FEATURE)
    ):
        raise ValueError("invalid runtime normal result identity mask")
    members, entry_members = item["member_writes"], item["entry_member_writes"]
    for mask in (members, entry_members):
        if type(mask) is not int or mask < 0 or mask & ~ALL_INVALID_MEMBERS:
            raise ValueError("invalid namespace premise member mask")
    noncanonical = _source_cache_sorted_strings(item["noncanonical_imports"])
    raw_sources = item["opaque_activation_sources"]
    opaque = (
        None
        if raw_sources is None
        else tuple(
            decode_python_source_key(source)
            for source in _source_cache_list(raw_sources)
        )
    )
    if opaque is not None and tuple(sorted(set(opaque))) != opaque:
        raise ValueError("invalid namespace activation source keys")
    reflected = item["namespace_reflected"]
    if type(reflected) is not bool:
        raise ValueError("invalid namespace premise reflection")
    code_rebinding = item["code_rebinding"]
    if type(code_rebinding) is not bool:
        raise ValueError("invalid namespace premise code rebinding")
    escape_rows = []
    for row in _source_cache_list(item["escape_writes"]):
        if not (
            isinstance(row, list)
            and len(row) == 2
            and all(type(part) is str and part for part in row)
        ):
            raise ValueError("invalid namespace premise escape write")
        escape_rows.append((row[0], row[1]))
    escape_writes = tuple(escape_rows)
    if tuple(sorted(dict(escape_writes).items())) != escape_writes:
        raise ValueError("invalid namespace premise escape writes")
    class_writer = item["instance_class_writer"]
    if class_writer is not None and (type(class_writer) is not str or not class_writer):
        raise ValueError("invalid namespace premise instance class writer")
    frame_writer = item["frame_locals_writer"]
    if frame_writer is not None and (type(frame_writer) is not str or not frame_writer):
        raise ValueError("invalid namespace premise frame locals writer")
    cell_writer = item["cell_writer"]
    if cell_writer is not None and (type(cell_writer) is not str or not cell_writer):
        raise ValueError("invalid namespace premise cell writer")
    receiver_rows = []
    for row in _source_cache_list(item["exact_receivers"]):
        if not (isinstance(row, list) and len(row) == 2):
            raise ValueError("invalid namespace premise exact receiver")
        receiver_rows.append(
            (decode_python_source_key(row[0]), decode_python_source_key(row[1]))
        )
    exact_receivers = tuple(receiver_rows)
    if tuple(sorted(set(exact_receivers))) != exact_receivers:
        raise ValueError("invalid namespace premise exact receivers")
    initializer_rows = []
    for row in _source_cache_list(item["resolved_initializers"]):
        if not (isinstance(row, list) and len(row) == 3):
            raise ValueError("invalid namespace premise resolved initializer")
        sites = tuple(
            decode_python_source_key(site) for site in _source_cache_list(row[2])
        )
        if not sites or tuple(sorted(set(sites))) != sites:
            raise ValueError("invalid namespace premise construction sites")
        initializer_rows.append(
            ResolvedInitializer(
                decode_python_source_key(row[0]),
                decode_python_source_key(row[1]),
                sites,
            )
        )
    resolved_initializers = tuple(initializer_rows)
    if tuple(sorted(set(resolved_initializers))) != resolved_initializers:
        raise ValueError("invalid namespace premise resolved initializers")
    refusal_rows = []
    for row in _source_cache_list(item["initializer_refusals"]):
        if not (
            isinstance(row, list) and len(row) == 2 and type(row[1]) is str and row[1]
        ):
            raise ValueError("invalid namespace premise initializer refusal")
        refusal_rows.append((decode_python_source_key(row[0]), row[1]))
    initializer_refusals = tuple(refusal_rows)
    if tuple(sorted(dict(initializer_refusals).items())) != initializer_refusals:
        raise ValueError("invalid namespace premise initializer refusals")
    return PythonNamespacePremise(
        foreign,
        members,
        entry_members,
        noncanonical,
        opaque,
        reflected,
        code_rebinding,
        escape_writes,
        class_writer,
        frame_writer,
        exact_receivers,
        universe,
        cell_writer=cell_writer,
        normal_none_intrinsics=normal_none,
        resolved_initializers=resolved_initializers,
        initializer_refusals=initializer_refusals,
    )


class _IntrinsicSourceIdentity(TypedDict):
    schema: str
    source_sha256: str
    intrinsic_provider: bool
    producer: str | None
    compiler_fingerprint: str
    module_name: str
    is_package: bool
    target_python: str
    namespace_premise: dict[str, object] | None
    parser: list[str]


# A worker costs about 0.3 s to start and import the analysis; a module costs
# about 25 ms to analyze. At 32 modules a worker, start-up stays under a third.
_INTRINSIC_FACTS_MODULES_PER_WORKER = 32
# One worker holds one module analysis; a whole serial run peaks near 300 MB.
_INTRINSIC_FACTS_BYTES_PER_WORKER = 256 * 1024 * 1024
_INTRINSIC_FACTS_MEMORY_HEADROOM_BYTES = 1024 * 1024 * 1024


class _IntrinsicAnalysis(NamedTuple):
    name: str
    path: Path
    source: bytes
    target: TargetPythonVersion
    premise: PythonNamespacePremise | None
    summary: PythonNamespaceSummary

    def analyze(self) -> _intrinsic_policy.StdlibModuleIntrinsicFacts:
        return _intrinsic_policy.stdlib_module_intrinsic_facts(
            self.name,
            self.path,
            source=self.source,
            target_python=self.target,
            namespace_premise=self.premise,
            namespace_summary=self.summary,
        )


def _stdlib_intrinsic_source_facts(
    module_name: str,
    path: Path,
    namespace_premise: PythonNamespacePremise | None = None,
    *,
    target_python: TargetPythonVersion,
    operation_counts: MutableMapping[str, int] | None = None,
) -> _intrinsic_policy.StdlibModuleIntrinsicFacts:
    """Reuse a per-module source analysis, never a resolved graph or verdict."""

    inventory = _intrinsic_policy.stdlib_namespace_inventory(
        {module_name: path}, target_python=target_python
    )
    return stdlib_intrinsic_source_facts_inventory(
        inventory, {module_name: namespace_premise}, operation_counts=operation_counts
    )[module_name]


@_source_tree_fingerprint_transaction()
def stdlib_intrinsic_source_facts_inventory(
    inventory: _intrinsic_policy.StdlibNamespaceInventory,
    namespace_premises: Mapping[str, PythonNamespacePremise | None],
    *,
    operation_counts: MutableMapping[str, int] | None = None,
) -> dict[str, _intrinsic_policy.StdlibModuleIntrinsicFacts]:
    """The parent owns Rust facts, cache admission and publication. Workers
    analyze only misses, from the same bytes that established the namespace."""
    from molt import host_capacity
    from molt.cli.syntax_facts import default_syntax_facts_table

    if (
        inventory.snapshots
        and inventory.producer != default_syntax_facts_table().producer_fingerprint()
    ):
        raise ValueError("stdlib namespace inventory belongs to a different compiler")

    def count(event: str) -> None:
        if operation_counts is not None:
            key = f"intrinsic_source_{event}"
            operation_counts[key] = operation_counts.get(key, 0) + 1

    target_python = inventory.target_python
    results: dict[str, _intrinsic_policy.StdlibModuleIntrinsicFacts] = {}
    misses: list[_IntrinsicAnalysis] = []
    publication: dict[str, tuple[str, _IntrinsicSourceIdentity]] = {}
    for module_name, snapshot in inventory.snapshots.items():
        path = snapshot.path
        namespace_premise = namespace_premises[module_name]
        summary = inventory.summaries[module_name]
        count("requests")
        identity: _IntrinsicSourceIdentity = {
            "schema": "molt.stdlib-intrinsic-source.v12",
            "source_sha256": snapshot.sha256,
            "intrinsic_provider": path.name == "_intrinsics.py",
            "producer": inventory.producer,
            "compiler_fingerprint": _frontend_semantic_tooling_fingerprint(),
            "module_name": module_name,
            "is_package": path.name == "__init__.py",
            "target_python": target_python.tag,
            "namespace_premise": _namespace_premise_cache_identity(namespace_premise),
            "parser": [sys.implementation.name, sys.version],
        }
        # Keep one current premise per source. The read checks its full identity.
        inputs = {k: v for k, v in identity.items() if k != "namespace_premise"}
        record_key = hashlib.sha256(
            encode_frontend_payload(inputs, sort_keys=True)
        ).hexdigest()[:24]
        record = _read_intrinsic_facts_record(record_key)
        payload = _decode_source_record_json(None if record is None else record.payload)
        if payload is not None and payload.get("identity") == identity:
            try:
                if (
                    _decode_namespace_premise_cache_identity(
                        payload["identity"]["namespace_premise"]
                    )
                    != namespace_premise
                ):
                    raise ValueError("intrinsic metadata namespace premise mismatch")
                scan = _read_persisted_import_scan_record(
                    path,
                    module_name=module_name,
                    is_package=path.name == "__init__.py",
                    import_scan_mode="full",
                    namespace_premise=namespace_premise,
                    snapshot=snapshot,
                    target_python=target_python,
                    purpose=SourceImportPurpose.INVENTORY,
                )
                if scan is None:
                    raise ValueError("intrinsic metadata lacks current source requests")
                facts = _decode_intrinsic_source_facts(
                    payload.get("facts"), path, scan, summary
                )
            except ValueError:
                # A malformed cache is a miss. Source analysis errors still escape.
                count("rejected")
            else:
                count("hits")
                assert record is not None
                record.refresh()
                results[module_name] = facts
                continue
        count("misses")
        misses.append(
            _IntrinsicAnalysis(
                module_name,
                path,
                snapshot.content,
                target_python,
                namespace_premise,
                summary,
            )
        )
        publication[module_name] = record_key, identity
    if not misses:
        return results

    workers = len(misses) // _INTRINSIC_FACTS_MODULES_PER_WORKER
    if workers > 1:
        workers = min(
            workers,
            host_capacity.worker_count(
                bytes_per_worker=_INTRINSIC_FACTS_BYTES_PER_WORKER,
                headroom_bytes=_INTRINSIC_FACTS_MEMORY_HEADROOM_BYTES,
            ),
        )
    with ExitStack() as stack:
        if workers > 1:
            pool = stack.enter_context(
                ProcessPoolExecutor(
                    max_workers=workers,
                    mp_context=compiler_process.worker_context(),
                    initializer=compiler_process.worker_initializer,
                    initargs=(_input_report.worker_log_dir(),),
                )
            )
            analyzed = pool.map(_IntrinsicAnalysis.analyze, misses)
        else:
            analyzed = map(_IntrinsicAnalysis.analyze, misses)
        store = shared_source_records()
        for job, facts in zip(misses, analyzed, strict=True):
            module_name, path, namespace_premise = job.name, job.path, job.premise
            snapshot = inventory.snapshots[module_name]
            record_key, identity = publication[module_name]
            results[module_name] = facts
            # The key and result describe the same captured bytes even if the pathname
            # changes during analysis. A subsequent read admits only its fresh digest.
            try:
                _write_persisted_import_scan(
                    path,
                    module_name=module_name,
                    is_package=path.name == "__init__.py",
                    import_scan_mode="full",
                    namespace_premise=namespace_premise,
                    scan=facts.import_evidence.source_scan,
                    snapshot=snapshot,
                    target_python=target_python,
                    purpose=SourceImportPurpose.INVENTORY,
                )
            except OSError as exc:
                failure: str | None = str(exc)
            else:
                stored = store.put(
                    "intrinsic-facts",
                    record_key,
                    encode_frontend_payload(
                        {
                            "identity": identity,
                            "facts": _encode_intrinsic_source_facts(facts),
                        }
                    ),
                    generation=_frontend_semantic_tooling_fingerprint(),
                )
                failure = None if stored else f"{store.path} is unavailable"
            if failure is not None:
                count("publication_failures")
                print(
                    f"molt: warning: cannot cache intrinsic source facts for {path}: {failure}",
                    file=sys.stderr,
                )
    return {name: results[name] for name in inventory.snapshots}


def _resolved_module_cache_key(path_str: str, *parts: str) -> str:
    return hashlib.sha256(
        "|".join((os.fspath(_operation_resolved(path_str)), *parts)).encode("utf-8")
    ).hexdigest()[:24]


# Completed projections from older schemas are never admitted as source requests.
# 54: keys and source requests preserve every Python string code point.
# 55: bounded string spellings inform import and namespace invalidation.
# 56: generic positional argument exposure retains its qualified call site.
# 70: import-cache subscriptions publish the selected value's source origin.
# 74: namespace premises carry resolved initializers and their refusals.
_IMPORT_SCAN_CACHE_SCHEMA_VERSION = 74


def _import_scan_cache_key(
    path: Path,
    *,
    module_name: str,
    is_package: bool,
    import_scan_mode: ImportScanMode,
    source_owner: PythonSourceKey | None = None,
    source_arguments: SourceStringArguments = (),
    namespace_premise: PythonNamespacePremise | None = None,
    native_support_function_roots: tuple[str, ...] = (),
    snapshot: _module_source.PythonSourceSnapshot | None = None,
    target_sys_platform: str | None = None,
    target_python: TargetPythonVersion = _DEFAULT_TARGET_PYTHON_VERSION,
    runtime_catalog_owner: bool = False,
    purpose: SourceImportPurpose = SourceImportPurpose.EXECUTION,
) -> str:
    if type(purpose) is not SourceImportPurpose:
        raise TypeError("source import scan cache requires a typed purpose")
    captured = snapshot or _module_source.PythonSourceSnapshot.capture(path)
    if captured.path != path:
        raise ValueError("source scan snapshot path mismatch")
    identity = (
        _IMPORT_SCAN_CACHE_SCHEMA_VERSION,
        (sys.implementation.name, sys.version),
        captured.sha256,
        module_name,
        is_package,
        # Execution requests still use the lexical initializer role. It can
        # differ from the graph's package role for an explicitly supplied AST.
        path.name == "__init__.py",
        import_scan_mode,
        purpose.value,
        runtime_catalog_owner,
        source_owner,
        source_arguments,
        ModuleBodySelection.from_requested_roots(
            native_support_function_roots
        ).payload(),
        _namespace_premise_cache_identity(namespace_premise),
        target_python.tag,
        target_sys_platform,
        _import_scan_tooling_fingerprint(),
    )
    encoded = encode_frontend_payload(identity)
    return hashlib.sha256(encoded).hexdigest()[:24]


def _cached_source_argument_classes(
    snapshot: _module_source.PythonSourceSnapshot,
    owner: PythonSourceKey,
    *,
    module_name: str,
    is_package: bool,
    namespace_premise: PythonNamespacePremise | None,
    target_sys_platform: str | None,
    target_python: TargetPythonVersion,
    compute: Callable[[], tuple[ParameterLiteralClass, ...] | None],
) -> tuple[ParameterLiteralClass, ...] | None:
    # This is a pure fact projection, keyed by the same source, activation,
    # target, premise and tooling admission as a generic body import scan.
    key = _import_scan_cache_key(
        snapshot.path,
        module_name=module_name,
        is_package=is_package,
        import_scan_mode="module_init",
        source_owner=owner,
        snapshot=snapshot,
        target_sys_platform=target_sys_platform,
        target_python=target_python,
        namespace_premise=namespace_premise,
    )
    records = frontend_record_files()
    record = records.get(
        "activation-classes", key, max_bytes=SOURCE_ANALYSIS_CACHE_MAX_BYTES
    )
    if record is not None:
        try:
            raw = decode_frontend_payload(record.payload)
            classes = (
                None
                if raw is None
                else tuple(
                    None
                    if item is None
                    else frozenset(_source_cache_sorted_strings(item))
                    for item in _source_cache_list(raw)
                )
            )
            if classes is not None and any(
                item is not None and UNMATCHED_ARGUMENT in item for item in classes
            ):
                raise ValueError("reserved argument-class representative")
        except (ValueError, RecursionError):
            pass
        else:
            record.refresh()
            return classes
    classes = compute()
    payload = (
        None
        if classes is None
        else [None if item is None else sorted(item) for item in classes]
    )
    records.put("activation-classes", key, encode_frontend_payload(payload))
    return classes


def _decode_source_record_json(payload: bytes | None) -> Mapping[str, Any] | None:
    """Admit only JSON objects at the import/facts cache boundary."""
    if payload is None:
        return None
    try:
        decoded = decode_frontend_payload(payload)
    except (ValueError, RecursionError):
        return None
    return decoded if isinstance(decoded, Mapping) else None


def _read_intrinsic_facts_record(record_key: str) -> SourceRecord | None:
    """Read a candidate; only its admitted consumer may refresh recency."""
    return shared_source_records().get(
        "intrinsic-facts",
        record_key,
        generation=_frontend_semantic_tooling_fingerprint(),
        max_bytes=SOURCE_ANALYSIS_CACHE_MAX_BYTES,
    )


def _read_import_scan_record(record_key: str) -> FrontendRecord | None:
    """Read a candidate; only its admitted consumer may refresh recency."""
    return frontend_record_files().get(
        "import-scan", record_key, max_bytes=SOURCE_ANALYSIS_CACHE_MAX_BYTES
    )


def _encode_source_path(path: str | _StaticSourcePath) -> Any:
    if isinstance(path, str):
        return path
    return {
        "operation": path.operation,
        "parts": [_encode_source_path(part) for part in path.parts],
    }


def _decode_source_path(payload: Any) -> str | _StaticSourcePath:
    if isinstance(payload, str):
        return payload
    if not isinstance(payload, dict):
        raise ValueError("invalid source path request")
    operation = payload.get("operation")
    parts = payload.get("parts")
    if (
        not isinstance(operation, str)
        or operation
        not in {
            "path",
            "join",
            "resolve",
            "absolute",
            "os_join",
            "posix_join",
            "nt_join",
        }
        or not isinstance(parts, list)
        or not parts
        or operation not in {"join", "os_join", "posix_join", "nt_join"}
        and len(parts) != 1
    ):
        raise ValueError("invalid source path operation")
    return _StaticSourcePath(
        operation, tuple(_decode_source_path(part) for part in parts)
    )


@_source_tree_fingerprint_transaction()
def _write_persisted_import_scan_alias(
    path: Path,
    *,
    module_name: str,
    is_package: bool,
    import_scan_mode: ImportScanMode,
    source_owner: PythonSourceKey | None,
    source_arguments: SourceStringArguments,
    namespace_premise: PythonNamespacePremise | None,
    same_as_premise: PythonNamespacePremise | None,
    native_support_function_roots: tuple[str, ...],
    snapshot: _module_source.PythonSourceSnapshot,
    target_sys_platform: str | None,
    target_python: TargetPythonVersion,
    runtime_catalog_owner: bool,
    purpose: SourceImportPurpose,
) -> None:
    """Publish that a scan under ``namespace_premise`` equals its scan under
    ``same_as_premise``: an index entry naming the same immutable record.

    The record still carries the source generation it was scanned from, so a
    reader of a changed source misses (HF-926 early cutoff)."""
    if snapshot.path != path or namespace_premise == same_as_premise:
        raise ValueError("an import-scan alias needs its own source and a new view")

    def key(premise: PythonNamespacePremise | None) -> str:
        return _import_scan_cache_key(
            path,
            module_name=module_name,
            is_package=is_package,
            import_scan_mode=import_scan_mode,
            source_owner=source_owner,
            source_arguments=source_arguments,
            namespace_premise=premise,
            native_support_function_roots=native_support_function_roots,
            snapshot=snapshot,
            target_python=target_python,
            target_sys_platform=target_sys_platform,
            runtime_catalog_owner=runtime_catalog_owner,
            purpose=purpose,
        )

    record_key = key(namespace_premise)
    files = frontend_record_files()
    if files.digest("import-scan", record_key) is None:
        files.link("import-scan", record_key, key(same_as_premise))


class _ImportScanAdmission(NamedTuple):
    source_sha256: str
    source_size: int
    compiler_fingerprint: str
    module_name: str
    is_package: bool
    import_scan_mode: ImportScanMode
    source_owner: PythonSourceKey | None
    source_arguments: SourceStringArguments
    body_selection: ModuleBodySelection
    target_sys_platform: str | None
    target_python: TargetPythonVersion
    runtime_catalog_owner: bool
    purpose: SourceImportPurpose


def _owner_record_identity(admission: _ImportScanAdmission) -> bytes:
    """Bind compact owner data to every input the full record validates."""
    return hashlib.sha256(
        encode_frontend_payload(
            (
                _IMPORT_SCAN_CACHE_SCHEMA_VERSION,
                sys.implementation.name,
                sys.version,
                admission.source_sha256,
                admission.source_size,
                admission.compiler_fingerprint,
                admission.module_name,
                admission.is_package,
                admission.import_scan_mode,
                admission.source_owner,
                admission.source_arguments,
                admission.body_selection.payload(),
                admission.target_sys_platform,
                admission.target_python.tag,
                admission.runtime_catalog_owner,
                admission.purpose.value,
            )
        )
    ).digest()


_ImportScanDecoder = Callable[[bytes, _ImportScanAdmission], _ImportScanRequests | None]


_IMPORT_SCAN_DECODE_BYTES = 16 * 1024 * 1024
_IMPORT_SCAN_DECODE_ENTRY_BYTES = 256


class _ImportScanDecodeMemo:
    """Reuse exact admitted records while charging retained bytes by size."""

    def __init__(self) -> None:
        self._lock = Lock()
        self._ready: OrderedDict[
            tuple[bytes, _ImportScanAdmission], _ImportScanRequests | None
        ] = OrderedDict()
        self._bytes = 0

    def __call__(
        self, raw: bytes, admission: _ImportScanAdmission
    ) -> _ImportScanRequests | None:
        weight = len(raw) + _IMPORT_SCAN_DECODE_ENTRY_BYTES
        if weight > _IMPORT_SCAN_DECODE_BYTES:
            return _decode_import_scan_payload(raw, admission)
        key = (raw, admission)
        with self._lock:
            if key in self._ready:
                self._ready.move_to_end(key)
                return self._ready[key]
            result = _decode_import_scan_payload(raw, admission)
            while self._bytes + weight > _IMPORT_SCAN_DECODE_BYTES:
                (retired, _), _ = self._ready.popitem(last=False)
                self._bytes -= len(retired) + _IMPORT_SCAN_DECODE_ENTRY_BYTES
            self._ready[key] = result
            self._bytes += weight
            return result


def _operation_import_scan_decoder() -> _ImportScanDecoder:
    transaction = _SOURCE_TREE_FINGERPRINT_TRANSACTION.get()
    if transaction is None:
        return _decode_import_scan_payload
    if transaction.import_scan_decoder is None:
        transaction.import_scan_decoder = _ImportScanDecodeMemo()
    return transaction.import_scan_decoder


@_source_tree_fingerprint_transaction()
def _read_persisted_import_scan_record(
    path: Path,
    *,
    module_name: str,
    is_package: bool,
    import_scan_mode: ImportScanMode,
    source_owner: PythonSourceKey | None = None,
    source_arguments: SourceStringArguments = (),
    namespace_premise: PythonNamespacePremise | None = None,
    native_support_function_roots: tuple[str, ...] = (),
    snapshot: _module_source.PythonSourceSnapshot | None = None,
    target_sys_platform: str | None = None,
    target_python: TargetPythonVersion = _DEFAULT_TARGET_PYTHON_VERSION,
    runtime_catalog_owner: bool = False,
    purpose: SourceImportPurpose = SourceImportPurpose.EXECUTION,
    installed_initializer: Callable[[str], bytes | None] | None = None,
    admitted_record: Callable[[str], None] | None = None,
) -> _ImportScanRequests | None:
    if snapshot is None:
        try:
            snapshot = _module_source.PythonSourceSnapshot.capture(path)
        except OSError:
            return None
    if snapshot.path != path:
        return None
    record_key = _import_scan_cache_key(
        path,
        module_name=module_name,
        is_package=is_package,
        import_scan_mode=import_scan_mode,
        source_owner=source_owner,
        source_arguments=source_arguments,
        namespace_premise=namespace_premise,
        native_support_function_roots=native_support_function_roots,
        snapshot=snapshot,
        target_python=target_python,
        target_sys_platform=target_sys_platform,
        runtime_catalog_owner=runtime_catalog_owner,
        purpose=purpose,
    )
    record = _read_import_scan_record(record_key)
    raw = record.payload if record is not None else None
    if raw is None and installed_initializer is not None:
        raw = installed_initializer(record_key)
    if raw is None:
        return None
    admission = _ImportScanAdmission(
        snapshot.sha256,
        len(snapshot.content),
        _import_scan_tooling_fingerprint(),
        module_name,
        is_package,
        import_scan_mode,
        source_owner,
        source_arguments,
        ModuleBodySelection.from_requested_roots(native_support_function_roots),
        target_sys_platform,
        target_python,
        runtime_catalog_owner,
        purpose,
    )
    scan = _operation_import_scan_decoder()(raw, admission)
    if scan is not None:
        if record is not None:
            record.refresh()
        if admitted_record is not None:
            admitted_record(record.digest if record is not None else record_digest(raw))
    return scan


def _valid_source_demands(demands: tuple[_SourceValueDemand, ...]) -> bool:
    return not any(
        item.phase not in get_args(SourceDemandPhase)
        or item.argument_call is not None
        and (item.phase != "opaque_argument" or item.argument_call[-1] != "Call")
        or item.argument_count is not None
        and (
            type(item.argument_count) is not int
            or item.argument_count < 0
            or item.phase != "call"
        )
        for item in demands
    )


def _valid_source_values(
    values: _SourceValueSummary,
    source_owner: PythonSourceKey | None,
    source_arguments: SourceStringArguments,
) -> bool:
    if any(
        item.site[-1] not in {"Call", "Attribute"}
        or not item.receivers
        or item.names == ()
        or source_owner is not None
        and item.owner != source_owner
        for item in values.attribute_writes
    ) or len(set(values.attribute_writes)) != len(values.attribute_writes):
        return False
    if any(
        not origins
        for owner, names, _ in values.namespaces
        if owner[-1] == "Module"
        for _, origins in names
    ):
        return False
    if any(
        len(call.argument_strings) not in {0, len(call.arguments)}
        or any(
            name is not None and not isinstance(name, str)
            for name in call.argument_strings
        )
        for call in values.calls
    ):
        return False
    if any(
        item.owner[-1] != PythonSourceProjection.CALL_NATIVE_INITIALIZER.value
        or any(not isinstance(name, str) for name, _ in item.attributes)
        for item in values.native_initializers
    ) or len({item.owner for item in values.native_initializers}) != len(
        values.native_initializers
    ):
        return False
    if any(owner[-1] != "ClassDef" for owner, _ in values.bases) or len(
        {owner for owner, _ in values.bases}
    ) != len(values.bases):
        return False
    if len({item.owner for item in values.elements}) != len(values.elements):
        return False
    declarations = {item.owner: item for item in values.declarations}
    if len(declarations) != len(values.declarations) or any(
        owner[-1] not in {"FunctionDef", "AsyncFunctionDef", "Lambda", "GeneratorExp"}
        or owner[-1] == "GeneratorExp"
        and (positional or vararg is not None or keywords or kwarg is not None)
        or any(arg[-1] != "arg" for arg in positional)
        or vararg is not None
        and vararg[-1] != "arg"
        or len(set((*positional, *((vararg,) if vararg is not None else ()))))
        != len(positional) + (vararg is not None)
        or any(arg[-1] != "arg" for _, arg in keywords)
        or kwarg is not None
        and kwarg[-1] != "arg"
        or len({name for name, _ in keywords}) != len(keywords)
        or not required <= set(positional) | {arg for _, arg in keywords}
        for owner, _, positional, vararg, keywords, kwarg, required in values.declarations
    ):
        return False
    if len({item.owner for item in values.functions}) != len(values.functions) or any(
        item.owner not in declarations
        or item.returns_calls_only
        and (not item.returned or any(key[-1] != "Call" for key in item.returned))
        for item in values.functions
    ):
        return False
    if source_owner is not None and (
        any(
            item.owner != source_owner or source_arguments
            for item in values.activation_partitions
        )
        or any(item.owner != source_owner for item in values.functions)
        or any(
            not python_source_contains(source_owner, item.owner)
            for item in values.declarations
        )
    ):
        return False
    if len({item.owner for item in values.activation_partitions}) != len(
        values.activation_partitions
    ) or any(
        item.owner not in declarations
        or len(item.classes) != len(declarations[item.owner].positional)
        for item in values.activation_partitions
    ):
        return False
    if (
        any(not item.has_valid_source_form() for item in values.calls)
        or len({item.owner for item in values.calls}) != len(values.calls)
        or len({owner for owner, _ in values.callables}) != len(values.callables)
        or any(not identities for _, identities in values.callables)
        or any(
            transfer.site.source[-1] != "Call"
            or not transfer.identities
            or possible_runtime_import_call_identities(transfer.identities, None)
            != transfer.identities
            or not transfer.returned_sources <= transfer.returned_exposed
            or any(
                (
                    callable.behavior is PythonImportBehavior.FINDER
                    and transfer.returned_modules
                )
                or (
                    callable.behavior is not PythonImportBehavior.FALLBACK
                    and transfer.returned_exposed
                )
                for identity, callable in IMPORT_CALLABLES.items()
                if identity & transfer.identities
            )
            for transfer in values.call_imports
        )
        or any(
            source[-1] not in {"Await", "YieldFrom"} for source, _ in values.completions
        )
        or any(
            item.owner[-1]
            not in {"FunctionDef", "AsyncFunctionDef", "Lambda", "GeneratorExp"}
            for item in values.functions
        )
        or len({item.owner for item in values.functions}) != len(values.functions)
        or len({owner for owner, _ in values.completions}) != len(values.completions)
    ):
        return False
    if any(
        not isinstance(name, str)
        for _, names, _ in values.namespaces
        for name, _ in names
    ) or any(not isinstance(name, str) for _, name, _ in values.attributes):
        return False
    if len({(site, name) for site, name, _ in values.attributes}) != len(
        values.attributes
    ):
        return False
    return True


def _decode_import_scan_payload(
    raw: bytes, admission: _ImportScanAdmission
) -> _ImportScanRequests | None:
    if is_owner_record(raw):
        if (
            admission.source_owner is None
            or admission.runtime_catalog_owner
            or admission.import_scan_mode != "module_init"
            or admission.body_selection.roots
            or admission.purpose is not SourceImportPurpose.EXECUTION
        ):
            return None
        result = read_owner_record(raw, _owner_record_identity(admission))
        if (
            result is None
            or not _valid_source_demands(result.source_demands)
            or not _valid_source_values(
                result.source_values, admission.source_owner, admission.source_arguments
            )
        ):
            return None
        return result
    payload = _decode_source_record_json(raw)
    if payload is None:
        return None
    # Source records are a closed versioned protocol. Retired projections and
    # partial migrations cannot be admitted under a current schema marker.
    if set(payload) != {
        "version",
        "parser",
        "compiler_fingerprint",
        "module_name",
        "is_package",
        "import_scan_mode",
        "purpose",
        "source_owner",
        "source_arguments",
        "body_selection",
        "source_demands",
        "source_sites",
        "all_exports",
        "source_bindings",
        "source_values",
        "target_python",
        "target_sys_platform",
        "size",
        "source_sha256",
        "imports",
        "star_modules",
        "dynamic_star_modules",
        "source_executions",
        "dynamic_relative_import_candidates",
        "requires_runtime_package_anchor",
        "uses_runtime_import_protocol",
        "namespace_summary",
        "runtime_catalog",
    }:
        return None
    try:
        runtime_catalog = _decode_runtime_catalog_deferral(payload["runtime_catalog"])
    except ValueError:
        return None
    if (runtime_catalog is not None) != admission.runtime_catalog_owner:
        return None
    try:
        namespace_summary = (
            None
            if payload["namespace_summary"] is None
            else _decode_namespace_summary(payload["namespace_summary"])
        )
        _validate_import_scan_namespace_summary(
            namespace_summary, source_owner=admission.source_owner
        )
    except (KeyError, ValueError):
        return None
    if (
        payload.get("version") != _IMPORT_SCAN_CACHE_SCHEMA_VERSION
        or payload.get("compiler_fingerprint") != admission.compiler_fingerprint
        or payload.get("module_name") != admission.module_name
        or payload.get("is_package") != admission.is_package
        or payload.get("body_selection") != admission.body_selection.payload()
        or payload.get("target_python") != admission.target_python.tag
        or payload.get("target_sys_platform") != admission.target_sys_platform
        or payload.get("parser") != [sys.implementation.name, sys.version]
        or payload.get("import_scan_mode") != admission.import_scan_mode
        or payload.get("purpose") != admission.purpose.value
        or payload.get("source_owner")
        != (
            list(admission.source_owner) if admission.source_owner is not None else None
        )
        or payload.get("source_arguments")
        != encode_source_string_arguments(admission.source_arguments)
    ):
        return None
    if (
        payload.get("size") != admission.source_size
        or payload.get("source_sha256") != admission.source_sha256
    ):
        return None
    fields = (
        "imports",
        "star_modules",
        "dynamic_relative_import_candidates",
        "dynamic_star_modules",
    )
    for key in fields:
        values = payload.get(key)
        if not isinstance(values, list) or not all(
            isinstance(item, str) for item in values
        ):
            return None
    requires_anchor = payload.get("requires_runtime_package_anchor")
    uses_protocol = payload.get("uses_runtime_import_protocol")
    raw_executions = payload.get("source_executions")
    if (
        not isinstance(requires_anchor, bool)
        or not isinstance(uses_protocol, bool)
        or not isinstance(raw_executions, list)
    ):
        return None
    executions: list[_StaticSourceExecutionRequest] = []
    for item in raw_executions:
        if not isinstance(item, dict):
            return None
        name = item.get("module")
        if name is not None and not isinstance(name, str):
            return None
        try:
            request_path = _decode_source_path(item.get("path"))
        except (ValueError, RecursionError):
            return None
        executions.append(_StaticSourceExecutionRequest(name, request_path))
    try:

        def rows(field: str, width: int) -> list[list[Any]]:
            return _source_cache_rows(payload[field], width)

        demands = tuple(
            _SourceValueDemand(
                decode_python_source_key(source),
                phase,
                argument_count,
                _decode_optional_source_key(owner),
                _decode_optional_source_key(argument_call),
            )
            for source, phase, argument_count, owner, argument_call in rows(
                "source_demands", 5
            )
        )
        if not _valid_source_demands(demands):
            return None
        sites = tuple(
            _decode_source_site(item)
            for item in _source_cache_list(payload["source_sites"])
        )
        exports = _decode_source_all(payload["all_exports"])
        bindings = tuple(
            _SourceImportBinding(
                decode_python_source_key(source),
                _source_cache_strings(modules),
                attribute,
                deferred,
            )
            for source, modules, attribute, deferred in rows("source_bindings", 4)
        )
        if any(
            not all(isinstance(name, str) for name in item.modules)
            or item.attribute is not None
            and not isinstance(item.attribute, str)
            or type(item.runtime_catalog) is not bool
            or item.runtime_catalog
            and runtime_catalog is None
            for item in bindings
        ):
            return None
        raw_values = _source_cache_record(
            payload["source_values"],
            {
                "namespaces",
                "attributes",
                "elements",
                "calls",
                "declarations",
                "functions",
                "activation_partitions",
                "bases",
                "completions",
                "callables",
                "call_imports",
                "cache_writes",
                "cache_reads",
                "attribute_writes",
                "native_initializers",
                "classes",
            },
        )
        values = _SourceValueSummary(
            tuple(
                (
                    decode_python_source_key(owner),
                    tuple(
                        (name, _source_cache_origins(origins))
                        for name, origins in _source_cache_rows(names, 2)
                    ),
                    _source_cache_origins(exposed),
                )
                for owner, names, exposed in _source_cache_rows(
                    raw_values["namespaces"], 3
                )
            ),
            tuple(
                (
                    decode_python_source_key(owner),
                    name,
                    _source_cache_origins(origins),
                )
                for owner, name, origins in _source_cache_rows(
                    raw_values["attributes"], 3
                )
            ),
            tuple(
                PythonSourceElement(
                    decode_python_source_key(source),
                    PythonElementProtocol(protocol),
                    _source_cache_origins(origins),
                    _source_cache_optional_string(key),
                )
                for source, protocol, origins, key in _source_cache_rows(
                    raw_values["elements"], 4
                )
            ),
            tuple(
                PythonSourceCall(
                    decode_python_source_key(source),
                    _source_cache_origins(origins),
                    source_callable_mask(intrinsic_result, allow_other=True),
                    tuple(
                        (
                            _source_argument_name(name),
                            _source_cache_origins(direct),
                            _source_cache_origins(exposed),
                        )
                        for name, direct, exposed in _source_cache_rows(arguments, 3)
                    ),
                    _source_cache_optional_strings(strings),
                    None
                    if bound_keys is None
                    else _source_cache_sorted_strings(bound_keys),
                    None
                    if unbound_keys is None
                    else _source_cache_sorted_strings(unbound_keys),
                    PythonSourceCallDispatch(dispatch),
                    _decode_optional_source_key(frame),
                )
                for (
                    source,
                    origins,
                    intrinsic_result,
                    arguments,
                    strings,
                    bound_keys,
                    unbound_keys,
                    dispatch,
                    frame,
                ) in _source_cache_rows(raw_values["calls"], 9)
            ),
            tuple(
                PythonSourceCallableDeclaration(
                    decode_python_source_key(owner),
                    FunctionKind(kind),
                    tuple(
                        decode_python_source_key(arg)
                        for arg in _source_cache_list(positional)
                    ),
                    _decode_optional_source_key(vararg),
                    tuple(
                        (_source_parameter_name(name), decode_python_source_key(arg))
                        for name, arg in _source_cache_rows(keywords, 2)
                    ),
                    _decode_optional_source_key(kwarg),
                    _source_cache_origins(required),
                )
                for owner, kind, positional, vararg, keywords, kwarg, required in _source_cache_rows(
                    raw_values["declarations"], 7
                )
            ),
            tuple(
                PythonFunctionResult(
                    decode_python_source_key(owner),
                    _source_cache_origins(origins),
                    _source_cache_origins(exposed),
                    _source_cache_origins(yielded),
                    _source_cache_origins(yielded_exposed),
                    _source_cache_bool(returns_calls_only),
                )
                for (
                    owner,
                    origins,
                    exposed,
                    yielded,
                    yielded_exposed,
                    returns_calls_only,
                ) in _source_cache_rows(raw_values["functions"], 6)
            ),
            tuple(
                (decode_python_source_key(owner), _source_cache_origins(origins))
                for owner, origins in _source_cache_rows(raw_values["bases"], 2)
            ),
            tuple(
                (decode_python_source_key(owner), _source_cache_origins(origins))
                for owner, origins in _source_cache_rows(raw_values["completions"], 2)
            ),
            tuple(
                (decode_python_source_key(owner), source_callable_mask(identities))
                for owner, identities in _source_cache_rows(raw_values["callables"], 2)
            ),
            tuple(
                SourceImportCall(
                    source_callable_mask(identities),
                    _decode_source_site(site),
                    _source_cache_strings(modules),
                    _source_cache_origins(origins),
                    _source_cache_origins(exposed),
                )
                for identities, site, modules, origins, exposed in _source_cache_rows(
                    raw_values["call_imports"], 5
                )
            ),
            tuple(
                (
                    decode_python_source_key(source),
                    _source_cache_module_keys(keys),
                    _source_cache_origins(origins),
                    _source_cache_origins(contents),
                )
                for source, keys, origins, contents in _source_cache_rows(
                    raw_values["cache_writes"], 4
                )
            ),
            tuple(
                (
                    decode_python_source_key(source),
                    _source_cache_module_keys(keys),
                    _source_cache_origins(default_origins),
                    _source_cache_origins(default_contents),
                    _source_cache_bool(contained),
                )
                for source, keys, default_origins, default_contents, contained in _source_cache_rows(
                    raw_values["cache_reads"], 5
                )
            ),
            tuple(
                PythonNativeInitializerSource(
                    decode_python_source_key(owner),
                    _source_cache_origins(receiver),
                    _source_cache_origins(captures),
                    tuple(
                        (name, _source_cache_origins(origins))
                        for name, origins in _source_cache_rows(attributes, 2)
                    ),
                    None if parameters is None else _source_cache_strings(parameters),
                    None
                    if capture_values is None
                    else tuple(
                        (_source_cache_origins(direct), _source_cache_origins(exposed))
                        for direct, exposed in _source_cache_rows(capture_values, 2)
                    ),
                    None
                    if stores is None
                    else tuple(
                        (
                            _source_cache_optional_string(name),
                            _source_native_slot(supplied),
                            _source_native_slot(argument),
                            _source_native_slot(capture),
                            None if factory is None else _source_cache_bool(factory),
                        )
                        for name, supplied, argument, capture, factory in _source_cache_rows(
                            stores, 5
                        )
                    ),
                    None
                    if post is None
                    else tuple(
                        (_source_cache_optional_string(name), _source_native_slot(slot))
                        for name, slot in _source_cache_rows(post, 2)
                    ),
                )
                for owner, receiver, captures, attributes, parameters, capture_values, stores, post in _source_cache_rows(
                    raw_values["native_initializers"], 8
                )
            ),
            tuple(
                PythonSourceClass(
                    decode_python_source_key(owner),
                    _source_cache_bool(plain),
                    _source_cache_sorted_strings(attributes),
                    _source_cache_origins(metaclasses),
                )
                for owner, plain, attributes, metaclasses in _source_cache_rows(
                    raw_values["classes"], 4
                )
            ),
            activation_partitions=tuple(
                PythonActivationPartition(
                    decode_python_source_key(owner),
                    tuple(
                        None
                        if item is None
                        else frozenset(_source_cache_sorted_strings(item))
                        for item in _source_cache_list(classes)
                    ),
                )
                for owner, classes in _source_cache_rows(
                    raw_values["activation_partitions"], 2
                )
            ),
            attribute_writes=tuple(
                SourceAttributeWrite(
                    decode_python_source_key(site),
                    None if owner is None else decode_python_source_key(owner),
                    _source_cache_origins(receivers),
                    None if names is None else _source_cache_sorted_strings(names),
                )
                for site, owner, receivers, names in _source_cache_rows(
                    raw_values["attribute_writes"], 4
                )
            ),
        )
        if not _valid_source_values(
            values, admission.source_owner, admission.source_arguments
        ):
            return None
    except (KeyError, TypeError, ValueError, IndexError):
        return None
    return _ImportScanRequests(
        tuple(payload["imports"]),
        tuple(executions),
        tuple(payload["star_modules"]),
        tuple(payload["dynamic_relative_import_candidates"]),
        requires_anchor,
        tuple(payload["dynamic_star_modules"]),
        demands,
        bindings,
        values,
        sites,
        exports,
        namespace_summary,
        runtime_catalog,
        uses_runtime_import_protocol=uses_protocol,
    )


def _encode_runtime_catalog_deferral(
    deferral: RuntimeCatalogDeferral | None, *, include_owner_identity: bool
) -> dict[str, Any] | None:
    if deferral is None:
        return None
    payload: dict[str, Any] = {
        "imports": deferral.imports,
        "star_modules": deferral.star_modules,
    }
    if include_owner_identity:
        payload["source_ast_digest"] = deferral.source_ast_digest
    return payload


def _decode_runtime_catalog_deferral(value: object) -> RuntimeCatalogDeferral | None:
    """A closed record; any other shape makes the scan a miss."""
    if value is None:
        return None
    if (
        not isinstance(value, dict)
        or set(value) != {"source_ast_digest", "imports", "star_modules"}
        or not isinstance(value["source_ast_digest"], str)
        or not value["source_ast_digest"]
        or type(value["imports"]) is not bool
        or type(value["star_modules"]) is not bool
    ):
        raise ValueError("invalid runtime catalog deferral")
    return RuntimeCatalogDeferral(
        value["source_ast_digest"], value["imports"], value["star_modules"]
    )


def _import_scan_payload(
    *,
    module_name: str,
    is_package: bool,
    import_scan_mode: ImportScanMode,
    source_owner: PythonSourceKey | None = None,
    source_arguments: SourceStringArguments = (),
    native_support_function_roots: tuple[str, ...] = (),
    scan: _ImportScanRequests,
    source_sha256: str,
    source_size: int,
    target_sys_platform: str | None = None,
    target_python: TargetPythonVersion = _DEFAULT_TARGET_PYTHON_VERSION,
    runtime_catalog_owner: bool = False,
    purpose: SourceImportPurpose = SourceImportPurpose.EXECUTION,
    locations: PythonSourceLocations = PythonSourceLocations(),
) -> dict[str, object]:
    _validate_import_scan_namespace_summary(
        scan.namespace_summary, source_owner=source_owner
    )
    if (scan.runtime_catalog is not None) != runtime_catalog_owner or (
        scan.runtime_catalog is None
        and any(binding.runtime_catalog for binding in scan.source_bindings)
    ):
        raise ValueError("a runtime catalog deferral belongs only to an owner scan")
    identity = {"size": source_size, "source_sha256": source_sha256}
    payload = {
        "version": _IMPORT_SCAN_CACHE_SCHEMA_VERSION,
        "parser": [sys.implementation.name, sys.version],
        "compiler_fingerprint": _import_scan_tooling_fingerprint(),
        "module_name": module_name,
        "is_package": is_package,
        "body_selection": ModuleBodySelection.from_requested_roots(
            native_support_function_roots
        ).payload(),
        "import_scan_mode": import_scan_mode,
        "purpose": purpose.value,
        "source_owner": locations.optional(source_owner),
        "source_arguments": source_arguments,
        "source_demands": [
            [
                locations.key(item.source),
                item.phase,
                item.argument_count,
                locations.optional(item.owner),
                locations.optional(item.argument_call),
            ]
            for item in scan.source_demands
        ],
        "source_sites": [
            _encode_source_site(site, locations) for site in scan.source_sites
        ],
        "all_exports": asdict(scan.all_exports),
        "namespace_summary": (
            None
            if scan.namespace_summary is None
            else _encode_namespace_summary(scan.namespace_summary, locations)
        ),
        "source_bindings": [
            binding._replace(source=locations.key(binding.source))
            for binding in scan.source_bindings
        ],
        "source_values": {
            "namespaces": [
                (
                    locations.key(owner),
                    [(name, locations.ordered(origins)) for name, origins in names],
                    locations.ordered(exposed),
                )
                for owner, names, exposed in scan.source_values.namespaces
            ],
            "attributes": [
                (locations.key(owner), name, locations.ordered(origins))
                for owner, name, origins in scan.source_values.attributes
            ],
            "elements": [
                (
                    locations.key(item.owner),
                    item.protocol,
                    locations.ordered(item.origins),
                    item.key,
                )
                for item in scan.source_values.elements
            ],
            "calls": [
                (
                    locations.key(item.owner),
                    locations.ordered(item.callees),
                    item.intrinsic_result,
                    [
                        (name, locations.ordered(direct), locations.ordered(exposed))
                        for name, direct, exposed in item.arguments
                    ],
                    item.argument_strings,
                    item.bound_update_keys,
                    item.unbound_update_keys,
                    item.dispatch,
                    locations.optional(item.frame),
                )
                for item in scan.source_values.calls
            ],
            "callables": [
                (locations.key(owner), count)
                for owner, count in scan.source_values.callables
            ],
            "call_imports": [
                (
                    transfer.identities,
                    _encode_source_site(transfer.site, locations),
                    transfer.returned_modules,
                    locations.ordered(transfer.returned_sources),
                    locations.ordered(transfer.returned_exposed),
                )
                for transfer in scan.source_values.call_imports
            ],
            "declarations": [
                (
                    locations.key(item.owner),
                    item.kind,
                    tuple(map(locations.key, item.positional)),
                    locations.optional(item.vararg),
                    [(name, locations.key(key)) for name, key in item.keywords],
                    locations.optional(item.kwarg),
                    locations.ordered(item.required),
                )
                for item in scan.source_values.declarations
            ],
            "functions": [
                (
                    locations.key(item.owner),
                    locations.ordered(item.returned),
                    locations.ordered(item.returned_exposed),
                    locations.ordered(item.yielded),
                    locations.ordered(item.yielded_exposed),
                    item.returns_calls_only,
                )
                for item in scan.source_values.functions
            ],
            "activation_partitions": [
                (
                    locations.key(owner),
                    [None if item is None else sorted(item) for item in classes],
                )
                for owner, classes in scan.source_values.activation_partitions
            ],
            "bases": [
                (locations.key(owner), locations.ordered(origins))
                for owner, origins in scan.source_values.bases
            ],
            "completions": [
                (locations.key(owner), locations.ordered(origins))
                for owner, origins in scan.source_values.completions
            ],
            "cache_writes": [
                (
                    locations.key(source),
                    keys,
                    locations.ordered(origins),
                    locations.ordered(contents),
                )
                for source, keys, origins, contents in scan.source_values.cache_writes
            ],
            "classes": [
                (
                    locations.key(item.owner),
                    item.plain_metaclass,
                    item.plain_attributes,
                    locations.ordered(item.metaclass_origins),
                )
                for item in scan.source_values.classes
            ],
            "native_initializers": [
                (
                    locations.key(item.owner),
                    locations.ordered(item.receiver),
                    locations.ordered(item.captures),
                    [
                        (name, locations.ordered(origins))
                        for name, origins in item.attributes
                    ],
                    item.parameters,
                    None
                    if item.capture_values is None
                    else [
                        (locations.ordered(direct), locations.ordered(exposed))
                        for direct, exposed in item.capture_values
                    ],
                    item.stores,
                    item.post_inputs,
                )
                for item in scan.source_values.native_initializers
            ],
            "cache_reads": [
                (
                    locations.key(source),
                    keys,
                    locations.ordered(defaults),
                    locations.ordered(contents),
                    contained,
                )
                for source, keys, defaults, contents, contained in scan.source_values.cache_reads
            ],
            "attribute_writes": [
                (
                    locations.key(item.site),
                    locations.optional(item.owner),
                    locations.ordered(item.receivers),
                    item.names,
                )
                for item in scan.source_values.attribute_writes
            ],
        },
        "target_python": target_python.tag,
        "target_sys_platform": target_sys_platform,
        **identity,
        "imports": list(scan.imports),
        "star_modules": list(scan.star_modules),
        "dynamic_star_modules": list(scan.dynamic_star_modules),
        "source_executions": [
            {"module": request.module_name, "path": _encode_source_path(request.path)}
            for request in scan.source_executions
        ],
        "dynamic_relative_import_candidates": list(
            scan.dynamic_relative_import_candidates
        ),
        "requires_runtime_package_anchor": scan.requires_runtime_package_anchor,
        "uses_runtime_import_protocol": scan.uses_runtime_import_protocol,
        "runtime_catalog": _encode_runtime_catalog_deferral(
            scan.runtime_catalog, include_owner_identity=locations.slots is None
        ),
    }
    return payload


@_source_tree_fingerprint_transaction()
def _write_persisted_import_scan(
    path: Path,
    *,
    module_name: str,
    is_package: bool,
    import_scan_mode: ImportScanMode,
    source_owner: PythonSourceKey | None = None,
    source_arguments: SourceStringArguments = (),
    namespace_premise: PythonNamespacePremise | None = None,
    native_support_function_roots: tuple[str, ...] = (),
    scan: _ImportScanRequests,
    resident: ResidentTransfer | None = None,
    snapshot: _module_source.PythonSourceSnapshot,
    target_sys_platform: str | None = None,
    target_python: TargetPythonVersion = _DEFAULT_TARGET_PYTHON_VERSION,
    runtime_catalog_owner: bool = False,
    purpose: SourceImportPurpose = SourceImportPurpose.EXECUTION,
) -> str | None:
    if snapshot.path != path:
        raise ValueError("source scan snapshot path mismatch")
    identity = {"size": len(snapshot.content), "source_sha256": snapshot.sha256}
    # A publication is for the captured generation, never a later pathname hash.
    if not _module_source._payload_source_matches(identity, path, path.stat()):
        return
    if resident is not None:
        admission = _ImportScanAdmission(
            snapshot.sha256,
            len(snapshot.content),
            _import_scan_tooling_fingerprint(),
            module_name,
            is_package,
            import_scan_mode,
            source_owner,
            source_arguments,
            ModuleBodySelection.from_requested_roots(native_support_function_roots),
            target_sys_platform,
            target_python,
            runtime_catalog_owner,
            purpose,
        )
        payload = encode_owner_record(
            _owner_record_identity(admission), resident.answer
        )
    else:
        payload_value = _import_scan_payload(
            module_name=module_name,
            is_package=is_package,
            import_scan_mode=import_scan_mode,
            source_owner=source_owner,
            source_arguments=source_arguments,
            native_support_function_roots=native_support_function_roots,
            scan=scan,
            source_sha256=snapshot.sha256,
            source_size=len(snapshot.content),
            target_sys_platform=target_sys_platform,
            target_python=target_python,
            runtime_catalog_owner=runtime_catalog_owner,
            purpose=purpose,
        )
        payload = encode_frontend_payload(payload_value)
    record_key = _import_scan_cache_key(
        path,
        module_name=module_name,
        is_package=is_package,
        import_scan_mode=import_scan_mode,
        source_owner=source_owner,
        source_arguments=source_arguments,
        namespace_premise=namespace_premise,
        native_support_function_roots=native_support_function_roots,
        snapshot=snapshot,
        target_python=target_python,
        target_sys_platform=target_sys_platform,
        runtime_catalog_owner=runtime_catalog_owner,
        purpose=purpose,
    )
    return frontend_record_files().put_with_digest("import-scan", record_key, payload)
