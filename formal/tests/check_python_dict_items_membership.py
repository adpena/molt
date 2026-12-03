import itertools
import json
import sys
from pathlib import Path
import subprocess
import tempfile

from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal

OP = "dict.items_membership"


def observe(shape, relation, outcome):
    trace = []
    owner = {}
    marker = LookupError("original comparison error")

    class Truth:
        def __bool__(self):
            trace.append(["truth", list(owner)])
            return outcome == "true"

    class Value:
        def __eq__(self, other):
            trace.append(["compare", list(owner)])
            owner.clear()
            trace.append(["after-clear", list(owner)])
            if outcome == "raise":
                raise marker
            return Truth()

        def __del__(self):
            trace.append(["release", list(owner)])

    class Query:
        def __eq__(self, other):
            raise AssertionError("requested value compared first")

    class TupleSubclass(tuple):
        def __len__(self):
            raise AssertionError("tuple size override called")

        def __getitem__(self, index):
            raise AssertionError("tuple item override called")

    owner[1] = Value()
    value = owner[1] if relation == "identical" else Query()
    key = 9 if relation == "missing" else 1
    source = {
        "pair": lambda: (key, value),
        "tuple-subclass": lambda: TupleSubclass((key, value)),
        "list": lambda: [key, value],
        "singleton": lambda: (key,),
    }[shape]()
    try:
        result = ["returned", source in owner.items()]
    except LookupError as exc:
        result = ["raised", exc is marker]
    return [result, trace.copy()]


def rows():
    return [dict(zip(("shape", "relation", "outcome"), row))
            for row in itertools.product(("pair", "tuple-subclass", "list", "singleton"),
                                         ("missing", "identical", "distinct"),
                                         ("true", "false", "raise"))]



def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_dict_items_membership.py /path/to/python_spec")
    checker = Path(sys.argv[1]).resolve(strict=True)
    inputs = rows()
    expected = [observe(**row) for row in inputs]
    with tempfile.TemporaryDirectory(prefix="molt-dict-items-membership-") as folder:
        request = Path(folder) / "request.json"

        def run(records):
            request.write_text(json.dumps({"version": 1, "operation": OP, "inputs": records}))
            return subprocess.run([checker, request], capture_output=True, text=True, timeout=20)

        reply = read_reply(checker, OP, run(inputs), len(inputs))
        compare_rows(checker, OP, inputs, expected, reply)
        for bad in (dict(inputs[0], shape="iterable"),
                    dict(inputs[0], relation=2), dict(inputs[0], outcome="object")):
            require_equal(checker, OP, bad, 2, run([bad]).returncode, kind="protocol_error")
    checker_source = Path(__file__).resolve()
    spec = checker_source.parents[1] / "lean/MoltPython/Spec"
    record_reference_pass(checker, OP, inputs, expected, reply, [
        checker_source, checker_source.with_name("conformance_evidence.py"),
        spec / "Main.lean", spec / "DictKeyIdentity.lean",
    ])
    print(f"{len(inputs)} dictionary item membership observations matched CPython "
          f"{sys.version.split()[0]}; 3 invalid requests rejected")


if __name__ == "__main__":
    main()
