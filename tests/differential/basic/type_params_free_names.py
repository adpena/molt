"""Purpose: a type parameter scope reads the names of the function around it, and keeps private spellings."""


def show(label, call):
    try:
        print(label, call())
    except Exception as error:
        print(label, type(error).__name__, error, getattr(error, "name", None))


def base():
    class C[T](later):
        pass
    later = int
    return C


def default():
    def f[T](x=later):
        pass
    later = int
    return f


def annotation():
    def f[T](x: later):
        pass
    value = f.__annotations__
    later = int
    return value


def keyword():
    class C[T](metaclass=later):
        pass
    later = type
    return C


def plain():
    class C(later):
        pass
    later = int
    return C


def nested():
    class C[T]:
        x = later
    later = int
    return C


def method():
    class C[T]:
        def g[U](self, x: later):
            pass
    value = C.g.__annotations__
    later = int
    return value


def bound():
    def f[T: later]():
        pass
    value = f.__type_params__[0].__bound__
    later = int
    return value


def alias():
    type A[T] = later
    value = A.__value__
    later = int
    return value


def plain_alias():
    type A = later
    value = A.__value__
    later = int
    return value


def own():
    def f[T](x: T):
        pass
    return f.__annotations__["x"].__name__


for call in (base, default, annotation, keyword, plain, nested, method, bound, alias, plain_alias, own):
    show(call.__name__, call)


class Outer:
    def __private[T](self):
        pass

    class __Inner[T]:
        pass

    try:
        class __Bad[T](1 / 0):
            pass
    except ZeroDivisionError as error:
        names = []
        link = error.__traceback__
        while link:
            names.append((link.tb_frame.f_code.co_name, getattr(link.tb_frame.f_code, "co_qualname", None)))
            link = link.tb_next
        print(names)
    print(__private.__qualname__, __Inner.__qualname__)
