"""WASM size budget and tool availability tests.

The linked, optimized hello-world module must fit the WASM budget that
tools/binary_size_analysis.py owns, and wasm-ld / wasm-opt must be
available for the optimization pipeline.
"""

from __future__ import annotations

import os
import shutil
import sys
import tempfile
from pathlib import Path

import pytest
from tests.wasm_linked_runner import (
    _run_wasm_test_process,
    selected_wasm_ld,
    wasm_test_build_env,
)
from tools import binary_size_analysis, wasm_optimize

ROOT = Path(__file__).resolve().parents[1]
HELLO_PY = ROOT / "examples" / "hello.py"


def _molt_build_cmd() -> list[str]:
    return [sys.executable, "-m", "molt.cli", "build"]


# ---------------------------------------------------------------------------
# Tool availability tests
# ---------------------------------------------------------------------------


class TestWasmToolAvailability:
    """Verify that WASM optimization tools are detectable."""

    def test_wasm_ld_find(self) -> None:
        """The toolchain authority's wasm-ld runs and is LLD."""
        wasm_ld = selected_wasm_ld()
        assert wasm_ld.is_file()
        result = _run_wasm_test_process(
            [str(wasm_ld), "--version"],
            role="tool",
            cwd=ROOT,
            env=os.environ,
            timeout=10,
        )
        assert result.returncode == 0
        assert "LLD" in result.stdout or "lld" in result.stdout.lower()

    def test_wasm_opt_available(self) -> None:
        """The canonical optimizer discovery should find a readable binary."""
        wasm_opt = wasm_optimize.find_wasm_opt()
        if wasm_opt is None:
            pytest.skip("wasm-opt not found")
        assert Path(wasm_opt).is_file()

    def test_wasm_tools_available(self) -> None:
        """wasm-tools should be on PATH for symbol analysis."""
        wasm_tools = shutil.which("wasm-tools")
        if wasm_tools is None:
            pytest.skip("wasm-tools not found; install via cargo")
        result = _run_wasm_test_process(
            [wasm_tools, "--version"],
            role="tool",
            cwd=ROOT,
            env=os.environ,
            timeout=10,
        )
        assert result.returncode == 0


# ---------------------------------------------------------------------------
# Size threshold tests
# ---------------------------------------------------------------------------


def _build_wasm(source: Path, output_dir: Path) -> Path:
    """Build source to a linked WASM module and return its path.

    A failed build fails the test: skipping it would let a compiler regression
    read as green (HF-94).
    """
    env = wasm_test_build_env(ROOT, linked=True)
    cmd = _molt_build_cmd() + [
        str(source),
        "--target",
        "wasm",
        "--no-cache",
        "--require-linked",
        "--out-dir",
        str(output_dir),
    ]
    result = _run_wasm_test_process(
        cmd,
        role="tool",
        env=env,
        cwd=ROOT,
        timeout=300,
    )
    if result.returncode != 0:
        pytest.fail(
            f"WASM build of {source.name} failed (exit {result.returncode}):\n"
            f"{(result.stderr or '')[-2000:]}"
        )
    candidate = output_dir / "output_linked.wasm"
    if candidate.exists():
        return candidate
    pytest.fail(f"WASM build of {source.name} produced no output in {output_dir}")


def test_wasm_performance_build_uses_wasm_test_guard(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    source = tmp_path / "hello.py"
    source.write_text("print(42)\n", encoding="utf-8")
    out_dir = tmp_path / "out"
    out_dir.mkdir()
    captured: dict[str, object] = {}

    def fake_run(cmd, **kwargs):  # type: ignore[no-untyped-def]
        captured["cmd"] = list(cmd)
        captured["kwargs"] = kwargs
        (out_dir / "output_linked.wasm").write_bytes(b"\x00asm")
        return type("Result", (), {"returncode": 0, "stdout": "", "stderr": ""})()

    monkeypatch.setattr(sys.modules[__name__], "_run_wasm_test_process", fake_run)

    output = _build_wasm(source, out_dir)

    assert output == out_dir / "output_linked.wasm"
    assert captured["kwargs"]["cwd"] == ROOT
    assert captured["kwargs"]["timeout"] == 300


def _optimize_wasm_for_size(input_path: Path, output_path: Path) -> dict[str, object]:
    return wasm_optimize.optimize(
        input_path,
        output_path=output_path,
        level="Oz",
        extra_passes=("--strip-debug",),
        timeout=120,
    )


def test_wasm_performance_size_optimizer_uses_canonical_authority(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    input_path = tmp_path / "input.wasm"
    output_path = tmp_path / "output.wasm"
    input_path.write_bytes(b"\x00asm\x01\x00\x00\x00")
    captured: dict[str, object] = {}

    def fake_optimize(path, **kwargs):  # type: ignore[no-untyped-def]
        captured["path"] = path
        captured["kwargs"] = kwargs
        return {"ok": True, "error": ""}

    monkeypatch.setattr(wasm_optimize, "optimize", fake_optimize)

    result = _optimize_wasm_for_size(input_path, output_path)

    assert result["ok"] is True
    assert captured == {
        "path": input_path,
        "kwargs": {
            "output_path": output_path,
            "level": "Oz",
            "extra_passes": ("--strip-debug",),
            "timeout": 120,
        },
    }


class TestWasmSizeThresholds:
    """The optimized module fits the WASM size budget."""

    def test_linked_optimized_size(self) -> None:
        selected_wasm_ld()
        if wasm_optimize.find_wasm_opt() is None:
            pytest.skip("wasm-opt not available")
        with tempfile.TemporaryDirectory(prefix="molt-perf-") as tmpdir:
            tmpdir_path = Path(tmpdir)
            output = _build_wasm(HELLO_PY, tmpdir_path)
            opt_path = tmpdir_path / "linked_optimized.wasm"
            result = _optimize_wasm_for_size(output, opt_path)
            assert result["ok"], f"wasm-opt failed on linked output: {result['error']}"
            assert opt_path.exists(), "canonical optimizer published no artifact"
            size = opt_path.stat().st_size
            budget = int(binary_size_analysis.DEFAULT_BUDGET_WASM_MB * 1024 * 1024)
            assert size < budget, (
                f"Linked+optimized WASM {size:,} bytes exceeds the "
                f"{budget:,}-byte budget"
            )
