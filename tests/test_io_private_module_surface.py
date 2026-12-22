from __future__ import annotations

from pathlib import Path

import pytest


REPO_ROOT = Path(__file__).resolve().parents[1]
STDLIB_ROOT = REPO_ROOT / "src" / "molt" / "stdlib"


@pytest.mark.parametrize("buffer_size", [8192, 131072])
def test_text_encoding_public_contract(buffer_size: int) -> None:
    """`_io` delegates to the runtime's CPython rule.

    The runtime implements `_io.text_encoding` (encoding, warning and stack
    level) and runtime tests prove it; here the wrapper must hand it the call
    unchanged, carry the CPython signature and import nothing.
    """
    import _io as native_io
    import importlib.util

    from tests.stdlib_intrinsic_registry import intrinsic_registry

    promotions = []
    calls = []

    def native_text_encoding(encoding, stacklevel):
        calls.append((encoding, stacklevel))
        return "native"

    hooks = {
        "molt_io_class": lambda name: getattr(native_io, name),
        "molt_io_default_buffer_size": lambda: buffer_size,
        "molt_io_text_encoding": native_text_encoding,
        "molt_io_open_code": native_io.open_code,
        "molt_builtin_class_lookup": lambda name: getattr(native_io, name),
        "molt_function_set_builtin": lambda function: promotions.append(function),
    }
    with intrinsic_registry(hooks):
        spec = importlib.util.spec_from_file_location(
            "_molt_io_text", STDLIB_ROOT / "_io.py"
        )
        private = importlib.util.module_from_spec(spec)
        private.open = native_io.open  # Existing native publication boundary.
        spec.loader.exec_module(private)
    assert promotions == [private.text_encoding]
    assert private.DEFAULT_BUFFER_SIZE == buffer_size
    assert (
        private.text_encoding.__text_signature__
        == "($module, encoding, stacklevel=2, /)"
    )
    # A core-closure facade binds intrinsics only; an import statement would
    # give every program the runtime import machinery (HF-F269).
    import ast

    tree = ast.parse((STDLIB_ROOT / "_io.py").read_text(encoding="utf-8"))
    assert [
        node
        for node in ast.walk(tree)
        if isinstance(node, (ast.Import, ast.ImportFrom))
        and not (isinstance(node, ast.ImportFrom) and node.module == "_intrinsics")
    ] == []

    sentinel = object()
    assert private.text_encoding(sentinel) == "native"
    assert private.text_encoding(None, sentinel) == "native"
    assert calls == [(sentinel, 2), (None, sentinel)]
    with pytest.raises(TypeError):
        private.text_encoding(encoding=None)
