"""Purpose: PEP 696 defaults of type parameters that the compiler creates."""

# MOLT_META: min_py=3.13
import sys


def defaults[T = int, U: list[T] = list[U], *Ts = *tuple[int, T], **P = [T, int]]():
    pass


print("typing after defaults", "typing" in sys.modules)
for parameter in defaults.__type_params__:
    print(repr(parameter), parameter.has_default(), parameter.__default__)
    print(parameter.__default__ is parameter.__default__)


def without[T, *Ts, **P]():
    pass


for parameter in without.__type_params__:
    print(repr(parameter), parameter.has_default(), parameter.__default__)


class Owner:
    type Alias[__T: (int, str) = __T] = __T

    class Box[__U = "text"]:
        pass


(T,) = Owner.Alias.__type_params__
print(T, T.__constraints__, T.__default__ is T, Owner.Box.__type_params__[0].__default__)
print(Owner.Box.__orig_bases__)


def failing():
    raise LookupError("default")


def late[T = failing()]():
    pass


for _ in range(2):
    try:
        print(late.__type_params__[0].__default__)
    except LookupError as error:
        print("default failed", error, late.__type_params__[0].has_default())

if sys.version_info >= (3, 14):
    evaluators = (
        defaults.__type_params__[1].evaluate_bound,
        defaults.__type_params__[1].evaluate_default,
        T.evaluate_constraints,
        Owner.Alias.evaluate_value,
    )
    for evaluate in evaluators:
        print(evaluate.__name__, evaluate.__qualname__, evaluate.__module__, evaluate())
        for form in (1, 2, 3, 4):
            try:
                print(form, evaluate(form))
            except NotImplementedError as error:
                print(form, "NotImplementedError", error.args)
    print(defaults.__type_params__[0].evaluate_bound)


# An evaluate_* callable remains live after caching. A failed constraint
# evaluation must not discard the callable or make the other fields eager.
if sys.version_info >= (3, 15):
    events = []

    def mark(name, value):
        events.append(name)
        return value

    def constraint():
        events.append("constraint")
        if len(events) == 1:
            raise LookupError("retry")
        return bytes

    type Deferred[
        T: (int, constraint()),
        U: mark("bound", str) = mark("default", None),
    ] = mark("value", tuple[T, U])
    first, second = Deferred.__type_params__
    print("pending", first.has_default(), second.has_default(), events)
    try:
        print(first.__constraints__)
    except LookupError as exc:
        print(str(exc), events)
    print(first.__constraints__, first.__constraints__, events)
    print(second.__default__, second.__default__, second.__bound__, events)
    print(Deferred.__value__, Deferred.__value__, events)
    print(first.evaluate_constraints(), second.evaluate_bound(), second.evaluate_default())
    print(Deferred.evaluate_value(), events)
