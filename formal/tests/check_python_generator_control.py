"""Real CPython oracle for a two-yield generator and three close handlers."""

import itertools
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from conformance_evidence import compare_rows, read_reply, require_equal

OP = "generator.control"


def render(value):
    return "none" if value is None else str(value)


def observe(case):
    events = []
    failure = LookupError("injected")

    def task():
        events.append("enter")
        try:
            received = yield 11
            events.append("received:" + render(received))
            yield received
            events.append("after_second")
            return 23
        except GeneratorExit:
            events.append("caught_close")
            if case["handler"] == "return":
                return 17
            if case["handler"] == "ignore":
                yield 19
                events.append("after_ignored")
                return 29
            raise
        finally:
            events.append("finally")

    g = task()
    observations = []
    for action in [*case["actions"], "next", "next", "next"]:
        offset = len(events)
        try:
            if action == "close":
                result = "close:" + render(g.close())
            elif action == "throw":
                result = "yield:" + render(g.throw(failure))
            elif action.startswith("send_"):
                result = "yield:" + render(g.send(7 if action == "send_value" else None))
            else:
                result = "yield:" + render(next(g))
        except StopIteration as exc:
            result = "stop:" + render(exc.value)
        except LookupError as exc:
            assert exc is failure
            result = "same:LookupError"
        except (TypeError, RuntimeError) as exc:
            result = "raise:" + type(exc).__name__
        observations.append({"events": events[offset:], "result": result})
    assert g.gi_frame is None
    return observations


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_generator_control.py /path/to/python_spec")
    checker = Path(sys.argv[1]).resolve(strict=True)
    actions = ("next", "send_none", "send_value", "throw", "close")
    inputs = [dict(minor=sys.version_info.minor, handler=handler, actions=sequence)
              for handler in ("propagate", "return", "ignore")
              for sequence in itertools.product(actions, repeat=3)]
    with tempfile.TemporaryDirectory(prefix="molt-generator-control-") as temp:
        request = Path(temp) / "request.json"

        def run(rows):
            request.write_text(json.dumps({"version": 1, "operation": OP, "inputs": rows}),
                               encoding="utf-8")
            return subprocess.run([checker, request], capture_output=True, text=True, timeout=20)

        actual = read_reply(checker, OP, run(inputs), len(inputs))
        compare_rows(checker, OP, inputs, [observe(case) for case in inputs], actual)
        for changes in ({"minor": 11}, {"handler": "unsupported"}, {"actions": []},
                        {"actions": ["next", "reenter", "close"]}):
            invalid = dict(inputs[0], **changes)
            require_equal(checker, OP, invalid, 2, run([invalid]).returncode,
                          kind="protocol_error")
    print(f"{len(inputs)} generator-control traces matched CPython {sys.version.split()[0]}; "
          "4 invalid requests rejected")


if __name__ == "__main__":
    main()
