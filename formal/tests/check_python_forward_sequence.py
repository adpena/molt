"""CPython observations for old-style sequence iterator state."""
from itertools import product
import json
from operator import length_hint
from pathlib import Path
import struct
import subprocess
import sys
import tempfile

from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal


def observe(row):
    log = []

    class Source:
        def __getitem__(self, index):
            log.append(["get", index])
            if index >= 3:
                raise IndexError(index)
            return index

    class Sized(Source):
        def __len__(self):
            log.append(["len"])
            return 3

    class IndexOnly:
        def __index__(self):
            log.append(["index"])
            return 1

    class IntSubclass(int):
        def __index__(self):
            log.append(["index"])
            return 99

    source = Sized() if row["sized"] else Source()
    cursor = iter(source)
    if row["phase"] == "after-pull":
        next(cursor)
    if row["phase"] == "retired":
        for _ in range(4):
            next(cursor, None)
    log.clear()

    def recipe():
        outcome = cursor.__reduce__()
        assert outcome[0] is iter
        if len(outcome) == 2:
            assert outcome[1] == ((),)
            return "retired"
        assert len(outcome) == 3 and len(outcome[1]) == 1 and outcome[1][0] is source
        return outcome[2]

    def value(call):
        try:
            result = call()
            return "NotImplemented" if result is NotImplemented else result
        except (TypeError, OverflowError, ValueError) as error:
            return type(error).__name__

    operand = row["operand"]
    state = {
        "integer": lambda: operand, "bool": lambda: bool(operand),
        "subclass": lambda: IntSubclass(operand), "index-only": IndexOnly,
        "other": lambda: float(operand),
    }[row["state"]]()
    prior = recipe()
    status = value(lambda: cursor.__setstate__(state))
    after = recipe()
    direct = value(cursor.__length_hint__)
    overall = value(lambda: length_hint(cursor, 19))
    item = value(lambda: next(cursor, "end"))
    return [
        prior, status, after, direct, overall, item, recipe(), log,
        cursor.__length_hint__.__text_signature__, cursor.__setstate__.__text_signature__,
    ]


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_forward_sequence.py /path/to/python_spec")
    checker = Path(sys.argv[1]).resolve(strict=True)
    op = "builtin.forward_sequence_state"
    script = Path(__file__).resolve()
    width = struct.calcsize("n") * 8
    limit = 2**(width-1)-1
    rows = [
        dict(minor=sys.version_info.minor,width=width,sized=sized,phase=phase,state=state,operand=operand)
        for sized, phase, (state, operand) in product(
            (False, True), ("new", "after-pull", "retired"),
            (("integer",-5), ("integer",0), ("integer",2), ("integer",5),
             ("integer",limit), ("integer",limit+1), ("integer",-limit-2),
             ("subclass",2), ("bool",0), ("bool",1), ("other",3), ("index-only",7)))
    ]
    expected = [observe(row) for row in rows]
    with tempfile.TemporaryDirectory(prefix="molt-forward-sequence-") as folder:
        request = Path(folder) / "request.json"

        def run(data):
            request.write_text(json.dumps({"version":1,"operation":op,"inputs":data}), encoding="utf-8")
            return subprocess.run([checker, request], capture_output=True, text=True, timeout=20)

        actual = read_reply(checker, op, run(rows), len(rows))
        compare_rows(checker, op, rows, expected, actual)
        for key, value in (("width", 16), ("state", "fallback"), ("phase", "unknown")):
            invalid = dict(rows[0], **{key:value})
            require_equal(checker, op, invalid, 2, run([invalid]).returncode, kind="protocol_error")
    src = script.parents[1] / "lean/MoltPython/Spec"
    record_reference_pass(checker, op, rows, expected, actual, [
        script, script.with_name("conformance_evidence.py"), src / "Main.lean",
        src / "ForwardSequence.lean", src / "IteratorStateAdmission.lean",
    ])
    print(f"{len(rows)} forward sequence state observations matched CPython {sys.version.split()[0]}")


if __name__ == "__main__":
    main()
