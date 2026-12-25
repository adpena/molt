"""Purpose: the type parameter objects of `_typing`, without the `typing` module."""

import _typing
import sys


def attempt(label, action):
    try:
        print(label, action())
    except Exception as error:
        print(label, type(error).__name__, error)


# HF-1425 owns the `__dict__` that three of the types publish.
names = ("TypeVar", "ParamSpec", "ParamSpecArgs", "ParamSpecKwargs", "TypeVarTuple",
         "TypeAliasType", "Generic")
for name in names:
    value = getattr(_typing, name)
    print(name, value, value.__module__, value.__qualname__, value.__mro__)
    print("   ", sorted(k for k in vars(value) if k not in ("__doc__", "__dict__", "__weakref__")))
# HF-1421 owns the `_molt` names that every compiled module holds.
print(sorted(name for name in vars(_typing) if name[:2] != "__" and name[:5] != "_molt"))
print(_typing._idfunc(3), _typing._idfunc)

TypeVar = _typing.TypeVar
T = TypeVar("T")
K = TypeVar("K", covariant=True)
C = TypeVar("C", contravariant=True)
I = TypeVar("I", infer_variance=True)
S = TypeVar("S", str, bytes)
for item in (T, K, C, I, S):
    print(
        repr(item), item.__name__, item.__module__, item.__bound__, item.__constraints__,
        item.__covariant__, item.__contravariant__, item.__infer_variance__,
    )
attempt("no name", lambda: TypeVar())
attempt("name type", lambda: TypeVar(3))
attempt("both variances", lambda: TypeVar("X", covariant=True, contravariant=True))
attempt("infer and covariant", lambda: TypeVar("X", covariant=True, infer_variance=True))
attempt("one constraint", lambda: TypeVar("X", int))
# A bound that is accepted calls `typing._type_check`, which waits for HF-1408.
attempt("unknown keyword", lambda: TypeVar("X", other=1))
attempt("subclass", lambda: type("Sub", (TypeVar,), {}))
attempt("mro entries", lambda: T.__mro_entries__(()))
attempt("set attribute", lambda: setattr(T, "note", 1))
print(getattr(T, "note", None))
attempt("set name", lambda: setattr(T, "__name__", "U"))
print(T.__reduce__())

P = _typing.ParamSpec("P")
print(P, P.args, P.kwargs, P.args.__origin__ is P, P.args == P.args, P.args == P.kwargs)
print(P.args == _typing.ParamSpec("P").args, P.__bound__, P.__reduce__())
attempt("args entries", lambda: P.args.__mro_entries__(()))
attempt("spec entries", lambda: P.__mro_entries__(()))
Ts = _typing.TypeVarTuple("Ts")
print(Ts, Ts.__name__, Ts.__module__, Ts.__reduce__())
attempt("tuple entries", lambda: Ts.__mro_entries__(()))

Alias = _typing.TypeAliasType("Alias", list[T], type_params=(T,))
print(Alias, Alias.__name__, Alias.__value__, Alias.__type_params__, Alias.__module__)
print(Alias.__parameters__, Alias.__reduce__())
print(Alias[int], type(Alias[int]), Alias[int].__origin__ is Alias, Alias[int].__args__)
Plain = _typing.TypeAliasType("Plain", int)
attempt("plain subscript", lambda: Plain[int])
attempt("alias arguments", lambda: _typing.TypeAliasType("Bad"))
attempt("alias parameters", lambda: _typing.TypeAliasType("Bad", int, type_params=[T]))
attempt("alias set", lambda: setattr(Plain, "__value__", str))
attempt("alias subclass", lambda: type("Sub", (_typing.TypeAliasType,), {}))

if sys.version_info >= (3, 13):
    print(T.has_default(), TypeVar("D", default=int).__default__, TypeVar("D", default=None).__default__)
    print(TypeVar("D", default=int).has_default(), P.has_default(), Ts.has_default())
if sys.version_info >= (3, 14):
    print(_typing.NoDefault, type(_typing.NoDefault), T.__default__ is _typing.NoDefault)
    print(_typing.Union, _typing.Union is type(int | str))
    for item in (T, S, TypeVar("D", default=int)):
        for evaluator in ("evaluate_bound", "evaluate_constraints", "evaluate_default"):
            value = getattr(item, evaluator)
            print(item, evaluator, value if value is None else value(1))
