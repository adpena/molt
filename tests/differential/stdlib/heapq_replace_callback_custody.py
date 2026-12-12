"""Bounded public min-heap replacement observations."""
import heapq, json

def run(mode):
    heap, events = [], []
    class V:
        def __init__(self, name, key):
            self.name, self.key = name, key
        def __lt__(self, other):
            events.append([self.name, other.name, [item.name for item in heap]])
            if not mode == "regular" and len(events) == 1:
                if mode in ("clear", "clear_then_error"):
                    heap.clear()
                elif mode == "replace_left":
                    heap[1] = V("replacement", 0)
                elif mode == "append":
                    heap.append(V("added", 12))
                if mode in ("raise", "clear_then_error"):
                    raise ValueError("compare failure")
            return self.key < other.key
    old = V("old", 1)
    incoming = V("incoming", 9)
    if mode != "empty":
        heap[:] = [old, V("left", 2), V("right", 4)] if mode != "single" else [old]
    try:
        result = heapq.heapreplace(heap, incoming)
        outcome = ["return", result.name, result is old]
    except Exception as e:
        outcome = [type(e).__name__, str(e)]
    return [mode, outcome, [item.name for item in heap], events]

CASES = (
    ("empty", "regular", 0),
    ("single", "regular", 1),
    ("regular", "regular", 3),
    ("raise", "exception", 3),
    ("clear", "clear", 3),
    ("clear_then_error", "clear_then_exception", 3),
    ("replace_left", "replace_child", 3),
    ("append", "append", 3),
)

for mode, effect, size in CASES:
    print(json.dumps([["min", effect, size], run(mode)[1:]], separators=(",", ":")))
