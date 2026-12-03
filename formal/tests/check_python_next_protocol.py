"""Check public next() dispatch, exhaustion and exception identity."""

import itertools
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal


def observe(scenario, use_default):
    trace = []
    payload = object()
    default = object()

    class Finished(StopIteration):
        pass

    stop = Finished(payload, "extra-argument")
    other = ValueError("do not discard")

    class Slot:
        def __init__(self):
            self.__next__ = lambda: trace.append("instance")

        def __getattribute__(self, name):
            if name == "__next__":
                trace.append("getattribute")
            return object.__getattribute__(self, name)

        def __iter__(self):
            trace.append("iter")
            return self

        def __next__(self):
            trace.append("slot")
            if scenario == "slot-stop":
                raise stop
            if scenario == "slot-user":
                raise other
            return None if scenario == "none-item" else payload

    class Selected:
        def __get__(self, instance, owner):
            trace.append("descriptor")
            if scenario == "descriptor-stop":
                raise stop
            if scenario == "descriptor-user":
                raise other

            def call():
                trace.append("call")
                return payload

            return call

    class DescriptorSlot:
        __next__ = Selected()

    class OnlyInstance:
        def __init__(self):
            self.__next__ = lambda: trace.append("instance") or payload

    class OnlyIter:
        def __iter__(self):
            trace.append("iter")
            return iter(())

    class Disabled:
        __next__ = None

    def generator():
        trace.append("generator")
        if False:
            yield
        return payload

    if scenario.startswith("descriptor-"):
        source = DescriptorSlot()
    elif scenario in ("item", "none-item", "slot-stop", "slot-user"):
        source = Slot()
    else:
        source = {
            "instance-only": OnlyInstance, "iter-only": OnlyIter, "none-slot": Disabled,
            "native-empty": lambda: iter(()), "native-return": generator,
        }[scenario]()
    try:
        value = next(source, default) if use_default else next(source)
    except Exception as exc:
        if exc is stop and exc.value is payload and exc.args == (payload, "extra-argument"):
            witness = "same-stop"
        elif exc is other:
            witness = "same-user"
        elif isinstance(exc, StopIteration) and exc.value is payload:
            witness = "payload"
        elif isinstance(exc, StopIteration) and not exc.args:
            witness = "empty"
        else:
            witness = str(exc)
        return [trace, ["raise", type(exc).__name__, witness]]
    return [trace, ["return", "default" if value is default else "payload" if value is payload else str(value)]]


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_next_protocol.py /path/to/python_spec")
    exe = Path(sys.argv[1]).resolve(strict=True)
    script = Path(__file__).resolve()
    spec = script.parents[1] / "lean/MoltPython/Spec"
    scenarios = (
        "item", "none-item", "slot-stop", "slot-user", "descriptor-item", "descriptor-stop",
        "descriptor-user", "instance-only", "iter-only", "none-slot", "native-empty", "native-return",
    )
    inputs = [
        {"minor": sys.version_info.minor, "scenario": scenario, "default": default}
        for scenario, default in itertools.product(scenarios, (False, True))
    ]
    expected = [observe(row["scenario"], row["default"]) for row in inputs]
    operation = "builtin.next_protocol"
    with tempfile.TemporaryDirectory(prefix="molt-next-") as folder:
        request = Path(folder) / "request.json"

        def run(rows):
            request.write_text(json.dumps({"version": 1, "operation": operation, "inputs": rows}), encoding="utf-8")
            return subprocess.run([exe, request], capture_output=True, text=True, timeout=20)

        actual = read_reply(exe, operation, run(inputs), len(inputs))
        compare_rows(exe, operation, inputs, expected, actual)
        for invalid in ({"minor": 16}, {"scenario": "attribute-fallback"}, {"default": None}):
            row = inputs[0] | invalid
            require_equal(exe, operation, row, 2, run([row]).returncode, kind="protocol_error")
    sources = [script, script.with_name("conformance_evidence.py"), spec / "Main.lean", spec / "NextProtocol.lean"]
    record_reference_pass(exe, operation, inputs, expected, actual, sources)
    print(f"{len(inputs)} public next observations matched CPython {sys.version.split()[0]}")


if __name__ == "__main__":
    main()
