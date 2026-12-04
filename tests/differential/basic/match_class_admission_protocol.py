"""Observe class admission and metaclass effects with real Python matches."""
from itertools import product


def cases():
    for exact, predicate, args, form in product(
        (False, True), ("yes", "no", "instance-error", "truth-yes", "truth-no",
                        "truth-edit", "truth-error"),
        ("value", "bad-tuple", "error", "fallback", "fallback-error", "missing"),
        ("empty", "keyword", "positional"),
    ):
        yield dict(operand="type", exact_subject=exact, predicate=predicate, args=args, form=form)
    for operand, form in product(("tuple", "pretender"), ("empty", "keyword", "positional")):
        yield dict(operand=operand, exact_subject=False, predicate="yes", args="value", form=form)


def observe(row):
    events = []
    predicate, args = row["predicate"], row["args"]
    errors = {source: LookupError(source) for source in ("instance", "bool", "args", "fallback")}

    class Missing(AttributeError):
        pass

    class Verdict:
        def __bool__(self):
            nonlocal args
            events.append("bool")
            if predicate == "truth-error":
                raise errors["bool"]
            if predicate == "truth-edit":
                args = "fallback"
            return predicate != "truth-no"

    class Meta(type):
        def __instancecheck__(cls, obj):
            events.append("instance")
            if predicate == "instance-error":
                raise errors["instance"]
            if predicate.startswith("truth-"):
                return Verdict()
            return predicate == "yes"

        def __getattribute__(cls, name):
            if name != "__match_args__":
                return super().__getattribute__(name)
            events.append("args")
            if args == "error":
                raise errors["args"]
            if args in ("fallback", "fallback-error", "missing"):
                raise Missing(name)
            return [] if args == "bad-tuple" else ("x",)

        def __getattr__(cls, name):
            assert name == "__match_args__"
            events.append("fallback")
            if args == "fallback-error":
                raise errors["fallback"]
            if args == "missing":
                raise Missing(name)
            return ("x",)

    class Subject:
        @property
        def x(self):
            events.append("x")
            return 7

    class Pattern(Subject, metaclass=Meta):
        pass

    class Pretender:
        def __instancecheck__(self, obj):
            events.append("pretender")
            return True

    cls = {"type": Pattern, "tuple": (Subject,), "pretender": Pretender()}[row["operand"]]
    subject = Pattern() if row["exact_subject"] else Subject()

    def execute():
        if row["form"] == "empty":
            match subject:
                case cls():
                    return ["match"]
        elif row["form"] == "keyword":
            match subject:
                case cls(x=value):
                    assert value == 7
                    return ["match"]
        else:
            match subject:
                case cls(value):
                    assert value == 7
                    return ["match"]
        return ["miss"]

    try:
        status = execute()
    except TypeError as exc:
        msg = str(exc)
        if msg in ("called match pattern must be a class", "class pattern must refer to a class"):
            status = ["type", "operand"]
        elif "must be a tuple" in msg:
            status = ["type", "tuple"]
        elif "positional sub-pattern" in msg:
            status = ["type", "arity"]
        else:
            raise
    except LookupError as exc:
        status = ["error", str(exc), "same" if errors.get(str(exc)) is exc else "replaced"]
    return [events, status]


if __name__ == "__main__":
    import json
    print(json.dumps([[row, observe(row)] for row in cases()], separators=(",", ":")))
