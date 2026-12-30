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

# A handler can give the stream another codec while the first one decodes. The
# chunk ends with the old codec, and the next one uses the new codec. These
# streams translate no line ends: CPython frees a newline decoder that runs.
CHANGES = {
    "encoding": lambda s: s.reconfigure(encoding="latin-1"),
    "errors": lambda s: s.reconfigure(errors="replace"),
    "init": lambda s: s.__init__(io.BytesIO(b"\xe9z\r\n"), "latin-1", newline="\n"),
    "read": lambda s: print("   inner", ascii(s.read(2))),
}
for title, change in CHANGES.items():

    def install(error):
        if changes:
            changes.pop()(stream)
        return "?", error.end

    codecs.register_error("install", install)
    changes = [change]
    data = b"\xe9" * 8191 + b"\r\xe9\xe9\r\n"
    newline = None if title == "read" else "\n"
    stream = io.TextIOWrapper(io.BytesIO(data), "ascii", "install", newline)
    print(title, len(stream.read(8191)), stream.encoding, stream.errors)
    print("  ", attempt("rest", lambda: ascii(stream.read())), stream.newlines)
