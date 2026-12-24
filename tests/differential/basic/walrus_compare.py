"""Purpose: differential coverage for walrus compare."""


def get(value):
    print(f"get={value}")
    return value


if (x := get(2)) > 1:
    print(f"x={x}")

print((y := None) is None)
print(f"y={y}")


# The next operand must see the store, and both uses must see the same object.
events = []


def make():
    events.append(1)
    return []


print((saved := make()) is saved, len(events))


class Direct:
    pair = ((bound := 9), bound)


print(Direct.pair, Direct.bound)
print((lambda: ((x := 42), x))(), x)


def enclosing():
    cell = -1

    def advance():
        nonlocal cell
        return ((cell := i) for i in range(2))

    stream = advance()
    print(cell, next(stream), cell, next(stream), cell)


enclosing()


found = None
any((found := v) for v in [1, 2])
print(found)

at_module = 1


class Writer:
    global at_module
    (at_module := 2)


print(at_module)
print([(item := i, (lambda: item)()) for i in range(2)])
print(any(any((nested := b) for b in a) for a in [[1]]))
print(nested)


def class_cell():
    cell = 1

    class Inner:
        nonlocal cell
        (cell := 2)

    print(cell)


class_cell()
if False and (skipped := 1):
    print("unexpected")
try:
    print(skipped)
except NameError as exc:
    print(type(exc).__name__)


def local_bind(flag):
    if flag and (local := 1):
        del local
    try:
        print(local)
    except UnboundLocalError as exc:
        print(type(exc).__name__)


local_bind(False)
local_bind(True)


def identity(f):
    return f


@(decorator := identity)
def decorated(arg=(default := 7)):
    return arg


print(decorator is identity, default, decorated())
match decorated():
    case value if (guard := value + 1):
        print(guard)
print(f"{(formatted := guard + 1)}", formatted)


def annotated(a: [(written := 1) for _ in [1, 2]]):
    pass


print(annotated.__annotations__["a"], written)


def annotation_cell():
    def f(a: [(y := 1) for _ in [1]]):
        pass

    class C:
        nonlocal y
        y = 2

    return y


print(annotation_cell())
y = 5


def annotation_local():
    z: [(y := 1) for _ in [1]]
    return y


try:
    print(annotation_local())
except NameError as exc:
    print(type(exc).__name__)


# The first inlined target must not become the second body's local.
sibling_value = 5


def sibling_comprehensions():
    first = [sibling_value for sibling_value in [1]]
    second = [sibling_value for _ in [1]]
    return first, second


print(sibling_comprehensions())


x = 5


def captured_inline():
    fs = [(lambda: x) for x in [1]]
    return x, fs[0](), locals()


outside, inside, frame = captured_inline()
print(outside, inside, sorted(frame), frame["fs"][0]())
