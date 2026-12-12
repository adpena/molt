"""Compare Lean with the canonical heap replacement retirement witness."""
from ast import literal_eval
import json
from pathlib import Path
import re
import subprocess
import sys
import tempfile

from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal

OP = "heapq.replace_retirement"
MODES = ["none", "result", "child"]
TRACE = re.compile(r"(\w+) (\(.*?\)) (\[.*?\]) (\[.*?\])")


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage: check_python_heapq_replace_retirement.py python_spec")
    checker = Path(sys.argv[1]).resolve(strict=True)
    script = Path(__file__).resolve()
    fixture = script.parents[2] / "tests/differential/stdlib/heapq_replace_retire_before_resize.py"
    observed = subprocess.run(
        [sys.executable, fixture], capture_output=True, text=True, check=True, timeout=20
    )
    expected = []
    for line, mode in zip(observed.stdout.splitlines(), MODES, strict=True):
        match = TRACE.fullmatch(line)
        if not match or match.group(1) != mode:
            raise ValueError(f"Unexpected heap retirement observation: {line!r}")
        outcome, heap, releases = map(literal_eval, match.groups()[1:])
        expected.append([list(outcome), heap, releases])

    with tempfile.TemporaryDirectory(prefix="molt-heap-retire-") as directory:
        path = Path(directory) / "input.json"

        def replay(rows):
            path.write_text(json.dumps({"version": 1, "operation": OP, "inputs": rows}))
            return subprocess.run([checker, path], capture_output=True, text=True, timeout=30)

        actual = read_reply(checker, OP, replay(MODES), len(MODES))
        compare_rows(checker, OP, MODES, expected, actual)
        for bad in ("max", "error", 0, ["none"], {"effect": "child"}):
            result = replay(["none", bad])
            require_equal(checker, OP, bad, 2, result.returncode, kind="protocol_error")
            require_equal(checker, OP, bad, "", result.stdout, kind="protocol_output")

    model = script.parents[1] / "lean/MoltPython/Spec"
    record_reference_pass(
        checker, OP, MODES, expected, actual,
        [script, fixture, script.with_name("conformance_evidence.py"),
         model / "HeapReplaceCustody.lean", model / "Main.lean"],
    )
    print(f"{len(MODES)} min-heap retirement traces matched CPython {sys.version.split()[0]}")


if __name__ == "__main__":
    main()
