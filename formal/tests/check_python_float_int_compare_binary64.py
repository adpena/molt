"""Differential check for exact binary64 compared with exact Python ints."""
from contextlib import redirect_stdout
from io import StringIO
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from conformance_evidence import CapturedWitness, compare_rows, read_reply, record_reference_pass, require_equal

OPERATION = "number.float_int_compare"
OBSERVATION = "number.float-int-binary64-comparison"


def main() -> None:
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage: check_python_float_int_compare_binary64.py /path/to/python_spec")
    script = Path(__file__).resolve()
    model = script.parents[1] / "lean/MoltPython/Spec"
    checker = Path(sys.argv[1]).resolve(strict=True)
    fixture = script.parents[2] / "tests/differential/basic/float_int_compare_binary64.py"
    captured = CapturedWitness.read(fixture)
    stdout = StringIO()
    with redirect_stdout(stdout):
        captured.namespace()
    originals = [json.loads(line) for line in stdout.getvalue().splitlines()]
    rows, reference = map(list, zip(*originals, strict=True))
    require_equal(checker, OPERATION, "row count", 52, len(rows))
    with tempfile.TemporaryDirectory(prefix="molt-float-int-") as temp:
        request_path = Path(temp) / "request.json"

        def run(items):
            request_path.write_text(
                json.dumps({"version": 1, "operation": OPERATION, "inputs": items}),
                encoding="utf-8",
            )
            return subprocess.run([checker, request_path], capture_output=True, text=True, timeout=30)

        actual = read_reply(checker, OPERATION, run(rows), len(rows))
        compare_rows(checker, OPERATION, rows, reference, actual)
        for bad in ({"bits": 1 << 64, "integer": 1}, {"bits": -1, "integer": 1},
                    {"bits": 0, "integer": 1.25}, {"bits": 0}):
            require_equal(checker, OPERATION, bad, 2, run([bad]).returncode, kind="protocol_error")
    record_reference_pass(
        checker, OPERATION, rows, reference, actual,
        [script, script.with_name("conformance_evidence.py"), fixture,
         model / "Main.lean", model / "FloatIntCompare.lean"],
        executed_fixture=fixture, executed_fixture_sha256=captured.digest,
        fixture_observation_id=OBSERVATION, validated_sources=(captured,),
    )
    print(f"{len(rows)} exact mixed-number cases matched CPython {sys.version.split()[0]}; 4 invalid requests rejected")


if __name__ == "__main__":
    main()
