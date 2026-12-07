"""Exact-receiver method and ``super()`` calls leave no runtime lookup per call.

Design 78 (S4 step 3) makes ``obj.compute(i)`` on an exact ``Leaf`` and the
``super().compute(x)`` chain under it direct calls: each method's function
object reaches its call through a module cell. In December 2026 a frontend
change put ``function_init_compiled`` between the method's creation and its
exception check. The positional maker rule then refused ``Base.compute``, the
super loads stayed runtime lookups, and ``bench_class_hierarchy`` executed
5,000,000 ``molt_load_super_method`` and 5,000,022 ``molt_call_loaded_method1``
calls with no diagnostic.

The oracle is the runtime-call census of the built program, independent of
the passes: per-iteration runtime lookups scale with the loop count, so the
census must stay far below it.
"""

from __future__ import annotations

import os
import sys
from pathlib import Path

import pytest

from molt.dx import development_artifact_env
from molt.process_environment import ProcessEnvironment, ProcessEnvironmentBuilder
from tests.native_process_guard import run_native_test_process

ITERATIONS = 20_000
LOOKUPS = (
    "molt_load_super_method",
    "molt_call_loaded_method0",
    "molt_call_loaded_method1",
    "molt_method_site_load",
)

PROGRAM = f"""
class Base:
    def compute(self, x: int) -> int:
        return x


class Mid(Base):
    def compute(self, x: int) -> int:
        return super().compute(x) + 1


class Leaf(Mid):
    def compute(self, x: int) -> int:
        return super().compute(x) * 2


def main() -> None:
    obj = Leaf()
    total = 0
    for i in range({ITERATIONS}):
        total += obj.compute(i)
    print(total)


main()
"""


def _env(root: Path, census: Path) -> ProcessEnvironment:
    env = ProcessEnvironmentBuilder(
        development_artifact_env(
            root,
            os.environ,
            session_prefix="native-exact-method-census",
            session_id=os.environ.get("MOLT_SESSION_ID")
            or "native-exact-method-census",
            create_dirs=True,
        )
    )
    env["PYTHONPATH"] = str(root / "src")
    env["MOLT_HERMETIC_MODULE_ROOTS"] = "1"
    env["MOLT_RUNTIME_CALL_CENSUS"] = "1"
    env["MOLT_RUNTIME_CALL_CENSUS_FILE"] = str(census)
    return ProcessEnvironment(env)


def _census(path: Path) -> dict[str, int]:
    counts: dict[str, int] = {}
    for line in path.read_text(encoding="utf-8").splitlines():
        calls, entry = line.split(" ", 1)
        # Attached entries carry their execution-context suffix.
        counts[entry.split("__molt_context_", 1)[0]] = int(calls)
    return counts


@pytest.mark.slow
def test_exact_receiver_super_chain_executes_no_runtime_lookup(tmp_path: Path) -> None:
    root = Path(__file__).resolve().parents[1]
    source = tmp_path / "class_chain.py"
    source.write_text(PROGRAM, encoding="utf-8")
    census = tmp_path / "census.txt"
    env = _env(root, census)
    build = run_native_test_process(
        [
            sys.executable,
            "-m",
            "molt.cli",
            "build",
            "--build-profile",
            "release",
            "--out-dir",
            str(tmp_path),
            str(source),
        ],
        cwd=root,
        env=env,
        capture_output=True,
        text=True,
        timeout=1800,
        check=False,
    )
    assert build.returncode == 0, build.stdout + build.stderr
    run = run_native_test_process(
        [str(tmp_path / "class_chain_molt")],
        cwd=tmp_path,
        env=env,
        capture_output=True,
        text=True,
        timeout=120,
        check=False,
    )
    assert run.returncode == 0, run.stdout + run.stderr
    # CPython: sum((i + 1) * 2 for i in range(n)) == n * (n + 1).
    assert run.stdout.strip() == str(ITERATIONS * (ITERATIONS + 1))
    counts = _census(census)
    hot = {entry: counts.get(entry, 0) for entry in LOOKUPS}
    assert all(calls < ITERATIONS // 10 for calls in hot.values()), hot
