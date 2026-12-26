"""Purpose: a generic alias: its starred form, iterator, reduction and attributes."""

import copy, pickle, types, typing
G = types.GenericAlias
T = typing.TypeVar("T"); Ts = typing.TypeVarTuple("Ts")
def t(label, f):
    try: print(label, f())
    except BaseException as e: print(label, type(e).__name__, e)
class P(G): pass
class O:
    __class_getitem__ = classmethod(G)
    def __repr__(self): return "O()"
a = list[int]; s, = a; tu = tuple[int, str]; st, = tu; p = P(list, (int,)); sp, = p; sT, = tuple[T, int]
for n, v in (("a", a), ("s", s), ("st", st), ("p", p), ("sp", sp), ("sT", sT)):
    t(n + " repr", lambda: repr(v)); t(n + " str", lambda: str(v)); t(n + " type", lambda: type(v).__name__); t(n + " unpacked", lambda: v.__unpacked__); t(n + " args", lambda: v.__args__); t(n + " params", lambda: v.__parameters__); t(n + " unp tuple", lambda: v.__typing_unpacked_tuple_args__)
    t(n + " origin", lambda: v.__origin__); t(n + " list", lambda: list(v)); t(n + " call", lambda: v()); t(n + " mro", lambda: v.__mro_entries__(())); t(n + " reduce", lambda: v.__reduce__()[1:] if n in ("a",) else type(v.__reduce__()[0]).__name__); t(n + " copy", lambda: copy.copy(v)); t(n + " deepcopy", lambda: copy.deepcopy(v)); t(n + " sub", lambda: v[str]); t(n + " or", lambda: v | None)
    t(n + " in", lambda: v in v); t(n + " bool", lambda: bool(v)); t(n + " isinst", lambda: isinstance([], v)); t(n + " len", lambda: len(v))
t("eq", lambda: (a == s, s == s, s == list(a)[0], a != s, sp == s, hash(a) == hash(s), st == tuple[int, str], st == list(tu)[0], len({a, s})))
it = iter(a); t("it type", lambda: type(it)); t("it name", lambda: (type(it).__name__, type(it).__qualname__, type(it).__module__)); t("it self", lambda: iter(it) is it); t("it reduce", lambda: it.__reduce__()); t("it copy", lambda: list(copy.copy(it))); t("it next", lambda: next(it)); t("it next2", lambda: next(it)); t("it next3", lambda: next(it)); t("it reduce2", lambda: it.__reduce__()); t("it hint", lambda: it.__length_hint__());
t("flat", lambda: tuple[*tu]); t("flat2", lambda: tuple[*tuple[int, ...]]); t("flat3", lambda: tuple[str, *tuple[int, str], *tuple[T, ...]]); t("flat4", lambda: tuple[*list[int]]); t("flat args", lambda: tuple[*tu].__args__); t("flat list", lambda: list[st]); t("G flat", lambda: G(tuple, (st,))); t("subst", lambda: tuple[T, *Ts][int, st]); t("subst2", lambda: tuple[*Ts][st]); t("subst3", lambda: tuple[*Ts][*tuple[int, ...]]); t("subst4", lambda: list[T][st]); t("subst5", lambda: tuple[*Ts][int, *tuple[str, ...]]); t("subst6", lambda: tuple[T, *Ts][*tuple[int, ...]]); t("subst7", lambda: tuple[*tuple[T, ...]][int]); t("param", lambda: tuple[*tuple[T, ...]].__parameters__); t("typing", lambda: typing.Tuple[*tu]); t("typing2", lambda: typing.Unpack[tu]); t("union", lambda: typing.Union[int, st]); t("args", lambda: typing.get_args(st)); t("origin", lambda: typing.get_origin(st))
t("pickle", lambda: [pickle.loads(pickle.dumps(a, k)) == a for k in range(2, 6)]); t("unpickle star", lambda: [pickle.loads(pickle.dumps(s, k)) for k in range(2, 6)]); t("star eq", lambda: pickle.loads(pickle.dumps(s)) == s); t("pickle it", lambda: list(pickle.loads(pickle.dumps(iter(a)))))
t("O", lambda: list(O[int])); t("O inst", lambda: O[int]()); t("bases", lambda: type("B", (O[int],), {}).__orig_bases__ if hasattr(type("B", (O,), {}), "__orig_bases__") else None); t("bases2", lambda: types.new_class("B", (next(iter(O[int])),)).__orig_bases__); t("bases3", lambda: types.new_class("B", (next(iter(O[int])),)).__bases__)
class Sub(G):
    def __iter__(self): return iter((1, 2))
class Get(G):
    def __getitem__(self, k): return (7,)[k]
t("sub iter", lambda: list(Sub(list, (int,)))); t("get iter", lambda: list(Get(list, (int,)))); t("in it", lambda: int in a); t("in star", lambda: s in a); t("unpack", lambda: [*a, *tu]); t("tuple()", lambda: tuple(a)); t("max", lambda: len(list(zip(a, tu))))
def f(*args: *tu): pass
t("annot", lambda: f.__annotations__); t("annot2", lambda: typing.get_type_hints(f))
t("wrap", lambda: (G.__iter__, G.__iter__.__text_signature__)); t("wrap call", lambda: next(G.__iter__(a))); t("wrap err", lambda: G.__iter__(3))
# An alias answers for a few names. Its origin answers for every other one.
import sys
class U:
    x = 1
    def m(self): return "m"
    @classmethod
    def k(cls): return cls.__name__
class Meta(type):
    seen = property(lambda cls: "seen " + cls.__name__)
    def __getattr__(cls, name):
        if name.startswith("__"): raise AttributeError(name)
        return "meta " + name
class V(metaclass=Meta): pass
class Every(type):
    def __getattribute__(cls, name): return "every"
class W(metaclass=Every): pass
class Q(G):
    extra = 5
    def __getattr__(self, name): return "sub " + name
u = G(U, int); v = G(V, int); w = G(W, int); q = Q(list, (int,))
def put(o, name): setattr(o, name, 1); return getattr(o, name)
def where(value): return (type(value).__name__, value.__name__, getattr(value, "__objclass__", None))
own = ("__origin__", "__args__", "__unpacked__", "__parameters__", "__typing_unpacked_tuple_args__", "__mro_entries__", "__reduce__", "__reduce_ex__", "__class__", "__copy__", "__deepcopy__", "__bases__")
for name in own: t("every " + name, lambda: getattr(w, name) == "every")
for name in ("__or__", "__ror__", "__iter__", "__repr__", "__hash__", "__eq__", "__getitem__", "__call__", "__init__", "__dir__", "__getattribute__", "append", "__name__", "__doc__", "__module__", "__qualname__", "__mro__", "__dict__", "zz"): t("every " + name, lambda: getattr(w, name) == "every")
t("fwd", lambda: (u.x, u.k(), u.m(5), v.q, v.seen, v.__name__, u.__module__, u.__doc__, u.__dict__ == U.__dict__)); t("append", lambda: list[int].append); t("slot", lambda: where(list[int].__iter__)); t("or", lambda: list[int].__or__(str)); t("own slot", lambda: G.__or__(list[int], str))
for o in (list[int], u, v, list[U], G(list[int], str)): t("miss", lambda: o.nope); t("miss2", lambda: o.__nope__); t("has", lambda: [hasattr(o, n) for n in ("nope", "__next__", "__copy__", "__name__")]); t("default", lambda: getattr(o, "nope", 3))
def error(f):
    try: f()
    except AttributeError as e: return e.name, e.obj
t("miss obj", lambda: error(lambda: list[int].nope)); t("own miss obj", lambda: error(lambda: list[int].__copy__)); t("nested", lambda: (G(list[int], str).append, G(list[int], str).__origin__, G(list[int], str).__name__)); t("no class", lambda: (G(5, int).real, G([1], int).copy(), G(sys, int).maxunicode))
t("sub", lambda: (q.extra, q.zz, q.append, q.__name__, q.__origin__)); t("object", lambda: object.__getattribute__(list[int], "append")); t("object or", lambda: where(object.__getattribute__(list[int], "__or__"))); t("getattribute", lambda: G.__getattribute__(list[int], "append")); t("getattribute miss", lambda: G.__getattribute__(list[int], "nope")); t("getattribute int", lambda: G.__getattribute__(list[int], 3)); t("getattribute receiver", lambda: G.__getattribute__(3, "x"))
for name in ("__origin__", "__args__", "__parameters__", "__unpacked__", "__typing_unpacked_tuple_args__"): t("member " + name, lambda: (type(vars(G)[name]).__name__, vars(G)[name].__get__(tuple[int])))
for o in (list[int], u, p):
    for name in ("x", "append", "__origin__", "__args__", "__parameters__", "__unpacked__", "__typing_unpacked_tuple_args__", "__class__"): t("set " + name, lambda: put(o, name)); t("del " + name, lambda: delattr(o, name))
t("sub dict", lambda: object.__getattribute__(put(p, "append") and p, "x")); t("U.x", lambda: U.x)
class Kept(G): __slots__ = ("kept",)
kept = Kept(list, (int,)); kept.kept = [kept]
t("slot", lambda: (object.__getattribute__(kept, "kept")[0] is kept, kept == list[int], repr(kept))); t("slot miss", lambda: kept.kept); t("slot set", lambda: put(kept, "other")); t("slot type", lambda: type(Kept(list, (T,))[int]).__name__); t("slot params", lambda: Kept(dict, (T, int)).__parameters__ == (T,))
t("dir", lambda: sorted(set(dir(list[int])) ^ set(dir(list)))); t("dir U", lambda: sorted(set(dir(u)) ^ set(dir(U)))); t("dir nested", lambda: dir(G(u, str)) == dir(u)); t("dir sorted", lambda: dir(u) == sorted(dir(u))); t("dir raw", lambda: G.__dir__(u)[len(dir(U)):]); t("dir object", lambda: dir(G(5, int)) == sorted(set(dir(5)) | set(dir(list[int])) - set(dir(list)))); t("dir method", lambda: list[int].__dir__ == list.__dir__)
# A class attribute is read-only on an object without a dictionary.
class Slots:
    __slots__ = ("a",)
    k = 1
class Empty: __slots__ = ()
class Long: pass
Long.__name__ = "L" * 250
for label, o in {"slots": Slots(), "empty": Empty(), "int": 5, "big": 10 ** 30, "float": 1.5, "str": "a", "bytes": b"a", "tuple": (1,), "list": [1], "dict": {}, "set": {1}, "none": None, "range": range(3), "object": object(), "alias": list[int], "code": t.__code__}.items():
    for name in ("zz", "k", "__hash__", "__doc__", "__class__"): t(f"{label} set {name}", lambda: put(o, name)); t(f"{label} del {name}", lambda: delattr(o, name))
t("int real", lambda: put(5, "real")); t("write obj", lambda: error(lambda: put(list[int], "zz"))); t("write obj2", lambda: error(lambda: put(5, "__hash__")))
t("class long", lambda: setattr(Long(), "__class__", Long())); t("class none", lambda: setattr(Long(), "__class__", None)); t("class int", lambda: setattr(5, "__class__", bool)); t("class str", lambda: setattr(Long(), "__class__", str))
# A special method belongs to the class: neither the instance nor an origin gives one.
import math
class Own: pass
o = Own(); o.__invert__ = o.__trunc__ = lambda: 1
t("invert", lambda: ~o); t("trunc", lambda: math.trunc(o)); t("invert alias", lambda: ~G(5, int)); t("trunc alias", lambda: math.trunc(G(5, int)))
