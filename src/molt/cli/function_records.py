"""Pure function bytes and their persisted digest, independent of rich metadata.

The frontend owns the recursive executable value domain. This codec neither
normalizes executable values nor visits them through the rich metadata codec.
A module header is opaque bytes so its source/context can be admitted before
any function body is materialized. Raw views belong to that short-lived reader;
the ordinary digest seed retains the function and its digest. Rust-owned whole
functions can retain their encoded body through final assembly.
"""

from __future__ import annotations

from collections.abc import Callable, Collection, Sequence
from dataclasses import dataclass
import hashlib
from typing import Any, Generic, TypeVar

import msgspec

from molt.cli.chain_control import ChainControl
from molt.source_callable_bodies import (
    PublishedSourceFunction,
    SourceAssemblyFacts,
    SourceModuleBodyFacts,
)


_FUNCTION_DIGEST_DOMAIN = b"molt.function-body.msgpack.v1\0"
_ENCODER = msgspec.msgpack.Encoder(order="sorted")


@dataclass(frozen=True, slots=True)
class FunctionDigestSeed:
    function: dict[str, Any]
    digest: bytes
    # The init chain's control facts of a module body function
    # (``chain_control``), computed once when its record is written.
    control: ChainControl | None = None


@dataclass(frozen=True, slots=True, kw_only=True)
class FunctionWireSeed(FunctionDigestSeed):
    """Exact wire bytes, or the same producer on demand when it holds the body."""

    encoded: bytes | Callable[[], bytes]


class _FunctionRecord(
    msgspec.Struct, frozen=True, array_like=True, forbid_unknown_fields=True
):
    body: bytes
    digest: bytes
    control: ChainControl | None


class _PublishedRecord(_FunctionRecord, frozen=True):
    facts: tuple[SourceModuleBodyFacts, bytes] | msgspec.UnsetType = msgspec.UNSET


def _facts_digest(body_digest: bytes, facts: SourceAssemblyFacts) -> bytes:
    """Bind the sparse assembly observations to the executable they describe."""
    return hashlib.sha256(
        b"molt.source-assembly-facts.v2\0" + body_digest + _ENCODER.encode(facts)
    ).digest()


_Record = TypeVar("_Record")


class LoweringRecord(
    msgspec.Struct,
    Generic[_Record],
    frozen=True,
    array_like=True,
    forbid_unknown_fields=True,
    tag="molt.lowering-record.v2",
):
    metadata: bytes
    functions: tuple[_Record, ...]


_VIEW_DECODER = msgspec.msgpack.Decoder(LoweringRecord[msgspec.Raw])
_RECORD_DECODER = msgspec.msgpack.Decoder(_PublishedRecord)
_FIELDS_DECODER = msgspec.msgpack.Decoder(dict[str, msgspec.Raw])
_BODY_DECODER = msgspec.msgpack.Decoder(dict[str, Any])


def published_operations(encoded: bytes) -> msgspec.Raw:
    """The original operations without opening their elements."""
    ops = _FIELDS_DECODER.decode(encoded).get("ops")
    if ops is None:
        raise ValueError("published source function has no operations")
    return ops


def read_published_function(
    encoded: bytes, facts: SourceAssemblyFacts
) -> PublishedSourceFunction:
    """Read the function header and retain its original operations as wire bytes."""
    fields = _FIELDS_DECODER.decode(encoded)
    ops = fields.pop("ops", None)
    if ops is None:
        raise ValueError("published source function has no operations")
    header = {key: msgspec.msgpack.decode(value) for key, value in fields.items()}
    return PublishedSourceFunction(header, ops, facts)


def source_wire_owners(metadata: object) -> frozenset[str]:
    """Names whose producer supplied an ordinary whole callable body."""
    if not isinstance(metadata, dict):
        return frozenset()
    return frozenset(
        name
        for name, row in metadata.items()
        if isinstance(name, str)
        and isinstance(row, dict)
        and row.get("source_callable_body") is True
    )


def encode_function_body(function: dict[str, Any]) -> bytes:
    """Encode an already-admitted pure function deterministically once."""
    if not isinstance(function, dict) or any(
        not isinstance(key, str) for key in function
    ):
        raise TypeError("function record requires a string-keyed function dict")
    return _ENCODER.encode(function)


def function_body_digest(encoded: bytes | msgspec.Raw) -> bytes:
    """Hash the exact encoded body in its own explicit codec domain."""
    digest = hashlib.sha256(_FUNCTION_DIGEST_DOMAIN)
    digest.update(encoded)
    return digest.digest()


def encode_lowering_record(
    metadata: bytes,
    functions: Sequence[dict[str, Any]],
    controls: Sequence[ChainControl | None] | None = None,
    *,
    wire_owners: Collection[str] = (),
) -> tuple[bytes, tuple[FunctionDigestSeed, ...]]:
    """``controls`` aligns with ``functions``: each function's carried control
    facts, or None (``chain_control.body_function_controls``)."""
    if not isinstance(metadata, bytes):
        raise TypeError("lowering metadata must be encoded bytes")
    if controls is not None and len(controls) != len(functions):
        raise ValueError("control facts must align with the record's functions")
    records: list[_FunctionRecord] = []
    seeds: list[FunctionDigestSeed] = []
    for index, function in enumerate(functions):
        body = encode_function_body(function)
        digest = function_body_digest(body)
        control = controls[index] if controls is not None else None
        if isinstance(function, PublishedSourceFunction) and function.opaque:
            if not isinstance(function.facts, SourceModuleBodyFacts):
                raise ValueError("published lowering lacks registry slot bindings")
            records.append(
                _PublishedRecord(
                    body,
                    digest,
                    control,
                    (function.facts, _facts_digest(digest, function.facts)),
                )
            )
        else:
            records.append(_FunctionRecord(body, digest, control))
        if function.get("name") in wire_owners:
            seeds.append(FunctionWireSeed(function, digest, control, encoded=body))
        else:
            seeds.append(FunctionDigestSeed(function, digest, control))
    return _ENCODER.encode(LoweringRecord(metadata, tuple(records))), tuple(seeds)


def decode_lowering_record(encoded: bytes) -> LoweringRecord[msgspec.Raw]:
    """Decode only the frame/header; the caller admits metadata before bodies."""
    try:
        return _VIEW_DECODER.decode(encoded)
    except msgspec.DecodeError as error:
        raise ValueError(f"invalid lowering record: {error}") from error


def decode_function_records(
    view: LoweringRecord[msgspec.Raw],
    *,
    wire_owners: Collection[str] = (),
) -> tuple[list[dict[str, Any]], tuple[FunctionDigestSeed, ...]]:
    """Admit the body digest before decoding its header or operations."""
    functions: list[dict[str, Any]] = []
    seeds: list[FunctionDigestSeed] = []
    try:
        for raw in view.functions:
            record = _RECORD_DECODER.decode(raw)
            if (
                len(record.digest) != 32
                or function_body_digest(record.body) != record.digest
            ):
                raise ValueError("function record digest mismatch")
            if record.facts is msgspec.UNSET:
                function = _BODY_DECODER.decode(record.body)
            else:
                facts, expected = record.facts
                if _facts_digest(record.digest, facts) != expected:
                    raise ValueError("source assembly facts digest mismatch")
                function = read_published_function(record.body, facts)
                if function.get("name") not in wire_owners:
                    raise ValueError("published source function has no module owner")
            if record.control is not None and record.control.op_count != len(
                function.get("ops", ())
            ):
                raise ValueError("function control facts do not describe its body")
            functions.append(function)
            if function.get("name") in wire_owners:
                seeds.append(
                    FunctionWireSeed(
                        function, record.digest, record.control, encoded=record.body
                    )
                )
            else:
                seeds.append(
                    FunctionDigestSeed(function, record.digest, record.control)
                )
    except msgspec.DecodeError as error:
        raise ValueError(f"invalid function record: {error}") from error
    return functions, tuple(seeds)
