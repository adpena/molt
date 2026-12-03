"""CPython reference check for selector order, prior active identity and exhaustion."""
import itertools
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal

OP = "exception.group_selector_custody"
ROOTS = ("naked", "flat", "nested")
FIRST = ("miss", "whole", "partial")
LATER = ("value", "type", "all", "miss", "number", "group", "raise")


def leaves(exc):
    if isinstance(exc, BaseExceptionGroup):
        return [label for child in exc.exceptions for label in leaves(child)]
    return [str(exc)]


def observe(row):
    v = ValueError("v0")
    t = TypeError("t0")
    original = {
        "naked": v,
        "flat": ExceptionGroup("root", [v, t]),
        "nested": ExceptionGroup("root", [v, ExceptionGroup("inner", [t])]),
    }[row["root"]]
    marker = LookupError("selector marker")
    events = []
    first = None

    def identity(exc):
        if exc is original:
            return "original"
        if first is not None and exc is first:
            return "first"
        return "other"

    def initial():
        events.append(["selector", 0, identity(sys.exception())])
        return {"miss": KeyError, "whole": Exception, "partial": ValueError}[row["first"]]

    def subsequent():
        events.append(["selector", 1, identity(sys.exception())])
        if row["later"] == "raise":
            raise marker
        return {
            "value": ValueError, "type": TypeError, "all": Exception,
            "miss": KeyError, "number": 42, "group": ExceptionGroup,
        }[row["later"]]

    try:
        try:
            raise original
        except* initial() as match:
            first = match
            events.append(["handler", 0, sys.exception() is match, leaves(match)])
        except* subsequent() as match:
            events.append(["handler", 1, sys.exception() is match, leaves(match)])
    except BaseException as error:
        if error is marker or isinstance(error, TypeError) and error is not t:
            events.append(["error", type(error).__name__, str(error), error is marker,
                           identity(error.__context__)])
        else:
            events.append(["residual", leaves(error)])
    return events


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_except_star_selectors.py /path/to/python_spec")
    checker = Path(sys.argv[1]).resolve(strict=True)
    inputs = [dict(root=root, first=first, later=later) for root, first, later in
              itertools.product(ROOTS, FIRST, LATER)]
    with tempfile.TemporaryDirectory(prefix="molt-except-star-selectors-") as temp:
        request = Path(temp) / "request.json"

        def run(rows):
            request.write_text(json.dumps({"version": 1, "operation": OP, "inputs": rows}),
                               encoding="utf-8")
            return subprocess.run([checker, request], capture_output=True, text=True, timeout=20)

        actual = read_reply(checker, OP, run(inputs), len(inputs))
        expected = [observe(row) for row in inputs]
        compare_rows(checker, OP, inputs, expected, actual)
        for key in ("root", "first", "later"):
            wrong = dict(inputs[0], **{key: "unknown"})
            require_equal(checker, OP, wrong, 2, run([wrong]).returncode, kind="protocol_error")
    script = Path(__file__).resolve()
    spec = script.parents[1] / "lean/MoltPython/Spec"
    record_reference_pass(checker, OP, inputs, expected, actual, [
        script, script.with_name("conformance_evidence.py"),
        spec / "Main.lean", spec / "ExceptionGroup.lean",
    ])
    print(f"{len(inputs)} active-selector traces matched CPython {sys.version.split()[0]}; "
          "3 invalid requests rejected")


if __name__ == "__main__":
    main()
