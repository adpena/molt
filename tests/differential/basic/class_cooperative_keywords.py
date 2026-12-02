"""PEP 487: cooperative consumption, residual keyword order and class binding."""
from itertools import product


def rows():
    return [
        dict(order=order, mode=mode)
        for order, mode in product(
            ("left-first", "right-first"),
            ("ok", "extra", "missing-left", "missing-right", "left-fails", "right-fails", "swallow"),
        )
    ]


def observe(order, mode):
    trace = []
    failure = LookupError("init hook")
    previous = object()
    Subject = previous
    receivers = []

    class Left:
        def __init_subclass__(cls, *, left, **rest):
            receivers.append(cls)
            trace.append(["left", left, list(rest)])
            if mode == "left-fails":
                raise failure
            super().__init_subclass__(**rest)

    class Right:
        def __init_subclass__(cls, *, right, **rest):
            receivers.append(cls)
            trace.append(["right", right, list(rest)])
            if mode == "right-fails":
                raise failure
            if mode != "swallow":
                super().__init_subclass__(**rest)

    def decorator(cls):
        trace.append(["decorator", all(obj is cls for obj in receivers)])
        return cls

    class NameHook:
        def __set_name__(self, owner, name):
            receivers.append(owner)
            trace.append(["set-name", name])

    keywords = {"right": 2, "left": 1}
    if mode == "missing-left":
        del keywords["left"]
    if mode == "missing-right":
        del keywords["right"]
    if mode in ("extra", "swallow"):
        keywords["spare"] = 3
        keywords["final"] = 4
    try:
        if order == "left-first":
            @decorator
            class Subject(Left, Right, **keywords):
                attr = NameHook()
        else:
            @decorator
            class Subject(Right, Left, **keywords):
                attr = NameHook()
    except (TypeError, LookupError) as exc:
        trace.append(["failure", type(exc).__name__, exc is failure, Subject is previous])
    else:
        trace.append(["bound", Subject is not previous, all(obj is Subject for obj in receivers)])
    return trace


if __name__ == "__main__":
    for row in rows():
        print(row["order"], row["mode"], observe(**row))
