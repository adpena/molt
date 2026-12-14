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
from tests.stdlib_intrinsic_registry import install_registry


def _load_module(name, path_text):
    spec = importlib.util.spec_from_file_location(name, path_text)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


install_registry({{
    "molt_quopri_encode": lambda data, quotetabs=False, header=False: bytes(data),
    "molt_quopri_decode": lambda data, header=False: bytes(data),
    "molt_uu_codec_encode": lambda data, filename=None, mode=None: bytes(data),
    "molt_uu_codec_decode": lambda data: bytes(data),
}})

quopri_mod = _load_module("molt_test_quopri_codec", {str(resolver._stdlib_source("encodings.quopri_codec", STDLIB_ROOT))!r})
bz2_mod = _load_module("molt_test_bz2_codec", {str(resolver._stdlib_source("encodings.bz2_codec", STDLIB_ROOT))!r})
hex_mod = _load_module("molt_test_hex_codec", {str(resolver._stdlib_source("encodings.hex_codec", STDLIB_ROOT))!r})
base64_mod = _load_module("molt_test_base64_codec", {str(resolver._stdlib_source("encodings.base64_codec", STDLIB_ROOT))!r})
uu_mod = _load_module("molt_test_uu_codec", {str(resolver._stdlib_source("encodings.uu_codec", STDLIB_ROOT))!r})
utf_16_le_mod = _load_module("molt_test_utf_16_le", {str(resolver._stdlib_source("encodings.utf_16_le", STDLIB_ROOT))!r})
utf_16_mod = _load_module("molt_test_utf_16", {str(resolver._stdlib_source("encodings.utf_16", STDLIB_ROOT))!r})
utf_8_mod = _load_module("molt_test_utf_8", {str(resolver._stdlib_source("encodings.utf_8", STDLIB_ROOT))!r})
utf_7_mod = _load_module("molt_test_utf_7", {str(resolver._stdlib_source("encodings.utf_7", STDLIB_ROOT))!r})
utf_32_le_mod = _load_module("molt_test_utf_32_le", {str(resolver._stdlib_source("encodings.utf_32_le", STDLIB_ROOT))!r})

checks = {{
    "quopri": quopri_mod.getregentry().name == "quopri"
    and "molt_quopri_encode" not in quopri_mod.__dict__
    and "molt_quopri_decode" not in quopri_mod.__dict__,
    "bz2": bz2_mod.getregentry().name == "bz2" and "molt_capabilities_has" not in bz2_mod.__dict__,
    "hex": hex_mod.getregentry().name == "hex" and "molt_capabilities_has" not in hex_mod.__dict__,
    "base64": base64_mod.getregentry().name == "base64" and "molt_capabilities_has" not in base64_mod.__dict__,
    "uu": uu_mod.getregentry().name == "uu"
    and "molt_capabilities_has" not in uu_mod.__dict__
    and "molt_uu_codec_encode" not in uu_mod.__dict__
    and "molt_uu_codec_decode" not in uu_mod.__dict__,
    "utf_16_le": utf_16_le_mod.getregentry().name == "utf-16-le" and "molt_capabilities_has" not in utf_16_le_mod.__dict__,
    "utf_16": utf_16_mod.getregentry().name == "utf-16" and "molt_capabilities_has" not in utf_16_mod.__dict__,
    "utf_8": utf_8_mod.getregentry().name == "utf-8" and "molt_capabilities_has" not in utf_8_mod.__dict__,
    "utf_7": utf_7_mod.getregentry().name == "utf-7" and "molt_capabilities_has" not in utf_7_mod.__dict__,
    "utf_32_le": utf_32_le_mod.getregentry().name == "utf-32-le" and "molt_capabilities_has" not in utf_32_le_mod.__dict__,
}}

for key in sorted(checks):
    print(f"CHECK|{{key}}|{{checks[key]}}")
"""


@pytest.mark.usefixtures("host_syntax_facts")
def test_public_intrinsic_surface_batch_af() -> None:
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
        "base64": "True",
        "bz2": "True",
        "hex": "True",
        "quopri": "True",
        "utf_16": "True",
        "utf_16_le": "True",
        "utf_32_le": "True",
        "utf_7": "True",
        "utf_8": "True",
        "uu": "True",
    }
