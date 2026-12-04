"""Publish code-owned source locations at the final frontend boundary.

Location indices describe source positions, not interpreter bytecode. The bytes
use CPython's documented co_linetable format (Objects/locations.md); each row
covers one two-byte position. No source file is needed by the emitted program.
"""

from __future__ import annotations

from collections.abc import Mapping
from dataclasses import dataclass
from typing import TYPE_CHECKING, Any

if TYPE_CHECKING:
    from molt.source_callable_bodies import SourceCallableBody, SourceFrameTemplate

from molt.frontend.lowering.op_kinds_generated import (
    ExceptionEdgeKind,
    FRAME_LOCATION_RESET_KINDS,
    FRAME_LOCATION_UNOBSERVED_KINDS,
    WireKinds,
)


@dataclass(frozen=True, order=True)
class SourcePosition:
    line: int
    end_line: int
    column: int
    end_column: int

    @classmethod
    def from_operation(cls, op: dict[str, Any]) -> SourcePosition | None:
        line = op.get("source_line")
        end_line = op.get("source_end_line")
        if not isinstance(line, int) or line <= 0 or not isinstance(end_line, int):
            return None
        return cls(
            line,
            end_line,
            op.get("col_offset", -1),
            op.get("end_col_offset", -1),
        )


def _varint(value: int) -> bytes:
    if value < 0:
        raise ValueError("location varint must be nonnegative")
    out = bytearray()
    while value >= 64:
        out.append((value & 63) | 64)
        value >>= 6
    out.append(value)
    return bytes(out)


def encode_locations(first_line: int, rows: list[SourcePosition]) -> bytes:
    out = bytearray()
    previous = first_line
    for row in rows:
        delta = row.line - previous
        signed = (-delta * 2 + 1) if delta < 0 else delta * 2
        if row.column < 0 or row.end_column < 0:
            out.append(0xE8)  # no columns, one code unit
            out.extend(_varint(signed))
        else:
            out.append(0xF0)  # long form, one code unit
            out.extend(_varint(signed))
            out.extend(_varint(row.end_line - row.line))
            out.extend(_varint(row.column + 1))
            out.extend(_varint(row.end_column + 1))
        previous = row.line
    return bytes(out)


def publish_frame_locations(
    functions: list[dict[str, Any]],
    *,
    module_code_symbol: str = "molt_main",
    source_frames: dict[str, tuple[SourceCallableBody, SourceFrameTemplate]]
    | None = None,
    external_declarations: Mapping[str, int] | None = None,
) -> dict[str, bytes]:
    """Stamp live frame locations and return tables for externally issued code."""
    direct = source_frames or {}
    declarations: dict[str, tuple[dict[str, Any] | None, int]] = {
        name: (None, line) for name, line in (external_declarations or {}).items()
    }
    for function in functions:
        if function["name"] in direct:
            continue
        definitions = {op["out"]: op for op in function["ops"] if op.get("out")}
        reserved = set(definitions) | set(function.get("params", ()))
        tables: dict[int, dict[str, Any]] = {}
        for op in function["ops"]:
            if op["kind"] != WireKinds.CODE_SLOT_SET:
                continue
            if (
                external_declarations is not None
                and op["s_value"] in external_declarations
            ):
                raise ValueError(
                    "body republishes an externally issued code declaration"
                )
            code = definitions[op["args"][0]]
            if code["kind"] == WireKinds.CODE_NEW:
                linetable_index = 3
                first_line = definitions[code["args"][2]].get("value", 0)
            elif (
                code["kind"]
                in {WireKinds.FUNCTION_INIT_COMPILED, WireKinds.NAMESPACE_CODE_COMPILED}
                and code["s_value"] == op["s_value"]
            ):
                linetable_index = len(code["args"]) - 1
                first_line = code.pop("value")
            else:
                raise ValueError("compiled code slot must publish its code constructor")
            # Constants are shared by frontend CSE. In particular this None
            # also supplies varargs/defaults and must never become table bytes.
            table_name = f"__molt_locations_{len(tables)}"
            while table_name in reserved:
                table_name += "_"
            reserved.add(table_name)
            table_constant: dict[str, Any] = {
                "kind": WireKinds.CONST_BYTES,
                "out": table_name,
            }
            code["args"] = list(code["args"])
            code["args"][linetable_index] = table_name
            tables[id(code)] = table_constant
            declarations[op["s_value"]] = (table_constant, first_line)
        function["ops"] = [
            inserted
            for op in function["ops"]
            for inserted in ([tables[id(op)], op] if id(op) in tables else [op])
        ]

    owners: dict[str, str] = {}
    sites: dict[str, set[SourcePosition]] = {owner: set() for owner in declarations}
    for function in functions:
        if (admitted := direct.get(function["name"])) is not None:
            owner = function["name"]
            if owner not in declarations:
                raise ValueError(f"frame entry has no code-location producer: {owner}")
            owners[owner] = owner
            sites[owner].update(SourcePosition(*row) for row in admitted[1].positions)
            continue
        entry = next(
            (op for op in function["ops"] if op["kind"] == WireKinds.TRACE_ENTER_SLOT),
            None,
        )
        owner = entry["s_value"] if entry else None
        if function.get("execution_context") == "inherited":
            owner = module_code_symbol
        if owner is None:
            continue
        if owner not in declarations:
            raise ValueError(f"frame entry has no code-location producer: {owner}")
        owners[function["name"]] = owner
        for op in function["ops"]:
            position = SourcePosition.from_operation(op)
            if position is not None:
                sites[op.get("class_frame", owner)].add(position)

    if external_declarations is not None:
        missing = external_declarations.keys() - set(owners.values())
        if missing:
            raise ValueError(
                f"externally issued code has no executable frame: {min(missing)}"
            )
    indices: dict[str, dict[SourcePosition, int]] = {}
    external_tables: dict[str, bytes] = {}
    for owner, (table, first_line) in declarations.items():
        # Row zero is the stateful activation's observable prestart location.
        rows = [SourcePosition(first_line, first_line, -1, -1), *sorted(sites[owner])]
        indices[owner] = {row: index for index, row in enumerate(rows)}
        encoded = encode_locations(first_line, rows)
        if table is None:
            external_tables[owner] = encoded
            continue
        output = table["out"]
        table.clear()
        table.update(
            kind=WireKinds.CONST_BYTES,
            out=output,
            bytes=list(encoded),
        )

    for function in functions:
        owner = owners.get(function["name"])
        if owner is not None and (admitted := direct.get(function["name"])) is not None:
            body, frame = admitted
            if len(sites[owner]) == len(frame.positions):
                continue
            # Another activation contributed sites to the same code object.
            # Publish against the joined table using the original operations.
            function["ops"] = body.materialize_ops(owner)
        reserved = {
            op[field]
            for op in function["ops"]
            for field in ("out", "var")
            if op.get(field)
        } | set(function.get("params", ()))
        entered = function.get("execution_context") == "inherited"
        last_location: int | None = None
        last_owner = owner
        rewritten: list[dict[str, Any]] = []
        for op in function["ops"]:
            class_owner = op.pop("class_frame", None)
            site_owner = class_owner or owner
            position = SourcePosition.from_operation(op)
            # This frontend-only end-line fact is captured in the code table;
            # the explicit publication carries its index through every IR.
            op.pop("source_end_line", None)
            kind = op["kind"]
            if (
                site_owner is not None
                and entered
                and position is not None
                and kind not in FRAME_LOCATION_UNOBSERVED_KINDS
                # A scope restore forwards the incoming execution site. Its
                # release may run a finalizer, but is not a new source binding
                # statement; do not replace the incoming site with the scope's
                # synthetic coordinates, or split its landing/restore pair.
                and not (
                    op.get("exception_source") == ExceptionEdgeKind.UNWIND
                    and kind
                    in {
                        WireKinds.FRAME_HOME_STORE,
                        WireKinds.FRAME_HOME_CELL,
                        WireKinds.FRAME_HOME_PRIVATE_CELL,
                        WireKinds.CALL,
                    }
                )
                and not (
                    kind in {WireKinds.RET, WireKinds.RET_VOID}
                    and rewritten
                    and rewritten[-1]["kind"] == WireKinds.TRACE_EXIT
                )
            ):
                location = indices[site_owner][position]
                # A synthetic operation without location/owner metadata does
                # not switch frames. Compare owners only at real observations;
                # control-flow boundaries below still invalidate the location.
                if site_owner != last_owner or location != last_location:
                    if class_owner is not None:
                        # The inline region still borrows its enclosing
                        # function's homes. Publish into the class entry rather
                        # than storing through those homes' location address.
                        location_value = f"__molt_class_location_{len(rewritten)}"
                        while location_value in reserved:
                            location_value += "_"
                        reserved.add(location_value)
                        rewritten.extend(
                            [
                                {
                                    "kind": WireKinds.CONST,
                                    "out": location_value,
                                    "value": location,
                                },
                                {
                                    "kind": WireKinds.CALL,
                                    "s_value": "molt_class_frame_set_location",
                                    "args": [location_value],
                                    "out": "none",
                                    "exception_source": ExceptionEdgeKind.UNWIND,
                                },
                            ]
                        )
                    else:
                        rewritten.append(
                            {
                                "kind": WireKinds.FRAME_SET_LOCATION,
                                "value": location,
                                "source_line": position.line,
                                "col_offset": position.column,
                                "end_col_offset": position.end_column,
                            }
                        )
                    last_owner = site_owner
                    last_location = location
            rewritten.append(op)
            # A check's normal successor is this fallthrough. It changes no
            # location; its exceptional successor publishes at its own label.
            # Retain the known word here rather than repeating an identical
            # store after every operation in an authored statement.
            if kind in FRAME_LOCATION_RESET_KINDS:
                last_location = None
            if kind == WireKinds.TRACE_ENTER_SLOT:
                entered = True
        function["ops"] = rewritten
    return external_tables
