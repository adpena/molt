"""Purpose: a text stream asks the registered error handlers.

The stream reads and writes with the handlers of `codecs.register_error`, also
when a program replaced a handler of the same name.
"""

import codecs
import io


def own(error):
    part = error.object[error.start : error.end]
    print("   own", type(error).__name__, error.encoding, ascii(part), error.start, error.end)
    if isinstance(error, UnicodeEncodeError):
        return "<%x>" % ord(part[0]), error.start + 1
    return "[%x]" % part[0], error.start + 1


def attempt(title, call):
    try:
        print(title, call())
    except Exception as error:
        print(title, type(error).__name__, error)


def written(encoding, errors, text, newline="\n"):
    buffer = io.BytesIO()
    stream = io.TextIOWrapper(buffer, encoding, errors=errors, newline=newline)
    count = stream.write(text)
    stream.flush()
    return count, buffer.getvalue()


def reading(encoding, errors, data):
    stream = io.TextIOWrapper(io.BytesIO(data), encoding, errors=errors)
    first = stream.read(1)
    place = stream.tell()
    rest = stream.read()
    stream.seek(place)
    return first, rest, stream.read() == rest


def everything(errors):
    for encoding in ("ascii", "latin-1", "cp1252", "utf-8"):
        attempt(
            "write " + encoding, lambda: written(encoding, errors, "a\u4e00\ud800\nb")
        )
        attempt(
            "newline " + encoding,
            lambda: written(encoding, errors, "a\n\udfff", "\r\n"),
        )
    for encoding in ("ascii", "cp1252", "utf-8"):
        attempt("read " + encoding, lambda: reading(encoding, errors, b"a\x81\xffb\n"))


attempt("unknown", lambda: written("ascii", "own", "abc"))
everything("own")
codecs.register_error("own", own)
everything("own")
everything("backslashreplace")
codecs.register_error("backslashreplace", own)
everything("backslashreplace")
