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
