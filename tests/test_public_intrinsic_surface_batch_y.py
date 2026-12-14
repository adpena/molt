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


class _Codec:
    def encode(self, text, errors="strict"):
        return (text.encode("utf-8"), len(text))

    def decode(self, data, errors="strict"):
        return (bytes(data).decode("utf-8", "replace"), len(data))


codecs_cn = types.ModuleType("_codecs_cn")
codecs_cn.getcodec = lambda name: _Codec()
sys.modules["_codecs_cn"] = codecs_cn

koi8_t_mod = _load_module("molt_test_koi8_t", {str(resolver._stdlib_source("encodings.koi8_t", STDLIB_ROOT))!r})
utf_8_sig_mod = _load_module("molt_test_utf_8_sig", {str(resolver._stdlib_source("encodings.utf_8_sig", STDLIB_ROOT))!r})
cp864_mod = _load_module("molt_test_cp864", {str(resolver._stdlib_source("encodings.cp864", STDLIB_ROOT))!r})
kz1048_mod = _load_module("molt_test_kz1048", {str(resolver._stdlib_source("encodings.kz1048", STDLIB_ROOT))!r})
mac_cyrillic_mod = _load_module("molt_test_mac_cyrillic", {str(resolver._stdlib_source("encodings.mac_cyrillic", STDLIB_ROOT))!r})
cp866_mod = _load_module("molt_test_cp866", {str(resolver._stdlib_source("encodings.cp866", STDLIB_ROOT))!r})
cp1258_mod = _load_module("molt_test_cp1258", {str(resolver._stdlib_source("encodings.cp1258", STDLIB_ROOT))!r})
hz_mod = _load_module("molt_test_hz", {str(resolver._stdlib_source("encodings.hz", STDLIB_ROOT))!r})
utf_16_be_mod = _load_module("molt_test_utf_16_be", {str(resolver._stdlib_source("encodings.utf_16_be", STDLIB_ROOT))!r})
cp862_mod = _load_module("molt_test_cp862", {str(resolver._stdlib_source("encodings.cp862", STDLIB_ROOT))!r})

checks = {{
    "koi8_t": koi8_t_mod.getregentry().name == "koi8-t" and "molt_capabilities_has" not in koi8_t_mod.__dict__,
    "utf_8_sig": utf_8_sig_mod.getregentry().name == "utf-8-sig" and "molt_capabilities_has" not in utf_8_sig_mod.__dict__,
    "cp864": cp864_mod.getregentry().name == "cp864" and "molt_capabilities_has" not in cp864_mod.__dict__,
    "kz1048": kz1048_mod.getregentry().name == "kz1048" and "molt_capabilities_has" not in kz1048_mod.__dict__,
    "mac_cyrillic": mac_cyrillic_mod.getregentry().name == "mac-cyrillic" and "molt_capabilities_has" not in mac_cyrillic_mod.__dict__,
    "cp866": cp866_mod.getregentry().name == "cp866" and "molt_capabilities_has" not in cp866_mod.__dict__,
    "cp1258": cp1258_mod.getregentry().name == "cp1258" and "molt_capabilities_has" not in cp1258_mod.__dict__,
    "hz": hz_mod.getregentry().name == "hz" and "molt_capabilities_has" not in hz_mod.__dict__,
    "utf_16_be": utf_16_be_mod.getregentry().name == "utf-16-be" and "molt_capabilities_has" not in utf_16_be_mod.__dict__,
    "cp862": cp862_mod.getregentry().name == "cp862" and "molt_capabilities_has" not in cp862_mod.__dict__,
}}

for key in sorted(checks):
    print(f"CHECK|{{key}}|{{checks[key]}}")
"""


@pytest.mark.usefixtures("host_syntax_facts")
def test_public_intrinsic_surface_batch_y() -> None:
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
        "cp1258": "True",
        "cp862": "True",
        "cp864": "True",
        "cp866": "True",
        "hz": "True",
        "koi8_t": "True",
        "kz1048": "True",
        "mac_cyrillic": "True",
        "utf_16_be": "True",
        "utf_8_sig": "True",
    }
