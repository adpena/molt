"""Each exit through a finally suite makes its own function objects."""
# MOLT_META: min_py=3.12

import sys


def leave(how):
    made = []
    marks = []
    aliases = []

    def mark(label):
        marks.append(("evaluate", label))

        def apply(function):
            marks.append(("apply", label, function.__defaults__))
            return function

        return apply

    def suite():
        for index in range(2):
            try:
                if how == "return":
                    return "returned"
                if how == "break":
                    break
                if how == "continue":
                    continue
                if how == "raise":
                    raise ValueError(how)
            finally:

                def named(value: int, extra=index) -> str:
                    return how, value, extra

                @mark(index)
                @mark("inner")
                def generic[T](value: T, extra=index) -> T:
                    return how, T.__name__, value, extra

                type Pair[U] = tuple[U, how]

                class Owner:
                    if index:
                        late: int

                    def method(self):
                        return __class__.__name__, index

                made.append(named)
                made.append(generic)
                aliases.append(Pair)
                made.append(lambda value, extra=index: (value, how, extra))
                made.append(lambda value: list(value + n for n in range(index + 1)))
                made.append(lambda value: Owner().method())
        return "fell through"

    try:
        result = suite()
    except ValueError as error:
        result = repr(error)
    print(how, result, [make(5) for make in made])
    print(how, made[0].__qualname__, made[0].__annotations__)
    print(how, len(made), len({id(make) for make in made}))
    print(how, marks)
    print(how, made[1].__qualname__, made[1].__type_params__)
    print(how, made[1].__annotations__["value"] is made[1].__type_params__[0])
    print(how, [(alias.__name__, alias.__value__.__args__[1]) for alias in aliases])
    print(how, len(aliases), len({id(alias) for alias in aliases}))


for how in ("return", "break", "continue", "raise", "none"):
    leave(how)


def generate(stop):
    try:
        yield 1
        if stop:
            return
        yield 2
    finally:

        def steps():
            yield "step"
            yield stop

        print("generator", list(steps()))


print(list(generate(True)), list(generate(False)))
closed = generate(False)
next(closed)
closed.close()

# The entry frame records the constructor of each definition that it binds.
for turn in range(3):
    try:
        if turn == 1:
            continue
        if turn == 2:
            break
    finally:

        def bound(value=turn):
            return "bound", value

    print(turn, bound())
print("after", bound())

# Each copy of the suite also has its own place in the order of annotations.
for turn in (0,):
    try:
        if turn:
            continue
        first: int
    finally:
        last: str
for turn in (0,):
    try:
        try:
            if turn:
                break
            inner: int
        finally:
            middle: str
    finally:
        outer: bytes
for turn in range(2):
    try:
        if turn:
            break
        tried: int
    finally:
        closed: str
annotations = sys.modules[__name__].__annotations__
print("module order", list(annotations)[:5], annotations["last"] is str)
if sys.version_info >= (3, 14):
    # The copy for the early exit comes first, and here it runs.
    print("module early exit", list(annotations)[5:])
