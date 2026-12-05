"""Observe exactly when the actual CPython dict subscription consults __missing__."""
from itertools import product


def cases():
    for op, hook, present in product(
        ("getitem", "get", "pop", "pop-default", "setdefault", "contains"),
        ("absent", "bound", "raises", "inserts", "instance", "noncallable",
         "descriptor-attribute-error", "descriptor-runtime-error"),
        (False, True),
    ):
        yield {"operation": op, "hook": hook, "present": present}


def observe(row):
    trace = []
    fault = (AttributeError("missing descriptor failed")
             if row["hook"] == "descriptor-attribute-error"
             else RuntimeError("missing method or descriptor failed"))

    class MissingDescriptor:
        def __get__(self, receiver, owner):
            trace.append("descriptor")
            if row["hook"] in ("descriptor-attribute-error", "descriptor-runtime-error"):
                raise fault
            if row["hook"] == "noncallable":
                return 17
            return method.__get__(receiver, owner)

    def method(receiver, key):
        trace.append("missing-call")
        if row["hook"] == "raises":
            raise fault
        if row["hook"] == "inserts":
            receiver[key] = 81
        return 42

    class Mapping(dict):
        def __getattribute__(self, name):
            if name == "__missing__":
                trace.append("unexpected ordinary attribute")
            return super().__getattribute__(name)

    if row["hook"] in ("bound", "raises", "inserts", "noncallable",
                       "descriptor-attribute-error", "descriptor-runtime-error"):
        Mapping.__missing__ = MissingDescriptor()
    mapping = Mapping({"key": 5}) if row["present"] else Mapping()
    if row["hook"] == "instance":
        mapping.__missing__ = lambda key: trace.append("unexpected instance method")
    op = row["operation"]
    try:
        if op == "getitem":
            value = mapping["key"]
        elif op == "get":
            value = mapping.get("key", "fallback")
        elif op == "pop":
            value = mapping.pop("key")
        elif op == "pop-default":
            value = mapping.pop("key", "fallback")
        elif op == "setdefault":
            value = mapping.setdefault("key", 9)
        else:
            value = "key" in mapping
    except (TypeError, KeyError, RuntimeError, AttributeError) as exc:
        result = ["error", type(exc).__name__, exc is fault]
    else:
        result = ["return", value]
    return [trace, result, list(map(list, mapping.items()))]
