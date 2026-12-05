"""PEP 661 is a versioned builtin with native ownership and ordinary Python protocols."""

import builtins
import copy
import copyreg
import gc
import io
import pickle
import sys
import weakref

if sys.version_info < (3, 15):
    print("sentinel" in vars(builtins), hasattr(builtins, "sentinel"))
    raise SystemExit(0)

sentinel = builtins.sentinel
MISSING = sentinel("MISSING")


class Container:
    MARKER = sentinel("Container.MARKER", repr="<marker>")


def probe_error(operation):
    try:
        operation()
    except (TypeError, AttributeError, pickle.PicklingError) as error:
        print(type(error).__name__)
    else:
        raise AssertionError("expected the sentinel protocol to reject this operation")


other = sentinel("MISSING")
print(type(MISSING) is sentinel, MISSING is not other, MISSING != other, bool(MISSING))
print(MISSING.__name__, MISSING.__module__ == __name__, repr(MISSING))
print(sentinel.__module__, sentinel.__flags__ & (1 << 8 | 1 << 10 | 1 << 14))
print(repr(Container.MARKER), str(Container.MARKER), Container.MARKER.__reduce__())
print(copy.copy(MISSING) is MISSING, copy.deepcopy(MISSING) is MISSING)
print(all(pickle.loads(pickle.dumps(MISSING, p)) is MISSING for p in range(6)))
print(all(pickle.loads(pickle.dumps(Container.MARKER, p)) is Container.MARKER for p in range(6)))
print(all(
    pickle.load(io.BytesIO(pickle.dumps(Container.MARKER, p))) is Container.MARKER
    for p in range(6)
))


class ObserveUnpickler(pickle.Unpickler):
    def find_class(self, module: str, name: str) -> tuple[bool, str]:
        return (module == __name__, name)


print([
    ObserveUnpickler(io.BytesIO(pickle.dumps(MISSING, p))).load()
    for p in range(6)
])

copyreg.add_extension(__name__, "Container.MARKER", 42)
try:
    for protocol in (4, 5):
        payload = pickle.dumps(Container.MARKER, protocol)
        print(pickle.EXT1 in payload, pickle.loads(payload) is Container.MARKER)
finally:
    copyreg.remove_extension(__name__, "Container.MARKER", 42)

probe_error(lambda: sentinel())
probe_error(lambda: sentinel(name="MISSING"))
probe_error(lambda: sentinel(1))
probe_error(lambda: sentinel("MISSING", repr=1))
probe_error(lambda: type("Subclass", (sentinel,), {}))
probe_error(lambda: setattr(sentinel, "field", True))
probe_error(lambda: setattr(MISSING, "__name__", "new"))
probe_error(lambda: setattr(MISSING, "field", True))
probe_error(lambda: pickle.dumps(other))
probe_error(lambda: pickle.dumps(sentinel("UNBOUND")))

other.__module__ = 7
print(other.__module__)
del other.__module__
probe_error(lambda: other.__module__)
probe_error(lambda: delattr(other, "__module__"))

print((MISSING | int).__args__ == (MISSING, int))
print((int | MISSING).__args__ == (int, MISSING))
print((MISSING | list[int]).__args__ == (MISSING, list[int]))
print((None | MISSING).__args__ == (type(None), MISSING))
print(repr(int | MISSING), MISSING | MISSING is MISSING)
probe_error(lambda: MISSING | 1)


class Name(str):
    pass


name = Name("cycle")
value = sentinel(name)
print(value.__name__ is name, gc.is_tracked(value))
name.value = value
ref = weakref.ref(name)
del name, value
gc.collect()
print(ref() is None)


def caller():
    return sentinel("caller").__module__


caller.__module__ = "changed_caller"
print(caller())


def suspended():
    yield sentinel("suspended").__module__


activation = suspended()
suspended.__module__ = "changed_suspended"
print(next(activation))


class UnionOverride(type):
    def __or__(self, other):
        return "metaclass override"


class Override(metaclass=UnionOverride):
    pass


print(Override | MISSING)
print(MISSING.__or__(int).__args__ == (MISSING, int))
print(MISSING.__ror__(int).__args__ == (int, MISSING))
