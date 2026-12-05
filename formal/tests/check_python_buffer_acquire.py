"""Link the canonical PEP 688 acquisition fixture to the Lean buffer model."""

from itertools import product
import json
from pathlib import Path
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
    require_unique_json_keys,
)

OPERATION = "buffer.acquire"
OBSERVATION = "buffer.special-acquire-admission"
FIXTURE = "tests/differential/basic/memoryview_acquire_protocol.py"
MODEL = "formal/lean/MoltPython/Spec/BufferCustody.lean"
CHECKER = "formal/tests/check_python_buffer_acquire.py"


def capture(root, oracle):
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
        raise RuntimeError("buffer acquisition fixture/index identity changed")
    run = oracle.run(
        ["-I", "-"], input=fixture.source, capture_output=True, check=True, timeout=20
    )
    if run.stderr:
        raise RuntimeError("unexpected buffer acquisition stderr")
    returned = json.loads(run.stdout, object_pairs_hook=require_unique_json_keys)
    rows = [
        {"kind": kind, "return_kind": ret}
        for kind, ret in product(
            ("ordinary", "descriptor", "descriptor-raises", "instance", "noncallable"),
            ("view", "released-view", "bytes", "raises"),
        )
    ]
    if (
        type(returned) is not list
        or len(returned) != len(rows)
        or any(type(pair) is not list or len(pair) != 2 for pair in returned)
        or [pair[0] for pair in returned] != rows
    ):
        raise RuntimeError("buffer acquisition fixture changed schema or coordinates")
    return index, fixture, rows, [pair[1] for pair in returned]


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage: check_python_buffer_acquire.py /path/to/python_spec")
    script = Path(__file__).resolve()
    root = script.parents[2]
    model = BinaryWitness.read(Path(sys.argv[1]).resolve(strict=True))
    oracle = BinaryWitness.read(sys.executable)
    index, fixture, rows, expected = capture(root, oracle)
    with tempfile.TemporaryDirectory(prefix="molt-buffer-acquire-") as d:
        request = Path(d) / "request.json"

        def run(inputs):
            request.write_text(
                json.dumps({"version": 1, "operation": OPERATION, "inputs": inputs}),
                encoding="utf-8",
            )
            return model.run([request], capture_output=True, text=True, timeout=20)

        actual = read_reply(model.path, OPERATION, run(rows), len(rows))
        compare_rows(model.path, OPERATION, rows, expected, actual)
        for change in (
            {"kind": "invalid"},
            {"return_kind": True},
            {"return_kind": "unknown"},
        ):
            row = rows[0] | change
            require_equal(
                model.path, OPERATION, row, 2, run([row]).returncode, kind="protocol_error"
            )
    record_reference_pass(
        model.path,
        OPERATION,
        rows,
        expected,
        actual,
        [
            script,
            fixture.path,
            index.path,
            script.with_name("conformance_evidence.py"),
            root / "formal/lean/MoltPython/Spec/Main.lean",
            root / MODEL,
        ],
        executed_fixture=fixture.path,
        executed_fixture_sha256=fixture.digest,
        fixture_observation_id=OBSERVATION,
        validated_sources=(fixture, index),
        executable_witnesses=(model, oracle),
    )
    print(f"{len(rows)} linked {OPERATION} observations matched CPython {sys.version.split()[0]}")


if __name__ == "__main__":
    main()
