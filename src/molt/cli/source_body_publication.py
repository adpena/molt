"""Admit binary companions of existing syntax records on cold lowering only."""

from __future__ import annotations

import contextlib
import hashlib
import re
from dataclasses import dataclass
from pathlib import Path

import msgspec

from molt.backend_protocol_generated import StoredSourceBody
from molt.cli.module_source import _ModuleSourceLease
from molt.file_publication import PublicationDurability, atomic_write_bytes
from molt.source_callable_bodies import (
    SourceCallableBodies,
    decode_source_callable_record,
)

_DIGEST = re.compile(r"[0-9a-f]{64}")


class SourceBodyPublicationError(ValueError):
    """An advertised callable companion could not be admitted."""


@dataclass(frozen=True, slots=True)
class SourceBodyPublication:
    store: Path
    producer_fingerprint: str
    record: StoredSourceBody
    source_sha256: str
    source_path: Path

    def read(
        self,
        source: _ModuleSourceLease,
        target_minor: int,
    ) -> SourceCallableBodies:
        if (
            source.source_sha256 != self.source_sha256
            or source.path != self.source_path
            or _DIGEST.fullmatch(self.record.digest) is None
            or self.record.size <= 0
        ):
            raise SourceBodyPublicationError("invalid advertised source-body identity")
        digest = self.record.digest
        path = self.store / "callable-bodies" / digest[:2] / f"{digest}.msgpack"
        try:
            with path.open("rb") as lease:
                encoded = lease.read(self.record.size + 1)
            if (
                len(encoded) != self.record.size
                or hashlib.sha256(encoded).hexdigest() != digest
            ):
                raise ValueError(
                    "source-body bytes differ from advertised digest or size"
                )
            return decode_source_callable_record(
                encoded, source_key=self.record.source_key, target_minor=target_minor
            )
        except (OSError, ValueError, OverflowError, msgspec.DecodeError) as error:
            # An immutable digest can be regenerated without removing a fact
            # or racing another writer's replacement of the published bytes.
            with contextlib.suppress(OSError):
                atomic_write_bytes(
                    path.with_suffix(".repair"),
                    b"",
                    durability=PublicationDurability.RECONSTRUCTIBLE,
                    purpose="source-body-repair",
                )
            raise SourceBodyPublicationError(str(error)) from error
