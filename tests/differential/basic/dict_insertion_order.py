"""Purpose: differential coverage for dict insertion order and the storage
invariants behind it: order across delete, reinsert and resize; hash
collisions and tombstones; mutation during iteration; views and reverse
iteration; subclass __missing__; the copying and merging methods; and
unhashable or raising keys, with the reference counts a failed fill leaves."""

import sys


class Collide:
    """Every instance hashes alike: lookups walk the probe sequence."""

    def __init__(self, name):
        self.name = name

    def __hash__(self):
        return 7

    def __eq__(self, other):
        return isinstance(other, Collide) and self.name == other.name

    def __repr__(self):
        return f"C({self.name})"


class BadHash:
    def __hash__(self):
        raise ValueError("bad hash")


class BadEq:
    def __hash__(self):
        return 7

    def __eq__(self, other):
        raise LookupError("bad eq")


class Defaulting(dict):
    def __missing__(self, key):
        return f"missing:{key}"


def outcome(fn):
    try:
        return ("ok", fn())
    except Exception as exc:  # noqa: BLE001 - the type and text are the oracle
        return (type(exc).__name__, str(exc))


def basic_order():
    d = {"a": 1, "b": 2, "c": 3}
    print("keys", list(d.keys()))
    d["b"] = 9
    print("update", list(d.keys()))
    d["d"] = 4
    print("append", list(d.keys()))
    d.pop("b")
    d["b"] = 5
    print("reinsert", list(d.keys()))


def order_across_resize():
    d = {}
    for i in range(20):
        d[i] = i * i
    for i in range(0, 20, 2):
        del d[i]
    for i in (4, 0, 18):
        d[i] = -i
    # Growth past every earlier table keeps the surviving order.
    for i in range(100, 160):
        d[i] = i
    print("resize", list(d)[:16], len(d), sum(d.values()))
    print("resize tail", list(d.items())[-3:])


def collisions_and_tombstones():
    keys = [Collide(n) for n in "abcdefghij"]
    d = {}
    for i, k in enumerate(keys):
        d[k] = i
    for k in keys[1:8:2]:
        del d[k]
    print("collide", list(d.items()))
    print("collide get", d.get(Collide("c")), d.get(Collide("d")), Collide("j") in d)
    d[Collide("d")] = 40
    print("collide reinsert", list(d.items()))
    # Insert and delete the same keys many times without net growth: the
    # table recycles its deleted slots and the order of the rest survives.
    stable = {i: i for i in range(5)}
    for round_ in range(500):
        stable[100 + round_ % 3] = round_
        del stable[100 + round_ % 3]
    print("tombstones", list(stable.items()), len(stable))
    s = {}
    for i in range(1000):
        s[i] = i
        if i % 4:
            del s[i]
    print("sparse", len(s), list(s)[:6], list(s)[-2:])


def mutation_during_iteration():
    def grow():
        d = {1: 1, 2: 2}
        for k in d:
            d[k + 10] = k

    def shrink():
        d = {1: 1, 2: 2}
        for k in d:
            del d[k]

    def same_size_swap():
        d = {1: 1, 2: 2}
        it = iter(d)
        next(it)
        # Same size, but the visited key left and a new one arrived: the
        # iterator meets more rows than the length it started with.
        del d[1]
        d[3] = 3
        return list(it)

    def values_grow():
        d = {1: 1}
        for v in d.values():
            d[v + 1] = v

    def items_shrink():
        d = {1: 1, 2: 2}
        for k, _ in d.items():
            d.pop(k)

    def replace_values():
        d = {1: 1, 2: 2}
        for k in d:
            d[k] = k * 10
        return d

    for case in (grow, shrink, same_size_swap, values_grow, items_shrink, replace_values):
        print("iterate", case.__name__, outcome(case))


def views_and_reverse():
    d = dict.fromkeys("abcdef", 0)
    keys, values, items = d.keys(), d.values(), d.items()
    del d["b"]
    d["g"] = 1
    del d["e"]
    print("views", list(keys), list(values), len(items))
    print("reversed", list(reversed(d)), list(reversed(keys)))
    print("reversed values", list(reversed(values)), list(reversed(items))[:2])
    print("view ops", sorted(keys & {"a", "g", "z"}), sorted(keys - {"a"}))
    rev = reversed(d)
    next(rev)
    d["h"] = 2
    print("reverse grow", outcome(lambda: list(rev)))


def subclass_missing():
    d = Defaulting(a=1)
    print("missing", d["a"], d["zz"], d.get("zz"), "zz" in d, len(d))
    d["b"] = 2
    del d["a"]
    print("missing order", list(d.items()), type(d.copy()).__name__)


def copy_merge_methods():
    base = {"x": 1, "y": 2, "z": 3}
    del base["y"]
    clone = base.copy()
    clone["w"] = 0
    print("copy", base, clone, clone == {"x": 1, "z": 3, "w": 0})
    merged = base | {"y": 9, "x": 7}
    print("or", merged, list(merged))
    merged |= [("q", 1)]
    print("ior", merged)
    print("or other", outcome(lambda: base | [("a", 1)]))
    upd = {"a": 1}
    upd.update({"b": 2}, c=3)
    upd.update([("a", 5)])
    print("update", upd)
    pops = {i: str(i) for i in range(4)}
    del pops[3]
    print("popitem", pops.popitem(), pops.popitem(), pops)
    print("popitem empty", outcome({}.popitem))
    sd = {"a": 1}
    print("setdefault", sd.setdefault("a", 9), sd.setdefault("b", []), sd)
    shared = dict.fromkeys(["p", "q", "p"], [])
    shared["p"].append(1)
    print("fromkeys", shared, dict.fromkeys(range(3)), Defaulting.fromkeys("ab", 1))


def failing_keys():
    print("unhashable", outcome(lambda: {[1]: 2})[0], outcome(lambda: {}.get([1]))[0])
    value = object()
    head = object()
    start = (sys.getrefcount(value), sys.getrefcount(head))

    def literal():
        return {head: value, BadHash(): value, "tail": value}

    def assign():
        d = {head: value}
        d[BadHash()] = value
        return d

    def eq_lookup():
        d = {BadEq(): value}
        return d[BadEq()]

    def from_pairs():
        return dict([(head, value), (BadHash(), value)])

    for case in (literal, assign, eq_lookup, from_pairs):
        print("raises", case.__name__, outcome(case))
    print("refs", (sys.getrefcount(value), sys.getrefcount(head)) == start)


def main():
    basic_order()
    order_across_resize()
    collisions_and_tombstones()
    mutation_during_iteration()
    views_and_reverse()
    subclass_missing()
    copy_merge_methods()
    failing_keys()


if __name__ == "__main__":
    main()
