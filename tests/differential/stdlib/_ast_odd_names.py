"""Purpose: `AST` with odd field names, repeated fields and a `__dict__` or `_field_types` of any type."""

import _ast
import _warnings
import copy
import sys

# `warnings` needs `re`. A filter makes each warning an exception.
_warnings.filters.insert(0, ("error", None, DeprecationWarning, None, 0))
VERSION = sys.version_info[:2]


def attempt(label, call):
    try:
        result = call()
    except SystemError:
        # CPython adds the file and the line of its own source.
        print(label, "SystemError")
    except Exception as error:
        print(label, type(error).__name__, ascii(str(error)))
    else:
        print(label, ascii(result))


def shape(fields, types=None, name="Shape", **namespace):
    if types is not None:
        namespace["_field_types"] = types
    return type(name, (_ast.AST,), {"_fields": fields, "_attributes": (), **namespace})


class Types(dict):
    pass


def failing(kind):
    def read(self):
        raise kind("read")

    return property(read)


STATES = {
    "subclass": Types(a=1), "dict": {"a": 1}, "empty": {}, "list": [1], "number": 5, "none": None, "text": "abc",
    "proxy": vars(int),
}
if VERSION >= (3, 15):
    STATES["frozen"] = frozendict(a=1)
for label, state in STATES.items():
    for kind, types in (("optional", {"a": int | None}), ("list", {"a": list[int]})):
        node = shape(("a",), types, __dict__=property(lambda self, state=state: state))()
        if label != "proxy" or VERSION >= (3, 13):
            attempt(f"reduce {label} {kind}", lambda: node.__reduce__()[1:])
        attempt(f"copy {label} {kind}", lambda: type(copy.copy(node)).__name__)
        if VERSION >= (3, 14):
            attempt(f"replace {label} {kind}", lambda: type(node.__replace__()).__name__)
            attempt(f"replace a {label} {kind}", lambda: type(node.__replace__(a=1)).__name__)
            attempt(f"replace b {label} {kind}", lambda: type(node.__replace__(b=1)).__name__)
for kind in (AttributeError, ValueError):
    node = shape(("a",), {"a": int | None}, __dict__=failing(kind))()
    attempt(f"reduce {kind.__name__}", lambda: node.__reduce__()[1:])
    if VERSION >= (3, 14):
        attempt(f"replace {kind.__name__}", lambda: type(node.__replace__(a=1)).__name__)

if VERSION >= (3, 15):
    for types in (frozendict(a=int | None), frozendict(a=list[int]), frozendict()):
        attempt("frozen types", lambda: vars(shape(("a",), types)()))
if VERSION >= (3, 14):
    for types in (5, [1], "x", {}, {"a": int}):
        node = shape(("a",), {"a": int | None})()
        type(node)._field_types = types
        attempt(f"types {types!r}", lambda: type(node.__replace__()).__name__)


class Same(str):
    """Two names that one text shows."""

    __hash__ = str.__hash__

    def __repr__(self):
        return "Q"


class Lone(str):
    """A name that shows a lone surrogate."""

    __hash__ = str.__hash__

    def __repr__(self):
        return "\ud800"


NAMES = [(Same("a"), Same("b")), ("b", "a", "a"), ("\ud800", "x"), ("\ud800",), (Lone("a"),), ("a", [1]), ("a", "a")]
if VERSION < (3, 15):
    # CPython 3.15 can crash here.
    NAMES += [(1, True, 1.0), (b"k",)]
for fields in NAMES:
    label = ascii(fields)
    hashed = [name for name in fields if not isinstance(name, list)]
    required = shape(fields, dict.fromkeys(hashed, int))
    optional = shape(fields, dict.fromkeys(hashed, int | None))
    # CPython warns for the absent fields in the order of a set.
    if len(set(hashed)) == 1 or VERSION >= (3, 15) or VERSION == (3, 12):
        attempt(f"init {label}", lambda: vars(required()))
    if len(set(hashed)) == 1 or VERSION == (3, 12):
        attempt(f"init no types {label}", lambda: vars(shape(fields, {})()))
    attempt(f"optional {label}", lambda: vars(optional()))
    attempt(f"twice {label}", lambda: vars(optional(1, **{hashed[0]: 2})) if isinstance(hashed[0], str) else None)
    attempt(f"unknown {label}", lambda: vars(optional(z=1)))
    if VERSION >= (3, 14):

        def replaced():
            node = optional()
            optional._field_types = required._field_types
            return vars(node.__replace__())

        attempt(f"replace {label}", replaced)
attempt("unknown text", lambda: vars(shape(())(**{Lone("z"): 1})))
if VERSION >= (3, 14):
    attempt("replace unknown text", lambda: vars(shape(())().__replace__(**{Lone("z"): 1})))

if VERSION >= (3, 15):
    # CPython counts a set of names and then lists `_fields`.
    for fields in ("abc", "abca", "abcabc", "aab", "aa", "aaaa", "abcd", "abcda", "aba", "abab"):
        attempt(fields, lambda: vars(shape(fields, dict.fromkeys(fields, int))()))
    attempt("one default", lambda: vars(shape("aba", {"a": list[int], "b": int})()))
for fields, values, keywords in (
    ("aa", (1,), {}), ("aa", (1, 2), {}), ("aba", (1,), {"b": 2}), ("aba", (1, 2, 3), {}), ("aa", (1,), {"a": 2}),
    ("aba", (), {"b": 1, "a": 2}), (["a", "b"], (1,), {"b": 3}),
):
    attempt(f"{fields} {values} {keywords}", lambda: vars(shape(fields, dict.fromkeys(fields, int))(*values, **keywords)))

for name in ("A.b", "A.b.c", "A.", ".b", "x"):
    named = shape(("a",), {"a": int | None}, name=name)
    attempt(f"{name} many", lambda: named(1, 2))
    attempt(f"{name} twice", lambda: named(1, a=2))
    attempt(f"{name} unknown", lambda: vars(named(z=2)))
    if VERSION >= (3, 14):
        attempt(f"{name} replace", lambda: named().__replace__(z=1))
