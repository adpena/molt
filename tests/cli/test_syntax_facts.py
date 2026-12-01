"""The syntax facts carrier: CLI to ``molt-backend --stdio`` (HF-938 R2, Q1).

The CPython differential (``tests/test_molt_discovery_syntax.py``) proves
the declarations; the recorded vectors (``namespace_summary_vectors.rs``)
and ``tests/test_python_namespace_writes.py`` prove the namespace summary.
These tests prove the boundary: one wave per flush, the content-addressed
store and its miss reasons, one record per package and support selection,
text sent for sources another process cannot decode, a file that changed
after the caller read it, a refused request, the seeding contract and one
producer child per process however many tables a process builds.
"""

from __future__ import annotations

from pathlib import Path

import pytest

from molt.backend_protocol_generated import SyntaxFactsSource
from molt.cli import syntax_facts
from molt.cli.module_source import PythonSourceSnapshot
from molt.cli.syntax_facts import (
    SyntaxFactsError,
    SyntaxFactsProducer,
    SyntaxFactsTable,
    text_key,
)
from molt.target_python import TargetPythonVersion

PY312 = TargetPythonVersion(3, 12, 0)
PY315 = TargetPythonVersion(3, 15, 0)


def _table(store: Path | None) -> SyntaxFactsTable:
    # Through the module: the session admits it on the host (tests/conftest.py).
    binary = syntax_facts._default_producer().binary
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


def test_store_reuses_records_and_reports_each_miss(tmp_path: Path) -> None:
    store = tmp_path / "store"
    text = "value = 1\n"
    first = _table(store)
    assert first.universe(text, PY315) is not None
    assert first.stats.store_reads == {"absent": 1}
    second = _table(store)
    assert second.universe(text, PY315) == first.universe(text, PY315)
    assert second.stats.store_reads == {"hit": 1}
    records = list(store.rglob(f"{text_key(text)}.*.json"))
    assert len(records) == 1
    records[0].write_text("not a record", encoding="utf-8")
    third = _table(store)
    assert third.universe(text, PY315) is not None
    assert third.stats.store_reads == {"invalid_record": 1}
    fourth = _table(store)
    assert fourth.universe(text, PY315) is not None
    assert fourth.stats.store_reads == {"hit": 1}


def test_a_non_utf8_source_travels_as_text(tmp_path: Path) -> None:
    path = tmp_path / "latin.py"
    path.write_bytes(b"# -*- coding: latin-1 -*-\nname = '\xe9t\xe9 caf\xe9'\n")
    snapshot = PythonSourceSnapshot.capture(path)
    assert not snapshot.utf8_file
    table = _table(None)
    names = table.names(snapshot.text, PY315, path, utf8_file=snapshot.utf8_file)
    assert names is not None and {"name", "t", "caf"} <= names.universe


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


def test_a_refused_request_raises() -> None:
    table = _table(None)
    with pytest.raises(SyntaxFactsError, match="target_minor 11"):
        table.names("x = 1\n", TargetPythonVersion(3, 11, 0))


def test_cache_eviction_sees_each_record_file(tmp_path: Path) -> None:
    from molt.cache_eviction import _collect_entries
    from molt.default_paths import syntax_facts_store_root

    store = syntax_facts_store_root(tmp_path)
    table = _table(store)
    assert table.universe("evicted = 1\n", PY315) is not None
    # The producer persists a wave's records before it reads the next
    # request: a second table's hit is that request.
    again = _table(store)
    assert again.universe("evicted = 1\n", PY315) is not None
    assert again.stats.store_reads == {"hit": 1}
    (record,) = store.rglob("*.json")
    collected = {entry.path for entry in _collect_entries(tmp_path)}
    assert record in collected
    assert not any(
        path in collected for path in record.parents if store in path.parents
    )
    assert store not in collected


def test_wire_top_level_package_spellings_describe_the_same_source() -> None:
    text = "from . import sibling\nsibling.flag = 1\n"
    facts = _table(None)._request(
        15,
        [
            SyntaxFactsSource(
                key=text_key(text),
                path=None,
                text=text,
                package=package,
                support_roots=(),
            )
            for package in (None, "")
        ],
    )
    unspecified, top_level = facts
    assert unspecified is not None and top_level is not None
    assert unspecified.package is None and top_level.package == ""
    assert unspecified.outcome == top_level.outcome
    assert unspecified.names == top_level.names
    assert unspecified.namespace == top_level.namespace


def test_one_record_per_package_and_support_selection(tmp_path: Path) -> None:
    store = tmp_path / "store"
    text = (
        "from . import sibling\n"
        "def kept():\n    sibling.flag = 1\n"
        "def dropped():\n    sibling.other = 1\n"
    )
    table = _table(store)
    for package in ("left", "right", None):
        table.expect(text, PY315, package=package)
    table.expect(text, PY315, package="left", support_roots=("kept",))
    table.flush()
    assert table.stats.waves == 1 and table.stats.sources == 4
    left = table.namespace_summary(text, PY315, package="left")
    right = table.namespace_summary(text, PY315, package="right")
    orphan = table.namespace_summary(text, PY315, package=None)
    assert table.namespace_summary(text, PY315, package="") is orphan
    kept = table.namespace_summary(text, PY315, package="left", support_roots=("kept",))
    assert left is not None and right is not None and orphan is not None
    assert kept is not None
    assert {(write.module, write.name) for write in left.foreign_writes} == {
        ("left.sibling", "flag"),
        ("left.sibling", "other"),
    }
    assert {write.module for write in right.foreign_writes} == {"right.sibling"}
    # Without a package the relative import binds no module reference.
    assert {write.construct for write in orphan.foreign_writes} == {"member_store"}
    # The slice keeps only what its roots reach.
    assert {(write.module, write.name) for write in kept.foreign_writes} == {
        ("left.sibling", "flag")
    }
    assert table.stats.waves == 1
    # Declarations do not depend on the selection: no further wave.
    assert table.names(text, PY315) is not None and table.stats.waves == 1
    # The producer answers a wave, then persists its records before it reads
    # the next request; a second table's wave is that next request, and it
    # reads all four selections back from the store.
    again = _table(store)
    for package in ("left", "right", "", None):
        again.expect(text, PY315, package=package)
    again.expect(text, PY315, package="left", support_roots=("kept",))
    again.flush()
    assert again.stats.store_reads == {"hit": 4}
    assert len(list(store.rglob(f"{text_key(text)}.*.json"))) == 4
    # A missing support root has no summary; the scan refuses it upstream.
    table = _table(None)
    assert (
        table.namespace_summary(text, PY315, package="left", support_roots=("gone",))
        is None
    )


def test_seeding_fills_the_scan_admission_once() -> None:
    import ast

    from molt.compiler_analysis.python_namespace_writes import (
        admitted_namespace_summary,
        admitted_own_namespace_writes,
    )
    from molt.compiler_analysis.python_source_keys import _PythonAstDigestAdmission

    text = "def write():\n    global counter\n    counter = 1\n"
    admission = _PythonAstDigestAdmission(ast.parse(text))
    table = _table(None)
    with pytest.raises(LookupError, match="not seeded"):
        admitted_namespace_summary(admission, target_python=(3, 15), package=None)
    seeded = table.seed_namespace_summary(admission, text, PY315, package=None)
    assert seeded.own_names == {"counter"}
    assert table.seed_namespace_summary(admission, text, PY315, package=None) is seeded
    assert (
        admitted_namespace_summary(admission, target_python=(3, 15), package=None)
        is seeded
    )
    assert admitted_own_namespace_writes(admission, target_python=(3, 15)).names == {
        "counter"
    }
    with pytest.raises(LookupError, match="own namespace writes"):
        admitted_own_namespace_writes(admission, target_python=(3, 12))


def test_the_producer_fingerprint_is_the_responses() -> None:
    table = _table(None)
    fingerprint = table.producer_fingerprint()
    assert len(fingerprint) == 64
    table.names("x = 1\n", PY315)
    assert table.producer_fingerprint() == fingerprint


def _live_producer_children() -> list[int]:
    """This process's live ``molt-backend --stdio`` descendants."""
    import os

    from molt import process_model
    from tools import memory_guard

    samples = memory_guard.sample_processes()
    return sorted(
        pid
        for pid in memory_guard.descendant_pids(samples, os.getpid())
        if "--stdio" in (process_model.process_command_argv(pid) or ())
    )


def test_every_table_shares_one_producer_child(tmp_path: Path) -> None:
    """Tools and tests build a table per resolution; each first wave once
    started a child that outlived its table (2,550 children in one xdist
    cohort). Every table now shares the process's one child, a new record
    root replaces it, and closing it leaves none."""
    from molt.cli.syntax_facts import close_producer_host

    binary = syntax_facts._default_producer().binary
    for index in range(24):
        store = tmp_path / ("second" if index >= 12 else "first")
        table = SyntaxFactsTable(lambda store=store: SyntaxFactsProducer(binary, store))
        assert table.names(f"X{index} = {index}\n", PY315) is not None
        assert len(_live_producer_children()) == 1
    close_producer_host()
    assert _live_producer_children() == []
