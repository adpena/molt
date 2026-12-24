def outer():
    x = 5

    def f():
        fs = [(lambda: x) for x in (x, 1)]
        return "fs" in locals()

    return f()


print(outer())


def suspended():
    x = 5

    def gen():
        yield [(lambda: x, locals()) for x in (x, 1)]

    return next(gen())


items = suspended()
print([(read(), snapshot["x"]) for read, snapshot in items])


def gen():
    x = 10
    f = lambda: x
    yield [x for x in (1, 2)]
    yield f()


print(list(gen()))


async def borrow():
    x = 10
    f = lambda: x
    return [x for x in (1, 2)], f()


try:
    borrow().send(None)
except StopIteration as done:
    print(done.value)


def handler():
    x = 0

    def replace():
        nonlocal x
        try:
            1 / 0
        except ZeroDivisionError as x:
            fs = [lambda: x for x in (1, 2)]
        try:
            print(x)
        except NameError:
            print("unbound")

    replace()
    try:
        print(type(x).__name__)
    except NameError:
        print("outer unbound")


handler()


def own_handler():
    try:
        1 / 0
    except ZeroDivisionError as x:
        original = lambda: x
        readers = [lambda: x for x in (1, 2)]
    try:
        print(x)
    except UnboundLocalError:
        print("unbound")
    try:
        print(type(original()).__name__)
    except NameError:
        print("original unbound")
    print(readers[0]())


own_handler()


class Pause:
    def __await__(self):
        yield "paused"


async def resume(xs):
    x = 10
    read = lambda: x

    async def one(value):
        await Pause()
        return value

    result = [await one(x) for x in xs]
    return result, read()


task = resume((1, 2))
try:
    print(task.send(None))
    print(task.send(None))
    task.send(None)
except StopIteration as done:
    print(done.value)

try:
    [y for x in (1,) for y in [y]]
except NameError as error:
    print(type(error).__name__)

print([y for x in (0, 1) for y in ([y] if x else [23])])


def nested_cells():
    x = 5

    def ordinary():
        return [(lambda: x, [lambda: x for x in (10,)], x) for x in (x, 1)]

    def suspended():
        yield [(lambda: x, [lambda: x for x in (10,)], x) for x in (x, 1)]

    for rows in (ordinary(), next(suspended())):
        print([(a(), [g() for g in b], c) for a, b, c in rows])


nested_cells()
