"""The error registry must return callable handlers, including before codecs imports."""

import _codecs

strict = _codecs.lookup_error("strict")

import codecs  # noqa: E402 - verify the provider before its client imports

print(strict is codecs.strict_errors)
encode = UnicodeEncodeError("ascii", "Aé€", 1, 3, "unencodable")
decode = UnicodeDecodeError("utf-8", b"\x80\xffA", 0, 3, "invalid")
translate = UnicodeTranslateError("Aé€", 1, 3, "unmapped")
for name in (
    "strict",
    "ignore",
    "replace",
    "xmlcharrefreplace",
    "namereplace",
    "backslashreplace",
    "surrogatepass",
    "surrogateescape",
):
    handler = codecs.lookup_error(name)
    print(name, callable(handler), handler is _codecs.lookup_error(name))
    for failure in (encode, decode, translate):
        try:
            print(ascii(handler(failure)))
        except (UnicodeError, TypeError) as raised:
            print(type(raised).__name__, failure is raised)

for encoding in ("utf-8", "utf-16-le", "utf_32_be"):
    handler = codecs.lookup_error("surrogatepass")
    raw, pos = handler(UnicodeEncodeError(encoding, "\udc80", 0, 1, "test"))
    print(raw, pos, ascii(handler(UnicodeDecodeError(encoding, raw, 0, 1, "test"))))


def custom(exc):
    return ("custom", exc.end)


print(_codecs.register_error("case", custom))
print(codecs.lookup_error("case") is custom, codecs.lookup_error("case")(encode))
codecs.register_error("case", strict)
print(_codecs.lookup_error("case") is strict)
for bad in (None, True):
    try:
        codecs.register_error("case", bad)
    except TypeError as error:
        print(str(error), codecs.lookup_error("case") is strict)
try:
    codecs.lookup_error("Case")
except LookupError as error:
    print(str(error))
