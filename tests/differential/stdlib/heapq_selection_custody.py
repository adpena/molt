import heapq
import json


def observe(op, kind, n, size, key_error, next_error):
    trace = []
    marker = ValueError("key")
    source_error = LookupError("source")
    class Source:
        def __iter__(self):
            trace.append(["iter"])
            return self

        def __next__(self):
            i = self.i
            self.i += 1
            trace.append(["next", i])
            if i == next_error:
                raise source_error
            if i >= 4:
                raise StopIteration
            return i

        i = 0

    class Sized(Source):
        def __len__(self):
            trace.append(["len"])
            return size

    def key(i):
        trace.append(["key", i])
        if i == key_error:
            raise marker
        return i % 2

    src = Sized() if kind == "sized" else Source()
    try:
        result = ["value", op(n, src, key=key)]
    except Exception as err:
        assert err is marker or err is source_error
        result = ["error", "key" if err is marker else "source"]
    return [result, trace]


for op in (heapq.nsmallest, heapq.nlargest):
    for kind, size in (("stream", 0), ("sized", 0), ("sized", 4), ("sized", 8)):
        for n in (-1, 0, 1, 2, 5):
            for key_error, next_error in ((-1, -1), (0, 2), (1, 3), (3, 1)):
                row = [op.__name__, kind, n, size, key_error, next_error]
                print(json.dumps([row, observe(op, kind, n, size, key_error, next_error)], separators=(",", ":")))
