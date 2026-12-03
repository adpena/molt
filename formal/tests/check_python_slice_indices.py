"""Exercise arbitrary-precision slice.indices and its index callback order."""
import itertools
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal

OP = "builtin.slice_indices"
N = 2**80


def field(mode, value=0):
    return {"mode": mode, "value": value}


def observe(row):
    events = []
    marker = LookupError("slice callback")

    class Index:
        def __init__(self, role, data):
            self.role = role
            self.data = data

        def __index__(self):
            events.append(self.role)
            if self.data["mode"] == "raise":
                raise marker
            if self.data["mode"] == "bad-return":
                return "not an integer"
            return self.data["value"]

    def value(role, data):
        if data["mode"] == "none":
            return None
        if data["mode"] == "int":
            return data["value"]
        return Index(role, data)

    length = value("length", row["length"])
    args = [value(role, data)
            for role, data in zip(("start", "stop", "step"), row["fields"])]
    try:
        result = slice(*args).indices(length)
    except (TypeError, ValueError, LookupError) as exc:
        return [events, ["raise", type(exc).__name__, exc is marker, True]]
    return [events, ["return", list(result), all(type(i) is int for i in result)]]


def rows():
    bounds = [field("none"), field("index", -N-5), field("index", -1),
              field("index", N+7), field("int", 3)]
    for size, step, start, stop in itertools.product(
        (field("index", 0), field("index", 5), field("int", N)),
        (field("none"), field("index", N+3), field("index", -1), field("int", -N)),
        bounds, bounds,
    ):
        yield {"length": size, "fields": [start, stop, step]}

    template = (field("index", 5), field("index", 1),
                field("index", 4), field("index", 2))
    for at, bad in itertools.product(range(4), (field("bad-return"), field("raise"))):
        parts = list(template)
        parts[at] = bad
        yield {"length": parts[0], "fields": parts[1:]}
    for length, step in itertools.product(
        (field("none"), field("index", -1), field("index", 5)),
        (field("index", 0), field("raise")),
    ):
        yield {"length": length, "fields": [field("raise"), field("raise"), step]}


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_slice_indices.py /path/to/python_spec")
    checker = Path(sys.argv[1]).resolve(strict=True)
    inputs = list(rows())
    expected = [observe(row) for row in inputs]
    with tempfile.TemporaryDirectory(prefix="molt-slice-indices-") as folder:
        request = Path(folder) / "request.json"

        def run(records):
            request.write_text(json.dumps({"version": 1, "operation": OP, "inputs": records}))
            return subprocess.run([checker, request], capture_output=True, text=True, timeout=20)

        reply = read_reply(checker, OP, run(inputs), len(inputs))
        compare_rows(checker, OP, inputs, expected, reply)
        for invalid in (dict(inputs[0], fields=[]), dict(inputs[0], length=field("invalid"))):
            require_equal(checker, OP, invalid, 2, run([invalid]).returncode, kind="protocol_error")
    script = Path(__file__).resolve()
    spec = script.parents[1] / "lean/MoltPython/Spec"
    record_reference_pass(checker, OP, inputs, expected, reply, [
        script, script.with_name("conformance_evidence.py"),
        spec / "Main.lean", spec / "RangeProtocol.lean", spec / "SliceGeometry.lean",
    ])
    print(f"{len(inputs)} slice indices observations matched CPython {sys.version.split()[0]}; "
          "2 invalid requests rejected")


if __name__ == "__main__":
    main()
