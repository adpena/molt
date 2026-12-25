"""Purpose: verify TypeVar default support is version-gated for Python 3.13+."""

import sys
import _typing

if sys.version_info >= (3, 15):
    # Publication and eager construction must work before importing typing.
    loaded = "typing" in sys.modules
    token = object()
    direct = _typing.TypeVar("Direct", default=token)
    print("bootstrap", ("typing" in sys.modules) == loaded, _typing._idfunc(token) is token)

import typing


if sys.version_info >= (3, 13):
    typing_mod = __import__("typing")
    typevar = getattr(typing_mod, "TypeVar")
    t = typevar("T")
    u = typevar("U", default=int)
    no_default = getattr(typing_mod, "NoDefault")
    print("typevar_default_supported", True)
    print("NoDefault", no_default)
    print(
        "T_has_default",
        getattr(t, "has_default")(),
        getattr(t, "__default__") is no_default,
    )
    print("U_has_default", getattr(u, "has_default")(), getattr(u, "__default__"))
else:
    print("typevar_default_supported", False)
    try:
        typing.TypeVar("U", default=int)
    except TypeError as exc:
        print(type(exc).__name__, str(exc))
    else:
        print("unexpected_default_accept")


if sys.version_info >= (3, 15):
    import types

    print("identity", type(direct) is typing.TypeVar, typing.Union is types.UnionType)
    direct.extra = 42
    print(direct.extra, direct.__module__)
    del direct.__module__
    print(direct.__module__)
    print("default", direct.evaluate_default(1) is token, t.evaluate_default(1) is no_default)
    p = typing.ParamSpec("P", contravariant=True, default=[int, str])
    ts = typing.TypeVarTuple("Ts", covariant=True, default=tuple[int, ...])
    print(p, ts, p.args, p.kwargs, p.args == p.args, p.args != p.kwargs)
    print(p.args.__origin__ is p, p.kwargs.__origin__ is p, ts.evaluate_default(4))
    constrained = typing.TypeVar("C", str, bytes, infer_variance=True)
    print(constrained, constrained.evaluate_bound, constrained.evaluate_constraints(4))
    alias = typing.TypeAliasType("A", list[t], type_params=(t,), qualname="Q.A")
    print(alias, alias.__name__, alias.__qualname__, alias.__module__, alias[int])
    print(alias.__parameters__, alias.__type_params__, alias.evaluate_value(4))
    print(typing.Union[t, str, t], t | None, typing.Union[int] is int)
    print(type(no_default)() is no_default, no_default.__reduce__())
    print(typing.NewType("Tag", object)(token) is token)
    print(typing.Union[list[t], str][int], alias[t][int], (t | str)[bytes])
    print(typing.Union[int, str].__qualname__, (int | str).__module__)
    for make in (
        lambda: typing.TypeVar("T", str),
        lambda: typing.TypeVar("T", str, bytes, bound=int),
        lambda: typing.ParamSpec("P", covariant=True, contravariant=True),
        lambda: typing.TypeVarTuple("Ts", infer_variance=True, covariant=True),
        lambda: typing.TypeAliasType("Bad", int, type_params=(u, t)),
        lambda: typing.TypeAliasType("Bad", int, type_params=(str,)),
        lambda: typing.TypeAliasType("Plain", int)[int],
        lambda: typing.Union[()],
        lambda: _typing._idfunc(x=1),
    ):
        try:
            print("unexpected success", make())
        except (TypeError, ValueError) as exc:
            print(type(exc).__name__, str(exc))

# The operator of a type parameter asks `typing._type_check`, so it needs that module.
operand = typing.TypeVar("operand")
print(operand | int, operand | None, type(operand | int))
