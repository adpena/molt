"""Purpose: how `compile()` converts its arguments, in which order it checks them."""

import array
import pathlib
import warnings

log = []


class Truth:
    def __init__(self, value):
        self.value = value

    def __bool__(self):
        log.append("bool")
        if isinstance(self.value, BaseException):
            raise self.value
        return self.value


class Index:
    def __init__(self, value):
        self.value = value

    def __index__(self):
        log.append("index")
        if isinstance(self.value, BaseException):
            raise self.value
        return self.value


class Path:
    def __init__(self, value):
        self.value = value

    def __fspath__(self):
        log.append("fspath")
        if isinstance(self.value, BaseException):
            raise self.value
        return self.value


class Text(str):
    pass


class Bytes(bytes):
    pass


class Buffer:
    def __init__(self, value):
        self.value = value

    def __buffer__(self, flags):
        log.append("buffer")
        return memoryview(self.value)


def show(label, *arguments, **keywords):
    log.clear()
    with warnings.catch_warnings(record=True) as seen:
        warnings.simplefilter("always")
        try:
            result = compile(*arguments, **keywords)
            result = type(result).__name__, ascii(getattr(result, "co_filename", None))
        except BaseException as error:
            result = type(error).__name__, ascii(str(error))
    print(label, *result, log, [(w.category.__name__, str(w.message)) for w in seen])


F, M = "f", "exec"
for name, value in {
    "str": "a.py", "sub": Text("a.py"), "bytes": b"a.py", "high": b"a\xff.py", "bsub": Bytes(b"a.py"),
    "path": Path("a.py"), "pathb": Path(b"a.py"), "pathlib": pathlib.PurePosixPath("a/b.py"), "path int": Path(3),
    "path err": Path(KeyError("k")), "null": "a\0b", "null b": b"a\0b", "null path": Path("a\0"), "surrogate": "a\udcff", "lone": "a\ud800",
    "int": 3, "none": None, "bytearray": bytearray(b"a.py"), "memoryview": memoryview(b"a.py"), "list": [], "class": Path, "empty": "",
}.items():
    show("filename " + name, "1", value, M)
for name, value in {
    "sub": Text("exec"), "bytes": b"exec", "none": None, "int": 1, "null": "exec\0", "surrogate": "\ud800", "wrong": "run", "func_type": "func_type", "empty": "",
}.items():
    show("mode " + name, "1", F, value)
integers = {
    "true": True, "none": None, "float": 1.0, "str": "1", "index": Index(0), "index bad": Index("x"), "index err": Index(KeyError("k")), "index big": Index(2**40),
    "big": 2**31, "huge": 2**70, "small": -2**31 - 1, "minus": -1, "minus two": -2, "zero": 0, "one": 1, "two": 2, "three": 3,
}
for name, value in integers.items():
    show("flags " + name, "1", F, M, value)
    show("optimize " + name, "1", F, M, optimize=value)
    show("dont_inherit " + name, "1", F, M, 0, value)
for bit in range(32):
    if bit == 10:  # PyCF_ONLY_AST asks for a tree.
        continue
    show(f"flag bit {bit}", "1", F, M, 1 << bit if bit < 31 else -(1 << 31))
for name, value in {"true": Truth(True), "false": Truth(False), "error": Truth(KeyError("k")), "text": "", "list": []}.items():
    show("dont_inherit " + name, "1", F, M, 0, value)
for name, value in {
    "array b": array.array("b", b"1"), "array i": array.array("i", [0x20202031]), "buffer": Buffer(b"1"), "bytes sub": Bytes(b"1"), "str sub": Text("1"),
    "view cast": memoryview(array.array("i", [0x20202031])), "strided": memoryview(b"1x1x")[::2], "2d": memoryview(b"1111").cast("B", (2, 2)),
    "int": 1, "none": None, "list": [], "class": Buffer, "null": "1\0", "null b": b"1\0", "null array": array.array("b", b"1\0"),
}.items():
    show("source " + name, value, F, M)
# the order of the checks
bad = Index(KeyError("index"))
show("order 1", 1, Path(KeyError("path")), 1, bad, Truth(KeyError("truth")), bad)
show("order 2", 1, F, 1, bad, Truth(KeyError("truth")), bad)
show("order 3", 1, F, "run", bad, Truth(KeyError("truth")), bad)
show("order 4", 1, F, "run", 1 << 2, Truth(KeyError("truth")), bad)
show("order 5", 1, F, "run", 1 << 2, Truth(True), bad)
show("order 6", 1, F, "run", 1 << 2, Truth(True), 9)
show("order 7", 1, F, "run", 0, Truth(True), 9)
show("order 8", 1, F, "run", 0, Truth(True), 0)
show("order 9", "1", F, "func_type", 0)
show("order 11", b"1\0", F, "run")
show("order 10", 1, F, "func_type", 0)


class Fails:
    def __buffer__(self, flags):
        raise KeyError("buffer")


released = memoryview(b"1")
released.release()
show("source buffer error", Fails(), F, M)
show("source released", released, F, M)
show("mode with tree", "1", F, "run", 0x400)
