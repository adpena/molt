"""Use actual CPython hash dispatch without process-randomized hash values."""
from itertools import product
import sys


def rows():
    width = sys.hash_info.width
    edge = 2 ** (width - 1)
    modulus = sys.hash_info.modulus
    values = (0, 1, -1, -2, edge - 1, edge, -edge, -edge - 1, modulus,
              -modulus - 1, 2**127 + 17, -(2**127 + 17))
    work = [
        dict(minor=sys.version_info.minor, width=width, receiver=receiver,
             value=value, result=result, shadow=shadow)
        for receiver, result, value, shadow in product(
            ("method", "descriptor"), ("int", "subclass", "bool", "indexable", "raises"),
            values, (False, True),
        )
    ]
    work += [
        dict(minor=sys.version_info.minor, width=width, receiver=receiver,
             value=1, result="int", shadow=shadow)
        for receiver, shadow in product(("bind-failure", "disabled", "eq-only"), (False, True))
    ]
    return work + [
        dict(minor=sys.version_info.minor, width=width, receiver="int",
             value=value, result="int", shadow=False)
        for value in values
    ]


def observe(*, minor, width, receiver, value, result, shadow):
    assert (minor, width) == (sys.version_info.minor, sys.hash_info.width)
    events = []

    class HookError(Exception):
        pass

    class BindError(Exception):
        pass

    class IntSubclass(int):
        def __hash__(self):
            raise AssertionError("returned int subclass must not be redispatched")

        def __index__(self):
            raise AssertionError("returned int subclass must not be indexed")

    class Indexable:
        def __index__(self):
            raise AssertionError("non-int result must be rejected without indexing")

    def hook():
        events.append("hash")
        if result == "raises":
            raise HookError
        return {
            "int": value, "subclass": IntSubclass(value), "bool": bool(value),
            "indexable": Indexable(),
        }[result]

    class Base:
        def __getattribute__(self, name):
            if name == "__hash__":
                raise AssertionError("implicit hash must not use instance lookup")
            return object.__getattribute__(self, name)

    class Method(Base):
        def __hash__(self):
            return hook()

    class Slot:
        def __get__(self, obj, cls):
            assert obj is instance and cls is Descriptor
            events.append("bind")
            if receiver == "bind-failure":
                raise BindError
            return hook

    class Descriptor(Base):
        __hash__ = Slot()

    class Disabled(Base):
        __hash__ = None

    class EqOnly(Base):
        def __eq__(self, other):
            raise AssertionError("equality must not run")

    instance = {
        "method": Method(), "descriptor": Descriptor(), "bind-failure": Descriptor(),
        "disabled": Disabled(), "eq-only": EqOnly(), "int": value,
    }[receiver]
    if shadow:
        def unexpected():
            raise AssertionError("hash must not use the instance shadow")
        instance.__hash__ = unexpected
    try:
        out = hash(instance)
    except (TypeError, HookError, BindError) as exc:
        outcome = type(exc).__name__
    else:
        assert type(out) is int
        outcome = str(out)
    return {"trace": events, "outcome": outcome}
