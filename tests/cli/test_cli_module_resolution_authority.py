from __future__ import annotations

import inspect
import os
import json
import sys
from types import SimpleNamespace
from pathlib import Path

import molt.cli as cli
from molt.target_python import _DEFAULT_TARGET_PYTHON_VERSION
from molt.cli import module_graph
from molt.cli import module_resolution
from molt.cli import python_import_topology as topology
from molt.cli.python_import_resolution import (
    LocalPythonModuleResolver,
    python_package_child_names,
)
from tests.process_guard_common import install_module_os_view, run_guarded_test_process

import pytest


_MODULE_RESOLUTION_NAMES = (
    "_ModuleResolutionCache",
    "_case_exact_file",
    "_is_runtime_owned_module_path",
    "_module_name_from_path",
    "_module_name_from_relative_parts",
    "_module_name_from_resolved_path",
    "_relative_parts_if_within",
    "_resolve_module_path",
    "_resolve_module_path_parts",
    "_runtime_owned_module_roots",
    "_stdlib_root_path",
)

_MODULE_RESOLUTION_DEFINITIONS = (
    "class _ModuleResolutionCache",
    "def _case_exact_file(",
    "def _is_runtime_owned_module_path(",
    "def _module_name_from_path(",
    "def _module_name_from_relative_parts(",
    "def _module_name_from_resolved_path(",
    "def _relative_parts_if_within(",
    "def _resolve_module_path(",
    "def _resolve_module_path_parts(",
    "def _runtime_owned_module_roots(",
    "def _stdlib_root_path(",
)


def test_cli_module_resolution_authority_is_single_home() -> None:
    for name in _MODULE_RESOLUTION_NAMES:
        assert hasattr(module_resolution, name)
        assert not hasattr(module_graph, name)
        assert not hasattr(cli, name)

    module_graph_source = inspect.getsource(module_graph)
    cli_source = inspect.getsource(cli)
    for marker in _MODULE_RESOLUTION_DEFINITIONS:
        assert marker not in module_graph_source
        assert marker not in cli_source


def test_stdlib_root_path_is_package_local_not_cwd(
    tmp_path: Path,
    monkeypatch,
) -> None:
    monkeypatch.chdir(tmp_path)
    monkeypatch.delenv("MOLT_PROJECT_ROOT", raising=False)

    stdlib_root = module_resolution._stdlib_root_path()

    assert stdlib_root.name == "stdlib"
    assert stdlib_root.parent.name == "molt"
    assert (stdlib_root / "_asyncio.py").is_file()
    assert module_resolution._resolve_module_path("_asyncio", [stdlib_root]) == (
        stdlib_root / "_asyncio.py"
    )
    assert not stdlib_root.is_relative_to(tmp_path)


def test_fresh_resolution_observes_a_new_file_with_restored_directory_mtime(
    tmp_path: Path,
) -> None:
    assert module_resolution._resolve_module_path("later", [tmp_path]) is None
    before = tmp_path.stat()
    source = tmp_path / "later.py"
    source.write_text("VALUE = 1\n", encoding="utf-8")
    os.utime(tmp_path, ns=(before.st_atime_ns, before.st_mtime_ns))
    assert module_resolution._resolve_module_path("later", [tmp_path]) == source


def _cpython_origin(module: str, roots: list[Path]) -> str | None:
    result = run_guarded_test_process(
        [
            sys.executable,
            "-I",
            "-B",
            "-c",
            "import json,sys\n"
            "from importlib.machinery import PathFinder\n"
            "locations = json.loads(sys.argv[2])\n"
            "spec = None\n"
            "parts = sys.argv[1].split('.')\n"
            "for index in range(len(parts)):\n"
            "    if locations is None:\n"
            "        spec = None\n"
            "        break\n"
            "    spec = PathFinder.find_spec('.'.join(parts[:index+1]), locations)\n"
            "    if spec is None:\n"
            "        break\n"
            "    locations = spec.submodule_search_locations\n"
            "print(json.dumps(None if spec is None else spec.origin))\n",
            module,
            json.dumps([str(root) for root in roots]),
        ],
        timeout=10,
        check=True,
        capture_output=True,
        text=True,
    )
    return json.loads(result.stdout)


def test_file_backed_stdlib_imports_follow_application_search_order(
    tmp_path: Path,
) -> None:
    stdlib = module_graph._upstream_lib(_DEFAULT_TARGET_PYTHON_VERSION).lib
    roots = [tmp_path, module_resolution._stdlib_root_path(), stdlib]
    for name in ("fractions", "annotationlib"):
        (tmp_path / f"{name}.py").write_text(
            "origin = 'application'\n", encoding="utf-8"
        )
    # An earlier concrete package owns its children. A missing child cannot
    # be recovered by taking the same-named package from a later root.
    local_email = tmp_path / "email"
    local_email.mkdir()
    (local_email / "__init__.py").write_text("", encoding="utf-8")
    observations = topology.PythonImportTopology()
    resolver = module_resolution._python_module_resolver(tuple(roots), observations)
    source = resolver.source_for_module
    for name in ("fractions", "annotationlib"):
        application = tmp_path / f"{name}.py"
        assert source(name) == application
        assert _cpython_origin(name, roots) == str(application)
    assert source("textwrap") == stdlib / "textwrap.py"
    assert module_resolution._resolve_module_path("textwrap", [tmp_path]) is None
    assert source("email") == local_email / "__init__.py"
    assert resolver.package_locations("email") == (local_email,)
    assert source("email.message") is None


def test_negative_resolution_and_earlier_shadow_cannot_cross_topology_generation(
    tmp_path,
):
    first, second = tmp_path / "first", tmp_path / "second"
    first.mkdir()
    second.mkdir()
    old = second / "item.py"
    old.write_text("VALUE = 1\n", encoding="utf-8")
    cache = module_resolution._ModuleResolutionCache()
    assert (
        module_resolution._resolve_module_path(
            "item",
            [first, second],
            import_topology=cache.import_topology,
            module_root_aliases=cache.module_root_aliases,
        )
        == old
    )
    assert (
        module_resolution._resolve_module_path(
            "missing",
            [first, second],
            import_topology=cache.import_topology,
            module_root_aliases=cache.module_root_aliases,
        )
        is None
    )
    metadata = first.stat()
    shadow = first / "item.py"
    shadow.write_bytes(old.read_bytes())
    (first / "missing.py").write_text("pass\n", encoding="utf-8")
    os.utime(first, ns=(metadata.st_atime_ns, metadata.st_mtime_ns))
    assert _cpython_origin("item", [first, second]) == str(shadow)
    assert _cpython_origin("missing", [first, second]) == str(first / "missing.py")
    with pytest.raises(topology.PythonImportTopologyChangedError):
        cache.import_topology.validate()
    shadow.unlink()
    (first / "missing.py").unlink()
    # Failure is terminal, even if a caller restores the former directory.
    with pytest.raises(topology.PythonImportTopologyChangedError):
        cache.import_topology.validate()
    with pytest.raises(topology.PythonImportTopologyChangedError):
        cache.import_topology.is_file(old)


@pytest.mark.parametrize("mutation", ["add", "remove", "rename"])
def test_package_child_generation_is_custodied(tmp_path, mutation):
    source = tmp_path / "before.py"
    source.write_text("pass\n", encoding="utf-8")
    owner = topology.PythonImportTopology()
    assert python_package_child_names((tmp_path,), import_topology=owner) == {"before"}
    metadata = tmp_path.stat()
    if mutation == "add":
        (tmp_path / "after.py").write_text("pass\n", encoding="utf-8")
    elif mutation == "remove":
        source.unlink()
    else:
        source.rename(tmp_path / "after.py")
    os.utime(tmp_path, ns=(metadata.st_atime_ns, metadata.st_mtime_ns))
    with pytest.raises(topology.PythonImportTopologyChangedError):
        owner.validate()
    expected = str(source) if mutation == "add" else None
    assert _cpython_origin("before", [tmp_path]) == expected


@pytest.mark.skipif(os.name == "nt", reason="POSIX listed-entry probe")
def test_listed_non_link_module_is_fenced_against_link_retarget(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    root = tmp_path.resolve()
    source = root / "member.py"
    source.write_text("VALUE = 1\n", encoding="utf-8")
    target = root / "other.py"
    target.write_text("VALUE = 2\n", encoding="utf-8")
    monkeypatch.setattr(topology, "DIGEST_RACY_WINDOW_NS", 0)
    owner = topology.PythonImportTopology()
    assert owner.source_child_names(root) == {"member", "other"}
    probe = owner.probe(source)
    assert probe is not None and probe.path == source
    info = root.stat()
    source.unlink()
    source.symlink_to(target)
    os.utime(root, ns=(info.st_atime_ns, info.st_mtime_ns))
    assert _cpython_origin("member", [root]) == str(source)
    assert source.resolve() == target
    with pytest.raises(topology.PythonImportTopologyChangedError):
        owner.validate()


@pytest.mark.skipif(os.name == "nt", reason="POSIX directory search permissions")
def test_listed_module_still_requires_search_permission(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    root = tmp_path.resolve()
    child = root / "member.py"
    child.write_text("VALUE = 1\n", encoding="utf-8")
    monkeypatch.setattr(topology, "DIGEST_RACY_WINDOW_NS", 0)
    root.chmod(0o400)
    try:
        try:
            child.lstat()
        except PermissionError:
            pass
        else:
            pytest.skip("process can search directories without execute permission")
        owner = topology.PythonImportTopology()
        assert owner.source_child_names(root) == {"member"}
        with pytest.raises(PermissionError):
            owner.probe(child)
    finally:
        root.chmod(0o700)


@pytest.mark.parametrize("policy", ["racy", "windows", "unavailable_change_time"])
def test_coarse_directory_metadata_never_certifies_stale_child_names(
    tmp_path, monkeypatch, policy
):
    if policy == "windows":
        # Change only this module's platform view; pathlib keeps the real host.
        monkeypatch.setattr(
            topology, "os", SimpleNamespace(name="nt", path=os.path, scandir=os.scandir)
        )
        monkeypatch.setattr(topology, "DIGEST_RACY_WINDOW_NS", 0)
    elif policy == "racy":
        monkeypatch.setattr(topology, "DIGEST_RACY_WINDOW_NS", 10**30)
    else:
        monkeypatch.setattr(topology, "content_change_time_ns", lambda *_args: None)
    real_state = topology._directory_state
    frozen = real_state(tmp_path)
    monkeypatch.setattr(
        topology,
        "_directory_state",
        lambda path: frozen if path == tmp_path else real_state(path),
    )
    owner = topology.PythonImportTopology()
    assert python_package_child_names((tmp_path,), import_topology=owner) == set()
    added = tmp_path / "added.py"
    added.write_text("pass\n", encoding="utf-8")
    assert _cpython_origin("added", [tmp_path]) == str(added)
    with pytest.raises(topology.PythonImportTopologyChangedError):
        owner.validate()


def test_unrelated_build_output_does_not_change_a_single_name_lookup(tmp_path):
    source = tmp_path / "item.py"
    source.write_text("pass\n", encoding="utf-8")
    cache = module_resolution._ModuleResolutionCache()
    assert (
        module_resolution._resolve_module_path(
            "item",
            [tmp_path],
            import_topology=cache.import_topology,
            module_root_aliases=cache.module_root_aliases,
        )
        == source
    )
    (tmp_path / "build-output").mkdir()
    (tmp_path / "unrelated.log").write_text("diagnostic\n", encoding="utf-8")
    cache.import_topology.validate()
    assert (
        module_resolution._resolve_module_path(
            "item",
            [tmp_path],
            import_topology=cache.import_topology,
            module_root_aliases=cache.module_root_aliases,
        )
        == source
    )


@pytest.mark.parametrize("output", ["binary", "package"])
def test_only_a_package_named_like_a_module_changes_its_lookup(tmp_path, output):
    """A build publishes `item` beside `item.py`; only a directory can shadow it."""
    source = tmp_path / "item.py"
    source.write_text("pass\n", encoding="utf-8")
    cache = module_resolution._ModuleResolutionCache()
    assert (
        module_resolution._resolve_module_path(
            "item",
            [tmp_path],
            import_topology=cache.import_topology,
            module_root_aliases=cache.module_root_aliases,
        )
        == source
    )
    metadata = tmp_path.stat()
    shadow = tmp_path / "item"
    if output == "binary":
        shadow.write_bytes(b"\x7fELF published program")
    else:
        shadow.mkdir()
        (shadow / "__init__.py").write_text("pass\n", encoding="utf-8")
    os.utime(tmp_path, ns=(metadata.st_atime_ns, metadata.st_mtime_ns))
    # CPython's FileFinder is the oracle: a file named `item` binds nothing.
    expected = source if output == "binary" else shadow / "__init__.py"
    assert _cpython_origin("item", [tmp_path]) == str(expected)
    if output == "binary":
        cache.import_topology.validate()
    else:
        with pytest.raises(topology.PythonImportTopologyChangedError):
            cache.import_topology.validate()


@pytest.mark.parametrize("alias", [False, True])
def test_root_alias_retarget_is_not_hidden_by_identical_source_bytes(
    tmp_path, monkeypatch, alias
):
    roots = [tmp_path / "first", tmp_path / "second"]
    for root in roots:
        root.mkdir()
        (root / "item.py").write_text("VALUE = 1\n", encoding="utf-8")
    selected = tmp_path / "selected"
    try:
        selected.symlink_to(roots[0], target_is_directory=True)
    except OSError as exc:
        pytest.skip(f"host cannot create directory alias: {exc}")
    if alias:
        monkeypatch.setenv("MOLT_MODULE_ROOTS", f"chosen={selected}")
    cache = module_resolution._ModuleResolutionCache()
    name = "chosen.item" if alias else "item"
    assert (
        module_resolution._resolve_module_path(
            name,
            [selected],
            import_topology=cache.import_topology,
            module_root_aliases=cache.module_root_aliases,
        )
        is not None
    )
    selected.unlink()
    selected.symlink_to(roots[1], target_is_directory=True)
    assert _cpython_origin("item", [selected]) == str(selected / "item.py")
    with pytest.raises(topology.PythonImportTopologyChangedError):
        cache.import_topology.validate()


def test_local_tooling_resolver_misses_use_same_topology_owner(tmp_path):
    resolver = LocalPythonModuleResolver((tmp_path,))
    assert resolver.source_for_module("later") is None
    source = tmp_path / "later.py"
    source.write_text("pass\n", encoding="utf-8")
    assert _cpython_origin("later", [tmp_path]) == str(source)
    with pytest.raises(topology.PythonImportTopologyChangedError):
        resolver.import_topology.validate()
    assert LocalPythonModuleResolver((tmp_path,)).source_for_module("later") == source


def test_exact_name_queries_share_one_listing_without_walking_subtrees(
    tmp_path, monkeypatch
):
    for index in range(12):
        (tmp_path / f"member{index}.py").write_text("pass\n", encoding="utf-8")
    untouched = tmp_path / "unrelated"
    untouched.mkdir()
    (untouched / "nested.py").write_text("pass\n", encoding="utf-8")
    reads = []
    real_scandir = topology.os.scandir

    def record(path):
        reads.append(Path(path))
        return real_scandir(path)

    # A private os view keeps the probe off other threads' directory scans.
    install_module_os_view(monkeypatch, topology)
    monkeypatch.setattr(topology.os, "scandir", record)
    cache = module_resolution._ModuleResolutionCache()
    for index in range(12):
        assert (
            module_resolution._resolve_module_path(
                f"member{index}",
                [tmp_path],
                import_topology=cache.import_topology,
                module_root_aliases=cache.module_root_aliases,
            )
            == tmp_path / f"member{index}.py"
        )
    assert reads == [tmp_path]
    cache.import_topology.validate()
    assert untouched not in reads


def test_regular_package_wins_module_and_later_namespace_portions(tmp_path):
    roots = [tmp_path / "first", tmp_path / "second"]
    for root in roots:
        (root / "pkg").mkdir(parents=True)
    initializer = roots[0] / "pkg" / "__init__.py"
    initializer.write_text("pass\n", encoding="utf-8")
    (roots[0] / "pkg.py").write_text("pass\n", encoding="utf-8")
    child = roots[0] / "pkg" / "child.py"
    child.write_text("pass\n", encoding="utf-8")
    (roots[1] / "pkg" / "other.py").write_text("pass\n", encoding="utf-8")
    cache = module_resolution._ModuleResolutionCache()
    resolver = module_resolution._python_module_resolver(
        tuple(roots), cache.import_topology
    )
    assert _cpython_origin("pkg", roots) == str(initializer)
    assert _cpython_origin("pkg.child", roots) == str(child)
    assert _cpython_origin("pkg.other", roots) is None
    assert resolver.source_for_module("pkg") == initializer
    assert resolver.source_for_module("pkg.child") == child
    assert resolver.source_for_module("pkg.other") is None
    assert resolver.package_locations("pkg") == (roots[0] / "pkg",)
    cache.import_topology.validate()


def test_symlink_parent_selector_keeps_filesystem_traversal_order(
    tmp_path: Path,
) -> None:
    base = tmp_path / "base"
    elsewhere = tmp_path / "elsewhere"
    base.mkdir()
    (elsewhere / "deep").mkdir(parents=True)
    link = base / "link"
    try:
        link.symlink_to(elsewhere / "deep", target_is_directory=True)
    except OSError as exc:
        pytest.skip(f"symlinks unavailable: {exc}")
    expected = elsewhere / "owner.py"
    expected.write_text("VALUE = 1\n", encoding="utf-8")
    (base / "owner.py").write_text("VALUE = 2\n", encoding="utf-8")
    root = link / ".."
    cache = module_resolution._ModuleResolutionCache()
    selected = module_resolution._resolve_module_path(
        "owner",
        [root],
        import_topology=cache.import_topology,
        module_root_aliases=cache.module_root_aliases,
    )
    assert selected == Path(_cpython_origin("owner", [root])).resolve() == expected
    cache.import_topology.validate()
    other = tmp_path / "other"
    (other / "deep").mkdir(parents=True)
    (other / "owner.py").write_text("VALUE = 1\n", encoding="utf-8")
    link.unlink()
    link.symlink_to(other / "deep", target_is_directory=True)
    with pytest.raises(topology.PythonImportTopologyChangedError):
        cache.import_topology.validate()
