"""Real CPython oracle for PEP 380 delegation to a generic iterator."""

from itertools import product
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal

OP = "generator.delegation"


def observe(case):
    events = []
    injected = LookupError("injected")
    inner_error = ValueError("inner")
    seen = False

    class Delegate:
        def __iter__(self):
            events.append("iter")
            return self

        def __next__(self):
            nonlocal seen
            events.append("next")
            if not seen:
                seen = True
                return 11
            raise StopIteration(19)

    def method_result(result):
        if result == "yield":
            return 13
        if result == "stop":
            raise StopIteration(17)
        raise inner_error

    def send(self, arg):
        events.append(f"send:{arg}")
        return method_result(case["send"])

    def throw(self, arg):
        assert arg is injected
        events.append("throw:same")
        return method_result(case["throw"])

    def close(self):
        events.append("close")
        if case["close"] == "fail":
            raise inner_error
        return 41  # The delegate's close result does not become the outer result.

    lookup = case.get("send_lookup", "ordinary")
    if lookup != "ordinary":
        def lookup_send(self):
            events.append("lookup:send")
            if lookup == "binds":
                return send.__get__(self, Delegate)
            if lookup == "stops":
                raise StopIteration(29)
            if lookup == "fails":
                raise inner_error
            if lookup == "noncallable":
                return 17
            raise AttributeError("send")

        Delegate.send = property(lookup_send)
    elif case["send"] != "absent":
        Delegate.send = send
    if case["throw"] != "absent":
        Delegate.throw = throw
    if case["close"] != "absent":
        Delegate.close = close

    def outer():
        events.append("outer_enter")
        try:
            value = yield from Delegate()
            events.append(f"delegate_result:{value}")
            yield value
            return 23
        finally:
            events.append("outer_finally")

    g = outer()
    out = []
    for action in [*case["actions"], "next", "next", "next", "next"]:
        offset = len(events)
        try:
            if action == "close":
                result = "close:" + str(g.close()).lower()
            elif action == "throw":
                result = f"yield:{g.throw(injected)}"
            elif action.startswith("send_"):
                result = f"yield:{g.send(7 if action == 'send_value' else None)}"
            else:
                result = f"yield:{next(g)}"
        except StopIteration as exc:
            result = "stop:" + str(exc.value).lower()
        except (LookupError, ValueError) as exc:
            assert exc is (injected if isinstance(exc, LookupError) else inner_error)
            result = f"same:{type(exc).__name__}"
        except (AttributeError, TypeError) as exc:
            result = f"raise:{type(exc).__name__}"
        out.append({"events": events[offset:], "result": result})
    assert g.gi_frame is None
    return out


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_delegation.py /path/to/python_spec")
    checker = Path(sys.argv[1]).resolve(strict=True)
    methods = ("absent", "yield", "stop", "fail")
    actions = ("next", "send_none", "send_value", "throw", "close")
    inputs = [dict(send=s, throw=t, close=c, actions=seq)
              for s, t, c, seq in product(methods, methods, ("absent", "return", "fail"),
                                       product(actions, repeat=3))]
    inputs += [dict(send=s, send_lookup=lookup, throw="absent", close="absent", actions=seq)
               for lookup, s in (("binds", "yield"), ("binds", "stop"), ("binds", "fail"),
                                 ("stops", "absent"), ("fails", "absent"),
                                 ("noncallable", "absent"), ("missing", "absent"))
               for seq in product(actions, repeat=3)]
    with tempfile.TemporaryDirectory(prefix="molt-generator-delegation-") as temp:
        request = Path(temp) / "request.json"

        def run(rows):
            request.write_text(json.dumps({"version": 1, "operation": OP, "inputs": rows}),
                               encoding="utf-8")
            return subprocess.run([checker, request], capture_output=True, text=True, timeout=20)

        actual = read_reply(checker, OP, run(inputs), len(inputs))
        expected = [observe(case) for case in inputs]
        compare_rows(checker, OP, inputs, expected, actual)
        for changes in ({"send": "other"}, {"throw": "other"}, {"close": "yield"},
                        {"actions": []}, {"actions": ["next", "next", "reenter"]},
                        {"send_lookup": "other"}, {"send_lookup": 0},
                        {"send_lookup": "binds", "send": "absent"}):
            invalid = dict(inputs[0], **changes)
            require_equal(checker, OP, invalid, 2, run([invalid]).returncode,
                          kind="protocol_error")
    script = Path(__file__).resolve()
    spec = script.parents[1] / "lean/MoltPython/Spec"
    record_reference_pass(checker, OP, inputs, expected, actual, [
        script, script.with_name("conformance_evidence.py"), spec / "Main.lean",
        spec / "Delegation.lean",
    ])
    print(f"{len(inputs)} delegation traces matched CPython {sys.version.split()[0]}; "
          "8 invalid requests rejected")


if __name__ == "__main__":
    main()
