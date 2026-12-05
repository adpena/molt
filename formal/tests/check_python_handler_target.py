"""Compare exception handler target cleanup against CPython."""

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

OPERATION = "control.handler_target"
OBSERVATION = "except-as.target-cleanup-transfers"
FIXTURE = "tests/differential/basic/handler_target_cleanup_transfers.py"


def load_fixture(oracle):
    root = Path(__file__).resolve().parents[2]
    index = CapturedWitness.read(root / "formal/python_spec_observations.toml")
    declared = [
        e
        for e in tomllib.loads(index.source.decode())["fixtures"]
        if e["path"] == FIXTURE
    ]
    if (
        len(declared) != 1
        or sum(
            e["id"] == OBSERVATION
            and e.get("reference_operation") == OPERATION
            and e.get("reference_projection") is True
            for e in declared[0]["observations"]
        )
        != 1
    ):
        raise RuntimeError(
            "handler-target observation declaration missing or ambiguous"
        )
    source = CapturedWitness.read(root / FIXTURE)
    if source.digest != declared[0]["sha256"]:
        raise RuntimeError("handler-target fixture bytes changed; requalify")
    result = oracle.run(
        ["-I", "-"],
        input=source.source,
        capture_output=True,
        timeout=20,
        check=True,
    )
    if result.stderr:
        raise RuntimeError("handler-target fixture wrote unexpected stderr")
    observed = json.loads(result.stdout, object_pairs_hook=require_unique_json_keys)
    cases = [
        [mode, replace]
        for mode in ("fallthrough", "return", "break", "continue", "raise", "reraise")
        for replace in (False, True)
    ]
    if (
        type(observed) is not list
        or len(observed) != len(cases)
        or any(
            type(row) is not list
            or len(row) != 2
            or json.dumps(row[0], separators=(",", ":"))
            != json.dumps(case, separators=(",", ":"))
            for row, case in zip(observed, cases, strict=True)
        )
    ):
        raise RuntimeError("handler-target fixture changed input coverage/order/type")
    return (
        index,
        source,
        [dict(mode=mode, replace=replace) for mode, replace in cases],
        [r[1] for r in observed],
    )


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit(
            "usage (CPython): check_python_handler_target.py /path/to/python_spec"
        )
    checker = Path(sys.argv[1]).resolve(strict=True)
    model = BinaryWitness.read(checker)
    oracle = BinaryWitness.read(sys.executable)
    op = OPERATION
    index, fixture, rows, expected = load_fixture(oracle)
    with tempfile.TemporaryDirectory(prefix="molt-handler-target-") as d:
        request = Path(d) / "request.json"

        def run(data):
            request.write_text(
                json.dumps({"version": 1, "operation": op, "inputs": data}),
                encoding="utf-8",
            )
            return model.run([request], capture_output=True, text=True, timeout=20)

        reply = read_reply(checker, op, run(rows), len(rows))
        compare_rows(checker, op, rows, expected, reply)
        for key, value in (("replace", 0), ("mode", 16), ("mode", "invalid")):
            invalid = dict(rows[0], **{key: value})
            require_equal(
                checker,
                op,
                invalid,
                2,
                run([invalid]).returncode,
                kind="protocol_error",
            )
    script = Path(__file__).resolve()
    spec_sources = script.parents[1] / "lean/MoltPython/Spec"
    for pinned in (fixture, index):
        if CapturedWitness.read(pinned.path).digest != pinned.digest:
            raise RuntimeError("handler-target fixture or index changed during replay")
    record_reference_pass(
        checker,
        op,
        rows,
        expected,
        reply,
        [
            script,
            index.path,
            fixture.path,
            script.with_name("conformance_evidence.py"),
            spec_sources / "Main.lean",
            spec_sources / "ControlProtocol.lean",
            spec_sources / "CellStore.lean",
        ],
        executed_fixture=fixture.path,
        executed_fixture_sha256=fixture.digest,
        fixture_observation_id=OBSERVATION,
        validated_sources=(index, fixture),
        executable_witnesses=(model, oracle),
    )
    print(
        f"{len(rows)} linked handler target traces matched "
        f"CPython {sys.version.split()[0]}; "
        "3 invalid requests rejected"
    )


if __name__ == "__main__":
    main()
