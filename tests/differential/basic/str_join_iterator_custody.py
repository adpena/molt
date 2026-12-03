"""Join must finish iterator effects before validating yielded items."""


def observe(items, interrupt, separator):
    trace = []

    class Sub(str):
        def __str__(self):
            trace.append("unexpected-str")
            return "wrong"

    # Construct exact strings at runtime, rather than relying on interning.
    values = dict(ascii="".join(("al", "pha")), unicode="".join(("β", "😀")),
                  subtype=Sub("sub"), foreign=42)
    failure = LookupError("iterator stopped with an error")

    def source():
        for name in items:
            trace.append("yield:" + name)
            yield values[name]
        if interrupt:
            trace.append("abort")
            raise failure
        trace.append("exhaust")

    try:
        value = separator.join(source())
    except LookupError as caught:
        return trace, ("interrupt", caught is failure)
    except TypeError as caught:
        return trace, ("TypeError", str(caught))
    reuse = len(items) == 1 and value is values[items[0]]
    return trace, ("return", value, type(value) is str, reuse)


PIECES = ("ascii", "unicode", "subtype", "foreign")
CASES = [()] + [(a,) for a in PIECES] + [(a, b) for a in PIECES for b in PIECES]

if __name__ == "__main__":
    for items in CASES:
        for interrupt in (False, True):
            for separator in ("", "·"):
                print(items, interrupt, separator, observe(items, interrupt, separator))
