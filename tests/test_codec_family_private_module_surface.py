from __future__ import annotations

import sys
from pathlib import Path

from tests.surface_process_guard import run_surface_test_process

import pytest


REPO_ROOT = Path(__file__).resolve().parents[1]
STDLIB_ROOT = REPO_ROOT / "src" / "molt" / "stdlib"


def _probe_source(module_name: str, module_path: Path) -> str:
    return f"""
from pathlib import Path
from tests.stdlib_intrinsic_registry import install_registry
from tools.import_file import load_module_from_path

install_registry()

# CPython also provides a built-in module with this import name.
# Exercise the same provider that the compiled families import.
load_module_from_path("_multibytecodec", Path({str(STDLIB_ROOT / "_multibytecodec.py")!r}))
module = load_module_from_path({module_name!r}, Path({str(module_path)!r}))

public_names = [
    name
    for name in sorted(dir(module))
    if not name.startswith("_") and name != "annotations"
]
for name in public_names:
    print(f"ROW|{{name}}")

codec = module.getcodec("utf-8")
encoded, enc_len = codec.encode("hello")
decoded, dec_len = codec.decode(encoded)
print("CHECK|" + str(
    "molt_capabilities_has" not in public_names
    and "getcodec" in public_names
    and encoded == b"hello"
    and enc_len == 5
    and decoded == "hello"
    and dec_len == 5
))
"""


def _run_probe(module_name: str, module_path: Path) -> tuple[list[str], bool]:
    proc = run_surface_test_process(
        [sys.executable, "-c", _probe_source(module_name, module_path)],
        cwd=REPO_ROOT,
        text=True,
        capture_output=True,
        check=True,
    )
    public_names: list[str] = []
    behavior_ok = False
    for line in proc.stdout.splitlines():
        prefix, *rest = line.split("|", 1)
        if prefix == "ROW":
            public_names.append(rest[0])
        elif prefix == "CHECK":
            behavior_ok = rest[0] == "True"
    return public_names, behavior_ok


@pytest.mark.parametrize(
    "module_name,module_path",
    [
        ("_molt_private_codecs_jp", STDLIB_ROOT / "_codecs_jp.py"),
        ("_molt_private_codecs_kr", STDLIB_ROOT / "_codecs_kr.py"),
        ("_molt_private_codecs_cn", STDLIB_ROOT / "_codecs_cn.py"),
        ("_molt_private_codecs_tw", STDLIB_ROOT / "_codecs_tw.py"),
        ("_molt_private_codecs_hk", STDLIB_ROOT / "_codecs_hk.py"),
        ("_molt_private_codecs_iso2022", STDLIB_ROOT / "_codecs_iso2022.py"),
    ],
)
def test_codec_family_private_surfaces_are_anchor_free(
    module_name: str, module_path: Path
) -> None:
    public_names, behavior_ok = _run_probe(module_name, module_path)
    assert "molt_capabilities_has" not in public_names
    assert behavior_ok is True
