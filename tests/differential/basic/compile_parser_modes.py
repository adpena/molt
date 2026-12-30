"""Purpose: differential coverage for compile() parser-backed mode validation."""


def _ok(label: str, source: str, mode: str) -> None:
    code = compile(source, "<compile-parser-modes>", mode)
    print(label, type(code).__name__, code.co_name)


def _syntax_error(label: str, source: str, mode: str) -> None:
    try:
        compile(source, "<compile-parser-modes>", mode)
        print(label, "missed")
    except SyntaxError as exc:
        print(label, type(exc).__name__)


def main() -> None:
    _ok("ok-exec", "x = 1\ny = x + 2\n", "exec")
    _ok("ok-eval", "1 + 2", "eval")
    _ok("ok-single", "x = 1", "single")

    for label, source in {
        "bytes": b"1",
        "bytearray": bytearray(b"1"),
        "view": memoryview(b"1"),
        "mark": b"\xef\xbb\xbf1",
        "cookie": b"# coding: latin-1\n'\xe9'",
        "lines": b"1\r\n2\r\n",
        "empty": b"",
    }.items():
        _ok(label, source, "exec")
    _syntax_error("bad-bytes", b"'\xe9'", "exec")
    _syntax_error("bad-cookie", b"# coding: nope\n1", "exec")
    _syntax_error("bad-mark", b"\xef\xbb\xbf# coding: latin-1\n1", "exec")
    for source in ("1\0", b"1\0", b"'\xe9'\0", b"# coding: nope\n1\0", 1, None, "'\ud800'", memoryview(b"1x1x")[::2]):
        for mode in ("exec", "wrong"):
            try:
                compile(source, "<compile-parser-modes>", mode)
            except (SyntaxError, TypeError, ValueError) as exc:
                print("source", type(exc).__name__, exc)

    _syntax_error("bad-parse", "def f(:\n    pass\n", "exec")
    _syntax_error("bad-indent", "if True:\npass\n", "exec")


if __name__ == "__main__":
    main()


import builtins
import sys

print(
    "compile-named",
    compile(
        source="1 + 2",
        filename="named",
        mode="eval",
        flags=0,
        dont_inherit=False,
        optimize=0,
    ).co_name,
)
selected = builtins.compile
print(
    "compile-indirect",
    selected(**{"source": "3", "filename": "indirect", "mode": "eval"}).co_name,
)
print("compile-positional", selected("4", "positional", "eval", 0, False, 0).co_name)
for args, kwargs in [
    (("1", "x", "eval"), {"source": "2"}),
    (("1", "x", "eval"), {"bad": 1}),
]:
    try:
        selected(*args, **kwargs)
    except TypeError:
        print("compile-refusal", True)
    else:
        print("compile-refusal", False)

# 3.15 added the keyword `module`; each earlier version refuses it.
print("compile-signature", builtins.compile.__text_signature__)
for kwargs in [
    {"_feature_version": -1},
    {"module": "pkg.leaf"},
    {"module": None},
    {"module": 1},
    {"modul": "pkg.leaf"},
    {None: "pkg.leaf"},
]:
    try:
        code = selected("1", "x", "eval", **kwargs)
    except TypeError as error:
        print("compile-keyword", kwargs, error)
    else:
        print("compile-keyword", kwargs, code.co_name)

# Every argument is converted, in the order of the call, before a value is
# checked: a range error of `optimize` precedes the type of `module`.
for kwargs in [
    {"_feature_version": 2**40},
    {"_feature_version": "a"},
    {"flags": 2**40, "_feature_version": "a"},
    {"flags": 1.5},
    {"flags": 1 << 30, "optimize": 9},
    {"optimize": 9, "mode": "zz"},
    {"optimize": "a", "mode": "zz"},
    {"dont_inherit": "yes", "mode": "zz"},
    {"mode": 3, "flags": "a"},
    {"module": 1, "_feature_version": "a"},
    {"module": 1, "optimize": 9},
    {"module": 1, "mode": "zz"},
]:
    if "module" in kwargs and sys.version_info < (3, 15):
        continue
    try:
        code = selected("1", "x", **{"mode": "eval", **kwargs})
    except (TypeError, ValueError, OverflowError) as error:
        print("compile-order", kwargs, type(error).__name__, error)
    else:
        print("compile-order", kwargs, code.co_name)
