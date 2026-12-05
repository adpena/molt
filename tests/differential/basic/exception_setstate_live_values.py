"""Purpose: BaseException state restoration reads each dict value when needed."""
events = []
marker = object()
absent = object()
old = object()
replacement = object()
fault = LookupError("state setter")


class State(dict):
    def __iter__(self):
        raise AssertionError("state iteration must bypass subclass hooks")

    def items(self):
        raise AssertionError("state items must bypass subclass hooks")

    def __getitem__(self, key):
        raise AssertionError("state subscription must bypass subclass hooks")


class ObservedError(Exception):
    @property
    def trigger(self):
        raise AssertionError("write only in this fixture")

    @trigger.setter
    def trigger(self, action):
        first = getattr(self, "first", absent)
        tail = getattr(self, "tail", absent)
        events.append("trigger:prefix-only" if first is marker and tail is absent
                      else "trigger:out-of-order")
        if action == "replace":
            state["tail"] = replacement
        if action == "fail":
            raise fault


for state_kind in (dict, State):
    for action in ("keep", "replace", "fail", "bad-key", "none", "non-dict"):
        events.clear()
        err = ObservedError("original")
        state = state_kind([("first", marker), ("trigger", action)])
        if action == "bad-key":
            state[1] = marker
        state["tail"] = old
        state_arg = None if action == "none" else ([] if action == "non-dict" else state)
        try:
            result = BaseException.__setstate__(err, state_arg)
            outcome = "None" if result is None else "unexpected-result"
        except Exception as caught:
            if caught is fault:
                outcome = "same-error"
            elif type(caught) is TypeError:
                outcome = "TypeError"
            else:
                raise
        first = getattr(err, "first", absent)
        tail = getattr(err, "tail", absent)
        if (first is not absent and first is not marker) or (tail is not absent and tail is not old and tail is not replacement):
            raise AssertionError("unexpected restored attribute identity")
        print(state_kind.__name__, action, outcome, first is marker,
              "old" if tail is old else ("new" if tail is replacement else "absent"),
              err.args == ("original",), events)
