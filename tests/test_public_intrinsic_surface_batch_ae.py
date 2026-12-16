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

cp424_mod = _load_module("molt_test_cp424", {str(sources["encodings.cp424"])!r})
cp1252_mod = _load_module("molt_test_cp1252", {str(sources["encodings.cp1252"])!r})
cp1253_mod = _load_module("molt_test_cp1253", {str(sources["encodings.cp1253"])!r})
iso8859_2_mod = _load_module("molt_test_iso8859_2", {str(sources["encodings.iso8859_2"])!r})
iso8859_3_mod = _load_module("molt_test_iso8859_3", {str(sources["encodings.iso8859_3"])!r})
iso8859_4_mod = _load_module("molt_test_iso8859_4", {str(sources["encodings.iso8859_4"])!r})
iso8859_6_mod = _load_module("molt_test_iso8859_6", {str(sources["encodings.iso8859_6"])!r})
iso8859_10_mod = _load_module("molt_test_iso8859_10", {str(sources["encodings.iso8859_10"])!r})
iso8859_14_mod = _load_module("molt_test_iso8859_14", {str(sources["encodings.iso8859_14"])!r})
iso8859_15_mod = _load_module("molt_test_iso8859_15", {str(sources["encodings.iso8859_15"])!r})

checks = {{
    "cp424": cp424_mod.getregentry().name == "cp424" and "molt_capabilities_has" not in cp424_mod.__dict__,
    "cp1252": cp1252_mod.getregentry().name == "cp1252" and "molt_capabilities_has" not in cp1252_mod.__dict__,
    "cp1253": cp1253_mod.getregentry().name == "cp1253" and "molt_capabilities_has" not in cp1253_mod.__dict__,
    "iso8859_2": iso8859_2_mod.getregentry().name == "iso8859-2" and "molt_capabilities_has" not in iso8859_2_mod.__dict__,
    "iso8859_3": iso8859_3_mod.getregentry().name == "iso8859-3" and "molt_capabilities_has" not in iso8859_3_mod.__dict__,
    "iso8859_4": iso8859_4_mod.getregentry().name == "iso8859-4" and "molt_capabilities_has" not in iso8859_4_mod.__dict__,
    "iso8859_6": iso8859_6_mod.getregentry().name == "iso8859-6" and "molt_capabilities_has" not in iso8859_6_mod.__dict__,
    "iso8859_10": iso8859_10_mod.getregentry().name == "iso8859-10" and "molt_capabilities_has" not in iso8859_10_mod.__dict__,
    "iso8859_14": iso8859_14_mod.getregentry().name == "iso8859-14" and "molt_capabilities_has" not in iso8859_14_mod.__dict__,
    "iso8859_15": iso8859_15_mod.getregentry().name == "iso8859-15" and "molt_capabilities_has" not in iso8859_15_mod.__dict__,
}}

for key in sorted(checks):
    print(f"CHECK|{{key}}|{{checks[key]}}")
"""


@pytest.mark.usefixtures("host_syntax_facts")
def test_public_intrinsic_surface_batch_ae() -> None:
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
        "cp1252": "True",
        "cp1253": "True",
        "cp424": "True",
        "iso8859_10": "True",
        "iso8859_14": "True",
        "iso8859_15": "True",
        "iso8859_2": "True",
        "iso8859_3": "True",
        "iso8859_4": "True",
        "iso8859_6": "True",
    }
