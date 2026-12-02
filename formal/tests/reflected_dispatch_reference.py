"""Probe arithmetic dispatch across subtype class lookups and rich comparisons."""
from itertools import product
import json

def observe(relation, compare, forward, reflected, inplace=None):
    seen = []
    failure = LookupError("callback failed")
    token = object()

    def action(name, result):
        seen.append(name)
        if result == "raise":
            raise failure
        return token if result == "return" else NotImplemented

    class RSlot:
        def __init__(self, name):
            self.name = name
        def __get__(self, obj, cls):
            seen.append(("get", self.name, "class" if obj is None else "instance", cls.__name__))
            if obj is None:
                if (compare == "right-get-raise" and cls is not Base
                        or compare == "left-get-raise" and cls is Base):
                    raise failure
                return self
            return lambda other: action(self.name, reflected)
        def __ne__(self, other):
            seen.append(("ne", self.name, other.name))
            if compare == "raise":
                raise failure
            class Verdict:
                def __bool__(self):
                    seen.append("bool")
                    if compare == "bool-raise":
                        raise failure
                    return compare == "different"
            return Verdict()

    class Base:
        __radd__ = RSlot("base-radd")
        def __add__(self, other):
            return action("add", forward)

    if inplace == "none":
        Base.__iadd__ = None
    elif inplace is not None and inplace != "omit":
        def iadd(self, other):
            if inplace == "self":
                seen.append("iadd")
                return self
            return action("iadd", inplace)
        Base.__iadd__ = iadd

    class Inherits(Base):
        pass

    class Overrides(Base):
        __radd__ = RSlot("derived-radd")

    class Unrelated:
        __radd__ = RSlot("unrelated-radd")

    right = {"same":Base, "inherits":Inherits, "overrides":Overrides, "unrelated":Unrelated}[relation]()
    try:
        result = Base()
        if inplace is None:
            result = result + right
        else:
            result += right
        return [seen, ["returned", result is token]]
    except LookupError as exc:
        return [seen, ["callback-error", exc is failure]]
    except TypeError:
        return [seen, ["unsupported"]]

def cases():
    yield from product(("same","inherits","overrides","unrelated"),
                       ("same","different","raise","bool-raise","right-get-raise","left-get-raise"),
                       ("return","decline","raise"),
                       ("return","decline","raise"))

if __name__ == "__main__":
    print(json.dumps([[row, observe(*row)] for row in cases()], separators=(",", ":")))
