"""Record runtime evidence for int's implicit conversion slots, not direct calls."""
from itertools import product
import sys
import warnings as warning_api


def rows():
    slots = ("absent", "exact", "subtype", "non-int", "fail")
    truncations = ("absent", "exact", "subtype", "indexable", "bad-index",
                   "non-integral", "fail")
    return [dict(minor=sys.version_info.minor, int_slot=i, index_slot=x,
                 trunc_slot=t, warnings=w)
            for i, x, t, w in product(slots, slots, truncations,
                                      ("always", "error", "ignore"))]


def observe(minor, int_slot, index_slot, trunc_slot, warnings):
    assert minor == sys.version_info.minor
    trace = []

    class IntSubclass(int):
        pass

    def make_slot(name, outcome):
        def callback(self):
            trace.append(name)
            if outcome == "fail":
                raise ValueError("callback")
            if outcome in ("non-int", "non-integral"):
                return "unusable"
            if outcome == "subtype":
                return IntSubclass(73)
            if outcome in ("indexable", "bad-index"):
                result = "exact" if outcome == "indexable" else "non-int"
                return type("Truncated", (), {"__index__": make_slot("result-index", result)})()
            assert outcome == "exact"
            return 71
        return callback

    def showwarning(message, category, *args, **kwargs):
        assert category is DeprecationWarning
        for token, label in (("__trunc__", "trunc"), ("__index__", "index"),
                             ("__int__", "int")):
            if token in str(message):
                trace.append(label + "-warning")
                return
        raise AssertionError(message)

    methods = {}
    for name, outcome in (("int", int_slot), ("index", index_slot), ("trunc", trunc_slot)):
        if outcome != "absent":
            methods[f"__{name}__"] = make_slot(name, outcome)
    receiver = type("Receiver", (), methods)()
    with warning_api.catch_warnings():
        warning_api.simplefilter(warnings, DeprecationWarning)
        warning_api.showwarning = showwarning
        try:
            value = int(receiver)
        except (TypeError, ValueError, DeprecationWarning) as exc:
            return dict(trace=trace, result=type(exc).__name__, value=None)
    assert type(value) is int
    return dict(trace=trace, result="int", value=value)
