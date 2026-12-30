"""Purpose: a generic class, function and alias run in the frame of their type parameter scope."""

import sys

writes_reach_the_scope = sys.version_info >= (3, 13)


def chain(depth):
    frame = sys._getframe(depth)
    names = []
    while frame is not None:
        names.append((frame.f_code.co_name, frame.f_lineno))
        if frame.f_code.co_name == "<module>":
            break  # What runs this program is not its own.
        frame = frame.f_back
    return names


def entries(error):
    link = error.__traceback__
    while link is not None:
        yield link.tb_frame.f_code.co_name, link.tb_lineno
        link = link.tb_next


def look(tag, value=None):
    frame = sys._getframe(1)
    code = frame.f_code
    print(tag, chain(2))
    print("  code", code.co_name, code.co_qualname, code.co_firstlineno, code.co_flags & 19)
    print("  arguments", code.co_argcount, code.co_posonlyargcount, code.co_kwonlyargcount)
    print("  local", code.co_varnames)
    print("  cell", code.co_cellvars)
    print("  free", code.co_freevars)
    print("  names", code.co_names)
    print("  bound", sorted(frame.f_locals))
    print("  globals", frame.f_globals is globals())
    return value


def mark(tag):
    print(tag, chain(2))


class Meta(type):
    def __prepare__(name, bases, **keywords):
        print("prepare", name, sorted(keywords), chain(1))
        return {}

    def __new__(cls, name, bases, namespace, **keywords):
        print("new", name, chain(1))
        return super().__new__(cls, name, bases, namespace)

    def __init__(self, name, bases, namespace, **keywords):
        super().__init__(name, bases, namespace)


class Base:
    pass


def decorate(tag, *defaults):
    print("decorate", tag, chain(1))

    def apply(value):
        print("apply", tag, chain(1))
        return value

    return apply


@decorate("class")
@decorate("class again")
class Decorated[T, B, A: B](
    look("base", Base),
    metaclass=look("keyword", Meta),
    extra=look("extra"),
):
    mark("suite")
    seen = T

    def method[__P](self, value: look("method annotation") = mark("method default"), *, key=1):
        return __P

    class Inner[Q](look("inner base", Base)):
        pass


def outer(x, y=2):
    class Local[T](
        look("local base", Base),
        metaclass=Meta,
        tag=[look("comprehension", w) for w in (x,)],
    ):
        def __init_subclass__(cls, **keywords):
            print("subclass", sorted(keywords), chain(1))

        held = y, T

    class Child[U](Local[U]):
        pass

    def local[T](a: look("local annotation"), b=y) -> T:
        return T, x

    type Alias[T] = tuple[T, x]
    return Local, Child, local, Alias


for made in outer(1):
    print(made.__name__, made.__type_params__)


def steps():
    class Stepped[T](look("generator base", Base)):
        pass

    yield Stepped
    raise LookupError("after")


walk = steps()
print(next(walk).__name__)
try:
    next(walk)
except LookupError as error:
    print([name for name, _ in entries(error)])


# The scope's names are the locals of that frame, for the builtins as well.
class Names[T, U: T](print(sorted(locals()), sorted(vars()), dir()) or Base):
    pass


# A frame that is kept outlives its scope.
def keep(value):
    global kept
    kept = sys._getframe(1)
    return value


class Kept[T, U: T](keep(Base)):
    pass


print("kept", kept.f_code.co_name, sorted(kept.f_locals), kept.f_locals["T"], kept.f_locals["U"])
print("kept", kept.f_locals[".type_params"] == Kept.__type_params__, kept.f_back is None)


# From 3.13 a write through f_locals reaches the scope's own variables.
def write(name, new, value):
    sys._getframe(1).f_locals[name] = new
    return value


class Written[T, U](write("T", int, Base), tag=print("read", T, U), metaclass=Meta):
    captured = U


print("captured", Written.captured)


class WrittenCell[T, U: T](write("T", int, Base)):
    captured = T


print("cell", WrittenCell.captured)


class Extra:
    pass


class WrittenBase[T](write(".generic_base", Extra, Base)):
    pass


class WrittenTuple[T](write(".type_params", (1,), Base)):
    pass


print("implicit", (Extra in WrittenBase.__mro__) == writes_reach_the_scope)
print("implicit", (WrittenTuple.__type_params__ == (1,)) == writes_reach_the_scope)


def report(tag, make):
    try:
        make()
    except Exception as error:
        print(tag, type(error).__name__)
        for name, line in entries(error):
            print("  ", name, line)
        print("  below", chain(1))


def fail(*arguments, **keywords):
    raise ValueError("no")


class Refuse(type):
    def __new__(cls, *arguments, **keywords):
        raise TypeError("refused")


def failing_base():
    @decorate("fails")
    class Fails[T](
        Base,
        fail(),
    ):
        pass


def failing_metaclass():
    class Fails[T](metaclass=Refuse):
        pass


def failing_body():
    class Fails[T]:
        class Nested[U]:
            fail()


def failing_decorator():
    @fail
    class Fails[T]:
        pass


def failing_default():
    def fails[T](a=fail()):
        pass


def failing_annotation():
    def fails[T](a: fail()):
        pass


for make in (
    failing_base,
    failing_metaclass,
    failing_body,
    failing_decorator,
    failing_default,
    failing_annotation,
):
    report(make.__name__, make)


def handled():
    try:

        class Fails[T](fail()):
            pass

    except ValueError:
        return chain(1)
    finally:
        print("finally", chain(1))


print("handled", handled())


# CO_NESTED: code whose scope lies in a function-like scope.
def plain():
    class Holder:
        def method(self):
            return sys._getframe().f_code

        body = sys._getframe().f_code

    return Holder, (lambda: 0), (0 for _ in ())


class Flat:
    def method(self):
        pass


class Generic[T]:
    def method(self):
        pass


type Lazy = int
type Bound[T: int] = T

holder, function, generator = plain()
for tag, code in [
    ("plain", plain.__code__),
    ("method", Flat.method.__code__),
    ("generic method", Generic.method.__code__),
    ("inner method", holder.method.__code__),
    ("inner body", holder.body),
    ("lambda", function.__code__),
    ("generator", generator.gi_code),
    ("module lambda", (lambda: 0).__code__),
    ("comprehension lambda", [lambda: 0 for _ in (0,)][0].__code__),
]:
    print("nested", tag, code.co_flags & 16)
if sys.version_info >= (3, 14):
    print("nested alias", Lazy.evaluate_value.__code__.co_flags & 16)
    print("nested generic alias", Bound.evaluate_value.__code__.co_flags & 16)
