"""Assert evaluates its message only after a false, successful truth test."""
import builtins
import sys


def rows():
    return [
        {"condition": condition, "detail": detail}
        for condition in ("true", "false", "operand-fails", "truth-fails")
        for detail in ("omitted", "none", "tuple", "object", "fails")
    ]


def observe(condition, detail):
    trace = []
    ambient = ValueError("ambient")
    failure = LookupError("original failure")
    payload = object()
    pair = (payload, None)
    AssertionError = RuntimeError  # noqa: F841 - assert uses the builtin

    def event(name):
        trace.append([name, sys.exception() is ambient])

    class Truth:
        def __bool__(self):
            event("truth")
            if condition == "truth-fails":
                raise failure
            return condition == "true"

    def operand():
        event("operand")
        if condition == "operand-fails":
            raise failure
        return Truth()

    def message():
        event("message")
        if detail == "fails":
            raise failure
        if detail == "object":
            return payload
        if detail == "tuple":
            return pair
        return None

    try:
        raise ambient
    except ValueError:
        try:
            if detail == "omitted":
                assert operand()
            else:
                assert operand(), message()
            trace.append(["continues"])
        except BaseException as error:
            if error is failure:
                args = None
            elif not error.args:
                args = []
            else:
                first = error.args[0]
                args = [len(error.args), first is payload, first is pair, first is None]
            trace.append(["error", type(error).__name__, type(error) is builtins.AssertionError,
                          error is failure, error.__context__ is ambient, args])
        trace.append(["restored", sys.exception() is ambient])
    return trace


if __name__ == "__main__":
    for row in rows():
        print(row["condition"], row["detail"], observe(**row))
