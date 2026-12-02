"""Observation of CPython's real round builtin, not direct dunder calls."""
from itertools import product
import sys


def rows():
    return [
        dict(minor=sys.version_info.minor, receiver=receiver, digits=digits,
             result=result, shadow=shadow)
        for receiver, digits, result, shadow in product(
            ("missing", "disabled", "method", "descriptor", "bind-failure", "int"),
            ("omitted", "none", "negative", "plain", "index", "bad-index", "raises-index"),
            ("object", "none", "not-implemented", "raises"), (False, True),
        )
        if receiver != "int" or not shadow
    ]


def observe(*, minor, receiver, digits, result, shadow):
    assert minor == sys.version_info.minor
    events = []
    marker = object()

    class BindError(Exception):
        pass

    class CallError(Exception):
        pass

    class IndexErrorMarker(Exception):
        pass

    class Indexable:
        def __index__(self):
            events.append("index")
            if digits == "raises-index":
                raise IndexErrorMarker
            return object() if digits == "bad-index" else -1

    arg = {
        "none": None, "negative": -1, "plain": object(),
        "index": Indexable(), "bad-index": Indexable(), "raises-index": Indexable(),
    }.get(digits)

    def called(*args):
        if not args:
            events.append("call:zero")
        else:
            assert len(args) == 1 and args[0] is arg
            label = "int" if type(arg) is int else "indexable" if type(arg) is Indexable else "plain"
            events.append("call:" + label)
        if result == "raises":
            raise CallError
        return {"object": marker, "none": None, "not-implemented": NotImplemented}[result]

    class Missing:
        def __getattribute__(self, name):
            if name == "__round__":
                events.append("instance-lookup")
            return object.__getattribute__(self, name)

    class Disabled(Missing):
        __round__ = None

    class Method(Missing):
        def __round__(self, *args):
            return called(*args)

    class Hook:
        def __get__(self, instance, owner):
            assert instance is value and owner is type(value)
            events.append("bind")
            if receiver == "bind-failure":
                raise BindError
            return called

    class Descriptor(Missing):
        __round__ = Hook()

    value = {
        "missing": Missing(), "disabled": Disabled(), "method": Method(),
        "descriptor": Descriptor(), "bind-failure": Descriptor(), "int": 125,
    }[receiver]
    if shadow:
        def bad_shadow(*args):
            events.append("shadow")
            return marker
        value.__round__ = bad_shadow

    try:
        got = round(value) if digits == "omitted" else round(value, arg)
    except (BindError, CallError, IndexErrorMarker, TypeError) as exc:
        outcome = type(exc).__name__
    else:
        if got is marker:
            outcome = "object"
        elif got is None:
            outcome = "None"
        elif got is NotImplemented:
            outcome = "NotImplemented"
        else:
            assert type(got) is int
            outcome = str(got)
    return {"trace": events, "outcome": outcome}
