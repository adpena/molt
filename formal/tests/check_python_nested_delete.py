"""Compare the exact nested-delete differential program with executable Lean."""

import json
import sys
import tempfile
import tomllib
from itertools import product
from pathlib import Path

from conformance_evidence import (
    BinaryWitness,
    CapturedWitness,
    compare_rows,
    read_reply,
    record_reference_pass,
    require_equal,
    require_unique_json_keys,
)

OPERATION = "syntax.nested_delete"
FIXTURE = "tests/differential/basic/nested_delete_partial_effects.py"
OBSERVATION = "delete.nested-partial-effects"
MODEL = "formal/lean/MoltPython/Spec/ControlProtocol.lean"
CHECKER = "formal/tests/check_python_nested_delete.py"


def load_fixture(root, oracle):
    index = CapturedWitness.read(root / "formal/python_spec_observations.toml")
    fixture = CapturedWitness.read(root / FIXTURE)
    declared = [
        row
        for row in tomllib.loads(index.source.decode())["fixtures"]
        if row["path"] == FIXTURE
    ]
    if (
        len(declared) != 1
        or declared[0]["sha256"] != fixture.digest
        or sum(
            obs["id"] == OBSERVATION
            and obs.get("reference_operation") == OPERATION
            and obs.get("reference_projection") is True
            and obs.get("model") == MODEL
            and obs.get("checker") == CHECKER
            for obs in declared[0]["observations"]
        )
        != 1
    ):
        raise RuntimeError("nested-delete fixture/index identity changed")
    result = oracle.run(
        ["-I", "-"], input=fixture.source, capture_output=True, check=True, timeout=20
    )
    if result.stderr:
        raise RuntimeError("unexpected nested-delete fixture stderr")
    observations = json.loads(result.stdout, object_pairs_hook=require_unique_json_keys)
    failures = [
        "none",
        "recv-head",
        "head-before",
        "head-after",
        "recv-item",
        "key",
        "item-before",
        "item-after",
        "recv-tail",
        "tail-before",
        "tail-after",
        "recv-final",
        "final-before",
        "final-after",
    ]
    cases = [list(row) for row in product(("scalar", "slice"), failures)]
    if (
        type(observations) is not list
        or len(observations) != len(cases)
        or any(
            type(pair) is not list or len(pair) != 2 or pair[0] != row
            for row, pair in zip(cases, observations, strict=True)
        )
    ):
        raise RuntimeError("nested-delete fixture changed input coverage or order")
    return (
        index,
        fixture,
        [{"access": access, "failure": failure} for access, failure in cases],
        [pair[1] for pair in observations],
    )


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit(
            "usage (CPython): check_python_nested_delete.py /path/to/python_spec"
        )
    script = Path(__file__).resolve()
    root = script.parents[2]
    model = BinaryWitness.read(Path(sys.argv[1]).resolve(strict=True))
    oracle = BinaryWitness.read(sys.executable)
    index, fixture, rows, expected = load_fixture(root, oracle)
    with tempfile.TemporaryDirectory(prefix="molt-nested-delete-") as d:
        request = Path(d) / "request.json"

        def run(data):
            request.write_text(
                json.dumps({"version": 1, "operation": OPERATION, "inputs": data}),
                encoding="utf-8",
            )
            return model.run([request], capture_output=True, text=True, timeout=20)

        reply = read_reply(model.path, OPERATION, run(rows), len(rows))
        compare_rows(model.path, OPERATION, rows, expected, reply)
        for key, value in (("access", 0), ("failure", 16), ("failure", "invalid")):
            invalid = {**rows[0], key: value}
            require_equal(
                model.path,
                OPERATION,
                invalid,
                2,
                run([invalid]).returncode,
                kind="protocol_error",
            )
    record_reference_pass(
        model.path,
        OPERATION,
        rows,
        expected,
        reply,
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
    print(
        f"{len(rows)} linked nested deletion traces matched "
        f"CPython {sys.version.split()[0]}; 3 invalid requests rejected"
    )


if __name__ == "__main__":
    main()
