"""Purpose: except-star invokes the split override only for partial group matches."""
import sys


class SplitTuple(tuple):
    pass


def observe(mode, selector_name):
    events = []
    marker = LookupError("split marker")

    class ObservedGroup(ExceptionGroup):
        def split(self, selector):
            events.append(["split", selector.__name__, sys.exception() is self])
            if mode == "raise":
                raise marker
            matched, rest = super().split(selector)
            if mode == "three":
                return matched, rest, "ignored"
            if mode == "one":
                return (matched,)
            if mode == "list":
                return [matched, rest]
            if mode == "tuple-subclass":
                return SplitTuple((matched, rest))
            return matched, rest

    original = ObservedGroup("outer", [TypeError("t0"), ValueError("v0")])
    selector = {
        "ValueError": ValueError, "TypeError": TypeError,
        "Exception": Exception, "BaseException": BaseException,
    }[selector_name]
    try:
        try:
            raise original
        except* selector as group:
            events.append(["handler", group is original, sys.exception() is group,
                           [str(leaf) for leaf in group.exceptions]])
    except BaseException as error:
        if isinstance(error, BaseExceptionGroup):
            events.append(["rest", type(error).__name__, error.message,
                           [str(leaf) for leaf in error.exceptions], error is original])
        else:
            events.append(["error", type(error).__name__, str(error), error is marker,
                           error.__context__ is original])
    return events


if __name__ == "__main__":
    for mode in ("normal", "three", "one", "list", "tuple-subclass", "raise"):
        for selector in ("ValueError", "TypeError", "Exception", "BaseException"):
            print(mode, selector, observe(mode, selector))
