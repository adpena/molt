"""Intrinsic-backed multibyte codec family shim."""

from __future__ import annotations


from _multibytecodec import MultibyteCodec as _MultibyteCodec


class _BuiltinFunctionOrMethod:
    __slots__ = ("_func",)

    def __init__(self, func):
        self._func = func

    def __call__(self, *args, **kwargs):
        return self._func(*args, **kwargs)


_BuiltinFunctionOrMethod.__name__ = "builtin_function_or_method"


def _getcodec(name):
    return _MultibyteCodec(str(name))


getcodec = _BuiltinFunctionOrMethod(_getcodec)
