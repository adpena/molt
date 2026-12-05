"""Differential check of tab expansion over exact bytes and bytearray values."""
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

OP = "bytes.expandtabs_columns"
OBSERVATION = "bytes-expandtabs-columns"


def main() -> None:
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage: check_python_binary_expandtabs.py /path/to/python_spec")
    script = Path(__file__).resolve()
    model = script.parents[1] / "lean/MoltPython/Spec"
    checker = Path(sys.argv[1]).resolve(strict=True)
    fixture = script.parents[2] / "tests/differential/basic/binary_expandtabs_columns.py"
    snapshot = CapturedWitness.read(fixture)
    captured = []
    with redirect_stdout(StringIO()):
        snapshot.namespace({"capture_expandtabs": lambda row, observed: captured.append((row, observed))})
    require_equal(checker, OP, "fixture case count", 216, len(captured))
    cases, expected = map(list, zip(*captured, strict=True))
    with tempfile.TemporaryDirectory(prefix="molt-binary-expandtabs-") as temp:
        request = Path(temp) / "request.json"

        def run(rows):
            request.write_text(json.dumps({"version": 1, "operation": OP, "inputs": rows}), encoding="utf-8")
            return subprocess.run([checker, request], check=False, capture_output=True, text=True, timeout=30)

        actual = read_reply(checker, OP, run(cases), len(cases))
        compare_rows(checker, OP, cases, expected, actual)
        bad_cases = (
            {"kind": "str"}, {"data": [256]}, {"data": [-1]}, {"data": [True]},
            {"data": [9] * 65}, {"tabsize": 65}, {"tabsize": -65}, {"tabsize": True},
        )
        for update in bad_cases:
            row = {"kind": "bytes", "data": [9], "tabsize": 4} | update
            result = run([row])
            require_equal(checker, OP, row, 2, result.returncode, kind="protocol_error")
            require_equal(checker, OP, row, "", result.stdout, kind="protocol_output")

    record_reference_pass(
        checker, OP, cases, expected, actual,
        [script, script.with_name("conformance_evidence.py"), fixture, model / "Main.lean", model / "BinaryExpandTabs.lean"],
        executed_fixture=fixture, executed_fixture_sha256=snapshot.digest, fixture_observation_id=OBSERVATION,
        validated_sources=(snapshot,),
    )
    print(f"{len(cases)} binary expandtabs cases matched CPython {sys.version.split()[0]}; 8 wire controls passed")


if __name__ == "__main__":
    main()
