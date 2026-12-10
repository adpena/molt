"""Observe tee cursor publication during real shared block retirement."""
from itertools import tee


def observe(boundary, peer_mode, reentries):
    events = []
    seen = set()
    armed = True

    class Probe:
        def __init__(self, index):
            self.index = index

        def __del__(self):
            if armed and self.index not in seen:
                seen.add(self.index)
                events.append(("finalize", self.index))
                for _ in range(reentries):
                    events.append(("nested", next(leader)))

    class Source:
        n = 0

        def __iter__(self):
            return self

        def __next__(self):
            i = self.n
            self.n += 1
            events.append(("poll", i))
            return Probe(i) if i == boundary - 57 else i

    if peer_mode != "none":
        leader, peer = tee(Source())
        if peer_mode == "prefetch":
            for _ in range(boundary + 60):
                next(peer)
    else:
        (leader,) = tee(Source(), 1)
    for _ in range(boundary):
        next(leader)
    events.clear()
    first = next(leader)
    rest = [next(leader), next(leader)]
    armed = False
    if peer_mode != "none":
        assert leader is not peer
    return first, rest, list(events)


if __name__ == "__main__":
    for n in (57, 114, 171):
        for mode in ("none", "behind", "prefetch"):
            for depth in (0, 1, 2):
                start = n + 57 if mode == "prefetch" and depth else n
                outer, tail, events = observe(n, mode, depth)
                assert (outer, tail) == (start, [start + 1, start + 2])
                expected = [] if mode == "behind" else [("finalize", n - 57)]
                for i in range(3):
                    if mode != "prefetch":
                        expected.append(("poll", start + i))
                    if mode != "behind" and i < depth:
                        expected.append(("nested", start + i))
                assert events == expected
    print("tee shared block retirement ok")
