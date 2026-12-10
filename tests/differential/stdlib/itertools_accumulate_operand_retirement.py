"""The acquired operand can reenter before the new total becomes visible."""
from itertools import accumulate


def run(fail, operand_is_total=False):
    log = []
    fault = ArithmeticError("combine failed")

    class Probe:
        def __del__(self):
            log.append("finalizer")
            try:
                log.append(("nested", next(cursor)))
            except (ArithmeticError, StopIteration, TypeError) as exc:
                log.append(("raised", type(exc).__name__))

    class Source:
        def __init__(self):
            self.i = 0

        def __iter__(self):
            return self

        def __next__(self):
            self.i += 1
            log.append(("pull", self.i))
            if self.i == 1:
                return Probe() if operand_is_total else 10
            if self.i == 2:
                return 2 if operand_is_total else Probe()
            if self.i in (3, 4):
                return self.i
            raise StopIteration

    def combine(a, b):
        if isinstance(b, Probe):
            log.append(("combine-probe", a))
            if fail:
                raise fault
            return a + 100
        if isinstance(a, Probe):
            log.append(("combine-old", b))
            return 10 + b
        log.append(("combine", a, b))
        return a + b

    cursor = accumulate(Source(), combine)
    first = next(cursor)
    assert isinstance(first, Probe) if operand_is_total else first == 10
    del first
    try:
        value = next(cursor)
    except ArithmeticError as exc:
        assert exc is fault
        value = "raised"
    return value, next(cursor), list(log)


assert run(False) == (
    110, 114,
    [("pull", 1), ("pull", 2), ("combine-probe", 10), "finalizer",
     ("pull", 3), ("combine", 10, 3), ("nested", 13), ("pull", 4),
     ("combine", 110, 4)],
)
assert run(True) == (
    "raised", 13,
    [("pull", 1), ("pull", 2), ("combine-probe", 10), ("pull", 3),
     ("combine", 10, 3)],
)
assert run(False, operand_is_total=True) == (
    12, 19,
    [("pull", 1), ("pull", 2), ("combine-old", 2), "finalizer",
     ("pull", 3), ("combine", 12, 3), ("nested", 15), ("pull", 4),
     ("combine", 15, 4)],
)
print("accumulate operand retirement ok")
