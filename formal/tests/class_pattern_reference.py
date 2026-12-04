"""Observe the pinned interpreter's MATCH_CLASS attribute custody."""
from functools import lru_cache
from itertools import product


class Name(str):
    pass


def cases():
    for shape, route, n, kw, mode in product(
        ("exact", "name-subclass", "duplicate", "empty", "absent", "tuple-subclass"),
        ("normal", "missing", "failure", "edit"),
        range(4), ("none", "x", "z"), ("ordinary", "int-child"),
    ):
        yield dict(shape=shape, route=route, positional=n, keyword=kw, mode=mode,
                   admitted=True, literal=False)
    for shape, n, literal, admitted in product(
        ("exact", "absent", "tuple-subclass"), (1, 2), (False, True), (False, True),
    ):
        if admitted and not literal:
            continue  # Already in the Cartesian product.
        yield dict(shape=shape, route="edit", positional=n, keyword="z",
                   mode="ordinary", admitted=admitted, literal=literal)
    yield dict(shape="absent", route="normal", positional=1, keyword="z",
               mode="int-child", admitted=True, literal=True)

    for route, (n, kw) in product(
        ("compare-all", "compare-later-missing", "compare-later-error"),
        ((2, "none"), (1, "z")),
    ):
        yield dict(shape="exact", route=route, positional=n, keyword=kw,
                   mode="ordinary", admitted=True, literal=True)

    for mode, shape, n, kw in product(
        ("hidden-int", "hidden-object"), ("absent", "empty"),
        (0, 1, 2), ("none", "z"),
    ):
        yield dict(shape=shape, route="normal", positional=n, keyword=kw,
                   mode=mode, admitted=True, literal=False)
    for route in ("owned-accept", "owned-reject", "owned-missing", "owned-error", "owned-keyword"):
        literal = route != "owned-keyword"
        yield dict(shape="exact", route=route, positional=int(literal), keyword="z",
                   mode="ordinary", admitted=True, literal=literal)


@lru_cache
def invoke(n, kw, literal):
    parts = ["999" if i == 0 and literal else f"arg{i}" for i in range(n)]
    if kw != "none":
        parts += [f"{kw}=arg_kw"]
    decl = f'def check(subject, Subject):\n    match subject:\n        case Subject({", ".join(parts)}):\n'
    result = '["self"] if arg0 is subject else ["match"]' if n and not literal else '["match"]'
    ns = {}
    exec(decl + f'            return {result}\n    return ["miss"]\n', ns)
    return ns["check"]


def observe(row):
    events = []
    error = RuntimeError("exact callback")
    route = row["route"]

    class TupleFamily(tuple):
        def __len__(self):
            events.append("tuple-subclass len")
            return super().__len__()

    class Comparison:
        def __eq__(self, other):
            assert other == 999
            events.append("compare")
            return route == "owned-accept"

    class TupleTail:
        def __del__(self):
            events.append("release-args")

    class EphemeralArgs(type):
        def __getattribute__(cls, name):
            if name == "__match_args__":
                events.append("args")
                return ("x", TupleTail())
            return type.__getattribute__(cls, name)

    class HidePhysicalBase(type):
        def mro(cls):
            return [cls, object]

    def later(name):
        events.append(name)
        if route == "compare-later-missing":
            raise AttributeError(name)
        if route == "compare-later-error":
            raise error

    def attr_x(self):
        events.append("x")
        if route in ("missing", "owned-missing"):
            raise AttributeError("x")
        if route in ("failure", "owned-error"):
            raise error
        if route == "edit":
            cls.__match_args__ = ("z", "z")
        return Comparison() if route.startswith(("compare-", "owned-")) else 1

    def attr_y(self):
        later("y")
        return 2

    def attr_z(self):
        later("z")
        return 3

    mode = row["mode"]
    base = int if mode in ("int-child", "hidden-int") else object
    make = EphemeralArgs if route.startswith("owned-") else HidePhysicalBase if mode.startswith("hidden-") else type
    cls = make("Subject", (base,),
               {key: property(value) for key, value in
                (("x", attr_x), ("y", attr_y), ("z", attr_z))})
    if mode == "hidden-int":
        assert cls.__base__ is int and not issubclass(cls, int)
    shape = row["shape"]
    shapes = {"exact": ("x", "y"), "name-subclass": ("x", Name("y")),
              "duplicate": ("x", "x"), "empty": (),
              "tuple-subclass": TupleFamily(("x", "y"))}
    if shape != "absent" and not route.startswith("owned-"):
        cls.__match_args__ = shapes[shape]
    subject = cls() if row["admitted"] else object()
    try:
        status = invoke(row["positional"], row["keyword"], row["literal"])(subject, cls)
    except TypeError as exc:
        # Compare the semantic failure, not version-specific wording.
        msg = str(exc)
        if "must be a tuple" in msg:
            status = ["type", "tuple"]
        elif "must be strings" in msg:
            status = ["type", "name"]
        elif "multiple sub-patterns" in msg:
            status = ["type", "duplicate"]
        elif "positional sub-pattern" in msg:
            status = ["type", "arity"]
        else:
            raise
    except RuntimeError as exc:
        status = ["error", "same" if exc is error else "replaced"]
    return [events, status]
