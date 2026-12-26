"""Purpose: the call protocol of the codec registry, the error handlers and the
_codecs functions against CPython.

Defects caught: a handler that receives a wrong exception, or whose position,
bytes or replaced object is lost; a buffer without its export while a handler
or a mapping runs; a replaced built-in handler that misses the end of its run;
a search that calls a function registered during the search; a partial input
decoded as a final one; a wrong name in a refused argument.
"""

import _codecs
import codecs
import warnings


def show(label, call, *args):
    try:
        result = call(*args)
    except Exception as error:
        print(label, type(error).__name__, ascii(str(error)))
        if isinstance(error, UnicodeError):
            print(" ", ascii(error.args))
    else:
        print(label, type(result).__name__, ascii(result))


# The values that a handler can return. A second failure ends the run.
answers = []


def handler(error):
    print("  call", type(error).__name__, ascii(error.object), error.start, error.end)
    return answers.pop() if answers else ("!", error.end)


codecs.register_error("own", handler)
for answer in (("Y", 2), ("Y", -1), (b"Z", 3), ("", 9), ("Y", -9), ("é", 2), 5, ("Y",), ("Y", "1")):
    answers = [answer]
    show(f"encode {answer!a}", "a\udc80\ud800b".encode, "ascii", "own")
    answers = [answer]
    show(f"decode {answer!a}", b"a\xff\xfeb".decode, "ascii", "own")
answers = []


def once(error):
    global calls
    calls += 1
    return ("<", 0) if calls == 1 else (">", error.end)


calls = 0
codecs.register_error("once", once)
show("from the start", "aé€\U0001f600z".encode, "latin-1", "once")


def replace_object(error):
    error.object = b"xy\xffz"
    return "?", 2 if error.start == 1 else error.end


codecs.register_error("object", replace_object)
show("object", b"a\xffbcdef".decode, "utf-8", "object")


def wrong_object(error):
    error.object = b""
    del error.object
    return "?", error.end


codecs.register_error("wrong", wrong_object)
show("no object", b"a\xffb".decode, "utf-8", "wrong")

# The export lives as long as the call.
data = bytearray(b"a\xffb")


def resize(error):
    try:
        data.extend(b"more")
    except BufferError as refused:
        print("  refused", refused)
    data[2] = ord("c")
    return "?", error.end


codecs.register_error("resize", resize)
show("bytearray.decode", data.decode, "utf-8", "resize")
show("str", str, data, "ascii", "resize")
show("ascii_decode", _codecs.ascii_decode, data, "resize")
data.append(1)


class Resizing(dict):
    def __missing__(self, key):
        try:
            data.append(2)
        except BufferError as refused:
            print("  refused", refused)
        return chr(key % 64 + 48)


show("charmap_decode", _codecs.charmap_decode, data, "strict", Resizing())

# A built-in name that the program replaces.
surrogateescape = codecs.lookup_error("surrogateescape")
codecs.register_error("surrogateescape", handler)
for encoding in ("ascii", "latin-1", "utf-8", "cp1252"):
    show(encoding, "\udc80\ud800".encode, encoding, "surrogateescape")
show("escaped bytes", b"\x80".decode, "ascii", "surrogateescape")
codecs.register_error("surrogateescape", surrogateescape)
show("first failure", "\udc80a\ud800".encode, "cp1252", "surrogateescape")

# register, lookup and unregister.
seen = []


def late(name):
    seen.append(("late", name))


def search(name):
    seen.append(("search", name))
    if name == "grow":
        codecs.register(late)
    if name == "wrong":
        return 1, 2
    if name == "mine":
        return codecs.CodecInfo(
            lambda text, errors="strict": (text.upper().encode(), len(text)),
            lambda data, errors="strict": (type(data).__name__ + str(data.readonly), len(data)),
            name="mine",
        )
    return None


codecs.register(search)
show("grow", codecs.lookup, "grow")
show("wrong", codecs.lookup, "wrong")
print(codecs.lookup("Mine") is codecs.lookup("mine"))
show("encode", "ab".encode, "mine")
show("decode", bytearray(b"ab").decode, "mine")
codecs.unregister(late)
codecs.unregister(search)
show("unregistered", codecs.lookup, "mine")
print(seen)
show("empty", b"".decode, "bogus")
show("codecs.decode", codecs.decode, b"", "bogus")
for name in ("a\0b", "\ud800", None, 1):
    show(f"lookup {name!a}", codecs.lookup, name)
    show(f"encode {name!a}", "a".encode, name)
    show(f"errors {name!a}", _codecs.utf_8_encode, "a", name)
show("charmap_encode", _codecs.charmap_encode, 5, 5)

# Partial and final input.
for call, data in (
    (_codecs.utf_8_decode, b"a\xe2\x82"),
    (_codecs.utf_7_decode, b"a+IKw"),
    (_codecs.utf_7_decode, b"+A-"),
    (_codecs.utf_7_decode, b"+AAB-"),
    (_codecs.utf_16_decode, b"\xff\xfea\0\x3d\xd8"),
    (_codecs.utf_32_be_decode, b"\0\0\0a\0"),
    (_codecs.unicode_escape_decode, b"a\\x4"),
    (_codecs.unicode_escape_decode, b"\\N{}"),
    (_codecs.unicode_escape_decode, b"\\N{DIGIT ONE}\\N{no such}"),
    (_codecs.raw_unicode_escape_decode, b"a\\u20"),
):
    for final in (False, True):
        show(f"{call.__name__} {data!a} {final}", call, data, "strict", final)
for order in (-1, 0, 1):
    show("utf_16_ex_decode", _codecs.utf_16_ex_decode, b"\xfe\xff\0a\0", "strict", order, False)

with warnings.catch_warnings(record=True) as caught:
    warnings.simplefilter("always")
    show("escape", _codecs.escape_decode, b"\\d\\777")
    show("unicode escape", _codecs.unicode_escape_decode, b"\\d\\777")
for item in caught:
    print(item.category.__name__, item.message)

for mapping in ({97: 98}, {97: "xy", 98: None}, {97: "\ufffe"}, {97: 0x110000}, {97: b"x"}, "AB"):
    show(f"charmap_decode {mapping!a}", _codecs.charmap_decode, b"ab", "replace", mapping)
    show(f"charmap_decode {mapping!a}", _codecs.charmap_decode, b"ab", "strict", mapping)
for mapping in ({97: 98}, {97: b"xy", 98: None}, {97: 256}, {97: "x"}):
    show(f"charmap_encode {mapping!a}", _codecs.charmap_encode, "ab", "strict", mapping)
table = _codecs.charmap_build("\0\ud800" + "a" * 254)
print(type(table).__name__)
show("lone surrogate", _codecs.charmap_encode, "\0\ud800", "strict", table)

# The attributes that a built-in handler reads.
surrogatepass = codecs.lookup_error("surrogatepass")
for name in ("object", "encoding"):
    failure = UnicodeEncodeError("utf-8", "\ud800", 0, 1, "test")
    setattr(failure, name, 5)
    show(f"wrong {name}", surrogatepass, failure)
    delattr(failure, name)
    show(f"no {name}", surrogatepass, failure)


# A note that cannot be added keeps the first failure as its context.
def refuse(value, errors="strict"):
    failure = ValueError("refused")
    failure.__notes__ = kept
    raise failure


def find(name):
    return codecs.CodecInfo(refuse, refuse, name=name) if name == "refuses" else None


codecs.register(find)
for kept in ([], 5):
    for call in (codecs.encode, codecs.decode):
        try:
            call("a", "refuses")
        except Exception as error:
            print(type(error).__name__, error, getattr(error, "__notes__", None))
            print(" ", repr(error.__context__))
