"""Observe metaclass subscription, optional class lookup and exact aliases."""
import sys
import types
from itertools import product


def cases():
    for target in ("type", "list", "str"):
        yield dict(target=target, meta="omit", hook="omit", lookup="ordinary")
    for target, meta, hook, lookup in product(
            ("base", "derived"), ("omit", "return", "error", "notimpl"),
            ("omit", "return", "error", "none", "noncallable"),
            ("ordinary", "missing", "error", "supply")):
        yield dict(target=target, meta=meta, hook=hook, lookup=lookup)


def observe(row):
    events = []
    marker, key = object(), object()
    failure, ambient = LookupError("subscription hook"), RuntimeError("ambient")
    meta, hook, lookup = row["meta"], row["hook"], row["lookup"]

    def meta_item(cls, item):
        events.append(["meta", cls is receiver, item is key])
        if meta == "error":
            raise failure
        return NotImplemented if meta == "notimpl" else marker

    def class_item(cls, item):
        events.append(["class", cls is receiver, item is key])
        if hook == "error":
            raise failure
        return marker

    def meta_lookup(cls, name):
        if name != "__class_getitem__":
            return type.__getattribute__(cls, name)
        events.append(["lookup"])
        if lookup == "missing":
            raise AttributeError(name)
        if lookup == "error":
            raise failure
        def provided(item):
            events.append(["provided", cls is receiver, item is key])
            return marker
        return provided

    target = row["target"]
    if target in ("type", "list", "str"):
        receiver = {"type": type, "list": list, "str": str}[target]
    else:
        meta_ns = {}
        if meta != "omit":
            meta_ns["__getitem__"] = meta_item
        if lookup != "ordinary":
            meta_ns["__getattribute__"] = meta_lookup
        metaclass = type("Meta", (type,), meta_ns)
        ns = {}
        if hook != "omit":
            ns["__class_getitem__"] = (
                None if hook == "none" else 3 if hook == "noncallable" else class_item)
        base = metaclass("Base", (), ns)
        receiver = base if target == "base" else metaclass("Derived", (base,), {})
    try:
        raise ambient
    except RuntimeError:
        try:
            result = receiver[key]
        except (TypeError, LookupError) as exc:
            return [events, ["raise", type(exc).__name__, exc is failure,
                             exc.__context__ is ambient]]
        if type(result) is types.GenericAlias:
            return [events, ["alias", result.__origin__ is receiver,
                             result.__args__ == (key,), sys.exception() is ambient]]
        value = "marker" if result is marker else "notimpl" if result is NotImplemented else "other"
        return [events, ["return", value, sys.exception() is ambient]]
