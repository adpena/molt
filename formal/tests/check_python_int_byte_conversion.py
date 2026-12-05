"""Check exact fixed-width integer/byte arithmetic against pinned CPython."""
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

OP = "number.int_byte_conversion"
OBSERVATION = "int-byte-conversion-exact"


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage: check_python_int_byte_conversion.py /path/to/python_spec")
    script = Path(__file__).resolve()
    model = script.parents[1] / "lean/MoltPython/Spec"
    checker = Path(sys.argv[1]).resolve(strict=True)
    fixture = script.parents[2] / "tests/differential/basic/int_byte_conversion.py"
    snapshot = CapturedWitness.read(fixture)
    cases, expected = [], []

    def capture(row, result):
        cases.append(row)
        expected.append(result)

    with redirect_stdout(StringIO()):
        snapshot.namespace({"capture_int_bytes": capture})
    require_equal(checker, OP, "witness case count", 1488, len(cases))
    with tempfile.TemporaryDirectory(prefix="molt-int-byte-conversion-") as temp:
        request = Path(temp) / "request.json"

        def run(rows):
            request.write_text(
                json.dumps({"version": 1, "operation": OP, "inputs": rows}), encoding="utf-8"
            )
            return subprocess.run([checker, request], check=False, capture_output=True,
                                  text=True, timeout=45)

        actual = read_reply(checker, OP, run(cases), len(cases))
        compare_rows(checker, OP, cases, expected, actual)
        invalid = [
            cases[0] | {"width": -1},
            cases[0] | {"width": 33},
            cases[0] | {"value": 256 ** 33},
            cases[0] | {"value": True},
            cases[0] | {"python_minor": 11},
            cases[0] | {"order": "native"},
            cases[0] | {"kind": "other"},
            {"kind": "from", "data": [256], "order": "little", "signed": False},
            {"kind": "from", "data": [True], "order": "big", "signed": True},
        ]
        for bad in invalid:
            result = run([cases[0], bad])
            require_equal(checker, OP, bad, 2, result.returncode, kind="protocol_error")
            require_equal(checker, OP, bad, "", result.stdout, kind="protocol_output")

    record_reference_pass(
        checker, OP, cases, expected, actual,
        [script, script.with_name("conformance_evidence.py"), fixture,
         model / "Main.lean", model / "IntByteConversion.lean"],
        executed_fixture=fixture, executed_fixture_sha256=snapshot.digest,
        fixture_observation_id=OBSERVATION, validated_sources=(snapshot,),
    )
    print(f"{len(cases)} exact integer byte cases matched CPython {sys.version.split()[0]}; "
          "9 wire controls passed")


if __name__ == "__main__":
    main()
