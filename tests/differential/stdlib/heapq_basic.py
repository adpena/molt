"""Purpose: differential coverage for heapq basic."""

import heapq


data = [3, 1, 4, 1, 5]
heapq.heapify(data)
print(data)
heapq.heappush(data, 0)
print(data)
print(heapq.heappop(data))
print(data)
print(heapq.heappushpop(data, 2))
print(data)
print(heapq.heapreplace(data, 6))
print(data)
print(heapq.heappushpop([], 4))

try:
    heapq.heappop([])
except Exception as exc:
    print(type(exc).__name__, exc)

try:
    heapq.heapreplace([], 1)
except Exception as exc:
    print(type(exc).__name__, exc)

range_heap = list(range(64))
heap_alias = range_heap
total = 0
for i in range(80):
    total += heapq.heapreplace(range_heap, (i * 73) % 2048)
print(total, heap_alias is range_heap, len(heap_alias), heap_alias[0])

for operation, arguments in (
    (heapq.heapify, ((),)),
    (heapq.heappop, ((),)),
    (heapq.heappush, ((), 1)),
    (heapq.heapreplace, ((), 1)),
    (heapq.heappushpop, ((), 1)),
):
    try:
        operation(*arguments)
    except TypeError as exc:
        print(type(exc).__name__, exc)

print(heapq.nsmallest(3, [5, 1, 3, 2, 4]))
print(heapq.nlargest(2, [5, 1, 3, 2, 4]))

items = [{"x": 2}, {"x": 1}, {"x": 3}]
print([item["x"] for item in heapq.nsmallest(2, items, key=lambda d: d["x"])])
print([item["x"] for item in heapq.nlargest(2, items, key=lambda d: d["x"])])
