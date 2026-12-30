"""Purpose: the or-operator, text and hash slots of type, a generic alias and a union."""

import types, typing, sys
U = type(int | str); G = types.GenericAlias; u = int | str
def t(label, f):
    try: print(label, f())
    except Exception as e: print(label, type(e).__name__, e)
class M(type): pass
class R(type):
    def __or__(self, other): return ("R or", other)
    def __ror__(self, other): return ("R ror", other)
    def __repr__(self): return "<R " + type.__repr__(self) + ">"
A = M("A", (), {}); B = R("B", (), {})
class P(G):
    def __repr__(self): return "P:" + super().__repr__()
    def __hash__(self): return super().__hash__() + 1
p = P(list, (int,))
T = typing.TypeVar("T")
OPS = {"int": int, "none": None, "union": u, "alias": list[int], "meta": A, "own": B, "sub": p, "3": 3, "text": "x", "list": [], "var": T, "float": 1.5, "union2": str | None}
for a, x in OPS.items():
    for b, y in OPS.items():
        if (a in ("int", "union", "alias", "meta", "own", "sub", "none") or b in ("union", "alias", "sub")):
            t(f"{a}|{b}", lambda: x | y)
for owner in (type, U, G):
    for name in ("__or__", "__ror__"):
        f = getattr(owner, name)
        for a, x in OPS.items():
            for b, y in OPS.items():
                if isinstance(x, owner): t(f"{owner.__name__}.{name} {a} {b}", lambda: f(x, y))
        t("receiver", lambda: f(3, int)); t("few", lambda: f(OPS["int"] if owner is type else u if owner is U else list[int])); t("keyword", lambda: f(int, value=int))
    f = owner.__repr__
    print(repr(f), f.__text_signature__)
    t("repr receiver", lambda: f(3))
    for a, x in OPS.items():
        if isinstance(x, owner): t(f"repr {a}", lambda: f(x))
for owner in (U, G):
    f = owner.__hash__
    print(repr(f), f.__text_signature__)
    t("hash receiver", lambda: f(3))
    for a, x in OPS.items():
        if isinstance(x, owner): t(f"hash {a}", lambda: (f(x) == hash(x), f(x) == hash(OPS["alias"])))
t("own repr", lambda: (repr(B), repr(p), hash(p) == hash(list[int]) + 1))
# A slot wrapper checks its receiver, then its keywords, then its count.
class C: pass
t("no receiver", lambda: int.__add__()); t("no receiver, keyword", lambda: int.__add__(x=1)); t("receiver first", lambda: int.__add__("a", 1, 2)); t("receiver before keyword", lambda: int.__add__("a", x=1))
for f in (object.__setattr__, C().__setattr__, dict.__setitem__, {}.__setitem__, bytearray().__setitem__):
    bound = getattr(f, "__self__", None) is not None
    for extra in ((), (1,), (1, 2, 3)):
        t(f"two {f.__name__} {bound} {len(extra)}", lambda: f(*extra) if bound else f({} if f is dict.__setitem__ else C(), *extra))
