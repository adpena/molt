"""Binary percent formatting, including the stock Werkzeug import operation."""


import sys


def report(label, operation):
    try:
        value = operation()
    except Exception as exc:
        print(label, type(exc).__name__, str(exc))
    else:
        print(label, type(value).__name__, repr(value))


print(b"".join(b"\\%03o" % v for v in range(256)))
report("raw bytes", lambda: b"\xff:%b" % b"\x80\x00")
report("buffer precision", lambda: bytearray(b"%.2b:%02x") % (memoryview(b"xyz"), 31))
report("bytes keys", lambda: b"%(key)04x" % {b"key": 19})
report("width and precision", lambda: b"%*.*d:%#6o:%%" % (-6, 3, 12, 10))
report("big integer", lambda: b"%o" % (2**160 + 1))
report("unsigned byte", lambda: b"%c" % 255)
report("one byte buffer", lambda: b"%c" % bytearray(b"x"))
report("wrong length bytes", lambda: b"%c" % b"xyz")
report("wrong length bytearray", lambda: b"%c" % bytearray(b"xyz"))
report("out of range byte", lambda: b"%c" % 256)
report("float", lambda: b"%+10.4e" % 1.25)
report("ASCII repr", lambda: b"%r:%a" % ("λ", "é"))
report("reject text", lambda: b"%b" % "text")
report("unknown conversion", lambda: b"\xff%z" % 1)
report("extra argument", lambda: b"%s" % (b"a", b"b"))
report("reflected descriptor", lambda: bytes.__rmod__(b"raw", b"%s"))


class Payload:
    def __bytes__(self):
        print("__bytes__")
        return b"\x83"


class InvalidPayload:
    def __bytes__(self):
        return "text"


class Number:
    def __index__(self):
        print("__index__")
        return 8


class CustomBytes(bytes):
    def __mod__(self, other):
        return ("custom", other)


class ReflectedBytes(bytes):
    def __rmod__(self, other):
        print("bytes reflected callback")
        return NotImplemented


class ReflectedBytearray(bytearray):
    def __rmod__(self, other):
        return ("reflected bytearray", repr(other))


class ReflectedText(str):
    def __rmod__(self, other):
        return ("reflected text", other)


class IndexedBytes(bytes):
    def __index__(self):
        print("unexpected bytes index callback")
        return 65


class FailingIndex:
    def __index__(self):
        raise TypeError("index callback")


class MappingSubclass(dict):
    def __getitem__(self, key):
        print("mapping callback", repr(key))
        return b"value" if isinstance(key, bytes) else "value"


class InheritedBytes(bytes):
    pass


mutable = bytearray(b"%b-OLD")


class MutatingPayload:
    def __bytes__(self):
        mutable[-3:] = b"NEW"
        if sys.version_info >= (3, 13):
            try:
                mutable.append(33)
            except BufferError:
                print("resize refused during formatting")
        return b"OK"


report("binary callback", lambda: b"%s" % Payload())
report("invalid binary callback", lambda: b"%s" % InvalidPayload())
report("index callback", lambda: b"%03o" % Number())
report("subclass override", lambda: CustomBytes(b"%d") % 42)
report("inherited slot", lambda: InheritedBytes(b"%03o") % 9)
report("reflected bytes once", lambda: b"%b" % ReflectedBytes(b"fallback"))
report("reflected bytearray", lambda: bytearray(b"%b") % ReflectedBytearray(b"x"))
report("reflected text", lambda: "%s" % ReflectedText("x"))
report("invalid indexed bytes", lambda: b"%c" % IndexedBytes(b"xyz"))
report("index exception", lambda: b"%c" % FailingIndex())
report("binary mapping override", lambda: b"%(key)b" % MappingSubclass())
report("text mapping override", lambda: "%(key)s" % MappingSubclass())
report("live bytearray", lambda: mutable % MutatingPayload())
print("released export", len(mutable))
mutable.append(33)
print("resize after formatting", len(mutable))


class BytesStorage(bytes):
    def __buffer__(self, flags):
        print("unexpected bytes buffer", flags)
        return memoryview(b"custom")

    def __bytes__(self):
        print("unexpected bytes conversion")
        return b"custom"


class BufferProvider:
    def __buffer__(self, flags):
        print("buffer request", flags)
        return memoryview(b"RAW")

    def __release_buffer__(self, view):
        print("buffer release", view.tobytes())


mapped_format = bytearray(b"%(key)o")


class MutatingMap:
    def __getitem__(self, key):
        print("mutating key", repr(key))
        mapped_format[-1:] = b"x"
        return 31


report("use physical bytes", lambda: b"%b" % BytesStorage(b"RAW"))
report("user buffer lease", lambda: b"%.2b" % BufferProvider())
report("mapping changes conversion", lambda: mapped_format % MutatingMap())
