"""Compare filter acquisition, lazy predicate effects and continuation with CPython."""

from itertools import product
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal


class Finished(StopIteration):
    pass


def observe(row):
    events = []
    same = {
        f"same-{boundary}-{kind}": (Finished(boundary) if kind == "stop" else LookupError(boundary))
        for boundary, kind in product(("acquire", "source", "predicate", "truth"), ("error", "stop"))
    }
    admitted = {}
    fallback = object()

    def thrown(boundary, kind):
        raise same[f"same-{boundary}-{kind}"]

    class Item:
        def __init__(self, i, action):
            self.i, self.action = i, action

        def __bool__(self):
            events.append(["truth", str(self.i)])
            if self.action == "truth-error":
                thrown("truth", "error")
            if self.action == "truth-stop":
                thrown("truth", "stop")
            return self.action != "drop"

    class Source:
        def __init__(self):
            self.cursor = 0

        def __iter__(self):
            events.append(["iter"])
            if row.get("acquire", "ok") != "ok":
                thrown("acquire", row["acquire"])
            return self

        def __next__(self):
            index = self.cursor
            events.append(["pull", str(index)])
            if index == len(row["trials"]):
                raise StopIteration()
            self.cursor += 1
            action = row["trials"][index]
            if action in ("source-error", "source-stop"):
                thrown("source", action.split("-")[1])
            if action == "none-item":
                return None
            value = Item(index, action)
            admitted[index] = value
            return value

    def choose(value):
        index = source.cursor - 1
        action = row["trials"][index]
        events.append(["predicate", str(index)])
        assert (value is None and action == "none-item") or admitted[index] is value
        if action in ("predicate-error", "predicate-stop"):
            thrown("predicate", action.split("-")[1])
        return Item(index, action)

    def raised(error):
        identity = next((name for name, original in same.items() if error is original), None)
        return ["raise", type(error).__name__, identity or ("empty" if not error.args else str(error))]

    source = Source()
    try:
        fn = {"none": None, "bool": bool, "custom": choose}[row["predicate"]]
        stream = filter(fn, source)
    except Exception as error:
        return [events, raised(error), []]
    setup, events[:] = events[:], []
    def take(which, default):
        try:
            value = next(which, fallback) if default else next(which)
            if value is fallback:
                witness = "default"
            elif value is None:
                witness = "None"
            else:
                assert admitted[value.i] is value
                witness = f"item:{value.i}"
            outcome = ["return", witness]
        except Exception as error:
            outcome = raised(error)
        effects, events[:] = events[:], []
        return [effects, outcome]

    if "restored" not in row:
        return [setup, None, [take(stream, default) for default in row["defaults"]]]
    pre = take(stream, False) if row["warm"] else None
    kind, args = stream.__reduce__()
    identity = [kind is filter, args[0] is fn, args[1] is source,
                filter.__reduce__.__text_signature__]
    reduced, events[:] = events[:], []
    recreated = kind(*args)
    reconstructed, events[:] = events[:], []
    turns = [[which, *take(recreated if which else stream, default)]
             for which, default in zip(row["restored"], row["defaults"], strict=True)]
    return [setup, pre, identity, reduced, reconstructed, turns]


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_filter_protocol.py /path/to/python_spec")
    binary = Path(sys.argv[1]).resolve(strict=True)
    script = Path(__file__).resolve()
    spec = script.parents[1] / "lean/MoltPython/Spec"
    cases = (
        ("drop", "drop", "accept"), ("none-item", "accept"),
        ("source-error", "accept"), ("source-stop", "accept"),
        ("drop", "truth-error", "accept"), ("drop", "truth-stop", "accept"),
        ("drop", "predicate-error", "accept"), ("drop", "predicate-stop", "accept"),
        ("drop", "none-item", "drop"),
    )
    patterns = ([False] * 5, [True] * 5, [False, True, True, False, True])
    minor = sys.version_info.minor
    rows = [
        dict(minor=minor, acquire="ok", predicate=pred, trials=trials, defaults=defaults)
        for pred, trials, defaults in product(("none", "bool", "custom"), cases, patterns)
        if pred == "custom" or all(not t.startswith("predicate-") for t in trials)
    ] + [
        dict(minor=minor, acquire=acquire, predicate=pred, trials=["accept"], defaults=[True])
        for acquire, pred in product(("error", "stop"), ("none", "bool", "custom"))
    ]
    expected = [observe(row) for row in rows]
    turns = sum(len(row[2]) for row in expected)
    operation = "builtin.filter_protocol"
    with tempfile.TemporaryDirectory(prefix="molt-filter-protocol-") as tmp:
        request = Path(tmp) / "request.json"

        def run(data):
            request.write_text(json.dumps({"version": 1, "operation": operation, "inputs": data}),
                               encoding="utf-8")
            return subprocess.run([binary, request], capture_output=True, text=True, timeout=20)

        actual = read_reply(binary, operation, run(rows), len(rows))
        compare_rows(binary, operation, rows, expected, actual)
        for invalid in ({"minor": 16}, {"acquire": "other"}, {"trials": ["other"]},
                        {"predicate": "none", "trials": ["predicate-error"]}):
            row = rows[0] | invalid
            require_equal(binary, operation, row, 2, run([row]).returncode, kind="protocol_error")
    record_reference_pass(binary, operation, rows, expected, actual, [
        script, script.with_name("conformance_evidence.py"), spec / "Main.lean",
        spec / "FilterProtocol.lean", spec / "NextProtocol.lean",
    ])
    print(f"{len(rows)} filter programs and {turns} advances matched CPython {sys.version.split()[0]}")
    operation = "builtin.filter_reduction"
    rows = [
        dict(minor=minor, predicate=pred, trials=trials, warm=warm,
             defaults=[False, True, False, True, False],
             restored=[True, False, True, False, True])
        for pred, trials, warm in product(("none", "bool", "custom"), cases, (False, True))
        if pred == "custom" or all(not t.startswith("predicate-") for t in trials)
    ]
    expected = [observe(row) for row in rows]
    with tempfile.TemporaryDirectory(prefix="molt-filter-alias-") as tmp:
        request = Path(tmp) / "request.json"
        actual = read_reply(binary, operation, run(rows), len(rows))
        compare_rows(binary, operation, rows, expected, actual)
        for invalid in ({"minor": 16}, {"restored": []}, {"predicate": "invalid"}):
            row = rows[0] | invalid
            require_equal(binary, operation, row, 2, run([row]).returncode, kind="protocol_error")
    record_reference_pass(binary, operation, rows, expected, actual, [
        script, script.with_name("conformance_evidence.py"), spec / "Main.lean",
        spec / "FilterProtocol.lean", spec / "NextProtocol.lean",
    ])
    print(f"{len(rows)} filter reduction programs matched CPython {sys.version.split()[0]}")


if __name__ == "__main__":
    main()
