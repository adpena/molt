"""Intrinsic-backed `_sha1` compatibility surface."""

from _hashlib import _Hash, _type_constructor


_GIL_MINSIZE = 2048


# CPython gives the type the name of its constructor function.
class sha1(_Hash):
    __slots__ = ()


SHA1Type = sha1
sha1 = _type_constructor(SHA1Type, "sha1")

__all__ = ["SHA1Type", "_GIL_MINSIZE", "sha1"]
