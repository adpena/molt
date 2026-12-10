import itertools
import json
from itertools import product


class SourceStop(StopIteration):
    pass


class Sentinel(Exception):
    pass


def run(mode, schedule, action):
    trace = []
    payload = object()
    stop = SourceStop(payload)
    marker = Sentinel()

    class Source:
        def __init__(self):
            self.pos = 0

        def __iter__(self):
            return self

        def __next__(self):
            index = self.pos
            self.pos += 1
            trace.append(("pull", index))
            token = schedule[index] if index < len(schedule) else "stop"
            if token == "stop":
                raise stop
            if token == "error":
                raise marker
            return Args() if mode == "starmap" else Item()

    class Args:
        def __iter__(self):
            trace.append(("args_iter",))
            if action == "iter_error":
                raise marker
            return iter((6, 7))

        def __len__(self):
            trace.append(("args_len",))
            if action == "hint_error":
                raise marker
            return 2

    class Item:
        def __bool__(self):
            trace.append(("truth",))
            if action == "truth_error":
                raise marker
            return action == "skip"

    def callback(*args):
        trace.append(("call", len(args)))
        if action == "call_error":
            raise marker
        if mode != "starmap":
            return args[0]
        return sum(args)

    if mode == "starmap":
        wrapper = itertools.starmap(callback, Source())
    elif mode == "none":
        wrapper = itertools.filterfalse(None, Source())
    elif mode == "bool":
        wrapper = itertools.filterfalse(bool, Source())
    else:
        wrapper = itertools.filterfalse(callback, Source())
    steps = []
    for _ in range(4):
        trace.clear()
        try:
            result = next(wrapper)
            status = ["ok", result if mode == "starmap" else isinstance(result, Item)]
        except StopIteration as exc:
            status = ["end", type(exc) is SourceStop, exc is stop, exc.value is payload]
        except Sentinel as exc:
            status = ["error", exc is marker]
        steps.append([status, list(trace)])
    return steps


def cases():
    modes = {
        "starmap": ("accept", "call_error", "iter_error", "hint_error"),
        "none": ("accept", "skip", "truth_error"),
        "bool": ("accept", "skip", "truth_error"),
        "callable": ("accept", "skip", "truth_error", "call_error"),
    }
    return [(mode, schedule, action) for mode, actions in modes.items()
            for schedule in product(("item", "stop", "error"), repeat=3)
            for action in actions]


if __name__ == "__main__":
    print(json.dumps([[*case, run(*case)] for case in cases()], separators=(",", ":")))
