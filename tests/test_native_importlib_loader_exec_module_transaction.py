"""A linked binary runs a SourceFileLoader body with its source file gone.

The body is compiled in; a differential cannot delete the source between
build and run, so this artifact check stays here (nightly slow cell)."""

from __future__ import annotations

import importlib.util
import sys
from pathlib import Path

import pytest


_HELPER_PATH = Path(__file__).with_name("test_native_import_bootstrap_regressions.py")
_HELPER_SPEC = importlib.util.spec_from_file_location(
    "_molt_native_import_bootstrap_helpers_for_loader_exec_transaction",
    _HELPER_PATH,
)
assert _HELPER_SPEC is not None
assert _HELPER_SPEC.loader is not None
_HELPERS = importlib.util.module_from_spec(_HELPER_SPEC)
sys.modules[_HELPER_SPEC.name] = _HELPERS
_HELPER_SPEC.loader.exec_module(_HELPERS)

ROOT = _HELPERS.ROOT
_build_native_binary_with_env = _HELPERS._build_native_binary_with_env
run_native_test_process = _HELPERS.run_native_test_process


@pytest.mark.slow
def test_native_sourcefileloader_exec_module_is_source_free_after_link(
    tmp_path: Path,
) -> None:
    module_path = tmp_path / "runtime_site" / "sealed_loader_target.py"
    out_path, env = _build_native_binary_with_env(
        tmp_path,
        (
            "import importlib.util\n"
            f"path = {str(module_path)!r}\n"
            "spec = importlib.util.spec_from_file_location('sealed_loader_target', path)\n"
            "module = importlib.util.module_from_spec(spec)\n"
            "spec.loader.exec_module(module)\n"
            "print(module.value)\n"
        ),
        "sourcefileloader_exec_source_free",
        session_id="pytest-native-importlib-loader-exec-source-free",
        backend="cranelift",
        source_relpath="main.py",
        extra_files={"runtime_site/sealed_loader_target.py": "value = 707\n"},
        extra_build_args=["--stdlib-profile", "full"],
    )
    module_path.unlink()
    run = run_native_test_process(
        [str(out_path)],
        cwd=ROOT,
        env=env,
        capture_output=True,
        text=True,
        timeout=60,
    )
    assert run.returncode == 0, run.stdout + run.stderr
    assert run.stdout.strip() == "707"
