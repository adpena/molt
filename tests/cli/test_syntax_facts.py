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
from typing import TYPE_CHECKING

import pytest

from molt.backend_protocol_generated import ProgramProjectionGroup, SyntaxFactsSource
from molt.cli import syntax_facts
from molt.cli.module_source import PythonSourceSnapshot
from molt.cli.syntax_facts import (
    SyntaxFactsError,
    SyntaxFactsProducer,
    SyntaxFactsTable,
    text_key,
)
from molt.target_python import TargetPythonVersion

pytestmark = pytest.mark.usefixtures("host_syntax_facts")

if TYPE_CHECKING:
    from molt.cli.owner_scans import ResidentTransfer
    from molt.compiler_analysis.python_source_keys import PythonSourceKey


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
        "c": "'''doc''' \nkeys = ('alpha beta',)\nfrom body import *\n",
        "literal": '"""doc"""\nitems = ["ready", 7]\npass\n',
        "immutable_tuple": "first = (1, 2)\nsecond = (1, 2)\n",
        "mutable_tuple": "first = ([1],)\nsecond = ([1],)\n",
    }
    for text in sources.values():
        table.expect(text, PY315)
    table.flush()
    assert table.stats.waves == 1 and table.stats.sources == len(sources)
    a = table.names(sources["a"], PY315)
    assert a is not None
    assert {"os", "X", "f", "Y", "len"} <= a.universe
    # `global Y` declares Y in the module table without assigning it there.
    assert a.initializer_bindings == {"os", "X", "f"}
    assert not a.has_star_import
    assert a.initializer == "ordered"
    assert a.callable_candidates == ()
    b = table.names(sources["b"], PY315)
    assert b is not None and "self" not in b.universe and "super" in b.universe
    c = table.names(sources["c"], PY315)
    assert c is not None and {"alpha", "beta", "doc"} <= c.universe
    assert c.has_star_import and c.initializer == "unsupported"
    literal = table.names(sources["literal"], PY315)
    assert literal is not None and literal.initializer == "literal"
    immutable_tuple = table.names(sources["immutable_tuple"], PY315)
    assert immutable_tuple is not None and immutable_tuple.initializer == "ordered"
    mutable_tuple = table.names(sources["mutable_tuple"], PY315)
    assert mutable_tuple is not None and mutable_tuple.initializer == "literal"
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


def test_projection_revision_rebinds_and_its_segments_follow_cache_retention(
    tmp_path: Path,
) -> None:
    from molt.cache_eviction import _collect_entries
    from molt.default_paths import syntax_facts_store_root

    store = syntax_facts_store_root(tmp_path)
    first, second = _table(store), _table(store)
    producer, source, raw, digest = map(
        text_key, ("encoder", "source", "raw", "result")
    )
    row = ProgramProjectionGroup(
        source=source, layout="physical", locations=None, records=(raw,), digests=()
    )
    install = ProgramProjectionGroup(
        source=source,
        layout="physical",
        locations=None,
        records=(raw,),
        digests=(digest,),
    )
    assert first.source_projections(PY315, "linux", producer, (install,)) == ({}, {})
    assert second.source_projections(PY312, "linux", producer, (row,)) == ({}, {})
    expected = {(source, raw): digest}, {}
    assert first.source_projections(PY315, "linux", producer, (row,)) == expected
    assert first.source_projections(PY315, "darwin", producer, (row,)) == ({}, {})
    syntax_facts.close_producer_host()
    assert first.source_projections(PY315, "linux", producer, (row,)) == expected
    (segment,) = (store / "source-projections").glob("*/*/physical/*")
    stage = segment.parent / ".unpublished"
    stage.write_bytes(b"stage")
    collected = {entry.path for entry in _collect_entries(tmp_path)}
    assert segment in collected
    assert stage not in collected
    assert segment.parent not in collected
    segment.unlink()
    syntax_facts.close_producer_host()
    assert first.source_projections(PY315, "linux", producer, (row,)) == ({}, {})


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
    assert unspecified.refusal is None and top_level.refusal is None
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
    from molt.cli.product_store import ProductStore
    from molt.cli.syntax_facts import close_producer_host
    from molt.dx import product_store_dir
    from tests.conftest import ROOT, _HOST_ENVIRONMENT

    binary = syntax_facts._default_producer().binary
    # A private worker store can share one child yet rebuild the entire compiler.
    assert ProductStore.entry_of(binary, product_store_dir(ROOT, _HOST_ENVIRONMENT))
    for index in range(24):
        store = tmp_path / ("second" if index >= 12 else "first")
        table = SyntaxFactsTable(lambda store=store: SyntaxFactsProducer(binary, store))
        assert table.names(f"X{index} = {index}\n", PY315) is not None
        assert len(_live_producer_children()) == 1
    close_producer_host()
    assert _live_producer_children() == []


def test_deferred_owner_wave_uses_only_the_queued_revision(tmp_path: Path) -> None:
    from dataclasses import replace

    from molt.compiler_analysis.python_identity_catalog_generated import PythonIdentity
    from molt.compiler_analysis.python_import_scan import (
        collect_scan_premise_reads,
        record_resident_scan_premise,
    )
    from molt.compiler_analysis.python_namespace_graph import PythonNamespacePremise

    table = _table(None)
    path = tmp_path / "producer.py"
    original = (
        "def first(value):\n    return value\n"
        "def second(value):\n    return value.member\n"
        "def importing():\n    return __import__('active')\n"
    )
    path.write_text(original, encoding="utf-8")
    table.expect(original, PY312, path, utf8_file=True, package="")
    table.flush()
    candidates = sorted(table.candidate_owners(original, PY312))
    assert [k[0] for k in candidates] == [1, 3, 5]
    premise = PythonNamespacePremise((), 0, 0, (), opaque_activation_sources=())
    # Simulate an editor winning the race with the child's first path read.
    changed = original.replace("return value.member", "return value.other")
    path.write_text(changed, encoding="utf-8")

    def query(
        text: str,
        owner: PythonSourceKey,
        pending: tuple[PythonSourceKey, ...] = (),
        *,
        policy: PythonNamespacePremise = premise,
    ) -> ResidentTransfer | None:
        return table.resident_owners.query(
            table,
            text,
            path,
            PY312,
            "darwin",
            "producer",
            False,
            policy,
            owner,
            (),
            pending,
        )

    first, second, runtime_import = candidates
    answer = query(original, first, (second,))
    assert answer is not None and answer.requests.source_values.functions[0].returned
    assert table.stats.owner_queries == 2 and table.stats.owner_waves == 1
    answer = query(original, second)
    assert answer is not None
    assert [name for _, name, _ in answer.requests.source_values.attributes] == [
        "member"
    ]
    assert table.stats.owner_waves == 1

    table.expect(changed, PY312, path, utf8_file=True, package="")
    table.flush()
    revised = sorted(table.candidate_owners(changed, PY312))[1]
    answer = query(changed, revised)
    assert answer is not None
    assert [name for _, name, _ in answer.requests.source_values.attributes] == [
        "other"
    ]
    assert table.stats.owner_waves == 2
    assert query(changed, second) is None

    assert query(original, runtime_import) is None

    path.write_text(original, encoding="utf-8")
    restored = query(original, second)
    assert restored is not None
    assert [name for _, name, _ in restored.requests.source_values.attributes] == [
        "member"
    ]
    changed_premise = PythonNamespacePremise(("__all__",), 0, 0, ())
    with collect_scan_premise_reads(premise) as freeze:
        assert restored.premise_read is not None
        record_resident_scan_premise(restored.premise_read)
    certificate = freeze()
    assert certificate.holds_under(premise)

    archive_path = int(PythonIdentity.INTRINSIC_IMPORTLIB_ZIP_ARCHIVE_PATH)
    selected = replace(premise, normal_none_intrinsics=archive_path)
    assert certificate.holds_under(selected)
    assert not certificate.holds_under(changed_premise)
    assert not certificate.holds_under(None)
    assert certificate.holds_under(PythonNamespacePremise(("unrelated",), 0, 0, ()))

    source = (
        "from _intrinsics import require_intrinsic\n"
        "probe = require_intrinsic('molt_importlib_zip_archive_path')\n"
        "result = probe('example.zip')\n"
        "def first():\n    return result\n"
        "def second():\n    return result\n"
    )
    path.write_text(source, encoding="utf-8")
    table.expect(source, PY312, path, utf8_file=True, package="")
    table.flush()
    first, second = sorted(table.candidate_owners(source, PY312))
    for current, changed_policy in ((premise, selected), (selected, premise)):
        for owner in (first, second):
            transfer = query(source, owner, policy=current)
            assert transfer is not None and transfer.premise_read is not None
            assert transfer.premise_read.normal_result_reads == archive_path
            assert transfer.premise_read.holds_under(current)
            assert not transfer.premise_read.holds_under(changed_policy)


def test_resident_call_preserves_runtime_plans_and_file_loader_custody(
    tmp_path: Path,
) -> None:
    from molt.compiler_analysis.python_namespace_graph import PythonNamespacePremise

    table = _table(None)
    path = tmp_path / "application.py"
    premise = PythonNamespacePremise((), 0, 0, (), opaque_activation_sources=())

    def scan(
        source: str, minor: TargetPythonVersion = PY315
    ) -> ResidentTransfer | None:
        path.write_text(source, encoding="utf-8")
        table.expect(source, minor, path, utf8_file=True, package="")
        table.flush()
        (site,) = table.candidate_owners(source, minor)
        return table.resident_owners.query(
            table,
            source,
            path,
            minor,
            "darwin",
            "application",
            False,
            premise,
            site,
            (),
            (),
        )

    forwarder = "def forward(callable, value):\n    return callable(value)\n"
    first = scan(forwarder)
    assert first is not None
    values = first.requests.source_values
    (call,) = values.calls
    assert call.owner[-1] == "Call" and call.arguments[0][0] == 0
    assert values.functions[0].returned == {call.owner}
    assert values.call_imports
    assert all(
        row.site.plan.requires_runtime_execution and row.site.request is None
        for row in values.call_imports
    )
    # Both independent generations must decline file execution through an alias.
    uses_loader = "from runpy import run_path as run\ndef forward():\n    return run('plugin.py')\n"
    assert scan(uses_loader) is None
    assert scan(uses_loader, PY312) is None
    restored = scan(forwarder)
    assert restored is not None and restored.requests == first.requests


def test_compact_owner_record_checks_coordinate_and_transfer(tmp_path: Path) -> None:
    import msgspec

    from molt.backend_protocol_generated import DeferredOwnerQuery, OwnerScanPremise
    from molt.cli import module_graph_cache as records
    from molt.cli.owner_scans import encode_owner_record
    from molt.compiler_analysis.native_support_slice import ModuleBodySelection
    from molt.compiler_analysis.python_import_scan import SourceImportPurpose
    from molt.compiler_analysis.python_namespace_graph import PythonNamespacePremise

    table = _table(None)
    source = "def forward(callable, value):\n    return callable(value)\n"
    path = tmp_path / "module.py"
    path.write_text(source, encoding="utf-8")
    table.expect(source, PY315, path, utf8_file=True, package="")
    table.flush()
    (owner,) = table.candidate_owners(source, PY315)
    premise = PythonNamespacePremise((), 0, 0, (), opaque_activation_sources=())
    resident = table.resident_owners.query(
        table,
        source,
        path,
        PY315,
        "darwin",
        "module",
        False,
        premise,
        owner,
        (),
        (),
    )
    assert resident is not None
    lease = records._ImportScanAdmission(
        text_key(source),
        len(source.encode()),
        "producer",
        "module",
        False,
        "module_init",
        owner,
        (),
        ModuleBodySelection.from_requested_roots(()),
        "darwin",
        PY315,
        False,
        SourceImportPurpose.EXECUTION,
    )
    identity = records._owner_record_identity(lease)
    row = resident.answer
    raw = encode_owner_record(identity, row)
    assert records._decode_import_scan_payload(raw, lease) == resident.requests
    for other in (
        lease._replace(target_python=PY312),
        lease._replace(module_name="other"),
    ):
        assert records._decode_import_scan_payload(raw, other) is None
    assert row.transfer is not None and row.transfer.result is not None
    bad_result = msgspec.structs.replace(row.transfer.result, owner=len(row.keys))
    corrupted = msgspec.structs.replace(row.transfer, result=bad_result)
    assert (
        records._decode_import_scan_payload(
            encode_owner_record(
                identity, msgspec.structs.replace(row, transfer=corrupted)
            ),
            lease,
        )
        is None
    )
    # The wire producer itself declines unrestricted writes and code rebinding.
    policy = OwnerScanPremise(
        foreign_writes=None,
        foreign_universe=None,
        noncanonical_imports=(),
        member_writes=(0, 0, 0),
        entry_member_writes=(0, 0, 0),
        normal_none_intrinsics=(0, 0, 0, 0),
        code_rebinding=False,
        opaque_activation_sources=(),
    )
    request = (
        DeferredOwnerQuery(owner=row.keys[row.transfer.result.owner], arguments=()),
    )
    for open_policy in (
        policy,
        msgspec.structs.replace(policy, foreign_writes=(), code_rebinding=True),
    ):
        reply = table.scan_owners(
            source, path, PY315, "darwin", "module", False, "", open_policy, request
        )
        assert reply.answers[0].transfer is None
