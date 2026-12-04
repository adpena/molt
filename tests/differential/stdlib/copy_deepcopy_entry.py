"""Observable memo routing and class admission for copy.deepcopy."""

import copy
import sys


def cases(minor):
    for name in ("builtin-type", "subclass-instance", "custom-class"):
        for memo in ("miss", "hit", "error", "sentinel"):
            if memo != "sentinel" or minor < 15:
                yield {"minor": minor, "value": name, "memo": memo}
    for name in ("hook", "exact-list", "exact-integer"):
        for placement in ("root", "list-child", "dict-child"):
            for suffix in ("hit", "lost-hit", "second-error"):
                yield {"minor": minor, "value": name, "memo": "exact-dict-" + suffix,
                       "placement": placement}


def observe_exact_dict_hit(case):
    events = []
    fault = RuntimeError("copy memo collision")
    override = object()

    class Hook:
        def __deepcopy__(self, memo):
            return self

    kind = case["value"]
    value = Hook() if kind == "hook" else [] if kind == "exact-list" else 287101
    key_id = id(value)
    mode = case["memo"]

    class EqualKey:
        def __hash__(self):
            return hash(key_id)

        def __eq__(self, other):
            if other != key_id:
                return False
            events.append("equal")
            if len(events) == 1:
                return True
            if mode == "exact-dict-second-error":
                raise fault
            return mode != "exact-dict-lost-hit"

    placement = case["placement"]
    supplied = value if placement == "root" else [value] if placement == "list-child" else {"v": value}
    try:
        result = copy.deepcopy(supplied, {EqualKey(): override})
    except KeyError as exc:
        status = "key-error-id" if exc.args == (key_id,) else "other-error"
    except RuntimeError as exc:
        status = "same-error" if exc is fault else "other-error"
    else:
        inner = result if placement == "root" else result[0] if placement == "list-child" else result["v"]
        status = "same" if inner is value else "override" if inner is override else "other"
    # An unsuccessful subscription can revisit the same colliding key. The
    # stable boundary is at least a second comparison and the terminal error,
    # not the count of internal unsuccessful probing attempts.
    if mode == "exact-dict-lost-hit":
        events = events[:2]
    return [status, events]


def observe(case):
    if case["memo"].startswith("exact-dict-"):
        return observe_exact_dict_hit(case)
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
        print(row["value"], row["memo"], row.get("placement", "root"), observe(row))
