"""CPython class lookup when a namespace key mutates the metaclass."""
from itertools import product
import json
import warnings

def observe(kind, action, equality):
    events = []
    armed = False
    error = LookupError("namespace comparison")
    class Descriptor:
        def __init__(self, label):
            self.label = label
        def __get__(self, obj, owner):
            events.append(["get", self.label, obj is subject, owner is Meta])
            return self.label

    class Data(Descriptor):
        def __set__(self, obj, value):
            raise AssertionError("read must not invoke a setter")

    class Meta(type):
        pass

    if kind != "absent":
        Meta.x = (Data if kind == "data" else Descriptor)("old")

    class Key:
        def __hash__(self):
            return hash("x")
        def __eq__(self, other):
            if other != "x":
                return False
            nonlocal armed
            if not armed:
                return False
            armed = False
            events.append(["class-eq", equality])
            if action == "replace":
                type.__setattr__(Meta, "x", Descriptor("new"))
            elif kind != "absent":
                type.__delattr__(Meta, "x")
            if equality == "raise":
                raise error
            return equality == "hit"

    # 3.13+ warns about the deliberately non-string namespace key. Class-
    # creation diagnostics are outside this lookup oracle.
    with warnings.catch_warnings():
        warnings.filterwarnings("ignore", message="non-string key in the __dict__ of class Subject",
                                category=RuntimeWarning)
        subject = Meta("Subject", (), {Key(): "class-value"})
    events.clear()
    armed = True
    def read():
        try:
            return ["value", type.__getattribute__(subject, "x")]
        except (LookupError, AttributeError) as exc:
            return ["error", type(exc).__name__, exc is error]
    first = read()
    first_trace = list(events)
    events.clear()
    second = read()
    return [first, first_trace, second, list(events)]

def cases():
    return product(("absent","nondata","data"), ("delete","replace"), ("miss","hit","raise"))

if __name__ == "__main__":
    print(json.dumps([[row, observe(*row)] for row in cases()], separators=(",", ":")))
