"""Exercise actual object.__setattr__/__delattr__ on CPython."""
import itertools

from descriptor_reference import descriptor

KINDS = ("absent", "plain", "nondata", "set-data", "delete-data", "set-only", "property")
WRITE_ACTIONS = ("return", "raise", "mutate-return", "mutate-raise")


def write_cases():
    for nearest, inherited, present, action, operation in itertools.product(
        KINDS, ("absent", "set-data", "delete-data"), (False, True),
        WRITE_ACTIONS, ("set", "delete")
    ):
        yield dict(nearest=nearest, inherited=inherited, present=present,
                   action=action, operation=operation)


def observe_write(spec):
    class Base:
        pass

    class Derived(Base):
        pass

    obj = Derived()
    events = []
    mark = object()

    def one(kind, label):
        if kind == "property":
            return property(lambda _: mark)
        built = descriptor(kind, label, lambda *_: mark)
        if kind not in ("set-data", "delete-data", "set-only"):
            return built
        owner = type(built)

        def effect(receiver, value_matched):
            events.append(["callback", label, receiver is obj, value_matched])
            if spec["action"].startswith("mutate-"):
                receiver.__dict__["x"] = "callback"
            if spec["action"].endswith("raise"):
                raise RuntimeError("descriptor failed")
            return mark

        if kind in ("set-data", "set-only"):
            owner.__set__ = lambda _self, receiver, val: effect(receiver, val is mark)
        if kind == "delete-data":
            owner.__delete__ = lambda _self, receiver: effect(receiver, True)
        return built

    if spec["inherited"] != "absent":
        Base.x = one(spec["inherited"], "base")
    if spec["nearest"] != "absent":
        Derived.x = one(spec["nearest"], "nearest")
    if spec["present"]:
        obj.__dict__["x"] = "old"
    try:
        if spec["operation"] == "set":
            ret = object.__setattr__(obj, "x", mark)
        else:
            ret = object.__delattr__(obj, "x")
    except (AttributeError, RuntimeError) as e:
        result = ["raise", type(e).__name__]
    else:
        result = ["return", ret is None]
    field = obj.__dict__.get("x")
    return [events, result, "inserted" if field is mark else field]
