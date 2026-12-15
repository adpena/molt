"""The instruction signal on main: counters, registry, comparison and store.

The comparison tests use arithmetic oracles: each threshold term is probed just
above and just below its own boundary. The store tests use a real Git history.
"""

from __future__ import annotations

import ast
import json
import os
from pathlib import Path
import sys
from collections.abc import Iterable, Mapping, Sequence
from typing import Any, cast

import pytest

from tests.process_guard_common import run_guarded_test_process
from tests.tools.perf_scoreboard_fixtures import benchmark_oracle_metadata

from tools import perf_instructions as pi
from tools.bench_evidence import BenchmarkWorkloadRecord
from tools.bench_suites import APPLICATION_BENCHMARKS, BENCHMARKS
from tools.benchmark_applications import applications
from tools.perf_primitives import per_op_axes

pytestmark = pytest.mark.usefixtures("host_syntax_facts")

REPO_ROOT = Path(__file__).resolve().parents[2]
REFERENCE_IDENTITY = {
    "tier": "hourly",
    "reference": {
        "release": "3.12.16",
        "arguments": ["-I", "-S", "-B"],
        "launch_policy": "isolated-randomized-hash",
    },
}
DIGEST = pi.identity_digest(REFERENCE_IDENTITY)


# --- counters ----------------------------------------------------------------


@pytest.mark.parametrize(
    "counter,text,expected",
    [
        (
            pi.Counter.MACOS,
            "   123456 instructions retired\n 43 cycles elapsed\n",
            123456,
        ),
        (pi.Counter.PERF, "98765;;instructions:u;123;100.00;;\n", 98765),
        (pi.Counter.CALLGRIND, "events: Dr Ir Dw\nsummary: 12 345 67\n", 345),
    ],
)
def test_counter_protocols(counter: pi.Counter, text: str, expected: int) -> None:
    assert pi.parse_count(counter, text) == expected


@pytest.mark.parametrize(
    "text",
    [
        "",
        "0 instructions retired",
        "3 instructions retired\n4 instructions retired",
        "nan instructions retired",
    ],
)
def test_missing_or_ambiguous_counts_refuse(text: str) -> None:
    with pytest.raises(ValueError):
        pi.parse_count(pi.Counter.MACOS, text)


@pytest.mark.parametrize("percent", ["99.99", "nan", "inf", "100.01"])
def test_perf_multiplexing_refuses(percent: str) -> None:
    with pytest.raises(ValueError, match="multiplexed"):
        pi.parse_count(pi.Counter.PERF, f"100;;instructions:u;300;{percent};;\n")


def _host_counter() -> pi.Counter:
    try:
        return pi.select_counter("auto")
    except ValueError as exc:
        pytest.skip(f"no instruction counter on this host: {exc}")


@pytest.mark.parametrize(
    "code,timeout,timed_out",
    [
        ("raise SystemExit(3)", 30.0, False),
        ("import os, signal; os.kill(os.getpid(), signal.SIGKILL)", 30.0, False),
        ("import time; time.sleep(30)", 1.0, True),
    ],
)
def test_the_measured_program_failing_is_an_outcome_not_an_error(
    tmp_path: Path, code: str, timeout: float, timed_out: bool
) -> None:
    counter = _host_counter()
    outcome = pi.observe(
        counter,
        [sys.executable, "-I", "-c", code],
        tmp_path / "program",
        dict(os.environ),
        timeout,
    )
    assert isinstance(outcome, pi.ProgramFailed)
    assert outcome.timed_out is timed_out


def test_a_measured_program_has_a_positive_count(tmp_path: Path) -> None:
    counter = _host_counter()
    outcome = pi.observe(
        counter,
        [sys.executable, "-I", "-c", "print('x')"],
        tmp_path / "program",
        dict(os.environ),
        30.0,
    )
    assert isinstance(outcome, pi.Measured)
    assert outcome.observation.instructions > 0
    assert outcome.observation.stdout == "x\n"


# --- registry ----------------------------------------------------------------


def test_registry_partitions_every_program_into_one_tier() -> None:
    hourly, nightly = pi.workloads(pi.Tier.HOURLY), pi.workloads(pi.Tier.NIGHTLY)
    # Decision 4: the primitives fit an hourly cold run; benchmarks run nightly.
    assert {w.name for w in hourly} == {"empty", *(p.name for p in pi.PRIMITIVES)}
    assert [w.bench for w in nightly if w.bench][: len(BENCHMARKS)] == list(BENCHMARKS)
    for app in applications():
        (selected,) = pi._select(pi.Tier.NIGHTLY, [Path(app.driver).stem])
        assert selected.bench == app.driver
    assert [w.primitive for w in nightly if w.primitive] == list(pi.STDLIB_PRIMITIVES)
    names = [w.name for w in (*hourly, *nightly)]
    assert (
        len(names)
        == len(set(names))
        == (
            1
            + len(pi.PRIMITIVES)
            + len(pi.STDLIB_PRIMITIVES)
            + len(BENCHMARKS)
            + len(APPLICATION_BENCHMARKS)
        )
    )
    assert per_op_axes() == tuple(
        f"{p.name}/per_op" for p in (*pi.PRIMITIVES, *pi.STDLIB_PRIMITIVES)
    )
    empty = next(w for w in hourly if w.name == "empty")
    assert (empty.phases(), empty.arguments()) == ((pi.Phase.STARTUP,), (0,))


def test_every_registry_workload_admits_before_any_build(tmp_path: Path) -> None:
    """The run admits every workload up front; each one must admit cleanly."""
    from tools.bench_evidence import (
        admit_benchmark_workload,
        workload_identity_problems,
    )

    for tier in pi.Tier:
        for workload in pi.workloads(tier):
            if workload.primitive is not None:
                (tmp_path / f"{workload.name}.py").write_text(
                    workload.primitive.program(), encoding="utf-8"
                )
            script, run_args, molt_args = pi.workload_inputs(workload, tmp_path)
            with admit_benchmark_workload(
                script, project_root=pi.ROOT, run_args=run_args, molt_args=molt_args
            ) as admitted:
                assert workload_identity_problems(admitted.record) == []
                if workload.bench is not None:
                    assert admitted.record["entry"] == workload.bench


def test_cbar_cells_build_for_the_tier1_target(tmp_path: Path) -> None:
    """A C-bar cell measures the loop the hot-code lanes optimize, so it
    builds for the default target: a 3.12 target exposes every generator's
    frame and refuses fusion. Other primitives keep the oracle's minor."""
    from molt.target_python_policy import DEFAULT_TARGET_PYTHON_SHORT_VERSION

    seen = set()
    for workload in pi.workloads(pi.Tier.HOURLY):
        if workload.primitive is None:
            continue
        _, _, molt_args = pi.workload_inputs(workload, tmp_path)
        if workload.primitive.c_loop is not None:
            assert molt_args == [
                "--python-version",
                DEFAULT_TARGET_PYTHON_SHORT_VERSION,
            ], workload.name
            seen.add(workload.name)
        else:
            assert molt_args == [], workload.name
    assert {"generator_chain", "descriptor_property"} <= seen


def test_the_instrument_is_exactly_the_imported_measurement_path() -> None:
    """The run identity hashes INSTRUMENT; a new import must join it."""
    source = (REPO_ROOT / "tools/perf_instructions.py").read_text(encoding="utf-8")
    imported = set()
    for node in ast.walk(ast.parse(source)):
        if isinstance(node, ast.ImportFrom) and (node.module or "").startswith("tools"):
            if node.module == "tools":
                imported.update(f"tools/{alias.name}.py" for alias in node.names)
            else:
                imported.add(node.module.replace(".", "/") + ".py")
    for path in imported:
        assert (REPO_ROOT / path).is_file(), path
    # The suspect commands run after the record is written; they cannot move
    # a count, and that module's churn would reset every baseline.
    # dx_build_timer runs as a subprocess, not an import, and decides the
    # compile axes, so it joins the instrument without an import.
    assert imported - {"tools/perf_instructions.py"} == (
        {path for path in pi.INSTRUMENT if path.startswith("tools/")}
        - {"tools/perf_instructions.py", "tools/dx_build_timer.py"}
    ) | {
        # The native ABI subcommand publishes a separate instrument and record.
        "tools/benchmark_native_abi.py",
        "tools/molt_dev_queue.py",
        # The store path and verdict headline; the signal's trigger and
        # worker live there and never count.
        "tools/instruction_signal.py",
    }
    assert "tools/dx_build_timer.py" in pi.INSTRUMENT


def test_instruction_identity_changes_with_build_normalization(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    import shutil

    for path in pi.INSTRUMENT:
        target = tmp_path / path
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(REPO_ROOT / path, target)
    monkeypatch.setattr(pi, "ROOT", tmp_path)
    before = pi.run_identity(pi.Counter.PERF, pi.Tier.HOURLY)
    selector = tmp_path / "src/molt/cli/build_request_resolution.py"
    selector.write_bytes(selector.read_bytes() + b"\n# changed selection protocol\n")
    after = pi.run_identity(pi.Counter.PERF, pi.Tier.HOURLY)
    assert pi.identity_digest(before) != pi.identity_digest(after)
    with pytest.raises(ValueError, match="different run identities"):
        pi.compare(
            {
                **_record("a" * 40, []),
                "identity": before,
                "identity_digest": pi.identity_digest(before),
            },
            {
                **_record("b" * 40, []),
                "identity": after,
                "identity_digest": pi.identity_digest(after),
            },
            {},
        )


def test_declared_primitive_programs_have_independent_cpython_oracles(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    expected = {
        "loop": "4950",
        "id": "True",
        "memo_get": "100",
        "memo_set": "64",
        "type_dispatch": "100",
        "getattr_miss": "100",
        "dynamic_call": "4950",
        "isinstance": "0",
        "tuple_unpack": "9900",
        "reduce_ex": "50",
        "new_and_update": "10",
        "recursion": "100",
        "plain_construction": "(99, 2)",
        "dataclass_construction": "(99, 2)",
        "raise_user": "100",
        "raise_runtime": "100",
        # The C-bar cells (N=100): generator_chain runs n // 1000 = 0 chains.
        "generator_chain": "0",
        "itertools_tee": "9900",
        "gc_pressure": "100",
        "descriptor_property": "100",
        "exception_heavy": "4950",
        "struct_point": "100",
        "stdlib_bisect": "48604",
        "stdlib_heapq": "14283",
        "stdlib_deque": "2646",
        "stdlib_struct_buffer": "14850",
        "stdlib_regex_groups": "4400",
        "stdlib_crc32_stream": "567710502",
        "stdlib_sha256_stream": "1d163d4d1b4a274a2b279e2698fcdff78c77743a1c12d244cb24edfb2d277aef",
        "stdlib_unicode_normalize": "154750",
        "stdlib_date_ordinal": "201690",
        "stdlib_decimal_quantize": "4162.96",
        "stdlib_base64": "12800",
    }
    primitives = (*pi.PRIMITIVES, *pi.STDLIB_PRIMITIVES)
    assert {p.name for p in primitives} == set(expected)
    # A program is its own project: its file name must not shadow a stdlib
    # module the compiler imports (a `struct.py` broke every build).
    assert not {p.name for p in primitives} & sys.stdlib_module_names
    monkeypatch.setattr("sys.argv", ["primitive.py", "100"])
    for primitive in primitives:
        exec(
            compile(primitive.program(), "primitive.py", "exec"),
            {"__name__": "__main__"},
        )
        assert capsys.readouterr().out == expected[primitive.name] + "\n"


def test_id_witness_rejects_a_nonunique_identity_provider(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    primitive = next(p for p in pi.PRIMITIVES if p.name == "id")
    monkeypatch.setattr("sys.argv", ["primitive.py", "100"])
    # Wire-level negative: 64 distinct live objects cannot all have identity 1.
    exec(
        compile(primitive.program(), "primitive.py", "exec"),
        {"__name__": "__main__", "id": lambda obj: 1},
    )
    assert capsys.readouterr().out == "False\n"


def test_primitive_program_is_its_own_project_inside_a_checkout(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    from molt.cli.project_roots import _find_project_root

    checkout = tmp_path / "checkout"
    out = checkout / "proof-receipts" / "evidence" / "instructions" / "programs"
    out.mkdir(parents=True)
    (checkout / "pyproject.toml").write_text(
        "[project]\nname = 'x'\n", encoding="utf-8"
    )
    program = out / "loop.py"
    program.write_text("print(1)\n", encoding="utf-8")
    monkeypatch.delenv("MOLT_PROJECT_ROOT", raising=False)
    # Unpinned, the build would adopt the enclosing checkout and its sources.
    assert _find_project_root(program) == checkout.resolve()
    ambient = {"MOLT_PROJECT_ROOT": str(checkout), "PATH": "/bin"}
    env = pi.primitive_build_env(ambient, {"MOLT_BUILD": "x"}, out)
    assert env["PATH"] == "/bin" and env["MOLT_BUILD"] == "x"
    assert (env["PYTHONHASHSEED"], env["MOLT_KEEP_SYMBOLS"]) == ("0", "1")
    monkeypatch.setenv("MOLT_PROJECT_ROOT", env["MOLT_PROJECT_ROOT"])
    assert _find_project_root(program) == out.resolve()


@pytest.mark.parametrize(
    "status,stops",
    [
        ("build_failed", False),
        ("signal_exit", False),
        ("infrastructure_error", True),
        ("timeout", True),
        ("rss_limit_exceeded", True),
    ],
)
def test_only_compiler_failures_become_build_failed_axes(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, status: str, stops: bool
) -> None:
    """A host stop never becomes a LOST axis, so it can never turn a run RED."""
    failure = pi.bench.MoltFailure(
        phase="build", status=status, returncode=2, timed_out=False, elapsed_s=0.1
    )
    monkeypatch.setattr(pi.bench, "prepare_molt_binary", lambda *a, **k: failure)
    workload = next(w for w in pi.workloads(pi.Tier.NIGHTLY) if w.name == "bench_sum")
    ctx = {
        "counter": pi.Counter.PERF.value,
        "scratch": str(tmp_path),
        "programs": str(tmp_path),
        "timeout": 30,
        "repeats": pi.MIN_REPEATS,
        "cpython": sys.executable,
        "counting_python": sys.executable,
        "host": None,
        "triple": None,
        "backends": ["cranelift"],
    }
    runner = pi.LocalRunner(pi.Counter.PERF, tmp_path, {})
    if stops:
        with pytest.raises(RuntimeError, match=f"build stopped by {status}"):
            pi._measure(workload, ctx, runner)
    else:
        (axis,) = pi._measure(workload, ctx, runner)["axes"]
        assert axis["unmeasured"] == pi.Unmeasured.BUILD_FAILED
        assert axis["axis"] == "bench_sum/cranelift/whole"


# --- comparison ----------------------------------------------------------------


def _workload(run_args: Sequence[str] = ()) -> dict[str, Any]:
    return {
        "schema": "molt.benchmark-workload/2",
        "entry": "tests/benchmarks/bench_x.py",
        "entry_source": "tests/benchmarks/bench_x.py",
        "scope": "local-python-source-closure",
        "sources": [
            {"path": "tests/benchmarks/bench_x.py", "size": 1, "sha256": "a" * 64}
        ],
        "topology_sha256": "b" * 64,
        "run_args": list(run_args),
        "molt_args": [],
        "sealed_inputs": None,
    }


def _axis(
    name: str,
    samples: Iterable[float] = (),
    *,
    unmeasured: str | None = None,
    run_args: Sequence[str] = (),
) -> dict[str, Any]:
    row = {"axis": name, "workload": _workload(run_args)}
    if unmeasured is None:
        row["samples"] = list(samples)
    else:
        row.update(unmeasured=unmeasured, detail="")
    return row


def _record(
    commit: str,
    axes: Iterable[dict[str, Any]],
    *,
    recorded_at: str = "2026-11-10T00:00:00+00:00",
) -> dict[str, Any]:
    return {
        "schema": pi.RECORD_SCHEMA,
        "commit": commit,
        "identity": json.loads(json.dumps(REFERENCE_IDENTITY)),
        "identity_digest": DIGEST,
        "cpython_oracle": benchmark_oracle_metadata(),
        "recorded_at": recorded_at,
        "workloads": [],
        "axes": list(axes),
    }


@pytest.mark.parametrize("mutation", ["identity", "launch", "origin", "schema"])
def test_instruction_store_refuses_forged_or_obsolete_reference_protocol(
    tmp_path: Path,
    mutation: str,
) -> None:
    store = pi.RecordStore(tmp_path)
    record = _record("a" * 40, [])
    path = store.put(record)
    changed = json.loads(path.read_text(encoding="utf-8"))
    if mutation == "identity":
        changed["identity"]["tier"] = "nightly"
    elif mutation == "launch":
        changed["cpython_oracle"]["cmd"].remove("-I")
    elif mutation == "origin":
        del changed["cpython_oracle"]["managed_origin"]
    else:
        changed["schema"] = "molt.instruction-record.v1"
    path.write_text(json.dumps(changed), encoding="utf-8")
    for read in (
        lambda: store.get("a" * 40, DIGEST),
        lambda: store.of_identity(DIGEST),
    ):
        with pytest.raises(ValueError):
            read()


def test_failed_cpython_reference_leaves_the_workload_unmeasured(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    from tools.bench_evidence import admit_benchmark_workload

    script = tmp_path / "broken.py"
    script.write_text("raise SystemExit(7)\n", encoding="utf-8")
    workload = pi.Workload("broken", pi.Tier.HOURLY)
    with admit_benchmark_workload(
        script,
        project_root=tmp_path,
        run_args=[],
        molt_args=[],
    ) as admitted:
        failed = pi._reference(workload, admitted, sys.executable, None, os.environ, 20)
    assert isinstance(failed, pi.CountFailure)
    assert failed.reason is pi.Unmeasured.REFERENCE_FAILED
    # A subject that fails on the same missing input is never charged with it:
    # the oracle is asked first, and the subject does not run.
    launches: list[object] = []
    monkeypatch.setattr(
        pi.LocalRunner,
        "count",
        lambda *a, **kw: launches.append(a) or [pi.ProgramFailed(7, False, "no data")],
    )
    counted = pi._count_subject(
        pi.LocalRunner(pi.Counter.MACOS, tmp_path, {}),
        workload,
        {None: ["broken"]},
        reference=lambda n: failed,
        repeats=1,
        timeout=10,
        cwd=tmp_path,
    )
    assert (counted, launches) == (failed, [])


@pytest.mark.parametrize(
    ("name", "expected"),
    [("bench_channel_throughput", "1249975000\n"), ("bench_ptr_registry", "100000\n")],
)
def test_instruction_intrinsics_use_the_declared_oracle_without_cpython(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, name: str, expected: str
) -> None:
    from tools.bench_evidence import admit_benchmark_workload

    def refuse_launch(*args: object, **kwargs: object) -> None:
        pytest.fail("intrinsic oracle must not launch CPython")

    with admit_benchmark_workload(
        REPO_ROOT / "tests/benchmarks" / f"{name}.py",
        project_root=REPO_ROOT,
        run_args=[],
        molt_args=[],
    ) as admitted:
        monkeypatch.setattr(
            pi.harness_memory_guard, "guarded_completed_process", refuse_launch
        )
        reference = pi._reference(
            pi.Workload(name, pi.Tier.NIGHTLY), admitted, "unavailable", None, {}, 20
        )
    assert reference == pi.Outputs(expected, "", 0)


def test_counted_and_reference_output_preserve_bytes_and_line_endings(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    from tools.bench_evidence import admit_benchmark_workload
    from tools.harness_memory_guard import GuardedCompletedProcess
    from tools.safe_run import RunOutcome, observed_run_outcome

    def between_samples(
        result: GuardedCompletedProcess[bytes],
        *,
        captured_stderr: bytes | None,
        require_peak_rss: bool = True,
    ) -> RunOutcome:
        # Keep both real children and all guard observations except the optional sample.
        result.peak = result.peak_total = None
        return observed_run_outcome(
            result, captured_stderr=captured_stderr, require_peak_rss=require_peak_rss
        )

    monkeypatch.setattr(pi, "observed_run_outcome", between_samples)
    script = tmp_path / "bytes.py"
    script.write_text(
        "import os\nos.write(1, b'line\\r\\n\\xff')\nos.write(2, b'warning\\r\\n\\xfe')\n",
        encoding="utf-8",
    )
    with admit_benchmark_workload(
        script,
        project_root=tmp_path,
        run_args=[],
        molt_args=[],
    ) as admitted:
        reference = pi._reference(
            pi.Workload("bytes", pi.Tier.HOURLY),
            admitted,
            sys.executable,
            None,
            os.environ,
            20,
        )
        counted = pi.observe(
            _host_counter(),
            [sys.executable, "-I", "-S", "-B", str(script)],
            tmp_path / "counted",
            os.environ,
            20,
        )
    assert isinstance(counted, pi.Measured)
    for result in (reference, counted.observation):
        assert result.stdout == "line\r\n\udcff"
        assert result.stderr == "warning\r\n\udcfe"


def test_instruction_compare_refuses_missing_digest_as_protocol_error() -> None:
    record = _record("a" * 40, [])
    record.pop("identity_digest")
    with pytest.raises(ValueError, match="identity digest"):
        pi.compare(record, _record("b" * 40, []), {})


def _verdicts(
    base_axes: Iterable[dict[str, Any]],
    head_axes: Iterable[dict[str, Any]],
    bounds: dict[str, float] | None = None,
) -> dict[str, list[str]]:
    result = pi.compare(
        _record("a" * 40, base_axes), _record("b" * 40, head_axes), bounds or {}
    )
    return {kind: [row["axis"] for row in rows] for kind, rows in result.items()}


@pytest.mark.parametrize(
    "head,bound,expected",
    [
        # The 1% floor alone.
        ((1011,) * 5, 0.0, "regressed"),
        ((1009,) * 5, 0.0, "same"),
        ((989,) * 5, 0.0, "improved"),
        # 3 x the calibrated bound (1%) gives 3%.
        ((1031,) * 5, 0.01, "regressed"),
        ((1029,) * 5, 0.01, "same"),
        # 2 x the head spread: median 1100, spread 1% gives 2%; +10% regresses.
        ((1100, 1100, 1100, 1100, 1111), 0.0, "regressed"),
        # Median 1030 with spread 30/1030 gives 5.8%: +3% stays the same.
        ((1000, 1030, 1030, 1030, 1060), 0.0, "same"),
    ],
)
def test_each_threshold_term_bounds_the_verdict(
    head: tuple[int, ...], bound: float, expected: str
) -> None:
    base = [_axis("x/cranelift/whole", (1000,) * 5)]
    key = pi.axis_key(_axis("x/cranelift/whole", head))
    verdicts = _verdicts(base, [_axis("x/cranelift/whole", head)], {key: bound})
    assert verdicts[expected] == ["x/cranelift/whole"]


@pytest.mark.parametrize("reason", list(pi.Unmeasured))
def test_an_axis_the_head_cannot_measure_is_lost(reason: pi.Unmeasured) -> None:
    verdicts = _verdicts(
        [_axis("x/cranelift/whole", (1000,) * 5)],
        [_axis("x/cranelift/whole", unmeasured=reason.value)],
    )
    # A failed CPython reference is a missing measurement, never a compiler fault:
    # the axis is in no verdict list, only in the verdict's unmeasured rows.
    faulted = reason is not pi.Unmeasured.REFERENCE_FAILED
    listed = [kind for kind, axes in verdicts.items() if "x/cranelift/whole" in axes]
    assert listed == ["lost"] * faulted


def test_incomparable_or_unmeasured_base_axes_are_new() -> None:
    base = [
        _axis("changed/cranelift/whole", (1000,) * 5, run_args=("1",)),
        _axis("broken/cranelift/whole", unmeasured="run_failed"),
    ]
    head = [
        _axis("changed/cranelift/whole", (2000,) * 5, run_args=("2",)),
        _axis("broken/cranelift/whole", (1000,) * 5),
        _axis("added/cranelift/whole", (1000,) * 5),
        _axis("oracle/cranelift/whole", unmeasured="reference_failed"),  # not NEW
    ]
    assert sorted(_verdicts(base, head)["new"]) == [
        "added/cranelift/whole",
        "broken/cranelift/whole",
        "changed/cranelift/whole",
    ]


def test_records_of_different_identities_never_compare() -> None:
    identity = {**REFERENCE_IDENTITY, "tier": "nightly"}
    other = {
        **_record("b" * 40, []),
        "identity": identity,
        "identity_digest": pi.identity_digest(identity),
    }
    with pytest.raises(ValueError, match="different run identities"):
        pi.compare(_record("a" * 40, []), other, {})


def test_the_bound_comes_from_the_first_record_that_measured_the_axis(
    tmp_path: Path,
) -> None:
    store = pi.RecordStore(tmp_path)
    first = _axis("x/cranelift/whole", (100, 100, 100, 100, 104))
    later = _axis("x/cranelift/whole", (100,) * 5)
    store.put(
        _record(
            "1" * 40,
            [_axis("x/cranelift/whole", unmeasured="run_failed")],
            recorded_at="2026-11-01T00:00:00+00:00",
        )
    )
    store.put(_record("2" * 40, [first], recorded_at="2026-11-02T00:00:00+00:00"))
    store.put(_record("3" * 40, [later], recorded_at="2026-11-03T00:00:00+00:00"))
    # Spread 4/100 from the median 100: 2 x 4% = 8%.
    assert store.first_bounds(DIGEST) == {pi.axis_key(first): 0.08}
    with pytest.raises(FileExistsError):
        store.put(_record("3" * 40, [later]))


# --- store and verdict over real Git history ---------------------------------


def _git(repo: Path, *argv: str, when: int | None = None) -> str:
    env = dict(os.environ)
    if when is not None:
        stamp = f"{when} +0000"
        env.update(GIT_AUTHOR_DATE=stamp, GIT_COMMITTER_DATE=stamp)
    return run_guarded_test_process(
        ["git", "-C", str(repo), *argv], env=env, timeout=60, check=True
    ).stdout.strip()


@pytest.fixture
def history(tmp_path: Path) -> tuple[Path, list[str]]:
    repo = tmp_path / "repo"
    repo.mkdir()
    _git(repo, "init", "-q", "-b", "main")
    _git(repo, "config", "user.email", "t@example.com")
    _git(repo, "config", "user.name", "t")
    now = 1_800_000_000
    commits = []
    for index, days in enumerate((10, 8, 1, 0)):
        (repo / "f").write_text(str(index), encoding="utf-8")
        _git(repo, "add", "f")
        _git(repo, "commit", "-q", "-m", f"c{index}", when=now - days * 86400)
        commits.append(_git(repo, "rev-parse", "HEAD"))
    return repo, commits


def test_verdicts_against_the_nearest_measured_ancestor(
    tmp_path: Path, history: tuple[Path, list[str]]
) -> None:
    repo, (c0, c1, c2, c3) = history
    store = pi.RecordStore(tmp_path / "store")
    store.put(_record(c1, [_axis("x/cranelift/whole", (1000,) * 5)]))
    assert (
        pi.verdict(store, repo, _record(c1, [_axis("x/cranelift/whole", (1000,) * 5)]))[
            "status"
        ]
        == pi.PerfStatus.UNARMED
    )
    green = pi.verdict(
        store, repo, _record(c3, [_axis("x/cranelift/whole", (1005,) * 5)])
    )
    assert (green["status"], green["base"], green["suspects"]) == ("green", c1, [])
    red = pi.verdict(
        store, repo, _record(c3, [_axis("x/cranelift/whole", (1100,) * 5)])
    )
    assert (red["status"], red["base"]) == ("red", c1)
    assert [row["axis"] for row in red["regressed"]] == ["x/cranelift/whole"]
    # Postsubmit's field names and its restoration commands, newest first.
    assert red["suspects"] == [c3, c2]
    assert red["revert_commands"] == [
        f"git revert --no-edit {c3}",
        f"git revert --no-edit {c2}",
    ]
    # A nearer record becomes the base. An axis its reference left unmeasured
    # compares with the nearest older record that measured it, so a regression
    # cannot become the baseline behind a failed oracle.
    store.put(_record(c2, [_axis("x/cranelift/whole", unmeasured="reference_failed")]))
    gap = pi.verdict(
        store, repo, _record(c3, [_axis("x/cranelift/whole", (1100,) * 5)])
    )
    assert (gap["status"], gap["base"]) == ("red", c2)
    [row] = gap["regressed"]
    assert (row["base_commit"], row["base"]) == (c1, 1000)
    # The regression may sit in c2 itself, so the suspects run from c1.
    assert gap["suspects"] == [c3, c2]
    # A head that measured nothing is unarmed, never green.
    blind = pi.verdict(
        store,
        repo,
        _record(c3, [_axis("x/cranelift/whole", unmeasured="reference_failed")]),
    )
    assert (blind["status"], blind["suspects"]) == ("unarmed", [])
    # A compiler failure against that base is LOST and RED, suspects from c1.
    broken = pi.verdict(
        store,
        repo,
        _record(c3, [_axis("x/cranelift/whole", unmeasured="build_failed")]),
    )
    assert (broken["status"], broken["suspects"]) == ("red", [c3, c2])
    assert store.nearest_measured_ancestor(repo, c3, DIGEST, window=0) is None


def test_creep_compares_with_the_record_nearest_a_week_before(
    tmp_path: Path, history: tuple[Path, list[str]]
) -> None:
    repo, (c0, c1, c2, c3) = history
    store = pi.RecordStore(tmp_path / "store")
    for commit in (c0, c1, c2):
        store.put(_record(commit, [_axis("x/cranelift/whole", (1000,) * 5)]))
    payload = pi.verdict(
        store, repo, _record(c3, [_axis("x/cranelift/whole", (1050,) * 5)])
    )
    assert payload["creep"]["base"] == c1
    assert [row["axis"] for row in payload["creep"]["regressed"]] == [
        "x/cranelift/whole"
    ]


def test_run_answers_from_the_stored_record_without_measuring(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """A second call for (commit, identity) returns early (design invariant 7)."""
    monkeypatch.setattr(
        pi, "select_counter", lambda request, host=None: pi.Counter.PERF
    )

    def measured(*args: object, **kwargs: object) -> dict[str, Any]:
        raise AssertionError("an existing record must not be remeasured")

    monkeypatch.setattr(pi, "measure_record", measured)
    commit = pi._git(pi.ROOT, "rev-parse", "HEAD")
    identity = pi.run_identity(pi.Counter.PERF, pi.Tier.HOURLY)
    record = {
        **_record(commit, [_axis("x/cranelift/whole", (1000,) * 5)]),
        "identity": identity,
        "identity_digest": pi.identity_digest(identity),
    }
    store = pi.RecordStore(tmp_path / "store")
    store.put(record)
    out = tmp_path / "out"
    assert pi.main(["run", "--store", str(store.root), "--out-dir", str(out)]) == 0
    payload = json.loads((out / "verdict.json").read_text(encoding="utf-8"))
    assert (payload["commit"], payload["status"]) == (commit, "unarmed")
    assert json.loads((out / "record.json").read_text(encoding="utf-8")) == record


# --- remote counts, references, declarations and the C-bar view ---------------


def _launch_line(rc: int, report: str, out: str = "", err: str = "") -> str:
    import base64

    fields = [base64.b64encode(t.encode()).decode() for t in (report, out, err)]
    return " ".join(["LAUNCH", str(rc), *fields])


_REPORT = (
    "        0.01 real         0.00 user         0.00 sys\n"
    "            1234567  maximum resident set size\n"
    "            75211998  instructions retired\n"
)


def test_remote_launch_lines_decode_counts_output_and_failures() -> None:
    text = "\n".join(
        [
            "noise before the report",
            _launch_line(0, _REPORT, "0\n"),
            _launch_line(1, _REPORT, "", "boom"),
            _launch_line(0, _REPORT.replace("1234567", str(3 * 1024**3))),
        ]
    )
    measured, failed, too_big = pi.parse_remote_launches(pi.Counter.MACOS, text)
    assert isinstance(measured, pi.Measured)
    assert (measured.observation.instructions, measured.observation.stdout) == (
        75211998,
        "0\n",
    )
    assert isinstance(failed, pi.ProgramFailed) and "boom" in failed.detail
    # A process above the remote RSS bound is a program failure, never a count.
    assert isinstance(too_big, pi.ProgramFailed)


def test_an_incomplete_remote_report_is_an_instrument_failure() -> None:
    with pytest.raises(RuntimeError, match="incomplete"):
        pi.parse_remote_launches(pi.Counter.MACOS, _launch_line(0, "no counter"))


def test_axis_ids_parse_once_and_refuse_old_two_part_names() -> None:
    axis = pi.AxisId.parse("loop/llvm/per_op")
    assert (axis.program, axis.subject, axis.phase) == (
        "loop",
        pi.Subject.LLVM,
        pi.Phase.PER_OP,
    )
    assert axis.wire() == "loop/llvm/per_op"
    for bad in ("loop/per_op", "loop/rust/per_op", "/c/whole"):
        with pytest.raises(ValueError):
            pi.AxisId.parse(bad)


def test_reference_records_bind_the_selected_programs_and_toolchain(
    tmp_path: Path,
) -> None:
    compiler = tmp_path / "imre"
    runtime = tmp_path / "libimre_runtime.a"
    compiler.write_bytes(b"compiler")
    runtime.write_bytes(b"runtime")
    toolchain = pi.ImreToolchain(compiler, runtime)

    def key(*names: str) -> str:
        return pi.identity_digest(
            pi.run_identity(
                pi.Counter.MACOS, pi.Tier.HOURLY, imre=toolchain, programs=names
            )
        )

    first = key("loop", "exception_heavy")
    assert first == key("exception_heavy", "loop")
    assert first != key("loop")
    runtime.write_bytes(b"another runtime")
    assert first != key("loop", "exception_heavy")


def test_incorrect_output_on_a_later_launch_invalidates_the_batch(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    runner = pi.LocalRunner(pi.Counter.MACOS, tmp_path, {})
    monkeypatch.setattr(
        pi.LocalRunner,
        "count",
        lambda *a, **kw: [
            pi.Measured(pi.Observation(100, 0.01, stdout, ""))
            for stdout in ("yes", "no")
        ],
    )
    result = pi._count_subject(
        runner,
        pi.Workload("sample", pi.Tier.NIGHTLY),
        {None: ["sample"]},
        reference=lambda n: pi.Outputs("yes", "", 0),
        repeats=2,
        timeout=10,
        cwd=tmp_path,
    )
    assert isinstance(result, pi.CountFailure)
    assert result.reason is pi.Unmeasured.OUTPUT_DIFFERS and "launch 2" in result.detail


def test_reference_axes_are_never_classified() -> None:
    base = [_axis("x/c/whole", (1000,) * 5), _axis("x/cpython/whole", (1000,) * 5)]
    head = [_axis("x/c/whole", (5000,) * 5), _axis("x/cpython/whole", (5000,) * 5)]
    base.append(_axis("x/imre/whole", (300,) * 5))
    head.append(_axis("x/imre/whole", (9000,) * 5))
    verdicts = _verdicts(base, head)
    assert all(rows == [] for rows in verdicts.values())


def test_a_declared_regression_is_declared_and_an_undeclared_one_red() -> None:
    base = [
        _axis("x/cranelift/whole", (1000,) * 5),
        _axis("y/cranelift/whole", (1000,) * 5),
    ]
    head = [
        _axis("x/cranelift/whole", (1200,) * 5),
        _axis("y/cranelift/whole", (1200,) * 5),
    ]
    note = pi.Declaration(
        pi.AxisId.parse("x/cranelift/whole"), "c" * 40, "inline cache"
    )
    result = pi.compare(
        _record("a" * 40, base),
        _record("b" * 40, head),
        {},
        {"x/cranelift/whole": note},
    )
    assert [r["axis"] for r in result["declared"]] == ["x/cranelift/whole"]
    assert result["declared"][0]["reason"] == "inline cache"
    assert [r["axis"] for r in result["regressed"]] == ["y/cranelift/whole"]


def test_trailers_declare_by_axis_and_malformed_ones_are_kept(
    tmp_path: Path, history: tuple[Path, list[str]]
) -> None:
    repo, (c0, c1, c2, c3) = history
    (repo / "f").write_text("declared", encoding="utf-8")
    _git(repo, "add", "f")
    _git(
        repo,
        "commit",
        "-q",
        "-m",
        "slower on purpose\n\nPerf-Regression: x/cranelift/whole bigger frames\n"
        "Perf-Regression: not-an-axis because",
    )
    head = _git(repo, "rev-parse", "HEAD")
    found = pi.declarations(repo, c3, head)
    assert found["x/cranelift/whole"].reason == "bigger frames"
    assert found["x/cranelift/whole"].commit == head
    assert [key for key in found if key.startswith("malformed:")]
    store = pi.RecordStore(tmp_path / "store")
    store.put(_record(c3, [_axis("x/cranelift/whole", (1000,) * 5)]))
    payload = pi.verdict(
        store, repo, _record(head, [_axis("x/cranelift/whole", (1300,) * 5)])
    )
    assert payload["status"] == "green"
    assert [row["axis"] for row in payload["declared"]] == ["x/cranelift/whole"]
    assert payload["malformed_declarations"][0]["trailer"] == "not-an-axis because"


# Each fresh executable pays macOS's first-launch scan: 72.75 s for one new
# binary under load on 2026-11-28 (then 0.00 s), and this test launches seven.
@pytest.mark.slow
def test_c_reference_programs_print_what_cpython_prints(tmp_path: Path) -> None:
    """Each C-bar body computes the loop it stands for (an independent oracle:
    the managed CPython running the Python body)."""
    import shutil

    from tools.perf_primitives import PRIMITIVES, STDLIB_PRIMITIVES

    clang = shutil.which("clang")
    if clang is None:
        pytest.skip("clang is not installed")
    cells = [p for p in (*PRIMITIVES, *STDLIB_PRIMITIVES) if p.c_loop is not None]
    assert {p.name for p in cells} >= {
        "loop",
        "generator_chain",
        "itertools_tee",
        "gc_pressure",
        "descriptor_property",
        "exception_heavy",
        "struct_point",
    }
    for primitive in cells:
        source = tmp_path / f"{primitive.name}.c"
        source.write_text(primitive.c_program(), encoding="utf-8")
        binary = tmp_path / primitive.name
        run_guarded_test_process(
            [clang, "-O2", "-o", str(binary), str(source)], timeout=120, check=True
        )
        program = tmp_path / f"{primitive.name}.py"
        program.write_text(primitive.program(), encoding="utf-8")
        n = str(primitive.iterations // 10)
        c_out = run_guarded_test_process(
            [str(binary), n],
            timeout=600,
            check=True,  # first launch scan
        ).stdout
        py_out = run_guarded_test_process(
            [sys.executable, "-I", str(program), n], timeout=120, check=True
        ).stdout
        assert c_out == py_out, primitive.name


def test_cbar_view_projects_per_iteration_ratios_from_the_record() -> None:
    record = _record(
        "a" * 40,
        [
            _axis("loop/cranelift/per_op", (20.0,) * 5),
            _axis("loop/c/per_op", (0.0,) * 5),
            _axis("loop/cpython/per_op", (90.0,) * 5),
            _axis("struct/cranelift/per_op", (380.0,) * 5),
            _axis("struct/c/per_op", (4.0,) * 5),
            _axis("struct/imre/per_op", (15.0,) * 5),
            _axis("struct/cpython/per_op", (2000.0,) * 5),
            _axis("struct/cranelift/startup", (75e6,) * 5),
            _axis("id/cranelift/per_op", (50.0,) * 5),
        ],
    )
    record["identity"] = {
        **record["identity"],
        "target": "x86_64-apple-darwin",
        "counter": "macos-ri_instructions",
        "host": "macmini",
    }
    record["workloads"] = [
        {"name": "struct", "binary_bytes": {"cranelift": 12_700_000}}
    ]
    markdown, table = pi.render_cbar(record)
    rows = {row["cell"]: row for row in table["rows"]}
    # Only cells with a C reference appear; id has none.
    assert set(rows) == {"loop", "struct"}
    assert rows["struct"]["imre"] == 15.0 and rows["loop"]["imre"] is None
    assert rows["struct"]["cranelift_ratio"] == 95.0
    assert rows["struct"]["llvm"] == "not measured on macmini"
    assert rows["loop"]["cranelift_ratio"] is None  # clang folds the loop
    assert "C folds the loop" in markdown and "95.0x" in markdown
    assert "12,700,000" in markdown


def test_the_trigger_never_waits_and_a_running_worker_serves_it(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    from tools import detached_execution
    from tools.driver_errors import DriverError

    launched: list[Path] = []

    from tools import instruction_signal as sig

    controller = Path(sig.__file__).resolve().parents[1]

    def launch(state: Path, command: Sequence[str], **kwargs: object) -> int:
        launched.append(state)
        assert list(command)[-3:] == ["signal", "--repo", str(tmp_path)]
        assert kwargs["replace"] is True
        # Postsubmit runs with its own checkout's source first on the path;
        # the worker is the controller copy and imports only its own source
        # (every signal run failed import custody on 2026-11-29).
        environment = kwargs["environment"]
        assert isinstance(environment, Mapping)
        assert environment["PYTHONPATH"] == str(controller / "src")
        return 4242

    monkeypatch.setenv("PYTHONPATH", str(tmp_path / "checkout" / "src"))
    monkeypatch.setattr(sig, "store_of", lambda repo: tmp_path / "store")
    monkeypatch.setattr(detached_execution, "launch_detached", launch)
    assert sig.request(tmp_path) == "instruction signal started: pid 4242"
    assert launched == [tmp_path / "store" / sig.SIGNAL_STATE]

    def busy(*args: object, **kwargs: object) -> int:
        raise DriverError("detached-run: the run is still alive")

    monkeypatch.setattr(detached_execution, "launch_detached", busy)
    assert sig.request(tmp_path).startswith("instruction signal already running")


def test_the_postsubmit_trigger_reads_nothing_a_controller_copy_lacks(
    tmp_path: Path,
) -> None:
    """A pinned controller copy holds tools/ and src/, not bench/ (R1's
    postsubmit crashed on bench/corpus/registry.toml). The trigger imports no
    measurement module, opens nothing under bench/, and any failure of the
    request only warns: postsubmit always continues."""
    repo = tmp_path / "repo"
    repo.mkdir()
    _git(repo, "init", "-q", "-b", "main")
    probe = f"""
import sys
from pathlib import Path
bench = str(Path({str(REPO_ROOT)!r}) / "bench")
opened = []
def audit(event, args):
    if event == "open" and isinstance(args[0], str) and args[0].startswith(bench):
        opened.append(args[0])
sys.addaudithook(audit)
from tools import detached_execution, molt_dev_queue
detached_execution.launch_detached = lambda *a, **k: 4242
molt_dev_queue._request_instruction_signal(Path({str(repo)!r}))
from tools import instruction_signal
def broken(repo):
    raise KeyError("registry.toml")
instruction_signal.request = broken
molt_dev_queue._request_instruction_signal(Path({str(repo)!r}))
assert not opened, opened
assert "tools.perf_instructions" not in sys.modules
assert "tools.bench" not in sys.modules
print("trigger-ok")
"""
    result = run_guarded_test_process(
        [sys.executable, "-c", probe], cwd=REPO_ROOT, timeout=120, check=True
    )
    assert "trigger-ok" in result.stdout
    assert "instruction signal started: pid 4242" in result.stdout + result.stderr
    assert "not started: KeyError" in result.stdout + result.stderr


def test_the_instruction_sandbox_is_the_landing_sandbox_sibling(tmp_path: Path) -> None:
    from molt import custody_layout

    common = tmp_path / "repo" / ".git"
    common.mkdir(parents=True)
    landing = tmp_path / "artifact" / "worktrees" / "landing-sandbox-x"
    sandbox = custody_layout.instruction_sandbox_path(common, landing_sandbox=landing)
    assert sandbox.parent == landing.parent
    assert sandbox.name == custody_layout.instruction_sandbox_name(common)
    assert sandbox.name.startswith("instruction-sandbox-")


def test_compile_axes_arm_only_after_two_records() -> None:
    """CPU seconds of a build tree move with load: one record reports the
    axis NEW; two records give a cross-record bound that classifies it."""
    first = _axis("compile_etl_orders/cranelift/cold", (10.0, 10.1, 9.9, 10.0, 10.0))
    second = _axis("compile_etl_orders/cranelift/cold", (10.2, 10.3, 10.1, 10.2, 10.2))
    slower = _axis("compile_etl_orders/cranelift/cold", (14.0,) * 5)
    base, head = _record("a" * 40, [first]), _record("b" * 40, [slower])
    assert pi.compile_bounds([base]) == {}
    unarmed = pi.compare(base, head, pi.compile_bounds([base]))
    assert [r["axis"] for r in unarmed["new"]] == ["compile_etl_orders/cranelift/cold"]
    bounds = pi.compile_bounds([base, _record("c" * 40, [second])])
    # Medians 10.0 and 10.2 around 10.1: 2 x 0.99% rounds up to 0.020.
    assert bounds == {pi.axis_key(first): 0.02}
    armed = pi.compare(base, head, bounds)
    assert [r["axis"] for r in armed["regressed"]] == [
        "compile_etl_orders/cranelift/cold"
    ]


def test_a_smaller_verified_fragment_cannot_count_as_a_compiler_speedup() -> None:
    name = "compile_etl_orders/compiler/frontend"
    before = dict(_axis(name, (100,) * 5), compiler_scope={"lowered": 26})
    after = dict(_axis(name, (40,) * 5), compiler_scope={"lowered": 10})
    base = _record("a" * 40, [before])
    head = _record("b" * 40, [after])
    assert pi.compile_bounds([base, head]) == {}
    verdict = pi.compare(base, head, {pi.axis_key(after): 0.0})
    assert verdict["new"] == [{"axis": name}]


def test_compile_cells_count_runs_after_the_first() -> None:
    """dx_build_timer's receipt: run 1 is kept as `first` (it may rebuild the
    host's shared caches); runs 2..N are the samples (CPU seconds)."""
    receipt = {
        "results": {
            "molt-build-native": {
                "phases": [
                    {
                        "phase": phase,
                        "run": run,
                        "returncode": 0,
                        "elapsed_sec": 10.0 * run,
                        "child_cpu_seconds": (300.0 if run == 1 else 20.0 + run),
                    }
                    for run in range(1, pi.COMPILE_RUNS + 1)
                    for phase in ("cold", "warm", "edit")
                ]
            }
        }
    }
    identity = cast(BenchmarkWorkloadRecord, _workload())
    receipts = {path: receipt for path in pi.CompilePath}
    axes = {
        a["axis"]: a for a in pi.compile_axes("compile_etl_orders", identity, receipts)
    }
    cold = axes["compile_etl_orders/cranelift/cold"]
    assert cold["first"] == {"cpu_s": 300.0, "wall_s": 10.0}
    assert cold["samples"] == [22.0, 23.0, 24.0, 25.0, 26.0]
    assert set(axes) == {
        f"compile_etl_orders/cranelift/{phase}" for phase in ("cold", "warm", "edit")
    } | {f"compile_etl_orders_daemon/cranelift/{phase}" for phase in ("warm", "edit")}
    # The daemon's work is outside the waited tree: its cells are wall time.
    edit = axes["compile_etl_orders_daemon/cranelift/edit"]
    assert edit["unit"] == "wall_s"
    assert edit["samples"] == [20.0, 30.0, 40.0, 50.0, 60.0]


def test_each_repository_has_its_own_instruction_store(tmp_path: Path) -> None:
    """The artifact root is host-wide; the store is keyed by the repository's
    Git common directory, so a test repository never sees main's records."""
    stores = []
    for name in ("one", "two"):
        repo = tmp_path / name
        repo.mkdir()
        _git(repo, "init", "-q", "-b", "main")
        stores.append(pi.store_of(repo))
    assert stores[0] != stores[1]
    assert stores[0].parent == stores[1].parent
    assert pi.store_of(pi.ROOT) not in stores
    with pytest.raises(ValueError, match="not a Git checkout"):
        pi.store_of(tmp_path)


def test_the_base_is_found_off_the_first_parent_chain(tmp_path: Path) -> None:
    """land --fast merges main into a lane and publishes the lane commit, so a
    measured landing can sit off main's first-parent chain."""
    repo = tmp_path / "repo"
    repo.mkdir()
    _git(repo, "init", "-q", "-b", "main")
    _git(repo, "config", "user.email", "t@example.com")
    _git(repo, "config", "user.name", "t")
    (repo / "f").write_text("0", encoding="utf-8")
    _git(repo, "add", "f")
    _git(repo, "commit", "-q", "-m", "root", when=1_800_000_000)
    _git(repo, "switch", "-q", "-c", "lane")
    (repo / "g").write_text("lane", encoding="utf-8")
    _git(repo, "add", "g")
    _git(repo, "commit", "-q", "-m", "lane work", when=1_800_000_100)
    _git(repo, "switch", "-q", "main")
    (repo / "f").write_text("1", encoding="utf-8")
    _git(repo, "commit", "-q", "-am", "measured landing", when=1_800_000_200)
    measured = _git(repo, "rev-parse", "HEAD")
    _git(repo, "switch", "-q", "lane")
    _git(repo, "merge", "-q", "--no-edit", "main", when=1_800_000_300)
    head = _git(repo, "rev-parse", "HEAD")  # the lane commit main fast-forwards to
    assert measured not in _git(repo, "rev-list", "--first-parent", head).split()
    store = pi.RecordStore(tmp_path / "store")
    store.put(_record(measured, [_axis("x/cranelift/whole", (1000,) * 5)]))
    base = store.nearest_measured_ancestor(repo, head, DIGEST)
    assert base is not None and base["commit"] == measured


def test_primitive_programs_live_at_one_checkout_relative_path(tmp_path: Path) -> None:
    """A program's admitted entry must not name a per-run directory, or no
    two records ever compare. The entry is relative to this repository, so the
    program must live in the checkout; the test removes exactly what it
    created, or every session sharing the checkout fails its checkout-state
    guard (2026-11-30)."""
    from tools.bench_evidence import admit_benchmark_workload

    primitive = next(p for p in pi.PRIMITIVES if p.name == "loop")
    programs = pi.ROOT / pi.PROGRAMS_DIR
    created = [
        parent
        for parent in (programs, *programs.parents)
        if parent.is_relative_to(pi.ROOT) and parent != pi.ROOT and not parent.exists()
    ]
    script = programs / "loop.py"
    existed = script.exists()
    programs.mkdir(parents=True, exist_ok=True)
    try:
        script.write_text(primitive.program(), encoding="utf-8")
        with admit_benchmark_workload(
            script, project_root=pi.ROOT, run_args=["1000000"], molt_args=[]
        ) as admitted:
            entry = admitted.record["entry"]
    finally:
        if not existed:
            script.unlink(missing_ok=True)
        for directory in created:
            directory.rmdir()
    assert entry == f"{pi.PROGRAMS_DIR.as_posix()}/loop.py"
