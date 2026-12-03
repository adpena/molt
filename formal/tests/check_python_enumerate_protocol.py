"""Compare enumerate cursor against CPython."""
import json
from pathlib import Path
import runpy
import subprocess
import sys
import tempfile

from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal



def observe_reduction(row):
    trace = []
    events = iter(row["warmup"] + row["schedule"])

    class Source:
        def __iter__(self):
            trace.append("iter")
            return self

        def __next__(self):
            trace.append("next")
            event = next(events)
            if event["kind"] == "item":
                return event["payload"]
            if event["kind"] == "stop":
                raise StopIteration(event["payload"])
            raise RuntimeError("source")

    class Derived(enumerate):
        pass

    def step(stream):
        try:
            return {"item": list(next(stream))}
        except StopIteration as error:
            return {"stop": error.value}
        except RuntimeError:
            return {"raise": "RuntimeError"}

    source = Source()
    cls = Derived if row["subclass"] else enumerate
    original = cls(source, row["index"])
    before = original.__reduce__()[1][1]
    warmup = [step(original) for _ in row["warmup"]]
    recipe, again = original.__reduce__(), original.__reduce__()
    assert recipe[0] is cls
    shape = ["subclass" if recipe[0] is Derived else recipe[0].__name__,
             len(recipe), len(recipe[1]), recipe[1][0] is source, recipe[1] is again[1]]
    replay = recipe[0](*recipe[1])
    assert type(replay) is cls and replay.__reduce__()[1][0] is source
    steps = [step(original if event["original"] else replay) for event in row["schedule"]]
    return dict(shape=shape, before=before, atReplay=recipe[1][1], warmup=warmup,
                steps=steps, after=[e.__reduce__()[1][1] for e in (original, replay)],
                trace=trace, signature=enumerate.__reduce__.__text_signature__)


def verify_reduction(checker, script, spec_sources):
    from itertools import product

    op = "builtin.enumerate_reduction"
    item = lambda n: {"kind": "item", "payload": n}
    stop = lambda n: {"kind": "stop", "payload": n}
    fail = {"kind": "fail"}
    schedules = [
        [(True, item(7)), (False, item(8)), (True, item(9)), (False, item(10))],
        [(False, stop(42)), (True, fail), (False, item(7)), (True, item(8))],
        [(True, fail), (False, fail), (True, stop(3)), (False, stop(4))],
        [(False, item(7)), (False, stop(3)), (False, item(8)), (True, item(9))],
    ]
    rows = [
        dict(minor=sys.version_info.minor, index=index, subclass=subclass, warmup=warmup,
             schedule=[dict(event, original=original) for original, event in schedule])
        for index, subclass, warmup, schedule in product(
            (0, 700, (1 << 63) - 2, (1 << 63) - 1, -(1 << 63) - 1, 1 << 100, -(1 << 100)),
            (False, True), ([], [item(1), stop(4), fail, item(2)]), schedules)
    ]
    expected = [observe_reduction(row) for row in rows]
    with tempfile.TemporaryDirectory(prefix="molt-enumerate-reduction-") as d:
        request = Path(d) / "request.json"

        def run(data):
            request.write_text(json.dumps({"version": 1, "operation": op, "inputs": data}),
                               encoding="utf-8")
            return subprocess.run([checker, request], capture_output=True, text=True, timeout=20)

        actual = read_reply(checker, op, run(rows), len(rows))
        compare_rows(checker, op, rows, expected, actual)
        for field, value in (("minor", 16), ("index", None), ("schedule", [{"original": 1}])):
            row = dict(rows[0], **{field: value})
            require_equal(checker, op, row, 2, run([row]).returncode, kind="protocol_error")
    record_reference_pass(checker, op, rows, expected, actual, [
        script, script.with_name("conformance_evidence.py"), spec_sources / "Main.lean",
        spec_sources / "EnumerateProtocol.lean",
    ])
    print(f"{len(rows)} enumerate reduction observations matched CPython {sys.version.split()[0]}")


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_enumerate_protocol.py /path/to/python_spec")
    checker = Path(sys.argv[1]).resolve(strict=True)
    op = "builtin.enumerate_protocol"
    script = Path(__file__).resolve()
    fixture = script.with_name("enumerate_protocol_reference.py")
    witness = runpy.run_path(str(fixture))
    rows = witness["rows"]()
    observe = witness["observe"]
    with tempfile.TemporaryDirectory(prefix="molt-enumerate-") as d:
        request = Path(d) / "request.json"

        def run(data):
            request.write_text(json.dumps({"version": 1, "operation": op, "inputs": data}),
                               encoding="utf-8")
            return subprocess.run([checker, request], capture_output=True, text=True, timeout=20)

        reply = read_reply(checker, op, run(rows), len(rows))
        expected = json.loads(json.dumps([observe(**row) for row in rows]))
        compare_rows(checker, op, rows, expected, reply)
        for key, value in (("start", "other"), ("source", "other"), ("pulls", None)):
            invalid = dict(rows[0], **{key: value})
            require_equal(checker, op, invalid, 2, run([invalid]).returncode,
                          kind="protocol_error")
    spec_sources = script.parents[1] / "lean/MoltPython/Spec"
    record_reference_pass(checker, op, rows, expected, reply, [
        script, fixture,
        script.with_name("conformance_evidence.py"), spec_sources / "Main.lean",
        spec_sources / "EnumerateProtocol.lean",
    ])
    print(f"{len(rows)} enumerate cursor traces matched "
          f"CPython {sys.version.split()[0]}; "
          "3 invalid requests rejected")

    verify_reduction(checker, script, spec_sources)

if __name__ == "__main__":
    main()
