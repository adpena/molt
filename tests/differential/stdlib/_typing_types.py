"""Purpose: the type parameter objects of `_typing`, without the `typing` module."""

import _typing
import sys


def attempt(label, action):
    try:
        print(label, action())
    except Exception as error:
        print(label, type(error).__name__, error)


def surface(value):
    hidden = ("__doc__", "__dict__", "__weakref__")
    return sorted((k, type(v).__name__) for k, v in vars(value).items() if k not in hidden)


# HF-1425 owns the `__dict__` that three of the types publish.
names = ("TypeVar", "ParamSpec", "ParamSpecArgs", "ParamSpecKwargs", "TypeVarTuple",
         "TypeAliasType", "Generic")
for name in names:
    value = getattr(_typing, name)
    print(name, value, value.__module__, value.__qualname__, value.__mro__)
    print("   ", surface(value))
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

# Each release takes its own keywords. A bound that is a type needs `typing`.
for kind in (TypeVar, _typing.ParamSpec, _typing.TypeVarTuple):
    for keywords in (
        {"default": int}, {"default": None}, {"bound": None}, {"covariant": True},
        {"contravariant": True}, {"infer_variance": True}, {"other": 1},
        {"covariant": True, "contravariant": True}, {"covariant": True, "infer_variance": True},
    ):
        attempt((kind.__name__, keywords), lambda: kind("X", **keywords))
    attempt((kind.__name__, "keyword name"), lambda: kind(name="K"))
    for name in ("__bound__", "__covariant__", "__infer_variance__", "__default__"):
        attempt((kind.__name__, name), lambda: getattr(kind("X"), name))
        attempt((kind.__name__, "set", name), lambda: setattr(kind("X"), name, 1))
for kind in (_typing.ParamSpec, _typing.TypeVarTuple):
    attempt((kind.__name__, "two"), lambda: kind("X", int))
    attempt((kind.__name__, "three"), lambda: kind("X", int, str))
attempt("alias qualname", lambda: _typing.TypeAliasType("A", int, qualname="B.A").__qualname__)
attempt("alias other", lambda: _typing.TypeAliasType("A", int, other=1))
attempt("alias three", lambda: _typing.TypeAliasType("A", int, ()))
attempt("alias parameter type", lambda: _typing.TypeAliasType("A", int, type_params=(int,)))
attempt("alias set module", lambda: setattr(Plain, "__module__", "m"))
print(Plain.__module__)

if sys.version_info >= (3, 13):
    ordered = (TypeVar("D", default=int), TypeVar("E"))
    attempt("alias default order", lambda: _typing.TypeAliasType("A", int, type_params=ordered))
    empty = type(_typing.NoDefault)
    print(empty, empty.__module__, surface(empty), empty() is _typing.NoDefault)
    attempt("no default argument", lambda: empty(1))
    print(T.has_default(), TypeVar("D", default=int).__default__, TypeVar("D", default=None).__default__)
    print(TypeVar("D", default=int).has_default(), P.has_default(), Ts.has_default())
if sys.version_info >= (3, 14):
    print(_typing.NoDefault, type(_typing.NoDefault), T.__default__ is _typing.NoDefault)
    print(_typing.Union, _typing.Union is type(int | str))
    for item in (T, S, TypeVar("D", default=int)):
        for evaluator in ("evaluate_bound", "evaluate_constraints", "evaluate_default"):
            value = getattr(item, evaluator)
            print(item, evaluator, value if value is None else value(1))
    constant = type(TypeVar("D", default=int).evaluate_default)
    print(constant, constant.__module__, surface(constant))
    attempt("constant", lambda: constant())
    attempt("constant new", lambda: object.__new__(constant))
    attempt("constant subclass", lambda: type("Sub", (constant,), {}))
    print(T | int, T | None, type(T | int))
