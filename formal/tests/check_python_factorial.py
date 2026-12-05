"""Replay bounded exact-integer factorial and CPython's LP64 overflow boundary."""
from contextlib import redirect_stdout
from io import StringIO
import json
from pathlib import Path
import struct
import sys
import tempfile

from conformance_evidence import (
    BinaryWitness,
    CapturedWitness,
    compare_rows,
    read_reply,
    record_reference_pass,
    require_equal,
)

OP = "math.factorial_exact_lp64"
OBS = "math.factorial-exact-bounded-lp64"


def main() -> None:
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_factorial.py /path/to/python_spec")
    if struct.calcsize("@l") != 8:
        print("Skipping math.factorial LP64 reference replay: C long is not 64 bits")
        return

    script = Path(__file__).resolve()
    model = script.parents[1] / "lean/MoltPython/Spec"
    fixture = script.parents[2] / "tests/differential/stdlib/math_factorial_exact_bounded.py"
    snapshot = CapturedWitness.read(fixture)
    binary = BinaryWitness.read(sys.argv[1])
    oracle_binary = BinaryWitness.read(sys.executable)
    checker = binary.path
    inputs, expected = [], []

    def capture(n, outcome):
        inputs.append(n)
        expected.append(outcome)

    with redirect_stdout(StringIO()):
        namespace = snapshot.namespace({"capture_factorial": capture})
    fixture_count = len(inputs)
    require_equal(checker, OP, "fixture count", 277, fixture_count)

    # Oracle-only: the product must not run these until its early overflow
    # guard exists. None of these inputs enters CPython's factorial loop.
    for n in (2**63, 2**63 + 1, 2**64 - 1, 2**64, 2**127, 2**256 - 1):
        capture(n, namespace["observe_factorial"](n))

    malformed = [
        True, False, 1.0, 1.5, "1", None, [1], {"n": 1},
        257, 2**63 - 1, 2**256, -(2**256),
    ]

    with tempfile.TemporaryDirectory(prefix="molt-factorial-") as temp:
        request = Path(temp) / "request.json"

        def run(rows):
            request.write_text(
                json.dumps({"version": 1, "operation": OP, "inputs": rows}),
                encoding="utf-8",
            )
            return binary.run([request], capture_output=True, text=True, timeout=15)

        actual = read_reply(checker, OP, run(inputs), len(inputs))
        compare_rows(checker, OP, inputs, expected, actual)
        for bad in malformed:
            result = run([0, bad])
            require_equal(checker, OP, bad, 2, result.returncode, kind="protocol_error")
            require_equal(checker, OP, bad, "", result.stdout, kind="protocol_output")

    record_reference_pass(
        # The exact fixture receipt must not credit the six supplemental CPython-only rows.
        checker, OP, inputs[:fixture_count], expected[:fixture_count], actual[:fixture_count],
        [script, script.with_name("conformance_evidence.py"), fixture,
         model / "Main.lean", model / "Factorial.lean", model / "CombinatorialSelection.lean"],
        executed_fixture=fixture, executed_fixture_sha256=snapshot.digest,
        fixture_observation_id=OBS, validated_sources=(snapshot,),
        executable_witnesses=(binary, oracle_binary),
    )
    print(f"{len(inputs)} exact factorial observations matched CPython "
          f"{sys.version.split()[0]}; {len(malformed)} invalid batches rejected")


if __name__ == "__main__":
    main()
