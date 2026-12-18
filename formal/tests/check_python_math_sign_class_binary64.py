"""Compare fixed binary64 word operations with the public CPython math entry points."""
import json
import subprocess
import sys
import tempfile
from pathlib import Path

from conformance_evidence import (
    CapturedWitness, compare_rows, read_reply, record_reference_pass, require_equal,
)

OPERATION = "math.sign_class_binary64"
OBSERVATION = "math.binary64-sign-and-class"


def main() -> None:
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage: check_python_math_sign_class_binary64.py /path/to/python_spec")
    script = Path(__file__).resolve()
    model = script.parents[1] / "lean/MoltPython/Spec"
    checker = Path(sys.argv[1]).resolve(strict=True)
    fixture = script.parents[2] / "tests/differential/stdlib/math_sign_class_binary64.py"
    captured = CapturedWitness.read(fixture)
    values = list(captured.namespace()["observations"](True))
    rows, reference = map(list, zip(*values, strict=True))
    require_equal(checker, OPERATION, "row count", 10816, len(rows))
    rejected = [
        {"value": -1, "donor": 0}, {"value": 0, "donor": 1 << 64},
        {"value": True, "donor": 0}, {"value": 0}, {},
        {"value": 0x7FF0000000000001, "donor": 0},
        {"value": 0, "donor": 0xFFF0000000000001},
    ]
    with tempfile.TemporaryDirectory(prefix="molt-sign-class-") as temp:
        request_path = Path(temp) / "request.json"

        def run(items):
            request_path.write_text(json.dumps({"version": 1, "operation": OPERATION, "inputs": items}), encoding="utf-8")
            return subprocess.run([checker, request_path], check=False, capture_output=True, text=True, timeout=30)

        actual = []
        for index in range(0, len(rows), 256):
            batch = rows[index:index + 256]
            actual.extend(read_reply(checker, OPERATION, run(batch), len(batch)))
        compare_rows(checker, OPERATION, rows, reference, actual)
        for bad in rejected:
            result = run([bad])
            require_equal(checker, OPERATION, bad, 2, result.returncode, kind="protocol_error")
            require_equal(checker, OPERATION, bad, "", result.stdout, kind="protocol_output")
    record_reference_pass(
        checker, OPERATION, rows, reference, actual,
        [script, script.with_name("conformance_evidence.py"), fixture, model / "Main.lean",
         model / "FloatSignClass.lean", model / "FloatFmod.lean"],
        executed_fixture=fixture, executed_fixture_sha256=captured.digest,
        fixture_observation_id=OBSERVATION, validated_sources=(captured,),
    )
    print(f"{len(rows)} binary64 sign/class observations matched CPython {sys.version.split()[0]}; {len(rejected)} invalid requests rejected")


if __name__ == "__main__":
    main()
