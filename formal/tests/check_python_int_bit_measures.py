"""Differential check for exact Python integer bit length and population count."""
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

OPERATION = "number.int_bit_measures"
OBSERVATION = "number.int-bit-measures"


def main() -> None:
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage: check_python_int_bit_measures.py /path/to/python_spec")
    script = Path(__file__).resolve()
    model = script.parents[1] / "lean/MoltPython/Spec"
    checker = Path(sys.argv[1]).resolve(strict=True)
    fixture = script.parents[2] / "tests/differential/basic/int_bit_measures.py"
    captured = CapturedWitness.read(fixture)
    stdout = StringIO()
    with redirect_stdout(stdout):
        captured.namespace()
    originals = [json.loads(line) for line in stdout.getvalue().splitlines()]
    rows, reference = map(list, zip(*originals, strict=True))
    require_equal(checker, OPERATION, "row count", 121, len(rows))
    with tempfile.TemporaryDirectory(prefix="molt-int-bit-measures-") as temp:
        request_path = Path(temp) / "request.json"

        def run(items):
            request_path.write_text(
                json.dumps({"version": 1, "operation": OPERATION, "inputs": items}),
                encoding="utf-8",
            )
            return subprocess.run([checker, request_path], check=False, capture_output=True, text=True, timeout=30)

        actual = read_reply(checker, OPERATION, run(rows), len(rows))
        compare_rows(checker, OPERATION, rows, reference, actual)
        for bad in ({"value": 1 << 256}, {"value": -(1 << 256)}, {"value": True}, {"value": "12"}, {}):
            result = run([bad])
            require_equal(checker, OPERATION, bad, 2, result.returncode, kind="protocol_error")
            require_equal(checker, OPERATION, bad, "", result.stdout, kind="protocol_output")
    record_reference_pass(
        checker, OPERATION, rows, reference, actual,
        [script, script.with_name("conformance_evidence.py"), fixture,
         model / "Main.lean", model / "IntBitMeasures.lean"],
        executed_fixture=fixture, executed_fixture_sha256=captured.digest,
        fixture_observation_id=OBSERVATION, validated_sources=(captured,),
    )
    print(f"{len(rows)} exact integer bit-measure cases matched CPython {sys.version.split()[0]}; 5 invalid requests rejected")


if __name__ == "__main__":
    main()
