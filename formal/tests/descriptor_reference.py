"""Instance attribute reads on actual CPython, independent of the executable spec."""

import itertools

KINDS = ("absent", "plain", "nondata", "set-data", "delete-data", "set-only", "null-get")
ACTIONS = ("return", "missing", "fail")
MUTATIONS = ("keep", "add-set", "drop-set")


def cases():
    # Read precedence, nearest definition, and callback failure class.
    for nearest, inherited, instance, fallback, action in itertools.product(
        KINDS, ("absent", "nondata", "set-data"), (False, True), (False, True), ACTIONS
    ):
        if action != "return" and nearest not in ("nondata", "set-data", "delete-data") and (
            nearest != "absent" or inherited not in ("nondata", "set-data")
        ):
            continue
        yield dict(nearest=nearest, inherited=inherited, instance=instance, fallback=fallback,
                   action=action, mutation="keep")
    # A negative control for caching the initial descriptor type's slot set.
    for nearest, mutation, fallback, action in itertools.product(
        ("nondata", "set-data"), ("add-set", "drop-set"), (False, True), ACTIONS
    ):
        if (nearest, mutation) not in (("nondata", "add-set"), ("set-data", "drop-set")):
            continue
        yield dict(nearest=nearest, inherited="absent", instance=True, fallback=fallback,
                   action=action, mutation=mutation)


def descriptor(kind, label, get):
    if kind == "plain":
        return "plain-" + label
    typ = type("Descriptor", (), {})
    if kind in ("nondata", "set-data", "delete-data"):
        typ.__get__ = lambda _self, instance, owner: get(label, instance, owner)
    elif kind == "null-get":
        typ.__get__ = None
    if kind in ("set-data", "set-only"):
        typ.__set__ = lambda *_: None
    if kind == "delete-data":
        typ.__delete__ = lambda *_: None
    return typ()


def getter_result(spec, label):
    if spec["action"] == "missing":
        raise AttributeError("descriptor raised")
    if spec["action"] == "fail":
        raise RuntimeError("descriptor raised")
    return "descriptor-" + label


def observe(spec):
    events = []

    def observed_get(label, instance, owner):
        events.append(["get", label, instance is obj, owner is Derived])
        return getter_result(spec, label)

    class Base:
        pass

    class Derived(Base):
        pass

    obj = Derived()
    if spec["inherited"] != "absent":
        Base.x = descriptor(spec["inherited"], "base", observed_get)
    if spec["nearest"] != "absent":
        Derived.x = descriptor(spec["nearest"], "nearest", observed_get)
    if spec["instance"]:
        obj.__dict__["x"] = "instance"
    if spec["fallback"]:
        def getattr_hook(self, name):
            events.append(["fallback", name, self is obj])
            return "fallback"
        Derived.__getattr__ = getattr_hook

    def read():
        events.clear()
        try:
            value = obj.x
        except (AttributeError, RuntimeError, TypeError) as exc:
            outcome = ["raise", type(exc).__name__]
        else:
            outcome = ["return", value if isinstance(value, str) else ("raw-" + (
                "base" if Base.__dict__.get("x") is value else "nearest"
            ))]
        return [list(events), outcome]

    first = read()
    if spec["mutation"] == "keep":
        return [first]
    descriptor_type = type(Derived.__dict__["x"])
    if spec["mutation"] == "add-set":
        descriptor_type.__set__ = lambda *_: None
    else:
        del descriptor_type.__set__
    return [first, read()]


def class_cases():
    for meta, nearest, inherited, fallback, action in itertools.product(
        KINDS, KINDS, ("absent", "set-data"), (False, True), ACTIONS
    ):
        yield dict(meta=meta, nearest=nearest, inherited=inherited,
                   fallback=fallback, action=action)


def observe_class(spec):
    events = []

    class Meta(type):
        pass

    class Base(metaclass=Meta):
        pass

    class Derived(Base):
        pass

    def observed_get(label, receiver, owner):
        if label == "meta":
            observed = receiver is Derived, owner is Meta
        else:
            observed = receiver is None, owner is Derived
        events.append(["get", label, *observed])
        return getter_result(spec, label)

    definitions = (("meta", Meta), ("nearest", Derived), ("base", Base))
    for label, provider in reversed(definitions):
        choice = "inherited" if label == "base" else label
        if spec[choice] != "absent":
            provider.x = descriptor(spec[choice], label, observed_get)
    if spec["fallback"]:
        def getattr_hook(self, name):
            events.append(["fallback", name, self is Derived])
            return "fallback"
        Meta.__getattr__ = getattr_hook
    try:
        value = Derived.x
    except (AttributeError, RuntimeError, TypeError) as exc:
        result = ["raise", type(exc).__name__]
    else:
        if not isinstance(value, str):
            value = "raw-" + next(
                label for label, provider in definitions
                if provider.__dict__.get("x") is value
            )
        result = ["return", value]
    return [events, result]
