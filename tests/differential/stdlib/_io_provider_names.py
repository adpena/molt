"""The names CPython's _io exports beside its file classes, by behaviour."""

import _io


def show(label, call):
    try:
        print(label, repr(call()))
    except Exception as exc:
        context = type(exc.__context__).__name__
        print(label, type(exc).__name__, exc, context)


class Raw(_io._RawIOBase):
    def __init__(self, data=b"", readable=True, writable=True, fail=None):
        self.data, self.can_read, self.can_write = data, readable, writable
        self.fail, self.out, self.log = fail, [], []

    def readable(self):
        self.log.append("readable")
        return self.can_read

    def writable(self):
        self.log.append("writable")
        return self.can_write

    def readinto(self, view):
        part, self.data = self.data[: len(view)], self.data[len(view) :]
        view[: len(part)] = part
        return len(part)

    def write(self, data):
        self.out.append(bytes(data))
        return len(data)

    def close(self):
        super().close()
        if self.fail:
            raise self.fail


print("names", BlockingIOError is _io.BlockingIOError, sorted(n for n in vars(_io) if n[0] != "_"))
print("bases", _io.BufferedRWPair.__bases__, _io.IncrementalNewlineDecoder.__bases__)
print("repr", _io.BufferedRWPair, _io.IncrementalNewlineDecoder)

reader, writer = Raw(b"hello world, again"), Raw()
pair = _io.BufferedRWPair(reader, writer, 8)
print("order", reader.log, writer.log)
print("read", pair.read(5), pair.peek(1)[:1], pair.read1(3), pair.readable(), pair.writable(), pair.isatty())
target = bytearray(4)
print("into", pair.readinto(target), target, pair.readinto1(target), target)
print("write", pair.write(b"abc"), writer.out, pair.flush(), writer.out)
pair.tag = 1
print("state", pair.closed, pair.tag, pair.close(), pair.closed, reader.closed, writer.closed)
show("too many", lambda: _io.BufferedRWPair(Raw(), Raw(), 8, 9))
show("too few", lambda: _io.BufferedRWPair(Raw()))
show("keyword", lambda: _io.BufferedRWPair(reader=Raw(), writer=Raw()))
show("not readable", lambda: _io.BufferedRWPair(Raw(readable=False), Raw()))
show("not writable", lambda: _io.BufferedRWPair(Raw(), Raw(writable=False)))
show("size", lambda: _io.BufferedRWPair(Raw(), Raw(), 0))
show("empty", lambda: _io.BufferedRWPair.__new__(_io.BufferedRWPair).read())
show("empty closed", lambda: _io.BufferedRWPair.__new__(_io.BufferedRWPair).closed)
both = _io.BufferedRWPair(Raw(fail=KeyError("reader")), Raw(fail=ValueError("writer")))
show("close both", both.close)


class Pair(_io.BufferedRWPair):
    def read(self, size=-1):
        return b"<" + super().read(size) + b">"


print("subclass", Pair(Raw(b"xyz"), Raw()).read(2), isinstance(Pair(Raw(), Raw()), _io._BufferedIOBase))


class Inner:
    def __init__(self):
        self.calls = []

    def decode(self, data, final=False):
        self.calls.append(final)
        return data.decode("latin-1") if data != b"bad" else 7

    def getstate(self):
        return b"rest", 3

    def setstate(self, state):
        self.calls.append(state)

    def reset(self):
        self.calls.append("reset")
        return "inner"


for translate in (True, False):
    plain = _io.IncrementalNewlineDecoder(None, translate)
    print("plain", translate, plain.newlines)
    for text in ("a\r", "\nb", "c\r", "d\n", "", "\u20ac\r\n\ud800\r"):
        print(ascii(plain.decode(text)), plain.newlines, plain.getstate())
    print("final", ascii(plain.decode("", final=True)), plain.newlines, plain.getstate())
    plain.setstate((b"", 1))
    print("set", ascii(plain.decode("\nq")), plain.reset(), plain.newlines)
text = "no newline"
print("same", _io.IncrementalNewlineDecoder(None, True).decode(text) is text)
inner = Inner()
wrapped = _io.IncrementalNewlineDecoder(inner, translate=1, errors="replace")
print("wrapped", ascii(wrapped.decode(b"x\r\ny\r")), wrapped.getstate(), wrapped.setstate((b"k", 7)), wrapped.reset(), inner.calls)
show("wrapped type", lambda: wrapped.decode(b"bad"))
show("not text", lambda: _io.IncrementalNewlineDecoder(None, True).decode(b"x"))
show("no init", lambda: _io.IncrementalNewlineDecoder.__new__(_io.IncrementalNewlineDecoder).decode(""))
show("missing", lambda: _io.IncrementalNewlineDecoder(None))
show("bad state", lambda: _io.IncrementalNewlineDecoder(None, True).setstate(3))
show("short state", lambda: _io.IncrementalNewlineDecoder(None, True).setstate((b"",)))
show("flag state", lambda: _io.IncrementalNewlineDecoder(None, True).setstate((b"", "x")))
wide = _io.IncrementalNewlineDecoder(inner, True)
wide.setstate((b"", 2**64 + 2**63 + 5))
print("wide", inner.calls[-1])
print("order of kinds", [f.newlines for f in (_io.StringIO("a\nb\rc", None), _io.TextIOWrapper(_io.BytesIO(b"a\r\nb\nc\r"))) if f.read()])
show("open_code type", lambda: _io.open_code(3))
try:
    _io.open_code()
except TypeError as exc:
    print("open_code count", type(exc).__name__)  # HF-842 owns the text
for newline in (None, "", "\n", "\r", "\r\n"):
    stream = _io.StringIO("a\r\nb\rc\nd", newline)
    print("text", ascii(newline), stream.newlines, ascii(stream.getvalue()), ascii(stream.read(2)), stream.tell())
    stream.seek(0, 2)
    print(stream.write("x\r"), stream.write("\ny"), ascii(stream.getvalue()), stream.tell(), stream.newlines)
    stream.seek(0)
    print(ascii(stream.readline()), ascii(stream.readlines()), stream.newlines)
show("text newline type", lambda: _io.StringIO("", 3))
show("text newline value", lambda: _io.StringIO("", "x"))
show("text value type", lambda: _io.StringIO(3, 4))
show("text initial", lambda: _io.StringIO(3))


class Index:
    def __index__(self):
        return 3


show("index state", lambda: _io.IncrementalNewlineDecoder(None, True).setstate((b"", Index())))
pairs = (_io.BufferedRWPair, _io.IncrementalNewlineDecoder)
print("new", [("__new__" in vars(cls), type(cls.__new__(cls, 1, x=2)) is cls, type(object.__new__(cls)) is cls) for cls in pairs])
