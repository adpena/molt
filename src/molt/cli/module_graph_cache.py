from __future__ import annotations

import hashlib
import sys
from collections.abc import Mapping, MutableMapping
from itertools import pairwise
from pathlib import Path
from typing import Any, get_args

import msgspec

from molt.backend_protocol_generated import ImportInventory, ImportInventoryPremise
from molt.compiler_analysis.python_binding_facts import ResolvedInitializer
from molt.cli.source_record_store import shared_source_records
from molt.cli.json_cache import SOURCE_ANALYSIS_CACHE_MAX_BYTES
from molt.cli.cache_fingerprints import (
    _frontend_semantic_tooling_fingerprint,
    _source_tree_fingerprint_transaction,
)
from molt.compiler_analysis.python_source_keys import (
    decode_python_source_key,
)
from molt.compiler_analysis.python_namespace_graph import PythonNamespacePremise
from molt.compiler_analysis.python_identity_catalog_generated import (
    ALL_INVALID_MEMBERS,
    INTRINSIC_NONE_WITHOUT_FEATURE,
)
from molt.target_python import (
    TargetPythonVersion,
)
from molt import stdlib_intrinsic_policy as _intrinsic_policy
from molt.compiler_analysis.python_imports import (
    ImportResolutionError,
)


def _source_cache_strings(value: Any) -> tuple[str, ...]:
    if not isinstance(value, list) or any(type(item) is not str for item in value):
        raise ValueError("invalid intrinsic source string sequence")
    return tuple(value)


def _source_cache_sorted_strings(value: Any) -> tuple[str, ...]:
    names = _source_cache_strings(value)
    if any(left >= right for left, right in pairwise(names)):
        raise ValueError("invalid sorted source string sequence")
    return names


def _source_cache_list(value: Any) -> list[Any]:
    if not isinstance(value, list):
        raise ValueError("invalid source fact sequence")
    return value


def _source_cache_record(value: Any, keys: set[str]) -> dict[str, Any]:
    if not isinstance(value, dict) or set(value) != keys:
        raise ValueError("invalid intrinsic source fact record")
    return value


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
        "foreign_writer": premise.foreign_writer,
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
            "foreign_writer",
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
    foreign_writer = item["foreign_writer"]
    if foreign_writer is not None and (
        type(foreign_writer) is not str or not foreign_writer
    ):
        raise ValueError("invalid namespace premise foreign writer")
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
        foreign_writer=foreign_writer,
    )


class _IntrinsicRecord(msgspec.Struct, frozen=True, forbid_unknown_fields=True):
    """One atomic publication per source. Package children never enter this record."""

    source_key: str
    premise: ImportInventoryPremise | None
    facts: ImportInventory


_INTRINSIC_ENCODER = msgspec.msgpack.Encoder()
_INTRINSIC_DECODER = msgspec.msgpack.Decoder(_IntrinsicRecord)
_DIGEST_SIZE = hashlib.sha256().digest_size


def _encode_intrinsic_record(record: _IntrinsicRecord) -> bytes:
    body = _INTRINSIC_ENCODER.encode(record)
    return hashlib.sha256(body).digest() + body


def _decode_intrinsic_record(payload: bytes) -> _IntrinsicRecord:
    view = memoryview(payload)
    body = view[_DIGEST_SIZE:]
    if hashlib.sha256(body).digest() != view[:_DIGEST_SIZE]:
        raise ValueError("intrinsic record digest mismatch")
    return _INTRINSIC_DECODER.decode(body)


def _admit_inventory(inventory: ImportInventory) -> None:
    """Validate cross-field invariants beyond the generated strict schema."""
    if (inventory.exports != "known" and inventory.names) or (
        (inventory.exports == "unknown") != (inventory.reason is not None)
    ):
        raise ValueError("inconsistent export evidence")
    local = inventory.intrinsics
    if (
        local is None
        or any(row.line < 1 or row.col < 0 for row in local.unread)
        or any(row.line < 1 for row in local.discarded)
    ):
        raise ValueError("invalid local intrinsic evidence")
    facade = local.facade
    forwarded = 0
    previous = (0, 0)
    for site in inventory.sites:
        pos = site.source
        decode_python_source_key(
            [pos.line, pos.col, pos.end_line, pos.end_col, pos.kind]
        )
        request, plan, owner = site.request, site.plan, site.owner_plan
        if any(
            error not in get_args(ImportResolutionError)
            for p in (plan, owner)
            for error in p.errors
        ):
            raise ValueError("invalid import error")
        if request is None:
            if (
                plan.modules
                or plan.errors
                or not plan.requires_runtime
                or not plan.requires_runtime_execution
                or plan != owner
            ):
                raise ValueError("opaque import lost runtime obligation")
        elif request.level < 0 or (not request.fromlist and plan != owner):
            raise ValueError("inconsistent import owner")
        elif "*" not in request.fromlist:
            if site.star_owners:
                raise ValueError("unexpected star owners")
        elif not owner.requires_runtime and site.star_owners != owner.modules:
            raise ValueError("inconsistent star owners")
        if site.bindings and pos.kind not in ("Import", "ImportFrom"):
            raise ValueError("export bindings lack from-import source")
        if facade is not None:
            # A forwarding module contains only from-imports. Future directives
            # are not providers, but a relative __future__ is an ordinary module.
            if (
                pos.kind != "ImportFrom"
                or request is None
                or request.kind != "statement"
                or not site.bindings
                or (pos.line, pos.col) <= previous
            ):
                raise ValueError("invalid facade site")
            previous = (pos.line, pos.col)
            if request.level == 0 and request.name == "__future__":
                if forwarded:
                    raise ValueError("late facade future directive")
                continue
            if forwarded >= len(facade) or facade[forwarded] != pos:
                raise ValueError("invalid facade coordinates")
            forwarded += 1
    if facade is not None and (not forwarded or forwarded != len(facade)):
        raise ValueError("incomplete facade coordinates")


@_source_tree_fingerprint_transaction()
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
    """Bind an audit to the admitted revisions, evaluating only misses in one Rust wave."""
    from molt.cli.syntax_facts import default_syntax_facts_table, inventory_premise

    if not inventory.snapshots:
        return {}
    table = default_syntax_facts_table()
    if inventory.producer != table.producer_fingerprint():
        raise ValueError("stdlib namespace inventory belongs to a different compiler")

    def count(event: str) -> None:
        if operation_counts is not None:
            key = f"intrinsic_source_{event}"
            operation_counts[key] = operation_counts.get(key, 0) + 1

    target_python = inventory.target_python
    results: dict[str, _intrinsic_policy.StdlibModuleIntrinsicFacts] = {}
    misses: dict[str, tuple[str, ImportInventoryPremise | None]] = {}
    store = shared_source_records()
    generation = _frontend_semantic_tooling_fingerprint()
    for name, snapshot in inventory.snapshots.items():
        path = snapshot.path
        premise = namespace_premises[name]
        inputs = None if premise is None else inventory_premise(premise)
        count("requests")
        # Occupy one slot across changes in the graph premise. The full,
        # strictly typed premise must still match before the record can win.
        key = hashlib.sha256(
            _INTRINSIC_ENCODER.encode(
                (
                    "molt.stdlib-intrinsic-source.v14",
                    snapshot.sha256,
                    inventory.producer,
                    name,
                    path.name == "__init__.py",
                    path.name == "_intrinsics.py",
                    target_python.tag,
                )
            )
        ).hexdigest()
        record = store.get(
            "intrinsic-facts",
            key,
            generation=generation,
            max_bytes=SOURCE_ANALYSIS_CACHE_MAX_BYTES,
        )
        if record is not None:
            try:
                cached = _decode_intrinsic_record(record.payload)
                if cached.source_key != key:
                    raise ValueError("inventory stored under another source key")
                if cached.premise == inputs:
                    _admit_inventory(cached.facts)
                    results[name] = _intrinsic_policy.intrinsic_facts_from_inventory(
                        path, cached.facts, inventory.summaries[name]
                    )
                    count("hits")
                    record.refresh()
                    continue
            except (msgspec.DecodeError, ValueError, RecursionError):
                count("rejected")
        count("misses")
        misses[name] = key, inputs
    if not misses:
        return results
    answers = table.import_inventory(
        target_python,
        tuple(
            (
                name,
                inventory.snapshots[name].path,
                inventory.snapshots[name].text,
                inputs,
            )
            for name, (_, inputs) in misses.items()
        ),
    )
    for name, answer in zip(misses, answers, strict=True):
        snapshot = inventory.snapshots[name]
        key, inputs = misses[name]
        results[name] = _intrinsic_policy.intrinsic_facts_from_inventory(
            snapshot.path, answer, inventory.summaries[name]
        )
        if not store.put(
            "intrinsic-facts",
            key,
            _encode_intrinsic_record(_IntrinsicRecord(key, inputs, answer)),
            generation=generation,
        ):
            count("publication_failures")
            print(
                f"molt: warning: cannot cache intrinsic source facts for {snapshot.path}: {store.path} is unavailable",
                file=sys.stderr,
            )
    return {name: results[name] for name in inventory.snapshots}
