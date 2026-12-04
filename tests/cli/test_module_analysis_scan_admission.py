from __future__ import annotations

from molt.compiler_analysis.python_function_kind import FunctionKind


from molt.compiler_analysis.native_support_slice import ModuleBodySelection
from molt.compiler_analysis.python_import_scan import SourceImportPurpose

import ast
from pathlib import Path
from typing import Any

import pytest

from tests.source_record_test_support import source_records

from molt.cli import (
    frontend_pipeline,
    module_cache,
    module_graph,
    module_graph_cache,
    module_graph_discovery,
    module_resolution,
)
from molt.cli.models import _ModuleGraphScanAuthority, _ModuleSourceScanAuthority
from molt.cli.module_resolution import _ModuleResolutionCache
from molt.target_python import TargetPythonVersion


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


def _inventory(
    path: Path,
    *,
    module_name: str = "app",
    resolution_cache: _ModuleResolutionCache | None = None,
    source: str | None = None,
    source_filename: str | None = None,
    include_project_root: bool = True,
    retain_source: bool = True,
    retain_tree: bool = True,
    native_support_function_roots: tuple[str, ...] = (),
) -> module_graph_discovery._LoadedModuleImportScan:
    return module_graph_discovery._load_module_import_scan(
        path,
        module_name=module_name,
        is_package=False,
        import_scan_mode="full",
        source=source,
        source_filename=str(path) if source_filename is None else source_filename,
        purpose=SourceImportPurpose.INVENTORY,
        resolution_cache=resolution_cache or _ModuleResolutionCache(),
        project_root=path.parent if include_project_root else None,
        roots=(path.parent,),
        stdlib_root=path.parent / "stdlib",
        stdlib_allowlist=set(),
        retain_source=retain_source,
        retain_tree=retain_tree,
        native_support_function_roots=native_support_function_roots,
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


@pytest.mark.parametrize("newline", ["\n", "\r\n", "\r"], ids=["lf", "crlf", "cr"])
def test_native_selection_keeps_import_inventory_in_one_cache_scope(
    native_support_source: Path,
    newline: str,
) -> None:
    path = native_support_source
    # Python's text reader is the independent universal-newline oracle. Keep
    # byte custody separate: analysis must not rewrite the input file.
    source = path.read_text(encoding="utf-8")
    path.write_bytes(source.replace("\n", newline).encode("utf-8"))
    original = path.read_bytes()
    cases = (
        (("later",), ("beta",)),
        (("first",), ("alpha",)),
        (("first", "later"), ("alpha", "beta")),
        ((), ("alpha", "beta", "excluded")),
    )
    for index, (roots, imports) in enumerate((*cases, *cases)):
        result = _inventory(path, native_support_function_roots=roots)
        assert set(result.scan.imports) == set(imports)
        assert result.source == source
        assert path.read_bytes() == original
        assert result.cache_hit is (index >= len(cases))
    selections = [
        record["body_selection"] for record in source_records("import-scan").values()
    ]
    assert {"kind": "complete_source", "roots": []} in selections
    assert {"kind": "native_support", "roots": ["first", "later"]} in selections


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


def test_native_selection_reuses_cached_scan_for_missing_syntax_facts(
    native_support_source: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    path = native_support_source
    cache = _ModuleResolutionCache()
    _inventory(
        path,
        resolution_cache=cache,
        native_support_function_roots=("later",),
        retain_tree=False,
    )
    original_trees = {
        key: ast.dump(record.tree, include_attributes=True)
        for key, record in cache.ast_cache.items()
    }

    def forbidden(*_args: object, **_kwargs: object) -> None:
        pytest.fail("a warm support inventory must not open its Python AST")

    monkeypatch.setattr(cache, "parse_module_ast", forbidden)
    result = _inventory(
        path,
        resolution_cache=cache,
        native_support_function_roots=("later",),
        retain_tree=False,
    )
    assert result.cache_hit and result.tree is None
    assert result.scan.imports == ("beta",)
    assert original_trees == {
        key: ast.dump(record.tree, include_attributes=True)
        for key, record in cache.ast_cache.items()
    }


def test_frontend_analysis_uses_admitted_native_selection(
    native_support_source: Path,
) -> None:
    path = native_support_source
    graph = {"app": path}
    authority = _ModuleGraphScanAuthority(
        (
            _ModuleSourceScanAuthority(
                "app",
                path,
                "full",
                body_selection=ModuleBodySelection.from_requested_roots(("later",)),
            ),
        )
    )
    analysis, error = frontend_pipeline._prepare_frontend_analysis(
        module_graph=graph,
        scan_authority=authority,
        module_graph_metadata=module_graph._build_module_graph_metadata(
            graph,
            entry_module="app",
            entry_execution_kind="script",
            namespace_portions_by_module={},
            stdlib_root=path.parent / "stdlib",
            scan_authority=None,
        ),
        module_resolution_cache=_ModuleResolutionCache(),
        roots=[path.parent],
        stdlib_root=path.parent / "stdlib",
        stdlib_allowlist=set(),
        project_root=path.parent,
        entry_module="app",
        json_output=False,
        target_python=TargetPythonVersion(3, 12, 0),
    )
    assert error is None and analysis is not None
    from tests.source_declaration_support import module_function

    assert analysis.module_functions == {
        "app": {
            "later": module_function(
                "later", kind=FunctionKind.ASYNC, parameter_count=1
            )
        }
    }


def test_discovery_tree_is_reused_readonly_by_unretained_inventory(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    entry = tmp_path / "app.py"
    helper = tmp_path / "helper.py"
    leaf = tmp_path / "leaf.py"
    entry.write_text("from helper import f\n", encoding="utf-8")
    helper.write_text(
        "def f(value=1):\n    import leaf\n    return value\n"
        "class Private:\n    __value = 2\n",
        encoding="utf-8",
    )
    leaf.write_text("VALUE = 1\n", encoding="utf-8")
    cache = _ModuleResolutionCache()
    parsed: list[str] = []
    parse = module_resolution._parse_source_for_target

    def record(source: str, **kwargs: Any) -> ast.Module:
        parsed.append(kwargs["filename"])
        return parse(source, **kwargs)

    monkeypatch.setattr(module_resolution, "_parse_source_for_target", record)
    discovered = module_graph_discovery._discover_module_graph_from_paths(
        (entry,),
        [tmp_path],
        [tmp_path],
        tmp_path / "stdlib",
        None,
        set(),
        full_scan_roots=True,
        resolver_cache=cache,
    )
    assert discovered.graph == {"app": entry, "helper": helper}
    assert sorted(parsed) == sorted((str(entry), str(helper)))
    retained = {
        key: (record, ast.dump(record.tree, include_attributes=True))
        for key, record in cache.ast_cache.items()
    }
    retained_sources = cache.source_cache.copy()
    result = _inventory(
        helper,
        module_name="helper",
        source_filename="/__molt__/stdlib/helper.py",
        include_project_root=False,
        resolution_cache=cache,
        retain_source=False,
        retain_tree=False,
    )
    assert sorted(parsed) == sorted((str(entry), str(helper)))
    # Full inventory still admits deferred imports. Discovery's module-init
    # projection cannot satisfy this query.
    assert any(result.tree is record.tree for record, _ in retained.values())
    assert result.source == helper.read_text(encoding="utf-8")
    assert result.scan.imports == ("leaf",)
    assert cache.source_cache.keys() == retained_sources.keys()
    for key, previous in retained_sources.items():
        assert cache.source_cache[key] is previous
    assert cache.ast_cache.keys() == retained.keys()
    for key, (record, before) in retained.items():
        assert cache.ast_cache[key] is record
        assert ast.dump(record.tree, include_attributes=True) == before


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


def test_warm_inventory_still_completes_live_scan_without_parsing(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    path = tmp_path / "app.py"
    path.write_text("import helper\ndef f(value=1): return value\n", encoding="utf-8")
    first = _inventory(path)

    def forbidden(*args: Any, **kwargs: Any) -> Any:
        raise AssertionError("warm inventory must not parse")

    cache = _ModuleResolutionCache()
    monkeypatch.setattr(cache, "parse_module_ast", forbidden)
    second = _inventory(path, resolution_cache=cache)
    assert second.scan == first.scan
    assert second.cache_hit


def test_warm_analysis_resolves_changed_package_all_live(tmp_path: Path) -> None:
    package = tmp_path / "pkg"
    package.mkdir()
    initializer = package / "__init__.py"
    initializer.write_text("__all__ = ['a']\n", encoding="utf-8")
    for name in ("a", "b"):
        (package / f"{name}.py").write_text("VALUE = 1\n", encoding="utf-8")
    path = tmp_path / "app.py"
    path.write_text(
        "from pkg import *\ndef f(value=1): return value\n", encoding="utf-8"
    )
    first = _inventory(path)
    assert "pkg.a" in first.scan.imports and "pkg.b" not in first.scan.imports
    initializer.write_text("__all__ = ['b']\n", encoding="utf-8")
    second = _inventory(path)
    assert "pkg.b" in second.scan.imports and "pkg.a" not in second.scan.imports
    assert second.cache_hit


def test_warm_analysis_recompletes_loader_target_presence(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    path = tmp_path / "app.py"
    path.write_text(
        "import importlib.util\n"
        "importlib.util.spec_from_file_location('loaded', 'loaded.py')\n"
        "def f(value=1): return value\n",
        encoding="utf-8",
    )
    target = tmp_path / "loaded.py"
    executions: list[tuple[tuple[str | None, Path], ...]] = []
    load_scan = module_graph_discovery._load_module_import_scan

    def record(path: Path, **kwargs: Any) -> Any:
        loaded = load_scan(path, **kwargs)
        executions.append(loaded.scan.source_executions)
        return loaded

    monkeypatch.setattr(module_graph_discovery, "_load_module_import_scan", record)
    _inventory(path)
    target.write_text("VALUE = 1\n", encoding="utf-8")
    second = _inventory(path)
    target.unlink()
    third = _inventory(path)
    assert executions == [(), (("loaded", target.resolve()),), ()]
    assert second.cache_hit and third.cache_hit


def test_explicit_source_never_reuses_the_disk_inventory(tmp_path: Path) -> None:
    path = tmp_path / "app.py"
    path.write_text("import disk\n", encoding="utf-8")
    _inventory(path)
    supplied = "import supplied\n"
    result = _inventory(path, source=supplied)
    assert result.scan.imports == ("supplied",)
    assert result.source == supplied
    assert not result.cache_hit
