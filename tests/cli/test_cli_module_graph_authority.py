from __future__ import annotations

import inspect

import molt.cli as cli
from molt.cli import module_graph
from molt.cli import wrapper_build

_MODULE_GRAPH_CORE_NAMES = (
    "_build_module_graph_metadata",
    "_collect_package_parents",
    "_materialize_import_plan",
    "_prepare_entry_module_graph",
)

_MODULE_GRAPH_CORE_DEFINITIONS = (
    "def _build_module_graph_metadata(",
    "def _collect_package_parents(",
    "def _materialize_import_plan(",
    "def _prepare_entry_module_graph(",
)


def test_cli_module_graph_core_authority_is_single_home() -> None:
    for name in _MODULE_GRAPH_CORE_NAMES:
        assert hasattr(module_graph, name), name
        assert not hasattr(cli, name), name

    cli_source = inspect.getsource(cli)
    for marker in _MODULE_GRAPH_CORE_DEFINITIONS:
        assert marker not in cli_source


def test_wrapper_defers_graph_and_cache_authority_to_the_build() -> None:
    source = inspect.getsource(wrapper_build)
    assert "cli._ModuleResolutionCache" not in source
    assert "cli._source_content_sha256" not in source
    assert "cli._stdlib_root_path" not in source
    assert "cli._discover_module_graph" not in source
    assert "_discover_module_graph(" not in source
    assert "_prepare_entry_module_graph(" not in source
    assert ".molt-run-cache.json" not in source
