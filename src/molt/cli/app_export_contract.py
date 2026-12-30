"""Canonical browser/WASM app-callable export contract.

The frontend owns Python binding semantics.  The linker must not rediscover
public functions from mangled WASM export spellings: those spellings lose
module-binding history (decorators, imports, redefinitions, and rebinds).  This
module projects the resolved entry-module bindings plus the exact frontend IR
symbols into one digest-bound contract consumed by linking and packaging.
"""

from __future__ import annotations

import hashlib
import json
from collections.abc import Mapping, Sequence
from typing import Literal, NotRequired, TypedDict, TYPE_CHECKING
from pathlib import Path

from molt._wasm_abi_generated import (
    WASM_OUTPUT_EXPORT_ALIAS_PREFIX,
    compiled_execution_symbol,
    ATTACHED_EXECUTION_CONTEXT_ABI_FINGERPRINT,
)
from molt.exact_json import string_keyed_object

if TYPE_CHECKING:
    from molt.cli.closed_world_bindings import ModuleNamespaceFacts
    from molt.frontend.module_publication import FunctionAssemblyMetadata


APP_EXPORT_CONTRACT_SCHEMA = 2
APP_EXPORT_CALL_ABI_SCHEMA = 4

AppBindingKind = Literal["sync", "async", "gen", "asyncgen"]
AppBindingDisposition = Literal["export", "excluded"]


class AppCallableBinding(TypedDict):
    """One resolved entry-module callable binding, as the frontend emits it.

    The row shape is the contract: `_validated_binding_rows` refuses any other
    field so a producer change cannot pass through the digest unnoticed.
    """

    name: str
    qualified_name: str
    kind: AppBindingKind
    origin: str
    disposition: AppBindingDisposition
    reason: str | None
    symbol: str | None
    superseded_symbols: list[str]
    imported_from: NotRequired[str]


_APP_BINDING_FIELDS: frozenset[str] = frozenset(
    AppCallableBinding.__required_keys__ | AppCallableBinding.__optional_keys__
)


def _canonical_call_abi() -> dict[str, object]:
    """Return the one browser/WASM app-call boundary ABI.

    An exported binding is a synchronous Python frame, whose entry adopts every
    argument (FunctionIR ``parameter_custody``): the host moves one owned
    reference per parameter into the call and never releases it afterwards.
    Compiled functions publish one owned result under the canonical call ABI.
    The public adapter therefore forwards arguments and result unchanged;
    retaining the result again would leak fresh results and double-retain
    already-owned aliases.
    """

    return {
        "schema": APP_EXPORT_CALL_ABI_SCHEMA,
        "name": "molt.wasm.app-call",
        "execution_context": {
            "position": 0,
            "representation": "i64",
            "fingerprint": str(ATTACHED_EXECUTION_CONTEXT_ABI_FINGERPRINT),
        },
        "parameters": {
            "representation": "tagged-i64",
            "ownership": "transferred",
        },
        "result": {
            "representation": "tagged-i64",
            "ownership": "owned",
        },
        "adapter": {
            "strategy": "forward-owned-result",
            "symbol_prefix": WASM_OUTPUT_EXPORT_ALIAS_PREFIX,
        },
    }


def _validated_call_abi(raw_abi: object) -> dict[str, object]:
    expected = _canonical_call_abi()
    actual = string_keyed_object(raw_abi, context="app export contract call_abi")
    if actual != expected:
        raise ValueError(
            "app export contract call_abi must match the canonical "
            f"{expected['name']} schema {APP_EXPORT_CALL_ABI_SCHEMA} boundary"
        )
    return actual


def _frontend_resolved_bindings(
    ir: Mapping[str, object],
    *,
    entry_module: str,
    function_metadata: Mapping[str, FunctionAssemblyMetadata],
    namespace: ModuleNamespaceFacts | None,
) -> list[AppCallableBinding]:
    raw_functions = ir.get("functions")
    if not isinstance(raw_functions, Sequence) or isinstance(
        raw_functions, (str, bytes, bytearray)
    ):
        raise ValueError("backend IR has no functions list for app export custody")
    from molt.frontend.module_publication import (
        parse_function_metadata,
        reject_embedded_function_metadata,
    )

    entries: dict[str, Mapping[str, object]] = {}
    for raw_function in raw_functions:
        if not isinstance(raw_function, Mapping) or not isinstance(
            raw_function.get("name"), str
        ):
            raise ValueError("backend IR function has no executable symbol")
        reject_embedded_function_metadata(raw_function)
        symbol = raw_function["name"]
        if symbol in entries:
            raise ValueError(f"duplicate executable function owner {symbol!r}")
        entries[symbol] = raw_function
    metadata = parse_function_metadata(
        function_metadata, function_symbols=entries.keys()
    )
    carriers = [
        row["app_callable_bindings"]
        for row in metadata.values()
        if "app_callable_bindings" in row
    ]
    if len(carriers) != 1:
        raise ValueError(
            "backend IR must contain exactly one frontend-resolved app callable "
            f"binding table, found {len(carriers)}"
        )
    raw_bindings = carriers[0]
    if not isinstance(raw_bindings, list):
        raise ValueError("frontend app callable bindings must be a list")
    bindings = _validated_binding_rows(raw_bindings, entry_module=entry_module)
    # These effects can replace bindings without a named store. A host
    # entry has no live dictionary lookup with which to guard a direct call.
    if namespace is not None and (
        namespace.initializer_star_import
        or (premise := namespace.premise) is None
        or premise.namespace_reflected
        or premise.code_rebinding
        or premise.frame_locals_writer is not None
    ):
        namespace = None
    previous = ""
    for binding in bindings:
        name = binding["name"]
        if name <= previous:
            raise ValueError("frontend app callable bindings must be sorted by name")
        previous = name
        # Check original custody even if a writer prevents host publication.
        # A borrowed parameter under the transferred ABI would be released twice.
        symbol = binding["symbol"]
        if binding["disposition"] != "export" or symbol is None:
            continue
        entry = entries.get(symbol)
        if entry is None:
            raise ValueError(
                f"exported app binding {binding['name']!r} has no IR entry {symbol!r}"
            )
        params = entry.get("params")
        if not isinstance(params, list):
            raise ValueError(f"app export entry {symbol!r} has no parameter list")
        expected = ["transferred"] * len(params) if params else None
        if entry.get("parameter_custody") != expected:
            raise ValueError(
                f"app export entry {symbol!r} must adopt every parameter under "
                f"molt.wasm.app-call schema {APP_EXPORT_CALL_ABI_SCHEMA}"
            )
        if namespace is None or namespace.stable_reason(name) is not None:
            binding["disposition"] = "excluded"
            binding["reason"] = "dynamic-module-binding-requires-module-dispatch"
    return bindings


def _validated_binding_rows(
    raw_bindings: Sequence[object], *, entry_module: str
) -> list[AppCallableBinding]:
    bindings: list[AppCallableBinding] = []
    seen_names: set[str] = set()
    seen_export_symbols: set[str] = set()
    for index, raw_binding in enumerate(raw_bindings):
        binding = string_keyed_object(
            raw_binding, context=f"app export binding {index}"
        )
        unknown_fields = sorted(set(binding) - _APP_BINDING_FIELDS)
        if unknown_fields:
            raise ValueError(
                f"app export binding {index} has unknown fields {unknown_fields}"
            )
        name = binding.get("name")
        qualified_name = binding.get("qualified_name")
        disposition = binding.get("disposition")
        symbol = binding.get("symbol")
        reason = binding.get("reason")
        kind = binding.get("kind")
        origin = binding.get("origin")
        if not isinstance(name, str) or not name or name in seen_names:
            raise ValueError(f"app export binding {index} has invalid/duplicate name")
        seen_names.add(name)
        if qualified_name != f"{entry_module}.{name}":
            raise ValueError(f"app export binding {name!r} has invalid qualified_name")
        kind = _binding_kind(name, kind)
        if not isinstance(origin, str) or not origin:
            raise ValueError(f"app export binding {name!r} has invalid origin")
        disposition = _binding_disposition(name, disposition)
        if symbol is not None and (not isinstance(symbol, str) or not symbol):
            raise ValueError(f"app export binding {name!r} has invalid symbol")
        if disposition == "export":
            if not isinstance(symbol, str) or symbol in seen_export_symbols:
                raise ValueError(f"exported app binding {name!r} has invalid symbol")
            if reason is not None:
                raise ValueError(f"exported app binding {name!r} cannot have a reason")
            seen_export_symbols.add(symbol)
        elif not isinstance(reason, str) or not reason:
            raise ValueError(f"excluded app binding {name!r} requires a reason")
        if reason is not None and not isinstance(reason, str):
            raise ValueError(f"app export binding {name!r} has invalid reason")
        superseded = binding.get("superseded_symbols")
        if not isinstance(superseded, list) or not all(
            isinstance(item, str) and item for item in superseded
        ):
            raise ValueError(
                f"app export binding {name!r} superseded_symbols must be strings"
            )
        if len(superseded) != len(set(superseded)) or symbol in superseded:
            raise ValueError(
                f"app export binding {name!r} has duplicate/current superseded symbol"
            )
        imported_from = binding.get("imported_from")
        if imported_from is not None and (
            not isinstance(imported_from, str) or not imported_from
        ):
            raise ValueError(f"app export binding {name!r} has invalid imported_from")
        row: AppCallableBinding = {
            "name": name,
            "qualified_name": f"{entry_module}.{name}",
            "kind": kind,
            "origin": origin,
            "disposition": disposition,
            "reason": reason,
            "symbol": symbol,
            "superseded_symbols": list(superseded),
        }
        if imported_from is not None:
            row["imported_from"] = imported_from
        bindings.append(row)
    return bindings


def _binding_kind(name: str, kind: object) -> AppBindingKind:
    if isinstance(kind, str) and kind in {"sync", "async", "gen", "asyncgen"}:
        return kind
    raise ValueError(f"app export binding {name!r} has invalid function kind")


def _binding_disposition(name: str, disposition: object) -> AppBindingDisposition:
    if isinstance(disposition, str) and disposition in {"export", "excluded"}:
        return disposition
    raise ValueError(f"app export binding {name!r} has invalid disposition")


def _contract_digest(payload: Mapping[str, object]) -> str:
    canonical = json.dumps(
        payload,
        sort_keys=True,
        separators=(",", ":"),
        ensure_ascii=True,
    ).encode("utf-8")
    return hashlib.sha256(canonical).hexdigest()


def build_app_export_contract(
    *,
    entry_module: str,
    ir: Mapping[str, object],
    function_metadata: Mapping[str, FunctionAssemblyMetadata],
    registry_digest: str,
    namespace: ModuleNamespaceFacts | None,
) -> dict[str, object]:
    if not entry_module:
        raise ValueError("app export contract requires an entry module")
    if len(registry_digest) != 64 or any(
        ch not in "0123456789abcdef" for ch in registry_digest
    ):
        raise ValueError(
            "app export contract requires a lowercase SHA-256 registry digest"
        )

    entries = _frontend_resolved_bindings(
        ir,
        entry_module=entry_module,
        function_metadata=function_metadata,
        namespace=namespace,
    )

    payload: dict[str, object] = {
        "schema": APP_EXPORT_CONTRACT_SCHEMA,
        "registry_digest": registry_digest,
        "entry_module": entry_module,
        "call_abi": _canonical_call_abi(),
        "bindings": entries,
    }
    payload["contract_digest"] = _contract_digest(payload)
    return payload


def validate_app_export_contract(payload: Mapping[str, object]) -> dict[str, object]:
    validated = string_keyed_object(payload, context="app export contract")
    if validated.get("schema") != APP_EXPORT_CONTRACT_SCHEMA:
        raise ValueError(
            f"app export contract schema must be {APP_EXPORT_CONTRACT_SCHEMA}"
        )
    registry_digest = validated.get("registry_digest")
    if not isinstance(registry_digest, str) or len(registry_digest) != 64:
        raise ValueError("app export contract registry_digest must be SHA-256")
    entry_module = validated.get("entry_module")
    if not isinstance(entry_module, str) or not entry_module:
        raise ValueError("app export contract entry_module must be non-empty")
    validated["call_abi"] = _validated_call_abi(validated.get("call_abi"))
    raw_bindings = validated.get("bindings")
    if not isinstance(raw_bindings, list):
        raise ValueError("app export contract bindings must be a list")
    validated["bindings"] = _validated_binding_rows(
        raw_bindings, entry_module=entry_module
    )
    supplied_digest = validated.get("contract_digest")
    unsigned = dict(validated)
    unsigned.pop("contract_digest", None)
    expected_digest = _contract_digest(unsigned)
    if supplied_digest != expected_digest:
        raise ValueError(
            "app export contract digest mismatch: "
            f"payload has {supplied_digest!r}, expected {expected_digest!r}"
        )
    return validated


def load_app_export_contract(path: Path) -> dict[str, object]:
    try:
        payload = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as exc:
        raise ValueError(f"cannot read app export contract {path}: {exc}") from exc
    if not isinstance(payload, Mapping):
        raise ValueError(f"app export contract {path} must contain an object")
    return validate_app_export_contract(payload)


def exported_app_symbols(contract: Mapping[str, object]) -> tuple[str, ...]:
    validated = validate_app_export_contract(contract)
    bindings = validated["bindings"]
    assert isinstance(bindings, list)
    exported: list[str] = []
    for binding in bindings:
        row = string_keyed_object(binding, context="validated app export binding")
        symbol = row.get("symbol")
        if row.get("disposition") == "export" and isinstance(symbol, str):
            exported.append(compiled_execution_symbol(symbol))
    return tuple(exported)


def app_export_symbol_map(contract: Mapping[str, object]) -> dict[str, str]:
    """Each exported binding's public export name -> its compiled symbol.

    Both sides carry the execution-context suffix. The public name is
    external ABI (:func:`molt.compiled_symbols.app_export_name`); the link
    exports the compiled symbol under it.
    """
    from molt.compiled_symbols import app_export_name

    validated = validate_app_export_contract(contract)
    entry_module = validated["entry_module"]
    assert isinstance(entry_module, str)
    bindings = validated["bindings"]
    assert isinstance(bindings, list)
    exports: dict[str, str] = {}
    for binding in bindings:
        row = string_keyed_object(binding, context="validated app export binding")
        symbol = row.get("symbol")
        name = row.get("name")
        if row.get("disposition") != "export" or not isinstance(symbol, str):
            continue
        assert isinstance(name, str)
        public = compiled_execution_symbol(app_export_name(entry_module, name))
        if public in exports:
            raise ValueError(f"two app exports share the public name {public!r}")
        exports[public] = compiled_execution_symbol(symbol)
    return exports


def app_export_call_abi(contract: Mapping[str, object]) -> dict[str, object]:
    validated = validate_app_export_contract(contract)
    return _validated_call_abi(validated["call_abi"])


def excluded_app_symbols(contract: Mapping[str, object]) -> tuple[str, ...]:
    validated = validate_app_export_contract(contract)
    exported = set(exported_app_symbols(validated))
    bindings = validated["bindings"]
    assert isinstance(bindings, list)
    excluded: list[str] = []
    for binding in bindings:
        if not isinstance(binding, Mapping):
            continue
        if binding.get("disposition") == "excluded":
            symbol = binding.get("symbol")
            if isinstance(symbol, str):
                excluded.append(compiled_execution_symbol(symbol))
        superseded = binding.get("superseded_symbols")
        if isinstance(superseded, list):
            excluded.extend(
                compiled_execution_symbol(item)
                for item in superseded
                if isinstance(item, str)
            )
    return tuple(symbol for symbol in dict.fromkeys(excluded) if symbol not in exported)
