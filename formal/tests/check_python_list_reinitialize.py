"""Compare a bounded list.__init__ publication protocol with real CPython."""

import itertools
import json
import subprocess
import sys
import tempfile
from pathlib import Path

from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal

OP = "list.reinitialize"


def observe(argument, retire, entry, hint, pulls):
    events = []
    visible = []
    marker = LookupError("marker")
    armed = True

    def snapshot():
        return [item if type(item) is int else 90 for item in visible]

    class Victim:
        def __del__(self):
            if armed:
                events.append(["drop", snapshot()])
                if retire == "append":
                    visible.append(91)

    class Iterator:
        position = 0

        def __iter__(self):
            events.append(["unexpected-iterator-admission", snapshot()])
            return self

        def __length_hint__(self):
            events.append(["unexpected-iterator-hint", snapshot()])
            return 0

        def __next__(self):
            events.append(["next", snapshot()])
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
            events.append(["iter", snapshot()])
            if entry == "error":
                raise marker
            return Iterator()

        def __length_hint__(self):
            events.append(["hint", snapshot()])
            if hint == "error":
                raise marker
            if hint == "type-error":
                raise TypeError("use default hint")
            if hint == "clear":
                visible.clear()
            return 0

    if retire != "empty":
        visible.append(Victim())
    try:
        if argument == "bad-arity":
            result = list.__init__(visible, [], [])
        elif argument == "omitted":
            result = list.__init__(visible)
        elif argument == "none":
            result = list.__init__(visible, None)
        elif argument == "self":
            result = list.__init__(visible, visible)
        else:
            result = list.__init__(visible, Source())
    except LookupError as exc:
        outcome = "same-error" if exc is marker else "different-error"
    except TypeError:
        outcome = "type-error"
    else:
        outcome = "none" if result is None else "different-result"
    checkpoint = snapshot()
    armed = False  # Cleanup must not add a callback to the admission observation.
    visible.clear()
    return [events, outcome, checkpoint]


def scenarios():
    actions = ("yield", "clear", "stop", "error")
    plans = [list(p) for k in range(3) for p in itertools.product(actions, repeat=k)]
    rows = []
    for retire in ("empty", "watch", "append"):
        for argument in ("bad-arity", "omitted", "none", "self"):
            rows.append(dict(argument=argument, retire=retire, entry="plain", hint="plain", pulls=[]))
        rows.extend(dict(argument="generic", retire=retire, entry=e, hint=h, pulls=p)
                    for e, h, p in itertools.product(
                        ("plain", "error"), ("plain", "clear", "error", "type-error"), plans))
    return rows


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_list_reinitialize.py /path/to/python_spec")
    checker = Path(sys.argv[1]).resolve(strict=True)
    rows = scenarios()
    expected = [observe(**row) for row in rows]
    with tempfile.TemporaryDirectory(prefix="molt-list-reinitialize-") as d:
        request = Path(d) / "request.json"

        def run(records):
            request.write_text(json.dumps({"version": 1, "operation": OP, "inputs": records}))
            return subprocess.run([checker, request], capture_output=True, text=True, timeout=20)

        reply = read_reply(checker, OP, run(rows), len(rows))
        compare_rows(checker, OP, rows, expected, reply)
        for invalid in (dict(rows[0], argument="unknown"), dict(rows[0], retire="unknown"),
                        dict(rows[0], pulls=["yield"])):
            require_equal(checker, OP, invalid, 2, run([invalid]).returncode, kind="protocol_error")
    script = Path(__file__).resolve()
    spec = script.parents[1] / "lean/MoltPython/Spec"
    record_reference_pass(checker, OP, rows, expected, reply, [
        script, script.with_name("conformance_evidence.py"),
        spec / "Main.lean", spec / "ListProtocol.lean", spec / "ListStore.lean",
    ])
    print(f"{len(rows)} list reinitialization observations matched CPython "
          f"{sys.version.split()[0]}; 3 invalid requests rejected")


if __name__ == "__main__":
    main()
