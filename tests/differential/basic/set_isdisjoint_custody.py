"""Observable early termination for set.isdisjoint and cached hash admission."""


def observe(case):
    trail = []
    failure = LookupError("probe failure")

    class Key:
        def __init__(self, side, equal):
            self.side = side
            self.equal = equal

        def __hash__(self):
            trail.append("hash:" + self.side)
            if self.side == "bad":
                raise failure
            return 1

        def __eq__(self, other):
            trail.append("eq:" + self.side + ":" + other.side)
            if case == "equality_failure":
                raise failure
            return self.equal == other.equal

    left_key = Key("left", True)
    equal = Key("right", True)
    unequal = Key("unequal", False)
    bad = Key("bad", False)
    receiver = {left_key}

    class Source:
        def __iter__(self):
            trail.append("iter")
            return steps()

        def __len__(self):
            raise AssertionError("isdisjoint must not ask for a size hint")

    def steps():
        trail.append("pull")
        if case == "empty_hash_failure":
            yield bad
        elif case in ("iterator_failure", "subtype"):
            yield unequal
        else:
            yield equal
        trail.append("tail")
        if case in ("hit", "iterator_failure", "equality_failure"):
            raise failure

    class Sub(set):
        def __iter__(self):
            trail.append("subtype")
            return steps()

    if case == "same":
        rhs = receiver
    elif case == "same_empty":
        receiver = set()
        rhs = receiver
    elif case == "left_larger":
        receiver.add(99)
        rhs = {equal}
    elif case == "right_larger":
        rhs = frozenset((equal, 99))
    elif case == "exact_miss":
        rhs = {unequal}
    elif case == "subtype":
        rhs = Sub((left_key,))
    else:
        if case == "empty_hash_failure":
            receiver.clear()
        rhs = Source()
    trail.clear()
    try:
        result = ("return", receiver.isdisjoint(rhs))
    except LookupError as err:
        result = ("failure", err is failure)
    return trail, result


CASES = ("same", "same_empty", "left_larger", "right_larger", "exact_miss",
         "hit", "iterator_failure", "empty_hash_failure", "equality_failure", "subtype")

if __name__ == "__main__":
    for case in CASES:
        print(case, observe(case))
