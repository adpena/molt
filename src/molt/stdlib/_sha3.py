"""Intrinsic-backed `_sha3` compatibility surface."""

from _hashlib import _ExtendableHash, _Hash


_GIL_MINSIZE = 2048
implementation = "molt"


class sha3_224(_Hash):
    def __init__(self, data=b"", *, usedforsecurity=True):
        super().__init__(
            "sha3_224",
            data,
            {"usedforsecurity": usedforsecurity},
        )


class sha3_256(_Hash):
    def __init__(self, data=b"", *, usedforsecurity=True):
        super().__init__(
            "sha3_256",
            data,
            {"usedforsecurity": usedforsecurity},
        )


class sha3_384(_Hash):
    def __init__(self, data=b"", *, usedforsecurity=True):
        super().__init__(
            "sha3_384",
            data,
            {"usedforsecurity": usedforsecurity},
        )


class sha3_512(_Hash):
    def __init__(self, data=b"", *, usedforsecurity=True):
        super().__init__(
            "sha3_512",
            data,
            {"usedforsecurity": usedforsecurity},
        )


class shake_128(_ExtendableHash):
    def __init__(self, data=b"", *, usedforsecurity=True):
        super().__init__(
            "shake_128",
            data,
            {"usedforsecurity": usedforsecurity},
        )


class shake_256(_ExtendableHash):
    def __init__(self, data=b"", *, usedforsecurity=True):
        super().__init__(
            "shake_256",
            data,
            {"usedforsecurity": usedforsecurity},
        )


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
