import itertools
import json
import sys
import subprocess
import tempfile
from pathlib import Path

from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal

OP = "list.extend_protocol"


def observe(entry, hint, pulls):
    events = []
    visible = [90]
    marker = LookupError("marker")

    class Iterator:
        position = 0

        def __iter__(self):
            events.append(["unexpected-iterator-admission", visible[:]])
            return self

        def __length_hint__(self):
            events.append(["unexpected-iterator-hint", visible[:]])
            return 0

        def __next__(self):
            events.append(["next", visible[:]])
            i = self.position
            self.position += 1
            action = pulls[i] if i < len(pulls) else "stop"
            if action == "stop":
                raise StopIteration
            if action == "error":
                raise marker
            if action == "clear":
                visible.clear()
            return i

    class Source:
        def __iter__(self):
            events.append(["iter", visible[:]])
            if entry == "error":
                raise marker
            return Iterator()

        def __length_hint__(self):
            events.append(["hint", visible[:]])
            if hint == "error":
                raise marker
            if hint == "type-error":
                raise TypeError("use default hint")
            if hint == "clear":
                visible.clear()
            return 0

    try:
        result = visible.extend(Source())
    except LookupError as exc:
        outcome = "same-error" if exc is marker else "different-error"
    else:
        outcome = "none" if result is None else "different-result"
    return [events, outcome, visible]


def scenarios():
    actions = ("yield", "clear", "stop", "error")
    plans = [list(p) for k in range(4) for p in itertools.product(actions, repeat=k)]
    return [dict(entry=e, hint=h, pulls=p) for e, h, p in itertools.product(
        ("plain", "error"), ("plain", "clear", "error", "type-error"), plans
    )]


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_list_extend_protocol.py /path/to/python_spec")
    checker = Path(sys.argv[1]).resolve(strict=True)
    reference_rows = scenarios()
    rows = reference_rows
    expected = [observe(**row) for row in reference_rows]
    with tempfile.TemporaryDirectory(prefix="molt-list-extend-") as d:
        request = Path(d) / "request.json"

        def run(records):
            request.write_text(json.dumps({"version": 1, "operation": OP, "inputs": records}))
            return subprocess.run([checker, request], capture_output=True, text=True, timeout=20)

        reply = read_reply(checker, OP, run(rows), len(rows))
        compare_rows(checker, OP, rows, expected, reply)
        for invalid in (dict(rows[0], entry="unknown"), dict(rows[0], hint="unknown"),
                        dict(rows[0], pulls=["made-up"])):
            require_equal(checker, OP, invalid, 2, run([invalid]).returncode, kind="protocol_error")
    script = Path(__file__).resolve()
    spec = script.parents[1] / "lean/MoltPython/Spec"
    record_reference_pass(checker, OP, rows, expected, reply, [
        script, script.with_name("conformance_evidence.py"),
        spec / "Main.lean", spec / "ListProtocol.lean",
    ])
    print(f"{len(rows)} list.extend protocol observations matched CPython "
          f"{sys.version.split()[0]}; 3 invalid requests rejected")


if __name__ == "__main__":
    main()
