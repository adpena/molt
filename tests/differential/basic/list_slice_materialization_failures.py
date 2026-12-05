"""Purpose: list slice replacement retains the selected exception and callback writes."""


def probe(api, fail_at, kind, has_ambient):
    events = []
    target = [1, 2, 3]
    ambient = ValueError("ambient")
    original = TypeError("original") if kind == "type" else LookupError("original")
    cause = RuntimeError("explicit cause")

    def hit(stage):
        events.append(stage)
        if stage == fail_at:
            target.append(9)
            raise original from cause

    class Cursor:
        def __iter__(self):
            hit("second")
            return self

        def __length_hint__(self):
            hit("hint")
            return 1

        def __next__(self):
            hit("next")
            raise StopIteration

    class Source:
        def __iter__(self):
            hit("first")
            return Cursor()

    def assign():
        try:
            rhs = Source()
            if api == "strided":
                target[:3:2] = rhs
            else:
                target[:2] = rhs
        except BaseException as caught:
            return [
                events, type(caught).__name__, str(caught), caught is original,
                caught.__cause__ is cause, caught.__context__ is ambient,
                caught.__context__ is original, caught.__suppress_context__, target,
            ]
        return [events, "ok", "", False, False, False, False, False, target]

    if has_ambient:
        try:
            raise ambient
        except ValueError:
            result = assign()
    else:
        result = assign()
    print("slice-failure", api, fail_at, kind, has_ambient, result)


probe("syntax", "first", "type", True)
probe("syntax", "first", "lookup", True)
probe("syntax", "second", "type", True)
probe("syntax", "hint", "type", False)
probe("syntax", "hint", "lookup", True)
probe("syntax", "next", "type", False)
probe("strided", "first", "type", True)
probe("strided", "hint", "type", True)
probe("strided", "next", "lookup", True)
