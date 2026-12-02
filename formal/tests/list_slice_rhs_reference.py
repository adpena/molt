"""Run actual list slice assignment with reentrant RHS materialization."""
import ctypes
from itertools import product


def cases():
    for step, kind in product((1, 2, -1),
                              ("plain", "grow", "shrink", "hint-error", "next-error", "self", "tuple")):
        yield dict(step=step, kind=kind)


def observe(row, *, c_list_set_slice=False):
    a, events = [1, 2, 3, 4], []
    kind = row["kind"]
    fault = LookupError("original callback failure")

    class Alternate:
        def __init__(self):
            self.cursor = 0

        def __next__(self):
            events.append(f"next:alternate:{self.cursor}")
            if self.cursor == 1 and kind == "next-error":
                raise fault
            if self.cursor == 2:
                raise StopIteration
            self.cursor += 1
            return 70 + self.cursor

    class Original:
        def __iter__(self):
            events.append("iter:original")
            return Alternate()

        def __next__(self):
            events.append("next:original")
            raise StopIteration

        def __length_hint__(self):
            events.append("hint:original:0")
            if kind in ("grow", "hint-error", "next-error"):
                a.append(5)
            elif kind == "shrink":
                del a[1:]
            if kind == "hint-error":
                raise fault
            return 2

    class Subject:
        def __iter__(self):
            events.append("iter:subject")
            return Original()

        def __len__(self):
            events.append("hint:subject")
            return 0

    rhs = a if kind == "self" else (71, 72) if kind == "tuple" else Subject()
    step = row["step"]
    try:
        if c_list_set_slice:
            assert step == 1, "PyList_SetSlice is a contiguous-write API"
            setter = ctypes.pythonapi.PyList_SetSlice
            setter.argtypes = (ctypes.py_object, ctypes.c_ssize_t, ctypes.c_ssize_t,
                               ctypes.py_object)
            setter.restype = ctypes.c_int
            assert setter(a, 0, 3, rhs) == 0
        else:
            a[:3 if step > 0 else None:step] = rhs
        outcome = "ok"
    except LookupError as exc:
        outcome = "same" if exc is fault else "replaced"
    except ValueError:
        outcome = "ValueError"
    return [events, outcome, a]
