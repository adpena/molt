"""Observable memo routing and class admission for copy.deepcopy."""

import copy
import sys


def cases(minor):
    for name in ("builtin-type", "subclass-instance", "custom-class"):
        for memo in ("miss", "hit", "error", "sentinel"):
            if memo != "sentinel" or minor < 15:
                yield {"minor": minor, "value": name, "memo": memo}


def observe(case):
    events = []
    fault = RuntimeError("copy memo")

    class Meta(type):
        def __hash__(cls):
            events.append("class_hash")
            return type.__hash__(cls)

    class Traced(int, metaclass=Meta):
        def __deepcopy__(self, memo):
            events.append("hook")
            return self

    class Memo(dict):
        def get(self, key, default=None):
            events.append("get")
            if case["memo"] == "error":
                raise fault
            return dict.get(self, key, default)

        def __contains__(self, key):
            events.append("contains")
            if case["memo"] == "error":
                raise fault
            return dict.__contains__(self, key)

        def __getitem__(self, key):
            events.append("item")
            return dict.__getitem__(self, key)

    values = {"builtin-type": int, "subclass-instance": Traced(3), "custom-class": Traced}
    value = values[case["value"]]
    override = object()
    if case["memo"] == "hit":
        memo = Memo({id(value): override})
    elif case["memo"] == "sentinel":
        override = copy.deepcopy.__defaults__[1]
        memo = Memo({id(value): override})
    else:
        memo = Memo()
    try:
        result = copy.deepcopy(value, memo)
    except RuntimeError as exc:
        status = "same-error" if exc is fault else "other-error"
    else:
        status = "same" if result is value else "override" if result is override else "other"
    return [status, events]


if __name__ == "__main__":
    for row in cases(sys.version_info.minor):
        print(row["value"], row["memo"], observe(row))
