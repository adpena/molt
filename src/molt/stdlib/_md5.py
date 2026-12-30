"""Intrinsic-backed `_md5` compatibility surface."""

from _hashlib import _Hash


_GIL_MINSIZE = 2048


class md5(_Hash):
    def __init__(self, data=b"", *, usedforsecurity=True):
        super().__init__(
            "md5",
            data,
            {"usedforsecurity": usedforsecurity},
        )


MD5Type = md5

__all__ = ["MD5Type", "_GIL_MINSIZE", "md5"]
