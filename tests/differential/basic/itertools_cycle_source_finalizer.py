"""A cycle publishes replay state before releasing its exhausted source."""
from itertools import cycle
from sys import version_info


def trace(reenter, retain_external):
    events = []

    class Source:
        cursor = 0

        def __iter__(self):
            return self

        def __next__(self):
            cursor = self.cursor
            self.cursor += 1
            if cursor == 3:
                events.append("stop")
                raise StopIteration("source stop payload")
            return cursor

        def __del__(self):
            events.append("release")
            if reenter:
                events.append(("inner", next(subject)))

    source = Source()
    subject = cycle(source)
    if not retain_external:
        del source
    for _ in range(4):
        events.append(("outer", next(subject)))
    if retain_external:
        del source
    events.append(("outer", next(subject)))
    return events

legacy = version_info[:2] < (3, 14)
assert trace(False, False) == [
    ("outer", 0), ("outer", 1), ("outer", 2), "stop", "release", ("outer", 0), ("outer", 1),
]
assert trace(True, False) == [
    ("outer", 0), ("outer", 1), ("outer", 2), "stop", "release", ("inner", 0),
    ("outer", 1 if legacy else 0), ("outer", 2 if legacy else 1),
]
assert trace(True, True) == [
    ("outer", 0), ("outer", 1), ("outer", 2), "stop", ("outer", 0), "release",
    ("inner", 1), ("outer", 2),
]
print("cycle source finalizer replay ok")
