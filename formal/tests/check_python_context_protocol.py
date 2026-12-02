"""Real CPython oracle for a synchronous context manager's protected boundary."""
import itertools
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from conformance_evidence import compare_rows, read_reply, require_equal

OP = "context.manager_lifecycle"
SCENARIOS = (
    "normal", "return", "replace", "body", "bind", "enter", "enter-lookup", "exit-lookup",
)
DISPOSITIONS = ("suppress", "propagate", "truth-raise", "exit-raise")


def observe(scenario, disposition):
    events = []
    primary = ValueError("primary")
    replacement = RuntimeError("next")

    class Lookup:
        def __init__(self, role, callback):
            self.role = role
            self.callback = callback

        def __get__(self, instance, owner):
            assert instance is manager and owner is Manager
            events.append(["lookup", self.role])
            if scenario == self.role + "-lookup":
                raise primary
            return self.callback

    class Flag:
        def __bool__(self):
            events.append(["truth", sys.exception() is primary])
            if disposition == "truth-raise":
                raise replacement
            return disposition == "suppress"

    class Target:
        def __setattr__(self, name, value):
            events.append(["bind", name, value])
            if scenario == "bind":
                raise primary

    def enter():
        events.append(["enter"])
        if scenario == "enter":
            raise primary
        if scenario == "replace":
            Manager.__exit__ = lambda *args: events.append(["wrong-exit"])
        return 41

    def leave(kind, value, trace):
        events.append(["exit", kind is ValueError, value is primary,
                       trace is primary.__traceback__ if value is primary else trace is None,
                       sys.exception() is primary])
        if disposition == "exit-raise":
            raise replacement
        return Flag()

    class Manager:
        __enter__ = Lookup("enter", enter)
        __exit__ = Lookup("exit", leave)

    manager = Manager()
    target = Target()

    def fixture():
        with manager as target.value:
            events.append(["body"])
            if scenario == "body":
                raise primary
            if scenario == "return":
                return "returned"
        return "finished"

    try:
        events.append(["result", fixture()])
    except BaseException as error:
        events.append(["escape", type(error).__name__, error is primary,
                       error is replacement, error.__context__ is primary])
    return events


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_context_protocol.py /path/to/python_spec")
    checker = Path(sys.argv[1]).resolve(strict=True)
    minor = f"{sys.version_info.major}.{sys.version_info.minor}"
    if minor not in {"3.12", "3.13", "3.14", "3.15"}:
        raise SystemExit(f"unmodeled CPython {minor}")
    inputs = [dict(version=minor, scenario=s, disposition=d) for s, d in
              itertools.product(SCENARIOS, DISPOSITIONS)]
    with tempfile.TemporaryDirectory(prefix="molt-context-protocol-") as temp:
        request = Path(temp) / "request.json"

        def run(rows):
            request.write_text(json.dumps({"version": 1, "operation": OP, "inputs": rows}),
                               encoding="utf-8")
            return subprocess.run([checker, request], capture_output=True, text=True, timeout=20)

        actual = read_reply(checker, OP, run(inputs), len(inputs))
        expected = [observe(row["scenario"], row["disposition"]) for row in inputs]
        compare_rows(checker, OP, inputs, expected, actual)
        for key in ("version", "scenario", "disposition"):
            bad = dict(inputs[0], **{key: "unknown"})
            require_equal(checker, OP, bad, 2, run([bad]).returncode, kind="protocol_error")
    print(f"{len(inputs)} context-manager lifecycle traces matched CPython "
          f"{sys.version.split()[0]}; 3 invalid requests rejected")


if __name__ == "__main__":
    main()
