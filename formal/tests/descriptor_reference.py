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


def observe(spec):
    events = []

    def descriptor(kind, label):
        if kind == "plain":
            return "plain-" + label
        typ = type("Descriptor", (), {})

        def get(self, instance, owner):
            events.append(["get", label, instance is obj, owner is Derived])
            if spec["action"] == "missing":
                raise AttributeError("descriptor raised")
            if spec["action"] == "fail":
                raise RuntimeError("descriptor raised")
            return "descriptor-" + label

        if kind in ("nondata", "set-data", "delete-data"):
            typ.__get__ = get
        elif kind == "null-get":
            typ.__get__ = None
        if kind in ("set-data", "set-only"):
            typ.__set__ = lambda *_: None
        if kind == "delete-data":
            typ.__delete__ = lambda *_: None
        return typ()

    class Base:
        pass

    class Derived(Base):
        pass

    obj = Derived()
    if spec["inherited"] != "absent":
        Base.x = descriptor(spec["inherited"], "base")
    if spec["nearest"] != "absent":
        Derived.x = descriptor(spec["nearest"], "nearest")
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
