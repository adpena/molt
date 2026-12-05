"""The native launcher's handoff to the compiler process (HF-250).

After a build-record miss the launcher (``runtime/molt-launcher``) execs Python
with ``MOLT_BUILD_RECORD_HANDOFF``: the hex of a MessagePack
``build_record_schema_generated.Handoff`` naming the request's key, the record
path and why the record missed. After its stdlib-only host check,
``molt.cli.__main__`` consumes it through the CLI environment owner before
compiler imports or child creation, so no child receives it (invariant I7).
This module holds the consumed value for the build.
"""

from __future__ import annotations

from enum import Enum
import os
from pathlib import Path
from typing import TYPE_CHECKING

if TYPE_CHECKING:
    from molt.build_record_schema_generated import Handoff

HANDOFF_VARIABLE = "MOLT_BUILD_RECORD_HANDOFF"
PUBLICATION_VARIABLE = "MOLT_BUILD_RECORD_PUBLICATION"
NATIVE_RUN_CHANNEL_VARIABLE = "MOLT_NATIVE_RUN_CHANNEL"


class HandoffRejection(Enum):
    MALFORMED = "the launcher handoff is malformed"
    FOREIGN_SCHEMA = "the launcher and Python use different build-record schemas"


_HANDOFF: Handoff | HandoffRejection | None = None
_TAKEN = False
_RUN_CHANNEL: int | None = None
_PUBLICATION: Path | None = None


def take_native_run_channel() -> int | None:
    global _RUN_CHANNEL
    channel, _RUN_CHANNEL = _RUN_CHANNEL, None
    return channel


def publication_destination() -> Path | None:
    return _PUBLICATION


def has_native_run_channel() -> bool:
    return _RUN_CHANNEL is not None


def accept(
    raw: str | None, publication: str | None = None, channel: str | None = None
) -> None:
    """Accept the consumed launcher value once; a later call leaves it alone.

    A malformed or foreign-schema handoff retains its refusal so a verbose
    build can name why it ran without a record.
    """
    global _HANDOFF, _TAKEN, _RUN_CHANNEL, _PUBLICATION
    if _TAKEN:
        return
    _TAKEN = True
    destination = Path(publication or "")
    _PUBLICATION = destination if destination.is_absolute() else None
    if channel and channel.isdecimal() and (descriptor := int(channel)) >= 3:
        try:
            os.set_inheritable(descriptor, False)
            _RUN_CHANNEL = descriptor
        except OSError:
            pass
    if not raw:
        return
    import msgspec

    from molt import build_record_schema_generated as schema

    try:
        handoff = msgspec.msgpack.decode(bytes.fromhex(raw), type=schema.Handoff)
    except (ValueError, msgspec.DecodeError):
        _HANDOFF = HandoffRejection.MALFORMED
        return
    _HANDOFF = (
        handoff
        if handoff.schema_digest == schema.SCHEMA_DIGEST
        else HandoffRejection.FOREIGN_SCHEMA
    )


def current() -> Handoff | HandoffRejection | None:
    """The accepted handoff or its refusal, if the launcher sent one."""
    return _HANDOFF
