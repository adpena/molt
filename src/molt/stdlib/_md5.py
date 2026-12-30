"""Intrinsic-backed `_md5` compatibility surface."""

from _hashlib import _Hash, _type_constructor


_GIL_MINSIZE = 2048


# CPython gives the type the name of its constructor function.
class md5(_Hash):
    __slots__ = ()


MD5Type = md5
md5 = _type_constructor(MD5Type, "md5")

__all__ = ["MD5Type", "_GIL_MINSIZE", "md5"]
