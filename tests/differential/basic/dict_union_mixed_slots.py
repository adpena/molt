"""Observe dispatch between dict's built-in union and Python-owned slots."""
import json


def observe(relation, mode):
    events = []
    marker = RuntimeError("same callback exception")
    left = None
    right = None

    def invoker(self, other, slot):
        events.append([slot, self is right, other is left])
        if mode == "decline":
            return NotImplemented
        if mode == "error":
            raise marker
        return self

    class Derived(dict):
        def __ror__(self, other):
            return invoker(self, other, "right reflected")

    class Ancestor(dict):
        def __ror__(self, other):
            return invoker(self, other, "right reflected")

    class Inherits(Ancestor):
        pass

    class Foreign:
        def __ror__(self, other):
            return invoker(self, other, "right reflected")

    class Forward(dict):
        def __or__(self, other):
            return invoker(self, other, "left forward")

    if relation == "exact-derived":
        left, right = {"order": 1, "left": 2}, Derived(order=3, right=4)
    elif relation == "ancestor-inherited":
        left, right = Ancestor(order=1, left=2), Inherits(order=3, right=4)
    elif relation == "same":
        left, right = Derived(order=1, left=2), Derived(order=3, right=4)
    elif relation == "foreign":
        left, right = {"order": 1, "left": 2}, Foreign()
    elif relation == "forward-exact":
        left, right = Forward(order=1, left=2), {"order": 3, "right": 4}
    else:
        raise AssertionError(relation)
    try:
        result = left | right
    except TypeError:
        out = ["TypeError"]
    except RuntimeError as e:
        out = ["error", e is marker]
    else:
        if result is right:
            out = ["right"]
        elif result is left:
            out = ["left"]
        else:
            out = ["dict", type(result) is dict, list(map(list, result.items()))]
    return [out, events]


for relation in ("exact-derived", "ancestor-inherited", "same", "foreign", "forward-exact"):
    for mode in ("decline", "return", "error"):
        print(json.dumps([relation, mode, observe(relation, mode)]))
