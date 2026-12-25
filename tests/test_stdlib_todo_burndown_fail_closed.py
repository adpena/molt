"""zlib.Decompress.unused_data returns the bytes past the end of the stream.

It once returned b"" always. These cases load the shipped zlib module under
CPython with a stubbed _intrinsics module. The compiled program
tests/differential/stdlib/zlib_decompressobj_unused_data.py covers the runtime.
"""

from __future__ import annotations

import importlib.util
import sys
import types
from pathlib import Path

import pytest

REPO_ROOT = Path(__file__).resolve().parents[1]
STDLIB_ROOT = REPO_ROOT / "src" / "molt" / "stdlib"


def _install_intrinsics_stub(overrides: dict[str, object] | None = None) -> None:
    """Install a fake ``_intrinsics`` module.

    Any required intrinsic resolves to a placeholder callable unless an explicit
    override is supplied. Overrides let a test drive a specific intrinsic's
    return value (e.g. the unused_data bytes).
    """

    overrides = overrides or {}

    def _placeholder(name: str):
        # Module-level constant intrinsics (e.g. molt_zlib_def_buf_size) are
        # called at import time; return 0 so import succeeds. Behavioural
        # intrinsics under test are always supplied via ``overrides``.
        def _call(*_args, **_kwargs):
            return 0

        _call.__name__ = name
        return _call

    def _require_intrinsic(name: str, namespace: dict | None = None):
        value = overrides.get(name, _placeholder(name))
        if namespace is not None:
            namespace[name] = value
        return value

    module = types.ModuleType("_intrinsics")
    module.require_intrinsic = _require_intrinsic  # type: ignore[attr-defined]
    sys.modules["_intrinsics"] = module


def _load_stdlib_module(name: str, relpath: str) -> types.ModuleType:
    spec = importlib.util.spec_from_file_location(name, STDLIB_ROOT / relpath)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


@pytest.fixture()
def zlib_mod():
    captured: dict[str, object] = {}

    def _unused_data(error_class, handle):
        assert error_class is captured["error_class"]
        # Echo whatever the handle carries; the test seeds it below.
        return captured.get("unused", b"")

    _install_intrinsics_stub(
        {
            "molt_zlib_decompressobj_unused_data": _unused_data,
        }
    )
    mod = _load_stdlib_module("molt_test__zlib", "zlib.py")
    captured["error_class"] = mod.error
    mod._TEST_CAPTURED = captured  # type: ignore[attr-defined]
    yield mod
    sys.modules.pop("molt_test__zlib", None)
    sys.modules.pop("_intrinsics", None)


def test_unused_data_returns_intrinsic_bytes(zlib_mod) -> None:
    # Prove the property is wired to the real intrinsic and returns its bytes
    # verbatim (not a hardcoded b"").
    trailing = b"TRAILING-AFTER-STREAM"
    zlib_mod._TEST_CAPTURED["unused"] = trailing
    dec = zlib_mod.Decompress.__new__(zlib_mod.Decompress)
    dec._handle = 1234
    assert dec.unused_data == trailing


def test_unused_data_empty_when_no_trailing(zlib_mod) -> None:
    zlib_mod._TEST_CAPTURED["unused"] = b""
    dec = zlib_mod.Decompress.__new__(zlib_mod.Decompress)
    dec._handle = 1
    assert dec.unused_data == b""


def test_unused_data_keeps_declared_error_authority(zlib_mod) -> None:
    zlib_mod._TEST_CAPTURED["unused"] = b"tail"
    zlib_mod.error = RuntimeError
    dec = zlib_mod.Decompress.__new__(zlib_mod.Decompress)
    dec._handle = 1
    assert dec.unused_data == b"tail"
