"""Observe initial iterator and key failures without consuming other sources eagerly."""

import heapq
import json


class Cursor:
    def __init__(self, source, values, ending, admission, events, marker):
        self.source = source
        self.values = values
        self.ending = ending
        self.admission = admission
        self.events = events
        self.marker = marker
        self.pos = 0

    def __iter__(self):
        self.events.append(["iter", self.source])
        if self.admission == "stop":
            raise StopIteration
        if self.admission == "fail":
            raise self.marker
        return self

    def __next__(self):
        pos = self.pos
        self.pos += 1
        self.events.append(["pull", self.source, pos])
        if pos < len(self.values):
            return (self.source, pos, self.values[pos])
        if self.ending == "fail":
            raise self.marker
        raise StopIteration


def observe(case):
    sources, keyed, reverse, demand = case
    assert keyed
    events = []
    markers = [RuntimeError("known callback failure") for _ in sources]
    cursors = [
        Cursor(i, values, ending, admission, events, markers[i])
        for i, (values, ending, admission, _) in enumerate(sources)
    ]
    schedules = [dict(row[3]) for row in sources]

    def key(entry):
        source, pos, rank = entry
        events.append(["key", source, pos])
        behavior = schedules[source].get(pos)
        if behavior == "stop":
            raise StopIteration
        if behavior == "fail":
            raise markers[source]
        return rank

    result = heapq.merge(*cursors, key=key, reverse=reverse)
    assert not events
    observations = []
    for _ in range(demand):
        start = len(events)
        try:
            entry = next(result)
        except StopIteration:
            out = ["stop"]
        except RuntimeError as exc:
            ids = [i for i, marker in enumerate(markers) if marker is exc]
            assert len(ids) == 1
            out = ["marker", ids[0]]
        else:
            out = ["item", list(entry)]
        observations.append([out, events[start:]])
    end = len(events)
    result.close()
    assert len(events) == end
    return observations


catalogs = [
    [],
    [[[0, 1], "stop", "stop", []], [[2], "stop", "fail", []]],
    [[[0, 1], "stop", "normal", []], [[2], "stop", "stop", []], [[3], "stop", "fail", []]],
    [[[0, 1], "stop", "normal", []], [[2], "stop", "fail", []], [[3], "stop", "normal", []]],
    [[[0, 1], "stop", "normal", [[0, "stop"]]], [[2, 3], "stop", "normal", []]],
    [[[0, 1], "stop", "normal", [[0, "fail"]]], [[2, 3], "stop", "normal", []]],
    [[[0, 3], "stop", "normal", [[1, "stop"]]], [[1, 2], "stop", "normal", []]],
    [[[0, 3], "stop", "normal", [[1, "fail"]]], [[1, 2], "stop", "normal", []]],
    [[[0, 1, 2], "stop", "normal", [[1, "fail"]]]],
    [[[0, 3, 4], "stop", "normal", [[1, "stop"]]],
     [[1, 2], "stop", "normal", []], [[4, 5], "stop", "normal", []]],
]

for reverse in (False, True):
    for catalog in catalogs:
        sources = [
            [sorted(vals, reverse=reverse), ending, admission, faults]
            for vals, ending, admission, faults in catalog
        ]
        for count in (0, 1, 3, 10):
            case = [sources, True, reverse, count]
            print(json.dumps([case, observe(case)]))
