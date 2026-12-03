"""Compare repeat consumption of retained dict views with CPython."""
import itertools
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal

OP = "dict.view_refresh"
READ = ({"op": "keys"}, {"op": "items"})
MUTATIONS = (
    {"op": "put", "key": "c", "value": 3},
    {"op": "put", "key": "a", "value": 4},
    {"op": "pop", "key": "a"},
    {"op": "pop", "key": "b"},
    {"op": "pop", "key": "c"},
)


def observe(actions):
    owner = {"a": 1, "b": 2}
    views = {"keys": owner.keys(), "items": owner.items()}
    observed = []
    for action in actions:
        op = action["op"]
        if op == "keys":
            observed.append(list(views[op]))
        elif op == "items":
            observed.append([list(item) for item in views[op]])
        elif op == "put":
            owner[action["key"]] = action["value"]
        else:
            owner.pop(action["key"], None)
    return observed


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_dict_view_refresh.py /path/to/python_spec")
    checker = Path(sys.argv[1]).resolve(strict=True)
    rows = [[*READ, *(step for op in mutations for step in (op, *READ))]
            for length in range(4) for mutations in itertools.product(MUTATIONS, repeat=length)]
    with tempfile.TemporaryDirectory(prefix="molt-dict-views-") as directory:
        request = Path(directory) / "request.json"

        def run(inputs):
            request.write_text(json.dumps({"version": 1, "operation": OP, "inputs": inputs}))
            return subprocess.run([checker, request], capture_output=True, text=True, timeout=20)

        reply = read_reply(checker, OP, run(rows), len(rows))
        expected = [observe(row) for row in rows]
        compare_rows(checker, OP, rows, expected, reply)
        for bad in ([{"op": "values"}], [{"op": "pop", "key": "foreign"}],
                    [{"op": "put", "key": "a", "value": -1}], list(READ) * 9):
            require_equal(checker, OP, bad, 2, run([bad]).returncode, kind="protocol_error")
    script = Path(__file__).resolve()
    specs = script.parents[1] / "lean/MoltPython/Spec"
    record_reference_pass(checker, OP, rows, expected, reply, [
        script, script.with_name("conformance_evidence.py"),
        specs / "Main.lean", specs / "DictKeyIdentity.lean",
    ])
    print(f"{len(rows)} retained dictionary view traces matched CPython "
          f"{sys.version.split()[0]}; 4 malformed inputs rejected")


if __name__ == "__main__":
    main()
