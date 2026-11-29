"""Plain module-level defs that a keyword call in another module enters."""


def two_args(x, memo):
    return (x, memo)


def kwonly(a, *, flag, scale):
    return (a, flag, scale)


def kwonly_default(a, *, flag=False):
    return (a, flag)


def positional_only(a, b, /, c, d):
    return (a, b, c, d)


def variadic(a, **extra):
    return (a, sorted(extra.items()))
