"""Observe heapq.merge's exact numeric order and cumulative cursor demand."""

import heapq
import json


class Entry:
    def __init__(self, source, index, value):
        self.source = source
        self.index = index
        self.value = value

    def __lt__(self, other):
        return self.value < other.value

    def __eq__(self, other):
        return self.value == other.value


class Cursor:
    def __init__(self, source, values, fail, trace):
        self.source = source
        self.values = values
        self.marker = RuntimeError("known source marker") if fail else None
        self.trace = trace
        self.index = 0

    def __iter__(self):
        self.trace.append(["iter", self.source])
        return self

    def __next__(self):
        index = self.index
        self.index += 1
        self.trace.append(["pull", self.source, index])
        if index < len(self.values):
            return Entry(self.source, index, self.values[index])
        if self.marker is not None:
            raise self.marker
        raise StopIteration


def observed(case):
    sources, keyed, reverse, demand = case
    events = []
    cursors = [
        Cursor(i, values, ending == "fail", events) for i, (values, ending) in enumerate(sources)
    ]

    def key(entry):
        events.append(["key", entry.source, entry.index])
        return entry.value

    stream = heapq.merge(*cursors, key=key if keyed else None, reverse=reverse)
    assert not events
    observations = []
    for _ in range(demand):
        start = len(events)
        try:
            entry = next(stream)
        except StopIteration:
            result = ["stop"]
        except RuntimeError as exc:
            ids = [c.source for c in cursors if c.marker is exc]
            assert len(ids) == 1
            result = ["marker", ids[0]]
        else:
            result = ["item", [entry.source, entry.index, entry.value]]
        observations.append([result, events[start:]])
    end = len(events)
    stream.close()
    assert len(events) == end
    return observations


sources_to_try = [
    [],
    [[[0, 1, 2], "stop"]],
    [[[0, 2], "fail"], [[1, 3], "fail"]],
    [[[0], "fail"], [[1], "stop"]],
    [[[0], "stop"], [[1, 2, 3], "stop"]],
    [[[], "stop"], [[0, 0], "stop"], [[0, 0], "stop"]],
    [[[], "fail"], [[1], "stop"]],
    [[[0], "stop"], [[], "fail"], [[1], "stop"]],
    [[[0, 3, 4], "stop"], [[0, 2, 4], "stop"], [[1, 3], "stop"]],
]

for keyed in (False, True):
    for reverse in (False, True):
        for catalog in sources_to_try:
            sources = [[sorted(items, reverse=reverse), ending] for items, ending in catalog]
            for demand in (0, 1, 2, 10):
                case = [sources, keyed, reverse, demand]
                print(json.dumps([case, observed(case)]))
