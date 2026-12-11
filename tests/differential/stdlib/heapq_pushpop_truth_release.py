"""Observe heappushpop's rich result, old root and live-root handoff."""

import heapq
import json


def case(path, outcome, release):
    heap = []
    events = []
    marker = ValueError("comparison")
    replacement, incoming = object(), object()

    def root():
        if not heap:
            return "empty"
        if heap[0] is replacement:
            return "replacement"
        if heap[0] is incoming:
            return "incoming"
        return "original"

    class Proxy:
        def __bool__(self):
            events.append(["truth", root()])
            if outcome == "raise":
                raise marker
            return outcome == "true"

        def __del__(self):
            events.append(["result_retire", root()])
            if release == "result_clears":
                heap.clear()

    class Top:
        def __lt__(self, other):
            assert other is incoming
            events.append(["compare", root()])
            heap[0] = replacement
            if path == "rich":
                return Proxy()
            if outcome == "raise":
                raise marker
            return outcome == "true"

        def __del__(self):
            events.append(["root_retire", root()])
            if release == "top_clears":
                heap.clear()

    heap.append(Top())
    try:
        val = heapq.heappushpop(heap, incoming)
        assert val is replacement or val is incoming
        result = ["return", "replacement" if val is replacement else "incoming"]
    except (IndexError, ValueError) as exc:
        result = ["raise", "marker" if exc is marker else type(exc).__name__]
    return [result, events.copy(), root()]


for path in ("direct", "rich"):
    for outcome in ("true", "false", "raise"):
        for release in ("neither", "top_clears", "result_clears"):
            if path == "direct" and release == "result_clears":
                continue
            vals = [path, outcome, release]
            print(json.dumps([vals, case(*vals)], separators=(",", ":")))
