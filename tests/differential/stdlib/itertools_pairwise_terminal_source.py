"""Pairwise stops pulling its source after a stop or a source exception."""
from itertools import pairwise


class Source:
    def __init__(self, script, events):
        self.script = iter(script)
        self.events = events
        self.pulls = 0
        self.error = ValueError("source failure")
        self.wrapper = None

    def __iter__(self):
        self.events.append("iter")
        return self

    def __next__(self):
        self.pulls += 1
        self.events.append(self.pulls)
        item = next(self.script)
        if item == "stop":
            raise StopIteration
        if item == "error":
            raise self.error
        if item == "reenter":
            self.events.append(next(self.wrapper, "nested done"))
            return 0
        return item


def observe(script):
    events = []
    source = Source(script, events)
    result = pairwise(source)
    if script[0] == "reenter":
        source.wrapper = result
    output = []
    for _ in range(4):
        try:
            output.append(next(result, "done"))
        except ValueError as exc:
            output.append(("error", exc is source.error))
    print(output, events)
    return output, events


done = ["done"] * 4
assert observe(("stop", 1, 2)) == (done, ["iter", 1])
assert observe(("error", 1, 2)) == ([("error", True)] + done[1:], ["iter", 1])
assert observe((1, "stop", 2, 3)) == (done, ["iter", 1, 2])
assert observe((1, "error", 2, 3)) == ([("error", True)] + done[1:], ["iter", 1, 2])
assert observe((1, 2, "stop", 3, 4)) == ([(1, 2)] + done[1:], ["iter", 1, 2, 3])
assert observe((1, 2, "error", 3, 4)) == ([(1, 2), ("error", True)] + done[2:], ["iter", 1, 2, 3])
assert observe((None, 2, 3)) == ([(None, 2), (2, 3)] + done[2:], ["iter", 1, 2, 3, 4])
assert observe(("reenter", "stop", 7, 8)) == (done, ["iter", 1, 2, "nested done"])
