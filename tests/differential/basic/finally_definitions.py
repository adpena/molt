"""Each exit through a finally suite makes its own function objects."""
# MOLT_META: min_py=3.12


def leave(how):
    made = []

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

                class Owner:
                    if index:
                        late: int

                    def method(self):
                        return __class__.__name__, index

                made.append(named)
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
