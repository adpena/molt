"""Purpose: the calls that a TextIOWrapper makes on its buffer.

The buffer writes down each call. A second path from the text stream to the
storage below shows as a missing or an added call.
"""

import io

DATA = b"".join(b"%04d\n" % number for number in range(4000))


class Buffer:
    def __init__(self, data=DATA, readable=True, writable=True, seekable=True):
        self.store = io.BytesIO(data)
        self.log = []
        self.can = readable, writable, seekable

    def note(self, name, argument, answer):
        if isinstance(argument, bytes):
            argument = len(argument)
        if isinstance(answer, bytes):
            answer = "%d bytes" % len(answer)
        self.log.append("%s(%s)=%s" % (name, argument, answer))

    @property
    def closed(self):
        self.log.append("closed")
        return self.store.closed

    def readable(self):
        self.log.append("readable")
        return self.can[0]

    def writable(self):
        self.log.append("writable")
        return self.can[1]

    def seekable(self):
        self.log.append("seekable")
        return self.can[2]

    def read(self, *size):
        data = self.store.read(*size)
        self.note("read", size, data)
        return data

    def write(self, data):
        count = self.store.write(data)
        self.note("write", data, count)
        return count

    def flush(self):
        self.log.append("flush")

    def tell(self):
        position = self.store.tell()
        self.note("tell", "", position)
        return position

    def seek(self, *where):
        # The text stream passes the low 64 bits of its position, with a sign.
        # BytesIO takes only 32 bits on wasm32, so this refusal is made here.
        if where[0] < 0 and where[1:] in ((), (0,)):
            raise ValueError("negative seek value %d" % where[0])
        position = self.store.seek(*where)
        self.note("seek", where, position)
        return position

    def truncate(self, size):
        answer = self.store.truncate(size)
        self.note("truncate", size, answer)
        return answer

    def close(self):
        self.log.append("close")
        self.store.close()


class Buffer1(Buffer):
    def read1(self, *size):
        data = self.store.read1(*size)
        self.note("read1", size, data)
        return data


def joined(log):
    parts = []
    for call in log:
        if parts and parts[-1][0] == call:
            parts[-1][1] += 1
        else:
            parts.append([call, 1])
    return " ".join(
        call if count == 1 else "%s*%d" % (call, count) for call, count in parts
    )


def short(value):
    if isinstance(value, str) and len(value) > 20:
        return "%d characters" % len(value)
    if isinstance(value, tuple):
        return tuple(short(item) for item in value)
    return value


def run(
    title, use, *can, encoding="latin-1", newline="", data=DATA, make=Buffer1, **options
):
    buffer = make(data, *can)
    stream = io.TextIOWrapper(buffer, encoding, newline=newline, **options)
    if title.startswith("init"):
        print(title, buffer.log)
    buffer.log.clear()
    try:
        answer = short(use(stream))
    except Exception as error:
        answer = type(error).__name__, str(error)
    print(title, "|", answer, "|", joined(buffer.log))
    if not buffer.store.closed:
        print("  ", buffer.store.getvalue()[:8], buffer.store.tell())
        if "detach" not in title:
            stream.detach()


def start(stream):
    return stream.write("a"), stream.flush()


run("init", lambda s: None)
run("init reader", lambda s: None, True, False)
run("init writer", lambda s: None, False, True)
run("init pipe", start, True, True, False)
for encoding in ("utf-8-sig", "utf-16", "utf-32-be"):
    run("init " + encoding, start, encoding=encoding)
    run("init pipe " + encoding, start, True, True, False, encoding=encoding)

READS = {
    "read(3)": lambda s: s.read(3),
    "read(3) twice": lambda s: (s.read(3), s.read(3)),
    "read(9000)": lambda s: s.read(9000),
    "read(3) read(9000)": lambda s: (s.read(3), s.read(9000)),
    "read(3) read()": lambda s: (s.read(3), s.read()),
    "read() read()": lambda s: (s.read(), s.read(), s.tell()),
    "read(0)": lambda s: s.read(0),
    "read(50000)": lambda s: (s.read(50000), s.read(5), s.readline(), s.tell()),
    "readline": lambda s: s.readline(),
    "readline(2)": lambda s: (
        s.readline(2),
        s.readline(3),
        s.readline(0),
        s.readline(9),
    ),
    "list": lambda s: len(list(s)),
    "readlines(5)": lambda s: tuple(s.readlines(5)),
    "next tell": lambda s: (next(s), s.tell()),
}
for title, use in READS.items():
    run(title, use)
    run("plain " + title, use, make=Buffer)
run("no line end", lambda s: s.readline(), newline="\r")
run(
    "hint",
    lambda s: (s.read(10), s.read(6000), s.read(6000)),
    encoding="utf-8",
    data="é€".encode() * 8000,
)

# A line end can cross two chunks.
SPLIT = b"a" * 8191 + b"\r\nbc\rd\r"
for newline in (None, "", "\n", "\r", "\r\n"):
    lines = lambda s: (tuple(len(line) for line in s), s.newlines)
    run("split %r" % (newline,), lines, newline=newline, data=SPLIT)

run("write", lambda s: s.write("abc"))
run("write close", lambda s: (s.write("abc"), s.close(), s.close()))
for sizes in ((8191,), (8192,), (3, 8192), (3, 8191), (4096, 4096, 4096), (20000,)):
    run("write %r" % (sizes,), lambda s: tuple(s.write("a" * size) for size in sizes))
run(
    "write line",
    lambda s: (s.write("abc"), s.write("a\n"), s.write("a\r")),
    line_buffering=True,
)
run("write through", lambda s: (s.write("abc"), s.write("a\n")), write_through=True)
run(
    "write both",
    lambda s: (s.write("abc"), s.write("a\n")),
    write_through=True,
    line_buffering=True,
)
run("write nothing", lambda s: (s.write(""), s.flush()))
run("writelines", lambda s: s.writelines(["a\n", "b\n"]))
run("write newline", lambda s: (s.write("a\nb"), s.flush()), newline="\r\n")
run("write read", lambda s: (s.write("abc"), s.read(3)))
run("write readline", lambda s: (s.write("abc"), s.readline()))
run("write read()", lambda s: (s.write("abc"), s.read()))
run("read write read", lambda s: (s.read(3), s.write("abc"), s.read(3)))
run("read write tell", lambda s: (s.read(3), s.write("abc"), s.tell()))

run("flush", lambda s: s.flush())
run("tell", lambda s: s.tell())
run("read tell", lambda s: (s.read(3), s.tell()))
run("write tell", lambda s: (s.write("abc"), s.tell()))
run("read seek 7", lambda s: (s.read(3), s.seek(7), s.read(2)))
run("read seek current", lambda s: (s.read(3), s.seek(0, 1), s.read(2)))
run("read seek end", lambda s: (s.read(3), s.seek(0, 2), s.read(2)))
run("write seek 2", lambda s: (s.write("abc"), s.seek(2), s.read(2)))
for position in (2**70, 2**64 + 5, 2**63, 2**200, -1):
    run("seek %d" % position, lambda s: s.seek(position))
for where in ((5, 1), (5, 2), (0, 3)):
    run("seek %r" % (where,), lambda s: s.seek(*where))
run("read truncate", lambda s: (s.read(3), s.truncate()))
run("write truncate 5", lambda s: (s.write("abc"), s.truncate(5)))
run("write detach", lambda s: (s.write("abc"), s.detach() is not None))
run("closed", lambda s: s.closed)

# A position inside a character, a codec state or a pending \r.
for encoding in ("utf-8", "utf-8-sig", "utf-16", "utf-16-le", "utf-32"):
    text = "é€\r\n\N{GRINNING FACE}x\r" * 3

    def positions(stream):
        found = [(stream.tell(), stream.read(1)) for _ in range(12)]
        again = [(stream.seek(at), stream.read(1))[1] for at, _ in reversed(found)]
        return tuple(at for at, _ in found), again == [
            one for _, one in reversed(found)
        ]

    for newline in (None, "", "\n"):
        title = "positions %s %r" % (encoding, newline)
        run(
            title,
            positions,
            encoding=encoding,
            newline=newline,
            data=text.encode(encoding),
        )

# `tell` searches with the decoder of the stream, which can forget line ends.
ENDS = b"a\r\nb\nc\rd"
for newline in (None, ""):
    for title, use in {
        "tell": lambda s: s.tell(),
        "seek current": lambda s: s.seek(0, 1),
    }.items():
        run(
            "newlines %s %r" % (title, newline),
            lambda s: (
                s.readline(),
                s.newlines,
                use(s),
                s.newlines,
                s.read(),
                s.newlines,
            ),
            newline=newline,
            data=ENDS,
        )
    run(
        "newlines read tell %r" % newline,
        lambda s: tuple((s.read(1), s.tell(), s.newlines) for _ in range(6)),
        newline=newline,
        data=ENDS,
    )


class Refusing(Buffer1):
    """A buffer that raises when a new codec asks it."""

    refused = None

    def readable(self):
        if self.refused == "readable":
            raise ValueError("readable")
        return super().readable()

    def writable(self):
        if self.refused == "writable":
            raise ValueError("writable")
        return super().writable()


def refuse(stream, method, **options):
    buffer = stream.buffer
    buffer.refused = method
    try:
        stream.reconfigure(**options)
    except (ValueError, LookupError) as error:
        print("  ", type(error).__name__, error)
    buffer.refused = None
    found = [stream.encoding, stream.errors]
    for call in (lambda: stream.write("\xe9"), stream.readline, stream.read):
        try:
            found.append(call())
        except UnicodeError as error:
            found.append(type(error).__name__)
    return tuple(found)


for method in ("readable", "writable", None):
    for options in (
        {"encoding": "latin-1"},
        {"errors": "replace"},
        {"encoding": "latin-1", "newline": ""},
        {"encoding": "no-codec", "newline": ""},
    ):
        run(
            "refuse %s %s" % (method, sorted(options)),
            lambda s: refuse(s, method, **options),
            encoding="ascii",
            newline="\n",
            data=b"\xe9b\r\nc",
            make=Refusing,
        )

run("reconfigure lines", lambda s: (s.write("abc"), s.reconfigure(line_buffering=True)))
run(
    "reconfigure codec",
    lambda s: (
        s.write("abc"),
        s.reconfigure(encoding="utf-16"),
        s.write("x"),
        s.flush(),
    ),
)
run(
    "reconfigure at start",
    lambda s: (s.reconfigure(encoding="utf-16"), s.write("x"), s.flush()),
)
run("reconfigure errors", lambda s: (s.reconfigure(errors="replace"), s.errors))
run(
    "reconfigure newline",
    lambda s: (s.reconfigure(newline="\r"), s.write("a\n"), s.flush()),
)
TO_UTF8 = {"encoding": "utf-8"}
run("read reconfigure", lambda s: (s.read(3), s.reconfigure(**TO_UTF8)))
run("read reconfigure newline", lambda s: (s.read(3), s.reconfigure(newline="x")))
run("read reconfigure number", lambda s: (s.read(3), s.reconfigure(newline=5)))
run(
    "read reconfigure lines",
    lambda s: (s.read(3), s.reconfigure(line_buffering=True), s.read(2)),
)
run("read() reconfigure", lambda s: (s.read(), s.reconfigure(**TO_UTF8)))
run("readlines reconfigure", lambda s: (len(s.readlines()), s.reconfigure(**TO_UTF8)))
run(
    "read write reconfigure",
    lambda s: (s.read(3), s.write("a"), s.reconfigure(**TO_UTF8)),
)
run("read seek reconfigure", lambda s: (s.read(3), s.seek(0), s.reconfigure(**TO_UTF8)))

run("pipe tell", lambda s: s.tell(), True, True, False)
run("pipe seek", lambda s: s.seek(0), True, True, False)
run("pipe read", lambda s: s.read(3), True, True, False)
run("writer read(0)", lambda s: s.read(0), False)
run("writer readline", lambda s: s.readline(), False)
run("writer next", lambda s: next(s), False)
run("writer tell", lambda s: (s.write("abc"), s.tell()), False)
run("reader write", lambda s: s.write("a"), True, False)
run("reader writelines", lambda s: s.writelines([]), True, False)


class Answer(Buffer1):
    """Give one fixed answer to every read."""

    answer = None

    def read1(self, *size):
        return self.answer

    read = read1


for answer in (None, "x", 3, bytearray(b"ab"), memoryview(b"ab")):
    Answer.answer = answer
    kind = type(answer).__name__
    run("answer read(2) " + kind, lambda s: s.read(2), make=Answer)
    run("answer read() " + kind, lambda s: s.read(), make=Answer)
    run(
        "answer read() utf-8 " + kind, lambda s: s.read(), make=Answer, encoding="utf-8"
    )


class Unread(io.TextIOWrapper):
    """A subclass answers the iteration with its own method."""

    lines = ["one", b"two"]

    def readline(self):
        return self.lines.pop(0)


stream = Unread(Buffer1(), "latin-1")
for _ in range(2):
    try:
        print(next(stream))
    except OSError as error:
        print(type(error).__name__, error)


class Failing(Buffer1):
    def flush(self):
        super().flush()
        raise ValueError("flush")

    def close(self):
        super().close()
        raise OSError("close")


buffer = Failing()
stream = io.TextIOWrapper(buffer, "latin-1")
buffer.log.clear()
try:
    stream.close()
except OSError as error:
    print("close", error, repr(error.__context__), buffer.log, buffer.closed)


class Index:
    def __index__(self):
        return 7


def size(value, *uses):
    """Set the size of one read and of the bytes that wait, then use the stream."""

    def use(stream):
        stream._CHUNK_SIZE = value
        return (stream._CHUNK_SIZE, *(call(stream) for call in uses))

    return use


run("chunk", lambda s: s._CHUNK_SIZE)
for value in (5, 1, True, Index(), 0, -1, 2**70, -(2**70), 1.5, "x", None):
    run("chunk " + type(value).__name__, size(value))
run(
    "chunk reads",
    size(4, lambda s: s.read(2), lambda s: s.read(9), io.TextIOWrapper.readline),
)
run("chunk tell", size(4, lambda s: s.read(1), lambda s: s.tell(), lambda s: s.read(2)))
run("chunk plain", size(4, lambda s: s.read(2)), make=Buffer)
run(
    "chunk writes",
    size(4, *[lambda s, t=t: s.write(t) for t in ("ab", "cd", "e", "fghij", "k")]),
)
run("chunk one", size(1, lambda s: s.write("a"), lambda s: s.write("b")))
run(
    "chunk init",
    size(4, lambda s: s.__init__(Buffer1(), "latin-1"), lambda s: s._CHUNK_SIZE),
)
run("chunk closed", lambda s: (s.close(), size(4)(s)))
run("chunk detach", lambda s: (s.detach(), s._CHUNK_SIZE))
run("chunk detach set", lambda s: (s.detach(), size(4)(s)))


class Subclass(io.TextIOWrapper):
    pass


detached = Subclass(Buffer1(), "latin-1")
detached.detach()
new = io.TextIOWrapper.__new__(io.TextIOWrapper)
for stream in (Subclass(Buffer1(), "latin-1"), detached, new):
    for use in (lambda: delattr(stream, "_CHUNK_SIZE"), lambda: size(4)(stream)):
        try:
            print(use())
        except (AttributeError, ValueError) as error:
            print(type(error).__name__, error)
