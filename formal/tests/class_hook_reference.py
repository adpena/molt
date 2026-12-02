"""Actual CPython class publication and PEP 487 class hooks."""
import itertools


class HookFailure(Exception):
    pass


def cases():
    for mutation, failure, overwrite, decorate in itertools.product(
        ("none", "add", "replace", "delete"),
        ("none", "first", "second", "init"), (False, True), (False, True)
    ):
        yield dict(mutation=mutation, failure=failure, overwrite=overwrite, decorate=decorate)


def observe(row):
    trace = []
    seen_owner = []
    fault = HookFailure("hook")
    token = object()

    class Descriptor:
        def __init__(self, label):
            self.label = label
            self.__set_name__ = lambda *args: trace.append(["decoy"])

        def __set_name__(self, owner, key):
            prior_owner = seen_owner[0] if seen_owner else owner
            seen_owner.append(owner)
            trace.append(["set-name", key, self.label, owner is prior_owner,
                          owner.__name__ == "Child"])
            if self.label == "first":
                if row["mutation"] == "add":
                    owner.extra = extra
                elif row["mutation"] == "replace":
                    owner.second = extra
                elif row["mutation"] == "delete":
                    del owner.second
            if row["failure"] == self.label:
                raise fault

    d_first, d_second, extra = (Descriptor(name) for name in ("first", "second", "extra"))

    class Parent:
        def __init_subclass__(cls, *, marker):
            trace.append(["init", marker is token, cls is seen_owner[0],
                          "second" in cls.__dict__, "extra" in cls.__dict__])
            if row["failure"] == "init":
                raise fault

    def decorator(cls):
        trace.append(["decorator", cls is seen_owner[0]])
        return cls

    replacement = d_first if row["overwrite"] else None
    try:
        @((decorator if row["decorate"] else lambda cls: cls))
        class Child(Parent, marker=token):
            first = d_first
            second = d_second
            # Repeating an existing key must not move its insertion position.
            if replacement is not None:
                first = replacement
    except HookFailure as err:
        disposition = ["raise", err is fault,
                       any("__set_name__" in note for note in getattr(err, "__notes__", ()))]
    else:
        Child.late = extra
        disposition = ["return", Child is seen_owner[0],
                       "second" in Child.__dict__, "extra" in Child.__dict__]
    return [trace, disposition]
