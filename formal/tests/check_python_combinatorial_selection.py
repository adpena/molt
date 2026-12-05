"""Compare the bounded exact-int comb/perm wire against the active CPython."""
import json
import math
from pathlib import Path
import subprocess
import sys
import tempfile

from conformance_evidence import (
    compare_rows,
    read_reply,
    record_reference_pass,
    require_equal,
)

OP = "number.combinatorial_selection"


def cases():
    for n in (*range(-4, 41), 67, 100):
        limit = 40 if n <= 40 else n + 1
        for k in range(-4, limit + 1):
            yield ["comb", n, k]
            yield ["perm", n, k]
        yield ["perm", n, None]


def observe(row):
    operation, n, k = row
    fn = {"comb": math.comb, "perm": math.perm}[operation]
    try:
        value = fn(n, k)
    except ValueError as exc:
        return {"raise": type(exc).__name__, "message": str(exc)}
    if type(value) is not int:
        raise ValueError(f"CPython returned {type(value).__name__} for {row!r}")
    return {"return": value}


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_combinatorial_selection.py /path/to/python_spec")
    checker = Path(sys.argv[1]).resolve(strict=True)
    inputs = list(cases())
    expected = [observe(row) for row in inputs]
    invalid = [
        ["comb", 1, None], ["perm", 1], ["perm", 1, None, 0],
        ["perm", None, None], ["comb", True, 1], ["perm", 1, False],
        ["comb", "1", 1], ["perm", 1, 0.5], ["comb", 1.0, 1], ["choose", 1, 0],
        {"operation": "comb", "n": 1, "k": 1}, ["comb", [], 1],
        ["perm", -5, None], ["comb", 41, 0], ["comb", 40, 41],
        ["perm", 67, 69], ["comb", 100, 102], ["perm", 2**80, 0],
        ["comb", 0, -5],
    ]
    with tempfile.TemporaryDirectory(prefix="molt-comb-perm-") as directory:
        request = Path(directory) / "request.json"

        def run(rows):
            request.write_text(json.dumps({"version": 1, "operation": OP, "inputs": rows}))
            return subprocess.run([checker, request], capture_output=True, text=True, timeout=30)

        observed = read_reply(checker, OP, run(inputs), len(inputs))
        compare_rows(checker, OP, inputs, expected, observed)
        # Mix a valid row ahead of every malformed one. A failed batch must not
        # emit an apparently usable partial response.
        for row in invalid:
            result = run([["perm", 0, None], row])
            require_equal(checker, OP, row, 2, result.returncode, kind="protocol_error")
            require_equal(checker, OP, row, "", result.stdout, kind="protocol_output")
    script = Path(__file__).resolve()
    spec = script.parents[1] / "lean/MoltPython/Spec"
    record_reference_pass(checker, OP, inputs, expected, observed, [
        script, script.with_name("conformance_evidence.py"),
        spec / "Main.lean", spec / "CombinatorialSelection.lean",
    ])
    print(f"{len(inputs)} exact integer comb/perm observations matched CPython "
          f"{sys.version.split()[0]}; {len(invalid)} invalid batches rejected")


if __name__ == "__main__":
    main()
