"""Template strings are values of native types (HF-1552).

The program does not import string.templatelib: the types come from a value, as
the library itself takes them, and only `Template.__reduce__` reads the library.
"""
# MOLT_META: min_py=3.14

import copy
import operator
import pickle
import sys

Template = type(t"")
Interpolation = type(t"{0}".interpolations[0])
Iterator = type(iter(t""))


def show(label, call):
    try:
        result = call()
    except BaseException as error:
        result = (type(error).__name__, str(error))
    print(label, result)


class Text(str):
    def __eq__(self, other):
        print("compared", other)
        return True

    __hash__ = str.__hash__

    def __add__(self, other):
        return "overridden"


# The types.
for cls in (Template, Interpolation, Iterator):
    print(cls, cls.__bases__, cls.__doc__, cls.__flags__ >> 10 & 1, cls.__flags__ >> 14 & 1)
    print({name: type(vars(cls)[name]).__name__ for name in sorted(vars(cls))})
print([vars(Template)[name].__doc__ for name in ("strings", "interpolations", "values")])
print([vars(Interpolation)[name].__doc__ for name in Interpolation.__match_args__])
print([vars(cls)[name].__doc__ for cls in (Template, Interpolation) for name in ("__reduce__", "__class_getitem__")])
print(Template.__class_getitem__.__doc__, t"".__reduce__.__doc__, Template.__reduce__.__name__)
show("subclass", lambda: type("S", (Template,), {}))
show("subclass", lambda: type("S", (Interpolation,), {}))
show("generic", lambda: (Template[int], Interpolation[int, str]))
show("instance", lambda: Iterator())

# The values.
x = 3
t = t"a{x!r:>{x}}b{x}"
i = t.interpolations[0]
print(t, t.strings, t.values, list(t))
print(i.value, i.expression, i.conversion, i.format_spec)
print(t.strings is t.strings, t.values is t.values)
print(t"", t"q".values, t"{x}{x}", t"{x=}", t"{x = !s}", t"{x=:>5}", t"{x:}", rt"\n{x}")
print([part.expression for part in t"{ x }{x  !r}{ x+1 :d}{(lambda y: y)(x)}".interpolations])
print(t"l{{{x}}}" t"" t"m{x}" t"n", t"{t"{x}"}")
print(list(t"{x}{x}"), list(t""), [type(part).__name__ for part in iter(iter(t))])
parts = iter(t"a")
print(next(parts), next(parts, None), next(parts, None))


def add(left, right=2):
    return left + right


# The template is the only holder of each of these values.
def only_in_a_template():
    def called(value):
        return add(value)

    class Held:
        def method(self):
            return "method"

    return t"{called}{Held}{(lambda: "lambda")}"


called, held, function = only_in_a_template().values
print(called(1), held().method(), function())


# The order of evaluation, and a value that raises.
log = []


def note(name, value=1):
    log.append(name)
    return value


class Formatted:
    def __format__(self, spec):
        log.append(("format", spec))
        return Text("w")

    def __repr__(self):
        log.append("repr")
        return "r"


def stop():
    raise KeyError("stop")


made = t"{note('a')}{note('b', Formatted())!r:{note('c', Formatted()):>1}{note('d', Formatted())!r}}{note('e')}"
print(log, made.strings, [part.format_spec for part in made.interpolations])
print([type(part.format_spec).__name__ for part in t"{x:{Formatted()}}{x:{Formatted()}y}".interpolations])
for case in (
    lambda: t"{note('a')}{stop()}{note('z')}",
    lambda: t"{note('a'):{stop()}}{note('z')}",
):
    log.clear()
    show("raises", case)
    print(log)


def generator():
    yield t"{(yield 1)}{(yield 2):{(yield 3)}}"


steps = generator()
print(next(steps), steps.send("a"), steps.send("b"), steps.send("c"))

# Construction.
show("parts", lambda: Template("a", "b", i, i, "c"))
show("parts", lambda: (Template(), Template(i)))
show("strings", lambda: [type(part) for part in Template(Text("a")).strings])
show("strings", lambda: [type(part) for part in Template(Text("a"), "").strings])
show("strings", lambda: Template(Text("a"), "b").strings)
show("wrong", lambda: Template("a", i, b""))
show("wrong", lambda: Template(sys.implementation))
show("wrong", lambda: Template(None))
show("keyword", lambda: Template(1, x=1))
show("default", lambda: Interpolation(1))
show("fields", lambda: Interpolation(format_spec="f", conversion="s", expression="e", value=1))
show("kept", lambda: type(Interpolation(1, "e", Text("r")).conversion))
for conversion in ("", "rr", "R", Text("zz"), "r\0", "\ud800", b"r", 1.5, sys.implementation):
    show("conversion", lambda: Interpolation(1, "e", conversion))
show("missing", lambda: Interpolation())
show("order", lambda: Interpolation(1, 2, "q", 5))
show("order", lambda: Interpolation(1, "e", "q", 5))
show("spec", lambda: Interpolation(1, "e", None, None))
show("many", lambda: Interpolation(1, "e", None, "", 5))
show("twice", lambda: Interpolation(1, value=2))
show("unknown", lambda: Interpolation(1, other=2))

# Concatenation.


class Right:
    def __radd__(self, left):
        return "reflected"


show("add", lambda: t + t)
show("add", lambda: (t"" + t"", t"{x}" + t"{x}", Template(Text("a")) + t"b"))
show("add", lambda: operator.concat(t"a", t"b"))
show("add", lambda: t + Right())
for other in ("x", None, i, [], sys.implementation):
    show("add", lambda: t + other)
show("add", lambda: t.__add__("x"))
show("reversed", lambda: "x" + t)
show("reversed", lambda: 1 + t)
joined = kept = t"a"
joined += t"b"
print(joined, kept)

# Protocols that the types do not have.
show("equal", lambda: (t == t, t == t"a{x!r:>{x}}b{x}", hash(t) == hash(t)))
show("length", lambda: len(t))
show("index", lambda: t[0])
show("read only", lambda: setattr(t, "strings", 1))
show("read only", lambda: setattr(i, "value", 1))
show("read only", lambda: delattr(i, "value"))

# Patterns.
match t"a{x!s:d}":
    case Template(strings=strings, interpolations=(Interpolation(value, text, "s", spec),)):
        print(strings, value, text, spec)
show("no positions", lambda: Template.__match_args__)

# Reduction. The library appears only here.
rebuild, state = t.__reduce__()
print(rebuild.__module__, rebuild.__name__, state, rebuild(*state))
print(i.__reduce__())
print(copy.copy(t), copy.deepcopy(i))
print([pickle.loads(pickle.dumps(t, protocol)) for protocol in range(6)][-1])
library = sys.modules["string.templatelib"]
print(library.Template is Template, library.Interpolation is Interpolation)

# A container can hold a template that holds the container.
cycle = []
cycle.append(t"{cycle}")
print(cycle)
