#!/usr/bin/env python3
"""Gate check: verify all formal methods artifacts compile and pass.

Checks:
  1. Lean 4 proofs build (lake build)
  2. All Quint models pass invariant checks and named cache publication schedules
  3. Known-bad Quint model FAILS (meta-test)

Usage:
    uv run python3 tools/check_formal_methods.py
    uv run python3 tools/check_formal_methods.py --lean-only
    uv run python3 tools/check_formal_methods.py --quint-only
"""

from __future__ import annotations

import argparse
import json
import re
import shutil
import subprocess
import sys
import tempfile
import time
from dataclasses import dataclass, field
from pathlib import Path

_REPO_ROOT = Path(__file__).resolve().parents[1]
if str(_REPO_ROOT) not in sys.path:
    sys.path.insert(0, str(_REPO_ROOT))

from tools.import_file import bind_repository_imports  # noqa: E402

bind_repository_imports(__file__)

ROOT = Path(__file__).resolve().parents[1]


from tools import harness_memory_guard  # noqa: E402

FORMAL_DIR = ROOT / "formal"
LEAN_DIR = FORMAL_DIR / "lean"
QUINT_DIR = FORMAL_DIR / "quint"

# Terminal colors

IS_TTY = sys.stdout.isatty()


def _c(code: str, text: str) -> str:
    return f"\033[{code}m{text}\033[0m" if IS_TTY else text


def green(t: str) -> str:
    return _c("32", t)


def red(t: str) -> str:
    return _c("31", t)


def yellow(t: str) -> str:
    return _c("33", t)


def bold(t: str) -> str:
    return _c("1", t)


# Expected file inventories

EXPECTED_LEAN_FILES = [
    "lakefile.lean",
    "lean-toolchain",
    "MoltTIR/Basic.lean",
    "MoltTIR/Types.lean",
    "MoltTIR/Syntax.lean",
    "MoltTIR/WellFormed.lean",
    "MoltTIR/CFG.lean",
    "MoltTIR/Semantics/State.lean",
    "MoltTIR/Semantics/EvalExpr.lean",
    "MoltTIR/Semantics/ExecBlock.lean",
    "MoltTIR/Semantics/ExecFunc.lean",
    "MoltTIR/Semantics/Determinism.lean",
    "MoltTIR/Passes/ConstFold.lean",
    "MoltTIR/Passes/ConstFoldCorrect.lean",
    "MoltTIR/Passes/DCE.lean",
    "MoltTIR/Passes/DCECorrect.lean",
    "MoltTIR/Passes/Effects.lean",
    "MoltTIR/Passes/Lattice.lean",
    "MoltTIR/Passes/SCCP.lean",
    "MoltTIR/Passes/SCCPCorrect.lean",
    "MoltTIR/Passes/Pipeline.lean",
    "MoltTIR/Runtime/NanBox.lean",
    "MoltTIR/Runtime/WasmNative.lean",
    "MoltTIR/Runtime/Refcount.lean",
    "MoltTIR/Backend/WasmSyntax.lean",
    "MoltTIR/Backend/WasmEmit.lean",
    "MoltTIR/Backend/WasmCorrect.lean",
    "MoltTIR/Tests/Smoke.lean",
]

# Quint models, their invariants, and max steps for CI simulation.
QUINT_MODELS: list[tuple[str, str, int]] = [
    ("molt_build_determinism.qnt", "Inv", 12),
    ("molt_cache_coherence.qnt", "Inv", 15),
    ("molt_calling_convention.qnt", "Inv", 15),
    ("molt_concurrency.qnt", "Inv", 20),
    ("molt_control_flow.qnt", "Inv", 15),
    ("molt_cross_version.qnt", "Inv", 15),
    ("molt_exception_handling.qnt", "Inv", 15),
    ("molt_farm_admission.qnt", "Inv", 20),
    ("molt_gc_safety.qnt", "Inv", 20),
    ("molt_landing_admission.qnt", "Inv", 12),
    ("molt_nanbox_object_model.qnt", "Inv", 20),
    ("molt_nanbox_operations.qnt", "Inv", 15),
    ("molt_refcount_protocol.qnt", "Inv", 20),
    ("molt_runtime_determinism.qnt", "Inv", 15),
    ("molt_scheduler_fairness.qnt", "Inv", 20),
]

EXPECTED_QUINT_FILES = [model for model, _invariant, _max_steps in QUINT_MODELS]

# Deterministic simulation seeds. The last two are regression seeds that exposed
# previously unmodeled refcount ownership edges; keep them in the gate.
QUINT_RUN_SEEDS = (
    "0x4d4f4c5400000001",
    "0x4d4f4c5400000002",
    "0xefd9b00a0dfe6ba",
    "0x8ccc0ae2ed66b340",
)

# Known-bad model meta-test: this SHOULD fail (order-dependent hashing).
KNOWN_BAD_MODEL = "molt_build_determinism.qnt"
KNOWN_BAD_MODULE = "molt_build_order_dependent"
KNOWN_BAD_INV = "OrderDependentInv"
KNOWN_BAD_STEPS = 10
KNOWN_BAD_SEED = "0x4d4f4c54bad00001"
KNOWN_BAD_VIOLATION_MARKERS = (
    "[violation]",
    "found an issue",
    "invariant violated",
)

# Result tracking


@dataclass
class CheckResult:
    name: str
    passed: bool
    detail: str
    warnings: list[str] = field(default_factory=list)


# Check 1: Lean Build


def check_lean_build(*, skip_build: bool = False) -> CheckResult:
    """Build Lean proofs and report statistics."""
    if not LEAN_DIR.exists():
        return CheckResult("Lean build", False, "formal/lean/ directory not found")

    # Count theorems and sorry gaps across all .lean files
    theorem_count = 0
    sorry_count = 0
    lean_files = list(LEAN_DIR.rglob("*.lean"))
    for lf in lean_files:
        text = lf.read_text(errors="replace", encoding="utf-8")
        theorem_count += len(re.findall(r"\btheorem\b", text))
        sorry_count += len(re.findall(r"\bsorry\b", text))

    stats = (
        f"{theorem_count} theorems, {sorry_count} sorry gaps, {len(lean_files)} files"
    )

    if skip_build:
        warnings = []
        if sorry_count > 0:
            warnings.append(f"{sorry_count} sorry gaps (documented proof holes)")
        return CheckResult("Lean stats", True, stats, warnings)

    # Find lake binary
    lake = shutil.which("lake")
    if lake is None:
        elan_lake = Path.home() / ".elan" / "bin" / "lake"
        if elan_lake.exists():
            lake = str(elan_lake)
        else:
            # Fail closed: a missing prover is not a passing proof.
            return CheckResult(
                "Lean build",
                False,
                "lake not found: install elan, which provisions the toolchain "
                f"formal/lean/lean-toolchain pins. Stats: {stats}",
            )

    print("  Running: lake build (formal/lean/) ...")
    t0 = time.monotonic()
    limits = harness_memory_guard.limits_from_env("MOLT_TEST_SUITE")
    try:
        result = harness_memory_guard.guarded_completed_process(
            [lake, "build"],
            prefix="MOLT_TEST_SUITE",
            cwd=LEAN_DIR,
            capture_output=True,
            text=True,
            timeout=600,  # 10 minutes
            limits=limits,
        )
    except subprocess.TimeoutExpired:
        return CheckResult(
            "Lean build", False, f"lake build timed out (>600s). Stats: {stats}"
        )

    elapsed = time.monotonic() - t0

    if result.returncode != 0:
        output = (result.stdout + result.stderr).strip()
        tail = "\n".join(output.splitlines()[-20:])
        return CheckResult(
            "Lean build",
            False,
            f"lake build FAILED (exit {result.returncode}, {elapsed:.1f}s). Stats: {stats}\n{tail}",
        )

    warnings = []
    if sorry_count > 0:
        warnings.append(f"{sorry_count} sorry gaps (documented proof holes)")

    # Check for warnings in output
    output = (result.stdout + result.stderr).strip()
    warn_lines = [ln for ln in output.splitlines() if "warning" in ln.lower()]
    if warn_lines:
        warnings.append(f"{len(warn_lines)} compiler warnings")

    return CheckResult(
        "Lean build",
        True,
        f"OK ({elapsed:.1f}s). {stats}",
        warnings,
    )


# Check 2: Quint Model Verification


def check_quint_models() -> list[CheckResult]:
    """Run each Quint model with bounded simulation."""
    results: list[CheckResult] = []

    quint = shutil.which("quint")
    if quint is None:
        # Fail closed: unchecked models are not passing models.
        results.append(
            CheckResult(
                "Quint models",
                False,
                "quint not found: install the version .github/workflows/formal.yml "
                "pins (MOLT_QUINT_NPM_PACKAGE) with npm",
            )
        )
        return results

    if not QUINT_DIR.exists():
        results.append(
            CheckResult("Quint models", False, "formal/quint/ directory not found")
        )
        return results

    for model_file, invariant, max_steps in QUINT_MODELS:
        model_path = QUINT_DIR / model_file
        if not model_path.exists():
            results.append(CheckResult(f"Quint {model_file}", False, "file not found"))
            continue

        label = f"Quint {model_file}"
        t0 = time.monotonic()
        failed: CheckResult | None = None
        for seed in QUINT_RUN_SEEDS:
            print(
                f"  Running: quint run {model_file} --invariant={invariant} "
                f"--max-steps={max_steps} --seed={seed} ..."
            )
            try:
                limits = harness_memory_guard.limits_from_env("MOLT_TEST_SUITE")
                proc = harness_memory_guard.guarded_completed_process(
                    [
                        quint,
                        "run",
                        str(model_path),
                        f"--invariant={invariant}",
                        f"--max-steps={max_steps}",
                        "--max-samples=200",
                        f"--seed={seed}",
                        "--backend=rust",
                    ],
                    prefix="MOLT_TEST_SUITE",
                    capture_output=True,
                    text=True,
                    timeout=120,
                    limits=limits,
                )
            except subprocess.TimeoutExpired:
                failed = CheckResult(label, False, f"seed {seed} timed out (>120s)")
                break

            elapsed = time.monotonic() - t0
            output = (proc.stdout + proc.stderr).strip()

            if proc.returncode != 0:
                tail = "\n".join(output.splitlines()[-10:])
                failed = CheckResult(
                    label,
                    False,
                    f"FAILED seed {seed} (exit {proc.returncode}, {elapsed:.1f}s)\n{tail}",
                )
                break

        if failed is not None:
            results.append(failed)
        else:
            elapsed = time.monotonic() - t0
            detail = f"PASS ({elapsed:.1f}s, {len(QUINT_RUN_SEEDS)} seeds)"
            results.append(CheckResult(label, True, detail))

    results.append(check_cache_publication_schedules(quint))
    return results


def check_cache_publication_schedules(quint: str) -> CheckResult:
    """Execute the interleavings that a sampled simulation can miss."""
    label = "Quint cache publication schedules"
    required = {
        "lateCompletionTest",
        "changedDependencyCompletionTest",
        "unrelatedEditTest",
        "concurrentWritersTest",
    }
    with tempfile.TemporaryDirectory() as scratch:
        report = Path(scratch) / "results.json"
        try:
            proc = harness_memory_guard.guarded_completed_process(
                [
                    quint,
                    "test",
                    str(QUINT_DIR / "molt_cache_coherence.qnt"),
                    "--backend=rust",
                    f"--seed={QUINT_RUN_SEEDS[0]}",
                    f"--out={report}",
                ],
                prefix="MOLT_TEST_SUITE",
                capture_output=True,
                text=True,
                timeout=120,
                limits=harness_memory_guard.limits_from_env("MOLT_TEST_SUITE"),
            )
            if proc.returncode != 0:
                return CheckResult(
                    label, False, f"exit {proc.returncode}: {proc.stderr[-1500:]}"
                )
            result = json.loads(report.read_text(encoding="utf-8"))
        except (OSError, ValueError, subprocess.TimeoutExpired) as exc:
            return CheckResult(label, False, str(exc))

    if not isinstance(result, dict) or result.get("stage") != "testing":
        return CheckResult(label, False, "missing Quint testing report")
    passed = result.get("passed")
    if not isinstance(passed, list) or not all(
        isinstance(name, str) for name in passed
    ):
        return CheckResult(label, False, "invalid Quint passed-test list")
    missing = sorted(required.difference(passed))
    if missing or result.get("failed") != []:
        return CheckResult(
            label, False, f"missing {missing}, failed {result.get('failed')}"
        )
    return CheckResult(label, True, ", ".join(sorted(required)))


# Check 3: Known-Bad Model Meta-Test


def check_known_bad_model() -> CheckResult:
    """Run the intentionally buggy model; it SHOULD fail."""
    quint = shutil.which("quint")
    if quint is None:
        return CheckResult(
            "Known-bad meta-test",
            False,
            "quint not found: the known-bad meta-test needs the pinned quint",
        )

    model_path = QUINT_DIR / KNOWN_BAD_MODEL
    if not model_path.exists():
        return CheckResult("Known-bad meta-test", False, f"{KNOWN_BAD_MODEL} not found")

    print(
        f"  Running known-bad: quint run {KNOWN_BAD_MODEL} --main={KNOWN_BAD_MODULE} --invariant={KNOWN_BAD_INV} ..."
    )

    limits = harness_memory_guard.limits_from_env("MOLT_TEST_SUITE")
    try:
        proc = harness_memory_guard.guarded_completed_process(
            [
                quint,
                "run",
                str(model_path),
                f"--main={KNOWN_BAD_MODULE}",
                f"--invariant={KNOWN_BAD_INV}",
                f"--max-steps={KNOWN_BAD_STEPS}",
                "--max-samples=500",
                f"--seed={KNOWN_BAD_SEED}",
                "--backend=rust",
            ],
            prefix="MOLT_TEST_SUITE",
            capture_output=True,
            text=True,
            timeout=120,
            limits=limits,
        )
    except subprocess.TimeoutExpired:
        return CheckResult(
            "Known-bad meta-test",
            False,
            "timed out -- cannot confirm model checker detects the bug",
        )

    output = (proc.stdout + proc.stderr).strip()
    output_lower = output.lower()

    if proc.returncode != 0 and any(
        marker in output_lower for marker in KNOWN_BAD_VIOLATION_MARKERS
    ):
        # Good! The buggy model was correctly caught.
        return CheckResult(
            "Known-bad meta-test",
            True,
            "PASS (model checker correctly detected the order-dependent bug)",
        )

    if proc.returncode != 0:
        tail = "\n".join(output.splitlines()[-20:])
        return CheckResult(
            "Known-bad meta-test",
            False,
            "INFRA-FAILURE: known-bad model exited nonzero but did not report "
            f"an invariant violation (exit {proc.returncode}).\n{tail}",
        )

    # Bad! The model checker didn't catch the known bug.
    return CheckResult(
        "Known-bad meta-test",
        False,
        "META-FAILURE: known-bad model passed when it should have failed. "
        "Model checker may not be working correctly.",
    )


# Check: File Inventory


def check_inventory() -> CheckResult:
    """Check that all expected formal methods files exist."""
    missing: list[str] = []

    if not FORMAL_DIR.exists():
        return CheckResult("File inventory", False, "formal/ directory does not exist")

    for f in EXPECTED_LEAN_FILES:
        if not (LEAN_DIR / f).exists():
            missing.append(f"formal/lean/{f}")

    for f in EXPECTED_QUINT_FILES:
        if not (QUINT_DIR / f).exists():
            missing.append(f"formal/quint/{f}")

    if missing:
        detail = f"{len(missing)} missing:\n" + "\n".join(f"  - {m}" for m in missing)
        return CheckResult("File inventory", False, detail)

    total = len(EXPECTED_LEAN_FILES) + len(EXPECTED_QUINT_FILES)
    return CheckResult("File inventory", True, f"all {total} expected files present")


# Summary


def print_summary(results: list[CheckResult]) -> int:
    """Print a summary table and return exit code."""
    print()
    print(bold("=" * 70))
    print(bold("  Formal Methods Gate Check Summary"))
    print(bold("=" * 70))

    all_passed = True
    all_warnings: list[str] = []

    for r in results:
        status = green("PASS") if r.passed else red("FAIL")
        print(f"  [{status}] {r.name}: {r.detail.splitlines()[0]}")
        # Print any multi-line detail
        for line in r.detail.splitlines()[1:]:
            print(f"         {line}")
        for w in r.warnings:
            print(f"         {yellow('WARN')}: {w}")
            all_warnings.append(w)
        if not r.passed:
            all_passed = False

    print(bold("-" * 70))
    passed_count = sum(1 for r in results if r.passed)
    failed_count = sum(1 for r in results if not r.passed)
    print(
        f"  Total: {len(results)} checks | "
        f"{green(f'{passed_count} passed')} | "
        f"{red(f'{failed_count} failed') if failed_count else f'{failed_count} failed'} | "
        f"{yellow(f'{len(all_warnings)} warnings') if all_warnings else f'{len(all_warnings)} warnings'}"
    )
    print(bold("=" * 70))

    if all_passed:
        print(f"\n{green('formal-methods gate: ok')}")
        return 0
    else:
        print(f"\n{red('formal-methods gate: FAILED')}")
        return 1


# Main


def main() -> int:
    parser = argparse.ArgumentParser(
        description="Gate check: verify all formal methods artifacts compile and pass.",
        formatter_class=argparse.RawDescriptionHelpFormatter,
        epilog=__doc__,
    )
    parser.add_argument(
        "--lean-only", action="store_true", help="Run Lean build check only"
    )
    parser.add_argument(
        "--quint-only", action="store_true", help="Run Quint model checks only"
    )
    parser.add_argument(
        "--inventory-only",
        action="store_true",
        help="Check file inventory only (no builds)",
    )
    parser.add_argument(
        "--skip-build",
        action="store_true",
        help="Skip actual Lean/Quint builds while inspecting their inventories",
    )
    args = parser.parse_args()

    run_all = not (args.lean_only or args.quint_only or args.inventory_only)
    results: list[CheckResult] = []

    # Always check inventory
    if run_all or args.inventory_only:
        print("[formal-methods] Checking file inventory ...")
        results.append(check_inventory())

    # Lean build
    if run_all or args.lean_only:
        print("[formal-methods] Checking Lean proofs ...")
        results.append(check_lean_build(skip_build=args.skip_build))

    # Quint models
    if run_all or args.quint_only:
        print("[formal-methods] Checking Quint models ...")
        if args.skip_build:
            results.append(
                CheckResult(
                    "Quint models", True, "SKIPPED (--skip-build)", ["build skipped"]
                )
            )
        else:
            results.extend(check_quint_models())

            # Known-bad meta-test
            print("[formal-methods] Running known-bad model meta-test ...")
            results.append(check_known_bad_model())

    return print_summary(results)


if __name__ == "__main__":
    raise SystemExit(main())
