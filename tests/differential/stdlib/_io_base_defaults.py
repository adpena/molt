"""The defaults _io's abstract bases give their subclasses (HF-1384)."""

import _io


def show(label, call):
    try:
        print(label, repr(call()))
    except Exception as exc:
        # HF-1381 owns the C type name in these texts, HF-842 the call-count text.
        text = "" if isinstance(exc, AttributeError) or label.endswith("count") else exc
        print(label, type(exc).__name__, text, isinstance(exc, _io.UnsupportedOperation))


def declared(cls):
    skip = ("__doc__", "__module__", "__dict__", "__weakref__", "__dictoffset__", "__weaklistoffset__")
    return sorted(n for n in vars(cls) if n not in skip)


for cls in (_io._IOBase, _io._RawIOBase, _io._BufferedIOBase, _io._TextIOBase):
    print(cls.__name__, declared(cls))

base = _io._IOBase()
show("readable", base.readable)
show("writable", base.writable)
show("seekable", base.seekable)
show("isatty", base.isatty)
show("fileno", base.fileno)
show("truncate", base.truncate)
show("tell", base.tell)
show("_checkReadable", base._checkReadable)
show("_checkWritable", base._checkWritable)
show("_checkSeekable", base._checkSeekable)
show("_checkClosed", base._checkClosed)
show("seek", lambda: base.seek(0))
show("seek whence", lambda: base.seek(0, 2))
show("seek type", lambda: base.seek("x"))
show("seek whence type", lambda: base.seek(0, "x"))
show("seek count", lambda: base.seek())
show("seek big", lambda: base.seek(1 << 40))
show("truncate size", lambda: base.truncate("any"))
show("iter self", lambda: iter(base) is base)
show("next", lambda: next(base))
show("readline", lambda: base.readline())
show("writelines empty", lambda: base.writelines([]))
show("writelines", lambda: base.writelines([b"x"]))
show("writelines type", lambda: base.writelines(3))

raw = _io._RawIOBase()
show("raw write", lambda: raw.write(b"x"))
show("raw write many", lambda: raw.write(1, 2, 3))
show("raw write keyword", lambda: raw.write(b=1))
show("raw readinto", lambda: raw.readinto(bytearray(1)))

buffered = _io._BufferedIOBase()
show("buffered read", buffered.read)
show("buffered read1", buffered.read1)
show("buffered detach", buffered.detach)
show("buffered read type", lambda: buffered.read(None))
show("buffered write", lambda: buffered.write(3))
show("buffered readinto", lambda: buffered.readinto(bytearray(2)))
show("buffered readinto type", lambda: buffered.readinto(b"no"))

text = _io._TextIOBase()
show("text read", text.read)
show("text readline", text.readline)
show("text detach", text.detach)
show("text write", lambda: text.write("x"))
show("text write type", lambda: text.write(b"x"))
show("text write none", lambda: text.write(None))
print("text state", text.encoding, text.newlines, text.errors)


class Stream(_io._IOBase):
    def __init__(self, data=b"", out=None):
        self.data, self.out, self.log = data, out, []

    def read(self, size=-1):
        self.log.append(size)
        if size < 0:
            size = len(self.data)
        part, self.data = self.data[:size], self.data[size:]
        return part

    def write(self, data):
        self.log.append(data)
        return len(data)


class Peeking(Stream):
    def peek(self, size):
        self.log.append(("peek", size))
        return self.data[:3]


class Short(Peeking):
    def read(self, size=-1):
        return Stream.read(self, min(size, 2))


for kind in (Stream, Peeking, Short):
    stream = kind(b"ab\ncdefgh\n\nlast")
    print(kind.__name__, stream.readline(), stream.readline(4), stream.readline(0), stream.log)
    print(stream.readline(None), stream.readline(-5), next(stream), list(stream))
    stream = kind(b"ab\ncd\nef\n")
    print(stream.readlines(3), stream.readlines(1), stream.readlines(), stream.readlines(None))
show("readline type", lambda: Stream(b"a").readline("x"))
show("readline big", lambda: Stream(b"a").readline(1 << 80))
show("readlines type", lambda: Stream(b"a").readlines(1.5))

stream = Stream()
print("wrote", stream.writelines(x for x in (b"a", b"bc")), stream.log)


class Odd(Stream):
    def read(self, size=-1):
        return "text"


class OddPeek(Stream):
    def peek(self, size):
        return None


show("read text", lambda: Odd().readline())
show("peek none", lambda: OddPeek(b"x").readline())


class Lines(_io._IOBase):
    def __init__(self, lines):
        self.lines = lines

    def readline(self):
        return self.lines.pop(0)


print("lines", list(Lines(["ab", "c", ""])), Lines([[1], [2, 3], []]).readlines(2))
show("unsized line", lambda: next(Lines([3])))
show("stop", lambda: next(Lines([""]), "ended"))


class Interrupted(Stream):
    def __init__(self, data):
        Stream.__init__(self, data)
        self.fail = 2

    def _maybe(self):
        if self.fail:
            self.fail -= 1
            raise InterruptedError(4, "again")

    def read(self, size=-1):
        self._maybe()
        return Stream.read(self, size)

    def write(self, data):
        self._maybe()
        return Stream.write(self, data)


stream = Interrupted(b"ab\n")
print("interrupted", stream.readline())
stream.fail = 1
print(stream.writelines([b"q"]), stream.log)


class Reads(_io._BufferedIOBase):
    def __init__(self, result):
        self.result = result

    def read(self, size=-1):
        print("read", size)
        return self.result

    read1 = read


target = bytearray(b"....")
show("into", lambda: (Reads(b"ab").readinto(target), target))
show("into1", lambda: (Reads(b"xyz").readinto1(target), target))
show("into long", lambda: Reads(b"abcdef").readinto(target))
show("into type", lambda: Reads("ab").readinto(target))


class Yes(_io._IOBase):
    def readable(self):
        return True

    def writable(self):
        return 1


show("check readable", Yes()._checkReadable)
show("check writable", Yes()._checkWritable)

base.close()
show("closed isatty", base.isatty)
show("closed readline", base.readline)
show("closed _checkClosed", base._checkClosed)
show("closed __iter__", base.__iter__)
show("closed __enter__", base.__enter__)
show("closed writelines", lambda: base.writelines([]))

pair = _io.BufferedRWPair(_io.BytesIO(b"one\ntwo\nthree"), _io.BytesIO())
print("pair", pair.readline(), pair.readlines(), pair.isatty(), pair.seekable())
show("pair seek", lambda: pair.seek(0))
show("pair fileno", pair.fileno)
pair = _io.BufferedRWPair(_io.BytesIO(b"one\ntwo"), _io.BytesIO())
print("pair lines", [line for line in pair], pair.writelines([b"a", b"b"]))
