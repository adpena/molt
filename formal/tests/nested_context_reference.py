import itertools
import json
import sys

def observe(stop, inner_mode, outer_mode):
    events = []
    original = ValueError("original")
    innermost = LookupError("inner-marker")
    outermost = RuntimeError("outer-marker")
    ids = {id(original): "original", id(innermost): "inner-marker", id(outermost): "outer-marker"}

    def key(exc):
        return ids.get(id(exc), None)

    class Truth:
        def __init__(self, name, mode, replacement):
            self.name = name
            self.mode = mode
            self.replacement = replacement

        def __bool__(self):
            events.append(["truth", self.name, key(sys.exception())])
            if self.mode == "truth-raise":
                raise self.replacement
            return self.mode == "suppress"

    class Manager:
        def __init__(self, name, mode, replacement):
            self.name = name
            self.mode = mode
            self.replacement = replacement

        def __enter__(self):
            events.append(["enter", self.name])
            if stop == self.name + "-enter":
                raise original
            return self.name

        def __exit__(self, cls, exc, tb):
            events.append(["exit", self.name, key(exc), key(sys.exception()),
                           cls is (None if exc is None else type(exc)),
                           tb is (None if exc is None else exc.__traceback__)])
            if self.mode == "exit-raise":
                raise self.replacement
            return Truth(self.name, self.mode, self.replacement)

    class Target:
        def __setattr__(self, name, result):
            events.append(["bind", result])
            if stop == name + "-bind":
                raise original

    target = Target()
    try:
        with Manager("outer", outer_mode, outermost) as target.outer, Manager("inner", inner_mode, innermost) as target.inner:
            events.append(["body"])
            if stop == "body":
                raise original
        events.append(["after"])
    except BaseException as exc:
        events.append(["escape", key(exc), key(exc.__context__),
                       key(exc.__context__.__context__) if exc.__context__ is not None else None])
    return events

if __name__ == "__main__":
    modes = ("suppress", "propagate", "truth-raise", "exit-raise")
    for stop, inner, outer in itertools.product(
        ("none", "outer-enter", "outer-bind", "inner-enter", "inner-bind", "body"),
        modes,
        modes,
    ):
        print(json.dumps([stop, inner, outer, observe(stop, inner, outer)], separators=(",", ":")))
