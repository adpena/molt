"""The presubmit test result cache: keys, reuse and the recording plugin."""

from __future__ import annotations

from dataclasses import dataclass, field
from pathlib import Path
from types import SimpleNamespace

import pytest

from tools import test_result_cache as cache

ROOT = Path(__file__).resolve().parents[2]


@dataclass
class _Graph:
    blobs: dict[str, str]
    closure: dict[str, frozenset[str]]
    inputs: dict[str, object] = field(default_factory=dict)

    def __post_init__(self) -> None:
        self.tree = SimpleNamespace(blobs=self.blobs)
        self.inputs = {test: object() for test in self.closure}

    def dependencies(self, test: str) -> frozenset[str]:
        return self.closure[test]


def _key(
    graph: _Graph,
    *,
    options: tuple[str, ...] = ("--skip-slow",),
    surface: str = "s",
    environment: str = "e",
) -> str:
    return cache.file_key(
        graph,
        "tests/test_a.py",
        options=options,
        surface=surface,
        environment=environment,
    )


def test_a_key_moves_with_every_input_it_names() -> None:
    graph = _Graph(
        {"tests/test_a.py": "1", "tools/x.py": "2", "docs/y.md": "3"},
        {"tests/test_a.py": frozenset({"tools/x.py"})},
    )
    base = _key(graph)
    assert _key(graph) == base
    graph.blobs["docs/y.md"] = "changed"  # not in the closure
    assert _key(graph) == base
    graph.blobs["tools/x.py"] = "changed"
    assert _key(graph) != base
    graph.blobs["tools/x.py"] = "2"
    graph.blobs["tests/test_a.py"] = "changed"  # the test itself
    assert _key(graph) != base
    graph.blobs["tests/test_a.py"] = "1"
    assert _key(graph, options=()) != base
    assert _key(graph, surface="other") != base
    assert _key(graph, environment="other") != base


def test_the_compiler_surface_ignores_tools_and_docs() -> None:
    blobs = {
        "src/molt/a.py": "1",
        "runtime/x.rs": "2",
        "tools/t.py": "3",
        "docs/d.md": "4",
        "packaging/bootstrap.py": "5",
    }
    base = cache.compiler_surface_digest(blobs)
    assert cache.compiler_surface_digest({**blobs, "tools/t.py": "9"}) == base
    assert cache.compiler_surface_digest({**blobs, "docs/d.md": "9"}) == base
    assert cache.compiler_surface_digest({**blobs, "runtime/x.rs": "9"}) != base
    assert cache.compiler_surface_digest({**blobs, "Cargo.lock": "1"}) != base
    assert (
        cache.compiler_surface_digest({**blobs, "packaging/bootstrap.py": "9"}) != base
    )


def test_only_a_recorded_unchanged_whole_file_is_reused(tmp_path: Path) -> None:
    graph = _Graph(
        {"tests/test_a.py": "1", "tests/test_b.py": "2"},
        {"tests/test_a.py": frozenset(), "tests/test_b.py": frozenset()},
    )
    presubmit = cache.PresubmitResultCache(
        graph, always_run=frozenset({"tests/test_b.py"}), directory=tmp_path
    )
    options = ("--maxfail=1",)
    assert not presubmit.reusable("tests/test_a.py", options)
    key = presubmit.key("tests/test_a.py", options)
    assert key is not None
    cache.record_pass(
        key, "tests/test_a.py", ["tests/test_a.py::t"], 1.0, directory=tmp_path
    )
    assert presubmit.reusable("tests/test_a.py", options)
    assert presubmit.reused == {"tests/test_a.py": key}
    assert not presubmit.reusable("tests/test_a.py", ("--other",))
    # A changed file, a node target and an unknown file always run.
    assert presubmit.key("tests/test_b.py", options) is None
    assert presubmit.key("tests/test_a.py::t", options) is None
    assert presubmit.key("tests/test_unknown.py", options) is None


def _report(nodeid: str, outcome: str, when: str = "call") -> SimpleNamespace:
    return SimpleNamespace(
        nodeid=nodeid,
        when=when,
        duration=0.5,
        passed=outcome == "passed",
        failed=outcome == "failed",
    )


def test_the_recorder_records_only_whole_file_passes(tmp_path: Path) -> None:
    from tests.result_cache import _Recorder

    keys = {
        "t/test_pass.py": "a" * 64,
        "t/test_fail.py": "b" * 64,
        "t/test_bad.py": "c" * 64,
    }
    recorder = _Recorder(keys, tmp_path)
    for report in (
        _report("t/test_pass.py::test_one", "passed", "setup"),
        _report("t/test_pass.py::test_one", "passed"),
        _report("t/test_pass.py::test_two", "passed"),
        _report("t/test_fail.py::test_ok", "passed"),
        _report("t/test_fail.py::test_bad", "failed"),
        _report("t/unkeyed.py::test_x", "passed"),
    ):
        recorder.pytest_runtest_logreport(report)
    recorder.pytest_collectreport(SimpleNamespace(nodeid="t/test_bad.py", passed=False))
    session = SimpleNamespace(shouldfail=False, shouldstop=False)
    recorder.pytest_sessionfinish(session, 1)
    passed = cache.recorded_pass("a" * 64, directory=tmp_path)
    assert passed is not None
    assert passed["nodes"] == ["t/test_pass.py::test_one", "t/test_pass.py::test_two"]
    assert cache.recorded_pass("b" * 64, directory=tmp_path) is None
    assert cache.recorded_pass("c" * 64, directory=tmp_path) is None


def test_a_stopped_session_records_nothing(tmp_path: Path) -> None:
    """--maxfail stops a session inside a file whose later nodes never ran."""
    from tests.result_cache import _Recorder

    recorder = _Recorder({"t/test_pass.py": "a" * 64}, tmp_path)
    recorder.pytest_runtest_logreport(_report("t/test_pass.py::test_one", "passed"))
    recorder.pytest_sessionfinish(
        SimpleNamespace(shouldfail=False, shouldstop="maxfail"), 1
    )
    assert cache.recorded_pass("a" * 64, directory=tmp_path) is None
    recorder.pytest_sessionfinish(
        SimpleNamespace(shouldfail=False, shouldstop=False), 2
    )
    assert cache.recorded_pass("a" * 64, directory=tmp_path) is None


def test_environment_identity_preserves_semantic_inputs_and_os_bytes(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setenv("TEST_HOST_INPUT", "first")
    first = cache.environment_key()
    monkeypatch.setenv("CODEX_TOOL_CALL_ID", "another call")
    assert cache.environment_key() == first
    monkeypatch.setenv("TEST_HOST_INPUT", "second")
    assert cache.environment_key() != first
    monkeypatch.setenv("TEST_HOST_INPUT", "raw\udcff")
    assert len(cache.environment_key()) == 64
