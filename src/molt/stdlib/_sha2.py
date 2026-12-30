"""Intrinsic-backed `_sha2` compatibility surface."""

from _hashlib import _Hash, _type_constructor


_GIL_MINSIZE = 2048


class SHA224Type(_Hash):
    __slots__ = ()


class SHA256Type(_Hash):
    __slots__ = ()


class SHA384Type(_Hash):
    __slots__ = ()


class SHA512Type(_Hash):
    __slots__ = ()


sha224 = _type_constructor(SHA224Type, "sha224")
sha256 = _type_constructor(SHA256Type, "sha256")
sha384 = _type_constructor(SHA384Type, "sha384")
sha512 = _type_constructor(SHA512Type, "sha512")

__all__ = [
    "SHA224Type",
    "SHA256Type",
    "SHA384Type",
    "SHA512Type",
    "_GIL_MINSIZE",
    "sha224",
    "sha256",
    "sha384",
    "sha512",
]
