"""zip acquires left to right and probes a strict first exhaustion's tail."""
from itertools import product
import sys


def rows():
    base = [(list(size), 3, 3) for size in product(range(3), repeat=3)]
    faults = [
        ([0, 0, 0], 1, 0), ([0, 0, 0], 2, 0), ([0, 1, 0], 2, 0),
        ([1, 0, 1], 2, 0), ([1, 1, 1], 0, 0), ([1, 1, 1], 1, 0),
        ([1, 1, 1], 2, 0), ([1, 1, 1], 1, 1), ([1, 1, 1], 2, 1),
    ]
    return [dict(lengths=size, fault=source, when=step, strict=strict)
            for size, source, step in base + faults for strict in (False, True)]


def observe(lengths, fault, when, strict):
    trace = []
    failure = LookupError("iterator callback")
    ambient = RuntimeError("ambient")

    class Source:
        def __init__(self, index, length):
            self.index = index
            self.length = length
            self.read = 0

        def __iter__(self):
            trace.append(["iter", self.index])
            return self

        def __next__(self):
            step = self.read
            trace.append(["next", self.index, step])
            if self.index == fault and step == when:
                raise failure
            if step == self.length:
                raise StopIteration
            self.read += 1
            return [self.index, step]

    sources = [Source(index, length) for index, length in enumerate(lengths)]
    output = []
    try:
        raise ambient
    except RuntimeError:
        cursor = zip(*sources, strict=strict)
        try:
            while True:
                output.append(list(next(cursor)))
        except StopIteration:
            outcome = ["stop"]
        except BaseException as error:
            outcome = ["raise", type(error).__name__, error is failure, error.__context__ is ambient]
        return [trace, output, outcome, sys.exception() is ambient]


if __name__ == "__main__":
    for row in rows():
        print(row, observe(**row))
