from itertools import product
import json

def observe(change, result, fallback_change):
    events = []
    expected_error = AttributeError("from getter") if result == "missing" else LookupError("from getter")
    def current(obj, name):
        events.append("replacement")
        return "replacement-result"
    def new_fallback(obj, name):
        events.append("new-fallback")
        return "new-result"
    def fallback(obj, name):
        events.append("fallback")
        return "fallback-result"
    def finish(name):
        events.append("call")
        if fallback_change:
            type.__setattr__(Subject, "__getattr__", new_fallback)
        if result != "success":
            raise expected_error
        return "first-result"

    class Gate:
        def __get__(self, obj, owner):
            events.append("bind")
            if change == "delete":
                type.__delattr__(owner, "__getattribute__")
            elif change == "replace":
                type.__setattr__(owner, "__getattribute__", current)
            return finish

        def __del__(self):
            events.append("retire")

    class Subject:
        __getattribute__ = Gate()
        __getattr__ = fallback

    item = Subject()
    def probe():
        try:
            return ["value", item.x]
        except (AttributeError, LookupError) as exc:
            return ["error", type(exc).__name__, exc is expected_error]

    first = probe()
    first_events = list(events)
    events.clear()
    second = probe()
    return [first, first_events, second, list(events)]

def cases():
    return product(("delete","replace"), ("success","missing","error"), (False,True))

if __name__ == "__main__":
    print(json.dumps([[c, observe(*c)] for c in cases()], separators=(",", ":")))
