"""Compare the str methods that build a new text: lone surrogates, tables, fills, widths and errors."""

import sys


class Upper(str):
    pass


class Table:
    def __init__(self, result):
        self.result = result

    def __getitem__(self, code):
        if isinstance(self.result, BaseException):
            raise self.result
        return self.result


class Index:
    def __index__(self):
        return 65


class Fancy(dict):
    def __getitem__(self, key):
        return "f" if key == 97 else dict.__getitem__(self, key)

    def __missing__(self, key):
        return "?"


def attempt(label, call):
    try:
        result = call()
    except BaseException as error:
        print(label, type(error).__name__, error)
    else:
        print(label, type(result).__name__, ascii(result))


HIGH, LOW, PAIR = "\ud83d", "\ude00", "\U0001f600"
TEXTS = ("", "abc", HIGH, LOW, HIGH + LOW, PAIR, "a" + HIGH + "\tb", "\u2603" + LOW + "a", Upper("abc"))

for text in TEXTS:
    name = ascii(text)
    attempt(f"identity {name}", lambda: text.translate({}))
    attempt(f"delete {name}", lambda: text.translate({97: None, 0xD83D: None}))
    attempt(f"to high {name}", lambda: text.translate({97: 0xD83D, 98: HIGH, 0xDE00: "low"}))
    attempt(f"long {name}", lambda: text.translate({97: "xyz" + LOW, 0x1F600: ""}))
    attempt(f"tabs {name}", lambda: text.expandtabs(4))
    attempt(f"tabs 0 {name}", lambda: text.expandtabs(0))
    attempt(f"tabs -1 {name}", lambda: text.expandtabs(-1))

for value in (0, 65, 0xD800, 0x10FFFF, 0x110000, -1, 2**70, -(2**70), True, False, 1.0, b"x", [], (), "s", "", None, Index(), Upper("u")):
    label = "Index" if isinstance(value, Index) else ascii(value)
    attempt(f"value {label}", lambda: "abc".translate({97: value}))
    attempt(f"object value {label}", lambda: "ab".translate(Table(value)))
for error in (LookupError("a"), KeyError("b"), IndexError("c"), ValueError("d")):
    attempt(f"table raises {type(error).__name__}", lambda: "ab".translate(Table(error)))
for table in (None, 5, "xyz", [None, "x"], ("a",), b"abc", bytearray(200), range(200), Fancy({98: "g"})):
    attempt(f"table {ascii(table)[:30]}", lambda: "\x00ab".translate(table))
attempt("no table", lambda: "a".translate())
attempt("two tables", lambda: "a".translate({}, {}))
attempt("result type", lambda: Upper("abc").translate({}))
attempt("result type 2", lambda: Upper("abc").expandtabs())

for arguments in (
    ({"a": 1, HIGH: 2, 98: "c", PAIR: None},), ({"ab": 1},), ({"": 1},), ({1.5: 1},), ({None: 1},), ({True: 1},), ({2**70: 1},),
    ({-1: "x"},), ({b"a": 1},), ({Upper("a"): 1},), ([("a", 1)],), ("ab",), (None,), (5,), (Fancy({"a": 1}),),
    (HIGH + "a", LOW + "b"), ("ab", "c"), ("ab", "cd", HIGH + "a"), ("aa", "bc"), ("", ""), ("a", 5), (5, "a"), (5, 6), ("a", "b", 5),
    ("a", "b", None), ({}, "b"), ({"a": 1}, "b", "c"), ("", "", "zz"), (Upper("a"), Upper("b"), Upper("c")), (b"a", b"b"), ("a", "b", b"c"),
    (), ("a", "b", "c", "d"),
):
    attempt(f"maketrans {ascii(arguments)[:60]}", lambda: str.maketrans(*arguments))
if sys.version_info >= (3, 15):
    class Frozen(frozendict):
        pass

    for table in (frozendict({"a": 1, HIGH: 2, 98: "c"}), frozendict({"ab": 1}), frozendict({1.5: 1}), Frozen(a=1)):
        attempt(f"maketrans {type(table).__name__} {len(table)}", lambda: str.maketrans(table))
for size in (3, True, 1.5, "3", None, 2**40, -(2**40), Index()):
    label = "Index" if isinstance(size, Index) else ascii(size)
    attempt(f"tabsize {label}", lambda: "a\tb".expandtabs(size) if not isinstance(size, int) or size < 10 else "".expandtabs(size))
attempt("tabsize name", lambda: "a\tb\n\tc\r\td".expandtabs(tabsize=2))

for text in TEXTS + ("+5", "-" + HIGH, "5"):
    name = ascii(text)
    for width in (-1, 0, 1, 4, 5):
        attempt(f"zfill {width} {name}", lambda: text.zfill(width))
        for method in ("center", "ljust", "rjust"):
            attempt(f"{method} {width} {name}", lambda: (getattr(text, method)(width), getattr(text, method)(width, HIGH)))
    attempt(f"prefix {name}", lambda: (text.removeprefix(HIGH), text.removeprefix("a"), text.removeprefix(""), text.removeprefix(text)))
    attempt(f"suffix {name}", lambda: (text.removesuffix(LOW), text.removesuffix("a"), text.removesuffix(""), text.removesuffix(text)))
for method in ("zfill", "center", "ljust", "rjust", "expandtabs"):
    for width in (True, 1.5, "3", None, 2**63, -(2**63), 2**100):
        attempt(f"{method} width {ascii(width)}", lambda: getattr("ab", method)(width))
    if method != "expandtabs":
        attempt(f"{method} large", lambda: getattr("ab", method)(2**63 - 1))
for method in ("center", "ljust", "rjust"):
    for fill in ("", "ab", None, 5, b"x", LOW, PAIR, HIGH + LOW, Upper("u")):
        attempt(f"{method} fill {ascii(fill)}", lambda: getattr("ab", method)(5, fill))
    attempt(f"{method} order", lambda: getattr("ab", method)("w", 5))
for method in ("removeprefix", "removesuffix"):
    for affix in (None, 5, b"a", ("a",), Upper("ab")):
        attempt(f"{method} {ascii(affix)}", lambda: getattr("abab", method)(affix))
for text in ("", "a\nb", "\n", "a\r\nb\rc", HIGH + "\n" + LOW, HIGH + "\x85" + LOW + "\u2028x\u2029", "a\x0bb\x0cc\x1cd\x1de\x1ef\x1fg", Upper("a\nb"), "\r\n\r\n", "\n\r"):
    attempt(f"splitlines {ascii(text)}", lambda: (text.splitlines(), text.splitlines(True), text.splitlines(keepends=0)))
