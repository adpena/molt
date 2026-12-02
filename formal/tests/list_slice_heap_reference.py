import json
import weakref
from itertools import product

SLICES = (slice(1, 2), slice(1, 4, 2), slice(3, 0, -2), slice(None))

def run(index, mode, reenter):
    bounds = SLICES[index]
    positions = list(range(5))[bounds]
    victim_position = positions[-1]
    events = []
    target = list("abcde")

    class Victim:
        def __del__(self):
            events.append(["finalizer", [v if isinstance(v, str) else "victim" for v in target]])
            if reenter:
                target.append("callback")

    target[victim_position] = Victim()
    ref = weakref.ref(target[victim_position], lambda _ref: events.append(["weakref"]))
    initial = ref() is target[victim_position]
    copy = None

    if mode == "copy":
        copy = target[bounds]
        del target[bounds]
        saved = copy[positions.index(victim_position)] is ref()
    elif mode == "excluded":
        other = slice(0, 1) if victim_position else slice(-1, None)
        copy = target[other]
        del target[bounds]
        saved = False
    elif mode == "replace":
        target[bounds] = ["replacement"] * len(positions)
        saved = False
    elif mode == "delete":
        del target[bounds]
        saved = False
    elif mode == "mismatch":
        try:
            target[bounds] = []
        except ValueError:
            pass
        else:
            raise AssertionError("extended assignment should not replace")
        saved = ref() is target[victim_position]
        return [initial, saved, ref() is not None, list(events),
                [v if isinstance(v, str) else "victim" for v in target], []]

    live = ref() is not None
    before_drop = list(events)
    copy = None
    return [initial, saved, live, before_drop, target, events]

def cases():
    for index, mode, reenter in product(range(len(SLICES)), ("copy", "excluded", "replace", "delete", "mismatch"), (False, True)):
        if mode != "mismatch" or SLICES[index].step in (2, -2):
            yield (index, mode, reenter)

if __name__ == "__main__":
    print(json.dumps([[row, run(*row)] for row in cases()], separators=(",", ":")))
