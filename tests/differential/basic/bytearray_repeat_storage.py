"""Observe live byte storage after count conversion, including exported views."""
import sys


class PassiveBytearray(bytearray):
    pass


class RepeatCount:
    def __init__(self, index):
        self.index = index

    def __index__(self):
        return self.index()


def observe(route, passive, mode):
    initial = b"" if mode == "empty_export_clear" else b"abc"
    owner = (PassiveBytearray if passive else bytearray)(initial)
    alias = owner
    value = owner
    events = []
    view = (
        memoryview(owner)
        if mode in {"release", "exported_product_overflow", "exported_count_overflow"}
        else None
    )
    failure = LookupError("count callback")

    def index():
        nonlocal view
        events.append("index")
        if mode in {"append", "append_raise"}:
            owner.append(120)
            if mode == "append_raise":
                raise failure
        if mode in {"export", "export_same_size", "export_clear", "empty_export_clear"}:
            view = memoryview(owner)
            if mode == "export":
                owner[0] = 122
        if mode == "release":
            view.release()
        if mode == "export_same_size":
            return 1
        if mode in {"export_clear", "empty_export_clear"}:
            return 0
        if mode in {"product_overflow", "exported_product_overflow"}:
            return sys.maxsize
        if mode == "exported_count_overflow":
            return sys.maxsize + 1
        return 2

    try:
        count = RepeatCount(index)
        if route == "left":
            result = owner * count
        elif route == "right":
            result = count * owner
        elif route == "syntax":
            value *= count
            result = value
        else:
            result = owner.__imul__(count)
        outcome = [
            "value",
            type(result) is bytearray,
            type(result) is PassiveBytearray,
            result is alias,
            list(result),
        ]
    except (LookupError, MemoryError, OverflowError, BufferError) as error:
        outcome = ["error", type(error).__name__, error is failure]
    if view is None:
        observed_view = ["none", []]
    else:
        try:
            observed_view = ["active", list(view)]
        except ValueError:
            observed_view = ["released", []]
        finally:
            view.release()
    return [events, outcome, list(alias), value is alias, observed_view]


for passive in (False, True):
    for route in ("left", "right", "syntax", "bound"):
        for mode in (
            "append",
            "append_raise",
            "export",
            "release",
            "export_same_size",
            "export_clear",
            "empty_export_clear",
            "product_overflow",
            "exported_product_overflow",
            "exported_count_overflow",
        ):
            print("bytearray repeat", (passive, route, mode, observe(route, passive, mode)))
