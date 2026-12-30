"""Intrinsic-backed `_sha1` compatibility surface."""

from _hashlib import _Hash


_GIL_MINSIZE = 2048


class sha1(_Hash):
    def __init__(self, data=b"", *, usedforsecurity=True):
        super().__init__(
            "sha1",
            data,
            {"usedforsecurity": usedforsecurity},
        )


SHA1Type = sha1

__all__ = ["SHA1Type", "_GIL_MINSIZE", "sha1"]
