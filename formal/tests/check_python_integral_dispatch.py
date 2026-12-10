"""Pinned CPython oracle for math.floor, math.ceil and math.trunc."""
import json
import math
from pathlib import Path
import subprocess
import sys
import tempfile

from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal

OP = "math.integral_dispatch"

def inputs():
    rows = []
    for fn in ("floor", "ceil", "trunc"):
        simple = {"minor": sys.version_info.minor, "function": fn, "result": "object"}
        rows += [dict(simple, receiver="finite", quarters=n) for n in range(-64, 65)]
        rows += [dict(simple, receiver=kind) for kind in (
            "nan", "infinity", "huge-int", "float", "index", "both", "float-fails",
            "bad-index", "plain", "instance-shadow", "disabled", "bind-failure", "bind-other-failure")]
        rows += [dict(simple, receiver=kind, result=answer)
                 for kind in ("method", "descriptor")
                 for answer in ("object", "none", "not-implemented", "raises", "raises-attribute")]
        rows += [dict(simple, receiver="binding-replay", mutate=mutate) for mutate in (False, True)]
    return rows

def observe_binding_replay(name, mutate):
    hook = "__" + name + "__"
    trace = []
    marker = AttributeError("binding marker")
    sentinel = object()

    def old_float(self):
        trace.append("float:old")
        return -9.5

    def new_float(self):
        trace.append("float:new")
        return -1.75

    def new_hook(self):
        trace.append("call")
        return sentinel

    class Binding:
        def __get__(self, instance, owner):
            trace.append("bind")
            if mutate:
                owner.__float__ = new_float
                setattr(owner, hook, new_hook)
            raise marker

    obj = type("ReentrantReceiver", (), {hook: Binding(), "__float__": old_float})()
    def call():
        trace.clear()
        try:
            result = getattr(math, name)(obj)
        except Exception as exc:
            outcome = "AttributeError" if exc is marker else type(exc).__name__
        else:
            outcome = "object" if result is sentinel else str(result)
        return {"trace": trace.copy(), "outcome": outcome}

    return {"first": call(), "second": call()}


def observe(row):
    name, receiver, answer = (row[k] for k in ("function", "receiver", "result"))
    if receiver == "binding-replay":
        return observe_binding_replay(name, row["mutate"])
    magic = "__" + name + "__"
    trace = []
    result_object = object()
    bind_error = AttributeError("binding marker")
    call_error = RuntimeError("call marker")
    call_attr_error = AttributeError("call marker")
    bind_other_error = RuntimeError("binding marker")
    float_error = RuntimeError("float conversion marker")

    def returned():
        trace.append("call")
        if answer == "raises":
            raise call_error
        if answer == "raises-attribute":
            raise call_attr_error
        return {"object": result_object, "none": None, "not-implemented": NotImplemented}[answer]

    def fallback_float(self):
        trace.append("float")
        if receiver == "float-fails":
            raise float_error
        return -1.75

    def fallback_index(self):
        trace.append("index")
        return None if receiver == "bad-index" else -7

    class Descriptor:
        def __get__(self, instance, owner):
            trace.append("bind")
            if receiver == "bind-failure":
                raise bind_error
            if receiver == "bind-other-failure":
                raise bind_other_error
            return returned

    if receiver == "finite":
        obj = row["quarters"] / 4.0
    elif receiver == "nan":
        obj = float("nan")
    elif receiver == "infinity":
        obj = float("-inf")
    elif receiver == "huge-int":
        obj = 10**400
    else:
        attrs = {}
        if receiver in ("float", "both", "float-fails", "bind-failure", "bind-other-failure", "method", "descriptor", "disabled"):
            attrs["__float__"] = fallback_float
        if receiver in ("index", "both", "float-fails", "bad-index"):
            attrs["__index__"] = fallback_index
        if receiver == "method":
            attrs[magic] = lambda self: returned()
        elif receiver in ("descriptor", "bind-failure", "bind-other-failure"):
            attrs[magic] = Descriptor()
        elif receiver == "disabled":
            attrs[magic] = None
        obj = type("FixtureReceiver", (), attrs)()
        if receiver == "instance-shadow":
            setattr(obj, magic, returned)
    try:
        out = getattr(math, name)(obj)
    except Exception as exc:
        outcome = ("CallError" if exc is call_error else "FloatError" if exc is float_error
                   else "AttributeError" if exc is bind_error else "CallAttributeError" if exc is call_attr_error
                   else "BindError" if exc is bind_other_error else type(exc).__name__)
    else:
        outcome = ("object" if out is result_object else "None" if out is None
                   else "NotImplemented" if out is NotImplemented else str(out) if type(out) is int
                   else "unexpected:" + type(out).__name__)
    return {"trace": trace, "outcome": outcome}

def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage: check_python_integral_dispatch.py /path/to/python_spec")
    checker = Path(sys.argv[1]).resolve(strict=True)
    script = Path(__file__).resolve()
    rows = inputs()
    expected = [observe(row) for row in rows]
    with tempfile.TemporaryDirectory(prefix="molt-math-integral-") as root:
        request = Path(root) / "request.json"
        def replay(data):
            request.write_text(json.dumps({"version": 1, "operation": OP, "inputs": data}),
                               encoding="utf-8")
            return subprocess.run([checker, request], capture_output=True, text=True, timeout=15)
        observed = read_reply(checker, OP, replay(rows), len(rows))
        compare_rows(checker, OP, rows, expected, observed)
        for key, val in (("function", "round"), ("receiver", "unknown"), ("quarters", 65),
                         ("quarters", 0.25), ("result", "unset"), ("minor", 16)):
            invalid = dict(rows[0], **{key: val})
            rejected = replay([invalid])
            require_equal(checker, OP, invalid, 2, rejected.returncode, kind="protocol_error")
            require_equal(checker, OP, invalid, "", rejected.stdout, kind="protocol_output")
        binding = next(row for row in rows if row["receiver"] == "binding-replay")
        for invalid in (dict(binding, mutate="false"), {k: v for k, v in binding.items() if k != "mutate"}):
            rejected = replay([invalid])
            require_equal(checker, OP, invalid, 2, rejected.returncode, kind="protocol_error")
            require_equal(checker, OP, invalid, "", rejected.stdout, kind="protocol_output")
    spec = script.parents[1] / "lean/MoltPython/Spec"
    record_reference_pass(checker, OP, rows, expected, observed, [script,
        script.with_name("conformance_evidence.py"), spec / "Main.lean", spec / "RoundDispatch.lean"])
    print(f"{len(rows)} integral math dispatch and exact quarter rows matched "
          f"CPython {sys.version.split()[0]}; eight malformed controls rejected")

if __name__ == "__main__":
    main()
