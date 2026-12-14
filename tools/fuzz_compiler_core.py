from __future__ import annotations

import os
import time
from pathlib import Path
from random import Random

from tools.compat.comparison import Outputs, compare_outputs
from tools.fuzz_compiler_execution import compile_molt, run_fuzz_targets, run_guest
from tools.fuzz_compiler_reject import RejectProgramGenerator
from tools.fuzz_compiler_reporting import _log
from tools.fuzz_compiler_safe import generated_source
from tools.fuzz_compiler_types import FuzzResult

# ---------------------------------------------------------------------------
# Fuzzer core: safe mode
# ---------------------------------------------------------------------------


def fuzz_one_safe(
    oracle: tuple[str, ...],
    program_id: int,
    seed: int,
    targets: tuple[str, ...],
    profile: str,
    timeout: float,
    env: dict[str, str],
    verbose: bool,
    tmpdir: str,
    tir_reference: Path | None = None,
) -> FuzzResult:
    return evaluate_safe_source(
        oracle=oracle,
        program_id=program_id,
        seed=seed,
        source=generated_source(seed),
        targets=targets,
        tir_reference=tir_reference,
        profile=profile,
        timeout=timeout,
        env=env,
        verbose=verbose,
        tmpdir=tmpdir,
    )


def evaluate_safe_source(
    targets: tuple[str, ...],
    oracle: tuple[str, ...],
    program_id: int,
    seed: int,
    source: str,
    profile: str,
    timeout: float,
    env: dict[str, str],
    verbose: bool,
    tmpdir: str,
    tir_reference: Path | None = None,
) -> FuzzResult:
    """Run *source* under CPython and Molt and classify the outcome.

    The one evaluation of a safe-mode program: generation and shrinking both
    call it, so a shrunk program fails for the reason its original did.
    """
    t0 = time.monotonic()
    source_path = os.path.join(tmpdir, f"fuzz_{program_id:06d}.py")
    Path(source_path).write_text(source, encoding="utf-8")

    try:
        cp_stdout, cp_stderr, cp_rc = run_guest(
            [*oracle, "-I", "-S", "-B", source_path], timeout, env
        )

        if cp_rc is None:
            return FuzzResult(
                program_id=program_id,
                seed=seed,
                source=source,
                status="timeout",
                error_detail="CPython execution timed out",
                elapsed_sec=time.monotonic() - t0,
            )

        if cp_rc != 0:
            if verbose:
                _log(f"  [#{program_id}] CPython error (rc={cp_rc}), skipping")
            return FuzzResult(
                program_id=program_id,
                seed=seed,
                source=source,
                status="cpython_error",
                cpython_stdout=cp_stdout,
                cpython_stderr=cp_stderr,
                error_detail=f"CPython exited with rc={cp_rc}",
                elapsed_sec=time.monotonic() - t0,
            )

        reference = Outputs(cp_stdout, cp_stderr, cp_rc)
        results = run_fuzz_targets(
            source_path,
            oracle,
            profile,
            timeout,
            targets,
            reference=(tir_reference, reference) if tir_reference is not None else None,
        )
        observations: list[tuple[str, Outputs]] = []
        differences: list[str] = []
        incomplete: list[str] = []
        trace = None
        differing_backends: list[str] = []
        if tir_reference is not None:
            native = results.get("native")
            trace = native.tir if native is not None else None
            if trace is None:
                incomplete.append("TIR: missing native observation")
            elif trace.difference is not None:
                differences.append(f"TIR: {trace.error}")
            elif trace.error is not None:
                incomplete.append(f"TIR: {trace.error}")
        first = None
        for name, result in results.items():
            if result.timed_out or result.build_failed or result.stdout is None:
                incomplete.append(f"{name}: {result.detail or result.stderr}")
                continue
            actual = Outputs(
                result.stdout, result.child_stderr or "", result.returncode
            )
            observations.append((name, actual))
            verdict = compare_outputs(reference, actual, stderr_mode="exact")
            if not verdict.equal:
                differing_backends.append(name)
                if first is None:
                    first = actual
                differences.append(
                    f"{name}: {verdict.detail} (exit {actual.returncode})"
                )
        if trace is not None and (
            stage := trace.first_difference(tuple(differing_backends))
        ):
            differences.insert(0, f"first difference at {stage}")
        if incomplete:
            status = (
                "timeout"
                if any(r.timed_out for r in results.values())
                else "build_error"
            )
        elif first is None:
            status = "mismatch" if differences else "pass"
        else:
            status = "mismatch" if first.returncode == cp_rc else "molt_run_error"
        displayed = first or (observations[0][1] if observations else None)
        return FuzzResult(
            program_id=program_id,
            seed=seed,
            source=source,
            status=status,
            cpython_stdout=cp_stdout,
            cpython_stderr=cp_stderr,
            molt_stdout=(displayed.stdout or "") if displayed else "",
            molt_stderr=displayed.stderr if displayed else "",
            observations=tuple(observations),
            error_detail="\n".join(differences + incomplete),
            elapsed_sec=time.monotonic() - t0,
        )
    finally:
        try:
            Path(source_path).unlink(missing_ok=True)
        except OSError:
            pass


# ---------------------------------------------------------------------------
# Fuzzer core: reject mode
# ---------------------------------------------------------------------------


def fuzz_one_reject(
    program_id: int,
    seed: int,
    rng: Random,
    profile: str,
    timeout: float,
    env: dict[str, str],
    verbose: bool,
    tmpdir: str,
) -> FuzzResult:
    t0 = time.monotonic()
    gen = RejectProgramGenerator(rng)
    source, reason = gen.generate()

    source_path = os.path.join(tmpdir, f"fuzz_reject_{program_id:06d}.py")
    Path(source_path).write_text(source, encoding="utf-8")

    try:
        binary, build_error = compile_molt(source_path, profile, timeout, env)

        if binary is not None:
            # Molt accepted a program it should have rejected
            return FuzzResult(
                program_id=program_id,
                seed=seed,
                source=source,
                status="reject_fail",
                error_detail=f"Molt should have rejected ({reason}) but compiled successfully",
                elapsed_sec=time.monotonic() - t0,
            )

        # Non-zero exit is expected; check it was clean (not a crash)
        if "timed out" in build_error.lower():
            return FuzzResult(
                program_id=program_id,
                seed=seed,
                source=source,
                status="timeout",
                error_detail=build_error,
                elapsed_sec=time.monotonic() - t0,
            )

        # Check for crash indicators
        crash_indicators = [
            "signal",
            "segfault",
            "assertion failed",
            "panic",
            "abort",
            "core dumped",
        ]
        build_error_lower = build_error.lower()
        is_crash = any(ind in build_error_lower for ind in crash_indicators)

        if is_crash:
            return FuzzResult(
                program_id=program_id,
                seed=seed,
                source=source,
                status="reject_crash",
                error_detail=f"Molt crashed while rejecting ({reason}): {build_error[:300]}",
                elapsed_sec=time.monotonic() - t0,
            )

        # Clean rejection -- good
        return FuzzResult(
            program_id=program_id,
            seed=seed,
            source=source,
            status="reject_pass",
            error_detail=f"Correctly rejected ({reason})",
            elapsed_sec=time.monotonic() - t0,
        )
    finally:
        try:
            Path(source_path).unlink(missing_ok=True)
        except OSError:
            pass
