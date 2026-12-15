"""Instructions retired on main's head: measure, store, compare (HF-222, HF-616).

``run`` is the farm cell ``performance.instructions`` (family
``instruction_signal`` in tools/proof_plan.toml). It measures every workload of
one tier, writes a write-once record to the farm store (the benchmark-evidence
custody class), compares the record with the record of the nearest measured
first-parent ancestor and writes a verdict. ``measure`` counts without a store
or a verdict, for lane A/B. ``status`` reads the verdicts trunk_loop collected.
tools/PERF_AUTHORITY.md owns the contract and the instruction driver.

The primitive programs are declared in tools/perf_primitives.py.
"""

from __future__ import annotations

import argparse
import base64
from collections.abc import Callable, Mapping, Sequence
from concurrent.futures import ProcessPoolExecutor
from dataclasses import dataclass
from datetime import UTC, datetime
from enum import StrEnum
import hashlib
import json
import math
import multiprocessing
import os
from pathlib import Path
import re
import shutil
import statistics
import subprocess
import sys
import shlex
import tempfile
import time
from typing import TYPE_CHECKING, Any, Literal, get_args

_REPO_ROOT = Path(__file__).resolve().parents[1]
if str(_REPO_ROOT) not in sys.path:
    sys.path.insert(0, str(_REPO_ROOT))

from tools.import_file import bind_repository_imports  # noqa: E402

bind_repository_imports(__file__)
ROOT = _REPO_ROOT

from tools import bench, harness_memory_guard  # noqa: E402
from tools.bench_evidence import (  # noqa: E402
    AdmittedBenchmarkWorkload,
    BenchmarkWorkloadRecord,
    admit_benchmark_workload,
    workloads_comparable,
)
from tools.bench_metadata import benchmark_reference_contract  # noqa: E402
from tools.bench_suites import (  # noqa: E402
    APPLICATION_BENCHMARKS,
    BENCHMARKS,
    application_run_args,
    molt_args_for_benchmark,
)
from tools.compat.comparison import (  # noqa: E402
    ComparisonMode,
    ExitLaw,
    Outputs,
    compare_outputs,
)
from tools.perf_scoreboard_build_profiles import (  # noqa: E402
    profile_binding_problems,
    profile_selection_for_backend,
)
from tools.perf_scoreboard_measure import _cpython_run_env  # noqa: E402
from tools.perf_primitives import EMPTY, PRIMITIVES, STDLIB_PRIMITIVES, Primitive  # noqa: E402
from tools.instruction_signal import store_of, verdict_headline  # noqa: E402
from tools.resource_pressure import plan_resource_pressure  # noqa: E402
from tools.shard_partition import lpt_shards  # noqa: E402
from tools.safe_run import RunOutcome as GuardOutcome, observed_run_outcome  # noqa: E402
from molt.python_interpreter import (  # noqa: E402
    BENCHMARK_PYTHON_ARGUMENTS,
    PythonInterpreter,
    benchmark_python_environment,
    benchmark_python_metadata,
)
from molt.target_python_policy import DEFAULT_TARGET_PYTHON_SHORT_VERSION  # noqa: E402

if TYPE_CHECKING:
    from tools import cross_run

RECORD_SCHEMA = "molt.instruction-record.v2"
VERDICT_SCHEMA = "molt.perf-verdict.v1"
MIN_REPEATS = 5
# Where primitive programs are written, relative to the checkout (ignored).
PROGRAMS_DIR = Path("proof-receipts/instruction-programs")
CPYTHON_VERSION = (3, 12, 16)
CPYTHON_SELECTOR = ".".join(map(str, CPYTHON_VERSION))
# Molt builds every workload for the CPython it is checked against, except a
# C-bar cell: it measures the loop the hot-code lanes optimize, so it builds
# for the Tier 1 target (V1 is 3.15-first). Its CPython output still checks
# it; the cells print the same values on 3.12 and 3.15.
BUILD_TARGET_PYTHON = f"{CPYTHON_VERSION[0]}.{CPYTHON_VERSION[1]}"
CBAR_TARGET_PYTHON = DEFAULT_TARGET_PYTHON_SHORT_VERSION
# The base is the nearest measured first-parent ancestor inside this window.
BASE_WINDOW = 500
CREEP_DAYS = 7
# RED needs a change beyond max(3 x calibrated bound, 2 x head spread, 1%).
BOUND_FACTOR = 3
SPREAD_FACTOR = 2
THRESHOLD_FLOOR = 0.01
# Step 1 (design section 2): 8 concurrent builds left 8.5 of 24.6 GB free.
MAX_COMPILE_SLOTS = 8
COMPILE_GB_PER_SLOT = 2.0
# The instrument: this file and the tools modules it imports on the
# measurement path, including public build request normalization. Their bytes
# key the run identity (design section 3.3);
# tests/tools/test_perf_instructions.py pins this tuple to the import set.
# tools/molt_dev_queue.py is imported only after the record is written, for
# suspect restoration commands, and cannot change a count.
INSTRUMENT = (
    "tools/perf_instructions.py",
    "tools/import_file.py",
    "tools/bench.py",
    "tools/harness_memory_guard.py",
    "tools/bench_evidence.py",
    "tools/bench_metadata.py",
    "tools/bench_suites.py",
    "tools/compat/comparison.py",
    "tools/perf_scoreboard_build_profiles.py",
    "tools/perf_scoreboard_measure.py",
    "tools/perf_primitives.py",
    "tools/cross_run.py",
    # Run as a subprocess (not imported): it produces the compile axes.
    "tools/dx_build_timer.py",
    "tools/resource_pressure.py",
    "tools/shard_partition.py",
    "tools/safe_run.py",
    "tools/perf_schema.py",
    "src/molt/cli/build_request.py",
    "src/molt/cli/build_request_resolution.py",
    "src/molt/cli/config_resolution.py",
    "src/molt/cli/entrypoint_parser.py",
    "src/molt/cli/build_output_layout.py",
    "src/molt/cli/run_tier.py",
    "src/molt/wasm_optimization.py",
    "src/molt/python_interpreter.py",
    "src/molt/python_environment_location.py",
)
# Tiers (decision 4: an hourly run fits 10 minutes through trunk_loop's real
# path). Measured on molt-gate, 2026-11-10: the path itself costs 287 s
# (probe and retirement 43 s, staging 89 s, provisioning 88 s, collection 67 s)
# and a compiler change rebuilds the runtime crates in 229 s, so a cold hourly
# cell has about 84 s left. The 74-workload set took 875 s end to end cold
# (63696ad10f) and 559 s warm (6678b0d0c3). The primitives (443 s of cold build
# and run work on 8 slots) fit; every core benchmark runs nightly.


class Tier(StrEnum):
    HOURLY = "hourly"  # performance.instructions
    NIGHTLY = "nightly"  # performance.instructions-nightly


class Phase(StrEnum):
    STARTUP = "startup"
    PER_OP = "per_op"
    WHOLE = "whole"
    # Compile latency (HF-222 F2): CPU seconds of the build tree for a fresh
    # application cache, an unchanged rebuild and a one-line edit.
    COLD = "cold"
    WARM = "warm"
    EDIT = "edit"
    FRONTEND = "frontend"


COMPILE_PHASES = frozenset({Phase.COLD, Phase.WARM, Phase.EDIT, Phase.FRONTEND})


# The bench build statuses that are the compiler's own failure: a refused
# program or a crashed compiler. Every other status (infrastructure_error,
# timeout, rss_limit_exceeded, daemon_crash, orphaned_processes_cleaned)
# depends on the host and stops the run instead of becoming an axis verdict.
COMPILER_BUILD_FAILURES = frozenset({"build_failed", "signal_exit"})


class Unmeasured(StrEnum):
    BUILD_FAILED = "build_failed"
    RUN_FAILED = "run_failed"  # after one rerun
    OUTPUT_DIFFERS = "output_differs"
    # CPython could not produce the semantic oracle, for example missing data.
    REFERENCE_FAILED = "reference_failed"


class AxisVerdict(StrEnum):
    SAME = "same"
    IMPROVED = "improved"
    REGRESSED = "regressed"
    LOST = "lost"
    NEW = "new"
    # A regression a suspect commit declared with a Perf-Regression trailer.
    DECLARED = "declared"


class PerfStatus(StrEnum):
    """The verdict a run writes. NOT_MEASURED is the reader's, never written."""

    GREEN = "green"
    RED = "red"
    UNARMED = "unarmed"


class Counter(StrEnum):
    MACOS = "macos-ri_instructions"
    PERF = "linux-perf-instructions:u"
    CALLGRIND = "callgrind-Ir-model"


class Placement(StrEnum):
    """Where counts run: this process's host, or one inventory host that runs
    binaries this host cross-builds (tools/cross_hosts.toml, design 4.1)."""

    LOCAL = "local"
    REMOTE = "remote"


# The Molt code generators a run builds with, and the profile lane of each.
Backend = Literal["cranelift", "llvm"]
BACKEND_LANES: Mapping[Backend, str] = {"cranelift": "native", "llvm": "llvm"}
# Both code generators: the pinned LLVM SDK targets AArch64 and X86 on every
# host, so LLVM cross-builds for a remote host as Cranelift does (HF-988).
DEFAULT_BACKENDS: tuple[Backend, ...] = ("cranelift", "llvm")


class Subject(StrEnum):
    """What an axis counts: a Molt backend, or a reference program."""

    COMPILER = "compiler"
    CRANELIFT = "cranelift"
    LLVM = "llvm"
    IMRE = "imre"
    C = "c"  # clang -O2, the C-bar
    CPYTHON = "cpython"  # the managed CPython the host runs

    @property
    def reference(self) -> bool:
        """Reference axes are recorded and projected, never RED (invariant 8)."""
        return self in (Subject.C, Subject.CPYTHON, Subject.IMRE)


@dataclass(frozen=True)
class ImreToolchain:
    compiler: Path
    runtime: Path

    @classmethod
    def from_paths(cls, paths: Sequence[Path] | None) -> ImreToolchain | None:
        if paths is None:
            return None
        compiler, runtime = paths
        return cls(
            compiler.expanduser().resolve(strict=True),
            runtime.expanduser().resolve(strict=True),
        )

    def identity(self) -> dict[str, str]:
        from molt.toolchain_identity import stable_file_sha256

        return {
            "compiler_sha256": stable_file_sha256(self.compiler, label="Imre compiler"),
            "runtime_sha256": stable_file_sha256(self.runtime, label="Imre runtime"),
        }


@dataclass(frozen=True)
class AxisId:
    """One axis, ``<program>/<subject>/<phase>``, parsed once at each boundary."""

    program: str
    subject: Subject
    phase: Phase

    def wire(self) -> str:
        return f"{self.program}/{self.subject}/{self.phase}"

    @classmethod
    def parse(cls, text: str) -> "AxisId":
        parts = text.split("/")
        if len(parts) != 3 or not parts[0]:
            raise ValueError(f"axis {text!r} is not <program>/<subject>/<phase>")
        return cls(parts[0], Subject(parts[1]), Phase(parts[2]))


# A remote count runs one process at a time on its host (invariant 6); RSS
# above this bound is a program failure, not a count.
REMOTE_RSS_LIMIT_BYTES = 2 * 1024**3
REMOTE_PATH = "/usr/bin:/bin:/usr/sbin:/sbin"
TRAILER = "Perf-Regression"


@dataclass(frozen=True)
class Workload:
    """One program of the registry: a primitive or a core benchmark."""

    name: str
    tier: Tier
    bench: str | None = None  # repository-relative benchmark script
    primitive: Primitive | None = None

    def phases(self) -> tuple[Phase, ...]:
        if self.primitive is None:
            return (Phase.WHOLE,)
        if self.primitive.name == EMPTY.name:
            return (Phase.STARTUP,)
        return (Phase.STARTUP, Phase.PER_OP)

    def arguments(self) -> tuple[int | None, ...]:
        """The N of each run: None runs a benchmark with its declared arguments."""
        if self.primitive is None:
            return (None,)
        if self.primitive.name == EMPTY.name:
            return (0,)
        return (0, self.primitive.iterations)


def workloads(tier: Tier) -> tuple[Workload, ...]:
    """The one registry (design invariant 1)."""
    rows = [Workload(p.name, Tier.HOURLY, primitive=p) for p in (EMPTY, *PRIMITIVES)]
    rows.extend(Workload(p.name, Tier.NIGHTLY, primitive=p) for p in STDLIB_PRIMITIVES)
    # Applications (SQLGlot, html5lib) run through the same admitted
    # invocation as benchmarks, with their declared data and arguments.
    rows.extend(
        Workload(Path(script).stem, Tier.NIGHTLY, bench=script)
        for script in (*BENCHMARKS, *APPLICATION_BENCHMARKS)
    )
    return tuple(row for row in rows if row.tier is tier)


@dataclass(frozen=True)
class Observation:
    instructions: int
    wall_s: float
    stdout: str
    stderr: str


@dataclass(frozen=True)
class Measured:
    observation: Observation


@dataclass(frozen=True)
class ProgramFailed:
    """The measured program, not the instrument, failed: exit, signal or timeout."""

    returncode: int | None
    timed_out: bool
    detail: str


RunOutcome = Measured | ProgramFailed


def parse_count(counter: Counter, text: str) -> int:
    if counter is Counter.MACOS:
        values = re.findall(r"^\s*(\d+)\s+instructions retired\s*$", text, re.M)
    elif counter is Counter.PERF:
        # perf -x ';' --no-big-num: value;unit;event;runtime;percent-running
        values = []
        for line in text.splitlines():
            fields = line.split(";")
            if len(fields) >= 5 and fields[2] == "instructions:u":
                if float(fields[4].strip().rstrip("%")) != 100:
                    raise ValueError(
                        "multiplexed or invalid instruction count is not admissible"
                    )
                values.append(fields[0].strip())
    else:
        events = re.findall(r"^events:\s*(.+)$", text, re.M)
        summaries = re.findall(r"^summary:\s*(.+)$", text, re.M)
        if len(events) != 1 or len(summaries) != 1 or "Ir" not in events[0].split():
            raise ValueError("Callgrind needs one Ir event summary")
        values = [summaries[0].split()[events[0].split().index("Ir")]]
    if len(values) != 1 or not values[0].isdigit() or int(values[0]) <= 0:
        raise ValueError(f"missing, ambiguous or invalid {counter} instruction count")
    return int(values[0])


def select_counter(request: str, host: str | None = None) -> Counter:
    if host is not None:
        # A remote host counts with its own OS's counter; only macOS hosts
        # have a remote plan (design 4.1).
        os_name = _inventory_host(host).os
        if os_name is None or os_name.value != "macos":
            raise ValueError(f"{host}: remote counting needs a macOS host")
        if request not in ("auto", Counter.MACOS.value):
            raise ValueError(f"{host} counts with {Counter.MACOS} only")
        return Counter.MACOS
    if request != "auto":
        chosen = Counter(request)
    elif sys.platform == "darwin":
        chosen = Counter.MACOS
    elif sys.platform == "linux":
        # Select before workload/build launches, never retry a failed measurement
        # with another model. VM PMU/permission absence selects a labelled model.
        paranoid = Path("/proc/sys/kernel/perf_event_paranoid")
        pmus = Path("/sys/bus/event_source/devices")
        exposed = pmus.is_dir() and any(
            p.name == "cpu" or p.name.startswith("armv8_pmuv3") for p in pmus.iterdir()
        )
        permitted = (
            paranoid.is_file()
            and int(paranoid.read_text(encoding="ascii").strip()) <= 2
        )
        chosen = (
            Counter.PERF
            if exposed and permitted and shutil.which("perf")
            else Counter.CALLGRIND
        )
    else:
        raise ValueError(f"no instruction-counter plan for {sys.platform}")
    tool = {
        Counter.MACOS: "/usr/bin/time",
        Counter.PERF: "perf",
        Counter.CALLGRIND: "valgrind",
    }[chosen]
    if not shutil.which(tool):
        raise ValueError(
            f"{chosen} requires {tool}; no counter substitution is allowed"
        )
    if chosen is Counter.MACOS and sys.platform != "darwin":
        raise ValueError("ri_instructions requires macOS")
    if chosen is not Counter.MACOS and sys.platform != "linux":
        raise ValueError("perf/Callgrind plans require Linux")
    return chosen


def _instruction_run(
    command: Sequence[str],
    *,
    timeout: float,
    cwd: Path | None = None,
    env: Mapping[str, str] | None = None,
    stdin: str | None = None,
) -> GuardOutcome:
    """A short process may exit between RSS samples. All guard limits still apply."""
    result = harness_memory_guard.guarded_completed_process(
        list(command),
        prefix="MOLT_BENCH",
        env=env,
        cwd=cwd or ROOT,
        input=stdin,
        timeout=timeout,
        text=stdin is not None,
        errors="surrogateescape",
    )
    return observed_run_outcome(
        result, captured_stderr=result.child_stderr, require_peak_rss=False
    )


def observe(
    counter: Counter,
    command: list[str],
    prefix: Path,
    env: Mapping[str, str],
    timeout: float,
    *,
    cwd: Path | None = None,
    stdin: str | None = None,
) -> RunOutcome:
    """Count one process.

    The measured program's exit status, signal, timeout or memory violation is
    a ProgramFailed, never an exception. A missing or ambiguous count, a guard
    infrastructure failure or orphaned process groups raise: the instrument
    failed (design invariant 5).
    """
    report = prefix.with_suffix(".counter.txt")
    if report.exists():
        raise ValueError(f"measurement output already exists: {report}")
    if counter is Counter.MACOS:
        argv = ["/usr/bin/time", "-l", "-o", str(report), *command]
    elif counter is Counter.PERF:
        argv = [
            "perf",
            "stat",
            "--no-big-num",
            "-x",
            ";",
            "-e",
            "instructions:u",
            "-o",
            str(report),
            "--",
            *command,
        ]
    else:
        argv = [
            "valgrind",
            "--tool=callgrind",
            "--collect-atstart=yes",
            f"--callgrind-out-file={report}",
            f"--log-file={prefix.with_suffix('.tool.txt')}",
            *command,
        ]
    completion = _instruction_run(argv, env=env, cwd=cwd, timeout=timeout, stdin=stdin)
    if completion.status in ("timeout", "oom", "nonzero"):
        timed_out = completion.status == "timeout"
        return ProgramFailed(
            None if timed_out else completion.exit_code,
            timed_out,
            f"rc={completion.exit_code} timed_out={timed_out} "
            f"memory={completion.status == 'oom'}: "
            + (completion.stderr or "")[-1000:],
        )
    output = completion.successful_output()
    if not completion.ok or output is None or completion.elapsed_s is None:
        raise RuntimeError(
            f"instruction measurement infrastructure failed: {argv!r}; "
            f"{completion.status}: {completion.stderr_tail or ''}"
        )
    count = parse_count(counter, report.read_text(encoding="utf-8"))
    return Measured(Observation(count, completion.elapsed_s, *output))


@dataclass(frozen=True)
class Staged:
    """A local file the runner places on its host; argv names it by this."""

    path: Path


Argv = Sequence[str | Staged]


class LocalRunner:
    """Counts processes on this host (farm cells, lane A/B)."""

    placement = Placement.LOCAL

    def __init__(self, counter: Counter, scratch: Path, env: Mapping[str, str]):
        self.counter = counter
        self.scratch = scratch
        self.env = dict(env)
        self._serial = 0

    def stage(self, files: Sequence[Path]) -> None:
        """Local files need no placement."""

    def count(
        self,
        argv: Argv,
        *,
        launches: int,
        timeout: float,
        cwd: Path | None = None,
        env: Mapping[str, str] | None = None,
    ) -> list[RunOutcome]:
        """One unrecorded launch, then `launches` counted ones (design 4.4)."""
        command = [str(a.path) if isinstance(a, Staged) else a for a in argv]
        outcomes: list[RunOutcome] = []
        for index in range(launches + 1):
            self._serial += 1
            outcome = observe(
                self.counter,
                command,
                self.scratch / f"count-{self._serial}",
                self.env if env is None else env,
                timeout,
                cwd=cwd,
            )
            if index:
                outcomes.append(outcome)
        return outcomes

    def close(self) -> None:
        pass


def _remote_count_script(command: Sequence[str], launches: int) -> str:
    """Count `launches + 1` runs of one command; the first is not reported.

    Each reported launch prints one line: ``LAUNCH <rc> <report> <stdout>
    <stderr>`` with the three files base64 encoded, so program bytes and
    counter text cross the transport unchanged.
    """
    quoted = " ".join(shlex.quote(word) for word in command)
    encode = "base64 < {0} | tr -d '\\n'"
    return (
        "set -u\n"
        f"for k in $(seq 0 {launches}); do\n"
        f'  env -i HOME="$HOME" PATH={REMOTE_PATH} LC_ALL=C PYTHONHASHSEED=0 '
        f"/usr/bin/time -l -o rep.txt {quoted} > out.txt 2> err.txt\n"
        "  rc=$?\n"
        '  if [ "$k" -gt 0 ]; then\n'
        '    printf "LAUNCH %s " "$rc"; '
        + encode.format("rep.txt")
        + '; printf " "; '
        + encode.format("out.txt")
        + '; printf " "; '
        + encode.format("err.txt")
        + '; printf "\\n"\n'
        "  fi\n"
        "  rm -f rep.txt out.txt err.txt\n"
        "done\n"
    )


def parse_remote_launches(counter: Counter, text: str) -> list[RunOutcome]:
    """Outcomes of `_remote_count_script`'s report lines, in launch order."""
    outcomes: list[RunOutcome] = []
    for line in text.splitlines():
        if not line.startswith("LAUNCH "):
            continue
        fields = line.split(" ")
        if len(fields) != 5:
            raise RuntimeError(f"malformed remote count line: {line[:200]!r}")
        rc = int(fields[1])
        report, stdout, stderr = (
            base64.b64decode(field).decode("utf-8", "surrogateescape")
            for field in fields[2:]
        )
        rss = re.search(r"^\s*(\d+)\s+maximum resident set size\s*$", report, re.M)
        wall = re.search(r"^\s*([\d.]+)\s+real\b", report, re.M)
        if rss is None or wall is None:
            raise RuntimeError(
                f"remote counter report is incomplete: {report[-500:]!r}"
            )
        if rc != 0 or int(rss.group(1)) > REMOTE_RSS_LIMIT_BYTES:
            outcomes.append(
                ProgramFailed(
                    rc,
                    False,
                    f"rc={rc} rss={rss.group(1)}: {stderr[-1000:]}",
                )
            )
            continue
        outcomes.append(
            Measured(
                Observation(
                    parse_count(counter, report), float(wall.group(1)), stdout, stderr
                )
            )
        )
    return outcomes


class RemoteRunner:
    """Counts processes on one inventory host over its SSH transport.

    Binaries and programs are staged once into the transport's owned child
    directory. One counted process runs on the host at a time, across every
    run, worker and checkout (invariant 6): the host's own `lockf` on one lock
    file in its staging parent serializes them, so a second signal, a lane
    A/B or another family's run never counts concurrently.
    """

    placement = Placement.REMOTE

    def __init__(self, counter: Counter, host_name: str):
        from tools import cross_run

        hosts = {h.name: h for h in cross_run.parse_inventory(INVENTORY)}
        if host_name not in hosts:
            raise ValueError(f"{host_name} is not in {INVENTORY}")
        self.host = hosts[host_name]
        if self.host.transport != "ssh" or self.host.os is None:
            raise ValueError(f"{host_name} is not an SSH host with a declared OS")
        self.counter = counter
        self.transport = cross_run.SSHTransport(self.host)
        self.transport.prepare()
        self._staged: dict[Path, str] = {}

    def stage(self, files: Sequence[Path]) -> None:
        fresh = [f for f in files if f not in self._staged]
        names = [f.name for f in fresh]
        if len(set(names)) != len(names) or set(names) & set(self._staged.values()):
            raise ValueError(f"staged file names collide: {names}")
        self.transport.push(fresh)
        self._staged.update({f: f.name for f in fresh})

    def count(
        self,
        argv: Argv,
        *,
        launches: int,
        timeout: float,
        cwd: Path | None = None,
        env: Mapping[str, str] | None = None,
    ) -> list[RunOutcome]:
        command = [
            self.transport.remote_path(self._staged[a.path])
            if isinstance(a, Staged)
            else a
            for a in argv
        ]
        script = (
            f"cd {shlex.quote(self.transport.execution_dir)}\n"
            + _remote_count_script(command, launches)
        )
        budget = int(timeout * (launches + 1)) + 30
        lock = self.host.remote_dir.rstrip("/") + "/count.lock"
        # macOS lockf(1): wait up to the budget for the host lock, then run.
        rc, stdout, stderr = self.transport.run(
            ["/usr/bin/lockf", "-k", "-t", str(budget), lock, "sh", "-c", script],
            timeout=2 * budget,
        )
        if rc != 0:
            raise RuntimeError(
                f"{self.host.name}: remote count failed: {stderr[-1000:]}"
            )
        outcomes = parse_remote_launches(self.counter, stdout)
        if len(outcomes) != launches:
            raise RuntimeError(
                f"{self.host.name}: expected {launches} counts, got {len(outcomes)}"
            )
        return outcomes

    def shell(self, script: str) -> str:
        return self.transport.shell_command(script, timeout=120)

    def close(self) -> None:
        self.transport.cleanup()


Runner = LocalRunner | RemoteRunner
INVENTORY = ROOT / "tools" / "cross_hosts.toml"


def run_identity(
    counter: Counter,
    tier: Tier,
    *,
    host: str | None = None,
    backends: Sequence[Backend] = DEFAULT_BACKENDS,
    imre: ImreToolchain | None = None,
    programs: Sequence[str] | None = None,
) -> dict[str, Any]:
    """What makes two records comparable (design section 3.3).

    The instrument's bytes, the target, the placement and host, the counter,
    the selected profiles of each backend and the tier. Not the methodology
    version: its bumps were compiler and runtime landings, which are what the
    check compares. Reference programs (C, CPython) are never RED, so their
    toolchains are recorded in the record, not the identity.
    """
    from molt.native_target import resolve_native_target_spec

    if not backends or len(set(backends)) != len(backends):
        raise ValueError(f"backends must be distinct and non-empty: {backends}")
    return {
        "instrument": {
            path: hashlib.sha256((ROOT / path).read_bytes()).hexdigest()
            for path in INSTRUMENT
        },
        "target": (
            resolve_native_target_spec(None).triple
            if host is None
            else _inventory_host(host).target
        ),
        "placement": (Placement.LOCAL if host is None else Placement.REMOTE).value,
        "host": host,
        "counter": counter.value,
        "backends": list(backends),
        "selected_profiles": [
            profile_selection_for_backend(
                BACKEND_LANES[b], "release-output"
            ).as_record()
            for b in backends
        ],
        "tier": tier.value,
        "reference": _reference_protocol(),
        **({"imre": imre.identity()} if imre is not None else {}),
        **({"programs": sorted(set(programs))} if programs else {}),
    }


def _inventory_host(name: str) -> "cross_run.Host":
    from tools import cross_run

    hosts = {h.name: h for h in cross_run.parse_inventory(INVENTORY)}
    if name not in hosts:
        raise ValueError(f"{name} is not in {INVENTORY}")
    return hosts[name]


def _reference_protocol() -> dict[str, object]:
    from molt.python_interpreter import (
        BENCHMARK_PYTHON_ARGUMENTS,
        BENCHMARK_PYTHON_LAUNCH_POLICY,
    )

    return {
        "release": CPYTHON_SELECTOR,
        "arguments": list(BENCHMARK_PYTHON_ARGUMENTS),
        "launch_policy": BENCHMARK_PYTHON_LAUNCH_POLICY,
    }


def identity_digest(identity: Mapping[str, Any]) -> str:
    return hashlib.sha256(
        json.dumps(identity, sort_keys=True, separators=(",", ":")).encode()
    ).hexdigest()


def relative_spread(samples: Sequence[float]) -> float:
    """The largest relative deviation of a sample from the median."""
    if len(samples) < MIN_REPEATS:
        raise ValueError(f"need at least {MIN_REPEATS} samples to measure noise")
    if any(
        isinstance(s, bool) or not isinstance(s, (int, float)) or not math.isfinite(s)
        for s in samples
    ):
        raise ValueError("samples must be finite numbers")
    middle = statistics.median(samples)
    if middle <= 0:
        raise ValueError("an instruction axis must have a positive median")
    return max(abs(s / middle - 1) for s in samples)


def calibrated_bound(samples: Sequence[float]) -> float:
    """2 x the relative spread, rounded up to 0.001; zero is exact.

    The spread is rounded to 1e-9 first, so float noise in an exact ratio
    (104 / 100 - 1) never rounds a bound up by a whole step.
    """
    return math.ceil(round(2 * relative_spread(samples) * 1000, 6)) / 1000


def axis_key(axis: Mapping[str, Any]) -> str:
    """The axis wire name with its admitted workload identity."""
    return json.dumps(
        {
            "axis": axis["axis"],
            "workload": axis["workload"],
            **({"scope": axis["compiler_scope"]} if "compiler_scope" in axis else {}),
        },
        sort_keys=True,
        separators=(",", ":"),
    )


@dataclass(frozen=True)
class Declaration:
    """A suspect commit's `Perf-Regression: <axis> <reason>` trailer."""

    axis: AxisId
    commit: str
    reason: str


def declarations(repo: Path, base: str, head: str) -> dict[str, Declaration]:
    """The Perf-Regression trailers of every commit in base..head, by axis.

    A trailer whose axis does not parse declares nothing; the verdict lists it
    under `malformed_declarations` so the author sees it.
    """
    text = _git(
        repo,
        "log",
        "--format=%H%x00%(trailers:key=" + TRAILER + ",valueonly,separator=%x1f)%x1e",
        f"{base}..{head}",
    )
    found: dict[str, Declaration] = {}
    for chunk in text.split("\x1e"):
        commit, _, values = chunk.strip().partition("\x00")
        for value in filter(None, (v.strip() for v in values.split("\x1f"))):
            axis, _, reason = value.partition(" ")
            try:
                parsed = AxisId.parse(axis)
            except ValueError:
                found.setdefault(
                    f"malformed:{commit}:{value}",
                    Declaration(
                        AxisId("malformed", Subject.C, Phase.WHOLE), commit, value
                    ),
                )
                continue
            found[parsed.wire()] = Declaration(parsed, commit, reason.strip())
    return found


def compare(
    base: Mapping[str, Any],
    head: Mapping[str, Any],
    bounds: Mapping[str, float],
    declared: Mapping[str, Declaration] | None = None,
    base_commits: Mapping[str, str] | None = None,
) -> dict[str, list[dict[str, Any]]]:
    """Classify every head axis against the base (design section 3.4).

    Each compared row names `base_commit`, the commit its base value came from
    (`base_commits`, else the base record's commit).

    Requires equal run identities. An axis compares only when its admitted
    workload identities are comparable; otherwise, or when the base did not
    measure it, it is NEW. A measured base axis that the head could not
    measure is LOST. A head axis whose CPython reference failed is skipped
    (verdict lists it as unmeasured); `RecordStore.comparison_base` keeps such
    a base axis comparable. Reference axes (C, CPython) are never classified
    (invariant 8). A regression a suspect declared is DECLARED, not REGRESSED.
    """
    declared = declared or {}
    _validate_record(base)
    _validate_record(head)
    if base["identity_digest"] != head["identity_digest"]:
        raise ValueError("records of different run identities never compare")
    prior = {axis["axis"]: axis for axis in base["axes"]}
    result: dict[str, list[dict[str, Any]]] = {kind.value: [] for kind in AxisVerdict}
    for axis in head["axes"]:
        name = axis["axis"]
        parsed = AxisId.parse(name)
        if parsed.subject.reference:
            continue
        if axis.get("unmeasured") == Unmeasured.REFERENCE_FAILED:
            # A missing oracle directs diagnosis; it is no compiler fault.
            # The verdict lists the axis once, as unmeasured, and counts it.
            continue
        if parsed.phase in COMPILE_PHASES and axis_key(axis) not in bounds:
            # Not armed until two records measured it (compile_bounds).
            result[AxisVerdict.NEW].append({"axis": name})
            continue
        before = prior.get(name)
        if (
            before is None
            or "samples" not in before
            or before.get("compiler_scope") != axis.get("compiler_scope")
            or not workloads_comparable(before["workload"], axis["workload"])
        ):
            result[AxisVerdict.NEW].append({"axis": name})
            continue
        base_commit = (base_commits or {}).get(name, base["commit"])
        if "samples" not in axis:
            result[AxisVerdict.LOST].append(
                {
                    "axis": name,
                    "base_commit": base_commit,
                    "reason": axis["unmeasured"],
                    "detail": axis.get("detail", ""),
                }
            )
            continue
        old = statistics.median(before["samples"])
        new = statistics.median(axis["samples"])
        if old <= 0:
            raise ValueError(f"{name}: base median must be positive")
        threshold = max(
            BOUND_FACTOR * bounds.get(axis_key(axis), 0.0),
            SPREAD_FACTOR * relative_spread(axis["samples"]),
            THRESHOLD_FLOOR,
        )
        row = {
            "axis": name,
            "base_commit": base_commit,
            "base": old,
            "head": new,
            "change": new / old - 1,
            "threshold": threshold,
        }
        if new > old * (1 + threshold) and name in declared:
            note = declared[name]
            result[AxisVerdict.DECLARED].append(
                {**row, "commit": note.commit, "reason": note.reason}
            )
        elif new > old * (1 + threshold):
            result[AxisVerdict.REGRESSED].append(row)
        elif new < old * (1 - threshold):
            result[AxisVerdict.IMPROVED].append(row)
        else:
            result[AxisVerdict.SAME].append(row)
    return result


def _git_process(
    repo: Path, argv: Sequence[str], *, check: bool = True
) -> subprocess.CompletedProcess[str]:
    """One bounded Git metadata read: the process-guard probe, not a nested
    memory guard (a nested guard's custody failed a farm run on 2026-11-10)."""
    from molt.process_guard import run_completed_command

    return run_completed_command(
        ["git", "-C", str(repo), *argv],
        memory_guard_prefix=None,
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="strict",
        timeout=120,
        check=check,
    )


def _git(repo: Path, *argv: str) -> str:
    return (_git_process(repo, argv).stdout or "").strip()


def _validate_record(
    record: object,
    *,
    commit: str | None = None,
    digest: str | None = None,
) -> None:
    from tools.perf_schema import benchmark_python_metadata_problems

    if not isinstance(record, Mapping) or record.get("schema") != RECORD_SCHEMA:
        raise ValueError("stored instruction record has no current protocol")
    identity = record.get("identity")
    if (
        not isinstance(identity, Mapping)
        or identity.get("reference") != _reference_protocol()
    ):
        raise ValueError("stored instruction record reference protocol is invalid")
    if record.get("identity_digest") != identity_digest(identity):
        raise ValueError("stored instruction record identity digest is inconsistent")
    if (commit is not None and record.get("commit") != commit) or (
        digest is not None and record.get("identity_digest") != digest
    ):
        raise ValueError("stored instruction record does not bind its key")
    oracle = record.get("cpython_oracle")
    problems = benchmark_python_metadata_problems(oracle)
    if (
        problems
        or not isinstance(oracle, Mapping)
        or oracle.get("version") != CPYTHON_SELECTOR
    ):
        raise ValueError(
            "stored instruction reference is unqualified: " + "; ".join(problems)
        )


@dataclass(frozen=True)
class Base:
    """A comparison base: the nearest record, and per axis the commit whose
    measurement it holds (an older one where the record's reference failed)."""

    record: dict[str, Any]
    commits: Mapping[str, str]


def _ancestors(repo: Path, head: str, window: int = BASE_WINDOW) -> list[str]:
    """Head's ancestors, nearest first, excluding head, within the window."""
    return _git(repo, "rev-list", f"--max-count={window + 1}", head).split()[1:]


def _creep_ancestors(repo: Path, head: str, days: int = CREEP_DAYS) -> list[str]:
    """Head's ancestors from `days` before its commit time, nearest first."""
    stamp = int(_git(repo, "show", "-s", "--format=%ct", head)) - days * 86400
    return _git(
        repo, "rev-list", f"--until={stamp}", f"--max-count={BASE_WINDOW}", head
    ).split()


class RecordStore:
    """The farm store, the one authority: write-once records by (commit, identity)."""

    def __init__(self, root: Path) -> None:
        self.root = root
        self.records = root / "records"
        self.verdicts = root / "verdicts"
        self.views = root / "cbar"

    def put_verdict(self, payload: Mapping[str, Any]) -> Path:
        """The newest verdict of (commit, identity); a rerun replaces it."""
        from molt.file_publication import atomic_write_bytes

        path = self.path(payload["commit"], payload["identity_digest"])
        target = self.verdicts / path.name
        target.parent.mkdir(parents=True, exist_ok=True)
        atomic_write_bytes(target, _json_bytes(payload))
        return target

    def put_cbar(self, digest: str, markdown: str, table: Mapping[str, Any]) -> None:
        """The C-bar view of the identity's newest record (a projection)."""
        from molt.file_publication import atomic_write_bytes

        self.path("0" * 40, digest)
        self.views.mkdir(parents=True, exist_ok=True)
        atomic_write_bytes(self.views / f"{digest}.md", markdown.encode())
        atomic_write_bytes(self.views / f"{digest}.json", _json_bytes(table))

    def path(self, commit: str, digest: str) -> Path:
        if not re.fullmatch(r"[0-9a-f]{40}", commit) or not re.fullmatch(
            r"[0-9a-f]{64}", digest
        ):
            raise ValueError("records are keyed by a full commit and identity digest")
        return self.records / f"{commit}.{digest}.json"

    def get(self, commit: str, digest: str) -> dict[str, Any] | None:
        path = self.path(commit, digest)
        if not path.is_file():
            return None
        record = json.loads(path.read_text(encoding="utf-8"))
        _validate_record(record, commit=commit, digest=digest)
        return record

    def put(self, record: Mapping[str, Any]) -> Path:
        """Write once (design invariant 7). Raises FileExistsError on a second write."""
        from molt.file_publication import atomic_write_bytes

        path = self.path(record["commit"], record["identity_digest"])
        _validate_record(record)
        path.parent.mkdir(parents=True, exist_ok=True)
        atomic_write_bytes(path, _json_bytes(record), exclusive=True)
        return path

    def of_identity(self, digest: str) -> list[dict[str, Any]]:
        self.path("0" * 40, digest)
        records = []
        for path in sorted(self.records.glob(f"*.{digest}.json")):
            commit = path.name.split(".", 1)[0]
            record = self.get(commit, digest)
            assert record is not None
            records.append(record)
        return sorted(records, key=lambda record: record["recorded_at"])

    def nearest_measured_ancestor(
        self, repo: Path, head: str, digest: str, *, window: int = BASE_WINDOW
    ) -> dict[str, Any] | None:
        """The newest ancestor of head, excluding head, with a record.

        Every ancestor, not only first parents: `land --fast` merges main into
        the lane and publishes the lane commit, so main's first-parent chain
        follows lane history and skips earlier landings (a measured c810510a5
        was 8 commits behind bffc381541 yet off its first-parent chain).
        """
        base = self.comparison_base(_ancestors(repo, head, window), digest)
        return None if base is None else base.record

    def comparison_base(self, commits: Sequence[str], digest: str) -> Base | None:
        """The first record in `commits` (nearest first). Each axis its CPython
        reference left unmeasured comes from the next record in `commits` that
        measured it, so a failed oracle never resets a base; the walk stays
        inside `commits`, which bounds it to the caller's window. A record that
        left the axis unmeasured for another reason (a build or run failure) is
        passed over too, so the base is the last record that measured it.
        """
        for index, commit in enumerate(commits):
            record = self.get(commit, digest)
            if record is None:
                continue
            axes = {axis["axis"]: axis for axis in record["axes"]}
            origins = dict.fromkeys(axes, commit)
            gaps = {
                name
                for name, axis in axes.items()
                if axis.get("unmeasured") == Unmeasured.REFERENCE_FAILED
            }
            for older_commit in commits[index + 1 :]:
                if not gaps:
                    break
                older = self.get(older_commit, digest)
                for axis in older["axes"] if older is not None else ():
                    if axis["axis"] in gaps and "samples" in axis:
                        axes[axis["axis"]] = axis
                        origins[axis["axis"]] = older_commit
                        gaps.discard(axis["axis"])
            return Base({**record, "axes": list(axes.values())}, origins)
        return None

    def first_bounds(self, digest: str) -> dict[str, float]:
        """Each axis's bound comes from the first record that measured its key."""
        bounds: dict[str, float] = {}
        for record in self.of_identity(digest):
            for axis in record["axes"]:
                parsed = AxisId.parse(axis["axis"])
                if (
                    "samples" in axis
                    and not parsed.subject.reference
                    and parsed.phase not in COMPILE_PHASES
                ):
                    bounds.setdefault(axis_key(axis), calibrated_bound(axis["samples"]))
        return bounds


def compile_bounds(records: Sequence[Mapping[str, Any]]) -> dict[str, float]:
    """Bounds of compile-latency axes measured by at least two records.

    CPU seconds of a build tree move with host load, so an axis arms only
    when two records give a cross-record spread: 2 x the largest relative
    deviation of a record's median from the median of medians, rounded up to
    0.001. An axis with fewer records has no bound and is reported NEW.
    """
    medians: dict[str, list[float]] = {}
    for record in records:
        for axis in record["axes"]:
            if "samples" in axis and AxisId.parse(axis["axis"]).phase in COMPILE_PHASES:
                medians.setdefault(axis_key(axis), []).append(
                    statistics.median(axis["samples"])
                )
    bounds = {}
    for key, values in medians.items():
        if len(values) >= 2:
            middle = statistics.median(values)
            spread = max(abs(v / middle - 1) for v in values)
            bounds[key] = math.ceil(round(2 * spread * 1000, 6)) / 1000
    return bounds


def default_store() -> Path:
    return store_of(ROOT)


def _json_bytes(value: object) -> bytes:
    return (json.dumps(value, indent=1, sort_keys=True) + "\n").encode()


class _Git:
    """The `git._run` shape that molt_dev_queue._postsubmit_reverts reads."""

    def __init__(self, repo: Path) -> None:
        self.repo = repo

    def _run(
        self, argv: list[str], check: bool = True
    ) -> subprocess.CompletedProcess[str]:
        return _git_process(self.repo, argv, check=check)


def verdict(store: RecordStore, repo: Path, head: Mapping[str, Any]) -> dict[str, Any]:
    """The verdict of one record against the nearest measured ancestor.

    The base is per axis (`comparison_base`): each row names the commit its
    base value came from, and a RED row implicates the commits after that one.
    A head that measured no axis is unarmed, never green.
    """
    digest = head["identity_digest"]
    base = store.comparison_base(_ancestors(repo, head["commit"]), digest)
    prior = [r for r in store.of_identity(digest) if r["commit"] != head["commit"]]
    bounds = {**store.first_bounds(digest), **compile_bounds(prior)}
    unmeasured = [
        {"axis": a["axis"], "reason": a["unmeasured"], "detail": a.get("detail", "")}
        for a in head["axes"]
        if "samples" not in a
    ]
    # A compiler failure is a measurement (LOST, RED); only a failed oracle is not.
    measured = any(
        not AxisId.parse(a["axis"]).subject.reference
        and a.get("unmeasured") != Unmeasured.REFERENCE_FAILED
        for a in head["axes"]
    )
    payload: dict[str, Any] = {
        "schema": VERDICT_SCHEMA,
        "commit": head["commit"],
        "identity_digest": digest,
        "tier": head["identity"]["tier"],
        "status": PerfStatus.UNARMED.value,
        "base": None,
        **{kind.value: [] for kind in AxisVerdict if kind is not AxisVerdict.SAME},
        "unmeasured": unmeasured,
        "suspects": [],
        "revert_commands": [],
        "creep": None,
        "malformed_declarations": [],
    }
    if base is not None and measured:
        notes = {
            origin: declarations(repo, origin, head["commit"])
            for origin in dict.fromkeys(base.commits.values())
        }
        declared = {
            axis: notes[origin][axis]
            for axis, origin in base.commits.items()
            if axis in notes[origin]
        }
        malformed = {
            key: note
            for found in notes.values()
            for key, note in found.items()
            if key.startswith("malformed:")
        }
        payload["malformed_declarations"] = [
            {"commit": note.commit, "trailer": note.reason}
            for note in malformed.values()
        ]
        comparison = compare(base.record, head, bounds, declared, base.commits)
        red_rows = comparison[AxisVerdict.REGRESSED] + comparison[AxisVerdict.LOST]
        payload.update(
            {
                kind: rows
                for kind, rows in comparison.items()
                if kind != AxisVerdict.SAME
            }
        )
        payload["base"] = base.record["commit"]
        payload["status"] = (PerfStatus.RED if red_rows else PerfStatus.GREEN).value
        if red_rows:
            # Only a RED verdict implicates commits, as postsubmit does: those
            # after each RED row's own base commit, the widest range first.
            from tools.molt_dev_queue import _postsubmit_reverts

            # Main is linear, so the ranges nest: the widest lists them newest first.
            ranges = sorted(
                (
                    _postsubmit_reverts(_Git(repo), head["commit"], origin)
                    for origin in dict.fromkeys(row["base_commit"] for row in red_rows)
                ),
                key=lambda found: len(found[0]),
                reverse=True,
            )
            payload["suspects"] = list(
                dict.fromkeys(c for suspects, _ in ranges for c in suspects)
            )
            payload["revert_commands"] = list(
                dict.fromkeys(c for _, reverts in ranges for c in reverts)
            )
    creep = store.comparison_base(_creep_ancestors(repo, head["commit"]), digest)
    if creep is not None and creep.record["commit"] != head["commit"]:
        comparison = compare(creep.record, head, bounds, base_commits=creep.commits)
        payload["creep"] = {
            "base": creep.record["commit"],
            "regressed": comparison[AxisVerdict.REGRESSED],
            "improved": comparison[AxisVerdict.IMPROVED],
        }
    return payload


# --- measurement -------------------------------------------------------------


def _resolve_cpython(env: Mapping[str, str]) -> PythonInterpreter:
    from molt.python_environment_identity import PythonIdentityVerifier
    from molt.python_interpreter import (
        PythonInterpreterRequest,
        resolve_benchmark_python,
    )

    with PythonIdentityVerifier() as verifier:
        interpreter = resolve_benchmark_python(
            request=PythonInterpreterRequest(*CPYTHON_VERSION),
            verifier=verifier,
            env=dict(env),
            cwd=ROOT,
        )
    return interpreter


def _run_env() -> dict[str, str]:
    env = dict(_cpython_run_env())
    env.update(PYTHONHASHSEED="0", LC_ALL="C")
    return env


def _reference(
    workload: Workload,
    admitted: AdmittedBenchmarkWorkload,
    cpython: str,
    n: int | None,
    env: Mapping[str, str],
    timeout: float,
) -> Outputs | CountFailure:
    """Declared semantic oracle; its count is not taken (design invariant 8).

    A CPython failure is evidence about the workload's inputs, not about the
    compiler: the workload's axes go unmeasured and the run continues.
    """
    contract = benchmark_reference_contract(str(admitted.script))
    if not contract.external_baselines:
        if contract.expected_stdout is None:
            raise RuntimeError(f"{workload.name}: intrinsic output oracle is absent")
        return Outputs(contract.expected_stdout, "", 0)
    from molt.python_interpreter import BENCHMARK_PYTHON_ARGUMENTS

    invocation = admitted.reference_invocation(
        [cpython, *BENCHMARK_PYTHON_ARGUMENTS],
        env,
        run_args=None if n is None else (str(n),),
    )
    outcome = _instruction_run(
        invocation.command,
        env=invocation.environment,
        cwd=invocation.cwd,
        timeout=timeout,
    )
    if outcome.status == "nonzero":
        return CountFailure(
            Unmeasured.REFERENCE_FAILED,
            f"exit_code={outcome.exit_code}: {outcome.stderr or ''}",
        )
    if not outcome.ok:
        # A guard, timeout or memory stop is host evidence (invariant 5).
        raise RuntimeError(
            f"{workload.name}: CPython reference stopped: "
            f"{outcome.status}, exit_code={outcome.exit_code}"
        )
    return Outputs(outcome.stdout or "", outcome.stderr or "", 0)


def primitive_build_env(
    base: Mapping[str, str], lane_env: Mapping[str, str], program_dir: Path
) -> dict[str, str]:
    """The build environment of one primitive program.

    The program's own directory is its project. Otherwise the build adopts the
    nearest enclosing project (a checkout holding ``--out-dir``) and compiles
    the primitive against that project's sources and environment.
    """
    env = dict(base, PYTHONHASHSEED="0", MOLT_KEEP_SYMBOLS="1")
    env.update(lane_env)
    env["MOLT_PROJECT_ROOT"] = str(program_dir)
    return env


def workload_inputs(
    workload: Workload, programs: Path
) -> tuple[Path, list[str], list[str]]:
    """The script, run arguments and build arguments a workload is admitted with.

    Every workload is admitted against the repository root, so its entry is
    the repository-relative path; a primitive's program lives in `programs`.
    """
    if workload.primitive is not None:
        return (
            programs / f"{workload.name}.py",
            [str(workload.primitive.iterations)],
            (
                ["--python-version", CBAR_TARGET_PYTHON]
                if workload.primitive.c_loop is not None
                else []
            ),
        )
    assert workload.bench is not None
    script = ROOT / workload.bench
    return script, application_run_args(script), molt_args_for_benchmark(script)


def _phase_values(
    workload: Workload, samples: Mapping[int | None, list[int]]
) -> dict[Phase, list[float]]:
    """Startup and per-op slope (primitives) or whole counts (benchmarks)."""
    if workload.primitive is None:
        return {Phase.WHOLE: [float(v) for v in samples[None]]}
    values: dict[Phase, list[float]] = {Phase.STARTUP: [float(v) for v in samples[0]]}
    if Phase.PER_OP in workload.phases():
        n = workload.primitive.iterations
        operations = workload.primitive.operations()
        values[Phase.PER_OP] = [
            (high - low) / operations
            for low, high in zip(samples[0], samples[n], strict=True)
        ]
    return values


@dataclass(frozen=True)
class CountFailure:
    reason: Unmeasured
    detail: str


def _count_subject(
    runner: Runner,
    workload: Workload,
    argv: Mapping[int | None, Argv],
    *,
    reference: Callable[[int | None], Outputs | CountFailure],
    repeats: int,
    timeout: float,
    cwd: Path | None,
    env: Mapping[str, str] | None = None,
) -> dict[int | None, list[int]] | CountFailure:
    """Count successful launches whose stdout and stderr match the oracle."""
    samples: dict[int | None, list[int]] = {}
    for n in workload.arguments():
        # The oracle first: a workload CPython cannot run (missing input data)
        # would fail the subject too, and that failure is not the subject's.
        expected = reference(n)
        if isinstance(expected, CountFailure):
            return expected
        for attempt in range(2):
            outcomes = runner.count(
                argv[n], launches=repeats, timeout=timeout, cwd=cwd, env=env
            )
            failed = next((o for o in outcomes if isinstance(o, ProgramFailed)), None)
            if failed is None:
                break
            if attempt:
                return CountFailure(Unmeasured.RUN_FAILED, failed.detail)
        samples[n] = []
        for index, result in enumerate(outcomes, start=1):
            assert isinstance(result, Measured)
            observation = result.observation
            check = compare_outputs(
                expected,
                Outputs(observation.stdout, observation.stderr, 0),
                mode=ComparisonMode.EXACT,
                stderr_mode="exact",
                exit_law=ExitLaw.EXACT,
            )
            if not check.equal:
                return CountFailure(
                    Unmeasured.OUTPUT_DIFFERS, f"N={n}, launch {index}: {check.detail}"
                )
            samples[n].append(observation.instructions)
    return samples


def _compile_c(primitive: Primitive, out: Path, triple: str | None) -> Path:
    """The C-bar reference binary: clang -O2, for the counting host's triple."""
    source = out / f"{primitive.name}-c.c"
    source.write_text(primitive.c_program(), encoding="utf-8")
    binary = out / f"{primitive.name}-c"
    target = [] if triple is None else ["-target", triple]
    _checked_tool(["clang", "-O2", *target, "-o", str(binary), str(source)], 120)
    return binary


def _checked_tool(
    command: Sequence[str], timeout: float, *, env: Mapping[str, str] | None = None
) -> str:
    """One guarded toolchain command. A failure stops measurement."""
    result = _instruction_run(command, env=env, timeout=timeout)
    if not result.ok:
        raise RuntimeError(
            f"{command[0]} failed ({result.status}, rc={result.exit_code}): {result.stderr_tail or ''}"
        )
    return result.stdout or ""


def _measure(
    workload: Workload, ctx: Mapping[str, Any], runner: Runner
) -> dict[str, Any]:
    """Build once per backend, count each subject per axis, check output."""
    counter = Counter(ctx["counter"])
    del counter  # the runner owns the counter
    scratch = Path(ctx["scratch"])
    timeout = float(ctx["timeout"])
    repeats = int(ctx["repeats"])
    host: str | None = ctx["host"]
    triple: str | None = ctx["triple"]
    backends: tuple[Backend, ...] = tuple(ctx["backends"])
    programs = Path(ctx["programs"])
    script, run_args, molt_args = workload_inputs(workload, programs)
    entry: dict[str, Any] = {
        "name": workload.name,
        "build_s": 0.0,
        "run_s": 0.0,
        "binary_bytes": {},
        "axes": [],
    }
    with admit_benchmark_workload(
        script,
        project_root=ROOT,
        run_args=run_args,
        molt_args=molt_args,
        cpython_command=(ctx["cpython"], *BENCHMARK_PYTHON_ARGUMENTS),
    ) as admitted:
        identity = admitted.record
        local_cwd = None if host is not None else admitted.source_cwd
        env = _run_env()
        references: dict[int | None, Outputs | CountFailure] = {}

        def reference(n: int | None) -> Outputs | CountFailure:
            if n not in references:
                references[n] = _reference(
                    workload, admitted, ctx["cpython"], n, env, timeout
                )
            return references[n]

        def axes(subject: Subject, values: Mapping[Phase, list[float]]) -> None:
            for phase, samples in values.items():
                entry["axes"].append(
                    {
                        "axis": AxisId(workload.name, subject, phase).wire(),
                        "workload": identity,
                        "samples": list(samples),
                    }
                )

        def unmeasured(subject: Subject, reason: Unmeasured, detail: str) -> None:
            for phase in workload.phases():
                entry["axes"].append(
                    {
                        "axis": AxisId(workload.name, subject, phase).wire(),
                        "workload": identity,
                        "unmeasured": reason.value,
                        "detail": detail[-2000:],
                    }
                )

        def argv_of(binary: Argv) -> dict[int | None, Argv]:
            return {
                n: [*binary, *(run_args if n is None else [str(n)])]
                for n in workload.arguments()
            }

        for backend in backends:
            subject = Subject(backend)
            lane = profile_selection_for_backend(
                BACKEND_LANES[backend], "release-output"
            )
            if workload.primitive is not None:
                build_env = primitive_build_env(
                    os.environ, lane.environment(), programs
                )
            else:
                build_env = dict(os.environ, PYTHONHASHSEED="0", MOLT_KEEP_SYMBOLS="1")
                build_env.update(lane.environment())
            started = time.monotonic()
            binary = bench.prepare_molt_binary(
                str(script),
                extra_args=[
                    *(
                        ()
                        if "--python-version" in molt_args
                        else ("--python-version", BUILD_TARGET_PYTHON)
                    ),
                    "--backend",
                    lane.codegen_backend,
                    *molt_args,
                ],
                env=build_env,
                build_profile="release",
                build_timeout_s=ctx.get(
                    "build_timeout", bench.DEFAULT_BATCH_BUILD_TIMEOUT_S
                ),
                build_target="native" if triple is None else bench.CrossTarget(triple),
                source_cwd=admitted.source_cwd,
            )
            entry["build_s"] += round(time.monotonic() - started, 3)
            if isinstance(binary, bench.MoltFailure):
                payload = json.dumps(bench.molt_failure_payload(binary), sort_keys=True)
                if binary.status not in COMPILER_BUILD_FAILURES:
                    # A host refusal, guard failure, timeout or memory stop is
                    # not evidence about the compiler: stop the run (invariant 5).
                    raise RuntimeError(
                        f"{workload.name}/{backend}: build stopped by "
                        f"{binary.status}: {payload[-1000:]}"
                    )
                unmeasured(subject, Unmeasured.BUILD_FAILED, payload)
                continue
            try:
                problems = profile_binding_problems(
                    binary.build_observation,
                    backend=BACKEND_LANES[backend],
                    profile=lane.runtime_profile,
                    cross_target=triple,
                )
                if problems:
                    raise ValueError(f"{workload.name}/{backend}: {problems}")
                # One staged name per (program, backend): both builds share a stem.
                staged = scratch / f"{workload.name}-{backend}"
                shutil.copy2(binary.path, staged)
            finally:
                binary.temp_dir.cleanup()
            entry["binary_bytes"][backend] = staged.stat().st_size
            runner.stage([staged])
            started = time.monotonic()
            counted = _count_subject(
                runner,
                workload,
                argv_of([Staged(staged)]),
                reference=reference,
                repeats=repeats,
                timeout=timeout,
                cwd=local_cwd,
                env=env,
            )
            entry["run_s"] += round(time.monotonic() - started, 3)
            if isinstance(counted, CountFailure):
                unmeasured(subject, counted.reason, counted.detail)
                continue
            axes(subject, _phase_values(workload, counted))

        primitive = workload.primitive
        has_c = primitive is not None and primitive.c_loop is not None
        imre: ImreToolchain | None = ctx.get("imre")
        if not has_c and (
            imre is None
            or not benchmark_reference_contract(str(script)).external_baselines
        ):
            return entry

        program = admitted.execution_script
        subjects: list[tuple[Subject, Argv]] = []
        if primitive is not None and primitive.c_loop is not None:
            c_binary = _compile_c(primitive, scratch, triple)
            runner.stage([c_binary])
            subjects.append((Subject.C, [Staged(c_binary)]))
        if host is not None:
            runner.stage([program])
        subjects.append(
            (
                Subject.CPYTHON,
                [ctx["counting_python"], *BENCHMARK_PYTHON_ARGUMENTS, Staged(program)],
            )
        )
        if imre is not None:
            binary = scratch / f"{workload.name}-imre"
            command = [
                str(imre.compiler),
                "build",
                str(program),
                "--runtime",
                str(imre.runtime),
                "--opt-level",
                "3",
                "--no-cache",
                "-o",
                str(binary),
            ]
            if triple is not None:
                command.extend(["--target", triple])
            build_env = dict(os.environ)
            for name in ("IMREFLAGS", "IMRE_ENCODED_FLAGS"):
                build_env.pop(name, None)
            started = time.monotonic()
            outcome = _instruction_run(
                command,
                cwd=scratch,
                env=build_env,
                timeout=ctx.get("build_timeout", bench.DEFAULT_BATCH_BUILD_TIMEOUT_S),
            )
            entry["build_s"] += round(time.monotonic() - started, 3)
            if outcome.status == "nonzero":
                unmeasured(
                    Subject.IMRE,
                    Unmeasured.BUILD_FAILED,
                    outcome.stderr or f"Imre exited {outcome.exit_code}",
                )
            elif not outcome.ok:
                raise RuntimeError(
                    f"{workload.name}: Imre build stopped: {outcome.status}"
                )
            else:
                entry["binary_bytes"][Subject.IMRE] = binary.stat().st_size
                runner.stage([binary])
                subjects.append((Subject.IMRE, [Staged(binary)]))
        for subject, argv in subjects:
            commands = argv_of(argv)
            subject_env = env
            subject_cwd = local_cwd
            if subject is Subject.CPYTHON and workload.bench is not None:
                # Nightly applications may admit sibling imports or runtime data.
                # Count the same isolated invocation that produced their expected output.
                invocation = admitted.reference_invocation(
                    [ctx["counting_python"], *BENCHMARK_PYTHON_ARGUMENTS],
                    env,
                )
                commands = {None: invocation.command}
                subject_env = dict(invocation.environment)
                subject_cwd = invocation.cwd
            started = time.monotonic()
            counted = _count_subject(
                runner,
                workload,
                commands,
                reference=reference,
                repeats=repeats,
                timeout=timeout,
                cwd=subject_cwd,
                env=subject_env,
            )
            if subject is Subject.IMRE:
                entry["run_s"] += round(time.monotonic() - started, 3)
            if isinstance(counted, CountFailure):
                if (
                    subject is Subject.IMRE
                    or counted.reason is Unmeasured.REFERENCE_FAILED
                ):
                    unmeasured(subject, counted.reason, counted.detail)
                    continue
                raise RuntimeError(
                    f"{workload.name}: {subject} reference {counted.reason}: {counted.detail}"
                )
            axes(subject, _phase_values(workload, counted))
    return entry


def _measure_shard(
    names: Sequence[str], ctx: Mapping[str, Any]
) -> list[dict[str, Any]]:
    """One build slot: a worker process measures its workloads in turn.

    A process per slot reproduces step 1's measured configuration, and each
    process gets its own generated bench session, so one build's daemon
    pruning never reaches another's. Each slot owns one runner; remote counts
    still run one at a time (invariant 6).
    """
    os.environ.pop("MOLT_SESSION_ID", None)
    os.environ.pop("MOLT_SESSION_ID_GENERATED", None)
    registry = {w.name: w for tier in Tier for w in workloads(tier)}
    counter = Counter(ctx["counter"])
    scratch = Path(ctx["scratch"]) / f"slot-{os.getpid()}"
    scratch.mkdir(parents=True, exist_ok=True)
    runner: Runner = (
        LocalRunner(counter, scratch, _run_env())
        if ctx["host"] is None
        else RemoteRunner(counter, ctx["host"])
    )
    rows = []
    try:
        for name in names:
            print(f"[instructions] {name}", flush=True)
            rows.append(
                _measure(registry[name], {**ctx, "scratch": str(scratch)}, runner)
            )
    finally:
        runner.close()
    return rows


def measure_record(
    selected: Sequence[Workload],
    *,
    counter: Counter,
    identity: Mapping[str, Any],
    commit: str,
    out: Path,
    base: Mapping[str, Any] | None,
    repeats: int,
    timeout: float,
    compile_cells: bool = False,
    imre: ImreToolchain | None = None,
    build_timeout: float = bench.DEFAULT_BATCH_BUILD_TIMEOUT_S,
) -> dict[str, Any]:
    started = time.monotonic()
    env = _run_env()
    cpython = _resolve_cpython(env)
    host: str | None = identity["host"]
    backends: list[Backend] = list(identity["backends"])
    if host is not None and any(w.primitive is None for w in selected):
        raise ValueError(
            "a remote host counts the primitive programs; benchmarks run LOCAL or on the farm"
        )
    with tempfile.TemporaryDirectory(prefix="molt-instructions-") as raw:
        scratch = Path(raw)
        # Prove the counter with the actual child environment before any build,
        # and resolve the counting host's CPython (a reference subject).
        references: dict[str, Any] = {"clang": _clang_version()}
        if imre is not None:
            references["imre"] = {
                **identity["imre"],
                "compiler": str(imre.compiler),
                "runtime": str(imre.runtime),
                "version": _checked_tool([str(imre.compiler), "--version"], 30).strip(),
                "opt_level": 3,
            }
        if host is None:
            preflight = observe(
                counter,
                [*cpython.command, "-c", "pass"],
                scratch / "counter-preflight",
                benchmark_python_environment(env),
                min(timeout, 30),
            )
            if isinstance(preflight, ProgramFailed):
                raise RuntimeError(f"counter preflight failed: {preflight.detail}")
            counting_python = cpython.executable
            references["cpython"] = {"host": None, "path": counting_python}
        else:
            probe = RemoteRunner(counter, host)
            try:
                counting_python, digest = _remote_python(probe)
                outcome = probe.count(
                    [counting_python, "-c", "pass"],
                    launches=1,
                    timeout=min(timeout, 30),
                )[0]
            finally:
                probe.close()
            if isinstance(outcome, ProgramFailed):
                raise RuntimeError(
                    f"{host}: counter preflight failed: {outcome.detail}"
                )
            references["cpython"] = {
                "host": host,
                "path": counting_python,
                "sha256": digest,
            }
        # One fixed place inside the checkout: a program's admitted entry is
        # then the same relative path in every run and every checkout, so its
        # workload identity compares across records (a per-run temporary
        # directory made every axis NEW, 2026-11-29).
        programs = ROOT / PROGRAMS_DIR
        programs.mkdir(parents=True, exist_ok=True)
        for workload in selected:
            if workload.primitive is not None:
                (programs / f"{workload.name}.py").write_text(
                    workload.primitive.program(), encoding="utf-8"
                )
        # Admit every workload before any build: a malformed workload stops
        # the run in seconds, not after the build slots drain.
        for workload in selected:
            script, run_args, molt_args = workload_inputs(workload, programs)
            with admit_benchmark_workload(
                script, project_root=ROOT, run_args=run_args, molt_args=molt_args
            ):
                pass
        plan = plan_resource_pressure(
            prefix="MOLT_BENCH",
            max_compile_slots=MAX_COMPILE_SLOTS,
            compile_gb_per_slot=COMPILE_GB_PER_SLOT,
        )
        slots = max(1, min(plan.compile_max_slots, len(selected)))
        seconds = {
            row["name"]: (row.get("build_s") or 0) + (row.get("run_s") or 0)
            for row in (base or {}).get("workloads", ())
        }
        shards = lpt_shards(
            [
                {"path": w.name, "weight": max(1, int(1000 * seconds.get(w.name, 0)))}
                for w in selected
            ],
            slots,
        )
        ctx = {
            "counter": counter.value,
            "cpython": cpython.executable,
            "counting_python": counting_python,
            "build_timeout": build_timeout,
            "imre": imre,
            "programs": str(programs),
            "scratch": str(scratch),
            "timeout": timeout,
            "repeats": repeats,
            "host": host,
            "triple": None if host is None else identity["target"],
            "backends": backends,
        }
        print(
            f"[instructions] {len(selected)} workloads on {slots} build slots",
            flush=True,
        )
        measured_at = time.monotonic()
        with ProcessPoolExecutor(
            max_workers=slots, mp_context=multiprocessing.get_context("spawn")
        ) as pool:
            futures = [
                pool.submit(_measure_shard, shard["entries"], ctx) for shard in shards
            ]
            entries = [row for future in futures for row in future.result()]
        measured_s = time.monotonic() - measured_at
        compile_axes = measure_compile(out / "compile") if compile_cells else []
        compile_s = time.monotonic() - measured_at - measured_s
    if imre is not None and imre.identity() != identity["imre"]:
        raise ValueError("Imre toolchain changed during measurement")
    order = {w.name: index for index, w in enumerate(selected)}
    entries.sort(key=lambda row: order[row["name"]])
    return {
        "schema": RECORD_SCHEMA,
        "commit": commit,
        "identity": dict(identity),
        "identity_digest": identity_digest(identity),
        "cpython_oracle": benchmark_python_metadata(cpython),
        "recorded_at": datetime.now(UTC).isoformat(),
        "references": references,
        "repeats": repeats,
        "build_slots": slots,
        "phase_seconds": {
            "preflight": round(measured_at - started, 3),
            "workloads": round(measured_s, 3),
            "compile": round(compile_s, 3),
            "build_work": round(sum(row["build_s"] or 0 for row in entries), 3),
            "run_work": round(sum(row["run_s"] or 0 for row in entries), 3),
        },
        "workloads": [
            {k: row[k] for k in ("name", "build_s", "run_s", "binary_bytes")}
            for row in entries
        ],
        "axes": [axis for row in entries for axis in row["axes"]] + compile_axes,
    }


class CompilePath(StrEnum):
    """How a compile cell reaches the backend."""

    # MOLT_BACKEND_DAEMON=0: the backend runs inside the waited build tree, so
    # the tree's CPU seconds count the whole compile.
    IN_PROCESS = "in_process"
    # The user's edit loop (HF-908): builds talk to the backend daemon, whose
    # work is outside the waited tree, so the axis is wall seconds.
    DAEMON = "daemon"


def _compile_receipt(source: Path, edited: Path, out: Path, path: CompilePath) -> Path:
    """Run dx_build_timer's molt-build-native scenario for one compile path."""
    receipt = out / f"compile-{path}.json"
    env = dict(os.environ)
    if path is CompilePath.IN_PROCESS:
        env["MOLT_BACKEND_DAEMON"] = "0"
    else:
        env.pop("MOLT_BACKEND_DAEMON", None)
    _checked_tool(
        [
            sys.executable,
            "-B",
            str(ROOT / "tools" / "dx_build_timer.py"),
            "--target-dir",
            str(out / "cargo-unused"),
            "--scenarios",
            "molt-build-native",
            "--molt-source",
            str(source),
            "--molt-edited-source",
            str(edited),
            *(
                ["--molt-corpus-request", str(out / "frontend.json")]
                if path is CompilePath.IN_PROCESS
                else []
            ),
            "--runs",
            str(COMPILE_RUNS),
            "--json-out",
            str(receipt),
        ],
        env=env,
        timeout=COMPILE_TIMEOUT_S,
    )
    return receipt


def measure_compile(out: Path) -> list[dict[str, Any]]:
    """Compile-latency axes of COMPILE_WORKLOAD on this host (F2).

    In-process cells count cold, warm and edit builds in CPU seconds of the
    waited tree; daemon cells time the warm and edit builds of the user's edit
    loop in wall seconds. Never RED until the store holds two records that
    measured the axis (`compile_bounds`). A failed build is an instrument stop.
    """
    source = ROOT / COMPILE_WORKLOAD
    text = source.read_text(encoding="utf-8")
    old, new = COMPILE_EDIT
    if text.count(old) != 1:
        raise RuntimeError(f"{COMPILE_WORKLOAD}: the compile edit no longer applies")
    out.mkdir(parents=True, exist_ok=True)
    edited = out / source.name.replace(".py", ".edited.py")
    edited.write_text(text.replace(old, new), encoding="utf-8")
    with admit_benchmark_workload(
        source, project_root=ROOT, run_args=[], molt_args=[]
    ) as admitted:
        identity = admitted.record
    receipts = {
        path: json.loads(
            _compile_receipt(source, edited, out, path).read_text(encoding="utf-8")
        )
        for path in CompilePath
    }
    stem = "compile_" + source.stem.removeprefix("bench_")
    axes = compile_axes(stem, identity, receipts)
    axes.append(_frontend_axis(stem, identity, out, edited))
    return axes


def _frontend_axis(
    stem: str, identity: BenchmarkWorkloadRecord, out: Path, edited: Path
) -> dict[str, Any]:
    """Replay an admitted edit directly. A shell's ri_instructions excludes its children."""
    from molt.cli.syntax_facts import _default_producer
    from molt.native_target import resolve_native_target_spec

    request = (out / "frontend.json").read_text(encoding="utf-8")
    payload = json.loads(request)
    (selector,) = payload["filesystem"]["selectors"]
    entry = Path(selector["value"])
    expected = edited.read_bytes()
    if selector["kind"] != "file" or entry.read_bytes() != expected:
        raise ValueError("captured compiler request does not admit the measured edit")
    compiler = _default_producer().binary
    counter = select_counter("auto")
    samples = []
    times = []
    scope = None
    for index in range(MIN_REPEATS):
        counted = observe(
            counter,
            [str(compiler), "--corpus"],
            out / f"frontend-{index}",
            _run_env(),
            COMPILE_TIMEOUT_S,
            stdin=request,
        )
        if isinstance(counted, ProgramFailed):
            raise RuntimeError(f"compiler measurement failed: {counted.detail}")
        observation = counted.observation
        row = json.loads(observation.stdout)
        if (
            row["selector"] != selector
            or row["through"] != "frontend"
            or row["outcome"] not in {"partial", "complete"}
            or entry.read_bytes() != expected
        ):
            raise RuntimeError("compiler measurement lost the admitted program")
        current = {
            "host": resolve_native_target_spec(None).triple,
            "counter": counter.value,
            "target_minor": payload["target_minor"],
            "input": hashlib.sha256(expected).hexdigest(),
            "outcome": row["outcome"],
            "reached": row["reached"],
            "lowered": row["lowered"],
            "functions": row["functions"],
            "ops": row["footprint"]["ops"],
            "refusals": row["diagnostics"],
        }
        if scope is not None and scope != current:
            raise ValueError("compiler coverage changed between instruction samples")
        scope = current
        samples.append(observation.instructions)
        times.append(observation.wall_s)
    return {
        "axis": AxisId(stem, Subject.COMPILER, Phase.FRONTEND).wire(),
        "unit": "instructions",
        "workload": identity,
        "compiler_scope": scope,
        "samples": samples,
        "wall_s": times,
    }


def compile_axes(
    stem: str,
    identity: BenchmarkWorkloadRecord,
    receipts: Mapping[CompilePath, Mapping[str, Any]],
) -> list[dict[str, Any]]:
    """The axes of dx_build_timer's receipts: run 1 is kept as `first` (it may
    rebuild the host's shared caches); runs 2..N are the samples."""
    axes = []
    for path, payload in receipts.items():
        phases = payload["results"]["molt-build-native"]["phases"]
        if path is CompilePath.IN_PROCESS:
            program, measured = stem, (Phase.COLD, Phase.WARM, Phase.EDIT)
            unit = "child_cpu_seconds"
        else:
            program, measured = f"{stem}_daemon", (Phase.WARM, Phase.EDIT)
            unit = "elapsed_sec"
        for phase in measured:
            rows = [row for row in phases if row["phase"] == phase.value]
            if len(rows) != COMPILE_RUNS or any(
                row["returncode"] != 0 or row.get(unit) is None for row in rows
            ):
                raise RuntimeError(f"compile cells: incomplete {path} {phase} phase")
            rows.sort(key=lambda row: row["run"])
            first, counted = rows[0], rows[1:]
            axes.append(
                {
                    "axis": AxisId(program, Subject.CRANELIFT, phase).wire(),
                    "workload": identity,
                    "unit": "cpu_s" if unit == "child_cpu_seconds" else "wall_s",
                    "samples": [float(row[unit]) for row in counted],
                    "wall_s": [float(row["elapsed_sec"]) for row in counted],
                    "first": {
                        "cpu_s": row_cpu(first),
                        "wall_s": float(first["elapsed_sec"]),
                    },
                }
            )
    return axes


def row_cpu(row: Mapping[str, Any]) -> float | None:
    """A phase's waited-tree CPU seconds, when the timer recorded them."""
    value = row.get("child_cpu_seconds")
    return None if value is None else float(value)


def _clang_version() -> str:
    """The C-bar compiler's first version line (recorded, never compared)."""
    return _checked_tool(["clang", "--version"], 30).splitlines()[0]


def _remote_python(runner: RemoteRunner) -> tuple[str, str]:
    """The counting host's uv-managed CPython of the oracle's release, and its
    sha256. Absent, provisioning is the host's step (`uv python install`)."""
    script = (
        'uv=$(command -v uv || echo "$HOME/.local/bin/uv"); '
        f'p=$("$uv" python find --managed-python {CPYTHON_SELECTOR}) && '
        'printf "%s\n" "$p" && shasum -a 256 "$p"'
    )
    lines = runner.shell(script).splitlines()
    if len(lines) != 2 or not lines[1].endswith(lines[0]):
        raise RuntimeError(f"{runner.host.name}: no managed CPython {CPYTHON_SELECTOR}")
    return lines[0], lines[1].split()[0]


def _select(tier: Tier, programs: Sequence[str] | None) -> tuple[Workload, ...]:
    selected = workloads(tier)
    if programs:
        unknown = set(programs) - {w.name for w in selected}
        if unknown:
            raise ValueError(f"unknown {tier} programs: {sorted(unknown)}")
        selected = tuple(w for w in selected if w.name in set(programs))
    return selected


def _summary(payload: Mapping[str, Any]) -> str:
    lines = [verdict_headline(payload)]
    failed = sum(
        row["reason"] == Unmeasured.REFERENCE_FAILED
        and not AxisId.parse(row["axis"]).subject.reference
        for row in payload["unmeasured"]
    )
    if failed:
        lines.append(
            f"  CPython REFERENCE FAILED on {failed} axes: unmeasured, not RED; diagnose"
        )
    for kind in ("regressed", "lost", "declared", "improved"):
        for row in payload.get(kind, ()):
            change = (
                f" {row['change']:+.2%} (threshold {row['threshold']:.2%})"
                if "change" in row
                else f" {row['reason']}"
            )
            if kind == "declared":
                change += f" by {row['commit'][:12]}: {row['reason']}"
            lines.append(f"  {kind.upper()} {row['axis']}{change}")
    for row in payload.get("malformed_declarations", ()):
        lines.append(f"  MALFORMED {TRAILER} in {row['commit'][:12]}: {row['trailer']}")
    for row in payload["unmeasured"]:
        lines.append(f"  unmeasured {row['axis']}: {row['reason']}")
    if payload["revert_commands"]:
        lines.append("  suspects: " + ", ".join(c[:12] for c in payload["suspects"]))
        lines.extend("  " + command for command in payload["revert_commands"])
    if payload["creep"]:
        for row in payload["creep"]["regressed"]:
            lines.append(
                f"  creep since {payload['creep']['base'][:12]}: {row['axis']} "
                f"{row['change']:+.2%}"
            )
    return "\n".join(lines)


_BACKEND_BY_NAME: Mapping[str, Backend] = {"cranelift": "cranelift", "llvm": "llvm"}


def _backends(args: argparse.Namespace) -> tuple[Backend, ...]:
    """The CLI's backend names as the closed Backend type."""
    names = args.backend or DEFAULT_BACKENDS
    unknown = set(names) - set(_BACKEND_BY_NAME)
    if unknown:
        raise ValueError(f"unknown backends {sorted(unknown)}")
    return tuple(_BACKEND_BY_NAME[name] for name in names)


def run(args: argparse.Namespace) -> int:
    """Measure, store, compare. Returns 0 whenever it wrote a verdict, RED too."""
    tier = Tier(args.tier)
    counter = select_counter(args.counter, args.host)
    commit = _git(ROOT, "rev-parse", "HEAD")
    selected = _select(tier, args.programs)
    imre = ImreToolchain.from_paths(args.imre)
    identity = run_identity(
        counter,
        tier,
        host=args.host,
        backends=_backends(args),
        imre=imre,
        programs=args.programs,
    )
    digest = identity_digest(identity)
    store = RecordStore(args.store or default_store())
    out = args.out_dir.expanduser().absolute()
    out.mkdir(parents=True, exist_ok=False)
    record = store.get(commit, digest)
    if record is None:
        base = store.nearest_measured_ancestor(ROOT, commit, digest)
        record = measure_record(
            selected,
            counter=counter,
            identity=identity,
            commit=commit,
            out=out,
            base=base,
            repeats=MIN_REPEATS,
            timeout=args.timeout,
            compile_cells=tier is Tier.HOURLY and not args.programs,
            imre=imre,
            build_timeout=args.build_timeout,
        )
        store.put(record)
    else:
        # Main has not moved since this record: answer from it (invariant 7).
        print(f"[instructions] {commit[:12]} already measured; no new record")
    payload = verdict(store, ROOT, record)
    store.put_verdict(payload)
    markdown, table = render_cbar(record)
    store.put_cbar(digest, markdown, table)
    (out / "record.json").write_bytes(_json_bytes(record))
    (out / "verdict.json").write_bytes(_json_bytes(payload))
    print(_summary(payload))
    return 0


def measure(args: argparse.Namespace) -> int:
    """Count only: no store, no verdict (lane A/B)."""
    tier = Tier(args.tier)
    counter = select_counter(args.counter, args.host)
    selected = _select(tier, args.programs)
    imre = ImreToolchain.from_paths(args.imre)
    identity = run_identity(
        counter,
        tier,
        host=args.host,
        backends=_backends(args),
        imre=imre,
        programs=args.programs,
    )
    out = args.out_dir.expanduser().absolute()
    out.mkdir(parents=True, exist_ok=False)
    record = measure_record(
        selected,
        counter=counter,
        identity=identity,
        commit=_git(ROOT, "rev-parse", "HEAD"),
        out=out,
        base=None,
        repeats=args.repeats,
        timeout=args.timeout,
        compile_cells=args.compile,
        imre=imre,
        build_timeout=args.build_timeout,
    )
    (out / "record.json").write_bytes(_json_bytes(record))
    markdown, table = render_cbar(record)
    (out / "cbar.md").write_text(markdown, encoding="utf-8")
    for axis in record["axes"]:
        if "samples" in axis:
            middle = statistics.median(axis["samples"])
            spread = (
                f"spread {relative_spread(axis['samples']):.3%}"
                if middle > 0
                else "folded to zero"
            )
            print(f"{axis['axis']}: {middle:,.2f} ({spread})")
        else:
            print(f"{axis['axis']}: {axis['unmeasured']}")
    print(markdown)
    return 0


# --- the C-bar view ----------------------------------------------------------


def render_cbar(record: Mapping[str, Any]) -> tuple[str, dict[str, Any]]:
    """The C-bar view of one record: per-iteration instructions of each Molt
    backend, C (clang -O2) and CPython, the ratio to C, binary bytes and
    output parity. A projection only; the record is the data (design 4.9)."""
    identity = record["identity"]
    host = identity.get("host") or "local"
    measured: dict[str, dict[Subject, float | str]] = {}
    for axis in record["axes"]:
        axis_id = AxisId.parse(axis["axis"])
        if axis_id.phase is not Phase.PER_OP:
            continue
        cell = measured.setdefault(axis_id.program, {})
        cell[axis_id.subject] = (
            statistics.median(axis["samples"])
            if "samples" in axis
            else axis["unmeasured"]
        )
    sizes = {row["name"]: row.get("binary_bytes", {}) for row in record["workloads"]}
    rows = []
    for program, cell in measured.items():
        if Subject.C not in cell:
            continue
        c = cell[Subject.C]
        row: dict[str, Any] = {
            "cell": program,
            "c": c,
            "cpython": cell.get(Subject.CPYTHON),
            "imre": cell.get(Subject.IMRE),
            "imre_bytes": sizes.get(program, {}).get(Subject.IMRE),
        }
        for backend in get_args(Backend):
            value = cell.get(Subject(backend), f"not measured on {host}")
            row[backend] = value
            row[f"{backend}_ratio"] = (
                value / c
                if isinstance(value, float) and isinstance(c, float) and c >= 0.5
                else None
            )
            row[f"{backend}_bytes"] = sizes.get(program, {}).get(backend)
        row["wasm32"] = "not measured"
        rows.append(row)

    def num(value: object) -> str:
        if isinstance(value, int) and not isinstance(value, bool):
            return f"{value:,}"
        if isinstance(value, float):
            # A folded loop's slope is noise around zero; never print -0.0.
            return f"{value:,.1f}" if abs(value) >= 0.05 else "0.0"
        return "-" if value is None else str(value)

    def ratio(value: object, c: object) -> str:
        if isinstance(value, float):
            return f"{value:,.1f}x"
        return "C folds the loop" if isinstance(c, float) and c < 0.5 else "-"

    lines = [
        f"# C-bar: instructions per loop iteration ({identity['target']}, "
        f"{identity['counter']}, {record['commit'][:12]})",
        "",
        "Generated from the instruction record; never edit. The bar: Molt within "
        "2x of clang -O2 per iteration (AGENTS.md). Molt builds each cell for "
        f"Python {CBAR_TARGET_PYTHON} (Tier 1); CPython {CPYTHON_SELECTOR} checks "
        "its output.",
        "",
        "| cell | Molt Cranelift | Molt LLVM | C | CPython | Imre | Cranelift/C | LLVM/C "
        "| Cranelift bytes | LLVM bytes | Imre bytes | wasm32 |",
        "|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---|",
    ]
    for row in rows:
        lines.append(
            f"| {row['cell']} | {num(row['cranelift'])} | {num(row['llvm'])} "
            f"| {num(row['c'])} | {num(row['cpython'])} | {num(row['imre'])} "
            f"| {ratio(row['cranelift_ratio'], row['c'])} "
            f"| {ratio(row['llvm_ratio'], row['c'])} "
            f"| {num(row['cranelift_bytes'])} | {num(row['llvm_bytes'])} "
            f"| {num(row['imre_bytes'])} | {row['wasm32']} |"
        )
    lines.append("")
    lines.append(
        "A measured Molt cell matched CPython's output exactly (an unmeasured "
        "cell names why); C and CPython print the same result."
    )
    comparisons: dict[tuple[str, Phase], dict[str, object]] = {}
    for axis in record["axes"]:
        key = AxisId.parse(axis["axis"])
        row = comparisons.setdefault((key.program, key.phase), {})
        row[key.subject] = (
            statistics.median(axis["samples"])
            if "samples" in axis
            else axis["unmeasured"]
        )
    external_rows = [
        {"program": program, "phase": phase.value, **subjects}
        for (program, phase), subjects in comparisons.items()
        if Subject.IMRE in subjects
    ]
    if external_rows:
        lines.extend(
            [
                "",
                "## Same-source instruction comparisons",
                "",
                "Startup and whole-program cells report instructions per process. "
                "Per-operation cells report the difference from the zero-iteration run divided by operations.",
                "",
                "| Program | Phase | Molt Cranelift | Molt LLVM | CPython | Imre |",
                "|---|---|---:|---:|---:|---:|",
            ]
        )
        for item in external_rows:
            lines.append(
                f"| {item['program']} | {item['phase']} | "
                f"{num(item.get('cranelift'))} | {num(item.get('llvm'))} | "
                f"{num(item.get('cpython'))} | {num(item.get('imre'))} |"
            )
    table = {
        "schema": "molt.cbar.v1",
        "commit": record["commit"],
        "identity_digest": record["identity_digest"],
        "rows": rows,
        "comparisons": external_rows,
    }
    return "\n".join(lines) + "\n", table


# --- the per-landing signal (F1) ---------------------------------------------

# Compile latency (HF-222 F2): one representative program, built by
# tools/dx_build_timer.py with a fresh application cache (cold), unchanged
# (warm) and after a one-line body edit (edit). The axis is the waited build
# tree's CPU seconds; the backend runs in-process (MOLT_BACKEND_DAEMON=0) so
# its work is inside that tree. Wall seconds ride along, never compared.
COMPILE_WORKLOAD = "tests/benchmarks/bench_etl_orders.py"
COMPILE_EDIT = ("while i < 800:", "while i < 801:")
# The first run also rebuilds the host's shared caches (the stdlib objects)
# when the tip changed them: 345 CPU s against 21 for later cold runs, measured
# 2026-11-29. It is recorded as the axis's `first` and the next MIN_REPEATS
# runs are its samples.
COMPILE_RUNS = MIN_REPEATS + 1
COMPILE_TIMEOUT_S = 20 * 60


def cbar(args: argparse.Namespace) -> int:
    """Print the newest C-bar view in the store."""
    views = sorted(
        (args.store or default_store()).joinpath("cbar").glob("*.md"),
        key=lambda path: path.stat().st_mtime,
    )
    if not views:
        print("instructions: no C-bar view recorded yet", file=sys.stderr)
        return 1
    print(views[-1].read_text(encoding="utf-8"), end="")
    return 0


def status(args: argparse.Namespace) -> int:
    """Print verdicts for recent first-parent commits of main: the store's
    signal verdicts, then trunk_loop's collected farm verdicts."""
    from molt.dx import artifact_root

    store = RecordStore(args.store or default_store())
    evidence = artifact_root(ROOT) / "evidence" / "trunk-loop"
    commits = _git(
        ROOT, "rev-list", "--first-parent", f"--max-count={args.commits}", args.ref
    ).split()
    for commit in commits:
        found = sorted(store.verdicts.glob(f"{commit}.*.json")) + sorted(
            evidence.glob(
                f"{commit}/*/performance.instructions*/*/evidence/"
                "proof-receipts/evidence/instructions*/verdict.json"
            )
        )
        if found:
            for path in found:
                print(_summary(json.loads(path.read_text(encoding="utf-8"))))
            continue
        runs = [
            path
            for path in evidence.glob(f"{commit}/*/runs/*/run.json")
            if any(
                str(cell).startswith("performance.instructions")
                for cell in json.loads(path.read_text(encoding="utf-8")).get(
                    "cells", ()
                )
            )
        ]
        # A run without a verdict stopped on infrastructure; no run at all is
        # a skipped slot. Neither is ever RED (design invariant 5).
        print(
            f"instructions {commit[:12]}: "
            + ("INCONCLUSIVE " + str(runs[0].parent) if runs else "NOT_MEASURED")
        )
    return 0


def main(argv: list[str]) -> int:
    from tools import benchmark_native_abi

    parser = argparse.ArgumentParser(description=__doc__.split("\n\n", 1)[0])
    sub = parser.add_subparsers(dest="action", required=True)
    benchmark_native_abi.configure_parser(
        sub.add_parser("native-abi", help="measure a native C ABI boundary")
    )
    for name in ("run", "measure"):
        mode = sub.add_parser(name)
        mode.add_argument("--out-dir", required=True, type=Path)
        mode.add_argument("--tier", choices=[t.value for t in Tier], default="hourly")
        mode.add_argument("--programs", nargs="+")
        mode.add_argument("--counter", choices=["auto", *Counter], default="auto")
        mode.add_argument("--timeout", type=float, default=600)
        mode.add_argument(
            "--build-timeout",
            type=bench.validate_build_timeout,
            default=bench.DEFAULT_BATCH_BUILD_TIMEOUT_S,
            help="seconds per compiler build",
        )
        mode.add_argument(
            "--host",
            help="count on this tools/cross_hosts.toml host (cross-built here)",
        )
        mode.add_argument("--backend", action="append", choices=get_args(Backend))
        mode.add_argument(
            "--imre",
            type=Path,
            nargs=2,
            metavar=("COMPILER", "RUNTIME"),
            help="also count Imre and CPython on eligible workloads with this compiler and target runtime archive",
        )
    sub.choices["run"].add_argument(
        "--store",
        type=Path,
        help="scratch store (default: the benchmark-evidence store)",
    )
    sub.choices["measure"].add_argument("--repeats", type=int, default=MIN_REPEATS)
    sub.choices["measure"].add_argument(
        "--compile", action="store_true", help="also count the compile-latency cells"
    )
    reader = sub.add_parser("status")
    reader.add_argument("--commits", type=int, default=24)
    reader.add_argument("--ref", default="HEAD")
    reader.add_argument("--store", type=Path)
    view = sub.add_parser("cbar", help="print the newest C-bar view")
    view.add_argument("--store", type=Path)
    args = parser.parse_args(argv)
    if args.action == "run" and args.programs and args.store is None:
        parser.error("--programs writes a partial record; it requires --store")
    if args.action == "measure" and args.repeats < MIN_REPEATS:
        parser.error(f"--repeats must be at least {MIN_REPEATS}")
    try:
        return {
            "run": run,
            "measure": measure,
            "status": status,
            "cbar": cbar,
            "native-abi": benchmark_native_abi.run,
        }[args.action](args)
    except (ValueError, RuntimeError, OSError, subprocess.CalledProcessError) as exc:
        print(f"instructions: {exc}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    # Delegate to the package module, so spawned build workers import the
    # same functions they are handed.
    from tools.perf_instructions import main as _main

    raise SystemExit(_main(sys.argv[1:]))
