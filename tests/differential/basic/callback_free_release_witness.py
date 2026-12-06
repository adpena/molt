"""Purpose: quiet releases and observable releases in one function.

The compiler proves that releasing a `Point` runs no Python code and marks
that `DecRef` callback-free. Releasing a `Noisy` runs `__del__` between those
releases. The checked build (`MOLT_PROOF_WITNESSES=1`) counts every Python
entry and checks each callback-free `DecRef` against the count, so checked and
unchecked builds must print the same lines. The module forms no weak
reference: a weakref entry makes every class's release observable, and no
`DecRef` would carry the proof.
"""

events = []


class Point:
    def __init__(self, x: int, y: int) -> None:
        self.x = x
        self.y = y


class Noisy:
    def __init__(self, tag: str) -> None:
        self.tag = tag

    def __del__(self) -> None:
        events.append("del " + self.tag)


def mixed(n: int) -> int:
    total = 0
    for i in range(n):
        p = Point(i, i + 1)
        total += p.x + p.y
        if i % 3 == 0:
            noisy = Noisy(str(i))
            del noisy
        if i % 3 == 1:
            # A temporary: a `DecRef` releases it and runs `__del__`.
            total += len(Noisy("temp " + str(i)).tag)
        q = Point(i * 2, i)
        total += q.y
    return total


print(mixed(7))
for line in events:
    print(line)
