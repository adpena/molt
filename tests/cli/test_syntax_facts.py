"""The syntax facts carrier: CLI to ``molt-backend --stdio`` (HF-938 R2).

The CPython differential (``tests/test_molt_discovery_syntax.py``) proves
the facts. These tests prove the boundary: one wave per flush, the
content-addressed store and its miss reasons, text sent for sources another
process cannot decode, a file that changed after the caller read it, and a
refused request.
"""

from __future__ import annotations

from pathlib import Path

import pytest

from molt.cli.module_source import PythonSourceSnapshot
from molt.cli.syntax_facts import (
    SyntaxFactsError,
    SyntaxFactsProducer,
    SyntaxFactsTable,
    _default_producer,
    text_key,
)
from molt.target_python import TargetPythonVersion

PY312 = TargetPythonVersion(3, 12, 0)
PY315 = TargetPythonVersion(3, 15, 0)


def _table(store: Path | None) -> SyntaxFactsTable:
    binary = _default_producer().binary
    return SyntaxFactsTable(lambda: SyntaxFactsProducer(binary, store))


def test_one_wave_describes_every_expected_source(tmp_path: Path) -> None:
    table = _table(tmp_path / "store")
    sources = {
        "a": "import os\nX = 1\ndef f():\n    global Y\n    Y = len(X)\n",
        "b": "class C:\n    def m(self):\n        return super().m()\n",
        "c": "'''doc''' \nkeys = ('alpha beta',)\n",
    }
    for text in sources.values():
        table.expect(text, PY315)
    table.flush()
    assert table.stats.waves == 1 and table.stats.sources == 3
    a = table.names(sources["a"], PY315)
    assert a is not None
    assert {"os", "X", "f", "Y", "len"} <= a.universe
    # `global Y` declares Y in the module table without assigning it there.
    assert a.initializer_bindings == {"os", "X", "f"}
    assert a.callable_candidates == ()
    b = table.names(sources["b"], PY315)
    assert b is not None and "self" not in b.universe and "super" in b.universe
    c = table.names(sources["c"], PY315)
    assert c is not None and {"alpha", "beta", "doc"} <= c.universe
    # Answers come from the table: no further wave, and one decoded value per
    # source, so every premise built from a universe shares one frozenset.
    assert table.names(sources["a"], PY315) is a
    assert table.universe(sources["a"], PY315) is a.universe
    assert table.stats.waves == 1
    table.close()


def test_refused_sources_have_no_names() -> None:
    table = _table(None)
    assert table.names("def broken(:\n", PY315) is None
    # The parser admits it; the symbol table refuses it.
    assert table.names("nonlocal x\n", PY315) is None
    # 3.12's grammar has no type parameter defaults; 3.15's does.
    generic = "def f[T = int](): pass\n"
    assert table.names(generic, PY312) is None
    assert table.names(generic, PY315) is not None
    assert table.stats.store_reads == {"disabled": 4}
    table.close()


def test_store_reuses_records_and_reports_each_miss(tmp_path: Path) -> None:
    store = tmp_path / "store"
    text = "value = 1\n"
    first = _table(store)
    assert first.universe(text, PY315) is not None
    assert first.stats.store_reads == {"absent": 1}
    first.close()
    second = _table(store)
    assert second.universe(text, PY315) == first.universe(text, PY315)
    assert second.stats.store_reads == {"hit": 1}
    second.close()
    records = list(store.rglob(f"{text_key(text)}.json"))
    assert len(records) == 1
    records[0].write_text("not a record", encoding="utf-8")
    third = _table(store)
    assert third.universe(text, PY315) is not None
    assert third.stats.store_reads == {"invalid_record": 1}
    third.close()
    fourth = _table(store)
    assert fourth.universe(text, PY315) is not None
    assert fourth.stats.store_reads == {"hit": 1}
    fourth.close()


def test_a_non_utf8_source_travels_as_text(tmp_path: Path) -> None:
    path = tmp_path / "latin.py"
    path.write_bytes(b"# -*- coding: latin-1 -*-\nname = '\xe9t\xe9 caf\xe9'\n")
    snapshot = PythonSourceSnapshot.capture(path)
    assert not snapshot.utf8_file
    table = _table(None)
    names = table.names(snapshot.text, PY315, path, utf8_file=snapshot.utf8_file)
    assert names is not None and {"name", "t", "caf"} <= names.universe
    table.close()


def test_a_file_changed_after_reading_is_described_from_the_callers_text(
    tmp_path: Path,
) -> None:
    path = tmp_path / "moving.py"
    path.write_text("first = 1\n", encoding="utf-8")
    snapshot = PythonSourceSnapshot.capture(path)
    path.write_text("second = 2\n", encoding="utf-8")
    table = _table(None)
    names = table.names(snapshot.text, PY315, path, utf8_file=snapshot.utf8_file)
    assert names is not None
    assert "first" in names.universe and "second" not in names.universe
    assert table.stats.resent_text == 1
    table.close()


def test_a_refused_request_raises() -> None:
    table = _table(None)
    with pytest.raises(SyntaxFactsError, match="target_minor 11"):
        table.names("x = 1\n", TargetPythonVersion(3, 11, 0))
    table.close()


def test_cache_eviction_sees_each_record_file(tmp_path: Path) -> None:
    from molt.cache_eviction import _collect_entries
    from molt.default_paths import syntax_facts_store_root

    store = syntax_facts_store_root(tmp_path)
    table = _table(store)
    assert table.universe("evicted = 1\n", PY315) is not None
    table.close()
    (record,) = store.rglob("*.json")
    collected = {entry.path for entry in _collect_entries(tmp_path)}
    assert record in collected
    assert not any(
        path in collected for path in record.parents if store in path.parents
    )
    assert store not in collected
