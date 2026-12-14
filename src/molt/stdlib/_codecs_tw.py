"""Intrinsic-backed multibyte codec family shim."""

from __future__ import annotations


from _multibytecodec import MultibyteCodec


def getcodec(name):
    return MultibyteCodec(str(name))
