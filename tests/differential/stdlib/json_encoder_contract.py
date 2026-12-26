"""Compare the C encoder of `_json` with Molt's: values, keys, hooks, errors and limits."""

import collections
import enum
import json
from json import encoder


def attempt(label, call):
    try:
        result = call()
    except BaseException as error:
        notes = getattr(error, "__notes__", None)
        text = str(error)
        if isinstance(error, RecursionError):
            # The depth belongs to the build of CPython, and with it the number of
            # notes and an error raised while a note is written.
            print(label, "RecursionError")
            return
        print(label, type(error).__name__, text, notes, type(error.__cause__).__name__, type(error.__context__).__name__)
    else:
        print(label, ascii(result))


class Whole(int):
    def __repr__(self):
        return "whole"

    __str__ = __repr__


class Real(float):
    def __repr__(self):
        return "real"


class Text(str):
    def __str__(self):
        return "other"


class Row(list):
    def __iter__(self):
        return iter([7, 8])


class Pair(tuple):
    pass


class Map(dict):
    def items(self):
        return [("x", 1), ("y", [2])]


class Fake(dict):
    def items(self):
        return self.answer


class Colour(enum.IntEnum):
    RED = 1


class Named(enum.StrEnum):
    A = "a"


NAN, INF = float("nan"), float("inf")
Point = collections.namedtuple("Point", "x y")
VALUES = {
    "none": None, "true": True, "false": False, "zero": 0, "negative": -5, "big": 10**30, "float": 1.5, "whole float": 1.0,
    "small": 1e-7, "large": 1e16, "minus zero": -0.0, "nan": NAN, "inf": INF, "-inf": -INF, "whole": Whole(4), "real": Real(2.5),
    "text": "a\"\\\b\f\n\r\t\x00\x1f\x7f/", "unicode": "\u00e9\u2028\U0001f600\ud83d", "sub text": Text("sub"), "enum": Colour.RED,
    "str enum": Named.A, "empty list": [], "empty tuple": (), "empty dict": {}, "list": [1, [2, [3, []]], {}], "tuple": (1, (2,)),
    "row": Row([1]), "empty row": Row(), "pair": Pair((1, 2)), "point": Point(1, 2), "dict": {"b": 1, "a": {"c": [1, {"d": 2}]}},
    "map": Map(z=1), "empty map": Map(), "ordered": collections.OrderedDict([("b", 1), ("a", 2)]), "counter": collections.Counter("aab"),
    "keys": {1: 1, 2.5: 2, True: 3, None: 4, False: 5, "s": 6, 10**20: 7, NAN: 8, INF: 9},
    "whole key": {Whole(4): 1}, "real key": {Real(2.5): 1}, "enum key": {Colour.RED: 1, Named.A: 2}, "text key": {Text("k"): 1},
    "same keys": {"1": 1, 1: 2}, "set": {1}, "object": object, "bytes": b"x", "complex": 1j, "tuple key": {(1, 2): 3},
    "bytes key": {b"k": 1, "ok": 2}, "nested bad": {"a": [1, {"b": (2, {3})}]}, "range": range(2), "proxy": type("P", (), {}).__dict__,
}

for name, value in VALUES.items():
    plain = name not in ("set", "object", "bytes", "proxy", "range", "nested bad")
    for options in (
        {}, {"ensure_ascii": False}, {"indent": 2}, {"indent": "\t"}, {"indent": 0}, {"separators": ("; ", " = ")}, {"allow_nan": False},
        {"check_circular": False}, {"skipkeys": True}, {"skipkeys": True, "indent": 1}, {"default": lambda value: ["d", type(value).__name__]},
        {"sort_keys": True},
    ):
        if plain or options.keys() <= {"indent", "default", "check_circular"}:
            attempt(f"{name} {sorted(options)}", lambda: json.dumps(value, **options))

attempt("sort", lambda: json.dumps({"b": 1, "a": 2, "\U0001f600": 3, "\uffff": 4, "": 5}, sort_keys=True))
attempt("sort numbers", lambda: json.dumps({3: 1, 1.5: 2, 2: 3}, sort_keys=True))
attempt("sort map", lambda: json.dumps(Map(z=1), sort_keys=True))
attempt("sort skip", lambda: json.dumps({(1,): 1, (0,): 2}, sort_keys=True, skipkeys=True))
attempt("indent negative", lambda: json.dumps([1, {"a": 2}], indent=-1))
attempt("indent true", lambda: json.dumps([1, {"a": 2}], indent=True))
attempt("indent float", lambda: json.dumps([1], indent=1.5))
attempt("indent surrogate", lambda: json.dumps([1, [2]], indent="\ud800"))
attempt("separators", lambda: json.dumps({"a": [1, 2]}, separators=("\ud800", "\u2603")))
attempt("separators number", lambda: json.dumps({"a": [1, 2]}, separators=(1, 2)))
attempt("separators bytes", lambda: json.dumps([1], separators=(b",", b":")))

for answer in ([("a", 1)], (("a", 1),), [["a", 1]], [("a",)], [("a", 1, 2)], 5, None, iter([("a", 1)]), "ab", [], {"ab": 1}):
    fake = Fake(filled=1)
    fake.answer = answer
    for sort in (False, True):
        fake.answer = iter([("a", 1)]) if hasattr(answer, "__next__") else answer
        attempt(f"items {type(answer).__name__} {str(answer)[:16] if not hasattr(answer, '__next__') else ''} {sort}", lambda: json.dumps(fake, sort_keys=sort))

circle = [1]
circle.append({"again": circle})
attempt("circle", lambda: json.dumps(circle))
attempt("circle open", lambda: json.dumps(circle, check_circular=False))
attempt("circle default", lambda: json.dumps(object(), default=lambda value: value))
attempt("circle default list", lambda: json.dumps(object(), default=lambda value: [value]))
shared = [1]
attempt("shared", lambda: json.dumps([shared, shared, {"a": shared, "b": shared}]))


class Failure(Exception):
    pass


def refuse(value):
    raise Failure("refused")


attempt("default fails", lambda: json.dumps({"k": [0, {1}]}, default=refuse))
attempt("default number", lambda: json.dumps([{1}], default=5))
attempt("default chain", lambda: json.dumps([{1}], default=lambda value: tuple(value) if isinstance(value, set) else value))


class Broken(dict):
    def items(self):
        raise Failure("items")


class BrokenRow(list):
    def __iter__(self):
        raise Failure("iter")


attempt("items fail", lambda: json.dumps([Broken(a=1)]))
attempt("iter fails", lambda: json.dumps({"a": BrokenRow([1])}))


class Shrink:
    pass


def shrink(value):
    del rows[1:]
    return "gone"


rows = [Shrink(), 1, 2]
attempt("list changes", lambda: json.dumps(rows, default=shrink))
table = {"a": Shrink(), "b": 2}


def grow(value):
    table["c"] = 3
    return "more"


attempt("dict changes", lambda: json.dumps(table, default=grow))
deep = []
for _ in range(200):
    deep = [deep]
print(len(json.dumps(deep)), len(json.dumps(deep, indent=1)))
for _ in range(200_000):
    deep = [deep]
attempt("deep", lambda: json.dumps(deep))
attempt("deep open", lambda: json.dumps(deep, check_circular=False))
while deep:
    deep = deep.pop()

loop = []
loop.append(loop)
attempt("loop open", lambda: json.dumps(loop, check_circular=False))


class Order:
    def __init__(self, name):
        self.name = name

    def __lt__(self, other):
        raise Failure("compare")


attempt("sort mixed", lambda: json.dumps({"o": {1: 1, "a": 2}}, sort_keys=True))
attempt("sort mixed skip", lambda: json.dumps([{1: 1, (2,): 2}], sort_keys=True, skipkeys=True))
attempt("sort fails", lambda: json.dumps([{Order(1): 1, Order(2): 2}], sort_keys=True, skipkeys=True))
attempt("nan subclass", lambda: json.dumps([Real("nan")], allow_nan=False))
attempt("nan subclass name", lambda: json.dumps({Real("inf"): 1}, allow_nan=False))


class Change:
    pass


def change(target, edit):
    def default(value):
        edit(target)
        return "changed"

    return default


for label, target, edit in (
    ("list grows", [Change(), 1], lambda rows: rows.append(2) if len(rows) < 4 else None),
    ("list clears", [1, Change(), 2], list.clear),
    ("list replaces", [Change(), 1], lambda rows: rows.__setitem__(1, [5])),
    ("dict value", {"a": Change(), "b": 1}, lambda table: table.update(b=[5])),
    ("dict clears", {"a": Change(), "b": 1}, dict.clear),
    ("dict drops", {"a": Change(), "b": 1, "c": 2}, lambda table: table.pop("b")),
):
    attempt(label, lambda: json.dumps(target, default=change(target, edit), indent=1))
target = {"b": Change(), "a": 1}
attempt("sorted dict changes", lambda: json.dumps(target, default=change(target, dict.clear), sort_keys=True))
target = Map(filled=1)
attempt("map items", lambda: json.dumps([target, {"m": target}], indent=1))

make = encoder.c_make_encoder
base = encoder.encode_basestring_ascii


def parts(*arguments, level=0, value=None):
    result = make(*arguments)(value, level)
    return type(result).__name__, "".join(result)


SAMPLE = {"a": [1, {"b": "\u2603"}], "c": 1.5}
attempt("make", lambda: parts(None, None, base, None, ":", ",", False, False, True, value=SAMPLE))
attempt("make level", lambda: parts(None, None, base, "  ", ":", ",", False, False, True, value=SAMPLE, level=2))
attempt("make encoder", lambda: parts({}, None, lambda text: f"<{text}>", None, ":", ",", False, False, True, value=SAMPLE))
attempt("make encoder bytes", lambda: parts({}, None, lambda text: b"x", None, ":", ",", False, False, True, value=SAMPLE))


def picky(bad):
    def quote(text):
        if text == bad:
            raise Failure(text)
        return base(text)

    return quote


for bad in ("name", "value", "1"):
    sample = [{"name": [0, "value"], 1: 2}]
    attempt(f"make encoder fails {bad}", lambda: parts({}, None, picky(bad), None, ":", ",", False, False, True, value=sample))
attempt("make encoder number", lambda: parts({}, None, 5, None, ":", ",", False, False, True, value=SAMPLE))
for indent in (5, 1.5, b"x", ["x"]):
    for value in (1, [], {}, [1], {"a": 1}, [Broken(a=1)], {(1,): 2}):
        used = {}
        attempt(f"make indent {indent} {value}", lambda: parts(used, None, base, indent, ":", ",", False, True, True, value=value))
        print(len(used))
for indent in (5, 1.5, None):
    for level in (-1, 1):
        attempt(f"make indent {indent} level {level}", lambda: parts({}, None, base, indent, ":", ",", False, True, True, value=1, level=level))
for level in (-1, True, 2**70, 1.0, None):
    attempt(f"call level {level}", lambda: parts(None, None, base, "--", ":", ",", False, False, True, value=SAMPLE, level=level))
attempt("call level text", lambda: make(None, None, base, None, ":", ",", False, False, True)(1, "x"))
attempt("call keywords", lambda: make(None, None, base, None, ":", ",", False, False, True)(obj=[1], _current_indent_level=0))
markers = {}
attempt("markers used", lambda: parts(markers, lambda value: len(markers), base, None, ":", ",", False, False, True, value=[[{1}]]))
print(markers)
markers = {}
attempt("markers left", lambda: parts(markers, refuse, base, None, ":", ",", False, False, True, value=[[{1}]]))
print(len(markers))
for function in (encoder.c_encode_basestring, encoder.c_encode_basestring_ascii):
    for value in ("", "a\"\\\b\f\n\r\t\x00\x1f\x7f/\u00e9\u2028\U0001f600\ud83d\ude00\ud83d", Text("sub"), None, 5, b"x"):
        attempt(f"{function.__name__} {ascii(value)[:12]}", lambda: function(value))
print(list(json.JSONEncoder(indent=1).iterencode({"a": [1, 2]})), json.JSONEncoder(sort_keys=True).encode({"b": 1, "a": 1}))
