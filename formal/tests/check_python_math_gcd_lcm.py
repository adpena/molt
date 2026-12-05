"""Compare Lean's exact integer gcd/lcm with all observed CPython outputs."""
import json
import subprocess
import sys
import tempfile
from contextlib import redirect_stdout
from io import StringIO
from pathlib import Path

from conformance_evidence import (
    CapturedWitness,
    compare_rows,
    read_reply,
    record_reference_pass,
    require_equal,
)

OP = "math.gcd_lcm_exact_ints"
OBS = "math.gcd-lcm-exact-ints"


def main() -> None:
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage: check_python_math_gcd_lcm.py /path/to/python_spec")
    script = Path(__file__).resolve()
    model = script.parents[1] / "lean/MoltPython/Spec"
    checker = Path(sys.argv[1]).resolve(strict=True)
    fixture = script.parents[2] / "tests/differential/stdlib/math_gcd_lcm_exact_ints.py"
    snapshot = CapturedWitness.read(fixture)
    inputs, expected = [], []

    def capture(values, result):
        inputs.append(values)
        expected.append(result)

    with redirect_stdout(StringIO()):
        snapshot.namespace({"capture_gcd_lcm": capture})
    require_equal(checker, OP, "case count", 341, len(inputs))
    require_equal(checker, OP, "empty inputs", [], inputs[0])
    with tempfile.TemporaryDirectory(prefix="molt-gcd-lcm-") as temp:
        request = Path(temp) / "request.json"

        def run(rows):
            request.write_text(json.dumps({"version": 1, "operation": OP, "inputs": rows}), encoding="utf-8")
            return subprocess.run([checker, request], check=False, capture_output=True, text=True, timeout=30)

        actual = read_reply(checker, OP, run(inputs), len(inputs))
        compare_rows(checker, OP, inputs, expected, actual)
        for bad in ([2, True], 42, ["6"], [3.5], {}, [None]):
            result = run([[1, 2], bad])
            require_equal(checker, OP, bad, 2, result.returncode, kind="protocol_error")
            require_equal(checker, OP, bad, "", result.stdout, kind="protocol_output")

    record_reference_pass(
        checker, OP, inputs, expected, actual,
        [script, script.with_name("conformance_evidence.py"), fixture, model / "Main.lean", model / "GcdLcm.lean"],
        executed_fixture=fixture, executed_fixture_sha256=snapshot.digest, fixture_observation_id=OBS,
        validated_sources=(snapshot,),
    )
    print(f"{len(inputs)} exact gcd/lcm observations matched CPython {sys.version.split()[0]}; 6 controls passed")


if __name__ == "__main__":
    main()
