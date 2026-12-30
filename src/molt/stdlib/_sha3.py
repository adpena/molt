"""Intrinsic-backed `_sha3` compatibility surface."""

from _hashlib import _ExtendableHash, _HashType


_GIL_MINSIZE = 2048
implementation = "molt"


class sha3_224(_HashType):
    __slots__ = ()
    _algorithm = "sha3_224"


class sha3_256(_HashType):
    __slots__ = ()
    _algorithm = "sha3_256"


class sha3_384(_HashType):
    __slots__ = ()
    _algorithm = "sha3_384"


class sha3_512(_HashType):
    __slots__ = ()
    _algorithm = "sha3_512"


class shake_128(_HashType):
    __slots__ = ()
    _algorithm = "shake_128"

    digest = _ExtendableHash.digest
    hexdigest = _ExtendableHash.hexdigest


class shake_256(_HashType):
    __slots__ = ()
    _algorithm = "shake_256"

    digest = _ExtendableHash.digest
    hexdigest = _ExtendableHash.hexdigest


__all__ = [
    "_GIL_MINSIZE",
    "implementation",
    "sha3_224",
    "sha3_256",
    "sha3_384",
    "sha3_512",
    "shake_128",
    "shake_256",
]
