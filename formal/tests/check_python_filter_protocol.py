"""Compare filter acquisition, lazy predicate effects and continuation with CPython."""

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

FIXTURE = "tests/differential/basic/filter_reduction_iterator_custody.py"
OBSERVATION = "builtin.filter-reduction-shared-cursor"


def linked_fixture(root, oracle):
    index = CapturedWitness.read(root / "formal/python_spec_observations.toml")
    fixture = CapturedWitness.read(root / FIXTURE)
    entries = [
        e
        for e in tomllib.loads(index.source.decode())["fixtures"]
        if e["path"] == FIXTURE
    ]
    if (
        len(entries) != 1
        or entries[0]["sha256"] != fixture.digest
        or sum(
            r["id"] == OBSERVATION
            and r.get("reference_operation") == "builtin.filter_reduction"
            and r.get("reference_projection") is True
            and r.get("model") == "formal/lean/MoltPython/Spec/FilterProtocol.lean"
            and r.get("checker") == "formal/tests/check_python_filter_protocol.py"
            for r in entries[0]["observations"]
        )
        != 1
    ):
        raise RuntimeError("filter reduction fixture/index identity changed")
    result = oracle.run(
        ["-I", "-"], input=fixture.source, capture_output=True, check=True, timeout=20
    )
    if result.stderr:
        raise RuntimeError("unexpected filter reduction fixture stderr")
    decoded = json.loads(result.stdout, object_pairs_hook=require_unique_json_keys)
    namespace = fixture.namespace()
    cases = namespace["linked_rows"](sys.version_info.minor)
    if (
        type(decoded) is not list
        or len(cases) != 4
        or len(decoded) != len(cases)
        or any(
            type(pair) is not list
            or len(pair) != 2
            or json.dumps(pair[0], sort_keys=True) != json.dumps(row, sort_keys=True)
            for row, pair in zip(cases, decoded, strict=True)
        )
    ):
        raise RuntimeError("filter reduction fixture changed input coverage/order/type")
    return index, fixture, namespace["observe"], cases, [pair[1] for pair in decoded]


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit(
            "usage (CPython): check_python_filter_protocol.py /path/to/python_spec"
        )
    binary = Path(sys.argv[1]).resolve(strict=True)
    script = Path(__file__).resolve()
    spec = script.parents[1] / "lean/MoltPython/Spec"
    model = BinaryWitness.read(binary)
    oracle = BinaryWitness.read(sys.executable)
    index, fixture, observe, linked_cases, linked_expected = linked_fixture(
        script.parents[2], oracle
    )
    dependencies = [
        script,
        script.with_name("conformance_evidence.py"),
        spec / "Main.lean",
        spec / "FilterProtocol.lean",
        spec / "NextProtocol.lean",
        fixture.path,
    ]
    cases = (
        ("drop", "drop", "accept"),
        ("none-item", "accept"),
        ("source-error", "accept"),
        ("source-stop", "accept"),
        ("drop", "truth-error", "accept"),
        ("drop", "truth-stop", "accept"),
        ("drop", "predicate-error", "accept"),
        ("drop", "predicate-stop", "accept"),
        ("drop", "none-item", "drop"),
    )
    patterns = ([False] * 5, [True] * 5, [False, True, True, False, True])
    minor = sys.version_info.minor
    rows = [
        dict(
            minor=minor, acquire="ok", predicate=pred, trials=trials, defaults=defaults
        )
        for pred, trials, defaults in product(
            ("none", "bool", "custom"), cases, patterns
        )
        if pred == "custom" or all(not t.startswith("predicate-") for t in trials)
    ] + [
        dict(
            minor=minor,
            acquire=acquire,
            predicate=pred,
            trials=["accept"],
            defaults=[True],
        )
        for acquire, pred in product(("error", "stop"), ("none", "bool", "custom"))
    ]
    expected = [observe(row) for row in rows]
    turns = sum(len(row[2]) for row in expected)
    operation = "builtin.filter_protocol"
    with tempfile.TemporaryDirectory(prefix="molt-filter-protocol-") as tmp:
        request = Path(tmp) / "request.json"

        def run(data):
            request.write_text(
                json.dumps({"version": 1, "operation": operation, "inputs": data}),
                encoding="utf-8",
            )
            return model.run([request], capture_output=True, text=True, timeout=20)

        actual = read_reply(binary, operation, run(rows), len(rows))
        compare_rows(binary, operation, rows, expected, actual)
        for invalid in (
            {"minor": 16},
            {"acquire": "other"},
            {"trials": ["other"]},
            {"predicate": "none", "trials": ["predicate-error"]},
        ):
            row = rows[0] | invalid
            require_equal(
                binary, operation, row, 2, run([row]).returncode, kind="protocol_error"
            )
    record_reference_pass(
        binary,
        operation,
        rows,
        expected,
        actual,
        dependencies,
        validated_sources=(fixture,),
        executable_witnesses=(model, oracle),
    )
    print(
        f"{len(rows)} filter programs and {turns} advances matched CPython {sys.version.split()[0]}"
    )
    operation = "builtin.filter_reduction"
    rows = [
        dict(
            minor=minor,
            predicate=pred,
            trials=trials,
            warm=warm,
            defaults=[False, True, False, True, False],
            restored=[True, False, True, False, True],
        )
        for pred, trials, warm in product(
            ("none", "bool", "custom"), cases, (False, True)
        )
        if pred == "custom" or all(not t.startswith("predicate-") for t in trials)
    ]
    expected = [observe(row) for row in rows]
    with tempfile.TemporaryDirectory(prefix="molt-filter-alias-") as tmp:
        request = Path(tmp) / "request.json"
        actual = read_reply(binary, operation, run(rows), len(rows))
        compare_rows(binary, operation, rows, expected, actual)
        for invalid in ({"minor": 16}, {"restored": []}, {"predicate": "invalid"}):
            row = rows[0] | invalid
            require_equal(
                binary, operation, row, 2, run([row]).returncode, kind="protocol_error"
            )
    record_reference_pass(
        binary,
        operation,
        rows,
        expected,
        actual,
        dependencies,
        validated_sources=(fixture,),
        executable_witnesses=(model, oracle),
    )
    with tempfile.TemporaryDirectory(prefix="molt-filter-linked-") as tmp:
        request = Path(tmp) / "request.json"
        linked_actual = read_reply(
            binary, operation, run(linked_cases), len(linked_cases)
        )
        compare_rows(binary, operation, linked_cases, linked_expected, linked_actual)
    record_reference_pass(
        binary,
        operation,
        linked_cases,
        linked_expected,
        linked_actual,
        [*dependencies, index.path],
        executed_fixture=fixture.path,
        executed_fixture_sha256=fixture.digest,
        fixture_observation_id=OBSERVATION,
        validated_sources=(fixture, index),
        executable_witnesses=(model, oracle),
    )
    print(
        f"{len(rows)} filter reduction programs matched CPython {sys.version.split()[0]}"
    )
    print(f"{len(linked_cases)} exact differential filter recipes linked")


if __name__ == "__main__":
    main()
