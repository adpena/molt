"""Independent real f-string callback executions, not a bytecode simulator."""
from itertools import product
import sys


def rows():
    switches = (
        "nested", "value_fails", "spec_value_fails", "spec_format_fails",
        "conversion_fails", "format_fails",
    )
    return [
        dict(zip(switches, flags), minor=sys.version_info.minor, conversion=mode)
        for mode in ("none", "str", "repr", "ascii")
        for flags in product((False, True), repeat=len(switches))
    ]


def observe(*, minor, conversion, nested, value_fails, spec_value_fails,
            spec_format_fails, conversion_fails, format_fails):
    assert minor == sys.version_info.minor
    trace = []

    class MarkerError(Exception):
        pass

    def step(event, fail, result):
        trace.append(event)
        if fail:
            raise MarkerError
        return result

    class Outer:
        def __format__(self, spec):
            assert spec == ""
            return step("format", format_fails, "formatted")

        def __str__(self):
            return step("str", conversion_fails, "text")

        def __repr__(self):
            return step("repr", conversion_fails, "répr")

    class Spec:
        def __format__(self, spec):
            assert spec == ""
            return step("spec-format", spec_format_fails, "")

    def val():
        return step("value", value_fails, Outer())

    def spec():
        return step("spec-value", spec_value_fails, Spec())

    def later():
        return step("later", False, "later")

    plain = {
        "none": lambda: f"{val()}/{later()}",
        "str": lambda: f"{val()!s}/{later()}",
        "repr": lambda: f"{val()!r}/{later()}",
        "ascii": lambda: f"{val()!a}/{later()}",
    }
    with_spec = {
        "none": lambda: f"{val():{spec()}}/{later()}",
        "str": lambda: f"{val()!s:{spec()}}/{later()}",
        "repr": lambda: f"{val()!r:{spec()}}/{later()}",
        "ascii": lambda: f"{val()!a:{spec()}}/{later()}",
    }
    try:
        result = (with_spec if nested else plain)[conversion]()
    except MarkerError:
        result = "MarkerError"
    return {"trace": trace, "outcome": result}
