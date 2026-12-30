"""Intrinsic-backed `_sha2` compatibility surface."""

from _hashlib import _Hash


_GIL_MINSIZE = 2048


class sha224(_Hash):
    def __init__(self, data=b"", *, usedforsecurity=True):
        super().__init__(
            "sha224",
            data,
            {"usedforsecurity": usedforsecurity},
        )


class sha256(_Hash):
    def __init__(self, data=b"", *, usedforsecurity=True):
        super().__init__(
            "sha256",
            data,
            {"usedforsecurity": usedforsecurity},
        )


class sha384(_Hash):
    def __init__(self, data=b"", *, usedforsecurity=True):
        super().__init__(
            "sha384",
            data,
            {"usedforsecurity": usedforsecurity},
        )


class sha512(_Hash):
    def __init__(self, data=b"", *, usedforsecurity=True):
        super().__init__(
            "sha512",
            data,
            {"usedforsecurity": usedforsecurity},
        )


SHA224Type = sha224
SHA256Type = sha256
SHA384Type = sha384
SHA512Type = sha512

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
