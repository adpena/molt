"""Compare reverse sequence against CPython."""
import json
from pathlib import Path
import runpy
import subprocess
import sys
import tempfile

from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal



def observe_state(row):
    trace = []
    failure = LookupError("length failure")

    class Sequence:
        size = 3 if row["phase"] == "full" else 0 if row["phase"] in ("empty", "after-stop") else 1
        fail_length = False
        fail_item = False

        def __len__(self):
            trace.append("len")
            if self.fail_length:
                raise failure
            return self.size

        def __getitem__(self, index):
            trace.append(f"get:{index}")
            if self.fail_item:
                raise RuntimeError("item failure")
            return index

    class Derived(reversed):
        pass

    class IntSubclass(int):
        def __index__(self):
            trace.append("unexpected-index")
            return 0

    class IndexOnly:
        def __index__(self):
            trace.append("unexpected-index")
            return row["index"]

    source = Sequence()
    typ = Derived if row["subclass"] else reversed
    cursor = typ(source)
    if row["phase"] in ("after-last-item", "after-stop"):
        next(cursor, None)
    elif row["phase"] == "after-fault":
        source.fail_item = True
        try:
            next(cursor)
        except RuntimeError:
            pass
        source.fail_item = False
    trace.clear()

    def recipe():
        r = cursor.__reduce__()
        assert r[0] is typ and len(r[1]) == 1
        t = "subclass" if r[0] is Derived else r[0].__name__
        if len(r) == 3 and r[1][0] is source:
            return [t, "source", r[2]]
        assert len(r) == 2 and type(r[1][0]) is tuple and r[1][0] == ()
        return [t, "empty-tuple", None]

    before = recipe()
    source.size = row["length"]
    source.fail_length = row["fail_length"]
    mode, index = row["state"], row["index"]
    value = {"integer": lambda: index, "subclass": lambda: IntSubclass(index),
             "bool": lambda: bool(index), "index-only": IndexOnly, "other": object}[mode]()
    try:
        assert cursor.__setstate__(value) is None
        outcome = "none"
    except (TypeError, OverflowError, LookupError, ValueError) as error:
        if isinstance(error, LookupError):
            assert error is failure
        outcome = type(error).__name__
    events, trace[:] = trace[:], []
    after = recipe()
    result = next(cursor, "end")
    return [before, events, outcome, after, trace[:], result, recipe(),
            reversed.__reduce__.__text_signature__, reversed.__setstate__.__text_signature__]


def verify_state(checker, script, sources):
    from itertools import product
    import struct

    op = "builtin.reverse_sequence_state"
    width = struct.calcsize("n") * 8
    rows = [
        dict(minor=sys.version_info.minor, width=width, subclass=subclass, phase=phase,
             state=mode, index=index, length=length, fail_length=fail)
        for subclass, phase, (mode, index), (length, fail) in product(
            (False, True), ("full", "empty", "after-last-item", "after-stop", "after-fault"),
            (("integer", -100), ("integer", 1), ("integer", 500),
             ("integer", 1 << (width - 1)), ("integer", -(1 << (width - 1)) - 1),
             ("subclass", 2), ("bool", 1), ("index-only", 2), ("other", 0)),
            ((4, False), (0, False), (-1, False), (3, True)))
    ]
    expected = [observe_state(row) for row in rows]
    with tempfile.TemporaryDirectory(prefix="molt-reverse-state-") as d:
        request = Path(d) / "request.json"

        def run(data):
            request.write_text(json.dumps({"version": 1, "operation": op, "inputs": data}),
                               encoding="utf-8")
            return subprocess.run([checker, request], capture_output=True, text=True, timeout=20)

        actual = read_reply(checker, op, run(rows), len(rows))
        compare_rows(checker, op, rows, expected, actual)
        for key, value in (("width", 16), ("state", "callback-only"), ("phase", "released-maybe")):
            row = dict(rows[0], **{key: value})
            require_equal(checker, op, row, 2, run([row]).returncode, kind="protocol_error")
    record_reference_pass(checker, op, rows, expected, actual, [
        script, script.with_name("conformance_evidence.py"), sources / "Main.lean",
        sources / "ReverseSequence.lean", sources / "IteratorStateAdmission.lean",
    ])
    print(f"{len(rows)} reverse sequence state observations matched CPython {sys.version.split()[0]}")


def observe_hint(row):
    from operator import length_hint

    trace = []
    lookup_error, type_error = LookupError("length"), TypeError("length")

    class Sequence:
        outcome = "initial"
        cursor = None

        def __len__(self):
            trace.append("len")
            if self.outcome == "initial":
                return {"full": 3, "after-last-item": 1}.get(row["phase"], 0)
            if self.outcome == "negative":
                return -1
            if self.outcome == "lookup-error":
                raise lookup_error
            if self.outcome == "type-error":
                raise type_error
            if self.cursor is not None:
                nested, self.cursor = self.cursor, None
                next(nested, "end")
            return {"normal": 3, "shrink": 1, "zero": 0}[self.outcome]

        def __getitem__(self, index):
            trace.append(f"get:{index}")
            return index

    source = Sequence()
    cursor = reversed(source)
    if row["phase"] in ("after-last-item", "after-stop"):
        next(cursor, "end")
    trace.clear()
    source.outcome = row["length_result"]
    source.cursor = cursor if row["reenter"] else None
    try:
        result = length_hint(cursor, 99) if row["operator"] else cursor.__length_hint__()
    except (TypeError, ValueError, LookupError) as error:
        if isinstance(error, LookupError):
            assert error is lookup_error
        if isinstance(error, TypeError):
            assert error is type_error
        result = type(error).__name__
    events = trace[:]
    trace.clear()
    after = next(cursor, "end")
    return [result, events, after, trace[:], reversed.__length_hint__.__text_signature__]


def verify_hint(checker, script, sources):
    from itertools import product

    op = "builtin.reverse_sequence_length_hint"
    rows = [
        {"minor": sys.version_info.minor, "phase": phase, "length_result": length,
         "reenter": reenter, "operator": operator}
        for phase, length, reenter, operator in product(
            ("full", "empty", "after-last-item", "after-stop"),
            ("normal", "shrink", "zero", "negative", "lookup-error", "type-error"),
            (False, True), (False, True))
    ]
    expected = [observe_hint(row) for row in rows]
    with tempfile.TemporaryDirectory(prefix="molt-reverse-hint-") as folder:
        request = Path(folder) / "request.json"

        def run(data):
            request.write_text(json.dumps({"version": 1, "operation": op, "inputs": data}),
                               encoding="utf-8")
            return subprocess.run([checker, request], capture_output=True, text=True, timeout=20)

        actual = read_reply(checker, op, run(rows), len(rows))
        compare_rows(checker, op, rows, expected, actual)
        for key, value in (("minor", 16), ("length_result", "other"), ("phase", "unknown")):
            row = dict(rows[0], **{key: value})
            require_equal(checker, op, row, 2, run([row]).returncode, kind="protocol_error")
    record_reference_pass(checker, op, rows, expected, actual, [
        script, script.with_name("conformance_evidence.py"), sources / "Main.lean",
        sources / "ReverseSequence.lean",
    ])
    print(f"{len(rows)} reverse length hint observations matched CPython {sys.version.split()[0]}")


def observe_reentrant_item(row):
    from operator import length_hint

    trace = []

    class Sequence:
        cursor = None

        def __len__(self):
            trace.append("len")
            return row["length"]

        def __getitem__(self, index):
            trace.append(f"get:{index}")
            if self.cursor is not None:
                nested, self.cursor = self.cursor, None
                if row["action"] == "pull":
                    for _ in range(row["amount"]):
                        next(nested)
                else:
                    nested.__setstate__(row["amount"])
            return index

    source = Sequence()
    cursor = source.cursor = reversed(source)
    trace.clear()
    first = next(cursor)
    packed = cursor.__reduce__()
    assert packed[0] is reversed and len(packed[1]) == 1
    if len(packed) == 3:
        assert packed[1][0] is source
        recipe = ["reversed", "source", packed[2]]
    else:
        assert len(packed) == 2 and type(packed[1][0]) is tuple and not packed[1][0]
        recipe = ["reversed", "empty-tuple", None]
    direct = cursor.__length_hint__()
    try:
        via_operator = length_hint(cursor, 99)
    except ValueError:
        via_operator = "ValueError"
    rest = [next(cursor, "end") for _ in range(row["length"] + 1)]
    return [first, recipe, direct, via_operator, rest, trace]


def verify_reentrant_item(checker, script, sources):
    from itertools import product

    op = "builtin.reverse_sequence_reentrant_item"
    rows = [
        dict(minor=sys.version_info.minor, length=length, action=action, amount=amount)
        for length, (action, amount) in product(
            (3, 4, 7, 10), (("pull", 0), ("pull", 1), ("pull", 2),
                              ("set", -100), ("set", -1), ("set", 0), ("set", 1),
                              ("set", 2), ("set", 10), ("set", 100)))
    ]
    expected = [observe_reentrant_item(row) for row in rows]
    with tempfile.TemporaryDirectory(prefix="molt-reverse-reentrant-item-") as folder:
        request = Path(folder) / "request.json"

        def run(data):
            request.write_text(json.dumps({"version": 1, "operation": op, "inputs": data}),
                               encoding="utf-8")
            return subprocess.run([checker, request], capture_output=True, text=True, timeout=20)

        actual = read_reply(checker, op, run(rows), len(rows))
        compare_rows(checker, op, rows, expected, actual)
        for key, value in (("length", 0), ("action", "other"), ("amount", 1000)):
            row = dict(rows[0], **{key: value})
            require_equal(checker, op, row, 2, run([row]).returncode, kind="protocol_error")
    record_reference_pass(checker, op, rows, expected, actual, [
        script, script.with_name("conformance_evidence.py"), sources / "Main.lean",
        sources / "ReverseSequence.lean",
    ])
    print(f"{len(rows)} reentrant reverse item observations matched CPython {sys.version.split()[0]}")


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_reverse_sequence.py /path/to/python_spec")
    checker = Path(sys.argv[1]).resolve(strict=True)
    op = "builtin.reverse_sequence"
    script = Path(__file__).resolve()
    fixture = script.with_name("reverse_sequence_reference.py")
    witness = runpy.run_path(str(fixture))
    rows = witness["rows"]()
    observe = witness["observe"]
    with tempfile.TemporaryDirectory(prefix="molt-reverse-sequence-") as d:
        request = Path(d) / "request.json"

        def run(data):
            request.write_text(json.dumps({"version": 1, "operation": op, "inputs": data}),
                               encoding="utf-8")
            return subprocess.run([checker, request], capture_output=True, text=True, timeout=20)

        reply = read_reply(checker, op, run(rows), len(rows))
        expected = json.loads(json.dumps([observe(**row) for row in rows]))
        compare_rows(checker, op, rows, expected, reply)
        for key, value in (("hook", "other"), ("fault", "other"), ("hint_length", -1)):
            invalid = dict(rows[0], **{key: value})
            require_equal(checker, op, invalid, 2, run([invalid]).returncode,
                          kind="protocol_error")
    spec_sources = script.parents[1] / "lean/MoltPython/Spec"
    record_reference_pass(checker, op, rows, expected, reply, [
        script, fixture,
        script.with_name("conformance_evidence.py"), spec_sources / "Main.lean",
        spec_sources / "ReverseSequence.lean",
    ])
    print(f"{len(rows)} reverse sequence traces matched "
          f"CPython {sys.version.split()[0]}; "
          "3 invalid requests rejected")

    verify_state(checker, script, spec_sources)
    verify_hint(checker, script, spec_sources)
    verify_reentrant_item(checker, script, spec_sources)

if __name__ == "__main__":
    main()
