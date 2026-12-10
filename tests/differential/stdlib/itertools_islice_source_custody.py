import json
from itertools import islice, product


class Marker(Exception):
    pass


class Source:
    def __init__(self, length, fail):
        self.cursor = self.calls = 0
        self.length, self.fail = length, fail
        self.marker = Marker()

    def __iter__(self):
        return self

    def __next__(self):
        attempt = self.calls
        self.calls += 1
        if attempt == self.fail:
            raise self.marker
        if self.cursor >= self.length:
            raise StopIteration
        value = self.cursor
        self.cursor += 1
        return value


def observe(start, stop, stride, length, fail):
    source = Source(length, fail)
    selected = islice(source, start, stop, stride)
    trace = []
    for _ in range(8):
        try:
            value = next(selected)
        except Marker as exc:
            assert exc is source.marker
            value = -2
        except StopIteration:
            value = -1
        trace.append([value, source.cursor, source.calls])
    return trace


def cases():
    return product(range(4), (None, 0, 1, 2, 3, 4, 5), (1, 2, 4, 7), range(7), (-1, 0, 1, 3))


if __name__ == "__main__":
    for case in cases():
        print(json.dumps([case, observe(*case)], separators=(",", ":")))
