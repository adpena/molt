from pathlib import Path
import functools
import os
from typing import Literal
from unittest.mock import Mock

import pytest

from molt import stdlib_intrinsic_policy
from molt.cli import module_graph_cache
from molt.cli.source_record_store import SourceRecordStore
from molt.cli.syntax_facts import SyntaxFactsProducer
from molt.stdlib_intrinsic_policy import StdlibModuleIntrinsicFacts
from molt.compiler_analysis.python_imports import UnresolvedStaticImportError
from molt.target_python_policy import SUPPORTED_TARGET_PYTHON_SHORT_VERSIONS
from molt.target_python import (
    _DEFAULT_TARGET_PYTHON_VERSION,
    _parse_target_python_version,
)
from tests.source_record_test_support import (
    delete_source_record,
    replace_source_record,
    source_records,
)
from tools.check_stdlib_intrinsics import _compiled_from_source, provider_paths

pytestmark = pytest.mark.usefixtures("host_syntax_facts")


@pytest.fixture
def intrinsic_source_cache(monkeypatch, isolated_molt_cache):
    identity = {"compiler": "compiler-A"}
    monkeypatch.setattr(
        module_graph_cache,
        "_frontend_semantic_tooling_fingerprint",
        lambda: identity["compiler"],
    )
    provider = functools.partial(
        module_graph_cache._stdlib_intrinsic_source_facts,
        target_python=_DEFAULT_TARGET_PYTHON_VERSION,
    )
    return provider, identity


def test_intrinsic_source_cache_reuses_analysis_but_resolves_facade_children_live(
    tmp_path, monkeypatch, intrinsic_source_cache
):
    owner = _write_module(
        tmp_path,
        "owner.py",
        "from _intrinsics import require_intrinsic\nValue = require_intrinsic('molt_x')\n",
    )
    facade = _write_module(
        tmp_path, "_facade.py", "from owner import Value\n__all__ = ('Value',)\n"
    )
    graph = {"owner": owner, "_facade": facade}

    def classify():
        return stdlib_intrinsic_policy.classify_stdlib_module_statuses(
            graph,
            target_python=_DEFAULT_TARGET_PYTHON_VERSION,
        )

    first = classify()
    assert first.statuses["_facade"] == stdlib_intrinsic_policy.STATUS_INTRINSIC_SUPPORT
    analyzed = []
    original = stdlib_intrinsic_policy.stdlib_module_intrinsic_facts

    def record(module, *args, **kwargs):
        analyzed.append(module)
        return original(module, *args, **kwargs)

    monkeypatch.setattr(
        stdlib_intrinsic_policy, "stdlib_module_intrinsic_facts", record
    )
    assert classify() == first
    assert not analyzed
    # This real child is a new graph fact; a cached resolved closure would
    # incorrectly keep accepting the facade through its intrinsic owner alone.
    graph["owner.Value"] = tmp_path / "Value.so"
    changed = classify()
    # Importing a new child writes the parent's namespace. Its changed premise
    # must invalidate the owning fact even though the source bytes are stable.
    assert analyzed == ["owner"]
    assert changed.statuses["_facade"] == stdlib_intrinsic_policy.STATUS_PYTHON_COMPILED
    assert changed.import_evidence["_facade"].facade.owners == frozenset(
        {"owner", "owner.Value"}
    )
    del graph["owner.Value"]
    assert classify() == first
    # Intrinsic metadata retains one current premise; returning to an older
    # graph must rebuild its projection rather than reuse the changed one.
    assert analyzed == ["owner", "owner"]


def test_intrinsic_cache_keeps_every_mixed_facade_owner_in_order(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    intrinsic_source_cache: tuple[
        functools.partial[StdlibModuleIntrinsicFacts], dict[str, str]
    ],
) -> None:
    graph = {
        "owner": _write_module(
            tmp_path,
            "owner.py",
            "from _intrinsics import require_intrinsic\n"
            "Value = require_intrinsic('molt_x')\n",
        ),
        "pkg.__future__": _write_module(tmp_path, "__future__.py", "Other = 2\n"),
        "pkg.facade": _write_module(
            tmp_path,
            "facade.py",
            "from __future__ import annotations\n"
            "from owner import Value\n"
            "from .__future__ import Other\n"
            "__all__ = ('Value', 'Other')\n",
        ),
    }

    def classify() -> stdlib_intrinsic_policy.StdlibIntrinsicClassification:
        return stdlib_intrinsic_policy.classify_stdlib_module_statuses(
            graph, target_python=_DEFAULT_TARGET_PYTHON_VERSION
        )

    cold = classify()
    assert cold.statuses["owner"] == stdlib_intrinsic_policy.STATUS_INTRINSIC
    assert cold.statuses["pkg.facade"] == stdlib_intrinsic_policy.STATUS_PYTHON_COMPILED
    facade = cold.import_evidence["pkg.facade"].facade
    assert facade is not None and facade.owners == {"owner", "pkg.__future__"}
    [(key, payload)] = [
        (key, record)
        for key, record in source_records("intrinsic-facts").items()
        if record["facts"]["intrinsics"]["facade"] is not None
    ]
    local = payload["facts"]["intrinsics"]
    first, second = local["facade"]
    assert (first["line"], second["line"]) == (2, 3)
    record = Mock(wraps=stdlib_intrinsic_policy.stdlib_module_intrinsic_facts)
    monkeypatch.setattr(
        stdlib_intrinsic_policy, "stdlib_module_intrinsic_facts", record
    )
    assert classify() == cold
    record.assert_not_called()
    # Repeating the first coordinate would drop the Python owner and promote
    # this mixed facade to intrinsic support. Recompute each damaged digest.
    for coordinates in (
        [first, first],
        [first],
        [second, first],
        [first, second, second],
    ):
        local["facade"] = coordinates
        replace_source_record("intrinsic-facts", key, payload)
        assert classify() == cold
        assert [call.args[0] for call in record.call_args_list] == ["pkg.facade"]
        record.reset_mock()


def test_intrinsic_source_cache_checks_bytes_with_restored_mtime(
    tmp_path, intrinsic_source_cache
):
    provider, _identity = intrinsic_source_cache
    path = _write_module(tmp_path, "owner.py", "raise ImportError\n")
    stat = path.stat()
    assert provider("owner", path).status == stdlib_intrinsic_policy.STATUS_POLICY_GATE
    path.write_text("value = 12345678\n ", encoding="utf-8")
    assert path.stat().st_size == stat.st_size
    os.utime(path, ns=(stat.st_atime_ns, stat.st_mtime_ns))
    assert (
        provider("owner", path).status == stdlib_intrinsic_policy.STATUS_PYTHON_COMPILED
    )


def test_intrinsic_source_cache_keeps_unresolved_relative_obligations(
    tmp_path, monkeypatch, intrinsic_source_cache
):
    provider, _identity = intrinsic_source_cache
    path = _write_module(
        tmp_path, "owner.py", "__package__ = get_package()\nfrom . import child\n"
    )
    first = provider("pkg.owner", path)
    assert "pkg.child" not in first.import_evidence.proven_modules
    [(line, request, plan)] = first.import_evidence.unresolved_sites
    assert (line, request.level, request.fromlist) == (2, 1, ("child",))
    assert plan.requires_runtime
    monkeypatch.setattr(
        stdlib_intrinsic_policy,
        "stdlib_module_intrinsic_facts",
        lambda *_a, **_kw: pytest.fail("cache miss"),
    )
    assert provider("pkg.owner", path) == first


def test_intrinsic_source_cache_separates_module_target_and_compiler(
    tmp_path, monkeypatch, intrinsic_source_cache
):
    provider, identity = intrinsic_source_cache
    special = _write_module(tmp_path, "_intrinsics.py", "pass\n")
    ordinary = _write_module(tmp_path, "other.py", "pass\n")
    assert provider("alias", special).status == stdlib_intrinsic_policy.STATUS_INTRINSIC
    assert (
        provider("alias", ordinary).status
        == stdlib_intrinsic_policy.STATUS_PYTHON_COMPILED
    )
    path = _write_module(tmp_path, "owner.py", "from . import child\n")
    assert provider("one.owner", path).import_evidence.proven_modules == frozenset(
        {"one", "one.child"}
    )
    assert provider("two.owner", path).import_evidence.proven_modules == frozenset(
        {"two", "two.child"}
    )
    produce = stdlib_intrinsic_policy.stdlib_module_intrinsic_facts
    observations = []

    def observe(*args, **kwargs):
        observations.append(kwargs["target_python"].tag)
        return produce(*args, **kwargs)

    monkeypatch.setattr(
        stdlib_intrinsic_policy, "stdlib_module_intrinsic_facts", observe
    )
    provider("one.owner", path)
    assert observations == []
    identity["compiler"] = "compiler-B"
    provider("one.owner", path)
    assert len(observations) == 1
    # An older frontend compiles source it can parse for a newer target, and
    # the target is part of the cache identity.
    target = _parse_target_python_version("3.13")
    provider("one.owner", path, target_python=target)
    assert observations[-1] == target.tag


def _assert_source_recomputed(
    provider: functools.partial[StdlibModuleIntrinsicFacts],
    name: str,
    path: Path,
    cold: StdlibModuleIntrinsicFacts,
    *,
    rejected: bool = True,
) -> None:
    counts = {}
    assert provider(name, path, operation_counts=counts) == cold
    expected = {"intrinsic_source_requests": 1, "intrinsic_source_misses": 1}
    if rejected:
        expected["intrinsic_source_rejected"] = 1
    assert counts == expected


@pytest.mark.parametrize(
    "corruption",
    [
        "status",
        "sites",
        "used",
        "unread",
        "discarded",
        "facade",
        "policy_gate",
        "generated_stub",
        "initialization-only",
        "wrong-scope",
        "retired-identity",
        "retired-namespace",
        "retired-source-sites",
    ],
)
def test_intrinsic_source_cache_recomputes_malformed_payload(
    tmp_path, intrinsic_source_cache, corruption
):
    provider, _identity = intrinsic_source_cache
    path = _write_module(tmp_path, "owner.py", "VALUE = 1\n")
    first = provider("owner", path)
    [(key, payload)] = source_records("intrinsic-facts").items()
    facts = payload["facts"]
    if corruption == "initialization-only":
        facts["intrinsics"] = None
    elif corruption == "wrong-scope":
        facts["used"] = facts["intrinsics"]["used"]
    elif corruption == "retired-identity":
        payload["identity"] = {}
    elif corruption == "retired-namespace":
        facts["namespace_summary"] = {}
    elif corruption == "retired-source-sites":
        facts["source_sites"] = []
    elif corruption in {"sites", "status"}:
        facts[corruption] = {"poison": True}
    else:
        facts["intrinsics"][corruption] = {"poison": True}
    replace_source_record("intrinsic-facts", key, payload)
    _assert_source_recomputed(provider, "owner", path, first)


def test_intrinsic_source_cache_binds_publication_to_captured_bytes(
    tmp_path, monkeypatch, intrinsic_source_cache
):
    provider, _identity = intrinsic_source_cache
    path = _write_module(tmp_path, "owner.py", "raise ImportError\n")
    produce = stdlib_intrinsic_policy.stdlib_module_intrinsic_facts

    def replace_during_analysis(*args, **kwargs):
        path.write_text("VALUE = 1\n", encoding="utf-8")
        return produce(*args, **kwargs)

    monkeypatch.setattr(
        stdlib_intrinsic_policy,
        "stdlib_module_intrinsic_facts",
        replace_during_analysis,
    )
    assert provider("owner", path).status == stdlib_intrinsic_policy.STATUS_POLICY_GATE
    monkeypatch.setattr(
        stdlib_intrinsic_policy, "stdlib_module_intrinsic_facts", produce
    )
    assert (
        provider("owner", path).status == stdlib_intrinsic_policy.STATUS_PYTHON_COMPILED
    )


@pytest.mark.parametrize(
    "content",
    [
        b"\xef\xbb\xbfraise ImportError\r\n",
        b"# coding: latin-1\n# caf\xe9\nraise ImportError\n",
    ],
)
def test_intrinsic_source_decoding_is_identical_with_or_without_cache(
    tmp_path, intrinsic_source_cache, content
):
    provider, _identity = intrinsic_source_cache
    path = tmp_path / "owner.py"
    path.write_bytes(content)
    direct = stdlib_intrinsic_policy.stdlib_module_intrinsic_facts(
        "owner", path, target_python=_DEFAULT_TARGET_PYTHON_VERSION
    )
    assert direct.status == stdlib_intrinsic_policy.STATUS_POLICY_GATE
    assert provider("owner", path) == direct
    assert provider("owner", path) == direct


def test_intrinsic_source_cache_publication_failure_is_visible_and_nonfatal(
    tmp_path, monkeypatch, intrinsic_source_cache, capsys
):
    provider, _identity = intrinsic_source_cache
    path = _write_module(tmp_path, "owner.py", "raise ImportError\n")

    def cannot_publish(*_args, **_kwargs):
        return False

    monkeypatch.setattr(SourceRecordStore, "put", cannot_publish)
    counts = {}
    assert (
        provider("owner", path, operation_counts=counts).status
        == stdlib_intrinsic_policy.STATUS_POLICY_GATE
    )
    assert counts == {
        "intrinsic_source_requests": 1,
        "intrinsic_source_misses": 1,
        "intrinsic_source_publication_failures": 1,
    }
    assert "cannot cache intrinsic source facts" in capsys.readouterr().err
    assert source_records("intrinsic-facts") == {}


def test_intrinsic_source_cache_reports_hit_and_rejected_payload(
    tmp_path, intrinsic_source_cache
):
    provider, _identity = intrinsic_source_cache
    path = _write_module(tmp_path, "owner.py", "raise ImportError\n")
    counts = {}
    first = provider("owner", path, operation_counts=counts)
    assert first.status == stdlib_intrinsic_policy.STATUS_POLICY_GATE
    assert provider("owner", path, operation_counts=counts) == first
    [(key, payload)] = source_records("intrinsic-facts").items()
    payload["facts"]["status"] = stdlib_intrinsic_policy.STATUS_INTRINSIC_SUPPORT
    replace_source_record("intrinsic-facts", key, payload)
    assert provider("owner", path, operation_counts=counts) == first
    assert counts == {
        "intrinsic_source_requests": 3,
        "intrinsic_source_misses": 2,
        "intrinsic_source_hits": 1,
        "intrinsic_source_rejected": 1,
    }


@pytest.mark.parametrize("version", SUPPORTED_TARGET_PYTHON_SHORT_VERSIONS)
def test_runtime_seeded_builtins_keeps_real_intrinsic_policy_evidence(
    version: str,
) -> None:
    root = Path(__file__).resolve().parents[2] / "src" / "molt" / "stdlib"
    path = root / "builtins.py"
    # These are actual facade operations, not bootstrap self-binding markers.
    assert {
        "molt_compile_builtin",
        "molt_input_builtin",
        "molt_function_set_builtin",
        # The facade reads the target version without recursively importing sys.
        "molt_sys_version_info",
    } == stdlib_intrinsic_policy.module_required_intrinsic_names(path)
    # builtins.py uses no syntax newer than any admitted frontend, so every
    # target classifies it, whatever the frontend's own minor.
    target = _parse_target_python_version(version)
    classification = stdlib_intrinsic_policy.classify_stdlib_module_statuses(
        {"builtins": path}, target_python=target
    )
    assert classification.statuses == {
        "builtins": stdlib_intrinsic_policy.STATUS_INTRINSIC
    }
    assert classification.used_intrinsics[
        "builtins"
    ] == stdlib_intrinsic_policy.module_required_intrinsic_names(path)


def _status(path: Path) -> str:
    return stdlib_intrinsic_policy.stdlib_module_intrinsic_facts(
        path.stem, path, target_python=_DEFAULT_TARGET_PYTHON_VERSION
    ).status


def test_builtin_spelling_does_not_exempt_compiled_python_source(
    tmp_path: Path,
) -> None:
    path = _write_module(tmp_path, "builtins.py", "VALUE = 1\n")
    assert _status(path) == "python-compiled"


def _write_module(tmp_path: Path, name: str, source: str) -> Path:
    path = tmp_path / name
    path.write_text(source, encoding="utf-8")
    return path


def test_marker_literal_does_not_count_as_intrinsic_usage(tmp_path: Path) -> None:
    module = _write_module(
        tmp_path,
        "marker_only.py",
        '_MOLT_INTRINSIC_MARKER = "molt_capabilities_has"\n',
    )
    assert _status(module) == "python-compiled"


def test_read_intrinsic_is_intrinsic_backed(tmp_path: Path) -> None:
    module = _write_module(
        tmp_path,
        "intrinsic_backed.py",
        (
            "from _intrinsics import require_intrinsic as _require_intrinsic\n"
            '_MOLT_CAPABILITIES_HAS = _require_intrinsic("molt_capabilities_has")\n'
            "def has(name):\n"
            "    return _MOLT_CAPABILITIES_HAS(name)\n"
        ),
    )
    assert _status(module) == "intrinsic-backed"


@pytest.mark.parametrize(
    "requirement",
    [
        '_require_intrinsic("molt_capabilities_has", globals())\n',
        '_MOLT_CAPABILITIES_HAS = _require_intrinsic("molt_capabilities_has")\n',
        'def ensure():\n    _require_intrinsic("molt_capabilities_has")\n',
    ],
    ids=["discarded", "unread-binding", "discarded-in-function"],
)
def test_unread_requirement_is_not_intrinsic_backing(
    tmp_path: Path, requirement: str
) -> None:
    module = _write_module(
        tmp_path,
        "anchored.py",
        "from _intrinsics import require_intrinsic as _require_intrinsic\n"
        + requirement,
    )
    facts = stdlib_intrinsic_policy.stdlib_module_intrinsic_facts(
        "anchored", module, target_python=_DEFAULT_TARGET_PYTHON_VERSION
    )
    assert facts.status == "python-compiled"
    assert facts.intrinsic_use.used == frozenset()
    unread = [binding.intrinsic for binding in facts.intrinsic_use.unread_bindings]
    unread += [name for name, _line in facts.intrinsic_use.discarded]
    assert unread == ["molt_capabilities_has"]


def test_generated_stub_has_its_own_status(tmp_path: Path) -> None:
    marker = stdlib_intrinsic_policy.STDLIB_STUB_MARKER
    module = _write_module(
        tmp_path,
        "missing.py",
        f"def __getattr__(attr):\n    raise RuntimeError('stdlib module \"missing\" {marker}')\n",
    )
    assert _status(module) == "stub"


def test_fail_closed_import_policy_gate_is_not_compiled_python(tmp_path: Path) -> None:
    module = _write_module(
        tmp_path,
        "policy_gate.py",
        (
            '"""namespace reservation"""\n'
            "raise ImportError('not supported; use the explicit adapter')\n"
        ),
    )
    assert _status(module) == "policy-gate"


def test_policy_gate_classifier_rejects_executable_python_body(tmp_path: Path) -> None:
    module = _write_module(
        tmp_path,
        "not_policy_gate.py",
        ('"""not a pure gate"""\nVALUE = 1\nraise ImportError(\'not supported\')\n'),
    )
    assert _status(module) == "python-compiled"


def test_syntax_error_with_intrinsic_marker_is_an_analysis_failure(
    tmp_path: Path,
) -> None:
    module = _write_module(
        tmp_path,
        "invalid.py",
        (
            '_MOLT_INTRINSIC_MARKER = "molt_capabilities_has"\n'
            "def broken(:\n"
            "    return 1\n"
        ),
    )
    with pytest.raises(UnresolvedStaticImportError, match="cannot parse source"):
        _status(module)


def test_same_package_wrapper_reads_the_package_intrinsic_binding(
    tmp_path: Path,
) -> None:
    stdlib_root = tmp_path / "stdlib"
    package = stdlib_root / "pkg"
    package.mkdir(parents=True)
    root = package / "__init__.py"
    wrapper = package / "widgets.py"
    root.write_text(
        "from _intrinsics import require_intrinsic as _require_intrinsic\n"
        '_WIDGET_BIND = _require_intrinsic("molt_tk_widget_bind_callback_register")\n',
        encoding="utf-8",
    )
    wrapper.write_text(
        "from . import _WIDGET_BIND\nclass Widget:\n    pass\n",
        encoding="utf-8",
    )

    classification = stdlib_intrinsic_policy.classify_stdlib_module_statuses(
        {"pkg": root, "pkg.widgets": wrapper},
        target_python=_DEFAULT_TARGET_PYTHON_VERSION,
    )
    # The package never loads its binding; the sibling's import is the read.
    assert classification.statuses == {
        "pkg": stdlib_intrinsic_policy.STATUS_INTRINSIC,
        "pkg.widgets": stdlib_intrinsic_policy.STATUS_PYTHON_COMPILED,
    }
    assert classification.used_intrinsics["pkg"] == {
        "molt_tk_widget_bind_callback_register"
    }
    assert dict(classification.unused_bindings) == {}
    # A pinned upstream reader counts too. Its grammar is the target's (PEP 810
    # here), so the read comes from the Rust producer, never the host parser.
    wrapper.write_text(
        "lazy from . import _WIDGET_BIND\nclass Widget:\n    pass\n",
        encoding="utf-8",
    )
    upstream = stdlib_intrinsic_policy.classify_stdlib_module_statuses(
        {"pkg": root, "pkg.widgets": wrapper},
        target_python=_DEFAULT_TARGET_PYTHON_VERSION,
        compiled_from_source=frozenset({"pkg.widgets"}),
    )
    assert upstream.statuses == classification.statuses
    assert dict(upstream.unused_bindings) == {}
    # Without the importing sibling, nothing reads the binding.
    alone = stdlib_intrinsic_policy.classify_stdlib_module_statuses(
        {"pkg": root}, target_python=_DEFAULT_TARGET_PYTHON_VERSION
    )
    assert alone.statuses["pkg"] == stdlib_intrinsic_policy.STATUS_PYTHON_COMPILED
    assert [binding.name for binding in alone.unused_bindings["pkg"]] == [
        "_WIDGET_BIND"
    ]


def test_private_support_module_loaded_by_intrinsic_owner_is_support(
    tmp_path: Path,
) -> None:
    stdlib_root = tmp_path / "stdlib"
    stdlib_root.mkdir()
    owner = stdlib_root / "_pyio.py"
    support = stdlib_root / "_pyio_text.py"
    owner.write_text(
        "from _intrinsics import require_intrinsic as _require_intrinsic\n"
        '_MOLT_CAPABILITIES_HAS = _require_intrinsic("molt_capabilities_has")\n'
        "def _has(name):\n"
        "    return _MOLT_CAPABILITIES_HAS(name)\n"
        "def _load_text_io_classes():\n"
        "    import _pyio_text as text_module\n"
        "    return text_module\n",
        encoding="utf-8",
    )
    support.write_text(
        "class TextIOBase:\n    pass\n",
        encoding="utf-8",
    )

    classification = stdlib_intrinsic_policy.classify_stdlib_module_statuses(
        {"_pyio": owner, "_pyio_text": support},
        target_python=_DEFAULT_TARGET_PYTHON_VERSION,
    )
    assert classification.statuses == {
        "_pyio": stdlib_intrinsic_policy.STATUS_INTRINSIC,
        "_pyio_text": stdlib_intrinsic_policy.STATUS_INTRINSIC_SUPPORT,
    }


@pytest.fixture(scope="module")
def providers() -> dict[str, Path]:
    return provider_paths(_DEFAULT_TARGET_PYTHON_VERSION)


def _check_python_ownership(
    graph: dict[str, Path], upstream: set[str]
) -> stdlib_intrinsic_policy.StdlibIntrinsicClassification:
    # The audit omits upstream bodies from intrinsic analysis. Independently
    # classify the bytes too, so a marker read or a promoted importer fails.
    target = _DEFAULT_TARGET_PYTHON_VERSION
    selected = _compiled_from_source(graph)
    assert selected == upstream
    audit = stdlib_intrinsic_policy.classify_stdlib_module_statuses(
        graph, target_python=target, compiled_from_source=selected
    )
    source = stdlib_intrinsic_policy.classify_stdlib_module_statuses(
        graph, target_python=target
    )
    assert audit.statuses == source.statuses
    for name in upstream:
        assert source.statuses[name] == stdlib_intrinsic_policy.STATUS_PYTHON_COMPILED
        assert not stdlib_intrinsic_policy.module_required_intrinsic_names(graph[name])
    return source


def test_real_weakref_uses_native_references_without_facade_promotion(
    providers: dict[str, Path],
) -> None:
    graph = {name: providers[name] for name in ("weakref", "_weakref", "_weakrefset")}
    classification = _check_python_ownership(graph, {"weakref", "_weakrefset"})
    assert (
        classification.statuses["_weakref"] == stdlib_intrinsic_policy.STATUS_INTRINSIC
    )
    evidence = classification.import_evidence
    assert {"_weakref", "_weakrefset"} <= evidence["weakref"].proven_modules
    assert "_weakref" in evidence["_weakrefset"].proven_modules
    assert not classification.facades_payload()


def test_real_io_wrapper_keeps_python_ownership_without_marker_loads(
    providers: dict[str, Path],
) -> None:
    graph = {name: providers[name] for name in ("io", "_io")}
    classification = _check_python_ownership(graph, {"io"})
    assert classification.statuses["_io"] == stdlib_intrinsic_policy.STATUS_INTRINSIC
    assert classification.import_evidence["io"].facade is None
    assert "_io" in classification.import_evidence["io"].proven_modules
    _check_python_ownership({"io": graph["io"]}, {"io"})


@pytest.mark.parametrize("owner_source", [None, "class WeakSet: pass\n"])
def test_facade_with_missing_or_python_owner_is_not_intrinsic_support(
    tmp_path: Path, owner_source: str | None
) -> None:
    facade = _write_module(
        tmp_path, "_facade.py", "from owner import WeakSet\n__all__ = ['WeakSet']\n"
    )
    graph = {"_facade": facade}
    if owner_source is not None:
        graph["owner"] = _write_module(tmp_path, "owner.py", owner_source)
    classification = stdlib_intrinsic_policy.classify_stdlib_module_statuses(
        graph, target_python=_DEFAULT_TARGET_PYTHON_VERSION
    )
    assert (
        classification.statuses["_facade"]
        == stdlib_intrinsic_policy.STATUS_PYTHON_COMPILED
    )
    assert classification.facades_payload()[0]["reason"] is None


@pytest.mark.parametrize(
    "prefix", ["import os\n", "items.attribute\n", "def load():\n    "]
)
def test_intrinsic_status_never_consumes_unsealed_relative_candidates(tmp_path, prefix):
    owner = _write_module(
        tmp_path,
        "provider.py",
        "from _intrinsics import require_intrinsic\nValue = require_intrinsic('molt_x')\n",
    )
    wrapper = _write_module(
        tmp_path, "wrapper.py", prefix + "from .provider import Value\n"
    )
    writer = _write_module(
        tmp_path,
        "writer.py",
        "import pkg.wrapper as target\ndef mutate(value): target.__package__ = value\n",
    )
    classification = stdlib_intrinsic_policy.classify_stdlib_module_statuses(
        {"pkg.wrapper": wrapper, "pkg.provider": owner, "writer": writer},
        target_python=_DEFAULT_TARGET_PYTHON_VERSION,
    )
    evidence = classification.import_evidence["pkg.wrapper"]
    assert "pkg.provider" not in evidence.proven_modules
    assert evidence.unresolved_sites
    assert (
        classification.statuses["pkg.wrapper"]
        == stdlib_intrinsic_policy.STATUS_PYTHON_COMPILED
    )


def test_relative_import_requires_metadata_proof_at_every_site(tmp_path):
    provider = _write_module(
        tmp_path,
        "provider.py",
        "from _intrinsics import require_intrinsic\nValue = require_intrinsic('molt_x')\n",
    )
    facade = _write_module(
        tmp_path,
        "facade.py",
        "from .provider import Value\n__package__ = choose_package()\nfrom .provider import Other\n",
    )
    classification = stdlib_intrinsic_policy.classify_stdlib_module_statuses(
        {"pkg.facade": facade, "pkg.provider": provider},
        target_python=_DEFAULT_TARGET_PYTHON_VERSION,
    )
    evidence = classification.import_evidence["pkg.facade"]
    # The explicit mutation makes this executable Python rather than a pure
    # facade, but does not erase the earlier proven import owner.
    assert evidence.facade is None
    first, second = evidence.sites
    assert first.owner_plan.modules == ("pkg.provider",)
    assert not first.unresolved
    assert second.unresolved and second.owner_plan.requires_runtime
    assert (
        classification.statuses["pkg.facade"]
        == stdlib_intrinsic_policy.STATUS_PYTHON_COMPILED
    )


def test_asyncio_reporting_keeps_python_ownership_with_native_event_loop(
    providers: dict[str, Path],
) -> None:
    graph = {
        name: providers[name] for name in ("asyncio", "asyncio.events", "_asyncio")
    }
    classification = _check_python_ownership(graph, {"asyncio", "asyncio.events"})
    assert (
        classification.statuses["_asyncio"] == stdlib_intrinsic_policy.STATUS_INTRINSIC
    )
    assert "_asyncio" in classification.import_evidence["asyncio.events"].proven_modules
    assert {
        "molt_asyncio_running_loop_get",
        "molt_asyncio_running_loop_set",
    } <= classification.used_intrinsics["_asyncio"]


def test_python_stream_protocol_does_not_manufacture_an_intrinsic_provider(tmp_path):
    source = _write_module(
        tmp_path,
        "reporting.py",
        "import sys\ndef report(message):\n    sys.stderr.write(message)\n    sys.stderr.flush()\n",
    )
    root = Path(__file__).resolve().parents[2] / "src" / "molt" / "stdlib"
    classification = stdlib_intrinsic_policy.classify_stdlib_module_statuses(
        {"pkg.reporting": source, "sys": root / "sys.py"},
        target_python=_DEFAULT_TARGET_PYTHON_VERSION,
    )
    assert (
        classification.statuses["pkg.reporting"]
        == stdlib_intrinsic_policy.STATUS_PYTHON_COMPILED
    )


@pytest.mark.parametrize("provider", ["real", "missing", "python-compiled"])
def test_real_tk_widgets_keep_python_ownership_across_callable_providers(
    tmp_path: Path,
    provider: Literal["real", "missing", "python-compiled"],
    providers: dict[str, Path],
) -> None:
    upstream = ("tkinter", "tkinter.constants", "tkinter.ttk")
    graph = {name: providers[name] for name in upstream}
    if provider == "python-compiled":
        graph["_tkinter"] = _write_module(
            tmp_path, "_tkinter.py", "def create(*args): return None\n"
        )
        # The synthetic file is outside the SDK but has no upstream receipt.
        classification = stdlib_intrinsic_policy.classify_stdlib_module_statuses(
            graph, target_python=_DEFAULT_TARGET_PYTHON_VERSION
        )
        assert classification.statuses == dict.fromkeys(
            graph, stdlib_intrinsic_policy.STATUS_PYTHON_COMPILED
        )
    else:
        if provider == "real":
            graph["_tkinter"] = providers["_tkinter"]
        classification = _check_python_ownership(graph, set(upstream))
    evidence = classification.import_evidence
    assert "tkinter" in evidence["tkinter.ttk"].proven_modules
    assert {"tkinter.constants", "_tkinter"} <= evidence["tkinter"].proven_modules
    assert not evidence["tkinter.ttk"].unresolved_sites
    assert not evidence["tkinter"].unresolved_sites
    if provider == "real":
        assert (
            classification.statuses["_tkinter"]
            == stdlib_intrinsic_policy.STATUS_INTRINSIC
        )
    elif provider == "missing":
        assert "_tkinter" not in classification.statuses


def test_intrinsic_source_facts_batch_only_misses_on_the_admitted_compiler(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    isolated_molt_cache: Path,
    host_syntax_facts: SyntaxFactsProducer,
) -> None:
    from dataclasses import replace

    from molt.cli.cache_fingerprints import _source_tree_fingerprint_transaction
    from molt.cli.cargo_profiles import BACKEND_PROFILE_ENV
    from molt.cli.syntax_facts import (
        SyntaxFactsTable,
        operation_syntax_facts_table,
    )

    def modules(prefix: str, count: int) -> dict[str, Path]:
        return {
            f"{prefix}{index}": _write_module(
                tmp_path, f"{prefix}{index}.py", f"{prefix}_VALUE = {index}\n"
            )
            for index in range(count)
        }

    def collect(
        paths: dict[str, Path],
        counts: dict[str, int] | None = None,
    ) -> dict[str, stdlib_intrinsic_policy.StdlibModuleIntrinsicFacts]:
        inventory = stdlib_intrinsic_policy.stdlib_namespace_inventory(
            paths, target_python=_DEFAULT_TARGET_PYTHON_VERSION
        )
        return module_graph_cache.stdlib_intrinsic_source_facts_inventory(
            inventory, inventory.premises, operation_counts=counts
        )

    with _source_tree_fingerprint_transaction(fresh=True):
        # Persisted syntax summaries can answer without a resident revision.
        # Start cold so every syntax wave actually admits its source bodies.
        producer = replace(host_syntax_facts, store=None)
        table = operation_syntax_facts_table(SyntaxFactsTable(lambda: producer))
        table.start()
        # A second admission would read the unrelated ambient selection.
        monkeypatch.setenv(BACKEND_PROFILE_ENV, "invalid-after-admission")
        stats = table.stats
        small = modules("small", 63)
        large = modules("large", 64)
        assert set(collect(small)) == set(small)
        assert (stats.waves, stats.sources) == (1, len(small))
        assert (stats.inventory_waves, stats.inventory_sources) == (1, len(small))
        first = collect(large)
        total = len(small) + len(large)
        assert (stats.waves, stats.sources) == (2, total)
        assert (stats.inventory_waves, stats.inventory_sources) == (2, total)
        counts: dict[str, int] = {}
        assert collect(large, counts) == first
        assert counts == {
            "intrinsic_source_requests": len(large),
            "intrinsic_source_hits": len(large),
        }
        assert (stats.waves, stats.sources) == (2, total)
        assert (stats.inventory_waves, stats.inventory_sources) == (2, total)
        large["large0"].write_text("raise ImportError\n", encoding="utf-8")
        counts.clear()
        assert (
            collect(large, counts)["large0"].status
            == stdlib_intrinsic_policy.STATUS_POLICY_GATE
        )
        assert counts == {
            "intrinsic_source_requests": len(large),
            "intrinsic_source_misses": 1,
            "intrinsic_source_hits": len(large) - 1,
        }
        assert (stats.waves, stats.sources) == (3, total + 1)
        assert (stats.inventory_waves, stats.inventory_sources) == (3, total + 1)
        assert stats.inventory_resent == 0


def test_intrinsic_source_cache_roundtrips_owner_plans(
    tmp_path, intrinsic_source_cache
):
    provider, _identity = intrinsic_source_cache
    path = _write_module(
        tmp_path,
        "consumer.py",
        "try: from pkg import Value\nexcept ImportError: pass\n"
        "try:\n    __import__(unknown_name)\nexcept ImportError:\n    pass\n",
    )
    first = provider("consumer", path)
    second = provider("consumer", path)
    assert second == first
    statement, opaque = second.import_evidence.sites
    assert statement.line == 1
    assert statement.owner_plan.modules == ("pkg",)
    assert statement.plan.modules == ("pkg", "pkg.Value")
    assert opaque.request is None and opaque.unresolved
    assert opaque.line == 4
    [payload] = source_records("intrinsic-facts").values()
    assert set(payload) == {"source_key", "premise", "facts"}
    assert payload["premise"] is None
    assert set(payload["facts"]) == {
        "sites",
        "intrinsics",
        "exports",
        "names",
        "reason",
    }
    assert "modules" not in payload["facts"] and "unresolved" not in payload["facts"]
    assert "blockers" not in payload["facts"]


@pytest.mark.parametrize(
    "corruption",
    [
        "missing-owner-plan",
        "request-level-bool",
        "runtime-int",
        "unknown-error",
        "retired-handlers",
        "retired-owner",
        "ordinary-owner-mismatch",
        "opaque-no-obligation",
        "opaque-no-execution",
        "retired-runtime",
    ],
)
def test_intrinsic_source_cache_rejects_malformed_site_facts(
    tmp_path, intrinsic_source_cache, corruption
):
    provider, _identity = intrinsic_source_cache
    path = _write_module(
        tmp_path,
        "consumer.py",
        "try:\n    import pkg\nexcept ImportError:\n    pass\n"
        "__import__(unknown_name)\n",
    )
    first = provider("consumer", path)
    [(key, payload)] = source_records("intrinsic-facts").items()
    sites = payload["facts"]["sites"]
    site = sites[0]
    if corruption == "missing-owner-plan":
        del site["owner_plan"]
    elif corruption == "request-level-bool":
        site["request"]["level"] = True
    elif corruption == "runtime-int":
        site["plan"]["requires_runtime"] = 0
    elif corruption == "retired-runtime":
        site["plan"]["runtime"] = False
    elif corruption == "unknown-error":
        site["plan"]["errors"] = ["invented"]
    elif corruption == "retired-handlers":
        site["handlers"] = []
    elif corruption == "retired-owner":
        site["owner"] = None
    elif corruption == "ordinary-owner-mismatch":
        site["owner_plan"]["modules"] = ["other"]
    elif corruption == "opaque-no-obligation":
        for plan in ("plan", "owner_plan"):
            sites[1][plan]["requires_runtime"] = False
    elif corruption == "opaque-no-execution":
        for plan in ("plan", "owner_plan"):
            sites[1][plan]["requires_runtime_execution"] = False
    replace_source_record("intrinsic-facts", key, payload)
    _assert_source_recomputed(provider, "consumer", path, first)


def test_intrinsic_source_cache_invalidates_request_after_same_size_edit(
    tmp_path, intrinsic_source_cache
):
    import os

    provider, _identity = intrinsic_source_cache
    path = _write_module(
        tmp_path,
        "consumer.py",
        "try:\n    import pkg\nexcept ImportError:\n    pass\n",
    )
    first = provider("consumer", path)
    timestamp = path.stat()
    before = path.read_bytes()
    replacement = b"try:\n    import new\nexcept ImportError:\n    pass\n"
    replacement += b" " * (len(before) - len(replacement))
    assert len(replacement) == len(before)
    path.write_bytes(replacement)
    os.utime(path, ns=(timestamp.st_atime_ns, timestamp.st_mtime_ns))
    second = provider("consumer", path)
    assert first.import_evidence.sites[0].plan.modules == ("pkg",)
    assert second.import_evidence.sites[0].plan.modules == ("new",)


def test_intrinsic_source_cache_retains_call_request_metadata(
    tmp_path, intrinsic_source_cache
):
    provider, _identity = intrinsic_source_cache
    path = _write_module(
        tmp_path,
        "consumer.py",
        "__import__('child', {'__package__': 'pkg'}, fromlist=('Value',), level=1)\n",
    )
    first = provider("consumer", path)
    second = provider("consumer", path)
    assert first == second
    [site] = second.import_evidence.sites
    assert site.request.kind == "dunder_import"
    assert site.request.globals_were_supplied
    assert site.request.globals_state.package.value == "pkg"
    assert site.request.level == 1 and site.request.fromlist == ("Value",)
    assert site.owner_plan.modules == ("pkg.child",)
    assert site.plan.modules == ("pkg.child", "pkg.child.Value")


@pytest.mark.parametrize(
    "corruption",
    [
        "retired-effects",
        "demand-phase",
        "demand-width",
        "export-status",
        "absent-with-names",
        "known-with-reason",
        "absent-with-reason",
        "source-span",
        "unknown-without-reason",
        "missing-source-record",
    ],
)
def test_shared_source_cache_rejects_malformed_execution_and_export_facts(
    tmp_path, intrinsic_source_cache, corruption
):
    provider, _identity = intrinsic_source_cache
    path = _write_module(
        tmp_path,
        "consumer.py",
        "__all__ = ['value']\ndef f():\n    _MOLT_OP()\ntry:\n    f()\nexcept Exception:\n    pass\n"
        "import pkg\n",
    )
    first = provider("consumer", path)
    [(key, payload)] = source_records("intrinsic-facts").items()
    facts = payload["facts"]
    assert "sites" not in facts["intrinsics"]
    if corruption == "retired-effects":
        facts["source_effects"] = []
    elif corruption in {"demand-phase", "demand-width"}:
        # Even a structurally plausible legacy demand must be refused.
        row = [[3, 4, 3, 14, "Call"], "deferred"]
        if corruption == "demand-phase":
            row[1] = "invented"
        else:
            row.append("stale")
        facts["source_demands"] = [row]
    elif corruption == "export-status":
        facts["exports"] = "invented"
    elif corruption == "absent-with-names":
        facts.update(exports="absent", names=["forged"], reason=None)
    elif corruption in {"known-with-reason", "absent-with-reason"}:
        facts.update(
            exports=corruption.split("-", 1)[0], names=[], reason="not actually proved"
        )
    elif corruption == "unknown-without-reason":
        facts.update(exports="unknown", names=[], reason=None)
    elif corruption == "source-span":
        facts["sites"][0]["source"]["line"] = -1
    if corruption == "missing-source-record":
        delete_source_record("intrinsic-facts", key)
    else:
        replace_source_record("intrinsic-facts", key, payload)
    _assert_source_recomputed(
        provider,
        "consumer",
        path,
        first,
        rejected=corruption != "missing-source-record",
    )
