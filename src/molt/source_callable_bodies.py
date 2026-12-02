"""Immutable callable body receipts across the source lowering boundary."""

from __future__ import annotations

from collections.abc import Iterator, Mapping
from dataclasses import dataclass, field, replace
from types import MappingProxyType
from typing import Any

import msgspec

from molt.compiler_analysis.python_source_keys import (
    PythonSourceKey,
    decode_python_source_key,
    python_source_contains,
)

_OPS_DECODER = msgspec.msgpack.Decoder(list[dict[str, Any]])


class SourceCapture(msgspec.Struct, frozen=True, array_like=True):
    read: PythonSourceKey
    alias: int
    uses: tuple[tuple[int, int], ...]


@dataclass(frozen=True, slots=True)
class SourceCallableBody:
    parameters: tuple[str, ...]
    reads: tuple[PythonSourceKey, ...]
    dynamic_receivers: tuple[int, ...]
    max_call_stack: int
    _ops: msgspec.Raw = field(repr=False)
    locals: tuple[str, ...] = ()
    captures: tuple[SourceCapture, ...] = ()

    _elided: tuple[SourceCapture, ...] = field(default=(), repr=False)

    def bind_captures(self, required: set[PythonSourceKey]) -> SourceCallableBody:
        elided = tuple(site for site in self.captures if site.read not in required)
        return replace(self, _elided=elided) if elided else self

    def materialize_ops(self, symbol: str) -> list[dict[str, Any]]:
        """Bind the declaration's code-owner symbol at the operation boundary."""
        ops = _OPS_DECODER.decode(self._ops)
        if (
            not symbol
            or not ops
            or ops[0].get("kind") != "trace_enter_slot"
            or type(ops[0].get("value")) is not int
            or set(ops[0]) != {"kind", "value"}
        ):
            raise ValueError("source callable body lost its trace entry relocation")
        ops[0]["s_value"] = symbol
        if not self._elided:
            return ops
        for site in self._elided:
            alias = ops[site.alias]
            if alias["kind"] != "binding_alias" or len(alias["args"]) != 1:
                raise ValueError("invalid lexical capture operation")
            for row, operand in site.uses:
                args = ops[row]["args"]
                if args[operand] != alias["out"]:
                    raise ValueError("invalid lexical capture operand")
                args[operand] = alias["args"][0]
        elided = {site.alias for site in self._elided}
        return [op for index, op in enumerate(ops) if index not in elided]


@dataclass(frozen=True, slots=True)
class SourceCallableBodies(Mapping[PythonSourceKey, SourceCallableBody]):
    _bodies: Mapping[PythonSourceKey, SourceCallableBody]

    def __post_init__(self) -> None:
        object.__setattr__(self, "_bodies", MappingProxyType(dict(self._bodies)))

    def __getitem__(self, key: PythonSourceKey) -> SourceCallableBody:
        return self._bodies[key]

    def __iter__(self) -> Iterator[PythonSourceKey]:
        return iter(self._bodies)

    def __len__(self) -> int:
        return len(self._bodies)


class _CallableRecord(msgspec.Struct, frozen=True, array_like=True):
    owner: PythonSourceKey
    parameters: tuple[str, ...]
    reads: tuple[PythonSourceKey, ...]
    dynamic_receivers: tuple[int, ...]
    max_call_stack: int
    ops: msgspec.Raw
    locals: tuple[str, ...] = ()
    captures: tuple[SourceCapture, ...] = ()


class _ModuleRecord(msgspec.Struct, frozen=True, array_like=True):
    source_key: str
    target_minor: int
    bodies: tuple[_CallableRecord, ...]


_RECORD_DECODER = msgspec.msgpack.Decoder(_ModuleRecord)


def decode_source_callable_record(
    encoded: bytes,
    *,
    source_key: str,
    target_minor: int,
) -> SourceCallableBodies:
    """Admit the source and target before exposing any lazy body."""
    record = _RECORD_DECODER.decode(encoded)
    if (record.source_key, record.target_minor) != (source_key, target_minor):
        raise ValueError("source callable record names another generation")
    bodies: dict[PythonSourceKey, SourceCallableBody] = {}
    previous: PythonSourceKey | None = None
    for row in record.bodies:
        owner = decode_python_source_key(row.owner)
        if (
            owner[-1] not in {"FunctionDef", "Lambda"}
            or owner[0] == 0
            or (previous is not None and previous >= owner)
            or len(set(row.parameters + row.locals))
            != len(row.parameters) + len(row.locals)
            or not {site.read for site in row.captures}.issubset(row.reads)
            or any(
                site.alias <= 0
                or any(use <= site.alias or arg < 0 for use, arg in site.uses)
                for site in row.captures
            )
            or row.max_call_stack < 0
            or tuple(sorted(set(row.dynamic_receivers))) != row.dynamic_receivers
            or any(
                not 0 <= slot < len(row.parameters) for slot in row.dynamic_receivers
            )
            or any(
                not python_source_contains(owner, decode_python_source_key(read))
                or read[-1] != "Name"
                for read in row.reads
            )
        ):
            raise ValueError("invalid source callable receipt")
        bodies[owner] = SourceCallableBody(
            row.parameters,
            row.reads,
            row.dynamic_receivers,
            row.max_call_stack,
            row.ops,
            row.locals,
            row.captures,
        )
        previous = owner
    return SourceCallableBodies(bodies)
