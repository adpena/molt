"""Tuple identity and reentrant publication, measured on the host Python."""
def observe(style):
    if style.startswith(("enumerate_", "zip_")):
        return observe_recycle(style)
    events = []
    results = []
    owner = None
    inner = None
    error = LookupError("first")
    class Element:
        def __hash__(self):
            i = len(events)
            events.append(i)
            if style in {"fail_first", "outer_fail"} and i == 0:
                if style == "outer_fail":
                    results.append(("reentrant", hash(owner) == hash((101,))))
                raise error
            if style == "outer_success" and i == 0:
                results.append(("reentrant", hash(owner) == hash((101,))))
            return 100+i
    item = Element()
    owner = (item,)
    alias = owner
    other = (item,)
    inner = (owner,)
    for tag, value in [("first",owner),("alias",alias),("distinct",other),("nested",inner),("nested_again",inner)]:
        n = len(events)
        try:
            answer = hash(value)
            scalar = {hash((i,)): i for i in range(100,120)}
            nested = {hash(((i,),)): i for i in range(100,120)}
            results.append((tag, n, len(events), (nested if "nested" in tag else scalar).get(answer)))
        except LookupError as e:
            results.append((tag,n,len(events),e is error))
    return results


def observe_recycle(style):
    calls = []
    trail = []

    class Element:
        def __init__(self, lane):
            self.lane = lane

        def __hash__(self):
            calls.append(self.lane)
            return self.lane

    values = [Element(100), Element(101)]
    is_enumerate = style.startswith("enumerate_")
    iterator = enumerate(values) if is_enumerate else zip((0, 1), values)

    def probe(result, index):
        before = len(calls)
        observed = hash(result)
        trail.append((before, len(calls), observed == hash((index, 100 + index))))

    first = next(iterator)
    identity = id(first)
    probe(first, 0)
    probe(first, 0)
    exclusive = style.endswith("_exclusive")
    if exclusive:
        del first
    second = next(iterator)
    trail.append(id(second) == identity)
    probe(second, 1)
    probe(second, 1)
    if not exclusive:
        probe(first, 0)
    return trail


CASES = (
    "count", "fail_first", "outer_success", "outer_fail",
    "enumerate_exclusive", "enumerate_held", "zip_exclusive", "zip_held",
)

if __name__ == "__main__":
    for style in CASES:
        trail = observe(style)
        if style.endswith("_exclusive"):
            # A fresh allocation is allowed even when in-place reuse is safe.
            del trail[2]
        print(style, trail)
