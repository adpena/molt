"""Exercise reversed's special hook and sequence fallback without iter()."""
from itertools import product
from operator import length_hint
import sys


def rows():
    return [dict(minor=sys.version_info.minor, hook=hook, item_slot=item, length=n, hint_length=h, fault=fault)
            for hook, item, n, h, fault in product(
                ("absent", "disabled", "value", "fail"), (True, False),
                (-1, 0, 1, 3), (0, 2, 7), ("item", "index-error", "stop", "fail"))]


def observe(minor, hook, item_slot, length, hint_length, fault):
    assert minor == sys.version_info.minor
    trace = []
    current_length = length
    first = True
    marker = object()

    def size(self):
        trace.append("len")
        return current_length

    def get(self, index):
        nonlocal first
        trace.append(f"get:{index}")
        active = fault if first else "item"
        first = False
        if active == "index-error":
            raise IndexError(index)
        if active == "stop":
            raise StopIteration(19)
        if active == "fail":
            raise RuntimeError("item")
        return index

    def reverse(self):
        trace.append("reversed")
        if hook == "fail":
            raise ValueError("reversed")
        return marker

    def forward_iter(self):
        raise AssertionError("reversed fallback must not consult __iter__")

    methods = {"__len__": size, "__iter__": forward_iter}
    if item_slot:
        methods["__getitem__"] = get
    if hook != "absent":
        methods["__reversed__"] = None if hook == "disabled" else reverse
    probe = type("SequenceProbe", (), methods)()
    try:
        cursor = reversed(probe)
    except (TypeError, ValueError) as exc:
        return dict(construct=type(exc).__name__, trace=trace)
    if cursor is marker:
        return dict(construct="value", trace=trace)
    assert iter(cursor) is cursor
    construction = trace[:]
    current_length = hint_length
    trace.clear()
    count = length_hint(cursor)
    hint_trace = trace[:]
    steps = []
    for _ in range(5):
        trace.clear()
        try:
            outcome = next(cursor)
        except StopIteration as exc:
            assert exc.value is None
            outcome = "end"
        except RuntimeError:
            outcome = "RuntimeError"
        pull_trace = trace[:]
        trace.clear()
        after_hint = length_hint(cursor)
        steps.append({"next": outcome, "trace": pull_trace, "hint": after_hint, "hint_trace": trace[:]})
    return dict(construct="cursor", trace=construction, hint=count,
                hint_trace=hint_trace, steps=steps)
