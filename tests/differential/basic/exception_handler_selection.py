"""Ordinary except selection: active exception, flat admission, and custody."""
import sys

SELECTORS = (
    "base", "overridden_subclass", "other", "empty", "both", "invalid_tail",
    "invalid_head", "nested", "instance", "tuple_subclass", "failing_header",
)


def rows():
    return [dict(selector=s, original=o) for s in SELECTORS for o in ("derived", "system")]


def observe(selector, original):
    trace = []

    class Meta(type):
        def __subclasscheck__(self, candidate):
            trace.append("subclass_hook")
            return True

        def __instancecheck__(self, candidate):
            trace.append("instance_hook")
            return True

    class Base(ValueError, metaclass=Meta):
        pass

    class Derived(Base):
        pass

    class Unrelated(Exception, metaclass=Meta):
        pass

    class TupleSubclass(tuple):
        def __iter__(self):
            trace.append("tuple_iter")
            return super().__iter__()

        def __getitem__(self, index):
            trace.append("tuple_getitem")
            return super().__getitem__(index)

        def __len__(self):
            trace.append("tuple_len")
            return super().__len__()

    error = Derived() if original == "derived" else SystemExit()
    failure = LookupError()
    ambient = ArithmeticError()
    candidates = {
        "base": Base,
        "overridden_subclass": Unrelated,
        "other": KeyError,
        "empty": (),
        "both": (KeyError, BaseException),
        "invalid_tail": (BaseException, int),
        "invalid_head": (int, BaseException),
        "nested": (BaseException, (Base,)),
        "instance": Derived(),
        "tuple_subclass": TupleSubclass((KeyError, BaseException)),
    }

    def label(value):
        if value is error:
            return "original"
        if value is failure:
            return "header_failure"
        if value is ambient:
            return "ambient"
        return type(value).__name__

    def header():
        # Raising the original can consult its metaclass before selection.
        trace.clear()
        trace.append("header:" + label(sys.exception()))
        if selector == "failing_header":
            raise failure
        return candidates[selector]

    def fallback():
        trace.append("fallback:" + label(sys.exception()))
        return BaseException

    try:
        raise ambient
    except ArithmeticError:
        try:
            try:
                raise error
            except header() as active:
                trace.append("first:" + label(active) + ":" + label(sys.exception()))
            except fallback() as active:
                trace.append("second:" + label(active) + ":" + label(sys.exception()))
        except BaseException as outgoing:
            trace.append("out:" + label(outgoing) + ":" + label(outgoing.__context__))
        trace.append("restored:" + label(sys.exception()))
    return trace


if __name__ == "__main__":
    for row in rows():
        print(row["selector"], row["original"], *observe(**row))
