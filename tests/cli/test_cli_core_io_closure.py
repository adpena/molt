"""CPython io cannot seed Molt-only streaming or compiler package imports."""

from __future__ import annotations

import ast

import pytest

from tests.namespace_summary_test_support import seeded_admission
from tools.check_stdlib_intrinsics import provider_paths

from molt.compiler_analysis.python_import_scan import (
    SourceImportPurpose,
    _collect_imports_for_graph,
)
from molt.target_python_policy import SUPPORTED_TARGET_PYTHON_SHORT_VERSIONS
from molt.target_python import (
    _parse_target_python_version,
)

pytestmark = pytest.mark.usefixtures("host_syntax_facts")


@pytest.mark.parametrize("version", SUPPORTED_TARGET_PYTHON_SHORT_VERSIONS)
@pytest.mark.parametrize("module", ["io", "_io"])
def test_core_io_has_no_extension_or_compiler_dependency(
    version: str, module: str
) -> None:
    target_python = _parse_target_python_version(version)
    path = provider_paths(target_python)[module]
    source = path.read_text(encoding="utf-8")
    tree = ast.parse(source)
    # Full scans also cover deferred bodies and conservative reentrant branches.
    projection = _collect_imports_for_graph(
        tree,
        module_name=module,
        import_scan_mode="full",
        target_python=target_python,
        purpose=SourceImportPurpose.INVENTORY,
        ast_digest_admission=seeded_admission(
            source, tree, module_name=module, target_python=target_python
        ),
    )
    assert not {
        name for name in projection.imports if name.split(".")[0] in {"molt", "moltlib"}
    }
    assert not any(
        isinstance(node, (ast.FunctionDef, ast.ClassDef))
        and node.name in {"stream", "_StreamIter"}
        for node in tree.body
    )
