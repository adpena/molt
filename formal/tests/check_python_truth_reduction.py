import itertools
import json
import sys
import subprocess
import tempfile
from pathlib import Path

from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal

OP = "builtin.truth_reduction"


def observe(quantifier, wrapped, plan):
    events = []
    marker = LookupError("first exception")
    stop = StopIteration("explicit stop")
    class Item:
        def __init__(self, index, op):
            self.index, self.op = index, op
        def __bool__(self):
            events.append(["truth", self.index])
            if self.op == "truth-error":
                raise marker
            if self.op == "truth-stop":
                raise stop
            return self.op == "true"
    class Source:
        index = 0
        def __iter__(self):
            events.append(["iter"])
            return self
        def __next__(self):
            i = self.index
            self.index += 1
            events.append(["pull", i])
            if i == len(plan) or plan[i] == "stop":
                raise stop
            if plan[i] == "pull-error":
                raise marker
            return Item(i, plan[i])
    try:
        source = Source()
        if wrapped:
            source = (value for value in source)
        result = (any if quantifier == "any" else all)(source)
    except (LookupError, StopIteration) as exc:
        outcome = ["raised", type(exc).__name__, exc in (marker, stop)]
    else:
        outcome = ["returned", result, type(result) is bool]
    return [events, outcome]


def scenarios():
    actions = ("false", "true", "stop", "pull-error", "truth-error", "truth-stop")
    plans = [list(p) for k in range(3) for p in itertools.product(actions, repeat=k)]
    plans.extend([["false", "true", "pull-error"], ["true", "true", "truth-error"],
                  ["false", "false", "truth-stop"]])
    return [dict(quantifier=q, wrapped=w, plan=p)
            for q, w, p in itertools.product(("any", "all"), (False, True), plans)]


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_truth_reduction.py /path/to/python_spec")
    checker = Path(sys.argv[1]).resolve(strict=True)
    reference_rows = scenarios()
    rows = [dict(row, minor=sys.version_info.minor) for row in reference_rows]
    expected = [observe(**row) for row in reference_rows]
    with tempfile.TemporaryDirectory(prefix="molt-truth-reduction-") as d:
        request = Path(d) / "request.json"

        def run(records):
            request.write_text(json.dumps({"version": 1, "operation": OP, "inputs": records}))
            return subprocess.run([checker, request], capture_output=True, text=True, timeout=20)

        reply = read_reply(checker, OP, run(rows), len(rows))
        compare_rows(checker, OP, rows, expected, reply)
        for invalid in (dict(rows[0], minor=11), dict(rows[0], quantifier="none"),
                        dict(rows[0], plan=["made-up"])):
            require_equal(checker, OP, invalid, 2, run([invalid]).returncode, kind="protocol_error")
    script = Path(__file__).resolve()
    spec = script.parents[1] / "lean/MoltPython/Spec"
    record_reference_pass(checker, OP, rows, expected, reply, [
        script, script.with_name("conformance_evidence.py"),
        spec / "Main.lean", spec / "Comprehension.lean",
    ])
    print(f"{len(rows)} builtin truth reduction observations matched CPython "
          f"{sys.version.split()[0]}; 3 invalid requests rejected")


if __name__ == "__main__":
    main()
