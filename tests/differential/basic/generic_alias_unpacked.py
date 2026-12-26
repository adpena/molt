"""Purpose: the starred form of a generic alias, its iterator and its reduction."""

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
