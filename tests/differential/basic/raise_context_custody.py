import sys


def raise_across_frame(exception, suppress=False):
    if suppress:
        raise exception from None
    raise exception


def assert_outcome(case):
    current = KeyError("current")
    terminal = ValueError("terminal")
    stale = LookupError("stale")
    terminal.__context__ = stale
    if case in ("cycle", "unrelated cycle"):
        bridge = IndexError("bridge")
        current.__context__ = bridge
        bridge.__context__ = terminal if case == "cycle" else current
    try:
        raise current
    except KeyError as handled:
        try:
            if case == "same frame":
                raise terminal
            raise_across_frame(terminal, case == "suppress")
        except ValueError as caught:
            print(case, caught is terminal, caught.__context__ is handled,
                  caught.__cause__ is None, caught.__suppress_context__,
                  (bridge.__context__ is None and current.__context__ is bridge)
                  if case == "cycle" else
                  (bridge.__context__ is current and current.__context__ is bridge)
                  if case == "unrelated cycle" else True)
        print("restore", sys.exception() is handled)


for scenario in ("across frame", "same frame", "cycle", "unrelated cycle", "suppress"):
    assert_outcome(scenario)


previous = LookupError("preserved")
terminal = ValueError("self")
terminal.__context__ = previous
try:
    raise terminal
except ValueError:
    try:
        raise_across_frame(terminal)
    except ValueError as again:
        print("self", again is terminal, again.__context__ is previous)
    print("restore", sys.exception() is terminal)


try:
    raise_across_frame(terminal)
except ValueError as again:
    print("no active", again is terminal, again.__context__ is previous)
print("restore", sys.exception() is None)
