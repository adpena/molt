from __future__ import annotations

import hashlib
from contextlib import closing
import sqlite3
from pathlib import Path

import msgspec
import pytest

import molt.cli as cli
from molt.cli import module_graph
from molt.cli import module_graph_cache
from molt.stdlib_intrinsic_policy import StdlibModuleIntrinsicFacts

pytestmark = pytest.mark.usefixtures("host_syntax_facts")

_MODULE_GRAPH_CACHE_NAMES = (
    "_IMPORT_SCAN_CACHE_SCHEMA_VERSION",
    "_import_scan_cache_key",
    "_read_persisted_import_scan_record",
    "_write_persisted_import_scan",
)


def test_persisted_whole_graph_authority_is_removed() -> None:
    for name in (
        *_MODULE_GRAPH_CACHE_NAMES,
        "_MODULE_GRAPH_CACHE_SCHEMA_VERSION",
        "_PersistedModuleGraphState",
        "_PersistedImportScan",
        "_module_graph_cache_key",
        "_module_graph_cache_path",
        "_module_graph_policy_digest",
        "_read_persisted_module_graph",
        "_write_persisted_module_graph",
    ):
        for owner in (module_graph_cache, module_graph, cli):
            assert not hasattr(owner, name)


@pytest.mark.parametrize(
    "payload",
    [
        msgspec.msgpack.encode({"value": "é", "numbers": [1, 2]}),
        msgspec.msgpack.encode({}),
        msgspec.msgpack.encode([1, 2]),
        msgspec.msgpack.encode("scalar"),
        msgspec.msgpack.encode(None),
        b"\x81",
        b"\xc1",
        b"\x91" * 2000 + b"\xc0",
        None,
        ("record", "source_key", "f" * 64),
        ("facts", "reason", None),
        ("facts", "names", ["unexpected"]),
        ("facts", "intrinsics", None),
        ("intrinsics", "facade", []),
        ("source", "line", -1),
        ("source", "col", -1),
        ("source", "end_line", -1),
        ("source", "end_col", -1),
        ("request", "level", -1),
        ("plan", "errors", ["not-an-import-error"]),
        ("owner_plan", "modules", ["other"]),
    ],
)
def test_inventory_rejects_untyped_and_malformed_records(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    payload: bytes | tuple[str, str, object] | None,
) -> None:
    from molt.cli.source_record_store import SourceRecordStore
    from molt.target_python import _DEFAULT_TARGET_PYTHON_VERSION

    store = SourceRecordStore(tmp_path)
    monkeypatch.setattr(module_graph_cache, "shared_source_records", lambda: store)
    monkeypatch.setattr(
        module_graph_cache, "_frontend_semantic_tooling_fingerprint", lambda: "g"
    )
    source = tmp_path / "owner.py"
    source.write_text("import café\n", encoding="utf-8")
    counts = {}

    def read() -> StdlibModuleIntrinsicFacts:
        return module_graph_cache._stdlib_intrinsic_source_facts(
            "owner",
            source,
            target_python=_DEFAULT_TARGET_PYTHON_VERSION,
            operation_counts=counts,
        )

    first = read()
    store.save_pending(final=True)
    with closing(sqlite3.connect(store.path)) as connection:
        [(key, stored)] = connection.execute(
            "SELECT key,payload FROM records WHERE kind='intrinsic-facts'"
        ).fetchall()
    assert isinstance(stored, bytes)
    size = hashlib.sha256().digest_size
    body = stored[size:]
    assert hashlib.sha256(body).digest() == stored[:size]
    record = msgspec.msgpack.decode(body)
    assert record["source_key"] == key
    if payload is None:
        # A valid, same-width module edit must fail before typed decoding.
        payload = stored[:size] + body.replace("café".encode(), b"canes")
        assert payload != stored
    else:
        if isinstance(payload, tuple):
            # Re-seal a structurally valid record with contradictory evidence.
            section, field, value = payload
            facts = record["facts"]
            (site,) = facts["sites"]
            row = {
                "record": record,
                "facts": facts,
                "intrinsics": facts["intrinsics"],
                **site,
            }[section]
            assert field in row and row[field] != value
            row[field] = value
            payload = msgspec.msgpack.encode(record)
        payload = hashlib.sha256(payload).digest() + payload
    assert store.put("intrinsic-facts", key, payload, generation="g")
    assert read() == first
    assert counts["intrinsic_source_rejected"] == 1
    assert read() == first
    assert counts["intrinsic_source_hits"] == 1
