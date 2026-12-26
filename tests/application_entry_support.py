"""Captured application bodies for CLI tests that stop before the compiler."""

from copy import deepcopy
import json
from pathlib import Path

import msgspec

from molt.backend_protocol_generated import (
    ProgramApplicationEntries,
    ProgramInitializerBody,
)
from molt.cli.app_export_contract import build_app_export_contract
from molt.cli.function_records import (
    FunctionWireSeed,
    encode_function_body,
    function_body_digest,
)
from molt.cli.source_body_publication import read_application_entries


def empty_app_export_contract(tmp_path: Path, entry: str) -> Path:
    symbol = f"pyinit.{entry}"
    contract = build_app_export_contract(
        entry_module=entry,
        namespace=None,
        ir={"functions": [{"name": symbol, "params": [], "ops": []}]},
        function_metadata={symbol: {"app_callable_bindings": []}},
        registry_digest="d" * 64,
    )
    path = tmp_path / "app_export_contract.json"
    path.write_text(json.dumps(contract), encoding="utf-8")
    return path


def legacy_application_entries() -> dict:
    fixture = Path(__file__).parent / "fixtures" / "synthetic_application_entries.json"
    return json.loads(fixture.read_text(encoding="utf-8"))


def application_entry_receipts(
    store: Path, functions: list[dict], *, held: bool = False
) -> tuple[ProgramInitializerBody, ...]:
    records = []
    for function in functions:
        ops = function["ops"]
        facts = (
            0,
            len(ops),
            sorted({op["kind"] for op in ops}),
            tuple(
                (index, op["kind"], op.get("value"), op["s_value"])
                for index, op in enumerate(ops)
                if "s_value" in op
            ),
        )
        wire = encode_function_body(function)
        digest = function_body_digest(wire).hex()
        output = store / "module-bodies" / digest[:2] / f"{digest}.msgpack"
        output.parent.mkdir(parents=True, exist_ok=True)
        output.write_bytes(wire)
        records.append(
            ProgramInitializerBody(
                digest=digest,
                assembly=msgspec.msgpack.encode(
                    (facts, dict(function, ops=[]) if held else None)
                ).hex(),
                wire_size=len(wire),
            )
        )
    return tuple(records)


def fixture_application_entries(
    store: Path, plan: ProgramApplicationEntries, minor: int
) -> tuple[FunctionWireSeed, ...]:
    if plan.source_imports is not None:
        name = "source_named" if plan.trampoline_target is not None else "source_script"
    elif plan.spawn_initializer is not None:
        name = "named_full_spawn"
    else:
        name = "named_full" if plan.sys_initializer is not None else "script"
    case = legacy_application_entries()[name]
    functions = deepcopy(case["functions"])
    for function in functions:
        for op in function["ops"]:
            if op["kind"] == "code_slots_init":
                op["value"] = plan.code_slots
            if op.get("out") == "v4_raw":
                op["value"] = minor
            if op.get("out") == "v5_raw":
                op["value"] = plan.version_micro
            if op.get("out") == "v6":
                op["s_value"] = plan.version_release
            if op.get("out") == "v7_raw":
                op["value"] = plan.version_serial
    return read_application_entries(
        store, plan, application_entry_receipts(store, functions)
    )
