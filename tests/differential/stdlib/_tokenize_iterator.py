"""Purpose: the type `_tokenize.TokenizerIter`: its surface, its arguments and its input."""

import _tokenize

# The registry finds a codec by a name that it computes, so the program names
# the module of a codec that `_codecs` does not implement.
import encodings.rot_13  # noqa: F401

TokenizerIter = _tokenize.TokenizerIter


def attempt(label, action):
    try:
        print(label, action())
    except Exception as error:
        print(label, type(error).__name__, error.args)


def read(lines, count=3, **keywords):
    def readline():
        calls.append(len(calls))
        if pending:
            line = pending.pop(0)
            if isinstance(line, BaseException):
                raise line
            return line
        raise StopIteration

    calls = []
    pending = list(lines)
    keywords.setdefault("extra_tokens", True)
    tokens = TokenizerIter(readline, **keywords)
    print(ascii(lines), keywords, "calls", len(calls))
    for _ in range(count):
        try:
            print("  ", ascii(next(tokens)), "calls", len(calls))
        except Exception as error:
            print("  ", type(error).__name__, ascii(error.args), "calls", len(calls))


# HF-1421 owns the `_molt` names that every compiled module holds.
print(sorted(name for name in vars(_tokenize) if name[:2] != "__" and name[:5] != "_molt"))
print(TokenizerIter, TokenizerIter.__module__, TokenizerIter.__qualname__)
print(TokenizerIter.__mro__, TokenizerIter.__doc__)
print(sorted(name for name in vars(TokenizerIter) if name not in ("__doc__", "__getattribute__")))


def subclass():
    class Mine(TokenizerIter):
        pass


def set_name():
    TokenizerIter.name = 1


attempt("subclass", subclass)
attempt("set", set_name)
empty = TokenizerIter(str, extra_tokens=False)
print(iter(empty) is empty, hasattr(empty, "__dict__"), repr(empty).split(" at ")[0])
attempt("blank", lambda: next(empty))
attempt("blank", lambda: next(empty))

attempt("no arguments", lambda: TokenizerIter())
attempt("no extra_tokens", lambda: TokenizerIter(str))
attempt("two", lambda: TokenizerIter(str, 1, extra_tokens=1))
attempt("four", lambda: TokenizerIter(str, 1, 2, extra_tokens=1))
attempt("readline by name", lambda: TokenizerIter(readline=str, extra_tokens=1))
attempt("unknown", lambda: TokenizerIter(str, extra_tokens=1, other=2))
attempt("encoding None", lambda: TokenizerIter(str, extra_tokens=1, encoding=None))
attempt("encoding null", lambda: TokenizerIter(str, extra_tokens=1, encoding="a\0b"))
attempt("not callable", lambda: next(TokenizerIter(3, extra_tokens=1)))


class Truth:
    def __bool__(self):
        raise KeyError("truth")


attempt("truth", lambda: TokenizerIter(str, extra_tokens=Truth(), encoding=1))

read([])
read(["a\n", "b\n"], 6)
read(["a b", "c"], 6)
read(["(a\n", "\n", "b)\n"], 9)
read(["a\n", ""], 5)
read([None])
read([b"a\n"])
read([ValueError("mine")])
read(["a\n", ValueError("mine")], 5)
read(["\ud800\n"])
read([b"a\xe9 = 1\n"], encoding="latin-1")
read([b"\xff a\n"], encoding="utf-8")
read(["a\n"], encoding="utf-8")
read([bytearray(b"a\n")], encoding="utf-8")
read([b"a\n"], encoding="no such codec")
read([b"a\n"], encoding="rot13")
read([b"\xef\xbb\xbfa\n"], encoding="utf-8")
