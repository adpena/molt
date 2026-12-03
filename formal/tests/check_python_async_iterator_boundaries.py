"""Compare builtin and loop async iterator boundaries under pinned CPython."""
import contextlib
import io
import json
from pathlib import Path
import runpy
import subprocess
import sys
import tempfile

from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_async_iterator_boundaries.py /path/to/python_spec")
    checker = Path(sys.argv[1]).resolve(strict=True)
    n = sys.version_info.minor
    script = Path(__file__).resolve()
    fixtures = [script.with_name(f) for f in
                ("async_iterator_boundary_reference.py", "async_for_boundary_reference.py",
                 "async_for_await_admission_reference.py")]
    op = "builtin.async_iterator_boundaries"
    rows, expected = [], []
    for fixture, mode in zip(fixtures, ("aiter", "loop", "admission")):
        capture = io.StringIO()
        with contextlib.redirect_stdout(capture):
            runpy.run_path(str(fixture), run_name="__main__")
        for line in capture.getvalue().splitlines():
            observation = json.loads(line)
            scenario, *values = observation
            if mode == "aiter" and len(values) == 4:
                rows.append({"minor": n, "route": "anext", "case": scenario, "default": values[0]})
                expected.append(values[1:])
            else:
                rows.append({"minor": n, "route": mode, "case": scenario, "qualified": False})
                expected.append(values[0] if mode == "loop" else values)
    next_fixtures = [script.with_name("anext_descriptor_reference.py"),
                     script.with_name("anext_descriptor_diagnostics.py")]
    for i, fixture in enumerate(next_fixtures):
        capture = io.StringIO()
        with contextlib.redirect_stdout(capture):
            runpy.run_path(str(fixture), run_name="__main__")
        for line in capture.getvalue().splitlines():
            label, scenario, *observations = json.loads(line)
            if i == 0:
                rows.append({"minor": n, "route": "next-descriptor", "case": scenario, "call": label})
            else:
                slot, *observations = observations
                rows.append({"minor": n, "route": "next-descriptor-diagnostic",
                             "case": label, "name": scenario, "slot": slot})
            expected.append(observations)
    wrapper_fixture = script.with_name("anext_default_reentry_reference.py")
    capture = io.StringIO()
    with contextlib.redirect_stdout(capture):
        runpy.run_path(str(wrapper_fixture), run_name="__main__")
    for line in capture.getvalue().splitlines():
        scenario, default, *observations = json.loads(line)
        rows.append({"minor": n, "route": "anext-wrapper", "case": scenario, "default": default})
        expected.append(observations)
    wrapper_reuse_fixture = script.with_name("anext_default_wrapper_reuse_reference.py")
    capture = io.StringIO()
    with contextlib.redirect_stdout(capture):
        runpy.run_path(str(wrapper_reuse_fixture), run_name="__main__")
    for line in capture.getvalue().splitlines():
        scenario, *observations = json.loads(line)
        rows.append({"minor": n, "route": "anext-wrapper-reuse", "case": scenario})
        expected.append(observations)
    # Scope names are a CPython-versioned observation, not a normalization.
    capture = io.StringIO()
    with contextlib.redirect_stdout(capture):
        runpy.run_path(str(fixtures[0]), run_name="boundary_fixture")
    for line in capture.getvalue().splitlines():
        scenario, *values = json.loads(line)
        if scenario in ("candidate-next-missing", "awaitable-hook"):
            rows.append({"minor": n, "route": "aiter", "case": scenario, "qualified": True})
            expected.append(values)
    with tempfile.TemporaryDirectory(prefix="molt-async-iteration-boundary-") as folder:
        request = Path(folder) / "request.json"

        def run(data):
            request.write_text(json.dumps({"version": 1, "operation": op, "inputs": data}), encoding="utf-8")
            return subprocess.run([checker, request], capture_output=True, text=True, timeout=20)

        actual = read_reply(checker, op, run(rows), len(rows))
        compare_rows(checker, op, rows, expected, actual)
        for key, value in (("minor", 16), ("case", "unmodeled"), ("route", "fallback")):
            invalid = dict(rows[0], **{key: value})
            require_equal(checker, op, invalid, 2, run([invalid]).returncode, kind="protocol_error")
    src = script.parents[1] / "lean/MoltPython/Spec"
    record_reference_pass(checker, op, rows, expected, actual, [
        script, *fixtures, *next_fixtures, wrapper_fixture, wrapper_reuse_fixture, script.with_name("conformance_evidence.py"),
        src / "Main.lean", src / "AsyncIterationBoundary.lean",
    ])
    print(f"{len(rows)} async iterator boundary observations matched CPython {sys.version.split()[0]}")


if __name__ == "__main__":
    main()
