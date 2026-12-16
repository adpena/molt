from __future__ import annotations


from molt.compiler_analysis.native_support_slice import ModuleBodySelection

import ast
from pathlib import Path
from typing import Any

import pytest


from molt.cli import (
    module_cache,
    module_graph_cache,
    module_resolution,
)
from molt.cli.module_resolution import _ModuleResolutionCache
from molt.target_python import TargetPythonVersion

pytestmark = pytest.mark.usefixtures("host_syntax_facts")


@pytest.fixture(autouse=True)
def isolated_caches(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv("MOLT_CACHE", str(tmp_path / "cache"))
    monkeypatch.setenv("MOLT_BUILD_STATE_DIR", str(tmp_path / "state"))
    monkeypatch.delenv("MOLT_DISABLE_FRONTEND_LOWERING_CACHE", raising=False)
    monkeypatch.setattr(
        module_cache, "_frontend_semantic_tooling_fingerprint", lambda: "scan-admission"
    )
    monkeypatch.setattr(
        module_graph_cache, "_import_scan_tooling_fingerprint", lambda: "scan-admission"
    )


@pytest.fixture
def native_support_source(tmp_path: Path) -> Path:
    path = tmp_path / "app.py"
    path.write_text(
        "import excluded\n"
        "def first(value=11):\n    import alpha\n    return value\n"
        "@ignored_decorator\n"
        "async def later(value=29):\n    import beta\n    return value\n",
        encoding="utf-8",
    )
    return path


@pytest.mark.parametrize(
    "payload",
    [
        None,
        {},
        [],
        {"kind": "native_support", "roots": []},
        {"kind": "complete_source", "roots": ["f"]},
        {"kind": "native_support", "roots": ["g", "f"]},
        {"kind": "native_support", "roots": ["f", "f"]},
        {"kind": "complete_source", "roots": [], "legacy": True},
    ],
)
def test_producer_selection_requires_explicit_canonical_wire_authority(payload) -> None:
    with pytest.raises(ValueError):
        ModuleBodySelection.from_payload(payload)


@pytest.mark.parametrize("changed", ["source", "target", "path"])
def test_unretained_parse_reuses_only_identical_source_authority(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, changed: str
) -> None:
    path = tmp_path / "app.py"
    source = "VALUE = 1\n"
    filename = str(path)
    target = TargetPythonVersion(3, 12, 0)
    cache = _ModuleResolutionCache()
    calls: list[tuple[Path, str, str]] = []
    parse = module_resolution._parse_source_for_target

    def record(text: str, **kwargs: Any) -> ast.Module:
        calls.append((Path(kwargs["filename"]), text, kwargs["target_python"].tag))
        return parse(text, **kwargs)

    monkeypatch.setattr(module_resolution, "_parse_source_for_target", record)
    first = cache.parse_module_ast(
        path, source, filename=filename, target_python=target
    )
    assert (
        cache.parse_module_ast(
            path, source, filename=filename, target_python=target, retain=False
        )
        is first
    )
    assert len(calls) == 1
    if changed == "source":
        source = "VALUE = 2\n"
    elif changed == "target":
        target = TargetPythonVersion(3, 13, 0)
    else:
        path = tmp_path / "other.py"
    # An older frontend parses a newer target's source its grammar accepts
    # (target_python._parse_source_for_target), so each change, the target
    # included, is a new parse that the unretained path does not cache.
    second = cache.parse_module_ast(
        path, source, filename=filename, target_python=target, retain=False
    )
    third = cache.parse_module_ast(
        path, source, filename=filename, target_python=target, retain=False
    )
    assert second is not first and third is not second
    assert len(calls) == 3
    assert len(cache.ast_cache) == 1
    assert calls[-1] == (Path(filename), source, target.tag)
    assert ast.dump(second.tree) == ast.dump(ast.parse(source))


@pytest.mark.parametrize("retain", [False, True])
def test_successful_parse_shares_source_but_errors_keep_diagnostic_filename(
    tmp_path: Path, retain: bool
) -> None:
    path = tmp_path / "app.py"
    source = "class Private:\n    __value = 2\n    def get(self): return self.__value\n"
    cache = _ModuleResolutionCache()
    first = cache.parse_module_ast(path, source, filename=str(path))
    logical_name = "/__molt__/stdlib/app.py"
    second = cache.parse_module_ast(path, source, filename=logical_name, retain=retain)
    assert second is first
    assert cache.source_parse_count == 1
    assert len(cache.ast_cache) == 1
    assert ast.dump(second.tree, include_attributes=True) == ast.dump(
        ast.parse(source, filename=logical_name), include_attributes=True
    )
    # Failed grammar admission carries the requested display name; a prior
    # failure for this source cannot supply another name's diagnostic.
    for filename in (str(path), logical_name):
        with pytest.raises(SyntaxError) as caught:
            cache.parse_module_ast(
                path, "def invalid(\n", filename=filename, retain=retain
            )
        assert caught.value.filename == filename
    assert len(cache.ast_cache) == 1
    assert len(cache.ast_error_cache) == (2 if retain else 0)


def test_unretained_cold_parse_and_error_do_not_populate_caches(tmp_path: Path) -> None:
    path = tmp_path / "app.py"
    cache = _ModuleResolutionCache()
    first = cache.parse_module_ast(
        path, "VALUE = 1\n", filename=str(path), retain=False
    )
    second = cache.parse_module_ast(
        path, "VALUE = 1\n", filename=str(path), retain=False
    )
    assert first is not second
    for filename in ("first.py", "second.py"):
        with pytest.raises(SyntaxError) as caught:
            cache.parse_module_ast(
                path, "def invalid(\n", filename=filename, retain=False
            )
        assert caught.value.filename == filename
    assert cache.ast_cache == {} and cache.ast_error_cache == {}
