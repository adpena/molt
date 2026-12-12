import heapq

for resize in ("none", "result", "child"):
    heap = []
    events = []

    class Truth:
        def __bool__(self):
            heap[1:3] = [2, 3]
            return True

        def __del__(self):
            events.append("result")
            if resize == "result":
                heap.append(40)

    class Child:
        def __init__(self, label):
            self.label = label

        def __lt__(self, other):
            return Truth()

        def __del__(self):
            events.append(self.label)
            if resize == "child" and self.label == "left":
                heap.append(50)

    heap[:] = [1, Child("left"), Child("right")]
    try:
        outcome = ("return", heapq.heapreplace(heap, 8))
    except RuntimeError as exc:
        outcome = (type(exc).__name__, str(exc))
    print(resize, outcome, heap, events)
