"""Measure native extension calls, callbacks and embedding across the C ABI."""

from __future__ import annotations

import argparse
from collections.abc import Mapping, Sequence
from dataclasses import asdict, dataclass
from enum import StrEnum
import json
import os
from pathlib import Path
import platform
import shutil
import statistics
import sys
from typing import Any, Literal, TypedDict

_REPO_ROOT = Path(__file__).resolve().parents[1]
if str(_REPO_ROOT) not in sys.path:
    sys.path.insert(0, str(_REPO_ROOT))

from tools.import_file import bind_repository_imports  # noqa: E402

bind_repository_imports(__file__)
ROOT = _REPO_ROOT

from molt.cli.native_link_manifest import (  # noqa: E402
    native_link_flags_from_manifest,
    read_native_link_dependency_manifest,
)
from molt.cli.native_toolchain import _append_darwin_runtime_frameworks  # noqa: E402
from molt.file_publication import atomic_write_bytes  # noqa: E402
from molt.native_target import resolve_native_target_spec  # noqa: E402
from molt.python_interpreter import benchmark_python_metadata  # noqa: E402
from molt.toolchain_identity import stable_regular_file_identity  # noqa: E402
from tools import bench, harness_memory_guard, perf_instructions as perf  # noqa: E402

FIXTURE = ROOT / "bench" / "native_abi"
TARGET_PYTHON = "3.12"
ITERATIONS = 1_000_000
CPYTHON_RUN = (
    "import runpy, sys; "
    "sys.path.insert(0, sys.argv.pop(1)); "
    "artifact = sys.argv.pop(1); script = sys.argv.pop(1); "
    "import abi_probe._native as native; "
    "assert native.__file__ == artifact, native.__file__; "
    "runpy.run_path(script, run_name='__main__')"
)


class Boundary(StrEnum):
    C_API = "c-api"
    C_CALLBACK = "c-callback"
    C_EMBEDDING = "c-embedding"
    CTYPES_CALL = "ctypes-call"

    @property
    def script(self) -> str:
        return {
            Boundary.C_API: "bench_c_api.py",
            Boundary.C_CALLBACK: "bench_c_callback.py",
            Boundary.C_EMBEDDING: "bootstrap.py",
            Boundary.CTYPES_CALL: "bench_ctypes_call.py",
        }[self]

    @property
    def c_files(self) -> tuple[str, str]:
        if self in {Boundary.C_API, Boundary.CTYPES_CALL}:
            return "kernel.c", "reference.c"
        if self is Boundary.C_CALLBACK:
            return "callback_kernel.c", "callback_reference.c"
        return "embedding_identity.c", "embedding.c"

    def expected_output(self, iterations: int) -> str:
        if self is Boundary.C_EMBEDDING:
            pairs, tail = divmod(iterations, 2)
            total = pairs + tail * ((1 << 55) - 2 * pairs)
            return f"{total}\n"
        periods, tail = divmod(iterations, 65536)
        if self in {Boundary.C_API, Boundary.CTYPES_CALL}:
            # Thirteen is odd, so the mask permutes a full uint16 period.
            total = periods * 65536 * 65535 // 2
            total += sum((13 * i + 17) % 65536 for i in range(tail))
        else:
            total = periods * 65536 * (-13 + 34) // 2
            total += 13 * tail * (tail - 1) // 2 + (17 - 13 * 32768) * tail
        return f"{total}\n"


@dataclass(frozen=True)
class NativeAbiRequest:
    boundary: Boundary
    out: Path
    backend: perf.Backend = "cranelift"
    counter: str = "auto"
    iterations: int = ITERATIONS
    repeats: int = 5


def _checked(
    command: Sequence[str],
    out: Path,
    env: Mapping[str, str],
    *,
    timeout: float = 120,
) -> str:
    completion = harness_memory_guard.guarded_completed_process(
        list(command),
        prefix="MOLT_BENCH",
        env=env,
        cwd=ROOT,
        text=True,
        timeout=timeout,
    )
    stdout, stderr = completion.stdout or "", completion.stderr or ""
    out.write_text(stdout + stderr, encoding="utf-8")
    if (
        completion.returncode != 0
        or completion.timed_out
        or completion.infrastructure_failure
        or completion.violation
        or completion.cancelled
        or completion.guard_signal
        or completion.descendants_closed is not True
        or stderr
        and out.name.startswith("oracle-")
    ):
        raise RuntimeError(
            f"{command[0]} failed semantic or process admission; see {out}"
        )
    return stdout


def _file(path: Path) -> dict[str, str | int]:
    identity = stable_regular_file_identity(
        path.resolve(), label="native ABI proof input"
    )
    return {
        "path": str(path.resolve()),
        "sha256": identity.sha256,
        "size": identity.size,
    }


def _require_output(label: str, observed: str, expected: str) -> None:
    if observed != expected:
        raise RuntimeError(f"{label}: {observed!r} differs from expected {expected!r}")


def measure_native_abi(request: NativeAbiRequest) -> dict[str, Any]:
    """Prepare the two ABI forms and count one local, parity-qualified cell."""
    if sys.platform not in {"darwin", "linux"} or sys.maxsize <= 2**32:
        raise ValueError("native ABI benchmark requires a 64-bit macOS or Linux host")
    if not 0 < request.iterations <= ITERATIONS or request.repeats < 3:
        raise ValueError("iterations must be 1..1000000 and repeats must be at least 3")
    counter = perf.select_counter(request.counter)
    clang_path = shutil.which("clang")
    if clang_path is None:
        raise RuntimeError(
            "clang is required for the C reference and CPython extension"
        )

    out = request.out.resolve()
    out.mkdir(parents=True, exist_ok=False)
    env = dict(perf._run_env(), LC_ALL="C")
    fixture = out / "fixture"
    shutil.copytree(FIXTURE, fixture)
    sources = {
        str(path.relative_to(fixture)): _file(path)
        for path in sorted(fixture.rglob("*"))
        if path.is_file()
    }
    script = fixture / request.boundary.script
    c_executable, library = _prepare_c_reference(
        request.boundary, fixture, out, clang_path, env
    )
    if request.boundary is Boundary.CTYPES_CALL:
        reference = perf._resolve_cpython(env)
        return _measure_ctypes(
            request,
            counter,
            out,
            env,
            script,
            library,
            c_executable,
            reference.command,
            {
                "sources": sources,
                "compiler": _file(Path(clang_path)),
                "cpython": benchmark_python_metadata(reference),
                "cpython_executable": _file(Path(reference.executable)),
                "c_library": _file(library),
            },
        )
    if request.boundary is Boundary.C_EMBEDDING:
        executable, artifacts = _prepare_embedding(
            request, script, clang_path, out, env
        )
        return _record_measurement(
            request,
            counter,
            out,
            env,
            executable,
            c_executable,
            {
                "sources": sources,
                "compiler": _file(Path(clang_path)),
                "c_library": _file(library),
                **artifacts,
            },
        )

    interpreter = perf._resolve_cpython(env)
    cpython = interpreter.command
    config = json.loads(
        _checked(
            [
                *cpython,
                "-c",
                "import json, sysconfig; print(json.dumps(["
                "sysconfig.get_path('include'), sysconfig.get_config_var('EXT_SUFFIX')]))",
            ],
            out / "cpython-config.json",
            env,
        )
    )
    include, suffix = config
    cpython_root = out / "cpython"
    cpython_package = cpython_root / "abi_probe"
    cpython_package.mkdir(parents=True)
    shutil.copy2(fixture / "abi_probe" / "__init__.py", cpython_package)
    cpython_extension = cpython_package / f"_native{suffix}"
    extension_flags = (
        ["-bundle", "-undefined", "dynamic_lookup"]
        if sys.platform == "darwin"
        else ["-shared", "-fPIC"]
    )
    _checked(
        [
            clang_path,
            "-O2",
            *extension_flags,
            "-I",
            include,
            str(fixture / "src" / "extension.c"),
            str(fixture / "src" / "kernel.c"),
            "-o",
            str(cpython_extension),
        ],
        out / "cpython-build.log",
        env,
    )

    extension_root = out / "molt-extension"
    compiler_env = dict(
        os.environ,
        PYTHONPATH=str(ROOT / "src"),
        MOLT_MODULE_ROOTS=str(extension_root),
        MOLT_EXTERNAL_STATIC_PACKAGES="abi_probe",
        MOLT_HERMETIC_MODULE_ROOTS="1",
        MOLT_KEEP_SYMBOLS="1",
    )
    lane = perf.profile_selection_for_backend(
        perf.BACKEND_LANES[request.backend], "release-output"
    )
    compiler_env.update(lane.environment())
    extension = json.loads(
        _checked(
            [
                sys.executable,
                "-m",
                "molt.cli",
                "extension",
                "build",
                "--project",
                str(fixture),
                "--out-dir",
                str(extension_root),
                "--target",
                "native",
                "--python-version",
                TARGET_PYTHON,
                "--deterministic",
                "--json",
            ],
            out / "molt-extension.log",
            compiler_env,
            timeout=900,
        )
    )["data"]
    if (
        extension["abi_tier"] != "cpython-abi"
        or extension["target_python"] != "py312"
        or extension["runtime_linkage"] != "static_link"
        or extension["object_count"] != 2
    ):
        raise RuntimeError(
            "Molt extension receipt did not bind the requested native ABI"
        )
    native_archive = _file(Path(extension["extension_artifact"]))
    if native_archive["sha256"] != extension["extension_sha256"]:
        raise RuntimeError("Molt extension bytes differ from their build receipt")
    binary = bench.prepare_molt_binary(
        str(script),
        extra_args=[
            "--backend",
            lane.codegen_backend,
            "--python-version",
            TARGET_PYTHON,
        ],
        env=compiler_env,
        build_profile="release",
        source_cwd=fixture,
    )
    if isinstance(binary, bench.MoltFailure):
        raise RuntimeError(
            f"Molt ABI program build failed: {bench.molt_failure_payload(binary)}"
        )
    try:
        problems = perf.profile_binding_problems(
            binary.build_observation,
            backend=perf.BACKEND_LANES[request.backend],
            profile=lane.runtime_profile,
            cross_target=None,
        )
        if problems:
            raise RuntimeError(f"Molt ABI program build profile differs: {problems}")
        executable = out / "molt-executable"
        shutil.copy2(binary.path, executable)
    finally:
        binary.temp_dir.cleanup()

    py_argv = [
        *cpython,
        "-c",
        CPYTHON_RUN,
        str(cpython_root),
        str(cpython_extension),
        str(script),
    ]
    return _record_measurement(
        request,
        counter,
        out,
        env,
        executable,
        c_executable,
        {
            "sources": sources,
            "compiler": _file(Path(clang_path)),
            "cpython": benchmark_python_metadata(interpreter),
            "cpython_executable": _file(Path(interpreter.executable)),
            "cpython_extension": _file(cpython_extension),
            "molt_extension": native_archive,
            "molt_build": binary.build_observation,
            "c_library": _file(library),
        },
        py_argv=py_argv,
    )


class _MeasuredCtypes(TypedDict):
    molt: Literal["qualified"]


class _RefusedCtypes(TypedDict):
    molt: Literal["unqualified"]
    reason: str
    command: list[str]
    returncode: int
    descendants_closed: bool
    diagnostic: dict[str, str | int]
    executable: dict[str, str | int]


def _measure_ctypes(
    request: NativeAbiRequest,
    counter: perf.Counter,
    out: Path,
    env: Mapping[str, str],
    script: Path,
    library: Path,
    c_executable: Path,
    cpython: Sequence[str],
    artifacts: dict[str, Any],
) -> dict[str, Any]:
    lane = perf.profile_selection_for_backend(
        perf.BACKEND_LANES[request.backend], "release-output"
    )
    compiler_env = dict(os.environ, PYTHONPATH=str(ROOT / "src"))
    compiler_env.update(lane.environment())
    executable = out / "molt-executable"
    build_command = [
        sys.executable,
        "-m",
        "molt.cli",
        "build",
        "--build-profile",
        "release",
        "--target",
        "native",
        "--backend",
        lane.codegen_backend,
        "--python-version",
        TARGET_PYTHON,
        "--capabilities",
        "ffi.unsafe",
        "--output",
        str(executable),
        "--json",
        str(script),
    ]
    build = json.loads(
        _checked(
            build_command, out / "molt-ctypes-build.log", compiler_env, timeout=900
        )
    )["data"]
    capabilities = build["capabilities"]
    if "ffi.unsafe" not in capabilities:
        raise RuntimeError("Molt ctypes build did not admit ffi.unsafe")
    observation = build["observed_toolchain"]
    problems = perf.profile_binding_problems(
        observation,
        backend=perf.BACKEND_LANES[request.backend],
        profile=lane.runtime_profile,
        cross_target=None,
    )
    if problems:
        raise RuntimeError(f"Molt ctypes build profile differs: {problems}")
    actual_executable = _file(executable)
    if actual_executable["sha256"] != observation["artifact"]["identity"]["sha256"]:
        raise RuntimeError("Molt ctypes executable differs from its build observation")

    probe_command = [str(executable), str(library), "0"]
    probe = harness_memory_guard.guarded_completed_process(
        probe_command, prefix="MOLT_BENCH", env=env, cwd=ROOT, text=True, timeout=60
    )
    stdout, stderr = probe.stdout or "", probe.child_stderr or ""
    probe_log = out / "molt-ctypes-probe.log"
    probe_log.write_text(stdout + stderr, encoding="utf-8")
    if (
        probe.timed_out
        or probe.infrastructure_failure
        or probe.violation
        or probe.cancelled
        or probe.guard_signal
        or probe.orphaned_process_groups
        or probe.descendants_closed is not True
    ):
        raise RuntimeError(f"Molt ctypes probe infrastructure failure; see {probe_log}")

    qualification: _MeasuredCtypes | _RefusedCtypes = {"molt": "qualified"}
    count_executable: Path | None = executable
    if probe.returncode == 0 and probe.child_returncode == 0:
        _require_output(
            "Molt ctypes stdout", stdout, request.boundary.expected_output(0)
        )
        _require_output("Molt ctypes stderr", stderr, "")
    elif (
        probe.returncode == probe.child_returncode == 1
        and not stdout
        and stderr.rstrip().endswith(
            "AttributeError: module 'ctypes' has no attribute 'CDLL'"
        )
    ):
        count_executable = None
        qualification = {
            "molt": "unqualified",
            "reason": "ctypes.CDLL unavailable under ffi.unsafe",
            "command": probe_command,
            "returncode": probe.child_returncode,
            "descendants_closed": probe.descendants_closed,
            "diagnostic": _file(probe_log),
            "executable": actual_executable,
        }
    else:
        raise RuntimeError(f"Molt ctypes probe failed; see {probe_log}")
    return _record_measurement(
        request,
        counter,
        out,
        env,
        count_executable,
        c_executable,
        {
            **artifacts,
            "capabilities": capabilities,
            "finding": "HF-621",
            "molt_build": observation,
            "molt_build_command": build_command,
            "qualification": qualification,
        },
        py_argv=[*cpython, str(script), str(library)],
        molt_args=[str(library)],
    )


def _prepare_c_reference(
    boundary: Boundary,
    fixture: Path,
    out: Path,
    clang_path: str,
    env: Mapping[str, str],
) -> tuple[Path, Path]:
    kernel, reference = (fixture / "src" / name for name in boundary.c_files)
    library = out / (
        "libabi_probe.dylib" if sys.platform == "darwin" else "libabi_probe.so"
    )
    library_flags = (
        ["-dynamiclib", "-Wl,-install_name,@rpath/libabi_probe.dylib"]
        if sys.platform == "darwin"
        else ["-shared", "-fPIC", "-Wl,-soname,libabi_probe.so"]
    )
    _checked(
        [clang_path, "-O2", *library_flags, str(kernel), "-o", str(library)],
        out / "c-library-build.log",
        env,
    )
    c_executable = out / "c-reference"
    rpath = "@loader_path" if sys.platform == "darwin" else "$ORIGIN"
    _checked(
        [
            clang_path,
            "-O2",
            *(["-DABI_PROBE_REFERENCE=1"] if boundary is Boundary.C_EMBEDDING else []),
            str(reference),
            "-L",
            str(out),
            "-labi_probe",
            f"-Wl,-rpath,{rpath}",
            "-o",
            str(c_executable),
        ],
        out / "c-reference-build.log",
        env,
    )

    return c_executable, library


def _prepare_embedding(
    request: NativeAbiRequest,
    script: Path,
    clang_path: str,
    out: Path,
    env: Mapping[str, str],
) -> tuple[Path, dict[str, Any]]:
    lane = perf.profile_selection_for_backend(
        perf.BACKEND_LANES[request.backend], "release-output"
    )
    compiler_env = dict(os.environ, PYTHONPATH=str(ROOT / "src"))
    compiler_env.update(lane.environment())
    build_command = [
        sys.executable,
        "-m",
        "molt.cli",
        "build",
        "--backend",
        lane.codegen_backend,
        "--build-profile",
        "release",
        "--python-version",
        TARGET_PYTHON,
        "--json",
        str(script),
    ]
    native_bin = out / "bootstrap-reference"
    reference = json.loads(
        _checked(
            [*build_command, "--output", str(native_bin)],
            out / "bootstrap-reference.log",
            compiler_env,
            timeout=900,
        )
    )["data"]["observed_toolchain"]
    problems = perf.profile_binding_problems(
        reference,
        backend=perf.BACKEND_LANES[request.backend],
        profile=lane.runtime_profile,
        cross_target=None,
    )
    if problems:
        raise RuntimeError(f"embedding runtime selection differs: {problems}")
    runtime = Path(reference["runtime"]["path"])
    runtime_identity = _file(runtime)
    if runtime_identity["sha256"] != reference["runtime"]["identity"]["sha256"]:
        raise RuntimeError(
            "embedding runtime changed from its admitted build observation"
        )

    bootstrap = out / "bootstrap.o"
    object_build = json.loads(
        _checked(
            [*build_command, "--emit", "obj", "--output", str(bootstrap)],
            out / "bootstrap-object.log",
            compiler_env,
            timeout=900,
        )
    )["data"]["observed_toolchain"]
    if (
        object_build["compiler"]["identity"] != reference["compiler"]["identity"]
        or object_build["selected_profiles"] != reference["selected_profiles"]
    ):
        raise RuntimeError(
            "embedding object and runtime builds used different compiler coordinates"
        )
    bootstrap_identity = _file(bootstrap)
    if bootstrap_identity["sha256"] != object_build["artifact"]["identity"]["sha256"]:
        raise RuntimeError(
            "embedding object changed from its admitted build observation"
        )

    target = resolve_native_target_spec(None)
    facts = read_native_link_dependency_manifest(
        runtime, target_triple=target.cargo_target, cargo_profile=lane.runtime_profile
    )
    flags = native_link_flags_from_manifest(
        facts, object_format=target.object_format.value, runtime_lib=runtime
    )
    if target.os == "macos":
        # Clang supplies libSystem; the manifest retains its Rust link requirement.
        flags = [flag for flag in flags if flag != "-lSystem"]
    _append_darwin_runtime_frameworks(flags, target=target)
    executable = out / "molt-executable"
    _checked(
        [
            clang_path,
            "-O2",
            "-I",
            str(ROOT / "include"),
            str(script.parent / "src" / "embedding.c"),
            str(bootstrap),
            str(runtime),
            *flags,
            "-o",
            str(executable),
        ],
        out / "embedding-link.log",
        env,
    )
    return executable, {
        "molt_build": reference,
        "molt_embedding_object_build": object_build,
        "molt_embedding_runtime": runtime_identity,
        "molt_embedding_object": bootstrap_identity,
        "molt_c_api_header": _file(ROOT / "include" / "molt" / "molt.h"),
    }


def _record_measurement(
    request: NativeAbiRequest,
    counter: perf.Counter,
    out: Path,
    env: Mapping[str, str],
    executable: Path | None,
    c_executable: Path,
    artifacts: dict[str, Any],
    *,
    py_argv: list[str] | None = None,
    molt_args: Sequence[str] = (),
) -> dict[str, Any]:
    commands: dict[str, list[str]] = {"c": [str(c_executable)]}
    if executable is not None:
        commands["molt"] = [str(executable), *molt_args]
    if py_argv is not None:
        commands["cpython"] = py_argv
    controls = {}
    for name, argv in commands.items():
        if name == "c":
            continue
        observed = _checked(
            [*argv, "--negative"], out / f"oracle-{name}-negative.log", env
        )
        _require_output(f"{name} negative", observed, "rejected\n")
        controls[name] = observed
    samples: dict[str, dict[int, list[dict[str, Any]]]] = {
        name: {0: [], request.iterations: []} for name in commands
    }
    for n in (0, request.iterations):
        expected = request.boundary.expected_output(n)
        for repetition in range(request.repeats + 1):
            # The first round warms both binaries. Alternate order thereafter.
            order = (
                tuple(commands) if repetition % 2 == 0 else tuple(reversed(commands))
            )
            for name in order:
                outcome = perf.observe(
                    counter,
                    [*commands[name], str(n)],
                    out / f"count-{name}-{n}-{repetition}",
                    env,
                    60.0,
                )
                if isinstance(outcome, perf.ProgramFailed):
                    raise RuntimeError(f"{name} N={n}: {outcome.detail}")
                observation = outcome.observation
                _require_output(
                    f"{name} N={n} sample {repetition}", observation.stdout, expected
                )
                _require_output(f"{name} stderr", observation.stderr, "")
                if repetition:
                    samples[name][n].append(asdict(observation))

    per_call = {
        name: [
            (full["instructions"] - empty["instructions"]) / request.iterations
            for empty, full in zip(rows[0], rows[request.iterations], strict=True)
        ]
        for name, rows in samples.items()
    }
    if any(value <= 0 for values in per_call.values() for value in values):
        raise RuntimeError(
            "instruction slope must be positive for each measured subject"
        )
    record = {
        "schema": "molt.native-abi-benchmark.v1",
        "boundary": request.boundary.value,
        "instrument": {
            path: _file(ROOT / path)["sha256"]
            for path in (*perf.INSTRUMENT, "tools/benchmark_native_abi.py")
        },
        "backend": request.backend,
        "counter": counter.value,
        "platform": platform.platform(),
        "iterations": request.iterations,
        "controls": controls,
        "comparison_scope": (
            "signed scalar work; public handle allocation and lifecycle belong to the Molt subject"
            if request.boundary is Boundary.C_EMBEDDING
            else "same scalar work; Python subjects include object conversion and dispatch"
        ),
        **artifacts,
        "executables": {name: _file(Path(argv[0])) for name, argv in commands.items()},
        "samples": samples,
        "median_instructions_per_call": {
            name: statistics.median(values) for name, values in per_call.items()
        },
    }
    atomic_write_bytes(
        out / "record.json", (json.dumps(record, indent=2) + "\n").encode()
    )
    return record


def configure_parser(parser: argparse.ArgumentParser) -> None:
    parser.add_argument("boundary", type=Boundary, choices=tuple(Boundary))
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument(
        "--backend", choices=tuple(perf.BACKEND_LANES), default="cranelift"
    )
    parser.add_argument("--counter", default="auto")
    parser.add_argument("--iterations", type=int, default=ITERATIONS)
    parser.add_argument("--repeats", type=int, default=5)


def run(args: argparse.Namespace) -> int:
    request = NativeAbiRequest(
        boundary=args.boundary,
        out=args.out,
        backend=args.backend,
        counter=args.counter,
        iterations=args.iterations,
        repeats=args.repeats,
    )
    record = measure_native_abi(request)
    print(json.dumps(record["median_instructions_per_call"], sort_keys=True))
    return 0


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    configure_parser(parser)
    raise SystemExit(run(parser.parse_args()))
