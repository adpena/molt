"""Observe the handoff from heapq's own head yield to generator delegation."""

import heapq
import json


class Cursor:
    def __init__(self, trace, reopen, marker, stop):
        self.trace = trace
        self.reopen = reopen
        self.marker = marker
        self.stop = stop
        self.opens = 0
        self.index = 0

    def __iter__(self):
        self.opens += 1
        self.trace.append(["iter"])
        if self.opens == 2:
            if self.reopen == "stop":
                raise self.stop
            if self.reopen == "fail":
                raise self.marker
        return self

    def __next__(self):
        i = self.index
        self.index += 1
        self.trace.append(["next", i])
        if i == 4:
            raise StopIteration("ignored payload")
        return i * 10


class Controls(Cursor):
    def send(self, value):
        self.trace.append(["send", value])
        return 13

    def throw(self, *args):
        exc = args[0] if isinstance(args[0], BaseException) else args[1]
        self.trace.append(["throw", exc is self.marker])
        return 13

    def close(self):
        self.trace.append(["close"])


class FailingClose(Controls):
    def close(self):
        self.trace.append(["close"])
        raise self.marker


def observe(row):
    phase, action, protocol, reopen = row
    trace = []
    marker = RuntimeError("identifiable marker")
    stop = StopIteration("from tail reopen")
    cls = {"missing": Cursor, "present": Controls, "close-fail": FailingClose}[protocol]
    cursor = cls(trace, reopen, marker, stop)

    def key(value):
        trace.append(["key", value])
        return value

    merged = heapq.merge(cursor, key=key)
    assert not trace and next(merged) == 0
    assert trace == [["iter"], ["next", 0], ["key", 0]]
    if phase == "delegated":
        assert next(merged) == 10
        assert trace[-2:] == [["iter"], ["next", 1]]
    trace.clear()
    try:
        if action == "next":
            value = next(merged)
        elif action == "send_value":
            value = merged.send(7)
        elif action == "throw":
            value = merged.throw(marker)
        elif action == "close":
            value = merged.close()
        else:
            raise AssertionError(action)
    except RuntimeError as exc:
        if exc is marker:
            result = ["marker"]
        else:
            assert exc.__cause__ is stop
            result = ["reopen-stop-cause"]
    except AttributeError:
        result = ["missing-send"]
    else:
        result = ["returned", value]
    # Freeze before explicit cleanup: a cleanup callback isn't the observation.
    outcome = [result, list(trace)]
    try:
        merged.close()
    except RuntimeError as exc:
        assert exc is marker
    return outcome


for phase in ("head", "delegated"):
    for action in ("next", "send_value", "throw", "close"):
        for protocol in ("missing", "present", "close-fail"):
            case = [phase, action, protocol, "normal"]
            print(json.dumps([case, observe(case)]))
for reopen in ("stop", "fail"):
    for action in ("next", "send_value", "throw", "close"):
        case = ["head", action, "present", reopen]
        print(json.dumps([case, observe(case)]))
