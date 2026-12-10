"""A tee's buffered reads can reenter, but a recursive source pull cannot."""
from itertools import tee


def observe(prefix, recover):
    events = []
    fault = LookupError("upstream")
    end = StopIteration("upstream stop")

    class Source:
        i = 0

        def __iter__(self):
            return self

        def __next__(self):
            i = self.i
            self.i += 1
            events.append(("poll", i))
            if i == prefix:
                # This reader is one item behind, even at a block boundary.
                events.append(("cached", next(peer)))
                try:
                    next(peer)
                except RuntimeError as error:
                    events.append(("frontier", error.args))
                    if not recover:
                        raise
                try:
                    next(leader)
                except RuntimeError as error:
                    events.append(("leader", error.args))
            if i == prefix + 1:
                raise end
            if i == prefix + 2:
                raise fault
            return i

    leader, peer = tee(Source())
    for _ in range(prefix):
        next(leader)
    for _ in range(prefix - 1):
        next(peer)
    events.clear()

    def read(name, stream):
        try:
            events.append((name, "value", next(stream)))
        except (RuntimeError, LookupError, StopIteration) as error:
            events.append((name, type(error).__name__, error.args, error is fault, error is end))

    read("leader", leader)
    read("peer", peer)
    read("leader", leader)
    read("peer", peer)
    read("leader", leader)
    read("peer", peer)
    return events


for prefix in (1, 55, 56, 57, 58, 113, 114, 115):
    ok = observe(prefix, True)
    lost = observe(prefix, False)
    frontier = ("cannot re-enter the tee iterator",)
    assert ok[:6] == [
        ("poll", prefix), ("cached", prefix - 1), ("frontier", frontier),
        ("leader", frontier), ("leader", "value", prefix), ("peer", "value", prefix),
    ]
    assert ok[6:] == [
        ("poll", prefix + 1), ("leader", "StopIteration", (), False, False),
        ("poll", prefix + 2), ("peer", "LookupError", ("upstream",), True, False),
        ("poll", prefix + 3), ("leader", "value", prefix + 3),
        ("peer", "value", prefix + 3),
    ]
    assert lost[:4] == [
        ("poll", prefix), ("cached", prefix - 1), ("frontier", frontier),
        ("leader", "RuntimeError", frontier, False, False),
    ]
    assert lost[4:10] == [
        ("poll", prefix + 1), ("peer", "StopIteration", (), False, False),
        ("poll", prefix + 2), ("leader", "LookupError", ("upstream",), True, False),
        ("poll", prefix + 3), ("peer", "value", prefix + 3),
    ]
    assert lost[10:] == [
        ("leader", "value", prefix + 3), ("poll", prefix + 4),
        ("peer", "value", prefix + 4),
    ]

print("tee source frontier ok")
