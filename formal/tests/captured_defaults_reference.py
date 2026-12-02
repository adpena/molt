"""Argument effects can update a captured function without replacing its identity."""
from itertools import product
from types import ModuleType


def cases():
    return (dict(callee=callee, effect=effect, two=two, explicit=explicit)
            for callee, effect, two, explicit in product(
                ("attribute", "alias", "replacement"),
                ("none", "rebind", "reset", "empty-pos", "empty-kw",
                 "dict-subclass", "reenter-key", "rebind-and-reset", "code", "code-and-rebind"),
                (False, True), (False, True)))


def observe(row):
    trace = []
    provider = ModuleType("provider")

    def original(first, second=2, *, key=3, extra=4):
        trace.append("original")
        return [first, second, key, extra]

    def updated(first, second=47, *, key=53, extra=59):
        trace.append("updated")
        return [first, second, key, extra]

    def replacement(*args, **kwargs):
        trace.append("replacement")
        return [list(args), kwargs.get("key")]

    provider.fn = original
    from_import = provider.fn

    class KwDefaults(dict):
        def __getitem__(self, name):
            trace.append("unexpected user __getitem__")
            raise AssertionError("defaults must use dict storage")

    class Key:
        def __hash__(self):
            return hash("key")

        def __eq__(self, other):
            trace.append("compare-key")
            original.__kwdefaults__ = {"key": 23, "extra": 29}
            return other == "key"

    def first():
        trace.append("first")
        effect = row["effect"]
        if effect in ("code", "code-and-rebind"):
            original.__code__ = updated.__code__
        if effect in ("rebind", "rebind-and-reset", "code-and-rebind"):
            provider.fn = replacement
        if effect in ("reset", "rebind-and-reset"):
            original.__defaults__ = (7,)
            original.__kwdefaults__ = {"key": 11, "extra": 13}
        if effect == "empty-pos":
            original.__defaults__ = ()
        if effect == "empty-kw":
            original.__kwdefaults__ = None
        if effect == "dict-subclass":
            original.__kwdefaults__ = KwDefaults(key=31, extra=37)
        if effect == "reenter-key":
            original.__kwdefaults__ = {Key(): 41, "extra": 43}
        return 5

    def second():
        trace.append("second")
        defaults = original.__kwdefaults__
        if defaults is not None:
            defaults["extra"] = 17
        return 6

    def keyword():
        trace.append("keyword")
        return 19

    captured = provider.fn if row["callee"] == "attribute" else (
        from_import if row["callee"] == "alias" else replacement
    )
    try:
        if row["two"] and row["explicit"]:
            value = captured(first(), second(), key=keyword())
        elif row["two"]:
            value = captured(first(), second())
        elif row["explicit"]:
            value = captured(first(), key=keyword())
        else:
            value = captured(first())
    except TypeError as error:
        result = ["error", type(error).__name__]
    else:
        result = ["return", value]
    return [trace, result, provider.fn is original]


if __name__ == "__main__":
    import json
    print(json.dumps([[r, observe(r)] for r in cases()], separators=(",", ":")))
