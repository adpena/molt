"""Link exact sequence multiplication callback observations to Lean."""

import ast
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
)

OPERATION = "sequence.repeat_admission"
FIXTURE = "tests/differential/basic/container_dunders.py"
OBSERVATION = "sequence.repeat-numeric-before-index"
STORAGE_OPERATION = "sequence.list_repeat_storage"
STORAGE_OBSERVATION = "sequence.list-repeat-storage"
MODEL = "formal/lean/MoltPython/Spec/SequenceRepeatAdmission.lean"
CHECKER = "formal/tests/check_python_sequence_repeat.py"
KINDS = ("list", "tuple", "str", "bytes", "bytearray")
MODES = ("index", "value", "raise", "index-raise")


def observe(root, oracle):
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
        or any(
            sum(
                o["id"] == label
                and o.get("reference_operation") == operation
                and o.get("reference_projection") is True
                and o.get("model") == MODEL
                and o.get("checker") == CHECKER
                for o in entries[0]["observations"]
            )
            != 1
            for label, operation in (
                (OBSERVATION, OPERATION),
                (STORAGE_OBSERVATION, STORAGE_OPERATION),
            )
        )
    ):
        raise RuntimeError("sequence repeat fixture/index identity changed")
    result = oracle.run(
        ["-I", "-"], input=fixture.source, capture_output=True, check=True, timeout=30
    )
    if result.stderr:
        raise RuntimeError("unexpected sequence repeat fixture stderr")
    prefix = "repeat protocol "
    lines = [
        line[len(prefix) :]
        for line in result.stdout.decode().splitlines()
        if line.startswith(prefix)
    ]
    cases = list(product(KINDS, MODES, (False, True)))
    rows, expected = [], []
    for (kind, mode, count_on_left), line in zip(cases, lines, strict=True):
        actual_kind, actual_mode, side, body = line.split(" ", 3)
        if (actual_kind, actual_mode, side) != (kind, mode, str(count_on_left)):
            raise RuntimeError("sequence repeat fixture changed order or admission")
        value, separator, events = body.rpartition(" [")
        if not separator:
            raise RuntimeError("sequence repeat fixture omitted trace")
        trace = ast.literal_eval("[" + events)
        if type(trace) is not list or any(type(event) is not str for event in trace):
            raise RuntimeError("sequence repeat fixture returned malformed trace")
        result_kind, actual_type, exact_type, rendered = value.split(" ", 3)
        if exact_type != "True":
            raise RuntimeError("sequence repeat fixture changed exact type identity")
        if mode in {"index", "value"} and result_kind != "value":
            raise RuntimeError("expected successful sequence repeat fixture result")
        if mode == "index":
            unit = (
                7
                if kind in {"list", "tuple"}
                else 120
                if kind in {"bytes", "bytearray"}
                else "x"
            )
            if kind == "bytearray":
                if not rendered.startswith("bytearray(") or not rendered.endswith(")"):
                    raise RuntimeError("bytearray display changed")
                content = bytearray(ast.literal_eval(rendered[10:-1]))
            else:
                content = ast.literal_eval(rendered)
            if (
                actual_type != kind
                or type(content).__name__ != kind
                or any(type(item) is not type(unit) or item != unit for item in content)
            ):
                raise RuntimeError(
                    "sequence repeat fixture changed type or element payload"
                )
            outcome = ["repeat", kind, str(len(content))]
        elif mode == "value":
            numeric = ast.literal_eval(rendered)
            if actual_type != "str" or type(numeric) is not str:
                raise RuntimeError(
                    "sequence repeat numeric result was not an exact str"
                )
            outcome = ["value", numeric]
        else:
            if result_kind != "error":
                raise RuntimeError("expected failed sequence repeat fixture result")
            outcome = ["error", actual_type, rendered]
        rows.append(
            {"sequence": kind, "mode": mode, "count_on_left": count_on_left, "count": 2}
        )
        expected.append([trace, outcome])
    return index, fixture, rows, expected, observe_storage(result.stdout.decode())


def observe_storage(output):
    prefix = "repeat storage "
    lines = [
        line[len(prefix) :] for line in output.splitlines() if line.startswith(prefix)
    ]
    first = [("syntax", "list", "index"), ("syntax", "list", "value")]
    descriptors = [
        (route, owner, mode)
        for owner, route, mode in product(
            ("list", "RepeatList"),
            ("unbound", "bound"),
            ("value", "raise", "index-raise"),
        )
    ]
    copies = [
        ("direct-copy", "list", "raise"),
        ("reflected-copy", "list", "raise"),
    ]
    reentrants = [
        (route, "list", "reenter")
        for route in ("bound", "unbound", "direct-copy", "reflected-copy")
    ]
    requests, expected = [], []
    for (route, owner, mode), line in zip(
        [*first, *descriptors, *copies, *reentrants], lines, strict=True
    ):
        coordinates = ast.literal_eval(line)
        if (
            type(coordinates) is not tuple
            or len(coordinates) != 7
            or coordinates[:3] != (route, owner, mode)
            or coordinates[3] is not True
        ):
            raise RuntimeError("list repeat fixture changed route, order or exact type")
        requests.append(
            {
                "route": route,
                "owner": owner,
                "mode": "index" if mode == "reenter" else mode,
                "count": 2,
                "before": [7],
                "on_index": [2**100] if mode == "reenter" else [],
            }
        )
        trace, storage, outcome = coordinates[4:]
        expected.append([trace, storage, outcome])
    return requests, expected


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit(
            "usage (CPython): check_python_sequence_repeat.py /path/to/python_spec"
        )
    script = Path(__file__).resolve()
    root = script.parents[2]
    model = BinaryWitness.read(Path(sys.argv[1]).resolve(strict=True))
    oracle = BinaryWitness.read(sys.executable)
    index, fixture, rows, expected, (storage_cases, storage_expected) = observe(
        root, oracle
    )
    for operation, observation, cases, oracle_outputs, invalid_inputs in (
        (
            OPERATION,
            OBSERVATION,
            rows,
            expected,
            ({"count": 9}, {"sequence": "dict"}, {"count_on_left": 0}),
        ),
        (
            STORAGE_OPERATION,
            STORAGE_OBSERVATION,
            storage_cases,
            storage_expected,
            ({"owner": "dict"}, {"route": "unknown"}, {"on_index": [False]}),
        ),
    ):
        with tempfile.TemporaryDirectory(prefix="molt-repeat-admission-") as tmp:
            request = Path(tmp) / "request.json"

            def run(inputs):
                request.write_text(
                    json.dumps({"version": 1, "operation": operation, "inputs": inputs})
                )
                return model.run([request], capture_output=True, text=True, timeout=30)

            actual = read_reply(model.path, operation, run(cases), len(cases))
            compare_rows(model.path, operation, cases, oracle_outputs, actual)
            for change in invalid_inputs:
                row = cases[0] | change
                require_equal(
                    model.path,
                    operation,
                    row,
                    2,
                    run([row]).returncode,
                    kind="protocol_error",
                )
        record_reference_pass(
            model.path,
            operation,
            cases,
            oracle_outputs,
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
            fixture_observation_id=observation,
            validated_sources=(fixture, index),
            executable_witnesses=(model, oracle),
        )
        print(
            f"{len(cases)} linked {operation} observations matched CPython {sys.version.split()[0]}"
        )


if __name__ == "__main__":
    main()
