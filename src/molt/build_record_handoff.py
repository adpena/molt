"""The native launcher's handoff to the compiler process (HF-250).

After a build-record miss the launcher (``runtime/molt-launcher``) execs Python
with ``MOLT_BUILD_RECORD_HANDOFF``: the hex of a MessagePack
``build_record_schema_generated.Handoff`` naming the request's key, the record
path and why the record missed. The first statement of ``molt.cli.__main__``
takes it from the environment, before any process can start, so no other
process ever receives it (invariant I7); this module holds it for the build.
"""

from __future__ import annotations

from collections.abc import MutableMapping
from enum import Enum
from typing import TYPE_CHECKING

if TYPE_CHECKING:
    from molt.build_record_schema_generated import Handoff

HANDOFF_VARIABLE = "MOLT_BUILD_RECORD_HANDOFF"


class HandoffRejection(Enum):
    MALFORMED = "the launcher handoff is malformed"
    FOREIGN_SCHEMA = "the launcher and Python use different build-record schemas"


_HANDOFF: Handoff | HandoffRejection | None = None
_TAKEN = False


def take(environ: MutableMapping[str, str]) -> None:
    """Pop the handoff once; a later call only removes the variable again.

    A malformed or foreign-schema handoff retains its refusal so a verbose
    build can name why it ran without a record.
    """
    global _HANDOFF, _TAKEN
    raw = environ.pop(HANDOFF_VARIABLE, None)
    if _TAKEN:
        return
    _TAKEN = True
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
