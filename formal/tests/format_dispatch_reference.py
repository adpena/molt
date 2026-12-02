"""Exercise actual built-in format dispatch, not field grammar."""
from itertools import product
import sys


def rows():
    return [
        dict(minor=sys.version_info.minor, lookup=lookup, spec=spec,
             result=result, shadow=shadow)
        for lookup, spec, result, shadow in product(
            ("object", "method", "descriptor", "lookup-error", "disabled"),
            ("omitted", "empty", "literal", "derived-empty", "derived-literal", "bad"),
            ("text", "derived", "bad", "error"), (False, True),
        )
    ]


def observe(*, minor, lookup, spec, result, shadow):
    assert minor == sys.version_info.minor
    trace = []

    class Text(str):
        pass

    class CallError(Exception):
        pass

    class LookupErrorMarker(Exception):
        pass

    expected_result = Text("marker") if result == "derived" else "marker"
    specs = {
        "empty": "", "literal": "literal",
        "derived-empty": Text(""), "derived-literal": Text("literal"), "bad": 13,
    }

    def value():
        if result == "error":
            raise CallError
        return 23 if result == "bad" else expected_result

    def called(arg):
        arg_type = "derived" if type(arg) is Text else "exact"
        size = "empty" if len(arg) == 0 else "nonempty"
        if spec != "omitted":
            assert arg is specs[spec]
        trace.append(f"format:{arg_type}:{size}")
        return value()

    class Default:
        def __getattribute__(self, name):
            if name in ("__format__", "__str__"):
                trace.append("instance-lookup")
            return object.__getattribute__(self, name)

        def __str__(self):
            trace.append("str")
            return value()

    class Method(Default):
        def __format__(self, arg):
            return called(arg)

    class Slot:
        def __get__(self, obj, cls):
            assert cls is Descriptor or cls is FailingLookup
            assert obj is receiver
            trace.append("bind")
            if lookup == "lookup-error":
                raise LookupErrorMarker
            return called

    class Descriptor(Default):
        __format__ = Slot()

    class FailingLookup(Default):
        __format__ = Slot()

    class Disabled(Default):
        __format__ = None

    cls = dict(object=Default, method=Method, descriptor=Descriptor,
               disabled=Disabled, **{"lookup-error": FailingLookup})[lookup]
    receiver = cls()
    if shadow:
        def shadow_method(_):
            trace.append("shadow")
            return "shadow"

        receiver.__format__ = shadow_method
    try:
        got = format(receiver) if spec == "omitted" else format(receiver, specs[spec])
    except (TypeError, LookupErrorMarker, CallError) as exc:
        outcome = type(exc).__name__
    else:
        assert got is expected_result
        assert got == "marker"
        outcome = "derived" if type(got) is Text else "text"
    return {"trace": trace, "outcome": outcome}
