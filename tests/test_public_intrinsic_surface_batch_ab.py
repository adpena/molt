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

cp850_mod = _load_module("molt_test_cp850", {str(sources["encodings.cp850"])!r})
cp855_mod = _load_module("molt_test_cp855", {str(sources["encodings.cp855"])!r})
cp858_mod = _load_module("molt_test_cp858", {str(sources["encodings.cp858"])!r})
cp861_mod = _load_module("molt_test_cp861", {str(sources["encodings.cp861"])!r})
cp857_mod = _load_module("molt_test_cp857", {str(sources["encodings.cp857"])!r})
cp860_mod = _load_module("molt_test_cp860", {str(sources["encodings.cp860"])!r})
cp863_mod = _load_module("molt_test_cp863", {str(sources["encodings.cp863"])!r})
cp852_mod = _load_module("molt_test_cp852", {str(sources["encodings.cp852"])!r})
cp737_mod = _load_module("molt_test_cp737", {str(sources["encodings.cp737"])!r})
cp865_mod = _load_module("molt_test_cp865", {str(sources["encodings.cp865"])!r})

checks = {{
    "cp850": cp850_mod.getregentry().name == "cp850" and "molt_capabilities_has" not in cp850_mod.__dict__,
    "cp855": cp855_mod.getregentry().name == "cp855" and "molt_capabilities_has" not in cp855_mod.__dict__,
    "cp858": cp858_mod.getregentry().name == "cp858" and "molt_capabilities_has" not in cp858_mod.__dict__,
    "cp861": cp861_mod.getregentry().name == "cp861" and "molt_capabilities_has" not in cp861_mod.__dict__,
    "cp857": cp857_mod.getregentry().name == "cp857" and "molt_capabilities_has" not in cp857_mod.__dict__,
    "cp860": cp860_mod.getregentry().name == "cp860" and "molt_capabilities_has" not in cp860_mod.__dict__,
    "cp863": cp863_mod.getregentry().name == "cp863" and "molt_capabilities_has" not in cp863_mod.__dict__,
    "cp852": cp852_mod.getregentry().name == "cp852" and "molt_capabilities_has" not in cp852_mod.__dict__,
    "cp737": cp737_mod.getregentry().name == "cp737" and "molt_capabilities_has" not in cp737_mod.__dict__,
    "cp865": cp865_mod.getregentry().name == "cp865" and "molt_capabilities_has" not in cp865_mod.__dict__,
}}

for key in sorted(checks):
    print(f"CHECK|{{key}}|{{checks[key]}}")
"""


@pytest.mark.usefixtures("host_syntax_facts")
def test_public_intrinsic_surface_batch_ab() -> None:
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
        "cp737": "True",
        "cp850": "True",
        "cp852": "True",
        "cp855": "True",
        "cp857": "True",
        "cp858": "True",
        "cp860": "True",
        "cp861": "True",
        "cp863": "True",
        "cp865": "True",
    }
