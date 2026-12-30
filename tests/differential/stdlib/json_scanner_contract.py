"""Compare the C scanner of `_json` with Molt's: positions, hooks, errors and limits."""

import json
import sys
from json import decoder, scanner


class Context:
    """The attributes that `make_scanner` reads."""

    strict = True
    object_hook = None
    object_pairs_hook = None
    array_hook = None
    parse_float = float
    parse_int = int
    parse_constant = staticmethod({"NaN": "nan", "Infinity": "inf", "-Infinity": "-inf"}.__getitem__)

    def __init__(self, **changes):
        self.__dict__.update(changes)


def attempt(label, call):
    try:
        result = call()
    except RecursionError:
        # The text belongs to the build of CPython: from 3.14 it measures the C stack.
        print(label, "RecursionError")
    except json.JSONDecodeError as error:
        print(label, type(error).__module__, error.msg, error.pos, error.lineno, error.colno, error.doc == TEXT)
    except StopIteration as error:
        print(label, "StopIteration", error.value)
    except Exception as error:
        print(label, type(error).__name__, error)
    else:
        print(label, repr(result))


def scan(text, index=0, **changes):
    global TEXT
    TEXT = text
    attempt(ascii(text)[:60] + f" {index}", lambda: scanner.make_scanner(Context(**changes))(text, index))


for text in (
    "", " ", "1", "-", "-1", "-0", "01", "1.", "1.5", "1.e1", "1e", "1e+", "1e5", "1E-2", "-1.5e3x", "--1", "+1",
    ".5", "1e999", "-1e999", "123456789012345678901234567890", "t", "tru", "true", "truex", "false", "null", "nul",
    "N", "NaN", "Na", "Infinity", "Infinit", "-Infinity", "-Infinit", "-I", "'a'", '"', '"a', '"a"', '"\\', '"\\x"',
    '"\\u12"', '"\\u12', '"\\ud83d\\ude00"', '"\\ud83d"', '"\\ud83dx"', '"\\ud83d\\u0041"', '"\\u1234', '"\\ud83d', '"\\ud83d\\ude00', '"\\ud83d\\u1234', '["\u2603", "\\u1234', '{"\\u1234',
    '"a\nb"', '"\x00"',
    '"\u2603" ', "[", "[ ", "[]", "[ ]", "[1", "[1 ", "[1,", "[1, ", "[1,]", "[1 , ]", "[,", "[1 2]", "[1.]", "[1e]",
    "[-]", "[1,,2]", "[tru]", "[ 1 , 2 ] ", "{", "{ ", "{}", "{ }", '{"a"', '{"a" ', '{"a":', '{"a": ', '{"a":1',
    '{"a":1 ', '{"a":1,', '{"a":1, ', '{"a":1,}', '{"a":1 , }', "{a:1}", "{1:1}", '{"a" 1}', '{"a":}', '{"a":,}',
    '{"a":1 "b":2}', '{"a":1,"a":2}', '{ "a" : [ 1 , { } ] , "b" : null } x', "[[[", '[{"a":[', "\ufeff1", "\u00a01",
    "\x0b1", "\x0c1", "\uff11", "1\uff11", '["\u2603", 1 2]', '"a\ud800"', '{"\u2603": tru}',
):
    scan(text)

scan('x"a"', 1)
scan("[1, 2]", 1)
scan("\u2603\u2603 1", 3)
scan("12", 1)
scan("1", 1)
scan("1", 5)
scan("1", -1)
scan('"a\nb"', strict=False)
scan('["\t"]', strict=0)
TEXT = None
for bad in (b"1", None, 1):
    attempt(f"text {bad!r}", lambda: scanner.make_scanner(Context())(bad, 0))
attempt("index str", lambda: scanner.make_scanner(Context())("1", "0"))
attempt("index float", lambda: scanner.make_scanner(Context())("1", 0.0))
attempt("index bool", lambda: scanner.make_scanner(Context())("12", True))
attempt("keywords", lambda: scanner.make_scanner(Context())(string="[1]", idx=0))


class Index:
    def __index__(self):
        return 1


attempt("index object", lambda: scanner.make_scanner(Context())("12", Index()))

for name in ("strict", "object_hook", "object_pairs_hook", "parse_float", "parse_int", "parse_constant"):
    names = {
        "strict": True, "object_hook": None, "object_pairs_hook": None, "parse_float": float, "parse_int": int,
        "parse_constant": None, "array_hook": None,
    }
    del names[name]
    attempt("without " + name, lambda: scanner.make_scanner(type("Partial", (), names)()) and "made")
attempt("no context", lambda: scanner.make_scanner())


def record(label, log, result=lambda value: value):
    def hook(value):
        log.append((label, value))
        return result(value)

    return hook


nested = '{"a": [1, 2.5, {"b": NaN}], "a": [], "c": [[-Infinity]], "d": {}}'
log = []
scan(nested, object_hook=record("object", log, len))
print(log)
log = []
scan(nested, object_pairs_hook=record("pairs", log, tuple), object_hook=record("object", log))
print(log)
log = []
scan(nested, parse_int=record("int", log, str), parse_float=record("float", log, str), parse_constant=record("constant", log))
print(log)
if sys.version_info >= (3, 15):
    log = []
    scan(nested, array_hook=record("array", log, tuple), object_hook=record("object", log))
    print(log)
    print(json.loads(nested, array_hook=tuple))


class Failure(Exception):
    pass


def refuse(value):
    raise Failure(value)


for hook in ("object_hook", "object_pairs_hook", "array_hook", "parse_int", "parse_float", "parse_constant"):
    if hook != "array_hook" or sys.version_info >= (3, 15):
        scan('[{"a": [1, 1.5, NaN]}]', **{hook: refuse})
        scan('[{"a": [1, 1.5, NaN]}]', **{hook: 5})


class Number(int):
    pass


print([type(value).__name__ for value in scanner.make_scanner(Context(parse_int=Number))("[1, 2]", 0)[0]])
rows = scanner.make_scanner(Context())('[{"long key": 1}, {"long key": 2}]', 0)[0]
print("one key", next(iter(rows[0])) is next(iter(rows[1])))

for text in ("[" * 200_000, '{"a":' * 200_000):
    TEXT = text
    attempt("deep", lambda: scanner.make_scanner(Context())(text, 0))
print(len(scanner.make_scanner(Context())("[" * 200 + "]" * 200, 0)))
for text in ("[1,]", '{"a":1,}', "[1] x", "", "\ufeff[]", '"\\q"', "[1.]"):
    TEXT = text
    attempt("loads " + ascii(text), lambda: json.loads(text))
print(decoder.JSONDecoder().raw_decode("  [1]  ", 2))
attempt("many digits", lambda: json.loads("1" * 5000))

# `scanstring` takes the position after the first quote, and that can be 0.
for text in ("", 'abc"', "abc", "abc\\", "a\nbc", "\\u12", "\u00e9b", '\u00e9"', "\n", "a\n"):
    TEXT = text
    for index in range(len(text) + 2):
        for strict in (True, False):
            attempt(f"scanstring {ascii(text)} {index} {strict}", lambda: decoder.scanstring(text, index, strict))
