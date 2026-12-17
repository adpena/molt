"""Content-addressed backend IR leases (backend daemon protocol 5, HF-516).

A lease is one MessagePack map with lexically sorted keys: the program header
(``code_slots``, ``module_registry``, ``profile``), ``function_digests`` (one
``bin`` of 32-byte body digests in program order) and ``function_bodies`` (one
``bin`` per shipped body, its exact sorted MessagePack bytes). The receiver
hashes each body, so a body can only fill the slot its own bytes name. A daemon
already holds most bodies; the CLI ships the ones it reports missing. One-shot
backends, the fact graph and the JIT image receive every body. The Rust reader
is ``runtime/molt-ir/src/addressed_program.rs``.
"""

from __future__ import annotations

from collections.abc import Collection, Mapping, Sequence
from dataclasses import dataclass
from pathlib import Path
from typing import TYPE_CHECKING, Any, Protocol

import msgspec

from molt.msgpack_framing import container_header

if TYPE_CHECKING:
    from molt.backend_protocol import BackendAddressedProgramInput
    from molt.cli.cache_keys import FunctionDigests

# The header fields the backend admits; the lease carries no other key.
_LEASE_HEADER_KEYS = ("code_slots", "module_catalog", "module_registry", "profile")


def _bin_header(length: int) -> bytes:
    """MessagePack bin 8/16/32 framing."""
    if length < 1 << 8:
        return bytes([0xC4, length])
    if length < 1 << 16:
        return b"\xc5" + length.to_bytes(2, "big")
    return b"\xc6" + length.to_bytes(4, "big")


class ByteSink(Protocol):
    """Anything the transport can stream encoded bytes into."""

    def write(self, data: bytes, /) -> object: ...


@dataclass(frozen=True, slots=True)
class BackendIrLease:
    """The path and expected content of one completed IR lease."""

    path: Path
    expected_input: BackendAddressedProgramInput | None = None


class BackendIrProgram:
    """One backend IR program: its header and each function's body digest.

    The digests come from the one ``FunctionDigests`` owner, so seeded bodies
    cost no encode. They are read on the first transport use, so a build that
    hits an artifact cache reads none. The functions must stay unchanged while
    this exists.
    """

    __slots__ = ("_digests", "_function_digests", "_ir")

    def __init__(self, ir: Mapping[str, Any], function_digests: FunctionDigests):
        self._ir: Mapping[str, object] | None = ir
        self._function_digests = function_digests
        self._digests: tuple[bytes, ...] | None = None

    @property
    def _functions(self) -> list[dict[str, Any]]:
        if self._ir is None:
            raise RuntimeError("complete IR lease already owns the bodies")
        functions = self._ir.get("functions")
        if not isinstance(functions, list):
            raise TypeError("backend IR requires a functions list")
        return functions

    @property
    def digests(self) -> tuple[bytes, ...]:
        """Each function's body digest, in program order."""
        if self._digests is None:
            digest = self._function_digests.digest
            self._digests = tuple(digest(function) for function in self._functions)
        return self._digests

    def __len__(self) -> int:
        return len(self.digests)

    def digest_hex(self) -> str:
        """The program's digests as one lowercase hex string, in order."""
        return b"".join(self.digests).hex()

    def release_serialized_bodies(self) -> None:
        """Transfer the owning body list to an already published complete lease.

        Callers that can still send more bodies must keep the list. The
        digest vector survives publication to validate the reply.
        """
        assert self._digests is not None
        self._functions.clear()
        self._ir = None
        self._function_digests.release_bodies()

    def positions_to_ship_for_link(self) -> tuple[int, ...] | None:
        functions = self._functions
        positions = tuple(
            index
            for index, function in enumerate(functions)
            if not self._function_digests.resident(function)
        )
        return positions if len(positions) != len(functions) else None

    def write(self, handle: ByteSink, shipped: Collection[int] | None = None) -> None:
        """Stream the lease, shipping the bodies at ``shipped`` (every body when None).

        At most one encoded body is resident at a time.
        """
        positions: Sequence[int] = (
            range(len(self.digests)) if shipped is None else sorted(set(shipped))
        )
        if positions and not 0 <= positions[0] <= positions[-1] < len(self.digests):
            raise ValueError("shipped function position outside the program")
        encode = msgspec.msgpack.Encoder(order="sorted").encode
        ir = self._ir
        if ir is None:
            raise RuntimeError("complete IR lease already owns the bodies")
        functions = self._functions
        header = sorted((key, ir[key]) for key in _LEASE_HEADER_KEYS if key in ir)
        handle.write(container_header(len(header) + 2, array=False))
        fields = [
            *header,
            ("function_bodies", None),
            ("function_digests", None),
        ]
        # Admit registry storage before opening any shipped function body.
        for key, value in sorted(
            fields, key=lambda field: (field[0] != "module_catalog", field[0])
        ):
            handle.write(encode(key))
            if key == "function_bodies":
                handle.write(container_header(len(positions), array=True))
                for position in positions:
                    body = self._function_digests.encoded_body(functions[position])
                    handle.write(_bin_header(len(body)))
                    handle.write(body)
            elif key == "function_digests":
                digests = b"".join(self.digests)
                handle.write(_bin_header(len(digests)))
                handle.write(digests)
            else:
                handle.write(encode(value))


def empty_program_lease() -> bytes:
    """The complete lease of a program with no functions, from the same writer
    the CLI uses for every program."""
    from io import BytesIO

    from molt.cli.cache_keys import FunctionDigests

    lease = BytesIO()
    BackendIrProgram({"functions": []}, FunctionDigests()).write(lease)
    return lease.getvalue()
