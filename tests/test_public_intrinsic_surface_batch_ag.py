from __future__ import annotations

import sys
from pathlib import Path

import pytest

from tests.surface_process_guard import run_surface_test_process


REPO_ROOT = Path(__file__).resolve().parents[1]


def _probe() -> str:
    from tools.check_stdlib_intrinsics import provider_paths

    sources = provider_paths()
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


install_registry()

cp273_mod = _load_module("molt_test_cp273", {str(sources["encodings.cp273"])!r})
cp856_mod = _load_module("molt_test_cp856", {str(sources["encodings.cp856"])!r})
cp875_mod = _load_module("molt_test_cp875", {str(sources["encodings.cp875"])!r})
latin_1_mod = _load_module("molt_test_latin_1", {str(sources["encodings.latin_1"])!r})
mac_arabic_mod = _load_module("molt_test_mac_arabic", {str(sources["encodings.mac_arabic"])!r})
mac_farsi_mod = _load_module("molt_test_mac_farsi", {str(sources["encodings.mac_farsi"])!r})
mac_greek_mod = _load_module("molt_test_mac_greek", {str(sources["encodings.mac_greek"])!r})
mac_iceland_mod = _load_module("molt_test_mac_iceland", {str(sources["encodings.mac_iceland"])!r})
mac_latin2_mod = _load_module("molt_test_mac_latin2", {str(sources["encodings.mac_latin2"])!r})
mac_romanian_mod = _load_module("molt_test_mac_romanian", {str(sources["encodings.mac_romanian"])!r})

checks = {{
    "cp273": cp273_mod.getregentry().name == "cp273" and "molt_capabilities_has" not in cp273_mod.__dict__,
    "cp856": cp856_mod.getregentry().name == "cp856" and "molt_capabilities_has" not in cp856_mod.__dict__,
    "cp875": cp875_mod.getregentry().name == "cp875" and "molt_capabilities_has" not in cp875_mod.__dict__,
    "latin_1": latin_1_mod.getregentry().name == "iso8859-1" and "molt_capabilities_has" not in latin_1_mod.__dict__,
    "mac_arabic": mac_arabic_mod.getregentry().name == "mac-arabic" and "molt_capabilities_has" not in mac_arabic_mod.__dict__,
    "mac_farsi": mac_farsi_mod.getregentry().name == "mac-farsi" and "molt_capabilities_has" not in mac_farsi_mod.__dict__,
    "mac_greek": mac_greek_mod.getregentry().name == "mac-greek" and "molt_capabilities_has" not in mac_greek_mod.__dict__,
    "mac_iceland": mac_iceland_mod.getregentry().name == "mac-iceland" and "molt_capabilities_has" not in mac_iceland_mod.__dict__,
    "mac_latin2": mac_latin2_mod.getregentry().name == "mac-latin2" and "molt_capabilities_has" not in mac_latin2_mod.__dict__,
    "mac_romanian": mac_romanian_mod.getregentry().name == "mac-romanian" and "molt_capabilities_has" not in mac_romanian_mod.__dict__,
}}

for key in sorted(checks):
    print(f"CHECK|{{key}}|{{checks[key]}}")
"""


@pytest.mark.usefixtures("host_syntax_facts")
def test_public_intrinsic_surface_batch_ag() -> None:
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
        "cp273": "True",
        "cp856": "True",
        "cp875": "True",
        "latin_1": "True",
        "mac_arabic": "True",
        "mac_farsi": "True",
        "mac_greek": "True",
        "mac_iceland": "True",
        "mac_latin2": "True",
        "mac_romanian": "True",
    }
