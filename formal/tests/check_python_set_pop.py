"""Check set.pop by admissible observed transitions rather than output order."""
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

OP = "set.pop_observation"
OBSERVATION = "set.pop-unordered-removal"


def main() -> None:
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage: check_python_set_pop.py /path/to/python_spec")
    script = Path(__file__).resolve()
    model = script.parents[1] / "lean/MoltPython/Spec"
    checker = Path(sys.argv[1]).resolve(strict=True)
    fixture = script.parents[2] / "tests/differential/basic/set_pop_unordered_observation.py"
    snapshot = CapturedWitness.read(fixture)
    observed = []
    with redirect_stdout(StringIO()):
        snapshot.namespace({"capture_pop_observation": observed.append})
    require_equal(checker, OP, "ordinary transition count", 34, len(observed))
    valid_shapes = [
        {"before": [2, 3], "after": [3], "status": "returned", "chosen": 2},
        {"before": [2, 3], "after": [2], "status": "returned", "chosen": 3},
    ]
    invalid_shapes = [
        {"before": [2, 3], "after": [2, 3], "status": "returned", "chosen": 2},
        {"before": [2, 3], "after": [3], "status": "returned", "chosen": 7},
        {"before": [2, 3], "after": [], "status": "returned", "chosen": 2},
        {"before": [], "after": [], "status": "returned", "chosen": 2},
        {"before": [], "after": [], "status": "raised", "kind": "KeyError", "detail": "wrong"},
        {"before": [1], "after": [1], "status": "raised", "kind": "KeyError", "detail": "pop from an empty set"},
    ]
    with tempfile.TemporaryDirectory(prefix="molt-set-pop-") as temp:
        request = Path(temp) / "request.json"

        def run(rows):
            request.write_text(json.dumps({"version": 1, "operation": OP, "inputs": rows}), encoding="utf-8")
            return subprocess.run([checker, request], check=False, capture_output=True, text=True, timeout=30)

        actual = read_reply(checker, OP, run(observed), len(observed))
        expected = [True] * len(observed)
        compare_rows(checker, OP, observed, expected, actual)
        compare_rows(checker, OP, valid_shapes, [True] * len(valid_shapes), read_reply(checker, OP, run(valid_shapes), len(valid_shapes)))
        compare_rows(checker, OP, invalid_shapes, [False] * len(invalid_shapes), read_reply(checker, OP, run(invalid_shapes), len(invalid_shapes)))
        for bad in ({"before": [1, 1], "after": []}, {"before": [2, 1], "after": []}, {"before": [True], "after": []}):
            result = run([dict(bad, status="returned", chosen=1)])
            require_equal(checker, OP, bad, 2, result.returncode, kind="protocol_error")
            require_equal(checker, OP, bad, "", result.stdout, kind="protocol_output")

    record_reference_pass(
        checker, OP, observed, expected, actual,
        [script, script.with_name("conformance_evidence.py"), fixture, model / "Main.lean", model / "SetPop.lean"],
        executed_fixture=fixture, executed_fixture_sha256=snapshot.digest, fixture_observation_id=OBSERVATION,
        validated_sources=(snapshot,),
    )
    print(f"{len(observed)} set.pop transitions admitted on CPython {sys.version.split()[0]}; 11 controls passed")


if __name__ == "__main__":
    main()
