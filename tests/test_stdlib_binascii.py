from __future__ import annotations

import binascii as py_binascii
import importlib.util
from pathlib import Path
import sys
from types import ModuleType

from tests.stdlib_intrinsic_registry import intrinsic_registry, public_intrinsics


_SOURCE = (
    Path(__file__).resolve().parents[1] / "src" / "molt" / "stdlib" / "binascii.py"
)
_MODULE_NAME = "_molt_test_stdlib_binascii"


def _load_molt_binascii():
    spec = importlib.util.spec_from_file_location(_MODULE_NAME, _SOURCE)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[_MODULE_NAME] = module
    try:
        spec.loader.exec_module(module)
    except BaseException:
        sys.modules.pop(_MODULE_NAME, None)
        raise
    return module


def test_public_bindings_use_canonical_cpython_exceptions_and_intrinsics():
    registry = {
        "molt_binascii_error_type": lambda: py_binascii.Error,
        "molt_binascii_incomplete_type": lambda: py_binascii.Incomplete,
        # The order that the module unpacks.
        "molt_binascii_alphabets": lambda: tuple(
            getattr(py_binascii, f"{name}_ALPHABET")
            for name in (
                "BASE64",
                "URLSAFE_BASE64",
                "CRYPT",
                "UU",
                "BINHEX",
                "BASE85",
                "ASCII85",
                "Z85",
                "BASE32",
                "BASE32HEX",
            )
        ),
        **public_intrinsics(py_binascii),
    }
    with intrinsic_registry(registry):
        module = _load_molt_binascii()

    try:
        assert module.Error is py_binascii.Error
        assert module.Incomplete is py_binascii.Incomplete
        assert module.Error.__bases__ == (ValueError,)
        assert module.Incomplete.__bases__ == (Exception,)
        assert issubclass(module.Error, ValueError)
        assert issubclass(module.Incomplete, Exception)
        assert not issubclass(module.Incomplete, module.Error)

        def public(namespace: ModuleType) -> dict[str, object]:
            return {
                name: value
                for name, value in vars(namespace).items()
                if not name.startswith("__")
            }

        assert public(module) == public(py_binascii)
    finally:
        sys.modules.pop(_MODULE_NAME, None)
