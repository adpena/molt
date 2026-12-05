"""A dict miss observes inherited __missing__ after key callbacks."""
events = []
sentinel = object()
failure = AttributeError("inherited descriptor failed")


class Base(dict):
    def __missing__(self, key):
        events.append("old")
        return "old"


class Child(Base):
    pass


class LateDescriptor:
    def __get__(self, receiver, owner):
        assert receiver is mapping and owner is Child
        events.append("descriptor")
        raise failure


late = LateDescriptor()
mapping = Child()
original_hook = Base.__missing__
assert mapping["warm"] == "old" and events == ["old"]
events.clear()


class ResidentKey:
    def __init__(self, matches):
        self.matches = matches

    def __hash__(self):
        return 301

    def __eq__(self, other):
        events.append("resident equality")
        Base.__missing__ = late
        return self.matches


class QueryKey:
    def __hash__(self):
        events.append("query hash")
        return 301


resident = ResidentKey(True)
mapping[resident] = sentinel
assert mapping[QueryKey()] is sentinel
assert events == ["query hash", "resident equality"]
events.clear()
assert len(mapping) == 1

try:
    mapping["after hit"]
except AttributeError as exc:
    assert exc is failure
    print("live-missing after-hit", (events, "error", type(exc).__name__, exc is failure))
else:
    raise AssertionError("cached inherited hook survived replacement")
assert events == ["descriptor"]
events.clear()

resident.matches = False
fallback = mapping.get(QueryKey(), "fallback")
assert fallback == "fallback"
assert events == ["query hash", "resident equality"]
print("live-missing get-bypass", (events, "return", fallback))
events.clear()

Base.__missing__ = original_hook
assert mapping["re-warm"] == "old" and events == ["old"]
events.clear()
try:
    mapping[QueryKey()]
except AttributeError as exc:
    assert exc is failure
    print("live-missing after-equality", (events, "error", type(exc).__name__, exc is failure))
else:
    raise AssertionError("miss did not observe descriptor")
assert events == ["query hash", "resident equality", "descriptor"]
events.clear()
assert len(mapping) == 1


class DeletesHookOnHash:
    def __hash__(self):
        events.append("deleting hash")
        del Base.__missing__
        return 823


key = DeletesHookOnHash()
try:
    mapping[key]
except KeyError as exc:
    assert exc.args[0] is key
    print("live-missing after-deletion", (events, "error", type(exc).__name__))
else:
    raise AssertionError("removed inherited hook was called")
assert events == ["deleting hash"] and len(mapping) == 1
print("dictionary inherited hook observes completed hash and equality")
