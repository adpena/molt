"""Purpose: differential coverage for PEP 584 dict union operators."""


left = {"a": 1, "b": 2}
right = {"b": 3, "c": 4}

print(list((left | right).items()))

merged = dict(left)
merged |= right
print(list(merged.items()))

print({"a": 1} | {"a": 2})

try:
    _ = left | [("d", 5)]
except TypeError as exc:
    print(type(exc).__name__, exc)


trace = []
marker = AttributeError("keys")


class WatchedDict(dict):
    def __getattribute__(self, name):
        if name == "keys":
            trace.append("keys lookup")
            raise marker
        return object.__getattribute__(self, name)

    def __iter__(self):
        trace.append("pair iterator")
        return iter([("fallback", 42)])


watched = WatchedDict(a=1)
try:
    watched | {"b": 2}
except AttributeError as exc:
    print(exc is marker, trace)
trace.clear()
union = {"b": 2} | watched
print(type(union) is dict, list(union.items()), trace, list(watched.items()))


class ReflectingDict(WatchedDict):
    def __ror__(self, other):
        trace.append("reflected")
        return NotImplemented


trace.clear()
union = {"b": 2} | ReflectingDict(a=1)
print(list(union.items()), trace)


class InheritedIteratorDict(dict):
    def __getattribute__(self, name):
        if name == "keys":
            trace.append("keys lookup")
        return object.__getattribute__(self, name)


trace.clear()
print(list(({"b": 2} | InheritedIteratorDict(a=1)).items()), trace)


runtime_marker = RuntimeError("keys")


class RaisingDict(WatchedDict):
    def __getattribute__(self, name):
        if name == "keys":
            trace.append("keys lookup")
            raise runtime_marker
        return object.__getattribute__(self, name)


trace.clear()
try:
    {"b": 2} | RaisingDict(a=1)
except RuntimeError as exc:
    print(exc is runtime_marker, trace)


class ForwardingKeysDict(ReflectingDict):
    def __getattribute__(self, name):
        if name == "keys":
            trace.append("keys lookup")
        return object.__getattribute__(self, name)


trace.clear()
union = dict.__ror__(ForwardingKeysDict(a=1), {"b": 2, "a": 9})
print(type(union) is dict, list(union.items()), trace)

trace.clear()
empty = InheritedIteratorDict()
copy = dict.copy(empty)
print(type(copy) is dict, copy is not empty, list(copy.items()), trace)

trace.clear()
try:
    dict.copy(watched)
except AttributeError as exc:
    print(exc is marker, trace)
