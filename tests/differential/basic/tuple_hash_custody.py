"""Tuple identity and reentrant publication, measured on the host Python."""
def observe(style):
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


CASES = ("count", "fail_first", "outer_success", "outer_fail")

if __name__ == "__main__":
    for style in CASES:
        print(style, observe(style))
