"""Direct list search retains a cursor, not a snapshot, across callbacks."""


def observe(mode, case):
    trail = []
    items = []
    compare_error = LookupError("comparison failed")
    repr_error = RuntimeError("repr failed")

    class Item:
        def __init__(self, name):
            self.name = name

        def __eq__(self, other):
            trail.append(self.name)
            if self.name == "needle":
                raise AssertionError("identity must skip equality")
            if self.name != "probe":
                return False
            if case in ("append", "positive_stop", "negative_stop"):
                items.append(needle)
            elif case == "drop":
                del items[0]
            elif case == "replace":
                items[0] = replacement
                return True
            elif case == "clear":
                items.clear()
                return True
            elif case == "raise":
                items.append(needle)
                raise compare_error
            return False

        def __repr__(self):
            trail.append("repr")
            if case == "repr_raises":
                raise repr_error
            return self.name

    needle = Item("needle")
    probe = Item("probe")
    tail = Item("tail")
    replacement = Item("replacement")
    if case == "identity":
        items.extend((needle, needle))
    elif case in ("drop", "replace", "clear", "negative_stop"):
        items.append(probe)
        if case == "drop":
            items.append(needle)
        items.append(tail)
    elif case == "miss":
        items.append(tail)
    elif case != "repr_raises":
        items.append(probe)

    try:
        if mode == "contains":
            value = needle in items
        elif mode == "count":
            value = items.count(needle)
        elif mode == "remove":
            value = items.remove(needle)
        elif case == "positive_stop":
            value = items.index(needle, 0, 1)
        elif case == "negative_stop":
            value = items.index(needle, 0, -1)
        else:
            value = items.index(needle)
        outcome = ("return", value)
    except LookupError as err:
        outcome = ("compare_error", err is compare_error)
    except RuntimeError as err:
        outcome = ("repr_error", err is repr_error)
    except ValueError as err:
        outcome = ("ValueError", str(err))
    return trail, outcome, [item.name for item in items]


CASES = [(mode, case)
         for mode in ("contains", "count", "index", "remove")
         for case in ("identity", "append", "drop", "replace", "clear", "raise", "miss", "repr_raises")]
CASES += [("index", "positive_stop"), ("index", "negative_stop")]

if __name__ == "__main__":
    for mode, case in CASES:
        print(mode, case, observe(mode, case))
