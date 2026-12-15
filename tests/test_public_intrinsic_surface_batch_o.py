from __future__ import annotations

import sys
from pathlib import Path

import pytest

from tests.surface_process_guard import run_surface_test_process


REPO_ROOT = Path(__file__).resolve().parents[1]
STDLIB_ROOT = REPO_ROOT / "src" / "molt" / "stdlib"


def _probe() -> str:
    from molt.cli.module_resolution import _ModuleResolutionCache

    resolver = _ModuleResolutionCache()
    return f"""
import codecs as _real_codecs
import importlib.util
import sys
import types
from tests.stdlib_intrinsic_registry import install_registry


def _load_module(name, path_text):
    spec = importlib.util.spec_from_file_location(name, path_text)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


install_registry()


mbc = types.ModuleType("_multibytecodec")
mbc.MultibyteIncrementalEncoder = type("MultibyteIncrementalEncoder", (), {{}})
mbc.MultibyteIncrementalDecoder = type("MultibyteIncrementalDecoder", (), {{}})
mbc.MultibyteStreamReader = type("MultibyteStreamReader", (), {{}})
mbc.MultibyteStreamWriter = type("MultibyteStreamWriter", (), {{}})
sys.modules["_multibytecodec"] = mbc

codecs_iso2022 = types.ModuleType("_codecs_iso2022")


class _Codec:
    def encode(self, text, errors="strict"):
        return (text.encode("utf-8"), len(text))

    def decode(self, data, errors="strict"):
        return (bytes(data).decode("utf-8"), len(data))


codecs_iso2022.getcodec = lambda name: _Codec()
sys.modules["_codecs_iso2022"] = codecs_iso2022

enc_charmap_mod = _load_module("molt_test_enc_charmap", {str(resolver._stdlib_source("encodings.charmap", STDLIB_ROOT))!r})
enc_iso2022_jp_mod = _load_module("molt_test_enc_iso2022_jp", {str(resolver._stdlib_source("encodings.iso2022_jp", STDLIB_ROOT))!r})
enc_iso8859_13_mod = _load_module("molt_test_enc_iso8859_13", {str(resolver._stdlib_source("encodings.iso8859_13", STDLIB_ROOT))!r})

charmap_info = enc_charmap_mod.getregentry()
iso2022_info = enc_iso2022_jp_mod.getregentry()

checks = {{
    "enc_charmap": (
        charmap_info.name == "charmap"
        and "molt_capabilities_has" not in enc_charmap_mod.__dict__
    ),
    "enc_iso2022_jp": (
        iso2022_info.name == "iso2022_jp"
        and "molt_capabilities_has" not in enc_iso2022_jp_mod.__dict__
    ),
    "enc_iso8859_13": (
        callable(enc_iso8859_13_mod.getregentry().encode)
        and "molt_capabilities_has" not in enc_iso8859_13_mod.__dict__
    ),
}}

for key in sorted(checks):
    print(f"CHECK|{{key}}|{{checks[key]}}")
"""


@pytest.mark.usefixtures("host_syntax_facts")
def test_public_intrinsic_surface_batch_o() -> None:
    proc = run_surface_test_process(
        [sys.executable, "-c", _probe()],
        cwd=REPO_ROOT,
        text=True,
        capture_output=True,
        check=True,
    )
    checks: dict[str, str] = {}
    for line in proc.stdout.splitlines():
        if line.startswith("CHECK|"):
            _, key, value = line.split("|", 2)
            checks[key] = value
    assert checks == {
        "enc_charmap": "True",
        "enc_iso2022_jp": "True",
        "enc_iso8859_13": "True",
    }
