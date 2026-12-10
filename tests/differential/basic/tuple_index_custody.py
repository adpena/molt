import itertools
import json


class CallbackError(Exception):
    pass


def observe(left, right, mode, subclass):
    trace = []
    error = CallbackError("same")

    class Bound:
        def __init__(self, name, value):
            self.name = name
            self.value = value

        def __index__(self):
            trace.append(self.name)
            if self.value == "raise":
                raise error
            if self.value == "bad":
                return "bad"
            return self.value

    class Truth:
        def __bool__(self):
            trace.append("truth")
            if mode == "truth-raises":
                raise error
            return mode == "truth"

    class Probe:
        def __eq__(self, other):
            trace.append(f"reflected:{other.index}")
            return other.index == 1 and mode == "reflected"

    class Item:
        def __init__(self, index):
            self.index = index

        def __eq__(self, other):
            trace.append(f"eq:{self.index}")
            if mode == "identity":
                raise AssertionError("identity checked by equality")
            if self.index != 1:
                return False
            if mode == "eq-raises":
                raise error
            if mode in {"truth", "falsy", "truth-raises"}:
                return Truth()
            if mode == "reflected":
                return NotImplemented
            return False

    class TupleSubclass(tuple):
        def __getitem__(self, index):
            raise AssertionError("raw tuple storage bypasses overridden indexing")

        def __len__(self):
            raise AssertionError("raw tuple storage bypasses overridden length")

    items = [Item(i) for i in range(3)]
    values = (TupleSubclass if subclass else tuple)(items)
    if mode == "identity":
        # The one identity lane must not run __eq__. Other rows would raise,
        # which would mask identity if they were scanned first.
        values = (TupleSubclass if subclass else tuple)([items[1]] * 3)
    query = items[1] if mode == "identity" else Probe()
    args = [query]
    if left is not None:
        args.append(Bound("start", left))
    if right is not None:
        args.append(Bound("stop", right))
    try:
        result = values.index(*args)
    except CallbackError as exc:
        assert exc is error
        result = "same-error"
    except TypeError:
        result = "TypeError"
    except ValueError as exc:
        assert str(exc) == "tuple.index(x): x not in tuple"
        result = "ValueError"
    return [trace, result]


def cases():
    bounds = [None, -(10**100), -5, -1, 0, 1, 2, 3, 10**100, "bad", "raise"]
    modes = ("identity", "eq-raises", "truth", "falsy", "truth-raises", "reflected", "miss")
    return ((l, r, m, s) for l, r, m, s in itertools.product(bounds, bounds, modes, (False, True))
            if l is not None or r is None)


if __name__ == "__main__":
    for case in cases():
        print(json.dumps([case, observe(*case)], separators=(",", ":")))
