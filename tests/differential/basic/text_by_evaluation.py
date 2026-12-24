"""Purpose: a text that the build predicts runs as compiled code of its call."""

import collections
import functools

Point = collections.namedtuple("Point", ["x", "y"], defaults=[7])
point = Point(1)
print(point, point.y, Point(y=3, x=2), point._replace(x=9), Point._fields)
print(Point.__new__.__qualname__, Point.__new__.__module__, Point.__new__.__defaults__)
try:
    Point()
except TypeError as error:
    print(type(error).__name__)


def local():
    return collections.namedtuple("Local", "a b c")(*"xyz")


print(local())
print(functools._CacheInfo(1, 2, 3, 4))


@functools.lru_cache(maxsize=2)
def doubled(value):
    return value * 2


print(doubled(1), doubled(1), doubled(2), doubled.cache_info())


def run(source, mapping):
    exec(source, mapping)
    return mapping


# The free names of a text are the names of the mapping, not of this module.
size = len("module")
print(eval("len(p) + size", {"p": "four", "size": 3}))
print(eval("len(p)", {"p": 1, "len": lambda value: ("shadowed", value)}))
print(eval("'a string'", {}), eval(" (1, (2, 3), 'k') ", {}))

made = {"base": 10, "__name__": "made"}
exec(
    '''"doc"
import math as numbers
total = 0
for step in range(4):
    total += base * step
def add(value, extra=(1, 2)):
    global calls
    calls = value
    return value + total + extra[1], numbers.floor(2.5)
class Kind:
    size: int = 3
    def read(self):
        return self.size, __class__.__name__
kept = [item * base for item in range(3)]
''',
    made,
)
print(made["total"], made["__doc__"], made["kept"], made["add"](5), made["calls"])
print(made["Kind"]().read(), made["Kind"].__module__, made["add"].__module__)
print(made["add"].__globals__ is made, "__builtins__" in made, "total" in globals())
print(made["add"].__code__.co_filename, made["add"].__code__.co_name)
print(run("answer = 6 * 7", {})["answer"])

try:
    exec("value = 1\nvalue.missing", {})
except AttributeError as error:
    entry = error.__traceback__.tb_next
    code = entry.tb_frame.f_code
    print(code.co_filename, entry.tb_lineno, code.co_name, entry.tb_next)
try:
    eval("absent", {})
except NameError as error:
    print(error)
