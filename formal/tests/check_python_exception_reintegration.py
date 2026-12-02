"""Real CPython oracle for bounded except-star reintegration."""

import itertools
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from conformance_evidence import compare_rows, read_reply, require_equal

OP = "exception.group_reintegration"
ACTIONS = ("handle", "bare", "explicit", "new")


def observe(case):
    leaves = [ValueError("v0"), TypeError("t0"), ValueError("v1"), KeyboardInterrupt("k0")]
    ids = {str(e): e for e in leaves}
    mids = (("t0", "v1") if case["nested"] else ())
    members = [ids["v0"], BaseExceptionGroup("inner", [ids[s] for s in mids])] if mids else leaves[:3]
    root = BaseExceptionGroup("root", members + ([ids["k0"]] if case["unmatched"] else []))
    raised = [RuntimeError("new0"), RuntimeError("new1")]
    observed = []
    originals = []
    classes = (ValueError, TypeError) if case["order"] == "vt" else (TypeError, ValueError)

    def shape(exc):
        if isinstance(exc, BaseExceptionGroup):
            g = {"name": exc.message, "kind": type(exc).__name__,
                 "items": [shape(e) for e in exc.exceptions]}
            if exc.message == "root":
                g["explicit"] = [i for i, e in enumerate(originals)
                                 if exc is e and case["actions"][i] == "explicit"]
            return g
        name = str(exc)
        if name in ids:
            assert exc is ids[name]
        else:
            index = 0 if name == "new0" else 1
            assert exc is raised[index] and exc.__context__ is originals[index]
        return name

    final = None
    try:
        try:
            raise root
        except* classes[0] as group:
            originals.append(group)
            observed.append(shape(group))
            if case["actions"][0] == "bare":
                raise
            if case["actions"][0] == "explicit":
                raise group
            if case["actions"][0] == "new":
                raise raised[0]
        except* classes[1] as group:
            originals.append(group)
            observed.append(shape(group))
            if case["actions"][1] == "bare":
                raise
            if case["actions"][1] == "explicit":
                raise group
            if case["actions"][1] == "new":
                raise raised[1]
    except BaseException as exc:
        final = shape(exc)
    # The handler observation represents the incoming group, not the later explicit raise.
    for event in observed:
        event["explicit"] = []
    assert len(observed) == 2
    return {"handlers": observed, "final": final}


def cases():
    return [dict(order=order, unmatched=unmatched, nested=nested, actions=actions)
            for order, unmatched, nested, actions in itertools.product(
                ("vt", "tv"), (False, True), (False, True), itertools.product(ACTIONS, repeat=2))]


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_exception_reintegration.py /path/to/python_spec")
    checker = Path(sys.argv[1]).resolve(strict=True)
    inputs = cases()
    with tempfile.TemporaryDirectory(prefix="molt-exception-reintegration-") as temp:
        request = Path(temp) / "request.json"

        def run(rows):
            request.write_text(json.dumps({"version": 1, "operation": OP, "inputs": rows}),
                               encoding="utf-8")
            return subprocess.run([checker, request], capture_output=True, text=True, timeout=20)

        actual = read_reply(checker, OP, run(inputs), len(inputs))
        compare_rows(checker, OP, inputs, [observe(row) for row in inputs], actual)
        for changes in ({"order": "vv"}, {"actions": []}, {"actions": ["unknown", "handle"]},
                        {"unmatched": "yes"}):
            invalid = dict(inputs[0], **changes)
            require_equal(checker, OP, invalid, 2, run([invalid]).returncode, kind="protocol_error")
    print(f"{len(inputs)} except-star reintegration traces matched CPython {sys.version.split()[0]}; "
          "4 invalid requests rejected")


if __name__ == "__main__":
    main()
