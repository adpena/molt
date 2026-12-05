"""Link actual post-index bytearray storage and view observations to Lean."""

import ast
from itertools import product
import json
from pathlib import Path
import struct
import sys
import tempfile
import tomllib

from conformance_evidence import (
    BinaryWitness,
    CapturedWitness,
    compare_rows,
    read_reply,
    record_reference_pass,
    require_equal,
)

OPERATION = "sequence.bytearray_repeat_storage"
OBSERVATION = "sequence.bytearray-repeat-storage"
FIXTURE = "tests/differential/basic/bytearray_repeat_storage.py"
MODEL = "formal/lean/MoltPython/Spec/SequenceRepeatAdmission.lean"
CHECKER = "formal/tests/check_python_bytearray_repeat.py"
ROUTES = ("left", "right", "syntax", "bound")
MODES = (
    "append",
    "append_raise",
    "export",
    "release",
    "export_same_size",
    "export_clear",
    "empty_export_clear",
    "product_overflow",
    "exported_product_overflow",
    "exported_count_overflow",
)


def observe(root, oracle):
    index = CapturedWitness.read(root / "formal/python_spec_observations.toml")
    fixture = CapturedWitness.read(root / FIXTURE)
    (entry,) = [
        row
        for row in tomllib.loads(index.source.decode())["fixtures"]
        if row["path"] == FIXTURE
    ]
    if entry["sha256"] != fixture.digest or sum(
        record["id"] == OBSERVATION
        and record.get("reference_operation") == OPERATION
        and record.get("reference_projection") is True
        and record.get("model") == MODEL
        and record.get("checker") == CHECKER
        for record in entry["observations"]
    ) != 1:
        raise RuntimeError("bytearray repeat fixture/index identity changed")
    result = oracle.run(
        ["-I", "-"], input=fixture.source, capture_output=True, check=True, timeout=30
    )
    if result.stderr:
        raise RuntimeError("unexpected bytearray repeat fixture stderr")
    prefix = "bytearray repeat "
    bits = struct.calcsize("P") * 8
    if bits not in {32, 64} or sys.maxsize != (1 << (bits - 1)) - 1:
        raise RuntimeError("unsupported bytearray repeat oracle width")
    cases = product((False, True), ROUTES, MODES)
    requests, expected = [], []
    for (passive, route, mode), line in zip(
        cases, result.stdout.decode().splitlines(), strict=True
    ):
        if not line.startswith(prefix):
            raise RuntimeError("unexpected bytearray repeat output")
        row = ast.literal_eval(line[len(prefix) :])
        if (
            type(row) is not tuple
            or len(row) != 4
            or type(row[0]) is not bool
            or row[:3] != (passive, route, mode)
        ):
            raise RuntimeError("bytearray repeat changed coordinate")
        requests.append(
            {"passive": passive, "route": route, "mode": mode, "pointer_bits": bits}
        )
        expected.append(row[3])
    return index, fixture, requests, expected


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage: check_python_bytearray_repeat.py /path/to/python_spec")
    script = Path(__file__).resolve()
    root = script.parents[2]
    model = BinaryWitness.read(Path(sys.argv[1]).resolve(strict=True))
    oracle = BinaryWitness.read(sys.executable)
    index, fixture, cases, expected = observe(root, oracle)
    with tempfile.TemporaryDirectory(prefix="molt-bytearray-repeat-") as tmp:
        request = Path(tmp) / "request.json"

        def run(inputs):
            request.write_text(
                json.dumps({"version": 1, "operation": OPERATION, "inputs": inputs})
            )
            return model.run([request], capture_output=True, text=True, timeout=30)

        actual = read_reply(model.path, OPERATION, run(cases), len(cases))
        compare_rows(model.path, OPERATION, cases, expected, actual)
        for change in (
            {"pointer_bits": 128},
            {"route": "unknown"},
            {"mode": "unknown"},
            {"passive": 0},
        ):
            row = cases[0] | change
            require_equal(
                model.path,
                OPERATION,
                row,
                2,
                run([row]).returncode,
                kind="protocol_error",
            )
    record_reference_pass(
        model.path,
        OPERATION,
        cases,
        expected,
        actual,
        [
            script,
            fixture.path,
            index.path,
            root / MODEL,
            script.with_name("conformance_evidence.py"),
            root / "formal/lean/MoltPython/Spec/Main.lean",
        ],
        executed_fixture=fixture.path,
        executed_fixture_sha256=fixture.digest,
        fixture_observation_id=OBSERVATION,
        validated_sources=(fixture, index),
        executable_witnesses=(model, oracle),
    )
    print(f"{len(cases)} linked {OPERATION} observations matched CPython {sys.version.split()[0]}")


if __name__ == "__main__":
    main()
