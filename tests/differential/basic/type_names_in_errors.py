"""Purpose: the class name in error messages: its module, its cut length and None."""

import collections, io, os, codecs, time, operator, math, itertools, types, sys
D = collections.deque()
class Long: pass
Long.__name__ = "L" * 250
L = Long()
def t(label, f):
    try: print(label, f())
    except Exception as e: print(label, type(e).__name__, str(e).replace("L" * 250, "<250>").replace("L" * 200, "<200>").replace("L" * 100, "<100>").replace("L" * 80, "<80>").replace("L" * 50, "<50>"))
for n, v in (("deque", D), ("long", L), ("none", None)):
    t(f"{n} fspath", lambda: os.fspath(v)); t(f"{n} open", lambda: open(v)); t(f"{n} open mode", lambda: open("x", v)); t(f"{n} open enc", lambda: open("x", encoding=v if v is not None else 3))
    t(f"{n} newline", lambda: open("x", newline=v if v is not None else 3)); t(f"{n} stringio", lambda: io.StringIO(v if v is not None else 3)); t(f"{n} stringio nl", lambda: io.StringIO("", v if v is not None else 3))
    t(f"{n} read", lambda: io.BytesIO(b"").read(v if v is not None else "")); t(f"{n} sread", lambda: io.StringIO("").read(v if v is not None else "")); t(f"{n} truncate", lambda: io.BytesIO(b"").truncate(v if v is not None else ""))
    t(f"{n} readlines", lambda: io.BytesIO(b"").readlines(v if v is not None else "")); t(f"{n} bytesio", lambda: io.BytesIO(v if v is not None else 3)); t(f"{n} writeS", lambda: io.StringIO().write(v)); t(f"{n} writeB", lambda: io.BytesIO().write(v))
    t(f"{n} fileio", lambda: io.FileIO("x", v)); t(f"{n} opener", lambda: open("x", opener=lambda *a: v)); t(f"{n} opencode", lambda: io.open_code(v)); t(f"{n} bufreader", lambda: io.BufferedReader(io.BytesIO(), v))
    t(f"{n} lookup", lambda: codecs.lookup(v)); t(f"{n} encode", lambda: codecs.encode("a", v)); t(f"{n} encerr", lambda: codecs.encode("a", "utf-8", v)); t(f"{n} regerr", lambda: codecs.register_error(v, 1)); t(f"{n} looke", lambda: codecs.lookup_error(v))
    t(f"{n} utf8enc", lambda: codecs.utf_8_encode(v)); t(f"{n} utf8err", lambda: codecs.utf_8_encode("", v if v is not None else 3)); t(f"{n} str.encode", lambda: "".encode(v)); t(f"{n} bytes.decode", lambda: b"".decode("utf-8", v)); t(f"{n} str()", lambda: str(b"", v)); t(f"{n} bytes()", lambda: bytes("", v))
    t(f"{n} abs", lambda: abs(v)); t(f"{n} neg", lambda: -v); t(f"{n} pos", lambda: +v); t(f"{n} inv", lambda: ~v); t(f"{n} divmod", lambda: divmod(v, 1)); t(f"{n} rdivmod", lambda: divmod(1, v)); t(f"{n} ord", lambda: ord(v)); t(f"{n} chr", lambda: chr(v)); t(f"{n} index", lambda: operator.index(v)); t(f"{n} hex", lambda: hex(v))
    t(f"{n} sqrt", lambda: math.sqrt(v)); t(f"{n} complex", lambda: complex(v)); t(f"{n} complex2", lambda: complex(1, v)); t(f"{n} complexr", lambda: complex(real=v)); t(f"{n} complexi", lambda: complex(imag=v)); t(f"{n} int", lambda: int(v)); t(f"{n} float", lambda: float(v)); t(f"{n} round", lambda: round(v)); t(f"{n} round2", lambda: round(1, v)); t(f"{n} round2f", lambda: round(1.5, v))
    t(f"{n} strftime", lambda: time.strftime(v)); t(f"{n} gmtime", lambda: time.gmtime(v if v is not None else "")); t(f"{n} sleep", lambda: time.sleep(v)); t(f"{n} close", lambda: os.close(v)); t(f"{n} dup", lambda: os.dup(v)); t(f"{n} getinh", lambda: os.get_inheritable(v)); t(f"{n} dirfd", lambda: os.stat("x", dir_fd=v if v is not None else ""))
    t(f"{n} to_bytes", lambda: (1).to_bytes(v)); t(f"{n} byteorder", lambda: (1).to_bytes(1, v)); t(f"{n} from_bytes", lambda: int.from_bytes(v)); t(f"{n} frombo", lambda: int.from_bytes(b"", v)); t(f"{n} int.hash", lambda: int.__hash__(v)); t(f"{n} int.int", lambda: int.__int__(v)); t(f"{n} int.index", lambda: int.__index__(v)); t(f"{n} bit_length", lambda: int.bit_length(v)); t(f"{n} float.is", lambda: float.is_integer(v)); t(f"{n} float.float", lambda: float.__float__(v)); t(f"{n} str.upper", lambda: str.upper(v)); t(f"{n} exc init", lambda: ValueError.__init__(v)); t(f"{n} exc kw", lambda: ValueError(v, a=1))
    t(f"{n} mul", lambda: [1] * v); t(f"{n} slice", lambda: [1][v:] if v is not None else [1]["":]); t(f"{n} getitem", lambda: [1][v]); t(f"{n} islice", lambda: itertools.islice([], v if v is not None else "")); t(f"{n} range", lambda: range(v)); t(f"{n} memoryview", lambda: memoryview(v)); t(f"{n} fromflags", lambda: memoryview._from_flags(b"", v)); t(f"{n} deque *", lambda: D * v); t(f"{n} deque rot", lambda: D.rotate(v)); t(f"{n} deque +", lambda: D + v); t(f"{n} maxlen", lambda: collections.deque([], v if v is not None else ""))
    t(f"{n} len", lambda: len(v)); t(f"{n} call", lambda: v()); t(f"{n} join", lambda: "".join(v)); t(f"{n} join2", lambda: "".join([v])); t(f"{n} bjoin", lambda: b"".join([v])); t(f"{n} format", lambda: format(v, "x")); t(f"{n} fmtspec", lambda: format(1, v)); t(f"{n} +str", lambda: "" + v); t(f"{n} replace", lambda: "".replace(v, "")); t(f"{n} split", lambda: "".split(v if v is not None else 3)); t(f"{n} startswith", lambda: "".startswith(v)); t(f"{n} fromhex", lambda: bytes.fromhex(v)); t(f"{n} translate", lambda: "a".translate(v)); t(f"{n} maketrans", lambda: str.maketrans(v)); t(f"{n} bmaketrans", lambda: bytes.maketrans(v, b""))
    t(f"{n} setattr", lambda: setattr(D, v, 1)); t(f"{n} getattr", lambda: getattr(D, v)); t(f"{n} type", lambda: type(v, (), {})); t(f"{n} intern", lambda: sys.intern(v)); t(f"{n} module", lambda: types.ModuleType(v)); t(f"{n} import", lambda: __import__(v)); t(f"{n} fromlist", lambda: __import__("os", fromlist=[v]).__name__); t(f"{n} audit", lambda: sys.audit(v)); t(f"{n} cast", lambda: memoryview(b"").cast(v)); t(f"{n} property", lambda: property.__get__(v, 1))
import _json, array, heapq, importlib, json, marshal, warnings
def put(v): a = bytearray(b"ab"); a[0:1] = v; return a
def extend(v): a = bytearray(b"ab"); a.extend(v); return a
def put_item(o, v): o[0:0] = v
def drop_item(v): del v[0]
def put_dict(v): L.__dict__ = v
def unpack(v): a, b = v
def with_(v):
    with v: pass
def match(o, c):
    match o:
        case c(1): return 1
def prepare(v):
    class Meta(type):
        @classmethod
        def __prepare__(cls, *a): return v
    class S(metaclass=Meta): pass
def result(name, v): return type("Result", (), {name: lambda s, *a: v})()
for n, v in (("deque", D), ("long", L), ("none", None)):
    for name, call in {
        "slice of bytearray": lambda: put(v), "extend bytearray": lambda: extend(v), "bytes": lambda: bytes(v if v is not None else 1.5), "bytes sub": lambda: bytes([v]), "bytes concat": lambda: b"" + v, "list concat": lambda: [] + v, "tuple concat": lambda: () + v,
        "add": lambda: 3 + v, "less": lambda: 3 < v, "iadd": lambda: operator.iadd(array.array("i"), v), "array slice": lambda: put_item(array.array("i"), v), "array repeat": lambda: array.array("i") * v,
        "delete": lambda: drop_item(v if n != "deque" else ()), "unpack": lambda: unpack(v if n != "deque" else 1), "dict": lambda: put_dict(v), "with": lambda: with_(v), "next": lambda: next(v), "reversed": lambda: reversed(v if n != "deque" else 1), "aiter": lambda: aiter(v), "anext": lambda: anext(v), "contains": lambda: v in "a", "contains bytes": lambda: v in b"a", "in": lambda: 1 in (v if n != "deque" else 1),
        "trunc": lambda: math.trunc(v), "heappush": lambda: heapq.heappush(v, 1), "scanstring": lambda: _json.scanstring(v, 0), "json key": lambda: json.dumps({v: 1}), "json": lambda: json.dumps(v), "loads": lambda: json.loads(v),
        "import name": lambda: importlib.import_module(v), "fromlist": lambda: __import__("json", fromlist=(v,)).__name__, "function": lambda: types.FunctionType(v, {}), "function globals": lambda: types.FunctionType(put.__code__, v),
        "warn": lambda: warnings.warn("x", v if v is not None else 1), "exception args": lambda: UnicodeEncodeError(v, "", 0, 0, ""), "decode args": lambda: UnicodeDecodeError("a", v, 0, 0, ""), "super": lambda: super(int, v if v is not None else "").x, "super type": lambda: super(v, 1),
        "marshal": lambda: marshal.loads(v), "marshal file": lambda: marshal.load(result("read", v)), "join": lambda: b"".join([v]), "bytes find": lambda: b"".find(v), "bytes ljust": lambda: b"".ljust(3, v), "bytes replace": lambda: b"".replace(v, b""), "bytes split": lambda: b"".split(v if v is not None else 1), "bytes starts": lambda: b"".startswith(v), "str starts": lambda: "".startswith((v,)), "str find": lambda: "".find(v), "partition": lambda: "".partition(v), "rpartition": lambda: "".rpartition(v),
        "tobytes": lambda: memoryview(b"").tobytes(v if v is not None else 1), "cast": lambda: memoryview(b"").cast(v), "format spec": lambda: (1).__format__(v), "round": lambda: round(v), "print file": lambda: print(sep=v if v is not None else 1),
        "init result": lambda: result("__init__", v if v is not None else 1), "bool result": lambda: bool(result("__bool__", v)), "len result": lambda: len(result("__len__", v)), "iter result": lambda: iter(result("__iter__", v)), "aiter result": lambda: aiter(result("__aiter__", v)), "repr result": lambda: repr(result("__repr__", v)), "format result": lambda: format(result("__format__", v)), "index result": lambda: operator.index(result("__index__", v)), "float result": lambda: float(result("__float__", v)), 
        "descriptor len": lambda: str.__len__(v), "descriptor tuple": lambda: tuple.__contains__(v, 1), "descriptor type": lambda: type.__repr__(v), "descriptor module": lambda: types.ModuleType.__repr__(v), "descriptor method": lambda: types.MethodType.__repr__(v), "descriptor list": lambda: list.__init__(v), "descriptor view": lambda: memoryview.tobytes(v), "descriptor super": lambda: super.__init__(v), "derive": lambda: BaseExceptionGroup.derive(v, []), "getset": lambda: type.__dict__["__name__"].__get__(v, int),
        "attribute": lambda: v.zz, "set attribute": lambda: setattr(v, "zz", 1) if n != "long" else object.__setattr__(1, "zz", 1), "class attribute": lambda: type(v).zz, "class name": lambda: type.__setattr__(Long, v, 1), "slots": lambda: type("S", (), {"__slots__": (v,)}), "prepare": lambda: prepare(v), "subscript": lambda: v[""],
    }.items():
        t(f"{n} {name}", call)
Long.__match_args__ = [1]
t("match args", lambda: match(L, Long))
Long.__match_args__ = ()
t("match count", lambda: match(L, Long))
t("subscript class", lambda: Long[1]); t("duplicate", lambda: type("S", (Long, Long), {})); t("arguments", lambda: Long(1)); t("keywords", lambda: Long(a=1))
# A precision counts bytes, so it can end inside a character.
for limit, call in ((50, lambda o: "".encode(o)), (100, lambda o: 3 + o), (200, lambda o: len(o))):
    for before, character in ((1, "\u00e9"), (2, "\u00e9"), (2, "\u20ac"), (1, "\U0001f600"), (3, "\U0001f600")):
        try: call(type("x" * (limit - before) + character * 9, (), {})())
        except TypeError as error: print("cut", limit, before, ascii(str(error).replace("x" * (limit - before), "<x>")))
class Number:
    def __index__(self): return 1
class Real:
    def __float__(self): return 1.0
for value in (1, True, 1.5, 1j, Number(), Real(), "a", "", [300], ["a"], [Number()], D):
    t(f"bytes of {type(value).__name__}", lambda: put(value)); t(f"extend by {type(value).__name__}", lambda: extend(value))
class Meta(type): pass
class Tuple(tuple): pass
class Names(dict): pass
class Keys:
    def keys(self): return self.answer
    def __getitem__(self, name): return name
LongKeys = type("L" * 250, (Keys,), {})
for m in (type, Meta):
    for n, v in (("deque", D), ("long", L), ("none", None), ("class", int), ("list", [int])):
        t(f"{m.__name__} {n} name", lambda: m(v, 1, 1)); t(f"{m.__name__} {n} bases", lambda: m("a", v, 1)); t(f"{m.__name__} {n} namespace", lambda: m("a", (1,), v)); t(f"{m.__name__} {n} new", lambda: type.__new__(m, "a", (), v))
    t(f"{m.__name__} subclasses", lambda: m("a", Tuple((int,)), Names(x=1)).__mro__[1:]); t(f"{m.__name__} empty", lambda: m("a", (), {}).__bases__); t(f"{m.__name__} base value", lambda: m("a", (1,), {})); t(f"{m.__name__} proxy", lambda: m("a", (), types.MappingProxyType({})))
    if sys.version_info >= (3, 15): t(f"{m.__name__} frozendict", lambda: m("a", (), frozendict(x=1)).x)
t("new_class", lambda: types.new_class(1))
for n, v in (("deque", collections.deque), ("long", L), ("none", None), ("int", 5)):
    for k in (Keys(), LongKeys()):
        k.answer = v; t(f"{n} keys", lambda: {}.update(k)); t(f"{n} keys star", lambda: dict(**k))
for c in (int, Meta, Meta("C", (), {}), collections.deque, Long): t("warn class", lambda: warnings.warn("x", c))
for n, v in (("huge", 1 << 40), ("low", -(1 << 40)), ("float", 1.5)): t(f"{n} dir_fd", lambda: os.stat("x", dir_fd=v)); t(f"{n} mkdir", lambda: os.mkdir("x", dir_fd=v))
