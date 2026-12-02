"""Observe OR capture publication and guard effects on actual lexical cells."""
from functools import lru_cache
from itertools import product


def cases():
    for first, arm, release, guard in product(
        ("z", "a"), ("left", "right"), ("none", "z", "a", "both"),
        ("yes", "no", "rewrite", "raise"),
    ):
        yield dict(first=first, arm=arm, release=release, guard=guard)


@lru_cache
def action(first):
    other = "a" if first == "z" else "z"
    source = f'''def capture(subject, release, guard_route):
    events = []
    original = LookupError("guard failure")

    def label(v):
        return "old:" + v.name if isinstance(v, Drop) else str(v)

    def snapshot(tag):
        events.append([tag, label(z), label(a)])

    class Drop:
        def __init__(self, name):
            self.name = name

        def __del__(self):
            nonlocal z, a
            snapshot("drop:" + self.name)
            if release in (self.name, "both"):
                if self.name == "z":
                    z = 71
                else:
                    a = 72

    def guard():
        nonlocal z
        snapshot("guard")
        if guard_route == "rewrite":
            z = 91
        if guard_route == "raise":
            raise original
        return guard_route == "yes"

    z = Drop("z")
    a = Drop("a")
    try:
        match subject:
            case ("L", {first}, {other}) | ("R", {other}, {first}) if guard():
                snapshot("body")
            case _:
                snapshot("next")
    except LookupError as error:
        snapshot("caught:same" if error is original else "caught:other")
    snapshot("after")
    return events
'''
    ns = {}
    exec(source, ns)
    return ns["capture"]


def observe(row):
    subject = ("L" if row["arm"] == "left" else "R", 1, 2)
    return action(row["first"])(subject, row["release"], row["guard"])
