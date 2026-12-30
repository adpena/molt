"""Purpose: differential coverage for heapq more."""

import _heapq
import heapq
import sys


if sys.version_info >= (3, 14):
    for direct, public in (
        (_heapq.heapify, heapq.heapify),
        (_heapq.heappush, heapq.heappush),
        (_heapq.heappop, heapq.heappop),
        (_heapq.heapreplace, heapq.heapreplace),
        (_heapq.heappushpop, heapq.heappushpop),
        (_heapq.heapify_max, heapq.heapify_max),
        (_heapq.heappush_max, heapq.heappush_max),
        (_heapq.heappop_max, heapq.heappop_max),
        (_heapq.heapreplace_max, heapq.heapreplace_max),
        (_heapq.heappushpop_max, heapq.heappushpop_max),
    ):
        print(direct.__name__, type(direct).__name__, direct is public)

    class Entry:
        def __init__(self, value, tag):
            self.value = value
            self.tag = tag

        def __lt__(self, other):
            print(self.tag, other.tag)
            return self.value < other.value

    entries = [Entry(1, "a"), Entry(2, "b"), Entry(2, "c")]
    print(_heapq.heapify_max(entries), [item.tag for item in entries])
    print(heapq.heappush_max(entries, Entry(4, "d")))
    print(_heapq.heappushpop_max(entries, Entry(4, "tie")).tag)
    print(heapq.heappushpop_max(entries, Entry(0, "e")).tag)
    print(_heapq.heapreplace_max(entries, Entry(3, "f")).tag)
    while entries:
        print(heapq.heappop_max(entries).tag)
    try:
        _heapq.heappop_max(entries)
    except IndexError as exc:
        print(type(exc).__name__, exc)

    class Mutator:
        def __lt__(self, other):
            changing.clear()
            return True

    changing = [Mutator(), Mutator()]
    try:
        _heapq.heapify_max(changing)
    except RuntimeError as exc:
        print(type(exc).__name__, exc, changing)


data = [3, 1, 4, 1, 5, 9, 2]
heapq._heapify_max(data)
out = []
while data:
    out.append(heapq._heappop_max(data))
print(out)

try:
    heapq._heappop_max([])
except IndexError:
    print("empty")

print(list(heapq.merge([1, 3, 5], [2, 4], [0, 6])))
print(list(heapq.merge([5, 3, 1], [6, 4, 2], reverse=True)))

items1 = [{"x": 1}, {"x": 3}]
items2 = [{"x": 2}, {"x": 4}]
merged = heapq.merge(items1, items2, key=lambda d: d["x"])
print([item["x"] for item in merged])
