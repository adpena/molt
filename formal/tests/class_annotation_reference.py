"""Observe real class annotation namespace custody on pinned CPython."""
import itertools
import sys
import types


def cases(minor):
    for mode, early, mutation in itertools.product(
        ("keep", "drop", "fresh"), ("none", "ordinary", "direct"),
        ("class-change", "prepared-change", "class-delete", "prepared-delete")
    ):
        yield dict(minor=minor, mode=mode, early=early, mutation=mutation)


def observe(row):
    capture = []

    class Meta(type):
        def __new__(mcls, name, bases, ns):
            cell = ns.get("__classdictcell__")
            capture.append((cell, ns))
            if row["mode"] == "drop":
                ns.pop("__classdictcell__", None)
            elif row["mode"] == "fresh" and cell is not None:
                ns["__classdictcell__"] = types.CellType()
            return super().__new__(mcls, name, bases, ns)

    class Subject(metaclass=Meta):
        LocalType = int
        field: LocalType

    cell, prepared = capture[0]
    initial = [cell is not None, cell is not None and cell.cell_contents is prepared,
               "__classdictcell__" in Subject.__dict__,
               "__annotations__" in Subject.__dict__]
    events = []
    first_ordinary = None

    def read(phase, channel):
        nonlocal first_ordinary
        try:
            result = (Subject.__annotations__ if channel == "ordinary"
                      else Subject.__annotate__(1))
        except (AttributeError, NameError) as exc:
            value = ["raise", type(exc).__name__]
            reused = False
        else:
            value = ["return", result["field"].__name__]
            reused = first_ordinary is result
            if channel == "ordinary" and first_ordinary is None:
                first_ordinary = result
        events.append([phase, channel, value, reused,
                       "__annotations__" in Subject.__dict__])

    if row["early"] != "none":
        read("early", row["early"])
    if row["mutation"] == "class-change":
        Subject.LocalType = str
    elif row["mutation"] == "prepared-change":
        prepared["LocalType"] = complex
    elif row["mutation"] == "class-delete":
        del Subject.LocalType
    else:
        del prepared["LocalType"]
    read("mid", "ordinary")
    read("mid", "direct")
    Subject.LocalType = float
    prepared["LocalType"] = bytes
    read("late", "ordinary")
    read("late", "direct")
    return [initial, events]


if __name__ == "__main__":
    import json
    print(json.dumps([observe(x) for x in cases(sys.version_info.minor)]))
