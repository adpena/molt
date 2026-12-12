"""Immutable callable body receipts across the source lowering boundary."""

from __future__ import annotations

from collections.abc import Callable, Iterator, Mapping
from dataclasses import dataclass, field, replace
from types import MappingProxyType
from typing import Any, Literal
from time import perf_counter_ns

import msgspec

from molt.compiler_analysis.python_signature import SignatureWire
from molt.compiler_analysis.python_source_keys import (
    PythonSourceKey,
    decode_python_source_key,
    python_source_contains,
)
from molt.frontend.module_publication import (
    FunctionAssemblyMetadata,
    operation_string_operands,
)

from molt.msgpack_framing import container_header

_OPS_DECODER = msgspec.msgpack.Decoder(list[dict[str, Any]])


def declaration_templates(
    record: msgspec.Raw,
) -> tuple[dict[str, Any], dict[str, Any], dict[str, Any]]:
    return _TEMPLATES.decode(record)


_TEMPLATES = msgspec.msgpack.Decoder(
    tuple[dict[str, Any], dict[str, Any], dict[str, Any]]
)


class DeclarationCall(msgspec.Struct, frozen=True, array_like=True):
    row: int
    call: PythonSourceKey
    read: PythonSourceKey
    binding: str
    positional: int | None
    templates: msgspec.Raw


class ReceiverField(msgspec.Struct, frozen=True, array_like=True):
    row: int
    constructor: PythonSourceKey | None
    attribute: str
    templates: msgspec.Raw


class SourceCapture(msgspec.Struct, frozen=True, array_like=True):
    read: PythonSourceKey
    alias: int
    uses: tuple[tuple[int, int], ...]


class _BoundEntry(msgspec.Struct, frozen=True):
    kind: Literal["trace_enter_slot"]
    s_value: str
    value: int


class SourceFrameTemplate(msgspec.Struct, frozen=True, array_like=True):
    entry_value: int
    positions: tuple[tuple[int, int, int, int], ...]
    kinds: frozenset[str]
    string_operands: tuple[tuple[int, str, int | None, str], ...]
    tail_len: int
    tail: msgspec.Raw
    aliases: msgspec.Raw
    end_lines: tuple[tuple[int, int | None], ...]

    def editable_source_ops(
        self, captures: tuple[SourceCapture, ...]
    ) -> list[dict[str, Any]]:
        """Restore the editable source form using an independent decode."""
        aliases = _OPS_DECODER.decode(self.aliases)
        if len(aliases) != len(captures):
            raise ValueError("source frame capture count mismatch")
        tail = _OPS_DECODER.decode(self.tail)
        original: list[dict[str, object]] = [
            {"kind": "trace_enter_slot", "value": self.entry_value}
        ]
        for op in tail:
            if op["kind"] == "frame_set_location":
                continue
            if "col_offset" in op:
                op["source_end_line"] = op["source_line"]
            original.append(op)
        # Capture indices and uses refer to the original source operation array.
        for site, alias in sorted(
            zip(captures, aliases, strict=True), key=lambda row: row[0].alias
        ):
            original.insert(site.alias, alias)
        for site, alias in zip(captures, aliases, strict=True):
            for row, operand in site.uses:
                operands = original[row]["args"]
                if not isinstance(operands, list):
                    raise ValueError("source capture use has no operand list")
                operands[operand] = alias["out"]
        for index, end_line in self.end_lines:
            if end_line is None:
                original[index].pop("source_end_line", None)
            else:
                original[index]["source_end_line"] = end_line
        return original

    def bind(self, symbol: str) -> msgspec.Raw:
        if not symbol or self.entry_value < 0 or self.tail_len < 1:
            raise ValueError("invalid source frame entry")
        header = container_header(self.tail_len, array=True)
        tail = memoryview(self.tail)
        if tail[: len(header)] != header:
            raise ValueError("invalid source frame operation count")
        entry = msgspec.msgpack.encode(
            _BoundEntry("trace_enter_slot", symbol, self.entry_value)
        )
        return msgspec.Raw(
            b"".join(
                (
                    container_header(self.tail_len + 1, array=True),
                    entry,
                    tail[len(header) :],
                )
            )
        )


class SourceInitializerStore(msgspec.Struct, frozen=True, forbid_unknown_fields=True):
    index: int
    name: str
    value: str
    source_line: int | None
    unconditional: bool
    producer: Mapping[str, object] | None


class SourceInitializerDeclaration(
    msgspec.Struct, frozen=True, forbid_unknown_fields=True
):
    signature: SignatureWire
    cellvars: tuple[str, ...]
    freevars: tuple[str, ...]
    owner: PythonSourceKey | None = None
    execution_kind: Literal["sync", "gen", "async", "asyncgen"] = "sync"
    vararg: str | None = None
    varkw: str | None = None

    def metadata(self, function: Mapping[str, Any]) -> FunctionAssemblyMetadata:
        from molt.frontend._types import _MOLT_CLOSURE_PARAM

        signature = self.signature
        positional = signature["positional"]
        keyword_only = signature["keyword_only"]
        posonly = signature["positional_only"]
        transport = function.get("params")
        if self.execution_kind == "sync":
            transport_params = [_MOLT_CLOSURE_PARAM] if self.freevars else []
            transport_params.extend(positional)
            if self.vararg is not None:
                transport_params.append(self.vararg)
            transport_params.extend(keyword_only)
            if self.varkw is not None:
                transport_params.append(self.varkw)
            valid_transport = transport == transport_params
        else:
            valid_transport = transport == ["self"]
        if (
            not valid_transport
            or bool(self.vararg) != signature["var_positional"]
            or bool(self.varkw) != signature["var_keyword"]
            or not 0 <= posonly <= len(positional)
        ):
            raise ValueError("module declaration lost its supported call shape")
        return {
            "source_callable_body": True,
            "callable_declaration": {
                "execution_kind": self.execution_kind,
                "positional_only": positional[:posonly],
                "positional_or_keyword": positional[posonly:],
                "keyword_only": keyword_only,
                "vararg": self.vararg,
                "varkw": self.varkw,
                "positional_default_count": signature["positional_defaults"],
                "keyword_defaults": signature["keyword_only_defaults"],
                "freevars": list(self.freevars),
                "cellvars": list(self.cellvars),
            },
        }


class SourceInitializerAssembly(
    msgspec.Struct, frozen=True, forbid_unknown_fields=True
):
    module_object_index: int
    stores: tuple[SourceInitializerStore, ...]
    declarations: dict[str, SourceInitializerDeclaration] = msgspec.field(
        default_factory=dict
    )


class SourceAssemblyFacts(msgspec.Struct, frozen=True, array_like=True):
    """Program facts over the exact bound operation array."""

    entry_value: int
    op_count: int
    kinds: tuple[str, ...]
    string_operands: tuple[tuple[int, str, int | None, str], ...]


class SourceModuleBodyFacts(SourceAssemblyFacts, frozen=True):
    """Executable body whose module-global slots were fixed by the Rust issuer."""


class SourceInitializerFacts(SourceModuleBodyFacts, frozen=True):
    initializer: SourceInitializerAssembly


class PublishedSourceFunction(dict[str, Any]):
    """A canonical function whose operation array can go straight to the backend.

    An ordinary operation read requests the editable representation. The
    executable record writer can consume the original array without that read.
    """

    def __init__(
        self,
        header: dict[str, Any],
        ops: msgspec.Raw | Callable[[], msgspec.Raw],
        facts: SourceAssemblyFacts,
    ):
        super().__init__(header, ops=ops)
        self.facts = facts
        self.decode_ns = 0

    def __iter__(self) -> Iterator[str]:
        # Mapping copies ask for editable values through __getitem__. This
        # keeps a copy made by an arbitrary program transform self-contained.
        return super().__iter__()

    def __getitem__(self, key: str, /) -> object:
        value = super().__getitem__(key)
        if key == "ops" and (isinstance(value, msgspec.Raw) or callable(value)):
            if callable(value):
                value = value()
            started = perf_counter_ns()
            value = _OPS_DECODER.decode(value)
            self.decode_ns += perf_counter_ns() - started
            self[key] = value
        return value

    def get(self, key: object, default: object = None, /) -> object:
        if isinstance(key, str) and key == "ops" and key in self:
            return self[key]
        return super().get(key, default)

    @property
    def opaque(self) -> bool:
        value = dict.__getitem__(self, "ops")
        return isinstance(value, msgspec.Raw) or callable(value)


def published_facts(function: Mapping[str, Any]) -> SourceAssemblyFacts | None:
    if isinstance(function, PublishedSourceFunction) and function.opaque:
        return function.facts
    return None


def published_initializer_facts(
    function: Mapping[str, Any],
) -> SourceInitializerAssembly | None:
    facts = published_facts(function)
    return facts.initializer if isinstance(facts, SourceInitializerFacts) else None


def may_contain_operations(
    function: Mapping[str, Any], kinds: set[str] | frozenset[str]
) -> bool:
    facts = published_facts(function)
    return facts is None or not kinds.isdisjoint(facts.kinds)


def string_operands(
    function: Mapping[str, Any],
) -> Iterator[tuple[int, str, int | None, str]]:
    if (facts := published_facts(function)) is not None:
        yield from facts.string_operands
        return
    yield from operation_string_operands(function)


class NestedBody(msgspec.Struct, frozen=True, array_like=True):
    frame: SourceFrameTemplate
    functions: tuple[dict[str, object], ...]
    declarations: dict[str, SourceInitializerDeclaration]
    slots: tuple[str, ...]


_NESTED_DECODER = msgspec.msgpack.Decoder(NestedBody)


@dataclass(frozen=True, slots=True)
class SourceCallableBody:
    parameters: tuple[str, ...]
    reads: tuple[PythonSourceKey, ...]
    _ops: msgspec.Raw | None = field(repr=False)
    locals: tuple[str, ...] = ()
    captures: tuple[SourceCapture, ...] = ()
    frame_without_optional_captures: SourceFrameTemplate | None = None

    nested: NestedBody | None = field(default=None, repr=False)
    live_frame: bool = False
    calls: tuple[DeclarationCall, ...] = ()
    fields: tuple[ReceiverField, ...] = ()
    _elided: tuple[SourceCapture, ...] = field(default=(), repr=False)

    def bind_captures(self, required: set[PythonSourceKey]) -> SourceCallableBody:
        elided = tuple(site for site in self.captures if site.read not in required)
        return replace(self, _elided=elided) if elided else self

    def direct_frame(self) -> SourceFrameTemplate | None:
        if len(self._elided) == len(self.captures):
            return self.frame_without_optional_captures
        return None

    def source_ops(self) -> list[dict[str, Any]]:
        """Resolve lexical uses without changing Rust's relocation indices."""
        if self.nested is not None:
            raise ValueError("nested code requires its published frame locations")
        if self._ops is not None:
            ops = _OPS_DECODER.decode(self._ops)
        elif self.frame_without_optional_captures is not None:
            ops = self.frame_without_optional_captures.editable_source_ops(
                self.captures
            )
        else:
            raise ValueError("source callable body has no operation record")
        if (
            not ops
            or ops[0].get("kind") != "trace_enter_slot"
            or type(ops[0].get("value")) is not int
            or set(ops[0]) != {"kind", "value"}
        ):
            raise ValueError("source callable body lost its trace entry relocation")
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
        return ops

    def bind_rows(
        self, ops: list[dict[str, Any]], bindings: Mapping[int, list[dict[str, Any]]]
    ) -> SourceCallableBody:
        """Apply sparse declaration relocations before sealing frame locations."""
        if not bindings:
            return self
        elided = {site.alias for site in self._elided}
        # The Rust templates name the original captured operands. Apply
        # the same alias choices as on the generic row before splicing.
        forwarded = {ops[i]["out"]: ops[i]["args"][0] for i in elided}
        bound: list[Mapping[str, object]] = []
        remaining = set(bindings)
        for row, op in enumerate(ops):
            if row in elided:
                continue
            if row not in remaining:
                bound.append(op)
                continue
            remaining.remove(row)
            parts = bindings[row]
            if (
                not parts
                or row + 1 >= len(ops)
                or ops[row + 1]["kind"] != "check_exception"
            ):
                raise ValueError("source relocation lost its exception edge")
            for part in parts:
                if forwarded and "args" in part:
                    part["args"] = [forwarded.get(arg, arg) for arg in part["args"]]
                for key in (
                    "source_line",
                    "source_end_line",
                    "col_offset",
                    "end_col_offset",
                ):
                    if key in op:
                        part[key] = op[key]
                if part is not parts[0] and parts[0]["kind"] == "object_new_bound":
                    bound.append(ops[row + 1].copy())
                bound.append(part)
        if remaining:
            raise ValueError("source relocation is outside the operation array")
        return replace(
            self,
            _ops=msgspec.Raw(msgspec.msgpack.encode(bound)),
            captures=(),
            _elided=(),
            frame_without_optional_captures=None,
            fields=(),
            calls=(),
        )

    def materialize_ops(self, symbol: str) -> list[dict[str, Any]]:
        """Bind the declaration's code-owner symbol at the operation boundary."""
        if not symbol:
            raise ValueError("source callable body requires a code owner")
        ops = self.source_ops()
        ops[0]["s_value"] = symbol
        if not self._elided:
            return ops
        elided = {site.alias for site in self._elided}
        return [op for index, op in enumerate(ops) if index not in elided]


@dataclass(frozen=True, slots=True)
class SourceCallableBodies(Mapping[PythonSourceKey, SourceCallableBody]):
    _bodies: Mapping[PythonSourceKey, SourceCallableBody]
    tuples: Mapping[PythonSourceKey, int] = field(default_factory=dict)

    def __post_init__(self) -> None:
        object.__setattr__(self, "_bodies", MappingProxyType(dict(self._bodies)))
        object.__setattr__(self, "tuples", MappingProxyType(dict(self.tuples)))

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
    ops: msgspec.Raw
    locals: tuple[str, ...] = ()
    captures: tuple[SourceCapture, ...] = ()
    frame_without_optional_captures: SourceFrameTemplate | None = None
    nested: bytes | None = None
    calls: tuple[DeclarationCall, ...] = ()
    fields: tuple[ReceiverField, ...] = ()


class _ModuleRecord(msgspec.Struct, frozen=True, array_like=True):
    source_key: str
    target_minor: int
    live_frame: bool
    bodies: tuple[_CallableRecord, ...]
    tuples: tuple[tuple[PythonSourceKey, int], ...]


_RECORD_DECODER = msgspec.msgpack.Decoder(_ModuleRecord)
_ENCODED_NONE = msgspec.msgpack.encode(None)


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
        # Raw retains the published array or its nil marker without decoding
        # either. A Raw | None field cannot admit the raw array in msgspec.
        editable_ops = None if memoryview(row.ops) == _ENCODED_NONE else row.ops
        nested = _NESTED_DECODER.decode(row.nested) if row.nested is not None else None
        if (
            sum(
                part is not None
                for part in (editable_ops, row.frame_without_optional_captures, nested)
            )
            != 1
            or nested is not None
            and (row.captures or row.calls or row.fields or not nested.slots)
            or any(
                site.row <= 0
                or not site.binding
                or site.positional is not None
                and site.positional < 0
                or site.read[-1] != "Name"
                or site.call[-1] != "Call"
                or not python_source_contains(owner, site.call)
                or not python_source_contains(site.call, site.read)
                for site in row.calls
            )
            or any(
                site.row <= 0
                or not site.attribute
                or site.constructor is not None
                and (
                    site.constructor[-1] != "Call"
                    or not python_source_contains(owner, site.constructor)
                )
                for site in row.fields
            )
            or owner[-1] not in {"FunctionDef", "Lambda"}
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
            editable_ops,
            row.locals,
            row.captures,
            nested.frame if nested is not None else row.frame_without_optional_captures,
            nested,
            live_frame=record.live_frame,
            calls=row.calls,
            fields=row.fields,
        )
        previous = owner
    tuples: dict[PythonSourceKey, int] = {}
    for key, slot in record.tuples:
        owner = decode_python_source_key(key)
        if (
            owner[0] == 0
            or owner in tuples
            or not 0 <= slot < len(record.tuples)
            or owner[-1]
            not in {"Tuple", "ImportFrom", "FunctionDef", "AsyncFunctionDef", "Lambda"}
        ):
            raise ValueError("invalid shared tuple identity")
        tuples[owner] = slot
    return SourceCallableBodies(bodies, tuples)
