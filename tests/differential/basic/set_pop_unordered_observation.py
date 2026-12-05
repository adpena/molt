"""Check the public set.pop transition without prescribing a bucket order."""
import json

capture = globals().get("capture_pop_observation")

for seed, discard_first in [
    ([], []),
    ([0], []),
    ([5, -2, 3, 0], [3]),
    ([-(1 << 96), 1 << 96, 1 << 63, -(1 << 63), 0, 9], [9, 0]),
    (list(range(-16, 16)), list(range(-16, 16, 3))),
]:
    values = set(seed)
    for gone in discard_first:
        values.discard(gone)
    while True:
        before = sorted(values)
        try:
            picked = values.pop()
        except KeyError as error:
            after = sorted(values)
            if type(error) is not KeyError or before != [] or after != [] or error.args != ("pop from an empty set",):
                raise AssertionError("unexpected empty-set outcome")
            row = {"before": before, "after": after, "status": "raised", "kind": "KeyError", "detail": error.args[0]}
            if capture is not None:
                capture(row)
            print("empty")
            break
        after = sorted(values)
        if (type(picked) is not int or picked not in before or picked in after
                or after != [member for member in before if member != picked]):
            raise AssertionError("set.pop did not remove exactly the returned member")
        row = {"before": before, "after": after, "status": "returned", "chosen": picked}
        if capture is not None:
            capture(row)
        print(json.dumps(["removed-one", len(before), len(after)]))
