"""Unit tests for the two-dimensional perf-scoreboard classification + gate.

These exercise the verdict logic, provenance, and gate exit code with SYNTHETIC
cells — no molt rebuild required (the council's classification-logic test does
not need real benchmark runs). The measurement path itself is covered by the
tool's ``--self-test`` (one real bench_fib build).
"""

from __future__ import annotations

from tests.tools.perf_scoreboard_fixtures import (
    benchmark_oracle_interpreter,
    benchmark_oracle_metadata,
    synthetic_workload,
    measure_admitted_cell,
)

from collections.abc import Mapping
from dataclasses import asdict
import hashlib
import json
import os
import re
import shutil
import sys
from pathlib import Path
from tests.process_guard_common import (
    guard_custody_env,
    install_module_os_view,
    install_module_view,
)
from types import SimpleNamespace
from typing import Literal

import pytest
import subprocess

REPO_ROOT = Path(__file__).resolve().parents[2]
for _p in (REPO_ROOT / "tools", REPO_ROOT / "src"):
    if str(_p) not in sys.path:
        sys.path.insert(0, str(_p))

from tools import harness_memory_guard  # noqa: E402
from molt.process_environment import ProcessEnvironment  # noqa: E402
from tools import perf_schema as schema  # noqa: E402
from tools import perf_scoreboard as ps  # noqa: E402
from tools import perf_scoreboard_measure as measure  # noqa: E402
from tools import perf_scoreboard_report as signal_report  # noqa: E402
from molt.python_interpreter import BENCHMARK_PYTHON_ARGUMENTS  # noqa: E402
from molt.temporary_artifacts import OwnedTemporaryDirectory  # noqa: E402


LOCKED_METHODOLOGY = {
    "methodology_schema": "molt-perf-methodology-v1",
    "methodology_version": 1,
    "methodology_sha256": "d" * 64,
    "methodology_locked": True,
}


@pytest.mark.parametrize("mode", ["linked", "direct"])
def test_wasm_phase_diagnostic_measures_guarded_node_separately(
    tmp_path: Path, mode: Literal["linked", "direct"]
) -> None:
    node = shutil.which("node")
    if node is None:
        pytest.skip("Node is required for phase diagnostics")
    script = tmp_path / "phase.js"
    guest_stderr = tmp_path / "guest-stderr.bin"
    guest_stderr.write_bytes(b"")
    script.write_text(
        f"process.emit('molt:wasm:startup', '{mode}:execution:enter');\n"
        f"process.emit('molt:wasm:startup', '{mode}:guest:enter');\n"
        "process.stdout.write('42\\n');\n"
        f"process.emit('molt:wasm:startup', '{mode}:guest:completed');\n"
        f"process.emit('molt:wasm:startup', '{mode}:execution:completed');\n"
        "process.emit('molt:wasm:startup', 'runMain:dispose:enter');\n"
        "process.emit('molt:wasm:startup', 'runMain:dispose:completed');\n",
        encoding="utf-8",
    )
    log_lines: list[str] = []
    environment = ProcessEnvironment({**os.environ, "MOLT_NODE_BIN": node})
    host = measure.bench.admit_wasm_execution(environment)
    result = measure._measure_wasm_phases(
        command=(str(host.runtime.path), str(script)),
        environment=environment,
        cwd=tmp_path,
        guest_stderr_path=guest_stderr,
        execution_host=host,
        workload=SimpleNamespace(verify=lambda: None),
        expected_stdout="42\n",
        expected_stderr="",
        samples=2,
        rss_mb=256,
        timeout_s=15,
        log_lines=log_lines,
    )
    assert result["diagnostic_only"] is True
    assert result["valid_samples"] == 2, (result["records"], log_lines)
    assert all(record["output_matches"] for record in result["records"])
    for name in (
        f"runner:{mode}_runtime_entry_and_admission",
        f"runner:{mode}_guest_entry",
        f"runner:{mode}_execution_return",
        "runner:host_dispose",
        "node_to_preload_ms",
    ):
        assert result["phase_stats"][name]["count"] == 2
        assert result["phase_stats"][name]["min_ms"] >= 0
    assert "molt_startup_phases=" in "\n".join(log_lines)
    cell = _cell(
        warm_molt_s=0.1, warm_cpython_s=0.2, cold_molt_s=0.1, cold_cpython_s=0.2
    )
    cell.target = "wasm"
    cell.backend = "wasm"
    cell.execution_host = host.as_record()
    cell.finalize(budget_ms=1000)
    acceptance = (
        cell.verdict,
        cell.warm_speedup,
        cell.cold_speedup,
        cell.output_parity,
    )
    cell.wasm_phases = result
    cell.finalize(budget_ms=1000)
    assert (
        cell.verdict,
        cell.warm_speedup,
        cell.cold_speedup,
        cell.output_parity,
    ) == acceptance
    payload = asdict(cell)
    assert schema.PerfCell.from_payload(payload).wasm_phases == result
    assert ps._cell_from_dict(payload).wasm_phases == result
    assert result["schema_version"] == 2
    assert result["guest_entry_scope"] == "module initialization and Python body"
    historical: schema.WasmPhaseDiagnostics = {
        **result,
        "schema_version": 1,
        "guest_entry_scope": "runtime initialization and Python body",
    }
    assert (
        schema.PerfCell.from_payload({**payload, "wasm_phases": historical}).wasm_phases
        == historical
    )
    for invalid_scope in (
        {"diagnostic_only": False},
        {"schema_version": True},
        {"measurement_scope": "persistent_instance"},
        {"guest_entry_scope": "Python body only"},
        {"schema_version": 1},
    ):
        with pytest.raises(ValueError, match="diagnostic fresh-process scope"):
            schema.PerfCell.from_payload(
                {**payload, "wasm_phases": {**result, **invalid_scope}}
            )


@pytest.mark.parametrize("defect", ["missing", "malformed", "output", "failed"])
def test_wasm_phase_diagnostic_rejects_unqualified_samples(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path, defect: str
) -> None:
    marker = 'molt_startup_phases={"schema_version":2,"preload_to_exit_ms":10}\n'
    host_stderr = {"missing": "", "malformed": "molt_startup_phases={\n"}.get(
        defect, marker
    )
    monkeypatch.setattr(
        measure,
        "_run_measured_command",
        lambda *args, **kwargs: measure.RunOutcome(
            defect != "failed",
            0.1,
            1,
            "ok" if defect != "failed" else "runtime_failed",
            0,
            stdout="wrong\n" if defect == "output" else "42\n",
            stderr="",
            host_stderr=host_stderr,
        ),
    )
    result = measure._measure_wasm_phases(
        command=("/node", "/runner"),
        environment=ProcessEnvironment({}),
        cwd=tmp_path,
        guest_stderr_path=tmp_path / "stderr",
        execution_host=SimpleNamespace(verify=lambda: None),
        workload=SimpleNamespace(verify=lambda: None),
        expected_stdout="42\n",
        expected_stderr="",
        samples=1,
        rss_mb=256,
        timeout_s=1,
        log_lines=[],
    )
    assert result["valid_samples"] == 0
    assert result["phase_stats"] == {}
    assert result["records"][0]["valid"] is False


def _matching_output_parity() -> dict[str, object]:
    return schema.output_parity_evidence(
        reference_observations=[
            ("cpython:cold", "result\n", "", 0),
            ("cpython:warm:p0:s0", "result\n", "", 0),
        ],
        molt_observations=[
            ("molt:cold", "result\n", "", 0),
            ("molt:warm:p0:s0", "result\n", "", 0),
        ],
    )


def _cell(
    *,
    benchmark: str = "tests/benchmarks/bench_fib.py",
    backend: str = "native",
    profile: str = "release-fast",
    build_ok: bool = True,
    molt_ok: bool = True,
    cpython_ok: bool = True,
    stable: bool = True,
    warm_molt_s: float | None = None,
    warm_cpython_s: float | None = None,
    cold_molt_s: float | None = None,
    cold_cpython_s: float | None = None,
    run_blocked: bool = False,
) -> ps.Cell:
    c = ps.Cell(
        workload=synthetic_workload(benchmark),
        benchmark=benchmark,
        target="wasm" if backend == "wasm" else "native",
        backend=backend,
        profile=profile,
    )
    c.build_ok = build_ok
    c.molt_ok = molt_ok
    c.cpython_ok = cpython_ok
    c.stable = stable
    c.warm_molt_s = warm_molt_s
    c.warm_cpython_s = warm_cpython_s
    c.cold_molt_s = cold_molt_s
    c.cold_cpython_s = cold_cpython_s
    c.run_blocked = run_blocked
    c.log_artifact = f"bench/scoreboard/logs/{Path(benchmark).stem}.log"
    if build_ok:
        c.binary_size_kib = 512.0
        c.compile_time_s = 0.4
    if build_ok and molt_ok:
        c.molt_peak_rss_mib = 18.0
    if cpython_ok:
        c.cpython_peak_rss_mib = 15.0
    if build_ok and molt_ok and cpython_ok and not run_blocked:
        c.output_parity = _matching_output_parity()
    return c


# --- Verdict classification -------------------------------------------------


def test_green_warm_and_cold_fast() -> None:
    # molt 2x faster warm AND cold; tiny tax within budget.
    c = _cell(
        warm_molt_s=0.10,
        warm_cpython_s=0.20,
        cold_molt_s=0.12,
        cold_cpython_s=0.25,
    )
    c.finalize(budget_ms=100.0, authoritative=True)
    assert c.verdict == ps.VERDICT_GREEN
    assert c.warm_speedup == 2.0
    assert c.cold_speedup is not None and c.cold_speedup > 1.0
    assert c.startup_tax_ms == 20.0  # (0.12 - 0.10) * 1000
    assert ps.verdict_fails_gate(c.verdict) is False


def test_fail_engine_when_warm_at_or_below_floor() -> None:
    # Repeated fresh-process latency loses to CPython -> historical FAIL_ENGINE.
    c = _cell(
        warm_molt_s=0.20,
        warm_cpython_s=0.12,  # cpython faster warm
        cold_molt_s=0.30,
        cold_cpython_s=0.30,
    )
    c.finalize(budget_ms=1000.0, authoritative=True)
    assert c.verdict == ps.VERDICT_FAIL_ENGINE
    assert c.warm_speedup is not None and c.warm_speedup < 1.0
    assert ps.verdict_fails_gate(c.verdict) is True
    assert c.suspected_missing_fact  # a triage hint is attached
    assert c.fact_class == "repr_tir_type_lattice"
    assert c.attribution_confidence == 0.35


def test_fail_engine_uses_cycle_profile_fact_attribution() -> None:
    c = _cell(
        benchmark="tests/benchmarks/bench_exception_heavy.py",
        warm_molt_s=0.20,
        warm_cpython_s=0.12,
        cold_molt_s=0.30,
        cold_cpython_s=0.30,
    )
    c.cycle_profile = {
        "available": True,
        "in_binary_top": [
            {
                "symbol": "molt_runtime::builtins::exceptions::record_exception",
                "self_samples": 70,
            },
            {"symbol": "molt_inc_ref_obj", "self_samples": 40},
        ],
    }
    c.finalize(budget_ms=1000.0, authoritative=True)

    assert c.verdict == ps.VERDICT_FAIL_ENGINE
    assert c.fact_class == "exception_region"
    assert c.suspected_missing_fact == "ExceptionRegion/ownership"
    assert c.pypy_advantage_class == "borrow_inference"
    assert c.attribution_confidence is not None and c.attribution_confidence > 0.5


def test_fail_engine_at_exactly_one() -> None:
    # warm_speedup == 1.00 is NOT a win (<=, per ruling A).
    c = _cell(
        warm_molt_s=0.10,
        warm_cpython_s=0.10,
        cold_molt_s=0.10,
        cold_cpython_s=0.10,
    )
    c.finalize(budget_ms=1000.0, authoritative=True)
    assert c.verdict == ps.VERDICT_FAIL_ENGINE


def test_warn_cold_floor_when_warm_fast_but_cold_slow_within_budget() -> None:
    # Warm 2x faster, but cold path loses to CPython purely on a fixed tax that
    # is WITHIN budget -> WARN_COLD_FLOOR (not a hard red).
    c = _cell(
        warm_molt_s=0.010,
        warm_cpython_s=0.020,
        cold_molt_s=0.060,  # tax = 50ms
        cold_cpython_s=0.040,  # cpython cold faster -> cold_speedup < 1
    )
    c.finalize(budget_ms=100.0, authoritative=True)
    assert c.verdict == ps.VERDICT_WARN_COLD_FLOOR
    assert c.warm_speedup is not None and c.warm_speedup > 1.0
    assert c.cold_speedup is not None and c.cold_speedup < 1.0
    assert c.startup_tax_ms == 50.0
    assert ps.verdict_fails_gate(c.verdict) is False


def test_fail_cold_budget_when_tax_exceeds_budget() -> None:
    # Repeated processes win, but the observed first-minus-repeat delta exceeds budget.
    c = _cell(
        warm_molt_s=0.010,
        warm_cpython_s=0.020,
        cold_molt_s=0.260,  # tax = 250ms
        cold_cpython_s=0.040,
    )
    c.finalize(budget_ms=100.0, authoritative=True)
    assert c.verdict == ps.VERDICT_FAIL_COLD_BUDGET
    assert c.startup_tax_ms == 250.0
    assert c.cold_budget_ms == 100.0
    assert ps.verdict_fails_gate(c.verdict) is True
    assert c.suspected_startup_component


def test_no_budget_means_cold_budget_cannot_fire() -> None:
    # Without a recorded budget, an over-tax cold cell does NOT FAIL_COLD_BUDGET
    # (we never invent a budget); it warns or is green on the cold axis.
    c = _cell(
        warm_molt_s=0.010,
        warm_cpython_s=0.020,
        cold_molt_s=0.500,  # huge tax, but no budget
        cold_cpython_s=0.040,
    )
    c.finalize(budget_ms=None, authoritative=True)
    assert c.verdict == ps.VERDICT_WARN_COLD_FLOOR  # cold<1 but warm>1
    assert ps.verdict_fails_gate(c.verdict) is False


def test_fail_stale_overrides_everything() -> None:
    # A green-looking cell on a non-authoritative board is FAIL_STALE.
    c = _cell(
        warm_molt_s=0.10,
        warm_cpython_s=0.20,
        cold_molt_s=0.12,
        cold_cpython_s=0.25,
    )
    c.finalize(budget_ms=100.0, authoritative=False)
    assert c.verdict == ps.VERDICT_FAIL_STALE
    assert c.note == ps.NON_AUTHORITATIVE_NOTE
    assert ps.verdict_fails_gate(c.verdict) is True


def test_unstable_is_gated() -> None:
    c = _cell(
        stable=False,
        warm_molt_s=0.10,
        warm_cpython_s=0.20,
        cold_molt_s=0.12,
        cold_cpython_s=0.25,
    )
    c.finalize(budget_ms=100.0, authoritative=True)
    assert c.verdict == ps.VERDICT_UNSTABLE
    assert ps.verdict_fails_gate(c.verdict) is True


def test_faster_wrong_output_is_run_error() -> None:
    c = _cell(
        warm_molt_s=0.01,
        warm_cpython_s=0.20,
        cold_molt_s=0.02,
        cold_cpython_s=0.25,
    )
    c.output_parity = schema.output_parity_evidence(
        reference_observations=[("cpython:cold", "correct\n", "", 0)],
        molt_observations=[("molt:cold", "wrong\n", "", 0)],
    )

    c.finalize(budget_ms=100.0, authoritative=True)

    assert c.verdict == ps.VERDICT_RUN_ERROR
    assert ps.verdict_fails_gate(c.verdict) is True


def test_missing_output_comparison_evidence_fails_closed() -> None:
    c = _cell(
        warm_molt_s=0.01,
        warm_cpython_s=0.20,
        cold_molt_s=0.02,
        cold_cpython_s=0.25,
    )
    c.output_parity = None

    c.finalize(budget_ms=100.0, authoritative=True)

    assert c.verdict == ps.VERDICT_RUN_ERROR


def test_exit_code_mismatch_is_run_error() -> None:
    c = _cell(
        warm_molt_s=0.01,
        warm_cpython_s=0.20,
        cold_molt_s=0.02,
        cold_cpython_s=0.25,
    )
    c.output_parity = schema.output_parity_evidence(
        reference_observations=[("cpython:cold", "same\n", "", 0)],
        molt_observations=[("molt:cold", "same\n", "", 7)],
    )

    c.finalize(budget_ms=100.0, authoritative=True)

    assert c.output_parity["reason"] == "exit_mismatch"
    assert c.verdict == ps.VERDICT_RUN_ERROR


def test_warm_output_instability_is_run_error_with_sample_identity() -> None:
    c = _cell(
        warm_molt_s=0.01,
        warm_cpython_s=0.20,
        cold_molt_s=0.02,
        cold_cpython_s=0.25,
    )
    c.output_parity = schema.output_parity_evidence(
        reference_observations=[
            ("cpython:cold", "same\n", "", 0),
            ("cpython:warm:p0:s0", "same\n", "", 0),
        ],
        molt_observations=[
            ("molt:cold", "same\n", "", 0),
            ("molt:warm:p0:s0", "changed\n", "", 0),
        ],
    )

    c.finalize(budget_ms=100.0, authoritative=True)

    assert c.output_parity["reason"] == "molt_unstable"
    assert c.output_parity["mismatch_observation"] == "molt:warm:p0:s0"
    assert c.output_parity["mismatch_observation_sha256"]
    assert c.verdict == ps.VERDICT_RUN_ERROR


def test_build_failed_and_run_error_and_blocked_and_incompat() -> None:
    bf = _cell(build_ok=False)
    bf.finalize(authoritative=True)
    assert bf.verdict == ps.VERDICT_BUILD_FAILED
    assert ps.verdict_fails_gate(bf.verdict) is True

    re = _cell(molt_ok=False)
    re.finalize(authoritative=True)
    assert re.verdict == ps.VERDICT_RUN_ERROR
    assert ps.verdict_fails_gate(re.verdict) is True

    rb = _cell(run_blocked=True)
    rb.finalize(authoritative=True)
    assert rb.verdict == ps.VERDICT_RUN_BLOCKED
    assert ps.verdict_fails_gate(rb.verdict) is False

    ci = _cell(cpython_ok=False)
    ci.finalize(authoritative=True)
    assert ci.verdict == ps.VERDICT_RUN_ERROR
    assert ps.verdict_fails_gate(ci.verdict) is True
    assert not ci.cpython_incompatible


def _release_evidence(cell: ps.Cell) -> None:
    # Explicit synthetic repeated evidence for gate tests, not runner samples.
    cell.repeat_passes = 5
    cell.repeat_ci_lo = 1.5
    cell.repeat_ci_hi = 2.5
    cell.repeat_stability = "STABLE_ABOVE"
    cell.measured_quiescent = True
    cell.classification = ps.CLASS_GREEN


# --- Gate exit code ---------------------------------------------------------


def _board(
    cells: list[ps.Cell],
    provenance: dict | None = None,
    *,
    planned_cells: tuple[schema.PlannedCell, ...] | None = None,
    run_state: Literal["partial", "complete"] = "complete",
    cpython_identity: dict[str, object] | None = None,
) -> dict:
    full_provenance = {
        "origin_sha": "a" * 40,
        "local_head_sha": "a" * 40,
        "merge_base_sha": "a" * 40,
        "dirty_tree": False,
        **LOCKED_METHODOLOGY,
        "backend_binary_identity": {"native/release-fast": "x|1|2"},
        "runtime_identity": {"native/release-fast": "f" * 64},
        "authoritative": True,
    }
    if provenance is not None:
        full_provenance.update(provenance)
    if cpython_identity is None:
        cpython_identity = {
            **benchmark_oracle_metadata(version="3.14.0"),
            "molt_target_python": "3.14",
        }
    version = cpython_identity["version"]
    assert isinstance(version, str)
    return ps.build_scoreboard_doc(
        cells,
        planned_cells=(
            planned_cells
            if planned_cells is not None
            else tuple(
                schema.PlannedCell(c.benchmark, c.target, c.backend, c.profile)
                for c in cells
            )
        ),
        run_state=run_state,
        benchmarks_run=[c.benchmark for c in cells],
        benchmarks_deferred=[],
        cpython_version=version,
        samples=5,
        warmup=2,
        provenance=full_provenance,
        cpython_identity=cpython_identity,
    )


def _oracle_with_observed_runtime(
    *, executable: Path | None = None, runtime: Mapping[str, object] | None = None
) -> dict[str, object]:
    from molt.python_runtime_identity import runtime_explicit_file_content
    from tests.tools.receipt_engine_fixtures import observed_runtime_closure

    if runtime is None:
        runtime = observed_runtime_closure()
    if executable is None:
        executable = Path(
            getattr(sys, "_base_executable", None) or sys.executable
        ).resolve()
    base = runtime_explicit_file_content(runtime, "base-executable")
    assert base is not None and isinstance(base["filename"], str)
    filename = base["filename"]
    if sys.platform == "win32":
        filename = filename.casefold()
    image = {
        "entrypoint": filename,
        "content_filename": filename,
        "size": base["size"],
        "sha256": base["sha256"],
    }
    version = runtime["version"]
    assert isinstance(version, str)
    return {
        **benchmark_oracle_metadata(executable, version),
        "molt_target_python": version.rsplit(".", 1)[0],
        "command_executable_identity": image,
        "base_executable_identity": dict(image),
        "runtime_closure": runtime,
    }


def test_summary_names_process_scope_and_observational_delta(
    capsys: pytest.CaptureFixture[str],
) -> None:
    cell = _cell(
        cold_molt_s=0.12,
        cold_cpython_s=0.25,
        warm_molt_s=0.10,
        warm_cpython_s=0.20,
    )
    cell.finalize(budget_ms=1000.0, authoritative=True)
    doc = _board([cell])
    ps.print_summary(doc)
    output = capsys.readouterr().out
    assert "fresh process per sample; cache state uncontrolled" in output
    assert "FIRST = first invocation" in output
    assert "DELTAms = first minus repeat" in output
    assert "COVERAGE: selected=1 attempted=1" in output
    assert "execution-engine" not in output
    assert "FIXED startup tax" not in output


def test_interpreter_warm_samples_restart_process_state(tmp_path: Path) -> None:
    # Independent child observations establish that discarded and measured
    # launches cannot share process-local warmup/JIT state.
    script = tmp_path / "observe_process.py"
    observations = tmp_path / "processes.txt"
    script.write_text(
        "import os, sys\n"
        "with open(sys.argv[1], 'a', encoding='utf-8') as stream:\n"
        "    stream.write(str(os.getpid()) + '\\n')\n",
        encoding="utf-8",
    )
    elapsed = measure._measure_interpreter_warm(
        sys.executable,
        str(script),
        [str(observations)],
        samples=2,
        warmup=1,
        rss_mb=256,
        timeout_s=15,
        label="fresh-process-observation",
    )
    assert elapsed is not None
    child_pids = observations.read_text(encoding="utf-8").splitlines()
    assert len(child_pids) == 3
    assert len(set(child_pids)) == 3
    assert str(os.getpid()) not in child_pids


def test_gate_fails_on_engine_red() -> None:
    engine_red = _cell(
        warm_molt_s=0.20, warm_cpython_s=0.10, cold_molt_s=0.2, cold_cpython_s=0.2
    )
    engine_red.finalize(budget_ms=1000.0, authoritative=True)
    doc = _board([engine_red])
    assert ps._gate_exit_code(doc, no_gate=False) == 1


def test_statistical_green_without_complete_evidence_blocks_release() -> None:
    g = _cell(
        warm_molt_s=0.10, warm_cpython_s=0.20, cold_molt_s=0.11, cold_cpython_s=0.25
    )
    g.finalize(budget_ms=1000.0, authoritative=True)
    _release_evidence(g)
    doc = _board([g])
    from tools.perf_authority import release_cell_problems

    assert release_cell_problems(asdict(g)) == []
    assert ps._gate_exit_code(doc, no_gate=False) == 1
    assert ps._gate_exit_code(doc, no_gate=True) == 0


def test_gate_warn_cold_floor_blocks_release_regardless_of_legacy_strict_flag() -> None:
    w = _cell(
        warm_molt_s=0.010,
        warm_cpython_s=0.020,
        cold_molt_s=0.060,
        cold_cpython_s=0.040,
    )
    w.finalize(budget_ms=100.0, authoritative=True)
    doc = _board([w])
    assert w.verdict == ps.VERDICT_WARN_COLD_FLOOR
    assert ps._gate_exit_code(doc, no_gate=False) == 1
    assert ps._gate_exit_code(doc, no_gate=False, strict_cold=True) == 1


def test_gate_fail_stale_unless_allow_nonauthoritative() -> None:
    s = _cell(
        warm_molt_s=0.10, warm_cpython_s=0.20, cold_molt_s=0.11, cold_cpython_s=0.25
    )
    s.finalize(budget_ms=1000.0, authoritative=False)
    doc = _board([s], provenance={"authoritative": False})
    assert ps._gate_exit_code(doc, no_gate=False) == 1
    assert ps._gate_exit_code(doc, no_gate=False, allow_nonauthoritative=True) == 1


def test_gate_no_gate_always_zero() -> None:
    engine_red = _cell(
        warm_molt_s=0.20, warm_cpython_s=0.10, cold_molt_s=0.2, cold_cpython_s=0.2
    )
    engine_red.finalize(budget_ms=1000.0, authoritative=True)
    doc = _board([engine_red])
    assert ps._gate_exit_code(doc, no_gate=True) == 0


# --- Schema + provenance ----------------------------------------------------


def test_board_carries_provenance_and_passes_schema() -> None:
    g = _cell(
        warm_molt_s=0.10, warm_cpython_s=0.20, cold_molt_s=0.11, cold_cpython_s=0.25
    )
    g.finalize(budget_ms=1000.0, authoritative=True)
    prov = {
        "origin_sha": "a" * 40,
        "local_head_sha": "a" * 40,
        "merge_base_sha": "a" * 40,
        "dirty_tree": False,
        **LOCKED_METHODOLOGY,
        "backend_binary_identity": {"native/release-fast": "x|1|2"},
        "runtime_identity": {"native/release-fast": "f" * 64},
        "authoritative": True,
    }
    _release_evidence(g)
    doc = _board([g], provenance=prov)
    problems = ps.validate_board(doc)
    assert problems == [], f"schema problems: {problems}"
    assert doc["provenance"]["origin_sha"] == "a" * 40
    assert doc["summary"]["cells_green"] == 1
    assert doc["summary"]["gate_fails"] is False


def test_scoreboard_writer_validates_before_emit(tmp_path: Path) -> None:
    g = _cell(
        warm_molt_s=0.10, warm_cpython_s=0.20, cold_molt_s=0.11, cold_cpython_s=0.25
    )
    g.finalize(budget_ms=1000.0, authoritative=True)
    doc = _board([g])

    out = tmp_path / "scoreboard.json"
    ps._write_scoreboard_doc(out, doc, context="unit-valid")

    written = json.loads(out.read_text(encoding="utf-8"))
    assert written["summary"]["cells_green"] == 1

    invalid = dict(doc)
    invalid.pop("schema_version")
    invalid_out = tmp_path / "invalid" / "scoreboard.json"
    with pytest.raises(ps.ScoreboardSchemaError) as exc:
        ps._write_scoreboard_doc(invalid_out, invalid, context="unit-invalid")
    assert "schema_version" in str(exc.value)
    assert not invalid_out.exists()

    invalid_cell_doc = json.loads(json.dumps(doc))
    only_cell = next(iter(ps.flatten_cells(invalid_cell_doc)))
    only_cell["log_artifact"] = ""
    with pytest.raises(ps.ScoreboardSchemaError) as cell_exc:
        ps._write_scoreboard_doc(
            tmp_path / "bad-cell.json", invalid_cell_doc, context="unit-bad-cell"
        )
    assert any("log_artifact" in problem for problem in cell_exc.value.problems)

    atomic_out = tmp_path / "scoreboard.partial.json"
    atomic_out.write_text("old-board\n", encoding="utf-8")
    invalid_atomic_doc = json.loads(json.dumps(doc))
    only_atomic_cell = next(iter(ps.flatten_cells(invalid_atomic_doc)))
    only_atomic_cell["compile_time_s"] = None
    with pytest.raises(ps.ScoreboardSchemaError) as atomic_exc:
        ps._write_scoreboard_doc_atomic(
            atomic_out, invalid_atomic_doc, context="unit-invalid-checkpoint"
        )
    assert atomic_out.read_text(encoding="utf-8") == "old-board\n"
    assert not atomic_out.with_suffix(".tmp").exists()
    assert any("compile_time_s" in problem for problem in atomic_exc.value.problems)


def test_measure_cell_records_molt_failure_payload_without_live_build(
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
) -> None:
    script = tmp_path / "tests" / "benchmarks" / "bench_fib.py"
    script.parent.mkdir(parents=True)
    script.write_text("print('not built')\n", encoding="utf-8")
    failure = measure.bench.MoltFailure(
        phase="build",
        status="daemon_crash",
        returncode=1,
        timed_out=False,
        elapsed_s=2.5,
        detail="backend_daemon_empty_response",
        message="backend daemon returned empty response",
        stderr="backend daemon returned empty response",
    )

    monkeypatch.setattr(measure, "REPO_ROOT", tmp_path)
    monkeypatch.setattr(
        measure, "_perfscore_build_env", lambda spec, profile: ProcessEnvironment({})
    )
    monkeypatch.setattr(
        measure.bench_suites,
        "canonical_benchmark_key",
        lambda _script: "tests/benchmarks/bench_fib.py",
    )
    monkeypatch.setattr(
        measure.bench_suites,
        "molt_args_for_benchmark",
        lambda _script: [],
    )
    monkeypatch.setattr(
        measure.bench,
        "prepare_molt_binary",
        lambda *args, **kwargs: failure,
    )

    cell = measure_admitted_cell(
        measure,
        project_root=measure.REPO_ROOT,
        script_path=script,
        spec=measure.BackendSpec("native", "llvm", "native"),
        profile="release-fast",
        samples=1,
        warmup=0,
        rss_mb=64,
        timeout_s=1.0,
        batch_server=None,
        cpython_cmd=(sys.executable,),
        target_python_version="3.12",
        log_dir=tmp_path / "logs",
    )
    doc = _board([cell])

    assert cell.verdict == ps.VERDICT_BUILD_FAILED
    assert cell.molt_failure_phase == "build"
    assert cell.molt_failure_status == "daemon_crash"
    assert cell.molt_failure_detail == "backend_daemon_empty_response"
    assert "backend daemon returned empty response" in (cell.molt_failure_message or "")
    assert ps.validate_board(doc) == []
    log_text = (tmp_path / cell.log_artifact).read_text(encoding="utf-8")
    assert "BUILD FAILURE MESSAGE: backend daemon returned empty response" in log_text


@pytest.mark.parametrize(
    "failed_label",
    [
        None,
        *[
            f"{runtime}-{phase}:tests/benchmarks/bench_fib.py:p{p}:s0"
            for runtime in ("molt", "cpython")
            for phase in ("warmup", "warm")
            for p in (0, 1)
        ],
    ],
)
def test_measure_cell_pairs_samples_and_includes_warmups_in_output_parity(
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
    failed_label: str | None,
) -> None:
    script = tmp_path / "tests" / "benchmarks" / "bench_fib.py"
    script.parent.mkdir(parents=True)
    script.write_text("print('same')\n", encoding="utf-8")
    owner = OwnedTemporaryDirectory(dir=tmp_path)
    binary_path = Path(owner.name) / "bench_fib.exe"
    binary_path.write_bytes(b"binary")
    captured: dict[str, list[tuple[str, str | None, str | None, int | None]]] = {}
    run_labels: list[str] = []

    monkeypatch.setattr(measure, "REPO_ROOT", tmp_path)
    monkeypatch.setattr(
        measure, "_perfscore_build_env", lambda spec, profile: ProcessEnvironment({})
    )
    monkeypatch.setattr(measure, "_cpython_run_env", lambda: ProcessEnvironment({}))
    monkeypatch.setattr(
        measure.bench_suites,
        "canonical_benchmark_key",
        lambda _script: "tests/benchmarks/bench_fib.py",
    )
    monkeypatch.setattr(
        measure.bench_suites,
        "molt_args_for_benchmark",
        lambda _script: [],
    )
    monkeypatch.setattr(measure.bench, "resolve_benchmark_run_args", lambda _path: [])
    monkeypatch.setattr(
        measure.bench,
        "prepare_molt_binary",
        lambda *args, **kwargs: measure.bench.MoltBinary(
            binary_path,
            owner,
            0.1,
            1.0,
            {
                "selected_profiles": {
                    "backend": "llvm",
                    "guest_profile": "release",
                    "compiler_profile": "release",
                    "runtime_profile": "release-fast",
                    "target": "native",
                }
            },
        ),
    )

    def fake_run(*args, label: str, capture_output: bool = False, **kwargs):
        assert binary_path.read_bytes() == b"binary"
        run_labels.append(label)
        assert capture_output is True
        return measure.RunOutcome(
            label != failed_label,
            0.1,
            1.0,
            "infrastructure_error" if label == failed_label else "ok",
            0,
            stdout="same\n",
            stderr="",
        )

    def capture_parity(*, reference_observations, molt_observations):
        captured["reference"] = list(reference_observations)
        captured["molt"] = list(molt_observations)
        return schema.output_parity_evidence(
            reference_observations=reference_observations,
            molt_observations=molt_observations,
        )

    monkeypatch.setattr(measure, "_run_measured_command", fake_run)
    monkeypatch.setattr(measure, "output_parity_evidence", capture_parity)

    cell = measure_admitted_cell(
        measure,
        project_root=measure.REPO_ROOT,
        script_path=script,
        spec=measure.BackendSpec("native", "llvm", "native"),
        profile="release-fast",
        samples=1,
        warmup=1,
        repeat=2,
        rss_mb=64,
        timeout_s=1.0,
        batch_server=None,
        cpython_cmd=(sys.executable,),
        target_python_version="3.12",
        log_dir=tmp_path / "logs",
    )

    assert not Path(owner.name).exists()
    assert cell.output_parity["ok"] is True
    if failed_label:
        assert cell.verdict == ps.VERDICT_RUN_ERROR
        assert schema.validate_cell(asdict(cell)) == []
        if failed_label.startswith("cpython-"):
            for forged in (
                {"molt_failure_status": "daemon_crash"},
                {"molt_failure_returncode": "invalid"},
                {"molt_failure_timed_out": 0},
                {"molt_failure_timed_out": True},
                {"molt_failure_orphaned_process_groups": [123]},
                {"molt_failure_signal": {"number": 9}},
            ):
                assert schema.validate_cell({**asdict(cell), **forged})
        assert (cell.molt_ok, cell.cpython_ok) == (
            not failed_label.startswith("molt-"),
            not failed_label.startswith("cpython-"),
        )
    assert cell.output_parity["reference_observation_count"] == 5
    assert cell.output_parity["molt_observation_count"] == 5
    assert [row[0] for row in captured["molt"]] == [
        "molt:cold",
        "molt:warmup:p0:s0",
        "molt:warm:p0:s0",
        "molt:warmup:p1:s0",
        "molt:warm:p1:s0",
    ]
    assert [row[0] for row in captured["reference"]] == [
        "cpython:cold",
        "cpython:warmup:p0:s0",
        "cpython:warm:p0:s0",
        "cpython:warmup:p1:s0",
        "cpython:warm:p1:s0",
    ]
    assert [
        label.replace(":tests/benchmarks/bench_fib.py", "") for label in run_labels
    ] == [
        "molt-cold",
        "cpython-cold",
        "molt-warmup:p0:s0",
        "cpython-warmup:p0:s0",
        "molt-warm:p0:s0",
        "cpython-warm:p0:s0",
        "cpython-warmup:p1:s0",
        "molt-warmup:p1:s0",
        "cpython-warm:p1:s0",
        "molt-warm:p1:s0",
    ]


@pytest.mark.parametrize("stdout", ["100000\n", "99999\n"])
def test_intrinsic_row_checks_molt_without_a_python_timing(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, stdout: str
) -> None:
    script = tmp_path / "tests" / "benchmarks" / "bench_ptr_registry.py"
    script.parent.mkdir(parents=True)
    script.write_text("pass\n", encoding="utf-8")
    owner = OwnedTemporaryDirectory(dir=tmp_path)
    binary = Path(owner.name) / "bench_ptr_registry.exe"
    binary.write_bytes(b"binary")
    key = "tests/benchmarks/bench_ptr_registry.py"
    monkeypatch.setattr(measure, "REPO_ROOT", tmp_path)
    monkeypatch.setattr(measure.bench_suites, "canonical_benchmark_key", lambda _: key)
    monkeypatch.setattr(
        measure.bench,
        "prepare_molt_binary",
        lambda *args, **kwargs: measure.bench.MoltBinary(
            binary,
            owner,
            0.1,
            1.0,
            {
                "selected_profiles": {
                    "backend": "llvm",
                    "guest_profile": "release",
                    "compiler_profile": "release",
                    "runtime_profile": "release-fast",
                    "target": "native",
                }
            },
        ),
    )

    def run(*args: object, label: str, **kwargs: object) -> measure.RunOutcome:
        assert label.startswith("molt-")
        output = stdout if label.startswith("molt-warm:") else "100000\n"
        return measure.RunOutcome(True, 0.1, 1.0, "ok", 0, stdout=output, stderr="")

    monkeypatch.setattr(measure, "_run_measured_command", run)
    cell = measure_admitted_cell(
        measure,
        project_root=tmp_path,
        script_path=script,
        spec=measure.BackendSpec("native", "llvm", "native"),
        profile="release-fast",
        samples=1,
        warmup=1,
        rss_mb=64,
        timeout_s=1.0,
        batch_server=None,
        cpython_cmd=(sys.executable,),
        target_python_version="3.12",
        log_dir=tmp_path / "logs",
    )
    good = stdout == "100000\n"
    assert cell.verdict == (ps.VERDICT_CPY_INCOMPAT if good else ps.VERDICT_RUN_ERROR)
    assert cell.molt_ok == good
    assert cell.cpython_stats is None and cell.warm_speedup is None
    assert schema.molt_contract_parity_passes(cell.output_parity, "100000\n") == good
    assert schema.validate_cell(asdict(cell)) == []


@pytest.mark.parametrize(
    "collector", [measure._measure_interpreter_warm, measure._measure_codon_warm]
)
@pytest.mark.parametrize("failed_index", [0, 1, 2, 3])
def test_comparator_never_drops_failed_samples(monkeypatch, collector, failed_index):
    calls = 0

    def sample(*a, **kw):
        nonlocal calls
        ok = calls != failed_index
        calls += 1
        return measure.RunOutcome(ok, 0.1, 1.0, "ok" if ok else "error", 0)

    monkeypatch.setattr(measure, "_run_measured_command", sample)
    args = (
        ("interpreter", "script", [])
        if collector is measure._measure_interpreter_warm
        else ("binary", [])
    )
    assert (
        collector(
            *args, samples=3, warmup=1, rss_mb=64, timeout_s=1, label="comparator"
        )
        is None
    )


def test_scoreboard_adapts_the_managed_benchmark_interpreter(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    from molt.python_environment_identity import PythonIdentityVerifier
    from molt.python_interpreter import PythonInterpreter, benchmark_python_metadata

    selected = benchmark_oracle_interpreter(version="3.12.16")

    def resolve(
        *, override: str | None, cwd: Path, verifier: PythonIdentityVerifier
    ) -> PythonInterpreter:
        assert override == "3.12.16"
        assert cwd == Path.cwd()
        assert verifier.prefix.is_dir()
        return selected

    monkeypatch.setattr(ps, "resolve_benchmark_python", resolve)
    oracle = ps._resolve_benchmark_cpython("3.12.16")
    assert oracle.cmd == selected.command
    assert oracle.version == selected.version
    assert oracle.base_executable == selected.executable
    assert oracle.host_metadata() == benchmark_python_metadata(selected)


def test_cpython_oracle_explicit_bad_baseline_fails_closed(tmp_path: Path) -> None:
    with pytest.raises(RuntimeError, match="explicit --cpython.*unavailable"):
        ps._resolve_benchmark_cpython(str(tmp_path / "missing-oracle"))


def test_verdict_breakdown_routes_warm_vs_cold() -> None:
    warm = _cell(
        benchmark="tests/benchmarks/bench_etl_orders.py",
        warm_molt_s=0.20,
        warm_cpython_s=0.10,
        cold_molt_s=0.3,
        cold_cpython_s=0.3,
    )
    warm.finalize(budget_ms=1000.0, authoritative=True)
    cold = _cell(
        benchmark="tests/benchmarks/bench_import_time.py",
        warm_molt_s=0.010,
        warm_cpython_s=0.020,
        cold_molt_s=0.260,
        cold_cpython_s=0.040,
    )
    cold.finalize(budget_ms=100.0, authoritative=True)
    doc = _board([warm, cold])
    vb = doc["summary"]["verdict_breakdown"]
    assert any("etl_orders" in k for k in vb["FAIL_ENGINE"])
    assert any("import_time" in k for k in vb["FAIL_COLD_BUDGET"])
    # Never blended.
    assert not any("etl_orders" in k for k in vb["FAIL_COLD_BUDGET"])


def test_authoritative_reason_lists_causes() -> None:
    assert "origin/main" in ps._authoritative_reason(True, False, False)
    assert "dirty" in ps._authoritative_reason(False, True, False)
    assert "methodology" in ps._authoritative_reason(False, False, True)
    assert ps._authoritative_reason(False, False, False) == (
        "revision is on origin/main, clean, methodology locked"
    )


def test_codon_equivalence_allowlist_is_conservative() -> None:
    # A non-kernel benchmark is NOT on the Codon allowlist.
    assert "tests/benchmarks/bench_etl_orders.py" not in ps.CODON_EQUIVALENT_BENCHMARKS
    # A numeric kernel IS.
    assert "tests/benchmarks/bench_fib.py" in ps.CODON_EQUIVALENT_BENCHMARKS


def test_codon_build_uses_benchmark_memory_guard(monkeypatch, tmp_path) -> None:
    calls: list[dict] = []

    def _fake_guarded_completed_process(cmd, **kwargs):
        calls.append({"cmd": cmd, **kwargs})
        out_path = Path(cmd[cmd.index("-o") + 1])
        out_path.write_bytes(b"codon-binary")
        return SimpleNamespace(
            returncode=0,
            stdout="",
            stderr="",
            timed_out=False,
        )

    monkeypatch.setattr(
        ps.harness_memory_guard,
        "guarded_completed_process",
        _fake_guarded_completed_process,
    )
    monkeypatch.setattr(ps, "_measure_codon_warm", lambda *args, **kwargs: 0.007)

    runner = ps.CodonRunner(str(tmp_path / "bin" / "codon"))
    runner._tmp_root = tmp_path
    cell = _cell(benchmark="tests/benchmarks/bench_fib.py")
    log_lines: list[str] = []

    runner.measure_into(
        cell,
        script_path=REPO_ROOT / "tests" / "benchmarks" / "bench_fib.py",
        run_args=[],
        samples=1,
        warmup=0,
        rss_mb=512,
        timeout_s=3.0,
        log_lines=log_lines,
    )

    assert cell.codon_equivalent is True
    assert cell.codon_warm_s == 0.007
    assert len(calls) == 1
    call = calls[0]
    assert call["prefix"] == "MOLT_BENCH"
    assert call["cwd"] == ps.REPO_ROOT
    assert call["capture_output"] is True
    assert call["text"] is True
    assert call["timeout"] == 300
    assert call["cmd"][:3] == [str(tmp_path / "bin" / "codon"), "build", "-release"]


def test_backend_binary_resolver_probes_controlled_compiler_root(
    monkeypatch, tmp_path
) -> None:
    cargo = tmp_path / "cargo"
    (cargo / "release").mkdir(parents=True)
    monkeypatch.setattr(
        ps,
        "_perfscore_build_env",
        lambda spec, profile: ProcessEnvironment({"CARGO_TARGET_DIR": str(cargo)}),
    )
    assert ps._resolve_backend_binary_path(ps.NATIVE_CRANELIFT, "release-fast") is None
    name = "molt-backend.exe" if os.name == "nt" else "molt-backend"
    binpath = cargo / "release" / name
    binpath.write_bytes(b"compiler-stub")
    assert (
        ps._resolve_backend_binary_path(ps.NATIVE_CRANELIFT, "release-fast") == binpath
    )


def test_gather_provenance_authoritative_when_clean(monkeypatch) -> None:
    # With identical origin/local SHAs, a clean tree, and an unmodified tool,
    # the board is authoritative.
    monkeypatch.setattr(ps, "_git_output", lambda args: _fake_git(args))
    monkeypatch.setattr(
        ps.perf_methodology, "identity", lambda: dict(LOCKED_METHODOLOGY)
    )
    prov = ps.gather_provenance(None)
    assert prov["authoritative"] is True
    assert prov["origin_sha"] == prov["local_head_sha"]
    assert prov["dirty_tree"] is False


@pytest.mark.parametrize(
    ("origin", "merge_base", "authoritative"),
    [
        ("d" * 40, "a" * 40, True),  # landed; main moved on since
        ("d" * 40, "e" * 40, False),  # HEAD is not on origin/main
        (None, None, False),  # origin/main unresolvable: unknown provenance
    ],
)
def test_authority_requires_a_landed_revision_not_the_main_tip(
    monkeypatch, origin, merge_base, authoritative
) -> None:
    def git(args: list[str]) -> str | None:
        if args[:2] == ["rev-parse", "HEAD"]:
            return "a" * 40
        if args[:1] == ["merge-base"]:
            return merge_base
        return None

    monkeypatch.setattr(ps, "_git_output", git)
    monkeypatch.setattr(ps, "_origin_main_sha", lambda: origin)
    monkeypatch.setattr(
        ps.perf_methodology, "identity", lambda: dict(LOCKED_METHODOLOGY)
    )
    prov = ps.gather_provenance(None)
    assert prov["authoritative"] is authoritative
    assert prov["diverges_from_origin"] is (not authoritative)
    if not authoritative:
        assert "local HEAD is not on origin/main" in prov["authoritative_reason"]


def _fake_git(args: list[str]) -> str | None:
    if args[:2] == ["rev-parse", "HEAD"]:
        return "a" * 40
    if args == ["rev-parse", "origin/main"]:
        return "a" * 40
    if args[:1] == ["merge-base"]:
        return "a" * 40
    if args == ["status", "--porcelain"]:
        return None  # clean
    return None


# --- Robust stability (CPython outlier tolerance) ---------------------------


def _phase(samples: list[float]) -> ps.PhaseStats:
    return ps.PhaseStats.from_runs(
        [ps.RunOutcome(True, s, 8.0, "ok", 0) for s in samples]
    )


def test_robust_stable_molt_unstable_is_never_stable() -> None:
    # molt is the artifact under test; if molt is unstable the cell is unstable
    # regardless of CPython.
    molt = _phase([0.05, 0.20, 0.05, 0.20, 0.05])  # high CV
    cpy = _phase([0.40, 0.41, 0.40, 0.41, 0.40])
    assert molt.stable is False
    assert ps._robust_cell_stable(molt, cpy) is False


def test_robust_stable_both_stable() -> None:
    molt = _phase([0.05, 0.051, 0.05, 0.052, 0.05])
    cpy = _phase([0.40, 0.41, 0.40, 0.41, 0.40])
    assert ps._robust_cell_stable(molt, cpy) is True


def test_robust_stable_cpython_outlier_but_verdict_robust() -> None:
    # The class_hierarchy case: molt rock-stable 8x faster, CPython has one GC
    # spike (cv > 0.20) but even its FASTEST sample keeps molt > 1.0 -> stable.
    molt = _phase([0.054, 0.053, 0.053, 0.050, 0.053])  # cv ~0.03
    cpy = _phase([0.417, 0.427, 0.424, 0.415, 0.637])  # cv ~0.23 (outlier)
    assert molt.stable is True
    assert cpy.stable is False
    # CPython's min 0.415 / molt median 0.053 ~= 7.8x > 1.0; max likewise.
    assert ps._robust_cell_stable(molt, cpy) is True


def test_robust_stable_cpython_straddles_floor_is_unstable() -> None:
    # molt ~= CPython (near 1.0) and CPython's distribution genuinely straddles
    # molt's median even after trimming one outlier each side: the verdict could
    # flip, so the cell is correctly UNSTABLE. cpy sorted=[.085,.092,.100,.108,.140]
    # trimmed bounds [.092,.108] -> 0.92x and 1.08x straddle 1.0.
    molt = _phase([0.100, 0.101, 0.100, 0.102, 0.100])
    cpy = _phase([0.085, 0.092, 0.100, 0.108, 0.140])
    assert ps._robust_cell_stable(molt, cpy) is False


def test_robust_stable_tolerates_single_fast_cpython_outlier() -> None:
    # The json_roundtrip case: molt rock-stable, CPython median 1.7x slower but
    # ONE anomalously-fast sample (0.019) equals molt's median. The raw-min/max
    # rule would call it UNSTABLE (min/median == 1.0); trimming that one outlier
    # leaves the 2nd-fastest clearly > molt -> STABLE (a real molt win).
    molt = _phase([0.018, 0.019, 0.019, 0.019, 0.019])  # median 0.019
    cpy = _phase([0.019, 0.033, 0.036, 0.045, 0.032])  # one fast outlier 0.019
    assert molt.stable is True
    assert cpy.stable is False
    assert ps._robust_cell_stable(molt, cpy) is True


# ===========================================================================
# #69 measurement-hygiene additions: quiescence guard, repeat CI, 5-state
# classification, and cycle attribution — ALL exercised with SYNTHETIC inputs
# (no molt build, no live machine probe). The council requires the
# classification + quiescence LOGIC be unit-tested independently of a real run.
# ===========================================================================


def _warm_cell(
    warm_speedup: float,
    *,
    stable: bool = True,
    repeat_stability: str | None = None,
    repeat_ci: tuple[float, float] | None = None,
    repeat_passes: int | None = None,
) -> ps.Cell:
    """A finalized-shape cell with a chosen warm_speedup for classify tests.

    We set warm_speedup directly (the classifier reads it) plus the repeat-CI
    fields so we can drive every branch of classify_cell without a real run.
    """
    c = ps.Cell(
        workload=synthetic_workload("tests/benchmarks/bench_x.py"),
        benchmark="tests/benchmarks/bench_x.py",
        target="native",
        backend="native",
        profile="release-fast",
    )
    c.build_ok = c.molt_ok = c.cpython_ok = True
    c.stable = stable
    c.warm_speedup = warm_speedup
    c.verdict = ps.VERDICT_FAIL_ENGINE if warm_speedup <= 1.0 else ps.VERDICT_GREEN
    if repeat_stability is not None:
        c.repeat_stability = repeat_stability
    if repeat_ci is not None:
        c.repeat_ci_lo, c.repeat_ci_hi = repeat_ci
    if repeat_passes is not None:
        c.repeat_passes = repeat_passes
    return c


# --- Repeat-pass CI ---------------------------------------------------------


def test_warm_ci_single_pass_has_no_interval() -> None:
    # One sample -> median only; no fabricated CI (council: never invent a tight
    # CI from a single pass).
    median, var, lo, hi = ps._warm_speedup_ci([0.66])
    assert median == 0.66
    assert var is None and lo is None and hi is None


def test_warm_ci_tight_red_cluster_is_below_one() -> None:
    # Five tightly-clustered sub-1.0 passes -> CI sits entirely below 1.00.
    median, var, lo, hi = ps._warm_speedup_ci([0.60, 0.61, 0.59, 0.60, 0.62])
    assert 0.59 <= median <= 0.62
    assert hi is not None and hi < 1.00
    assert ps._repeat_stability(lo, hi) == "STABLE_BELOW"


def test_warm_ci_straddling_cluster_crosses_one() -> None:
    # Wide spread bracketing 1.0 -> the CI straddles -> a TIE, not a target.
    median, var, lo, hi = ps._warm_speedup_ci([0.80, 1.30, 0.70, 1.20, 0.95])
    assert lo is not None and hi is not None
    assert lo < 1.00 < hi
    assert ps._repeat_stability(lo, hi) == "STRADDLES"


def test_warm_ci_tight_green_cluster_is_above_one() -> None:
    median, var, lo, hi = ps._warm_speedup_ci([2.00, 2.05, 1.98, 2.02, 2.01])
    assert lo is not None and lo > 1.00
    assert ps._repeat_stability(lo, hi) == "STABLE_ABOVE"


def test_repeat_stability_unconfirmed_when_no_ci() -> None:
    assert ps._repeat_stability(None, None) == "UNCONFIRMED"


def test_warm_ci_empty_is_all_none() -> None:
    assert ps._warm_speedup_ci([]) == (None, None, None, None)


# --- 5-state classification: RED_STABLE / RED_NOISY -------------------------


def test_classify_red_stable_requires_quiescent_stable_and_ci_below() -> None:
    # The TRUE warm-red: quiescent + stable + repeat CI entirely below 1.0.
    c = _warm_cell(
        0.60,
        stable=True,
        repeat_stability="STABLE_BELOW",
        repeat_ci=(0.58, 0.62),
        repeat_passes=5,
    )
    cls, reason = ps.classify_cell(c, quiescent=True)
    assert cls == ps.CLASS_RED_STABLE
    assert "fresh-process loss" in reason
    assert "cost attribution required" in reason


def test_classify_red_noisy_when_not_quiescent() -> None:
    # Same numbers but the machine was NOT quiet -> demoted to RED_NOISY, and the
    # reason NAMES contamination (this is exactly the "0.66 under load" artifact).
    c = _warm_cell(
        0.66,
        stable=True,
        repeat_stability="STABLE_BELOW",
        repeat_ci=(0.62, 0.70),
        repeat_passes=5,
    )
    cls, reason = ps.classify_cell(c, quiescent=False)
    assert cls == ps.CLASS_RED_NOISY
    assert "NOT quiescent" in reason


def test_classify_red_noisy_when_unstable() -> None:
    c = _warm_cell(
        0.60,
        stable=False,
        repeat_stability="STABLE_BELOW",
        repeat_ci=(0.58, 0.62),
        repeat_passes=5,
    )
    cls, reason = ps.classify_cell(c, quiescent=True)
    assert cls == ps.CLASS_RED_NOISY
    assert "unstable" in reason


def test_classify_red_noisy_single_pass_no_ci_is_not_yet_target() -> None:
    # A sub-1.0 cell on a quiet stable machine but with NO repeat CI is NOT yet
    # RED_STABLE — it is RED_NOISY pending --repeat confirmation (Rule: a target
    # needs a confidence interval, not a point estimate).
    c = _warm_cell(0.60, stable=True)  # no repeat fields
    cls, reason = ps.classify_cell(c, quiescent=True)
    assert cls == ps.CLASS_RED_NOISY
    assert "no repeat CI" in reason


def test_classify_ci_governs_over_point_estimate() -> None:
    # A noisy single-pass point estimate of 0.98 (< 1.0) but a repeat CI that
    # clears ABOVE 1.0 is governed by the CI, not the point estimate: the cell is
    # a real GREEN. This proves the repeat CI — not a lone point sample — decides
    # the side of the floor (the council's whole reason for --repeat).
    c = _warm_cell(
        0.98,
        stable=True,
        repeat_stability="STABLE_ABOVE",
        repeat_ci=(1.01, 1.10),
        repeat_passes=5,
    )
    cls, _ = ps.classify_cell(c, quiescent=True)
    assert cls == ps.CLASS_GREEN


# --- 5-state classification: TIE -------------------------------------------


def test_classify_tie_when_ci_straddles() -> None:
    c = _warm_cell(
        0.95,
        stable=True,
        repeat_stability="STRADDLES",
        repeat_ci=(0.85, 1.15),
        repeat_passes=5,
    )
    cls, reason = ps.classify_cell(c, quiescent=True)
    assert cls == ps.CLASS_TIE
    assert "straddles 1.00" in reason


def test_classify_tie_when_warm_exactly_one_single_pass() -> None:
    c = _warm_cell(1.00, stable=True)
    cls, reason = ps.classify_cell(c, quiescent=True)
    assert cls == ps.CLASS_TIE
    assert "statistically CPython" in reason


# --- 5-state classification: GREEN -----------------------------------------


def test_classify_green_stable_quiescent() -> None:
    c = _warm_cell(
        2.50,
        stable=True,
        repeat_stability="STABLE_ABOVE",
        repeat_ci=(2.40, 2.60),
        repeat_passes=5,
    )
    cls, _ = ps.classify_cell(c, quiescent=True)
    assert cls == ps.CLASS_GREEN


def test_classify_green_single_pass_quiescent_stable() -> None:
    # A clear warm win on a quiet stable machine is GREEN even without a repeat
    # CI (a win does not need the same statistical bar a target-red does, but it
    # still must be quiescent + stable).
    c = _warm_cell(3.00, stable=True)
    cls, _ = ps.classify_cell(c, quiescent=True)
    assert cls == ps.CLASS_GREEN


@pytest.mark.parametrize("repeated", [False, True])
def test_classify_apparent_green_requires_quiescence(repeated: bool) -> None:
    # Load can delay CPython as well as Molt; a stable ratio and even a narrow
    # repeat CI cannot establish a quiet-host win from contaminated pairs.
    c = _warm_cell(
        3.00,
        stable=True,
        repeat_stability="STABLE_ABOVE" if repeated else None,
        repeat_ci=(2.9, 3.1) if repeated else None,
        repeat_passes=5 if repeated else None,
    )
    cls, reason = ps.classify_cell(c, quiescent=False)
    assert cls == ps.CLASS_RED_NOISY
    assert "NOT quiescent" in reason
    assert "green unconfirmed" in reason


def test_classify_green_above_demoted_to_noisy_when_unstable() -> None:
    # A point-above cell that is UNSTABLE (volatile samples) is not a confirmed
    # win -> RED_NOISY (green unconfirmed), including on a quiet host.
    c = _warm_cell(3.00, stable=False)
    cls, reason = ps.classify_cell(c, quiescent=True)
    assert cls == ps.CLASS_RED_NOISY
    assert "green unconfirmed" in reason


# --- 5-state classification: DIMENSIONAL_WIN -------------------------------


def test_dimensional_win_on_tie_with_material_rss_drop() -> None:
    # A warm TIE (==1.00) that nonetheless dropped RSS materially vs a baseline is
    # a DIMENSIONAL_WIN per Rule 4 (landed without a warm flip, better elsewhere).
    c = _warm_cell(1.00, stable=True)
    c.molt_peak_rss_mib = 80.0
    baseline = {
        "workload": synthetic_workload("tests/benchmarks/bench_x.py"),
        "molt_peak_rss_mib": 120.0,
    }  # 33% RSS reduction
    cls, reason = ps.classify_cell(c, quiescent=True, baseline_cell=baseline)
    assert cls == ps.CLASS_DIMENSIONAL_WIN
    assert "RSS" in reason


def test_dimensional_win_on_straddle_with_binary_shrink() -> None:
    c = _warm_cell(
        0.97,
        stable=True,
        repeat_stability="STRADDLES",
        repeat_ci=(0.90, 1.05),
        repeat_passes=5,
    )
    c.binary_size_kib = 1800.0
    baseline = {
        "workload": synthetic_workload("tests/benchmarks/bench_x.py"),
        "binary_size_kib": 2400.0,
    }  # 25% smaller
    cls, reason = ps.classify_cell(c, quiescent=True, baseline_cell=baseline)
    assert cls == ps.CLASS_DIMENSIONAL_WIN
    assert "binary" in reason


def test_dimensional_win_requires_material_delta() -> None:
    # A sub-threshold (2%) improvement is NOT a dimensional win -> stays TIE.
    c = _warm_cell(1.00, stable=True)
    c.molt_peak_rss_mib = 98.0
    baseline = {
        "workload": synthetic_workload("tests/benchmarks/bench_x.py"),
        "molt_peak_rss_mib": 100.0,
    }  # only 2% < 5% gate
    cls, _ = ps.classify_cell(c, quiescent=True, baseline_cell=baseline)
    assert cls == ps.CLASS_TIE


def test_dimensional_win_needs_a_baseline() -> None:
    c = _warm_cell(1.00, stable=True)
    c.molt_peak_rss_mib = 50.0
    cls, _ = ps.classify_cell(c, quiescent=True, baseline_cell=None)
    assert cls == ps.CLASS_TIE


def test_dimensional_improvement_higher_is_better_for_cold() -> None:
    c = _warm_cell(1.00, stable=True)
    c.cold_speedup = 1.50
    baseline = {
        "workload": synthetic_workload("tests/benchmarks/bench_x.py"),
        "cold_speedup": 1.00,
    }  # +50% cold improvement
    reason = ps._dimensional_improvement(c, baseline)
    assert reason is not None and "cold" in reason


@pytest.mark.parametrize(
    "metric,current,prior",
    [
        ("molt_peak_rss_mib", 80.0, 120.0),
        ("binary_size_kib", 1800.0, 2400.0),
        ("cold_speedup", 1.50, 1.00),
    ],
)
@pytest.mark.parametrize("identity", ["missing", "different-source"])
def test_dimensional_win_refuses_unbound_or_changed_workload(
    metric, current, prior, identity
) -> None:
    c = _warm_cell(1.00, stable=True)
    setattr(c, metric, current)
    baseline = {metric: prior}
    if identity == "different-source":
        workload = synthetic_workload("tests/benchmarks/bench_x.py")
        workload["sources"][0]["sha256"] = "d" * 64
        baseline["workload"] = workload
    assert ps._dimensional_improvement(c, baseline) is None
    cls, _ = ps.classify_cell(c, quiescent=True, baseline_cell=baseline)
    assert cls == ps.CLASS_TIE


# --- 5-state classification: INFRA passthrough -----------------------------


def test_classify_infra_passthrough_for_build_failed() -> None:
    c = _warm_cell(0.0, stable=False)
    c.verdict = ps.VERDICT_BUILD_FAILED
    cls, _ = ps.classify_cell(c, quiescent=True)
    assert cls == ps.CLASS_INFRA


def test_classify_infra_when_no_warm_number() -> None:
    c = _warm_cell(1.0, stable=True)
    c.warm_speedup = None
    c.verdict = ps.VERDICT_GREEN
    cls, _ = ps.classify_cell(c, quiescent=True)
    assert cls == ps.CLASS_INFRA


# --- apply_classification across a board ------------------------------------


def test_apply_classification_sets_state_on_every_cell() -> None:
    red = _warm_cell(
        0.60,
        stable=True,
        repeat_stability="STABLE_BELOW",
        repeat_ci=(0.58, 0.62),
        repeat_passes=5,
    )
    green = _warm_cell(
        2.0,
        stable=True,
        repeat_stability="STABLE_ABOVE",
        repeat_ci=(1.9, 2.1),
        repeat_passes=5,
    )
    green.benchmark = "tests/benchmarks/bench_y.py"
    green.workload = synthetic_workload(green.benchmark)
    cells = [red, green]
    ps.apply_classification(cells, quiescent=True)
    assert red.classification == ps.CLASS_RED_STABLE
    assert green.classification == ps.CLASS_GREEN
    assert red.measured_quiescent is True and green.measured_quiescent is True


def test_apply_classification_contaminated_demotes_all_reds() -> None:
    red = _warm_cell(
        0.60,
        stable=True,
        repeat_stability="STABLE_BELOW",
        repeat_ci=(0.58, 0.62),
        repeat_passes=5,
    )
    ps.apply_classification([red], quiescent=False)
    assert red.classification == ps.CLASS_RED_NOISY
    assert red.measured_quiescent is False


def test_apply_classification_contamination_invalidates_both_directions() -> None:
    # Delays to either member of the paired comparison can manufacture a
    # ratio in either direction, even when repeated samples are stable.
    red = _warm_cell(
        0.60,
        stable=True,
        repeat_stability="STABLE_BELOW",
        repeat_ci=(0.58, 0.62),
        repeat_passes=5,
    )
    green = _warm_cell(
        10.5,
        stable=True,
        repeat_stability="STABLE_ABOVE",
        repeat_ci=(9.9, 10.9),
        repeat_passes=3,
    )
    green.benchmark = "tests/benchmarks/bench_sum.py"
    green.workload = synthetic_workload(green.benchmark)
    ps.apply_classification([red, green], quiescent=False)
    assert red.classification == ps.CLASS_RED_NOISY
    assert green.classification == ps.CLASS_RED_NOISY
    assert green.measured_quiescent is False


# --- Quiescence gather (synthetic; monkeypatched probes) --------------------


def test_loadavg_uses_portable_os_probe_before_sysctl(monkeypatch) -> None:
    install_module_os_view(monkeypatch, ps, name="posix")
    monkeypatch.setattr(ps.os, "getloadavg", lambda: (3.25, 2.0, 1.0), raising=False)
    monkeypatch.setattr(
        ps,
        "_metadata_probe",
        lambda *args, **kwargs: pytest.fail("sysctl fallback should not run"),
    )
    assert ps._loadavg_1m() == 3.25


def test_loadavg_falls_back_to_sysctl_when_os_probe_missing(monkeypatch) -> None:
    install_module_os_view(monkeypatch, ps, name="posix")
    monkeypatch.delattr(ps.os, "getloadavg", raising=False)

    def fake_metadata_probe(cmd: list[str], **kwargs) -> SimpleNamespace:
        assert cmd == ["sysctl", "-n", "vm.loadavg"]
        return SimpleNamespace(stdout="{ 4.50 4.00 3.00 }")

    monkeypatch.setattr(ps, "_metadata_probe", fake_metadata_probe)
    assert ps._loadavg_1m() == 4.5


def test_loadavg_uses_windows_cpu_load_probe(monkeypatch) -> None:
    install_module_os_view(monkeypatch, ps, name="nt")
    monkeypatch.setattr(ps, "_ncpu", lambda: 8)

    def fake_metadata_probe(cmd: list[str], **kwargs) -> SimpleNamespace:
        assert cmd[:6] == [
            "powershell.exe",
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-WindowStyle",
        ]
        assert "Win32_Processor" in cmd[-1]
        return SimpleNamespace(returncode=0, stdout="25\n", stderr="")

    monkeypatch.setattr(ps, "_metadata_probe", fake_metadata_probe)

    assert ps._loadavg_1m() == 2.0


def test_ncpu_uses_portable_os_probe_before_sysctl(monkeypatch) -> None:
    install_module_view(monkeypatch, "os", os, ps, cpu_count=lambda: 6)
    monkeypatch.setattr(
        ps,
        "_metadata_probe",
        lambda *args, **kwargs: pytest.fail("sysctl fallback should not run"),
    )
    assert ps._ncpu() == 6


def test_ncpu_falls_back_to_sysctl_when_os_probe_missing(monkeypatch) -> None:
    install_module_view(monkeypatch, "os", os, ps, cpu_count=lambda: None)

    def fake_metadata_probe(cmd: list[str], **kwargs) -> SimpleNamespace:
        assert cmd == ["sysctl", "-n", "hw.ncpu"]
        return SimpleNamespace(stdout="12")

    monkeypatch.setattr(ps, "_metadata_probe", fake_metadata_probe)
    assert ps._ncpu() == 12


def test_list_build_processes_uses_windows_cim_snapshot(monkeypatch) -> None:
    install_module_os_view(monkeypatch, ps, name="nt")
    monkeypatch.setattr(ps.os, "getpid", lambda: 100)
    monkeypatch.setattr(ps.os, "getppid", lambda: 101)
    payload = [
        {"ProcessId": 100, "Name": "python.exe", "CommandLine": "self rustc.exe"},
        {"ProcessId": 200, "Name": "cargo.exe", "CommandLine": "cargo build"},
        {"ProcessId": 201, "Name": "rustc.exe", "CommandLine": None},
        {"ProcessId": 202, "Name": "Codex.exe", "CommandLine": "codex cargo"},
        {
            "ProcessId": 203,
            "Name": "python.exe",
            "CommandLine": "python -m molt build app.py",
        },
        {
            "ProcessId": 204,
            "Name": "tail.exe",
            "CommandLine": (
                '"C:\\Program Files\\Git\\usr\\bin\\tail.exe" -f '
                "logs/proof_queue/runs/20260707-backend-failclosed-cargo.runner.log"
            ),
        },
        {
            "ProcessId": 205,
            "Name": "grep.exe",
            "CommandLine": '"grep.exe" -E "Compiling molt-backend|cargo" proof.log',
        },
    ]

    def fake_metadata_probe(cmd: list[str], **kwargs) -> SimpleNamespace:
        assert cmd[:6] == [
            "powershell.exe",
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-WindowStyle",
        ]
        assert "Win32_Process" in cmd[-1]
        return SimpleNamespace(returncode=0, stdout=json.dumps(payload), stderr="")

    monkeypatch.setattr(ps, "_metadata_probe", fake_metadata_probe)

    procs = ps._list_build_processes()

    assert [p["pid"] for p in procs] == [200, 201, 203]
    assert all("codex" not in p["cmd"].lower() for p in procs)


@pytest.mark.parametrize("platform,flags", [("linux", "-af"), ("darwin", "-fl")])
def test_list_build_processes_filters_posix_log_observers(
    monkeypatch, platform, flags
) -> None:
    install_module_os_view(monkeypatch, ps, name="posix")
    install_module_view(monkeypatch, "sys", sys, ps, platform=platform)
    monkeypatch.setattr(ps.os, "getpid", lambda: 10)
    monkeypatch.setattr(ps.os, "getppid", lambda: 11)

    def fake_metadata_probe(cmd: list[str], **kwargs) -> SimpleNamespace:
        assert cmd[:2] == ["pgrep", flags]
        return SimpleNamespace(
            stdout=(
                "20 cargo build -p molt-runtime\n"
                "21 /usr/bin/tail -f logs/proof_queue/runs/proof-cargo.runner.log\n"
                "22 /usr/bin/grep -E 'Compiling molt-backend|cargo' proof.log\n"
                "23 python -m molt build app.py\n"
            )
        )

    monkeypatch.setattr(ps, "_metadata_probe", fake_metadata_probe)

    procs = ps._list_build_processes()

    assert [p["pid"] for p in procs] == [20, 23]


def test_gather_quiescence_quiet_when_idle(monkeypatch) -> None:
    monkeypatch.setattr(ps, "_list_build_processes", lambda: [])
    monkeypatch.setattr(ps, "_loadavg_1m", lambda: 2.5)
    monkeypatch.setattr(ps, "_ncpu", lambda: 18)
    monkeypatch.setattr(ps, "_runnable_thread_count", lambda: 1)
    monkeypatch.setattr(ps, "_thermal_ok", lambda: (True, "ok"))
    q = ps.gather_quiescence()
    assert q["quiet"] is True
    assert q["reasons"] == []
    # The council-mandated NEW provenance fields are present.
    assert q["active_molt_processes"] == []
    assert q["active_cargo_or_rustc_processes"] == []
    assert q["loadavg_1m"] == 2.5
    assert q["ncpu"] == 18
    assert q["runnable_signal"] == 1


def test_gather_quiescence_not_quiet_when_build_active(monkeypatch) -> None:
    monkeypatch.setattr(
        ps,
        "_list_build_processes",
        lambda: [{"pid": 4242, "cmd": "cargo build -p molt-backend"}],
    )
    monkeypatch.setattr(ps, "_loadavg_1m", lambda: 2.0)
    monkeypatch.setattr(ps, "_ncpu", lambda: 18)
    monkeypatch.setattr(ps, "_runnable_thread_count", lambda: 1)
    monkeypatch.setattr(ps, "_thermal_ok", lambda: (True, "ok"))
    q = ps.gather_quiescence()
    assert q["quiet"] is False
    assert any("active build process" in r for r in q["reasons"])
    assert q["active_cargo_or_rustc_processes"]


@pytest.mark.parametrize(
    "image",
    [
        "molt-backend",
        "molt-backend.native_backend.exe",
        "molt-backend.llvm_native_backend.exe",
        "molt-wasm-facts",
        "molt-wasm-facts.host_tool.exe",
    ],
)
def test_feature_variant_compilers_are_build_processes(image) -> None:
    assert ps._is_build_process_command(f"{image} --daemon", image_name=image)
    assert not ps._is_build_process_command(f"tail {image}", image_name="tail")


@pytest.mark.parametrize(
    "os_name,platform,flags",
    [("posix", "linux", "-af"), ("posix", "darwin", "-fl"), ("nt", "win32", None)],
)
@pytest.mark.parametrize(
    "image",
    [
        "molt-backend.llvm_native_backend.exe",
        "molt-wasm-facts",
        "molt-wasm-facts.host_tool.exe",
    ],
)
def test_host_tools_reach_quiescence_through_platform_discovery(
    monkeypatch, os_name, platform, flags, image
) -> None:
    install_module_os_view(monkeypatch, ps, name=os_name)
    install_module_view(monkeypatch, "sys", sys, ps, platform=platform)
    monkeypatch.setattr(ps.os, "getpid", lambda: 10)
    monkeypatch.setattr(ps.os, "getppid", lambda: 11)
    command = f"/compiler/bin/{image} --scan-wasm-link-facts"

    def probe(argv, **kwargs):
        if os_name == "posix":
            assert argv[:2] == ["pgrep", flags]
            # Honor the actual discovery filter: returning every fixture row
            # would conceal a missing producer before final classification.
            found = bool(re.search(argv[2], command))
            return subprocess.CompletedProcess(
                argv, 0 if found else 1, f"20 {command}\n" if found else "", ""
            )
        assert argv[0] == "powershell.exe"
        return subprocess.CompletedProcess(
            argv,
            0,
            json.dumps([{"ProcessId": 20, "Name": image, "CommandLine": command}]),
            "",
        )

    monkeypatch.setattr(ps, "_metadata_probe", probe)
    assert ps._list_build_processes() == [{"pid": 20, "cmd": command}]


def test_backend_log_and_symbol_names_are_not_compiler_images() -> None:
    for name in (
        "molt-backend.log",
        "molt-backend.pdb",
        "molt-backend.native_backend.exe.log",
    ):
        assert not ps._is_build_process_command(name, image_name=name)


def test_gather_quiescence_not_quiet_when_load_over_threshold(monkeypatch) -> None:
    # load 12 > 18*0.5=9 -> not quiet, even with no build process visible.
    monkeypatch.setattr(ps, "_list_build_processes", lambda: [])
    monkeypatch.setattr(ps, "_loadavg_1m", lambda: 12.0)
    monkeypatch.setattr(ps, "_ncpu", lambda: 18)
    monkeypatch.setattr(ps, "_runnable_thread_count", lambda: 1)
    monkeypatch.setattr(ps, "_thermal_ok", lambda: (True, "ok"))
    q = ps.gather_quiescence()
    assert q["quiet"] is False
    assert any("load" in r for r in q["reasons"])


def test_gather_quiescence_probe_failure_cannot_certify(monkeypatch) -> None:
    # If pgrep is unavailable we must NOT certify quiet (fail-closed authority).
    monkeypatch.setattr(
        ps,
        "_list_build_processes",
        lambda: [{"pid": -1, "cmd": "pgrep-unavailable", "probe_failed": True}],
    )
    monkeypatch.setattr(ps, "_loadavg_1m", lambda: 1.0)
    monkeypatch.setattr(ps, "_ncpu", lambda: 18)
    monkeypatch.setattr(ps, "_runnable_thread_count", lambda: 0)
    monkeypatch.setattr(ps, "_thermal_ok", lambda: (True, "ok"))
    q = ps.gather_quiescence()
    assert q["quiet"] is False
    assert any("probe" in r for r in q["reasons"])


def test_gather_quiescence_runnable_storm_flags_contention(monkeypatch) -> None:
    # Many runnable threads (build storm load not yet caught by EWMA) -> not quiet.
    monkeypatch.setattr(ps, "_list_build_processes", lambda: [])
    monkeypatch.setattr(ps, "_loadavg_1m", lambda: 2.0)
    monkeypatch.setattr(ps, "_ncpu", lambda: 18)
    monkeypatch.setattr(ps, "_runnable_thread_count", lambda: 30)
    monkeypatch.setattr(ps, "_thermal_ok", lambda: (True, "ok"))
    q = ps.gather_quiescence()
    assert q["quiet"] is False
    assert any("runnable" in r for r in q["reasons"])


def test_wait_for_quiescence_returns_immediate_quiet_sample(monkeypatch) -> None:
    quiet = {"quiet": True, "reasons": [], "loadavg_1m": 2.0}
    monkeypatch.setattr(ps, "gather_quiescence", lambda: dict(quiet))
    sleeps: list[float] = []

    q = ps.wait_for_quiescence(
        timeout_s=30.0,
        poll_s=5.0,
        sleep_fn=sleeps.append,
    )

    assert q["quiet"] is True
    assert q["quiescence_wait_attempts"] == 1
    assert q["quiescence_waited_s"] == 0.0
    assert sleeps == []


def test_wait_for_quiescence_resamples_until_quiet(monkeypatch) -> None:
    samples = [
        {"quiet": False, "reasons": ["1-min load 18 > threshold 12"]},
        {"quiet": True, "reasons": [], "loadavg_1m": 4.0},
    ]
    monkeypatch.setattr(ps, "gather_quiescence", lambda: dict(samples.pop(0)))
    sleeps: list[float] = []
    waits: list[str] = []

    q = ps.wait_for_quiescence(
        timeout_s=30.0,
        poll_s=5.0,
        sleep_fn=sleeps.append,
        emit_wait=lambda sample, attempt, sleep_s, remaining_s: waits.append(
            f"{attempt}:{sleep_s}:{remaining_s}:{';'.join(sample['reasons'])}"
        ),
    )

    assert q["quiet"] is True
    assert q["quiescence_wait_attempts"] == 2
    assert q["quiescence_waited_s"] == 5.0
    assert sleeps == [5.0]
    assert waits == ["1:5.0:30.0:1-min load 18 > threshold 12"]


def test_wait_for_quiescence_returns_final_noisy_sample_after_timeout(
    monkeypatch,
) -> None:
    monkeypatch.setattr(
        ps,
        "gather_quiescence",
        lambda: {"quiet": False, "reasons": ["still noisy"]},
    )
    sleeps: list[float] = []

    q = ps.wait_for_quiescence(
        timeout_s=12.0,
        poll_s=5.0,
        sleep_fn=sleeps.append,
    )

    assert q["quiet"] is False
    assert q["reasons"] == ["still noisy"]
    assert q["quiescence_wait_attempts"] == 4
    assert q["quiescence_waited_s"] == 12.0
    assert sleeps == [5.0, 5.0, 2.0]


def test_require_quiescent_forces_nonauthoritative(monkeypatch) -> None:
    # --require-quiescent + a non-quiet machine => provenance.authoritative False
    # even on a clean origin/main tree.
    monkeypatch.setattr(ps, "_git_output", lambda args: _fake_git(args))
    monkeypatch.setattr(
        ps.perf_methodology, "identity", lambda: dict(LOCKED_METHODOLOGY)
    )
    noisy = {
        "quiet": False,
        "reasons": ["1 active build process(es): 1:cargo"],
        "active_molt_processes": [],
        "active_cargo_or_rustc_processes": [{"pid": 1}],
        "loadavg_1m": 12.0,
        "ncpu": 18,
        "runnable_signal": 5,
        "loadavg_threshold": 9.0,
        "thermal_ok": True,
        "thermal_note": None,
    }
    prov = ps.gather_provenance(None, quiescence=noisy, require_quiescent=True)
    assert prov["authoritative"] is False
    assert "quiescent" in prov["authoritative_reason"].lower()
    # Without --require-quiescent the SAME noisy machine does not block authority
    # (the machine state is still recorded, just not gating).
    prov2 = ps.gather_provenance(None, quiescence=noisy, require_quiescent=False)
    assert prov2["authoritative"] is True
    assert prov2["quiescent"] is False


def test_main_refuses_nonauthoritative_before_batch_build(
    monkeypatch, tmp_path, capsys
) -> None:
    monkeypatch.setattr(
        ps,
        "_resolve_benchmark_set",
        lambda _set, _benchmark, **_kwargs: [Path("tests/benchmarks/bench_fib.py")],
    )
    monkeypatch.setattr(
        ps,
        "_resolve_benchmark_cpython",
        lambda _explicit: ps.CpythonOracle(
            benchmark_oracle_interpreter(sys.executable, "3.12.13")
        ),
    )
    monkeypatch.setattr(
        ps,
        "gather_quiescence",
        lambda: {
            "quiet": False,
            "reasons": ["1 active build process(es): 1:cargo"],
            "active_molt_processes": [],
            "active_cargo_or_rustc_processes": [{"pid": 1}],
            "loadavg_1m": 12.0,
            "ncpu": 18,
            "runnable_signal": 5,
            "loadavg_threshold": 9.0,
            "thermal_ok": True,
            "thermal_note": None,
        },
    )
    monkeypatch.setattr(
        ps,
        "gather_provenance",
        lambda *_args, **_kwargs: {
            "authoritative": False,
            "authoritative_reason": "machine NOT quiescent",
            "backend_binary_identity": {},
        },
    )

    def fail_batch_server(*_args, **_kwargs):
        raise AssertionError("batch build server must not start")

    monkeypatch.setattr(ps.bench, "_BenchBatchBuildServer", fail_batch_server)
    out = tmp_path / "board.json"

    rc = ps.main(
        [
            "--benchmark",
            "tests/benchmarks/bench_fib.py",
            "--backend",
            "native",
            "--profile",
            "release-fast",
            "--require-quiescent",
            "--out",
            str(out),
        ]
    )

    assert rc == 1
    assert not out.exists()
    assert "refusing non-authoritative measurement" in capsys.readouterr().err


# Direct measured-process custody, clocks and spoof controls live in the owning
# test_direct_run_process_custody.py family; no stderr receipt parser remains.


def test_profiling_popen_uses_benchmark_process_group(monkeypatch) -> None:
    calls: list[dict] = []

    def _fake_limits_from_env(prefix, env):
        calls.append({"limits_prefix": prefix, "limits_env": env})
        return "limits"

    def _fake_process_group_kwargs(limits, *, env):
        calls.append({"pg_limits": limits, "pg_env": env})
        return {"start_new_session": True}

    class _FakePopen:
        def __init__(self, cmd, **kwargs):
            calls.append({"cmd": cmd, **kwargs})

    monkeypatch.setattr(
        ps.harness_memory_guard,
        "limits_from_env",
        _fake_limits_from_env,
    )
    monkeypatch.setattr(
        ps.harness_memory_guard,
        "batch_process_group_kwargs",
        _fake_process_group_kwargs,
    )
    install_module_view(monkeypatch, "subprocess", subprocess, ps, Popen=_FakePopen)

    proc = ps._profiling_popen(["sample", "target"], env={"K": "V"})

    assert isinstance(proc, _FakePopen)
    assert calls[0] == {"limits_prefix": "MOLT_BENCH", "limits_env": {"K": "V"}}
    assert calls[1] == {"pg_limits": "limits", "pg_env": {"K": "V"}}
    launch = calls[2]
    assert launch["cmd"] == ["sample", "target"]
    assert launch["env"] == {"K": "V"}
    assert launch["stdout"] == ps.subprocess.DEVNULL
    assert launch["stderr"] == ps.subprocess.DEVNULL
    assert launch["text"] is True
    assert launch["start_new_session"] is True


# --- Cycle attribution (Rule 1: cycles, not alloc-count) --------------------


def test_capture_cycle_profile_documents_unavailable_sampler(monkeypatch) -> None:
    # When /usr/bin/sample is absent we return a DOCUMENTED note, never a fake
    # signal and never a crash (Rule 1's fallback).
    monkeypatch.setattr(ps, "_resolve_sampler", lambda: None)
    out = ps.capture_cycle_profile(
        ["/tmp/nonexistent-bin"],
        env={},
        rss_mb=512,
        timeout_s=5,
    )
    assert out["available"] is False
    assert out["top_symbols"] == []
    assert "unavailable" in out["note"]


# --- print-provenance smoke (the function that was missing) -----------------


def test_print_provenance_emits_all_new_fields(capsys, monkeypatch) -> None:
    monkeypatch.setattr(ps, "_git_output", lambda args: _fake_git(args))
    monkeypatch.setattr(
        ps.perf_methodology, "identity", lambda: dict(LOCKED_METHODOLOGY)
    )
    q = {
        "quiet": True,
        "reasons": [],
        "active_molt_processes": [],
        "active_cargo_or_rustc_processes": [],
        "loadavg_1m": 2.5,
        "ncpu": 18,
        "runnable_signal": 1,
        "loadavg_threshold": 9.0,
        "thermal_ok": True,
        "thermal_note": "ok",
    }
    prov = ps.gather_provenance(None, quiescence=q, require_quiescent=True)
    ps._print_provenance(prov)
    out = capsys.readouterr().out
    for field in (
        "origin_sha",
        "candidate_sha",
        "dirty_tree",
        "runtime_identity",
        "backend_binary_identity",
        "active_molt_processes",
        "active_cargo_or_rustc_processes",
        "loadavg_1m",
        "ncpu",
        "runnable_signal",
    ):
        assert field in out


# ===========================================================================
# #76 warm-hot cycle attribution: inner-repeat + launch-dominance + refusal
# ===========================================================================

from tools import perf_inner_repeat as ir  # noqa: E402

pytestmark = pytest.mark.usefixtures("host_syntax_facts")


_LOOPABLE_BENCH = (
    "def main() -> None:\n"
    "    total = 0\n"
    "    for i in range(10):\n"
    "        total += i\n"
    "    print(total)\n"
    "\n\n"
    'if __name__ == "__main__":\n'
    "    main()\n"
)


# --- inner-repeat transform: the SEMANTICS-PRESERVING wrap ------------------


def test_inner_repeat_wraps_canonical_main_shape() -> None:
    plan = ir.analyze(_LOOPABLE_BENCH, inner_loops=50)
    assert plan.ok is True
    assert plan.inner_loops == 50
    assert plan.entry == "main"
    # The guard now loops main(); the rest of the program is intact.
    assert "for _ in range(50):" in plan.source
    assert "main()" in plan.source
    assert "def main(" in plan.source


def test_inner_repeat_output_is_one_shot_repeated_n_times() -> None:
    # The transform must be semantics-preserving: running it under CPython prints
    # the one-shot output exactly N times (proven without any molt build).
    import tempfile

    one = harness_memory_guard.guarded_completed_process(
        [sys.executable, "-c", _LOOPABLE_BENCH],
        prefix="MOLT_PYTEST",
        capture_output=True,
        text=True,
        timeout=30.0,
        cwd=REPO_ROOT,
    ).stdout
    plan = ir.analyze(_LOOPABLE_BENCH, inner_loops=4)
    with tempfile.NamedTemporaryFile("w", suffix=".py", delete=False) as f:
        f.write(plan.source)
        path = f.name
    try:
        looped = harness_memory_guard.guarded_completed_process(
            [sys.executable, path],
            prefix="MOLT_PYTEST",
            capture_output=True,
            text=True,
            timeout=30.0,
            cwd=REPO_ROOT,
        ).stdout
    finally:
        Path(path).unlink()
    assert looped == one * 4


def test_inner_repeat_refuses_when_main_mutates_module_state() -> None:
    # A `global` in main() makes a repeat accumulate into module state -> the
    # second iteration diverges. Must REFUSE (fail-closed), never wrap.
    src = (
        "g = 0\n"
        "def main() -> None:\n"
        "    global g\n"
        "    g += 1\n"
        "    print(g)\n"
        '\nif __name__ == "__main__":\n'
        "    main()\n"
    )
    plan = ir.analyze(src, inner_loops=10)
    assert plan.ok is False
    assert plan.source is None
    assert "global" in plan.reason


def test_inner_repeat_refuses_unrecognized_guard_body() -> None:
    # An extra statement in the guard would be multiplied incorrectly by the loop.
    src = (
        "def main() -> None:\n    print(1)\n"
        '\nif __name__ == "__main__":\n'
        "    print(0)\n    main()\n"
    )
    plan = ir.analyze(src, inner_loops=10)
    assert plan.ok is False
    assert "not exactly" in plan.reason


def test_inner_repeat_refuses_missing_guard() -> None:
    src = "def main() -> None:\n    print(1)\nmain()\n"
    plan = ir.analyze(src, inner_loops=10)
    assert plan.ok is False
    assert "guard" in plan.reason


def test_inner_repeat_refuses_main_with_required_args() -> None:
    src = (
        'def main(x) -> None:\n    print(x)\n\nif __name__ == "__main__":\n    main()\n'
    )
    plan = ir.analyze(src, inner_loops=10)
    assert plan.ok is False
    assert "argument" in plan.reason


def test_inner_repeat_refuses_n_below_two() -> None:
    plan = ir.analyze(_LOOPABLE_BENCH, inner_loops=1)
    assert plan.ok is False
    assert "< 2" in plan.reason


def test_inner_repeat_refuses_syntax_error() -> None:
    plan = ir.analyze("def main(:\n", inner_loops=10)
    assert plan.ok is False
    assert "does not parse" in plan.reason


def test_inner_repeat_refuses_two_main_defs() -> None:
    src = (
        "def main() -> None:\n    pass\n"
        "def main() -> None:\n    pass\n"
        '\nif __name__ == "__main__":\n    main()\n'
    )
    plan = ir.analyze(src, inner_loops=10)
    assert plan.ok is False
    assert "exactly one" in plan.reason


# --- launch-dominance classification + the REFUSAL gate ---------------------


def test_is_launch_frame_matches_dyld_start_only() -> None:
    assert ps._is_launch_frame("_dyld_start", "dyld") is True
    # A same-named symbol in the program binary is NOT launch (lib differs).
    assert ps._is_launch_frame("_dyld_start", "bench_x_molt") is False
    assert ps._is_launch_frame("molt_user_main", "bench_x_molt") is False


def test_classify_launch_dominance_one_shot_is_launch_dominated() -> None:
    # The one-shot shape from #69: _dyld_start swamps the leaderboard -> refuse.
    syms = [
        {"symbol": "_dyld_start", "self_samples": 170, "lib": "dyld"},
        {"symbol": "mach_msg2_trap", "self_samples": 16, "lib": "dyld"},
        {"symbol": "???", "self_samples": 6, "lib": "bench_x_molt"},
    ]
    bd = ps.classify_launch_dominance(syms)
    assert bd["launch_dominates"] is True
    assert bd["launch_fraction"] > 0.8


def test_classify_launch_dominance_looped_is_not_dominated() -> None:
    # After inner-repeat: in-binary frames dominate, launch is a sliver -> OK.
    syms = [
        {"symbol": "split_field_bounds", "self_samples": 148, "lib": "etl_molt"},
        {"symbol": "etl__molt_user_main", "self_samples": 140, "lib": "etl_molt"},
        {"symbol": "_dyld_start", "self_samples": 20, "lib": "dyld"},
    ]
    bd = ps.classify_launch_dominance(syms)
    assert bd["launch_dominates"] is False
    assert bd["launch_fraction"] < 0.10
    assert bd["total"] == 308  # 148 + 140 + 20
    assert bd["in_binary_samples"] == 288  # 148 + 140 (launch excluded)


def test_classify_launch_dominance_empty_refuses() -> None:
    bd = ps.classify_launch_dominance([])
    assert bd["launch_dominates"] is True  # no signal -> cannot attribute
    assert bd["total"] == 0


def test_classify_launch_dominance_at_threshold_refuses() -> None:
    # Exactly at the 40% refusal fraction is treated as dominated (>=).
    syms = [
        {"symbol": "_dyld_start", "self_samples": 40, "lib": "dyld"},
        {"symbol": "hot", "self_samples": 60, "lib": "bench_molt"},
    ]
    bd = ps.classify_launch_dominance(syms)
    assert bd["launch_fraction"] == 0.40
    assert bd["launch_dominates"] is True


def test_top_in_binary_frames_filters_to_the_binary() -> None:
    syms = [
        {"symbol": "__findenv_locked", "self_samples": 190, "lib": "libsystem_c.dylib"},
        {"symbol": "hot_a", "self_samples": 100, "lib": "bench_molt"},
        {"symbol": "_tlv_get_addr", "self_samples": 90, "lib": "libdyld.dylib"},
        {"symbol": "hot_b", "self_samples": 50, "lib": "bench_molt"},
    ]
    top = ps.top_in_binary_frames(syms, binary_lib="bench_molt", top_n=10)
    assert [t["symbol"] for t in top] == ["hot_a", "hot_b"]
    # leaderboard_pct is the share of the WHOLE leaderboard (430 total).
    assert abs(top[0]["leaderboard_pct"] - 100 * 100 / 430) < 0.05


# --- capture_hot_only_profile: documented fallbacks (no real build) ----------


def test_capture_hot_only_documents_unavailable_sampler(monkeypatch) -> None:
    monkeypatch.setattr(ps, "_resolve_sampler", lambda: None)
    out = ps.capture_hot_only_profile(
        Path("/tmp/nonexistent-bin"),
        run_args=[],
        env={},
        rss_mb=512,
        inner_loops=40,
    )
    assert out["available"] is False
    assert out["refused"] is True
    assert "unavailable" in out["refused_reason"]
    assert out["in_binary_top"] == []


def test_capture_hot_only_refuses_on_oom_with_leak_reason(monkeypatch) -> None:
    # If the inner-repeat amplifies a per-iteration leak past the RSS cap, the
    # size run OOMs -> refuse with the leak reason (never sample a dying process).
    monkeypatch.setattr(ps, "_resolve_sampler", lambda: "/usr/bin/sample")

    def _fake_size(cmd, *, env, rss_mb, timeout_s, label):
        return ps.RunOutcome(
            ok=False,
            elapsed_s=2.9,
            peak_rss_mib=float(rss_mb),
            status="oom",
            exit_code=137,
        )

    monkeypatch.setattr(ps, "_run_measured_command", _fake_size)
    out = ps.capture_hot_only_profile(
        Path("/tmp/whatever-bin"),
        run_args=[],
        env={},
        rss_mb=2048,
        inner_loops=400,
    )
    assert out["available"] is False
    assert out["refused"] is True
    assert out.get("leak_suspected") is True
    assert "LEAK" in out["refused_reason"]
    assert "LOWER --inner-repeat" in out["refused_reason"]
    assert out["size_status"] == "oom"
    assert out["size_exit_code"] == 137


def test_capture_hot_only_refusal_preserves_size_failure_tails(monkeypatch) -> None:
    monkeypatch.setattr(ps, "_resolve_sampler", lambda: "/usr/bin/sample")

    def _fake_size(cmd, *, env, rss_mb, timeout_s, label):
        return ps.RunOutcome(
            ok=False,
            elapsed_s=1.0,
            peak_rss_mib=64.0,
            status="nonzero",
            exit_code=2,
            stdout_tail="partial stdout\n",
            stderr_tail="traceback tail\n",
        )

    monkeypatch.setattr(ps, "_run_measured_command", _fake_size)
    out = ps.capture_hot_only_profile(
        Path("/tmp/whatever-bin"),
        run_args=[],
        env={},
        rss_mb=2048,
        inner_loops=40,
    )
    assert out["available"] is False
    assert out["refused"] is True
    assert out["size_status"] == "nonzero"
    assert out["size_exit_code"] == 2
    assert out["size_stdout_tail"] == "partial stdout\n"
    assert out["size_stderr_tail"] == "traceback tail\n"


def test_capture_hot_only_refuses_when_runtime_too_short(monkeypatch) -> None:
    # If the looped runtime cannot carve a steady window after warmup, refuse
    # with "increase --inner-repeat" (never sample a window that overruns exit).
    monkeypatch.setattr(ps, "_resolve_sampler", lambda: "/usr/bin/sample")

    def _fake_short(cmd, *, env, rss_mb, timeout_s, label):
        return ps.RunOutcome(
            ok=True,
            elapsed_s=0.4,
            peak_rss_mib=100.0,
            status="ok",
            exit_code=0,
        )

    monkeypatch.setattr(ps, "_run_measured_command", _fake_short)
    out = ps.capture_hot_only_profile(
        Path("/tmp/whatever-bin"),
        run_args=[],
        env={},
        rss_mb=2048,
        inner_loops=3,
        warmup_s=0.6,
        window_s=3.0,
    )
    assert out["available"] is False
    assert out["refused"] is True
    assert "increase --inner-repeat" in out["refused_reason"]


# --- Sharded measurement ----------------------------------------------------


def _shard_api() -> dict:
    return {"bench_suites": SimpleNamespace(canonical_benchmark_key=Path.as_posix)}


@pytest.mark.parametrize("count", [1, 3, 4, 10])
def test_shards_cover_the_benchmark_set_exactly_once(count: int) -> None:
    from tools import perf_scoreboard_cli as cli

    scripts = [Path(f"tests/benchmarks/bench_{name}.py") for name in "abcdefghij"]
    selections = [
        cli.select_shard(_shard_api(), scripts, (index, count), set_name="core")
        for index in range(count)
    ]
    chosen = [script for selected, _record in selections for script in selected]
    assert sorted(chosen) == sorted(scripts)
    assert len(chosen) == len(set(chosen))
    for index, (selected, record) in enumerate(selections):
        assert record["id"] == index and record["count"] == count
        assert record["members"] == sorted(path.as_posix() for path in selected)
        assert record["set_members"] == sorted(path.as_posix() for path in scripts)
        assert selected == [script for script in scripts if script in set(selected)]
    again = cli.select_shard(_shard_api(), scripts, (count - 1, count), set_name="core")
    assert again == selections[-1]


@pytest.mark.parametrize("spec", ["1", "1/1", "0/0", "a/2", "-1/2", "2/2"])
def test_shard_spec_rejects_ids_outside_the_count(spec: str) -> None:
    import argparse

    from tools import perf_scoreboard_cli as cli

    with pytest.raises(argparse.ArgumentTypeError):
        cli._parse_shard(spec)


def _shard_record(index: int, members: list[str], everything: list[str]) -> dict:
    return {
        "id": index,
        "count": 2,
        "set": "core",
        "members": members,
        "set_members": everything,
    }


def test_shard_coverage_accepts_only_a_complete_disjoint_plan() -> None:
    everything = ["a.py", "b.py", "c.py"]
    first = (
        Path("s0"),
        _shard_record(0, ["a.py", "c.py"], everything),
        ["c.py", "a.py"],
    )
    second = (Path("s1"), _shard_record(1, ["b.py"], everything), ["b.py"])
    assert ps._shard_coverage_problem([first, second]) is None
    assert ps._shard_coverage_problem([(Path("x"), None, ["a.py"])]) is None
    assert "missing" in ps._shard_coverage_problem([first])
    assert "repeats" in ps._shard_coverage_problem([first, first])
    assert "unsharded" in ps._shard_coverage_problem(
        [first, (Path("x"), None, ["b.py"])]
    )
    short_run = (second[0], second[1], [])
    assert "exactly its shard members" in ps._shard_coverage_problem([first, short_run])
    other_plan = (
        second[0],
        _shard_record(1, ["b.py"], ["a.py", "b.py", "c.py", "d.py"]),
        ["b.py"],
    )
    assert "different shard plan" in ps._shard_coverage_problem([first, other_plan])
    overlapping = (
        second[0],
        _shard_record(1, ["a.py", "b.py"], everything),
        ["a.py", "b.py"],
    )
    assert "exactly once" in ps._shard_coverage_problem([first, overlapping])


def _shard_board(
    benchmark: str,
    record: dict | None,
    *,
    planned_cells: tuple[schema.PlannedCell, ...] | None = None,
    run_state: Literal["partial", "complete"] = "complete",
) -> dict:
    cell = _cell(
        benchmark=benchmark,
        warm_molt_s=0.10,
        warm_cpython_s=0.20,
        cold_molt_s=0.11,
        cold_cpython_s=0.25,
    )
    cell.finalize(budget_ms=1000.0, authoritative=True)
    _release_evidence(cell)
    doc = _board(
        [cell],
        planned_cells=planned_cells,
        run_state=run_state,
        provenance={
            **LOCKED_METHODOLOGY,
            "diverges_from_origin": False,
            "quiescent": True,
            "require_quiescent": True,
            "producer_invocations": [],
            "authoritative": run_state == "complete",
            **({"shard": record} if record is not None else {}),
        },
    )
    doc["git_rev"] = doc["provenance"]["origin_sha"]
    return doc


def test_merge_of_shard_boards_requires_every_shard(
    tmp_path: Path, capsys: pytest.CaptureFixture[str], monkeypatch: pytest.MonkeyPatch
) -> None:
    everything = ["tests/benchmarks/bench_a.py", "tests/benchmarks/bench_b.py"]
    docs = [
        _shard_board(benchmark, {**_shard_record(index, [benchmark], everything)})
        for index, benchmark in enumerate(everything)
    ]
    paths = []
    for index, doc in enumerate(docs):
        assert ps.validate_board(doc) == []
        path = tmp_path / f"shard-{index}.json"
        path.write_text(json.dumps(doc), encoding="utf-8")
        paths.append(path)
    monkeypatch.setattr(ps, "benchmark_python_host", _unexpected_projection_host)

    assert ps._merge_boards(paths[:1], tmp_path / "partial.json", no_gate=True) == 3
    assert "shards [1] of 2 are missing" in capsys.readouterr().err
    assert not (tmp_path / "partial.json").exists()

    merged_path = tmp_path / "merged.json"
    assert ps._merge_boards(paths, merged_path, no_gate=True) == 0
    merged = json.loads(merged_path.read_text(encoding="utf-8"))
    assert sorted(merged["benchmarks_run"]) == everything
    assert "shard" not in merged["provenance"]
    assert merged["host"] == docs[0]["host"]
    assert ps.validate_board(merged) == []


def _unexpected_projection_host() -> None:
    pytest.fail("retained scoreboard projection inspected the current Python host")


def test_rebuild_summary_preserves_selected_but_unrun_coordinates(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    first = schema.PlannedCell(
        "tests/benchmarks/bench_a.py", "native", "native", "release-fast"
    )
    missing = schema.PlannedCell(
        "tests/benchmarks/bench_b.py", "native", "native", "release-fast"
    )
    doc = _shard_board(
        first.benchmark, None, planned_cells=(first, missing), run_state="partial"
    )
    path = tmp_path / "partial.json"
    path.write_text(json.dumps(doc), encoding="utf-8")
    monkeypatch.setattr(ps, "benchmark_python_host", _unexpected_projection_host)
    assert ps._rebuild_summary(path, no_gate=True, allow_nonauthoritative=True) == 0
    rebuilt = json.loads(path.read_text(encoding="utf-8"))
    assert rebuilt["host"] == doc["host"]
    assert rebuilt["planned_cells"] == [first.as_record(), missing.as_record()]
    assert rebuilt["coverage"]["selected"] == 2
    assert rebuilt["coverage"]["attempted"] == 1
    assert rebuilt["coverage"]["not_run"] == [missing.as_record()]
    assert rebuilt["run_state"] == "partial"
    assert rebuilt["provenance"]["authoritative"] is False
    assert rebuilt["coverage"]["release_qualified"] == 0
    assert [cell["benchmark"] for cell in schema.flatten_cells(rebuilt)] == [
        first.benchmark
    ]


@pytest.mark.parametrize("leave_unrun", [False, True])
def test_merge_partial_plan_with_disjoint_continuation_retains_observations(
    tmp_path: Path, capsys: pytest.CaptureFixture[str], leave_unrun: bool
) -> None:
    first = schema.PlannedCell(
        "tests/benchmarks/bench_a.py", "native", "native", "release-fast"
    )
    continued = schema.PlannedCell(
        "tests/benchmarks/bench_b.py", "native", "native", "release-fast"
    )
    still_missing = schema.PlannedCell(
        "tests/benchmarks/bench_c.py", "native", "native", "release-fast"
    )
    docs = (
        _shard_board(
            first.benchmark, None, planned_cells=(first, continued), run_state="partial"
        ),
        _shard_board(
            continued.benchmark,
            None,
            planned_cells=(continued, still_missing) if leave_unrun else (continued,),
            run_state="partial",
        ),
    )
    paths = [tmp_path / "first.json", tmp_path / "continuation.json"]
    for path, doc in zip(paths, docs, strict=True):
        path.write_text(json.dumps(doc), encoding="utf-8")
    output = tmp_path / "merged.json"
    assert ps._merge_boards(paths, output, no_gate=True) == 3
    assert not output.exists()
    assert (
        ps._merge_boards(paths, output, no_gate=True, allow_nonauthoritative=True) == 0
    )
    merged = json.loads(output.read_text(encoding="utf-8"))
    expected_plan = [first.as_record(), continued.as_record()]
    if leave_unrun:
        expected_plan.append(still_missing.as_record())
    assert merged["planned_cells"] == expected_plan
    assert merged["coverage"]["selected"] == (3 if leave_unrun else 2)
    assert merged["coverage"]["attempted"] == 2
    assert merged["coverage"]["not_run"] == (
        [still_missing.as_record()] if leave_unrun else []
    )
    # Attempted cells do not prove that the input owners closed their runs.
    assert merged["run_state"] == "partial"
    from tools.perf_scoreboard_report import build_agent_signals

    signals = build_agent_signals(merged, evidence_path=str(output), limit=1)
    assert signals.signals[0].action_code.value == "inspect_run_owner"
    assert merged["provenance"]["authoritative"] is False
    assert merged["coverage"]["release_qualified"] == 0
    assert sorted(cell["benchmark"] for cell in schema.flatten_cells(merged)) == [
        first.benchmark,
        continued.benchmark,
    ]

    duplicate_output = tmp_path / "duplicate.json"
    assert (
        ps._merge_boards(
            [*paths, paths[0]],
            duplicate_output,
            no_gate=True,
            allow_nonauthoritative=True,
        )
        == 3
    )
    assert "duplicate cell" in capsys.readouterr().err
    assert not duplicate_output.exists()


@pytest.mark.parametrize(
    "backend,available,failure,budget_policy,no_gate",
    [
        ("wasm", True, None, "configured", True),
        ("wasm", False, None, "configured", True),
        ("native", True, None, "configured", True),
        ("native", True, "cleanup", "configured", True),
        ("native", True, "measure", "configured", True),
        ("native", True, "measure_cleanup", "configured", True),
        ("native", True, "interrupt_cleanup", "configured", True),
        ("wasm", True, None, "absent", True),
        ("wasm", True, None, "absent", False),
        ("wasm", True, None, "null", True),
        ("wasm", True, None, "missing_value", True),
        ("wasm", True, None, "negative", True),
        ("wasm", True, None, "boolean", True),
        ("wasm", True, None, "malformed_policy", True),
    ],
)
def test_cli_admits_one_engine_before_cells_and_retains_checkpoints(
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
    backend: str,
    available: bool,
    failure: str | None,
    budget_policy: str,
    no_gate: bool,
) -> None:
    from molt import node_runtime
    from tools import perf_scoreboard_cli as cli
    from tools import perf_scoreboard_report as report

    image = tmp_path / "selected-node"
    image.write_bytes(b"independent board engine")
    monkeypatch.setenv("MOLT_NODE_BIN", str(image))
    probes, measured, checkpoints = [], [], []
    budget_calls = 0
    batch_closes, codon_closes, publications = [], [], []
    cleanup_error = RuntimeError("independent client closure refusal")
    primary_error = (
        KeyboardInterrupt("independent measurement interrupt")
        if failure == "interrupt_cleanup"
        else ValueError("independent measurement failure")
    )
    measure_fails = failure in {"measure", "measure_cleanup", "interrupt_cleanup"}
    cleanup_fails = failure in {"cleanup", "measure_cleanup", "interrupt_cleanup"}

    def resolve(*args, **kwargs):
        if not available:
            raise ValueError("independent missing Node")
        return image

    def probe(command, **kwargs):
        assert backend == "wasm", "native board must never probe Node"
        probes.append(command)
        return subprocess.CompletedProcess(command, 0, "24.1.0\n", "")

    monkeypatch.setattr(node_runtime, "resolve_executable", resolve)
    install_module_view(
        monkeypatch,
        "process_guard",
        node_runtime.process_guard,
        node_runtime,
        run_completed_command=probe,
    )
    monkeypatch.setattr(cli, "_observe_cpython_runtime", lambda cmd: {})
    monkeypatch.setattr(cli, "capture_current_python_runtime", lambda: {})
    monkeypatch.setattr(ps, "_git_rev", lambda: "a" * 40)
    scripts = [
        tmp_path / "inputs" / "bench_fib.py",
        tmp_path / "inputs" / "bench_sum.py",
    ]
    for script in scripts:
        script.parent.mkdir(parents=True, exist_ok=True)
        script.write_text("print(1)\n", encoding="utf-8")
    oracle = ps.CpythonOracle(benchmark_oracle_interpreter(sys.executable, "3.12.15"))
    api = dict(vars(ps))
    api.update(
        {
            "_resolve_benchmark_set": lambda *a, **kw: scripts,
            "_resolve_benchmark_cpython": lambda *a: oracle,
            "wait_for_quiescence": lambda **kw: {
                "quiet": True,
                "loadavg_1m": 0,
                "ncpu": 1,
                "runnable_signal": 0,
            },
            "gather_provenance": lambda *a, **kw: {
                "authoritative": True,
                "origin_sha": "a" * 40,
                "local_head_sha": "a" * 40,
                "merge_base_sha": "a" * 40,
                "dirty_tree": False,
                **LOCKED_METHODOLOGY,
                "backend_binary_identity": {},
                "runtime_identity": {},
            },
            "SCOREBOARD_DIR": tmp_path / "boards",
            "_attach_regressions": lambda doc: None,
            "print_summary": lambda doc: None,
        }
    )

    coordinate = f"{backend}/dev-fast"
    entries = {
        "configured": {coordinate: {"budget_ms": 1000}},
        "absent": {},
        "null": {coordinate: {"budget_ms": None}},
        "missing_value": {coordinate: {}},
        "negative": {coordinate: {"budget_ms": -1}},
        "boolean": {coordinate: {"budget_ms": True}},
        "malformed_policy": None,
    }[budget_policy]
    api["_load_cold_start_budgets"] = lambda: {"budgets": entries}
    provenance = api["gather_provenance"]()
    provenance["authoritative_reason"] = "independent clean source"
    api["gather_provenance"] = lambda *a, **kw: provenance

    def resolve_budget(
        budgets: dict[str, object],
        backend_name: str,
        profile: str,
        *,
        allow_missing: bool = False,
    ) -> float | None:
        nonlocal budget_calls
        budget_calls += 1
        return ps._budget_ms_for(
            budgets, backend_name, profile, allow_missing=allow_missing
        )

    api["_budget_ms_for"] = resolve_budget

    class Batch:
        def __init__(self, *args):
            assert available

        def close(self):
            batch_closes.append(self)
            if cleanup_fails:
                raise cleanup_error

    class Codon(ps.CodonRunner):
        def close(self, primary=None):
            codon_closes.append(primary)
            super().close(primary)

    api["_resolve_codon"] = lambda _: str(tmp_path / "codon")
    api["_probe_codon_version"] = lambda _: "fixture-codon"
    api["CodonRunner"] = Codon
    monkeypatch.setattr(ps.bench, "_BenchBatchBuildServer", Batch)
    api["_perfscore_build_env"] = lambda *a: ProcessEnvironment({})

    def measure_fixture(**kwargs):
        assert available, "unavailable Node must refuse before any cell/build"
        assert budget_calls == 1, "resolve the coordinate once, before timing"
        missing_budget = budget_policy == "absent"
        assert kwargs["budget_ms"] == (None if missing_budget else 1000)
        assert kwargs["authoritative"] is True
        if missing_budget:
            assert provenance["authoritative"] is False
            assert "independent clean source" in provenance["authoritative_reason"]
            assert coordinate in provenance["authoritative_reason"]
            assert "--no-gate" in provenance["authoritative_reason"]
        elif not measured:
            assert provenance["authoritative"] is True
        if measure_fails and measured:
            raise primary_error
        plan = kwargs["execution_host"]
        assert kwargs["emit_wasm_phases"] is (backend == "wasm")
        if backend == "wasm":
            assert plan.runtime.path == image
            plan.verify()
        else:
            assert plan is None
        measured.append(plan)
        monkeypatch.setenv("MOLT_NODE_BIN", str(tmp_path / "unselected-node"))
        cell = _cell(
            benchmark=kwargs["script_path"].as_posix(),
            backend=backend,
            profile="dev-fast",
            warm_molt_s=0.1,
            warm_cpython_s=0.2,
            cold_molt_s=0.1,
            cold_cpython_s=0.2,
        )
        cell.workload = kwargs["workload"].record
        cell.target = kwargs["spec"].target
        cell.execution_host = plan.as_record() if plan is not None else None
        cell.finalize(
            budget_ms=kwargs["budget_ms"], authoritative=kwargs["authoritative"]
        )
        if missing_budget:
            assert cell.warm_speedup == 2.0
            assert cell.cold_budget_ms is None
        return cell

    api["measure_cell"] = measure_fixture

    def checkpoint(path, *args, **kwargs):
        report._checkpoint(path, *args, **kwargs)
        checkpoints.append(json.loads(path.read_text(encoding="utf-8")))
        assert all(
            cell["measured_quiescent"] is True
            for cell in schema.flatten_cells(checkpoints[-1])
        ), (
            "incremental observations must retain the captured quiescence before classification"
        )

    api["_checkpoint"] = checkpoint

    def publish_then_edit_source(path, doc, **kwargs):
        publications.append(path)
        report._write_scoreboard_doc(path, doc, **kwargs)
        # A legitimate edit after admitted publication cannot retroactively
        # invalidate a historical result or make teardown delete that result.
        scripts[0].write_text("print(2)\n", encoding="utf-8")

    api["_write_scoreboard_doc"] = publish_then_edit_source
    output = tmp_path / "result.json"
    argv = [
        "--backend",
        backend,
        "--profile",
        "dev-fast",
        "--out",
        str(output),
        "--codon",
    ]
    if no_gate:
        argv.append("--no-gate")
    if backend == "wasm":
        argv.append("--emit-wasm-phases")
    if failure is not None:
        qualified = _cell(
            warm_molt_s=0.1,
            warm_cpython_s=0.2,
            cold_molt_s=0.1,
            cold_cpython_s=0.2,
        )
        qualified.finalize(budget_ms=1000)
        report._write_scoreboard_doc(
            output, _board([qualified]), context="previous board"
        )
        previous = output.read_bytes()
        expected = primary_error if measure_fails else cleanup_error
        with pytest.raises(type(expected)) as caught:
            cli.main(api, argv)
        assert caught.value is expected
        notes = getattr(caught.value, "__notes__", [])
        if measure_fails and cleanup_fails:
            assert any("client closure refusal" in note for note in notes)
        else:
            assert not notes
        assert len(batch_closes) == 1
        assert codon_closes == [expected]
        assert not publications
        assert output.read_bytes() == previous
        assert len(checkpoints) == (2 if measure_fails else 3)
        partial = output.with_suffix(".partial.json")
        retained = json.loads(partial.read_text(encoding="utf-8"))
        assert retained == checkpoints[-1]
        assert retained["provenance"]["authoritative"] is False
        assert scripts[0].read_text(encoding="utf-8") == "print(1)\n"
        return
    rc = cli.main(api, argv)
    if not available:
        assert rc == 2 and not measured and not probes and not output.exists()
        return
    if budget_policy not in {"configured", "absent"} or (
        budget_policy == "absent" and not no_gate
    ):
        assert rc == 2 and not measured and not output.exists()
        assert not checkpoints and not publications
        return
    assert rc == 0 and len(measured) == 2 and len(checkpoints) == 3
    assert checkpoints[0]["coverage"]["selected"] == 2
    assert checkpoints[0]["coverage"]["attempted"] == 0
    assert len(checkpoints[0]["coverage"]["not_run"]) == 2
    if budget_policy == "absent":
        doc = json.loads(output.read_text(encoding="utf-8"))
        assert doc["provenance"]["authoritative"] is False
        assert coordinate in doc["provenance"]["authoritative_reason"]
        assert all(
            checkpoint["provenance"]["authoritative"] is False
            for checkpoint in checkpoints
        )
        assert ps._gate_exit_code(doc, no_gate=False) != 0
    assert len(batch_closes) == (1 if backend == "native" else 0)
    assert codon_closes == [None]
    assert publications == [output]
    assert len(probes) == (1 if backend == "wasm" else 0)
    assert measured[0] is measured[1]
    doc = json.loads(output.read_text(encoding="utf-8"))
    expected = measured[0].as_record() if backend == "wasm" else None
    assert doc["host"]["execution_host"] == expected
    assert all(d["host"]["execution_host"] == expected for d in checkpoints)
    assert all(d["provenance"]["authoritative"] is False for d in checkpoints)
    assert all(c["execution_host"] == expected for c in schema.flatten_cells(doc))


def test_direct_wasm_cell_refuses_missing_node_before_build(monkeypatch, tmp_path):
    from molt.node_runtime import NodeRuntimeError

    monkeypatch.setattr(
        measure, "_perfscore_build_env", lambda *a: ProcessEnvironment({})
    )

    def absent(env):
        raise NodeRuntimeError("independent missing Node")

    monkeypatch.setattr(measure.bench, "admit_wasm_execution", absent)
    monkeypatch.setattr(
        measure.bench,
        "prepare_molt_binary",
        lambda *a, **kw: pytest.fail("must refuse before build"),
    )
    with pytest.raises(NodeRuntimeError, match="missing Node"):
        measure_admitted_cell(
            measure,
            project_root=measure.REPO_ROOT,
            script_path=ps.REPO_ROOT / "tests/benchmarks/bench_fib.py",
            spec=ps.BACKENDS_BY_NAME["wasm"],
            profile="dev-fast",
            samples=1,
            warmup=0,
            rss_mb=64,
            timeout_s=1,
            batch_server=None,
            cpython_cmd=("fixture-python",),
            target_python_version="3.12",
            log_dir=ps.REPO_ROOT / "logs",
        )


@pytest.mark.parametrize("change", ["bytes", "version", "missing", "path"])
def test_baseline_comparison_and_dimensional_win_bind_execution_engine(
    tmp_path, change
):
    from tests.tools.test_perf_schema import _node_observation
    from tools import perf_scoreboard_model as model
    import copy

    engine = _node_observation()
    old = _cell(
        backend="wasm",
        warm_molt_s=0.1,
        warm_cpython_s=0.2,
        cold_molt_s=0.1,
        cold_cpython_s=0.2,
    )
    old.execution_host = copy.deepcopy(engine)
    old.finalize(budget_ms=1000)
    _release_evidence(old)
    current = _cell(
        backend="wasm",
        warm_molt_s=0.15,
        warm_cpython_s=0.2,
        cold_molt_s=0.15,
        cold_cpython_s=0.2,
    )
    current.execution_host = copy.deepcopy(engine)
    if change == "bytes":
        current.execution_host["identity"]["sha256"] = "b" * 64
    elif change == "version":
        current.execution_host["version"] = "24.2.0"
    elif change == "missing":
        current.execution_host = None
    else:
        current.execution_host["executable"] = "/relocated/node"
    current.binary_size_kib = old.binary_size_kib / 2
    current.finalize(budget_ms=1000)
    _release_evidence(current)
    oracle = _oracle_with_observed_runtime()
    prior = _board([old], cpython_identity=oracle)
    prior["host"]["execution_host"] = old.execution_host
    candidate = _board([current], cpython_identity=oracle)
    candidate["host"]["execution_host"] = current.execution_host
    path = tmp_path / "baseline.json"
    path.write_text(json.dumps(prior), encoding="utf-8")
    newly_red, regressed = ps.diff_against_baseline(candidate, path)
    dimensional = model._dimensional_improvement(current, asdict(old))
    if change == "path":
        assert not newly_red and regressed and dimensional
    else:
        assert newly_red and "INCOMPARABLE workload or execution host" in newly_red[0]
        assert not regressed and dimensional is None


@pytest.mark.parametrize(
    "mutation", ["same-size", "replace", "remove", "sibling", "new-sibling"]
)
def test_workload_admission_refuses_source_or_import_generation_change(
    tmp_path, mutation
):
    from tools.bench_evidence import admit_benchmark_workload
    import os

    source = tmp_path / "program.py"
    source.write_text(
        "import decimal\nimport helper\nprint(helper.VALUE)\n", encoding="utf-8"
    )
    sibling = tmp_path / "helper.py"
    sibling.write_text("VALUE = 1\n", encoding="utf-8")
    with pytest.raises(ValueError, match="changed|unavailable"):
        with admit_benchmark_workload(
            source, project_root=tmp_path, run_args=[], molt_args=[]
        ) as admitted:
            original = source.stat()
            if mutation == "same-size":
                source.write_bytes(source.read_bytes().replace(b"print(", b"repr( "))
                os.utime(source, ns=(original.st_atime_ns, original.st_mtime_ns))
            elif mutation == "replace":
                replacement = tmp_path / "replacement.py"
                replacement.write_bytes(source.read_bytes())
                replacement.replace(source)
            elif mutation == "remove":
                source.unlink()
            elif mutation == "sibling":
                sibling.write_text("VALUE = 2\n", encoding="utf-8")
            else:
                (tmp_path / "decimal.py").write_text("VALUE = 0\n", encoding="utf-8")
            admitted.verify()


def test_workload_owns_bytes_arguments_and_original_path(tmp_path):
    import hashlib
    from tools.bench_evidence import admit_benchmark_workload, workloads_comparable

    source = tmp_path / "encoded.py"
    literal = b"# coding: latin-1\r\nprint('caf\xe9')\r\n"
    source.write_bytes(literal)
    with admit_benchmark_workload(
        source, project_root=tmp_path, run_args=["17"], molt_args=[]
    ) as admitted:
        assert admitted.script == source
        record = admitted.record
        assert record["sources"] == [
            {
                "path": "encoded.py",
                "size": len(literal),
                "sha256": hashlib.sha256(literal).hexdigest(),
            }
        ]
        assert record["run_args"] == ["17"]
        record["run_args"].append("foreign")
        assert admitted.record["run_args"] == ["17"]
        assert not workloads_comparable(record, admitted.record)
        admitted.verify()


def test_local_reference_runs_captured_src_import_without_site(tmp_path: Path) -> None:
    from tools.bench_evidence import admit_benchmark_workload

    source = tmp_path / "benchmarks" / "matrix.py"
    source.parent.mkdir()
    source.write_text(
        "from buffer_example import RESULT\nprint(RESULT)\n", encoding="utf-8"
    )
    src = tmp_path / "src"
    src.mkdir()
    (src / "buffer_example.py").write_text("RESULT = 380000\n", encoding="utf-8")
    (src / "sitecustomize.py").write_text(
        "print('checkout startup leaked')\n", encoding="utf-8"
    )
    with admit_benchmark_workload(
        source, project_root=tmp_path, run_args=[], molt_args=[]
    ) as admitted:
        assert any(
            row["path"] == "src/buffer_example.py" for row in admitted.record["sources"]
        )
        invocation = admitted.reference_invocation(
            (sys.executable, *BENCHMARK_PYTHON_ARGUMENTS),
            {"PYTHONPATH": "/unrelated/harness", **guard_custody_env()},
        )
        result = measure._run_measured_command(
            list(invocation.command),
            env=invocation.environment,
            cwd=tmp_path,
            rss_mb=ps.DEFAULT_RUN_RSS_MB,
            timeout_s=10,
            label="admitted-reference",
            capture_output=True,
            require_peak_rss=False,
        )
        assert result.ok
        assert (result.stdout, result.stderr) == ("380000\n", "")


def test_external_source_cannot_impersonate_suite_path_or_collide(tmp_path):
    from tools.bench_suites import canonical_benchmark_key, molt_args_for_benchmark

    foreign = tmp_path / "tests" / "benchmarks" / "bench_sum_list_hints.py"
    foreign.parent.mkdir(parents=True)
    foreign.write_text("print(1)\n", encoding="utf-8")
    assert canonical_benchmark_key(foreign) == foreign.as_posix()
    assert molt_args_for_benchmark(foreign) == []
    another = tmp_path / "elsewhere" / foreign.name
    another.parent.mkdir()
    another.write_text("print(2)\n", encoding="utf-8")
    with pytest.raises(ValueError, match="colliding"):
        ps.bench_suites.validate_benchmark_selection([foreign, another])
    with pytest.raises(SystemExit, match="not found"):
        ps._resolve_script("missing/directory/bench_sum.py")


def test_stock_reference_wheel_is_bound_to_only_its_cpython_command(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    from molt.cli.source_package_seal import (
        SourcePackageInput,
        stage_source_package_seal,
    )
    from molt.python_uv_lock_identity import LockedReferenceWheel
    from tools import benchmark_applications
    from tools.bench_evidence import admit_benchmark_workload, workloads_comparable

    root = Path(__file__).resolve().parents[2]
    source = root / "tests/benchmarks/bench_parse_msgpack.py"
    assert benchmark_applications.reference_dependency_for_script(source) == "msgpack"
    assert (
        benchmark_applications.reference_dependency_for_script(tmp_path / source.name)
        is None
    )
    init = tmp_path / "__init__.py"
    init.write_text("from ._cmsgpack import unpackb\n", encoding="utf-8")
    decoder = tmp_path / "_cmsgpack.py"
    decoder.write_text(
        "def unpackb(data, *, raw): return [{'v': 1}]\n", encoding="utf-8"
    )
    seal = stage_source_package_seal(
        tmp_path / "store",
        [
            SourcePackageInput(init, "src/msgpack/__init__.py", "source"),
            SourcePackageInput(decoder, "src/msgpack/_cmsgpack.py", "source"),
        ],
    )
    oracle = (sys.executable, *BENCHMARK_PYTHON_ARGUMENTS)
    wheel = LockedReferenceWheel(
        "msgpack",
        "1.2.3",
        "https://example.test/wheel",
        "msgpack-1.2.3-cp312-cp312-macosx_11_0_arm64.whl",
        1,
        "a" * 64,
    )

    def prepare(
        script: Path, *, cpython_command: tuple[str, ...], store: Path | None
    ) -> benchmark_applications.PreparedReferenceDependency:
        assert (script, cpython_command, store) == (source, oracle, None)
        return benchmark_applications.PreparedReferenceDependency(
            seal, "src", wheel, "b" * 64
        )

    monkeypatch.setattr(benchmark_applications, "prepare_reference_dependency", prepare)
    with admit_benchmark_workload(
        source, project_root=root, run_args=[], molt_args=[], cpython_command=oracle
    ) as admitted:
        record = admitted.record
        assert record["reference_wheel"]["sha256"] == wheel.sha256
        assert record["reference_wheel"]["seal_sha256"] == seal.seal_sha256
        assert record["reference_wheel"]["runtime_closure_sha256"] == "b" * 64
        assert not any("site-packages" in row["path"] for row in record["sources"])
        old_record = admitted.record
        old_record.pop("reference_wheel")
        assert not workloads_comparable(old_record, record)
        assert str(seal.payload_root) not in repr(admitted.compiler_environment({}))
        assert str(seal.payload_root) not in repr(
            admitted.guest_invocation(("exe",), {})
        )
        with pytest.raises(ValueError, match="different CPython command"):
            admitted.reference_invocation(("pypy",), {})
        invocation = admitted.reference_invocation(
            oracle, {"MSGPACK_PUREPYTHON": "1", **guard_custody_env()}
        )
        assert "MSGPACK_PUREPYTHON" not in invocation.environment
        result = measure._run_measured_command(
            list(invocation.command),
            env=invocation.environment,
            cwd=tmp_path,
            rss_mb=ps.DEFAULT_RUN_RSS_MB,
            timeout_s=10,
            label="admitted-reference-wheel",
            capture_output=True,
            require_peak_rss=False,
        )
        assert result.ok
        assert (result.stdout, result.stderr) == ("800\n", "")


def test_workload_verification_preserves_primary_failure(tmp_path):
    from tools.bench_evidence import admit_benchmark_workload

    source = tmp_path / "program.py"
    source.write_text("print(1)\n", encoding="utf-8")
    original = RuntimeError("independent consuming failure")
    with pytest.raises(RuntimeError) as caught:
        with admit_benchmark_workload(
            source, project_root=tmp_path, run_args=[], molt_args=[]
        ):
            source.write_text("print(2)\n", encoding="utf-8")
            raise original
    assert caught.value is original
    assert any("workload invalidated" in note for note in original.__notes__)


def test_source_mutation_after_build_refuses_reference_and_closes_binary(
    monkeypatch, tmp_path
):
    from tools.bench_evidence import admit_benchmark_workload

    source = tmp_path / "program.py"
    source.write_text("print(1)\n", encoding="utf-8")
    owner = OwnedTemporaryDirectory(dir=tmp_path)
    artifact = Path(owner.name) / "program"
    artifact.write_bytes(b"owned test image")

    def build(*args, **kwargs):
        source.write_text("print(2)\n", encoding="utf-8")
        return measure.bench.MoltBinary(artifact, owner, 0.1, 1.0, None)

    monkeypatch.setattr(measure.bench, "prepare_molt_binary", build)
    monkeypatch.setattr(
        measure, "_perfscore_build_env", lambda *a: ProcessEnvironment({})
    )
    monkeypatch.setattr(measure, "REPO_ROOT", tmp_path)
    monkeypatch.setattr(
        measure,
        "_run_measured_command",
        lambda *a, **kw: pytest.fail("changed input reached a sample"),
    )
    with pytest.raises(ValueError, match="changed"):
        with admit_benchmark_workload(
            source, project_root=tmp_path, run_args=[], molt_args=[]
        ) as workload:
            measure.measure_cell(
                script_path=source,
                workload=workload,
                spec=ps.BACKENDS_BY_NAME["native"],
                profile="release-fast",
                samples=1,
                warmup=0,
                rss_mb=64,
                timeout_s=1,
                batch_server=None,
                cpython_cmd=("fixture-python",),
                target_python_version="3.12",
                log_dir=tmp_path / "logs",
            )
    assert not Path(owner.name).exists()


def test_publication_refuses_drift_before_replacing_previous_board(
    monkeypatch, tmp_path
):
    from tools import perf_scoreboard_report as report

    destination = tmp_path / "board.json"
    destination.write_bytes(b"previous qualified artifact")
    monkeypatch.setattr(report, "_validate_board_for_emit", lambda *a, **kw: None)

    def changed():
        raise ValueError("independent generation drift")

    with pytest.raises(ValueError, match="generation drift"):
        report._write_scoreboard_doc(
            destination,
            {"new": "not admitted"},
            context="fixture",
            validate_inputs=changed,
        )
    assert destination.read_bytes() == b"previous qualified artifact"


def test_invalid_publication_preserves_unrelated_output_and_cleans_stage(
    monkeypatch, tmp_path
):
    from tools import perf_scoreboard_report as report

    destination = tmp_path / "new-board.json"
    other = tmp_path / "other-board.json"
    other.write_bytes(b"unrelated result")
    monkeypatch.setattr(report, "_validate_board_for_emit", lambda *a, **kw: None)

    def changed():
        raise ValueError("input changed before commit")

    with pytest.raises(ValueError, match="before commit"):
        report._write_scoreboard_doc(
            destination, {}, context="fixture", validate_inputs=changed
        )
    assert not destination.exists()
    assert other.read_bytes() == b"unrelated result"
    assert set(tmp_path.iterdir()) == {other}


@pytest.fixture
def sealed_scoreboard_workload(monkeypatch, tmp_path):
    from tools.bench_evidence import admit_benchmark_workload
    from molt.cli.source_package_seal import (
        SourcePackageInput,
        stage_source_package_seal,
    )

    logical_root = tmp_path / "logical"
    entry = "tests/benchmarks/bench_sealed_fixture.py"
    contents = {
        entry: (
            "import sys\nfrom sealed_package import VALUE\n"
            "with open('data/input.txt', encoding='utf-8') as stream:\n"
            "    print(VALUE + ':' + stream.read().strip() + ':' + sys.argv[1])\n"
        ),
        "python/sealed_package.py": "VALUE = 'sealed'\n",
        "data/input.txt": "payload\n",
        "oracle/output.txt": "sealed:payload:argument\n",
    }
    inputs = []
    for name, content in contents.items():
        path = logical_root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(content, encoding="utf-8")
        role = (
            "source"
            if name.endswith(".py")
            else "oracle"
            if name.startswith("oracle/")
            else "fixture"
        )
        inputs.append(SourcePackageInput(path, name, role))
    seal = stage_source_package_seal(tmp_path / "seals", inputs)
    source = logical_root / entry
    canonical_key = measure.bench_suites.canonical_benchmark_key
    monkeypatch.setattr(
        measure.bench_suites,
        "canonical_benchmark_key",
        lambda path: entry if Path(path) == source else canonical_key(path),
    )
    with admit_benchmark_workload(
        source,
        project_root=logical_root,
        run_args=["argument"],
        molt_args=[],
        sealed_project=seal,
        python_roots=["python"],
        oracle="oracle/output.txt",
    ) as workload:
        yield workload


@pytest.mark.parametrize(
    ("wrong_output", "guest_failure"), [(False, False), (True, False), (False, True)]
)
def test_sealed_scoreboard_runs_admitted_inputs_and_rejects_wrong_reference(
    monkeypatch,
    tmp_path,
    sealed_scoreboard_workload,
    wrong_output,
    guest_failure,
):
    """Real guarded reference children exercise cwd, imports, data and the oracle.

    Compilation is deliberately synthetic: this proves invocation plumbing,
    never a compiler or performance claim.
    """
    from tools.safe_run import observed_run_outcome

    workload = sealed_scoreboard_workload
    poison = tmp_path / "ambient"
    poison.mkdir()
    (poison / "sealed_package.py").write_text("VALUE = 'ambient'\n", encoding="utf-8")
    base = ProcessEnvironment(os.environ).updated({"PYTHONPATH": str(poison)})
    monkeypatch.setattr(measure, "REPO_ROOT", tmp_path)
    monkeypatch.setattr(measure, "_perfscore_build_env", lambda *a: base)
    monkeypatch.setattr(measure, "_cpython_run_env", lambda: base)
    owner = OwnedTemporaryDirectory(dir=tmp_path)
    artifact = Path(owner.name) / "synthetic"
    artifact.write_bytes(b"synthetic build artifact")
    guest_capture = Path(owner.name) / "guest-stderr"
    guest_stdout = b"partial guest output\r\n\xfe"
    guest_stderr = b"discarded prefix\n" * 400 + b"guest failure \xff\r\n"
    host_warning = "independent host warning"
    if guest_failure:
        guest_capture.write_bytes(b"")
        guest_command = (
            sys.executable,
            "-I",
            "-B",
            "-c",
            "import os, pathlib, sys; "
            f"pathlib.Path(sys.argv[1]).write_bytes({guest_stderr!r}); "
            f"os.write(1, {guest_stdout!r}); os.write(2, {host_warning.encode()!r}); "
            "raise SystemExit(7)",
            str(guest_capture),
        )
    else:
        guest_command = (
            sys.executable,
            "-P",
            "-S",
            "-B",
            str(workload.execution_script),
        )
    builds = []

    def build(
        script,
        *,
        extra_args,
        env,
        build_profile,
        build_target,
        batch_server,
        build_timeout_s,
        source_cwd,
    ):
        assert script == str(workload.execution_script)
        assert source_cwd == workload.source_cwd
        assert env["MOLT_HERMETIC_MODULE_ROOTS"] == "1"
        assert env["MOLT_MODULE_ROOTS"] == str(workload.source_cwd / "python")
        builds.append(script)
        return measure.bench.MoltBinary(
            artifact,
            owner,
            0.1,
            1.0,
            {
                "selected_profiles": {
                    "backend": "native",
                    "guest_profile": "release",
                    "compiler_profile": "release",
                    "runtime_profile": "release-fast",
                    "target": "native",
                }
            },
        )

    monkeypatch.setattr(measure.bench, "prepare_molt_binary", build)
    monkeypatch.setattr(
        measure.bench,
        "molt_binary_invocation",
        lambda binary, env, *, execution_host: measure.bench.MoltInvocation(
            guest_command,
            env,
            guest_capture if guest_failure else None,
        ),
    )
    actual_run = measure._run_measured_command
    labels = []
    reference = (sys.executable, *BENCHMARK_PYTHON_ARGUMENTS)

    def observe(command, **kwargs):
        assert kwargs["cwd"] == workload.source_cwd
        assert command[-1] == "argument"
        label = kwargs["label"]
        labels.append(label)
        if label.startswith("cpython-"):
            assert tuple(command[:4]) == reference
            if wrong_output:
                # A real process that completes with wrong output exercises
                # the sealed semantic comparison even without an RSS sample.
                command = [*reference, "-c", "print('wrong-but-successful')"]
                result = actual_run(command, **kwargs)
                guard = result.guard_result
                assert guard is not None and guard.descendants_closed is True
                guard.peak = guard.peak_total = None
                outcome = observed_run_outcome(
                    guard, captured_stderr=guard.child_stderr
                )
                assert not outcome.ok and outcome.peak_rss_mib is None
                return outcome
        return actual_run(command, **kwargs)

    monkeypatch.setattr(measure, "_run_measured_command", observe)
    kwargs = dict(
        script_path=workload.script,
        workload=workload,
        spec=ps.BACKENDS_BY_NAME["native"],
        profile="release-fast",
        samples=1,
        warmup=1,
        rss_mb=512,
        timeout_s=15,
        batch_server=None,
        cpython_cmd=reference,
        target_python_version="3.12",
        log_dir=tmp_path / "logs",
        pypy_bin="must-not-launch",
        codon_runner=SimpleNamespace(
            measure_into=lambda *a, **kw: pytest.fail("sealed Codon launched")
        ),
    )
    if wrong_output:
        with pytest.raises(ValueError, match="sealed semantic oracle"):
            measure.measure_cell(**kwargs)
        assert len(labels) == 2
    elif guest_failure:
        cell = measure.measure_cell(**kwargs)
        assert not Path(owner.name).exists()
        # Serialize only after cleanup: the cell and existing log must retain
        # the real failed child, independent of its now-retired capture file.
        published = json.loads(json.dumps(asdict(cell)))
        failure = published["molt_failure"]
        assert failure["returncode"] == failure["child_returncode"] == 7
        assert failure["infrastructure_failure"] is None
        for name, original in (("stdout", guest_stdout), ("stderr", guest_stderr)):
            assert failure[f"{name}_identity"] == {
                "byte_length": len(original),
                "sha256": hashlib.sha256(original).hexdigest(),
            }
        retained = failure["stderr_tail"].encode("utf-8", "surrogateescape")
        assert retained.endswith(guest_stderr[-4000:])
        assert len(retained) < 4100
        assert "truncated" in failure["stderr_tail"]
        assert host_warning not in failure["message"]
        text = (tmp_path / cell.log_artifact).read_text(encoding="utf-8")
        evidence = next(
            line for line in text.splitlines() if line.startswith("MOLT RUN FAILURE: ")
        )
        assert json.loads(evidence.removeprefix("MOLT RUN FAILURE: ")) == failure
        assert "HOST STDERR" in text and host_warning in text
        assert not cell.molt_ok and cell.cpython_ok
    else:
        cell = measure.measure_cell(**kwargs)
        assert cell.output_parity["ok"] is True
        assert cell.benchmark == "tests/benchmarks/bench_sealed_fixture.py"
        assert len(labels) == 6
        assert cell.pypy_warm_s is None and cell.codon_warm_s is None
        text = (tmp_path / cell.log_artifact).read_text(encoding="utf-8")
        assert "PYPY REFUSED" in text and "CODON REFUSED" in text
    assert builds == [str(workload.execution_script)]
    assert not Path(owner.name).exists()


def test_sealed_hot_profile_refuses_unsealed_source_transform(
    monkeypatch,
    sealed_scoreboard_workload,
):
    from tools import perf_scoreboard_profile as profiling

    workload = sealed_scoreboard_workload
    monkeypatch.setattr(
        profiling,
        "build_profiling_binary",
        lambda *a, **kw: pytest.fail("sealed source reached an unsealed transform"),
    )
    cells = profiling.run_hot_only_profiles(
        scripts=[workload.script],
        workloads={workload.script: workload},
        spec=ps.BACKENDS_BY_NAME["native"],
        profile="release-fast",
        target_python_version="3.12",
        inner_loops=5,
        rss_mb=512,
    )
    assert cells[0]["build"]["refused"] is True
    assert "sealed transformed-source protocol" in cells[0]["build"]["reason"]
    assert cells[0]["workload"] == workload.record


# Retained signals exercise admitted scoreboard fixtures and the real validators.
def _signal_cell(
    ratio: float = 0.5, *, benchmark: str = "tests/benchmarks/bench_fib.py"
) -> ps.Cell:
    cell = _cell(
        benchmark=benchmark,
        warm_molt_s=1.0,
        warm_cpython_s=ratio,
        cold_molt_s=1.0,
        cold_cpython_s=ratio,
    )
    cell.repeat_passes = 2
    cell.repeat_warm_speedups = [ratio, ratio]
    cell.repeat_median_warm = ratio
    cell.repeat_variance = 0.0
    cell.repeat_ci_lo = ratio
    cell.repeat_ci_hi = ratio
    cell.repeat_stability = "STABLE_BELOW" if ratio < 1 else "STABLE_ABOVE"
    cell.measured_quiescent = True
    cell.classification = ps.CLASS_RED_STABLE if ratio < 1 else ps.CLASS_GREEN
    cell.finalize(budget_ms=1000, authoritative=True)
    return cell


def _signal_board(cells: list[ps.Cell]) -> dict[str, object]:
    doc = _board(cells, provenance={"quiescence": {"quiet": True}})
    doc["git_rev"] = "a" * 40
    assert schema.validate_board(doc) == []
    return doc


def _signal_failure(
    cell: ps.Cell,
    *,
    phase: Literal["build", "run"] = "run",
    status: Literal[
        "build_failed",
        "runtime_crash",
        "output_mismatch",
        "timeout",
        "infrastructure_error",
        "rss_limit_exceeded",
        "orphaned_processes_cleaned",
    ] = "runtime_crash",
) -> None:
    cell.build_ok = phase != "build"
    cell.molt_ok = False
    cell.classification = ps.CLASS_INFRA
    cell.repeat_stability = None
    measure._record_molt_failure(
        cell,
        measure.bench.MoltFailure(
            phase=phase,
            status=status,
            returncode=1,
            timed_out=status == "timeout",
            elapsed_s=1.0,
        ),
    )
    cell.finalize(authoritative=True)


def test_agent_signals_qualified_loss_is_snapshot_and_green_is_empty(
    capsys: pytest.CaptureFixture[str],
) -> None:
    doc = _signal_board([_signal_cell()])
    report = signal_report.build_agent_signals(
        doc,
        evidence_path="retained.json",
        expected_source_sha="a" * 40,
    )
    assert report.total == 1
    signal = report.signals[0]
    assert signal.kind is signal_report.SignalKind.PERFORMANCE_LOSS
    assert signal.confidence is signal_report.SignalConfidence.QUALIFIED
    assert signal.log_artifact == "bench/scoreboard/logs/bench_fib.log"
    assert signal.action_code is signal_report.SignalAction.PROFILE_LOSS
    # Resolve the actual escaped RFC6901 pointer in the original nested board.
    node: object = doc
    for token in signal.evidence_pointer.split("/")[1:]:
        assert isinstance(node, dict)
        node = node[token.replace("~1", "/").replace("~0", "~")]
    assert isinstance(node, dict) and node["warm_speedup"] == 0.5
    signal_report.print_agent_signals(report, json_output=True)
    record = json.loads(capsys.readouterr().out)
    assert record["snapshot"]["current_main_proof"] is False
    assert record["snapshot"]["source_revisions"] == {
        "git_rev": "a" * 40,
        "provenance.local_head_sha": "a" * 40,
    }
    assert record["total"] == 1 and record["omitted"] == 0
    signal_report.print_agent_signals(report)
    summary = capsys.readouterr().out
    assert "no current-main proof" in summary
    assert summary.count("retained.json") == 1
    assert "regression" not in summary and "steady state" not in summary
    assert (
        signal_report.build_agent_signals(
            _signal_board([_signal_cell(2.0)]),
            evidence_path="green.json",
        ).total
        == 0
    )


@pytest.mark.parametrize("axis", ["stdout", "stderr", "exit"])
def test_agent_signals_correctness_requires_checked_stable_oracle(
    axis: Literal["stdout", "stderr", "exit"],
) -> None:
    cell = _signal_cell()
    cell.output_parity = schema.output_parity_evidence(
        reference_observations=[("cpython:cold", "ok", "", 0)],
        molt_observations=[
            (
                "molt:cold",
                "bad" if axis == "stdout" else "ok",
                "bad" if axis == "stderr" else "",
                7 if axis == "exit" else 0,
            )
        ],
    )
    _signal_failure(cell, status="output_mismatch")
    report = signal_report.build_agent_signals(
        _signal_board([cell]), evidence_path="wrong.json"
    )
    assert [signal.kind for signal in report.signals] == [
        signal_report.SignalKind.OUTPUT_MISMATCH
    ]
    assert report.signals[0].evidence_pointer.endswith("/output_parity")


@pytest.mark.parametrize(
    "mode",
    [
        "missing",
        "reference",
        "reference_unstable",
        "molt_unstable",
        "build",
        "runtime",
        "timeout",
        "capacity",
        "rss",
        "orphaned",
        "blocked",
    ],
)
def test_agent_signals_diagnostic_leads_do_not_claim_compiler_correctness(
    mode: Literal[
        "missing",
        "reference",
        "reference_unstable",
        "molt_unstable",
        "build",
        "runtime",
        "timeout",
        "capacity",
        "rss",
        "orphaned",
        "blocked",
    ],
) -> None:
    cell = _signal_cell()
    expected = signal_report.SignalKind.MEASUREMENT_FAILURE
    if mode == "reference":
        cell.cpython_ok = False
        cell.classification = ps.CLASS_INFRA
        cell.finalize(authoritative=True)
    elif mode in ("reference_unstable", "molt_unstable"):
        cell.output_parity = schema.output_parity_evidence(
            reference_observations=[
                ("cpython:cold", "ok", "", 0),
                (
                    "cpython:repeat",
                    "bad" if mode == "reference_unstable" else "ok",
                    "",
                    0,
                ),
            ],
            molt_observations=[
                ("molt:cold", "ok", "", 0),
                ("molt:repeat", "bad" if mode == "molt_unstable" else "ok", "", 0),
            ],
        )
        _signal_failure(cell, status="output_mismatch")
        if mode == "molt_unstable":
            expected = signal_report.SignalKind.RUNTIME_FAILURE
    elif mode == "blocked":
        cell.run_blocked = True
        cell.classification = ps.CLASS_INFRA
        cell.finalize(authoritative=True)
        expected = signal_report.SignalKind.UNSUPPORTED
    else:
        if mode == "missing":
            cell.output_parity = None
        _signal_failure(
            cell,
            phase="build" if mode == "build" else "run",
            status={
                "build": "build_failed",
                "timeout": "timeout",
                "capacity": "infrastructure_error",
                "rss": "rss_limit_exceeded",
                "orphaned": "orphaned_processes_cleaned",
            }.get(mode, "runtime_crash"),
        )
        if mode == "build":
            expected = signal_report.SignalKind.BUILD_FAILURE
        elif mode in ("runtime", "missing"):
            expected = signal_report.SignalKind.RUNTIME_FAILURE
    report = signal_report.build_agent_signals(
        _signal_board([cell]), evidence_path="failure.json"
    )
    assert [signal.kind for signal in report.signals] == [expected]
    assert report.signals[0].severity is signal_report.SignalSeverity.DIAGNOSTIC


@pytest.mark.parametrize(
    "defect",
    [
        "stale",
        "authority",
        "methodology",
        "quiet",
        "repeat_count",
        "bool_count",
        "pass_count",
        "nonfinite_pass",
        "zero_pass",
        "reverse_ci",
        "invented_ci",
        "nan_ci",
        "stability",
        "unstable",
        "noisy",
        "short_source",
    ],
)
def test_agent_signals_refuse_schema_valid_false_promotion(
    defect: Literal[
        "stale",
        "authority",
        "methodology",
        "quiet",
        "repeat_count",
        "bool_count",
        "pass_count",
        "nonfinite_pass",
        "zero_pass",
        "reverse_ci",
        "invented_ci",
        "nan_ci",
        "stability",
        "unstable",
        "noisy",
        "short_source",
    ],
) -> None:
    cell = _signal_cell()
    if defect == "repeat_count":
        cell.repeat_passes = 1
    elif defect == "bool_count":
        cell.repeat_passes = True
    elif defect == "pass_count":
        cell.repeat_warm_speedups = [0.5]
    elif defect == "nonfinite_pass":
        cell.repeat_warm_speedups = [float("inf"), 0.5]
    elif defect == "zero_pass":
        cell.repeat_warm_speedups = [0.0, 0.5]
    elif defect == "reverse_ci":
        cell.repeat_ci_lo, cell.repeat_ci_hi = 0.6, 0.4
    elif defect == "invented_ci":
        cell.repeat_warm_speedups = [2.0, 2.0]
    elif defect == "nan_ci":
        cell.repeat_ci_hi = float("nan")
    elif defect == "stability":
        cell.repeat_stability = "STABLE_ABOVE"
    elif defect == "unstable":
        cell.stable = False
        cell.finalize(authoritative=True)
    elif defect == "noisy":
        cell.classification = ps.CLASS_RED_NOISY
    doc = _signal_board([cell])
    provenance = doc["provenance"]
    assert isinstance(provenance, dict)
    if defect == "stale":
        doc["generated_at"] = "2000-01-01T00:00:00Z"
    elif defect == "authority":
        provenance["authoritative"] = False
        doc["coverage"] = schema.scoreboard_coverage(
            (schema.PlannedCell(cell.benchmark, "native", "native", cell.profile),),
            [asdict(cell)],
            authoritative=False,
        )
    elif defect == "methodology":
        provenance["methodology_locked"] = False
    elif defect == "quiet":
        provenance["quiescence"] = {"quiet": False}
    elif defect == "short_source":
        doc["git_rev"] = provenance["local_head_sha"] = "a" * 12
    assert schema.validate_board(doc) == []
    report = signal_report.build_agent_signals(doc, evidence_path="unqualified.json")
    assert report.total > 0
    assert all(
        signal.kind is not signal_report.SignalKind.PERFORMANCE_LOSS
        for signal in report.signals
    )


def test_agent_signals_student_t_negative_lower_bound_and_ci_over_point() -> None:
    cell = _signal_cell(2.0)
    cell.repeat_warm_speedups = [0.001, 0.01]
    cell.repeat_median_warm = 0.0055
    cell.repeat_variance = 0.0000405
    cell.repeat_ci_lo, cell.repeat_ci_hi = -0.0517, 0.0627
    cell.repeat_stability = "STABLE_BELOW"
    cell.classification = ps.CLASS_RED_STABLE
    report = signal_report.build_agent_signals(
        _signal_board([cell]), evidence_path="repeat.json"
    )
    assert report.total == 1
    assert report.signals[0].kind is signal_report.SignalKind.PERFORMANCE_LOSS
    assert report.signals[0].warm_speedup == 2.0
    assert report.signals[0].repeat_median_warm == 0.0055


def test_agent_signals_rank_limit_and_declared_partial_coverage() -> None:
    slow = _signal_cell(0.2, benchmark="tests/benchmarks/bench_sum.py")
    fast = _signal_cell(0.8)
    wrong = _signal_cell(0.9, benchmark="tests/benchmarks/bench_loop.py")
    wrong.output_parity = schema.output_parity_evidence(
        reference_observations=[("cpython:cold", "yes", "", 0)],
        molt_observations=[("molt:cold", "no", "", 0)],
    )
    _signal_failure(wrong, status="output_mismatch")
    failed = _signal_cell(0.7, benchmark="tests/benchmarks/bench_math.py")
    _signal_failure(failed, phase="build", status="build_failed")
    report = signal_report.build_agent_signals(
        _signal_board([fast, wrong, slow, failed]), evidence_path="rank.json", limit=3
    )
    assert [signal.kind for signal in report.signals] == [
        signal_report.SignalKind.OUTPUT_MISMATCH,
        signal_report.SignalKind.BUILD_FAILURE,
        signal_report.SignalKind.PERFORMANCE_LOSS,
    ]
    assert report.signals[2].warm_speedup == 0.2
    assert (report.total, report.omitted) == (4, 1)
    partial = _board(
        [],
        provenance={"authoritative": False, "quiescence": {"quiet": True}},
        planned_cells=(
            schema.PlannedCell(fast.benchmark, "native", "native", fast.profile),
        ),
        run_state="partial",
    )
    partial["git_rev"] = "a" * 40
    report = signal_report.build_agent_signals(partial, evidence_path="partial.json")
    assert report.coverage.selected == 1 and report.coverage.attempted == 0
    missing = report.signals[-1]
    assert missing.kind is signal_report.SignalKind.MISSING_COVERAGE
    assert missing.evidence_pointer == "/coverage/not_run/0"
    assert missing.warm_speedup is None
    assert report.as_record()["coverage"]["not_run"] == 1


@pytest.mark.parametrize("limit", [True, 0, -1])
def test_agent_signals_reject_nonpositive_or_bool_limit(limit: int) -> None:
    with pytest.raises(ValueError, match="positive integer"):
        signal_report.build_agent_signals({}, evidence_path="invalid.json", limit=limit)


def test_agent_signals_schema_and_source_rejection() -> None:
    doc = _signal_board([_signal_cell()])
    with pytest.raises(ValueError, match="expected source"):
        signal_report.build_agent_signals(
            doc, evidence_path="source.json", expected_source_sha="b" * 40
        )
    with pytest.raises(ValueError, match="full lowercase"):
        signal_report.build_agent_signals(
            doc, evidence_path="source.json", expected_source_sha="a" * 12
        )
    provenance = doc["provenance"]
    assert isinstance(provenance, dict)
    provenance["local_head_sha"] = "b" * 40
    with pytest.raises(ValueError, match="source identities disagree"):
        signal_report.build_agent_signals(doc, evidence_path="source.json")
    doc["schema_version"] = 1
    with pytest.raises(ps.ScoreboardSchemaError, match="current-schema"):
        signal_report.build_agent_signals(doc, evidence_path="historical.json")


@pytest.mark.parametrize("field", ["git_rev", "local_head_sha"])
def test_agent_signals_expected_source_checks_unknown_recorded_fields(
    field: Literal["git_rev", "local_head_sha"],
) -> None:
    doc = _signal_board([_signal_cell()])
    source = doc if field == "git_rev" else doc["provenance"]
    assert isinstance(source, dict)
    source[field] = "unknown"
    assert schema.validate_board(doc) == []
    with pytest.raises(ValueError, match="does not match expected source"):
        signal_report.build_agent_signals(
            doc, evidence_path="unknown.json", expected_source_sha="a" * 40
        )
    report = signal_report.build_agent_signals(doc, evidence_path="unknown.json")
    assert all(
        s.kind is not signal_report.SignalKind.PERFORMANCE_LOSS for s in report.signals
    )


@pytest.mark.parametrize(
    "defect", ["dirty", "merge_base", "origin", "diverged", "stale_cell"]
)
def test_agent_signals_refuse_contradictory_authority_or_stale_observation(
    defect: Literal["dirty", "merge_base", "origin", "diverged", "stale_cell"],
) -> None:
    cell = _signal_cell()
    if defect == "stale_cell":
        cell.verdict = ps.VERDICT_FAIL_STALE
    doc = _signal_board([cell])
    provenance = doc["provenance"]
    assert isinstance(provenance, dict)
    if defect == "dirty":
        provenance["dirty_tree"] = True
    elif defect == "merge_base":
        provenance["merge_base_sha"] = "b" * 40
    elif defect == "origin":
        provenance["origin_sha"] = None
    elif defect == "diverged":
        provenance["diverges_from_origin"] = True
    assert schema.validate_board(doc) == []
    report = signal_report.build_agent_signals(doc, evidence_path="contradictory.json")
    assert report.total > 0
    assert all(
        s.kind is not signal_report.SignalKind.PERFORMANCE_LOSS for s in report.signals
    )


def test_agent_signals_allow_recorded_origin_newer_than_measured_source() -> None:
    doc = _signal_board([_signal_cell()])
    provenance = doc["provenance"]
    assert isinstance(provenance, dict)
    provenance["origin_sha"] = "b" * 40
    report = signal_report.build_agent_signals(doc, evidence_path="ancestor.json")
    assert report.signals[0].kind is signal_report.SignalKind.PERFORMANCE_LOSS


def test_agent_signals_refuse_nonresolving_coordinate_pointer() -> None:
    doc = _signal_board([_signal_cell()])
    scoreboard = doc["scoreboard"]
    assert isinstance(scoreboard, dict)
    key = next(iter(scoreboard))
    scoreboard["renamed-parent"] = scoreboard.pop(key)
    assert schema.validate_board(doc) == []
    with pytest.raises(
        ps.ScoreboardSchemaError, match="coordinate-bound evidence pointers"
    ):
        signal_report.build_agent_signals(doc, evidence_path="misgrouped.json")


@pytest.mark.parametrize("ratios", [[10**400, 1], [1e308, 1e-308]])
def test_agent_signals_bound_unrepresentable_json_numeric_evidence(
    ratios: list[int | float],
) -> None:
    doc = _signal_board([_signal_cell()])
    cell = schema.flatten_cells(doc)[0]
    assert isinstance(cell, dict)
    cell["repeat_warm_speedups"] = ratios
    decoded = json.loads(json.dumps(doc))
    assert schema.validate_board(decoded) == []
    report = signal_report.build_agent_signals(decoded, evidence_path="extreme.json")
    assert report.total > 0
    assert all(
        s.kind is not signal_report.SignalKind.PERFORMANCE_LOSS for s in report.signals
    )


@pytest.mark.parametrize("observation", ["none", "mismatch", "build_failure", "noisy"])
def test_partial_signals_check_owner_before_any_ranked_scheduling_action(
    observation: Literal["none", "mismatch", "build_failure", "noisy"],
    capsys: pytest.CaptureFixture[str],
) -> None:
    cell = _signal_cell()
    if observation == "mismatch":
        cell.output_parity = schema.output_parity_evidence(
            reference_observations=[("cpython:cold", "expected", "", 0)],
            molt_observations=[("molt:cold", "different", "", 0)],
        )
        _signal_failure(cell, status="output_mismatch")
    elif observation == "build_failure":
        _signal_failure(cell, phase="build", status="build_failed")
    elif observation == "noisy":
        cell.repeat_stability = None
        cell.repeat_passes = None
        cell.repeat_ci_lo = cell.repeat_ci_hi = None
        cell.repeat_warm_speedups = None
        ps.apply_classification([cell], quiescent=True)
        assert "run --repeat" in cell.classification_reason
    missing = schema.PlannedCell(
        "tests/benchmarks/bench_sum.py", "native", "native", "release-fast"
    )
    coordinates = (
        (missing,)
        if observation == "none"
        else (
            schema.PlannedCell(cell.benchmark, cell.target, cell.backend, cell.profile),
            missing,
        )
    )
    doc = _board(
        [] if observation == "none" else [cell],
        provenance={"authoritative": False, "quiescence": {"quiet": False}},
        planned_cells=coordinates,
        run_state="partial",
    )
    doc["git_rev"] = "a" * 40
    assert schema.validate_board(doc) == []
    # With no observations, the qualification item comes before missing coverage.
    # With a failed observation, the failure comes first. Both routes need a fence.
    report = signal_report.build_agent_signals(
        doc, evidence_path="running.partial.json", limit=1
    )
    assert report.run_state == "partial"
    assert report.as_record()["snapshot"]["run_state"] == "partial"
    assert len(report.signals) == 1
    assert report.signals[0].action_code is signal_report.SignalAction.INSPECT_RUN_OWNER
    assert report.signals[0].action.startswith(
        "Inspect the existing run owner or confirm closure"
    )
    full = signal_report.build_agent_signals(doc, evidence_path="running.partial.json")
    assert all(
        s.action_code is signal_report.SignalAction.INSPECT_RUN_OWNER
        for s in full.signals
    )
    assert any(
        s.kind is signal_report.SignalKind.MISSING_COVERAGE for s in full.signals
    )
    signal_report.print_agent_signals(report)
    assert "run_state=partial" in capsys.readouterr().out
    ps.print_summary(doc)
    output = capsys.readouterr().out
    assert "RUN STATE: partial" in output
    assert "NEXT ACTION: inspect_run_owner:" in output
    assert "origin_rerun_needed" not in output
    assert "re-measure quiet" not in output
    assert "run --repeat" not in output


def test_complete_signals_retain_direct_diagnostic_action() -> None:
    report = signal_report.build_agent_signals(
        _signal_board([_signal_cell()]), evidence_path="closed.json"
    )
    assert report.run_state == "complete"
    assert report.as_record()["snapshot"]["run_state"] == "complete"
    assert report.signals[0].action_code is signal_report.SignalAction.PROFILE_LOSS


def test_agent_signals_keep_orphan_receipt_a_measurement_lead_with_daemon_status() -> (
    None
):
    cell = _signal_cell()
    _signal_failure(cell, phase="build", status="build_failed")
    measure._record_molt_failure(
        cell,
        measure.bench.MoltFailure(
            phase="build",
            status="daemon_crash",
            returncode=1,
            timed_out=False,
            elapsed_s=1.0,
            detail="backend_daemon_empty_response",
            orphaned_process_groups=(123,),
        ),
    )
    report = signal_report.build_agent_signals(
        _signal_board([cell]), evidence_path="orphans.json"
    )
    assert cell.molt_failure_status == "daemon_crash"
    assert report.signals[0].kind is signal_report.SignalKind.MEASUREMENT_FAILURE


@pytest.mark.parametrize("authority,quiet", [(False, True), (True, False)])
def test_summary_does_not_promote_unqualified_apparent_win(
    authority: bool, quiet: bool, capsys: pytest.CaptureFixture[str]
) -> None:
    doc = _board(
        [_signal_cell(2.0)],
        provenance={"authoritative": authority, "quiescence": {"quiet": quiet}},
    )
    assert schema.validate_board(doc) == []
    doc["git_rev"] = "a" * 40
    expected = signal_report.build_agent_signals(
        doc, evidence_path="snapshot.json", limit=1
    ).signals[0]
    ps.print_summary(doc)
    text = capsys.readouterr().out
    next_action = text.split("NEXT ACTION:", 1)[1]
    assert f"{expected.action_code.value}: {expected.action}" in next_action
    assert "protect the greens" not in text
    assert "won classes" not in text
    assert "GREENS WORTH PROTECTING" not in text
    assert "machine quiescent" not in text


@pytest.mark.parametrize("case", ["build_failure", "missing_repeats", "cold_budget"])
def test_summary_reuses_signal_admission_for_quiet_incomplete_evidence(
    case: Literal["build_failure", "missing_repeats", "cold_budget"],
    capsys: pytest.CaptureFixture[str],
) -> None:
    cell = _signal_cell(3.0)
    if case == "build_failure":
        _signal_failure(cell, phase="build", status="build_failed")
    else:
        cell.repeat_warm_speedups = None
        if case == "cold_budget":
            cell.cold_molt_s = 1.2
            cell.finalize(budget_ms=1.0, authoritative=True)
    doc = _signal_board([cell])
    expected = signal_report.build_agent_signals(
        doc, evidence_path="quiet.json", limit=1
    ).signals[0]
    assert expected.action_code is not signal_report.SignalAction.PROFILE_LOSS
    ps.print_summary(doc)
    text = capsys.readouterr().out
    assert f"NEXT ACTION: {expected.action_code.value}: {expected.action}" in text
    assert "won classes" not in text and "widen the suite" not in text


def test_summary_retains_table_when_source_evidence_is_incoherent(
    capsys: pytest.CaptureFixture[str],
) -> None:
    doc = _signal_board([_signal_cell(3.0)])
    doc["git_rev"] = "b" * 40
    ps.print_summary(doc)
    text = capsys.readouterr().out
    assert "tests/benchmarks/bench_fib.py" in text
    assert "validate the retained schema and source evidence" in text
    assert "won classes" not in text


@pytest.mark.parametrize("state", ["partial", "complete"])
def test_baseline_lifecycle_admission_checks_metadata_not_filename(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    state: Literal["partial", "complete"],
    capsys: pytest.CaptureFixture[str],
) -> None:
    from dataclasses import replace

    old = _signal_cell(1.0)
    old.classification = ps.CLASS_TIE
    old.repeat_stability = "STRADDLES"
    old.repeat_ci_lo, old.repeat_ci_hi = 0.95, 1.05
    old.binary_size_kib = 1000.0
    oracle = _oracle_with_observed_runtime()
    baseline = _board(
        [old],
        run_state=state,
        provenance={"authoritative": state == "complete"},
        cpython_identity=oracle,
    )
    assert schema.validate_board(baseline) == []
    ordinary_name = tmp_path / "cpython_zzzz.json"
    ordinary_name.write_text(json.dumps(baseline), encoding="utf-8")
    monkeypatch.setattr(signal_report, "SCOREBOARD_DIR", tmp_path)
    assert signal_report._latest_baseline() == (
        ordinary_name if state == "complete" else None
    )
    current = replace(old, binary_size_kib=500.0)
    assert (
        ps.classify_cell(current, quiescent=True, baseline_cell=asdict(old))[0]
        == ps.CLASS_DIMENSIONAL_WIN
    )
    ps.apply_classification(
        [current], quiescent=True, baseline_doc=baseline, cpython_identity=oracle
    )
    assert current.classification == (
        ps.CLASS_DIMENSIONAL_WIN if state == "complete" else ps.CLASS_TIE
    )
    messages, regressed = ps.diff_against_baseline(
        _board([current], cpython_identity=oracle), ordinary_name
    )
    if state == "partial":
        assert messages and "baseline run is not complete" in messages[0]
        assert not regressed
        assert "baseline run is not complete" in capsys.readouterr().err
    else:
        assert not messages and not regressed


def _alternate_observed_oracle(
    change: Literal["patch", "image", "closure"], root: Path
) -> dict[str, object]:
    from copy import deepcopy

    from molt.exact_json import canonical_json_sha256
    from molt.python_runtime_identity import (
        runtime_explicit_file_content,
        runtime_explicit_file_node,
    )
    from molt.toolchain_identity import executable_content_identity
    from tests.tools.receipt_engine_fixtures import observed_runtime_closure

    runtime = deepcopy(observed_runtime_closure())
    executable = None
    if change == "patch":
        series, patch = str(runtime["version"]).rsplit(".", 1)
        runtime["version"] = f"{series}.{int(patch) + 1}"
    elif change == "image":
        content = runtime_explicit_file_content(runtime, "base-executable")
        assert content is not None and isinstance(content["filename"], str)
        executable = root / content["filename"]
        executable.write_bytes(b"replacement executable bytes\n")
        image = executable_content_identity(executable, label="fixture executable")
        node = runtime_explicit_file_node(runtime, "base-executable")
        assert isinstance(node, dict)
        node.update(size=image["size"], sha256=image["sha256"])
    else:
        runtime["cache_tag"] = f"{runtime['cache_tag']}-alternate"
    del runtime["runtime_closure_sha256"]
    runtime["runtime_closure_sha256"] = canonical_json_sha256(runtime)
    return _oracle_with_observed_runtime(executable=executable, runtime=runtime)


@pytest.mark.parametrize(
    "change",
    [
        "same",
        "relocated",
        "missing_image",
        "missing_runtime",
        "unbound_image",
        "patch",
        "image",
        "closure",
    ],
)
def test_regression_and_dimensional_classification_require_comparable_oracles(
    tmp_path: Path,
    capsys: pytest.CaptureFixture[str],
    change: Literal[
        "same",
        "relocated",
        "missing_image",
        "missing_runtime",
        "unbound_image",
        "patch",
        "image",
        "closure",
    ],
) -> None:
    from dataclasses import replace

    prior_oracle = _oracle_with_observed_runtime()
    candidate_oracle = dict(prior_oracle)
    if change == "relocated":
        candidate_oracle = _oracle_with_observed_runtime(
            executable=tmp_path
            / "elsewhere"
            / Path(str(prior_oracle["executable"])).name
        )
    elif change == "missing_image":
        candidate_oracle.pop("command_executable_identity")
    elif change == "missing_runtime":
        prior_oracle.pop("runtime_closure")
    elif change == "unbound_image":
        image = prior_oracle["command_executable_identity"]
        assert isinstance(image, dict)
        unbound = {**image, "sha256": "a" * 64}
        for oracle in (prior_oracle, candidate_oracle):
            oracle["command_executable_identity"] = unbound
            oracle["base_executable_identity"] = unbound
    elif change in {"patch", "image", "closure"}:
        candidate_oracle = _alternate_observed_oracle(change, tmp_path)
        old_key = schema.benchmark_oracle_comparison_key(prior_oracle)
        new_key = schema.benchmark_oracle_comparison_key(candidate_oracle)
        assert old_key is not None and new_key is not None and old_key != new_key

    old_tie = _signal_cell(1.0)
    old_tie.repeat_stability = "STRADDLES"
    old_tie.repeat_ci_lo, old_tie.repeat_ci_hi = 0.95, 1.05
    old_tie.classification = ps.CLASS_TIE
    old_tie.binary_size_kib = 1000.0
    new_tie = replace(old_tie, binary_size_kib=500.0)

    def green(warm_molt_s: float) -> ps.Cell:
        cell = _cell(
            benchmark="tests/benchmarks/bench_sum.py",
            warm_molt_s=warm_molt_s,
            warm_cpython_s=0.23,
            cold_molt_s=0.12,
            cold_cpython_s=0.25,
        )
        cell.finalize(budget_ms=1000.0, authoritative=True)
        _release_evidence(cell)
        return cell

    old_green, new_green = green(0.10), green(0.15)
    baseline = _board([old_tie, old_green], cpython_identity=prior_oracle)
    current = _board([new_tie, new_green], cpython_identity=candidate_oracle)
    assert schema.validate_board(baseline) == []
    assert schema.validate_board(current) == []
    path = tmp_path / "baseline.json"
    path.write_text(json.dumps(baseline), encoding="utf-8")

    ps.apply_classification(
        [new_tie],
        quiescent=True,
        baseline_doc=baseline,
        cpython_identity=candidate_oracle,
    )
    newly_red, regressions = ps.diff_against_baseline(current, path)

    if change in {"same", "relocated"}:
        assert new_tie.classification == ps.CLASS_DIMENSIONAL_WIN
        assert not newly_red
        assert len(regressions) == 1 and "bench_sum.py" in regressions[0]
    else:
        assert new_tie.classification == ps.CLASS_TIE
        assert not regressions
        if change in {"missing_image", "unbound_image"}:
            expected = (
                "current CPython oracle lacks valid executable and runtime observations"
            )
        elif change == "missing_runtime":
            expected = "baseline CPython oracle lacks valid executable and runtime observations"
        else:
            expected = "CPython oracle observations differ"
        assert newly_red == [f"baseline refused: {expected}"]
        assert expected in capsys.readouterr().err


def test_latest_baseline_skips_newer_board_with_distinct_valid_oracle(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    current_oracle = _oracle_with_observed_runtime()
    other_oracle = _alternate_observed_oracle("patch", tmp_path)
    earlier = _board([_signal_cell()], cpython_identity=current_oracle)
    later = _board([_signal_cell()], cpython_identity=other_oracle)
    earlier["generated_at"] = "2026-11-25T12:00:00+00:00"
    later["generated_at"] = "2026-11-26T12:00:00+00:00"
    matching = tmp_path / "cpython_zzzz.json"
    foreign = tmp_path / "cpython_aaaa.json"
    for path, doc in ((matching, earlier), (foreign, later)):
        assert schema.validate_board(doc) == []
        path.write_text(json.dumps(doc), encoding="utf-8")
    monkeypatch.setattr(signal_report, "SCOREBOARD_DIR", tmp_path)

    assert signal_report._latest_baseline() == foreign
    assert signal_report._latest_baseline(cpython_identity=current_oracle) == matching
    assert (
        signal_report._latest_baseline(
            exclude=matching, cpython_identity=current_oracle
        )
        is None
    )


@pytest.mark.parametrize("route", ["rebuild", "merge"])
def test_partial_summary_failure_keeps_owner_fence_through_projection(
    tmp_path: Path,
    capsys: pytest.CaptureFixture[str],
    route: Literal["rebuild", "merge"],
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    cell = _signal_cell()
    _signal_failure(cell, phase="build", status="build_failed")
    provenance = _shard_board(cell.benchmark, None, run_state="partial")["provenance"]
    doc = _board([cell], provenance=provenance, run_state="partial")
    doc["git_rev"] = "a" * 40
    assert schema.validate_board(doc) == []
    source = tmp_path / "source.json"
    source.write_text(json.dumps(doc), encoding="utf-8")
    if route == "rebuild":
        assert (
            ps._rebuild_summary(source, no_gate=True, allow_nonauthoritative=True) == 0
        )
    else:
        monkeypatch.setattr(ps, "SCOREBOARD_DIR", tmp_path)
        monkeypatch.setattr(ps, "_git_rev", lambda: "a" * 40)
        ordinary = tmp_path / f"cpython_{'a' * 40}.json"
        ordinary.write_text("retained ordinary board\n", encoding="utf-8")
        assert (
            ps.main(["--merge", str(source), "--no-gate", "--allow-nonauthoritative"])
            == 0
        )
        assert ordinary.read_text(encoding="utf-8") == "retained ordinary board\n"
        merged = json.loads(
            (tmp_path / f"cpython_{'a' * 40}.diagnostic.json").read_text(
                encoding="utf-8"
            )
        )
        assert merged["run_state"] == "partial"
    output = capsys.readouterr().out
    assert "RUN STATE: partial" in output
    assert "NEXT ACTION: inspect_run_owner:" in output
    assert "origin_rerun_needed" not in output
    assert "re-measure quiet" not in output


def test_latest_baseline_uses_recorded_time_instead_of_revision_sort_order(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    earlier = _shard_board("tests/benchmarks/bench_a.py", None)
    later = _shard_board("tests/benchmarks/bench_a.py", None)
    earlier["generated_at"] = "2026-11-25T12:00:00+00:00"
    later["generated_at"] = "2026-11-26T12:00:00+00:00"
    newest = tmp_path / "cpython_aaaa.json"
    for path, doc in ((tmp_path / "cpython_zzzz.json", earlier), (newest, later)):
        assert schema.validate_board(doc) == []
        path.write_text(json.dumps(doc), encoding="utf-8")
    corrupt = tmp_path / "cpython_0000.json"
    corrupt.write_bytes(b"\xff")
    damaged = json.loads(json.dumps(earlier))
    schema.flatten_cells(damaged)[0]["verdict"] = []
    (tmp_path / "cpython_0001.json").write_text(json.dumps(damaged), encoding="utf-8")
    monkeypatch.setattr(signal_report, "SCOREBOARD_DIR", tmp_path)
    assert signal_report._latest_baseline() == newest
    failures, regressions = ps.diff_against_baseline(later, corrupt)
    assert failures and "baseline unreadable" in failures[0]
    assert not regressions
    assert signal_report.baseline_snapshot_problems(damaged)
