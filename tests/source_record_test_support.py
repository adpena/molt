"""Inspect and damage stored per-source records in the shared SQLite store."""

from __future__ import annotations

import hashlib
import sqlite3
from contextlib import closing
from typing import Any, cast

import msgspec

from molt.cli.function_records import (
    decode_function_records,
    decode_lowering_record,
    encode_lowering_record,
)
from molt.cli.source_record_store import (
    RecordKind,
    SourceRecordStore,
    shared_source_records,
)

from molt.exact_json import decode_frontend_payload, encode_frontend_payload


def _saved_store() -> SourceRecordStore:
    """The shared store after this process's queued records are saved.

    Inside a frontend operation a put is queued; the database holds it only
    after a save, so raw inspection saves first.
    """
    store = shared_source_records()
    store.save_pending(final=True)
    return store


def source_records(kind: RecordKind) -> dict[str, dict[str, Any]]:
    """Every stored ``kind`` record in the caller's isolated shared cache."""
    path = _saved_store().path
    if not path.exists():
        return {}
    with closing(sqlite3.connect(path)) as connection:
        rows = connection.execute(
            "SELECT key, payload FROM records WHERE kind = ?", (kind,)
        ).fetchall()
    result = {}
    for key, payload in rows:
        if kind == "module-lowering":
            frame = decode_lowering_record(payload)
            value = cast(dict[str, Any], decode_frontend_payload(frame.metadata))
            functions, _seeds = decode_function_records(frame)
            value["result"]["functions"] = functions
        else:
            size = hashlib.sha256().digest_size
            body = payload[size:]
            assert hashlib.sha256(body).digest() == payload[:size]
            value = msgspec.msgpack.decode(body, type=dict[str, Any])
        result[key] = value
    return result


def replace_source_record(kind: RecordKind, key: str, payload: dict[str, Any]) -> None:
    """Replace one record through its producer, preserving its generation."""
    store = _saved_store()
    with closing(sqlite3.connect(store.path)) as connection:
        row = connection.execute(
            "SELECT generation FROM records WHERE kind = ? AND key = ?", (kind, key)
        ).fetchone()
    assert row is not None, f"no stored {kind} record {key}"
    if kind == "module-lowering":
        result = payload["result"]
        metadata = {
            **payload,
            "result": {
                name: value for name, value in result.items() if name != "functions"
            },
        }
        encoded, _seeds = encode_lowering_record(
            encode_frontend_payload(metadata), result["functions"]
        )
    else:
        # Exercise semantic admission independently of storage integrity.
        body = msgspec.msgpack.encode(payload)
        encoded = hashlib.sha256(body).digest() + body
    assert store.put(kind, key, encoded, generation=row[0])


def delete_source_record(kind: RecordKind, key: str) -> None:
    """Remove one stored record, as an evicted or never-published one."""
    with (
        closing(sqlite3.connect(_saved_store().path)) as connection,
        connection,
    ):
        deleted = connection.execute(
            "DELETE FROM records WHERE kind = ? AND key = ?", (kind, key)
        ).rowcount
    assert deleted == 1, f"no stored {kind} record {key}"
