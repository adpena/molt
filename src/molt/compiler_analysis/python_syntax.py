"""Shared AST syntax admission and source-only version-delta metadata.

CPython's feature_version is best effort. Neither a parsed AST nor this
minimum-version gate attests implementation or target execution support.
"""

from __future__ import annotations

import ast
from dataclasses import dataclass
from enum import Enum
from typing import Literal


class PythonSyntaxFamily(str, Enum):
    COMPREHENSION_UNPACKING = "comprehension-unpacking"
    LAZY_IMPORTS = "lazy-imports"


@dataclass(frozen=True)
class PythonSyntaxDelta:
    family: PythonSyntaxFamily
    minimum_version: tuple[int, int]
    pep_url: str
    disposition: Literal["minimum-version-gated", "unsupported"]
    witness_paths: tuple[str, ...]


_COMPREHENSION_UNPACKING = PythonSyntaxDelta(
    PythonSyntaxFamily.COMPREHENSION_UNPACKING,
    (3, 15),
    "https://peps.python.org/pep-0798/",
    "minimum-version-gated",
    ("tests/cli/test_cli_target_python.py", "tests/test_python_binding_flow.py"),
)
_LAZY_IMPORTS = PythonSyntaxDelta(
    PythonSyntaxFamily.LAZY_IMPORTS,
    (3, 15),
    "https://peps.python.org/pep-0810/",
    "minimum-version-gated",
    ("tests/cli/test_cli_target_python.py", "tests/test_python_binding_flow.py"),
)
PYTHON_SYNTAX_DELTAS = (_COMPREHENSION_UNPACKING, _LAZY_IMPORTS)
PYTHON_SYNTAX_NODE_TYPES = (
    ast.ListComp,
    ast.SetComp,
    ast.DictComp,
    ast.GeneratorExp,
    ast.Import,
    ast.ImportFrom,
)


_SyntaxNode = (
    ast.ListComp
    | ast.SetComp
    | ast.DictComp
    | ast.GeneratorExp
    | ast.Import
    | ast.ImportFrom
)


def _syntax_error(node: _SyntaxNode, filename: str | None, message: str) -> SyntaxError:
    end = getattr(node, "end_col_offset", None)
    return SyntaxError(
        message,
        (
            filename,
            getattr(node, "lineno", 1),
            getattr(node, "col_offset", 0) + 1,
            None,
            getattr(node, "end_lineno", None),
            end + 1 if end is not None else None,
        ),
    )


def require_eager_python_syntax(
    node: _SyntaxNode, target_python: tuple[int, int]
) -> None:
    """An eager consumer must never turn first use into an import at declaration."""
    if (
        require_python_syntax_target(node, target_python)
        is PythonSyntaxFamily.LAZY_IMPORTS
    ):
        raise _syntax_error(
            node, None, "lazy imports (PEP 810) require Rust ownership of the module"
        )


def require_python_syntax_target(
    node: _SyntaxNode, target_python: tuple[int, int], *, filename: str | None = None
) -> PythonSyntaxFamily | None:
    if isinstance(node, (ast.Import, ast.ImportFrom)):
        lazy = getattr(node, "is_lazy", None)
        if lazy is not None and (type(lazy) not in (bool, int) or lazy not in (0, 1)):
            raise _syntax_error(node, filename, "invalid import is_lazy metadata")
        if not lazy:
            return None
        if isinstance(node, ast.ImportFrom) and any(
            alias.name == "*" for alias in node.names
        ):
            raise _syntax_error(node, filename, "lazy from ... import * is not allowed")
        if target_python < _LAZY_IMPORTS.minimum_version:
            minimum = ".".join(map(str, _LAZY_IMPORTS.minimum_version))
            raise _syntax_error(
                node,
                filename,
                f"lazy imports require Python {minimum} or newer (PEP 810)",
            )
        return _LAZY_IMPORTS.family
    expanded = (
        node.value is None
        if isinstance(node, ast.DictComp)
        else isinstance(node.elt, ast.Starred)
    )
    if target_python < _COMPREHENSION_UNPACKING.minimum_version and expanded:
        message = (
            "dict unpacking cannot be used in dict comprehension"
            if isinstance(node, ast.DictComp)
            else "iterable unpacking cannot be used in comprehension"
        )
        raise _syntax_error(node, filename, message)
    return _COMPREHENSION_UNPACKING.family if expanded else None
