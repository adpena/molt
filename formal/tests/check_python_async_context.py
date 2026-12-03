"""CPython oracle for async context lookup, await admission, and exit effects."""
import itertools
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from async_context_custody_reference import observe as observe_custody
from conformance_evidence import compare_rows, read_reply, require_equal

OP = "context.async_manager_lifecycle"
SCENARIOS = (
    "normal", "return", "replace", "body", "bind", "enter", "enter-await",
    "enter-lookup", "exit-lookup",
)
DISPOSITIONS = ("suppress", "propagate", "truth-raise", "exit-raise")


def observe(scenario, disposition):
    events = []
    primary, replacement = ValueError("primary"), RuntimeError("exit")

    class Step:
        def __init__(self, site, answer=None, error=None):
            self.site, self.answer, self.error = site, answer, error

        def __await__(self):
            events.append(["await", self.site, sys.exception() is primary])
            yield self.site
            events.append(["resume", self.site, sys.exception() is primary])
            if self.error is not None:
                raise self.error
            return self.answer

    class Lookup:
        def __init__(self, name, callback):
            self.name, self.callback = name, callback

        def __get__(self, instance, owner):
            assert instance is manager and owner is Manager
            events.append(["lookup", self.name])
            if scenario == self.name + "-lookup":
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

    def poison(*args):
        events.append(["unexpected-lookup"])
        return Step("wrong")

    def enter():
        events.append(["enter"])
        if scenario == "enter":
            raise primary
        if scenario == "replace":
            Manager.__aexit__ = poison
        return Step("enter", 41, primary if scenario == "enter-await" else None)

    def leave(kind, value, trace):
        events.append(["exit", kind is ValueError, value is primary,
                       trace is primary.__traceback__ if value is primary else trace is None,
                       sys.exception() is primary])
        return Step("exit", Flag(), replacement if disposition == "exit-raise" else None)

    class Manager:
        __aenter__ = Lookup("enter", enter)
        __aexit__ = Lookup("exit", leave)

        def __getattribute__(self, name):
            if name in ("__aenter__", "__aexit__"):
                events.append(["unexpected-lookup"])
            return object.__getattribute__(self, name)

    manager, target = Manager(), Target()
    manager.__aenter__ = poison
    manager.__aexit__ = poison

    async def run():
        async with manager as target.value:
            events.append(["body"])
            await Step("body")
            if scenario == "body":
                raise primary
            if scenario == "return":
                return "returned"
        return "finished"

    coroutine = run()
    try:
        while True:
            events.append(["suspend", coroutine.send(None)])
    except StopIteration as stop:
        events.append(["result", stop.value])
    except BaseException as error:
        events.append(["escape", type(error).__name__, error is primary,
                       error is replacement, error.__context__ is primary])
    return events


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_async_context.py /path/to/python_spec")
    checker = Path(sys.argv[1]).resolve(strict=True)
    version = f"{sys.version_info.major}.{sys.version_info.minor}"
    if version not in ("3.12", "3.13", "3.14", "3.15"):
        raise SystemExit(f"unmodeled CPython {version}")
    inputs = [dict(version=version, scenario=s, disposition=d) for s, d in
              itertools.product(SCENARIOS, DISPOSITIONS)]
    custody_inputs = [
        dict(version=version, scenario="exception-custody", body_fault=body, inner=inner, outer=outer)
        for body, inner, outer in itertools.product((False, True), DISPOSITIONS, DISPOSITIONS)
    ]
    with tempfile.TemporaryDirectory(prefix="molt-async-context-") as temp:
        request = Path(temp) / "request.json"

        def run(rows):
            request.write_text(json.dumps({"version": 1, "operation": OP, "inputs": rows}),
                               encoding="utf-8")
            return subprocess.run([checker, request], capture_output=True, text=True, timeout=20)

        actual = read_reply(checker, OP, run(inputs), len(inputs))
        compare_rows(checker, OP, inputs, [observe(r["scenario"], r["disposition"]) for r in inputs], actual)
        custody = read_reply(checker, OP, run(custody_inputs), len(custody_inputs))
        compare_rows(checker, OP, custody_inputs, [
            observe_custody(row["body_fault"], row["inner"], row["outer"])
            for row in custody_inputs
        ], custody)
        for key in ("body_fault", "inner", "outer"):
            invalid = dict(custody_inputs[0], **{key: "unknown"})
            require_equal(checker, OP, invalid, 2, run([invalid]).returncode, kind="protocol_error")
        for key in ("version", "scenario", "disposition"):
            invalid = dict(inputs[0], **{key: "unknown"})
            require_equal(checker, OP, invalid, 2, run([invalid]).returncode, kind="protocol_error")
    print(f"{len(inputs)} async context traces matched CPython {sys.version.split()[0]}; "
          f"{len(custody_inputs)} nested custody traces matched; 6 invalid requests rejected")


if __name__ == "__main__":
    main()
