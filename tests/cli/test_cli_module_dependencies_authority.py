from __future__ import annotations

import inspect

import molt.cli as cli
from molt.cli import module_dependencies
from molt.cli import module_graph

_MODULE_DEPENDENCY_NAMES = (
    "_expand_module_chain",
    "_expand_module_chain_cached",
    "_module_dependencies_from_imports",
    "_module_dependency_closure",
    "_reverse_module_dependencies",
)

_MODULE_DEPENDENCY_DEFINITIONS = (
    "def _expand_module_chain(",
    "def _expand_module_chain_cached(",
    "def _module_dependencies_from_imports(",
    "def _module_dependency_closure(",
    "def _reverse_module_dependencies(",
)


def test_cli_module_dependencies_authority_is_single_home() -> None:
    for name in _MODULE_DEPENDENCY_NAMES:
        assert hasattr(module_dependencies, name)
        assert not hasattr(module_graph, name)
        assert not hasattr(cli, name)

    module_graph_source = inspect.getsource(module_graph)
    cli_source = inspect.getsource(cli)
    for marker in _MODULE_DEPENDENCY_DEFINITIONS:
        assert marker not in module_graph_source
        assert marker not in cli_source
