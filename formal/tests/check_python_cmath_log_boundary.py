"""Bind complex log status/control observations to pinned CPython execution."""
import json
import subprocess
import sys
import tempfile
from pathlib import Path

from conformance_evidence import (
    CapturedWitness, compare_rows, read_reply, record_reference_pass, require_equal,
)

OPERATION = "cmath.log_boundary"
OBSERVATION = "cmath.log-conversion-and-status-boundary"


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage: check_python_cmath_log_boundary.py /path/to/python_spec")
    script = Path(__file__).resolve()
    root = script.parents[2]
    model = root / "formal/lean/MoltPython/Spec"
    fixture = root / "tests/differential/stdlib/cmath_log_boundary.py"
    executable = Path(sys.argv[1]).resolve(strict=True)
    captured = CapturedWitness.read(fixture)
    ns = captured.namespace()
    rows, expected = map(list, zip(*ns["observations"](), strict=True))
    require_equal(executable, OPERATION, "row count", 240, len(rows))
    require_equal(executable, OPERATION, "explicit None, huge ints and nonzero computed divisor",
                  ["OverflowError", "OverflowError", "value"] + ["explicit-None-TypeError"] * 3,
                  ns["direct_controls"]())
    require_equal(executable, OPERATION, "real/index callbacks and exact error identity",
                  [True] * 4, ns["fallback_controls"]())
    zero = ns["stage"]("zero")
    opaque = ns["stage"]("raised", "exact-custom-error-token")
    controls = [
        {"numerator": zero, "base": opaque},
        {"numerator": opaque, "base": zero},
        {"numerator": zero, "base": {"kind": "numeric", "status": "range", "zero_output_pair": False}},
        {"numerator": zero, "base": {"kind": "numeric", "status": "range", "zero_output_pair": True}},
    ]
    control_expected = [
        {"attempts": ["x", "base"], "result": "exact-custom-error-token"},
        {"attempts": ["x"], "result": "exact-custom-error-token"},
        {"attempts": ["x", "base"], "result": "OverflowError"},
        {"attempts": ["x", "base"], "result": "ValueError"},
    ]
    malformed = [
        {}, {"numerator": zero},
        {"numerator": None, "base": None},
        {"numerator": zero, "base": {"kind": "raised", "error": ""}},
        {"numerator": zero, "base": dict(zero, zero_output_pair=0)},
        {"numerator": zero, "base": dict(zero, status="unknown")},
        {"numerator": zero, "base": {"kind": "omitted"}},
    ]
    with tempfile.TemporaryDirectory(prefix="molt-cmath-log-") as temp:
        request_path = Path(temp) / "request.json"

        def run(items):
            request_path.write_text(json.dumps({"version": 1, "operation": OPERATION, "inputs": items}),
                                    encoding="utf-8")
            return subprocess.run([executable, request_path], check=False, capture_output=True,
                                  text=True, timeout=30)

        actual = read_reply(executable, OPERATION, run(rows), len(rows))
        compare_rows(executable, OPERATION, rows, expected, actual)
        compare_rows(executable, OPERATION, controls, control_expected,
                     read_reply(executable, OPERATION, run(controls), len(controls)))
        for bad in malformed:
            res = run([bad])
            require_equal(executable, OPERATION, bad, 2, res.returncode, kind="protocol_error")
            require_equal(executable, OPERATION, bad, "", res.stdout, kind="protocol_output")
    record_reference_pass(
        executable, OPERATION, rows, expected, actual,
        [script, script.with_name("conformance_evidence.py"), fixture, model / "Main.lean",
         model / "ComplexLog.lean"], executed_fixture=fixture, executed_fixture_sha256=captured.digest,
        fixture_observation_id=OBSERVATION, validated_sources=(captured,),
    )
    print(f"{len(rows)} complex log statuses matched CPython {sys.version.split()[0]}; "
          f"{len(controls)} abstract controls and {len(malformed)} malformed requests verified")


if __name__ == "__main__":
    main()
