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

codecs_jp = types.ModuleType("_codecs_jp")
codecs_jp.getcodec = lambda name: _Codec()
sys.modules["_codecs_jp"] = codecs_jp

codecs_hk = types.ModuleType("_codecs_hk")
codecs_hk.getcodec = lambda name: _Codec()
sys.modules["_codecs_hk"] = codecs_hk

big5hkscs_mod = _load_module("molt_test_big5hkscs", {str(resolver._stdlib_source("encodings.big5hkscs", STDLIB_ROOT))!r})
gb2312_mod = _load_module("molt_test_gb2312", {str(resolver._stdlib_source("encodings.gb2312", STDLIB_ROOT))!r})
euc_jp_mod = _load_module("molt_test_euc_jp", {str(resolver._stdlib_source("encodings.euc_jp", STDLIB_ROOT))!r})
mac_turkish_mod = _load_module("molt_test_mac_turkish", {str(resolver._stdlib_source("encodings.mac_turkish", STDLIB_ROOT))!r})
utf_32_be_mod = _load_module("molt_test_utf_32_be", {str(resolver._stdlib_source("encodings.utf_32_be", STDLIB_ROOT))!r})
mac_croatian_mod = _load_module("molt_test_mac_croatian", {str(resolver._stdlib_source("encodings.mac_croatian", STDLIB_ROOT))!r})
iso8859_7_mod = _load_module("molt_test_iso8859_7", {str(resolver._stdlib_source("encodings.iso8859_7", STDLIB_ROOT))!r})
iso8859_11_mod = _load_module("molt_test_iso8859_11", {str(resolver._stdlib_source("encodings.iso8859_11", STDLIB_ROOT))!r})
cp720_mod = _load_module("molt_test_cp720", {str(resolver._stdlib_source("encodings.cp720", STDLIB_ROOT))!r})
gb18030_mod = _load_module("molt_test_gb18030", {str(resolver._stdlib_source("encodings.gb18030", STDLIB_ROOT))!r})

checks = {{
    "big5hkscs": big5hkscs_mod.getregentry().name == "big5hkscs" and "molt_capabilities_has" not in big5hkscs_mod.__dict__,
    "gb2312": gb2312_mod.getregentry().name == "gb2312" and "molt_capabilities_has" not in gb2312_mod.__dict__,
    "euc_jp": euc_jp_mod.getregentry().name == "euc_jp" and "molt_capabilities_has" not in euc_jp_mod.__dict__,
    "mac_turkish": mac_turkish_mod.getregentry().name == "mac-turkish" and "molt_capabilities_has" not in mac_turkish_mod.__dict__,
    "utf_32_be": utf_32_be_mod.getregentry().name == "utf-32-be" and "molt_capabilities_has" not in utf_32_be_mod.__dict__,
    "mac_croatian": mac_croatian_mod.getregentry().name == "mac-croatian" and "molt_capabilities_has" not in mac_croatian_mod.__dict__,
    "iso8859_7": iso8859_7_mod.getregentry().name == "iso8859-7" and "molt_capabilities_has" not in iso8859_7_mod.__dict__,
    "iso8859_11": iso8859_11_mod.getregentry().name == "iso8859-11" and "molt_capabilities_has" not in iso8859_11_mod.__dict__,
    "cp720": cp720_mod.getregentry().name == "cp720" and "molt_capabilities_has" not in cp720_mod.__dict__,
    "gb18030": gb18030_mod.getregentry().name == "gb18030" and "molt_capabilities_has" not in gb18030_mod.__dict__,
}}

for key in sorted(checks):
    print(f"CHECK|{{key}}|{{checks[key]}}")
"""


@pytest.mark.usefixtures("host_syntax_facts")
def test_public_intrinsic_surface_batch_ac() -> None:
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
        "big5hkscs": "True",
        "cp720": "True",
        "euc_jp": "True",
        "gb18030": "True",
        "gb2312": "True",
        "iso8859_11": "True",
        "iso8859_7": "True",
        "mac_croatian": "True",
        "mac_turkish": "True",
        "utf_32_be": "True",
    }
