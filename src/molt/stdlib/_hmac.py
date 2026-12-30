"""Intrinsic-backed `_hmac` compatibility surface."""

from _hashlib import (
    _BUILTIN_NEW,
    _BUILTIN_SINGLESHOT,
    _MISSING,
    _Hmac,
    _hmac_object,
    _molt_hmac_new,
)


class UnknownHashError(ValueError):
    pass


_UnknownHashError = UnknownHashError


class HMAC(_Hmac):
    __slots__ = ()


_GIL_MINSIZE = 2048


def new(key, msg=None, digestmod=_MISSING):
    return _hmac_object(
        HMAC,
        _molt_hmac_new(
            key,
            msg,
            digestmod,
            None,
            _BUILTIN_NEW,
            _UnknownHashError,
            digestmod is not _MISSING,
        ),
    )


def compute_digest(key, msg, digest):
    return _molt_hmac_new(
        key, msg, digest, None, _BUILTIN_SINGLESHOT, _UnknownHashError, True
    )


def compute_md5(key, msg):
    return compute_digest(key, msg, "md5")


def compute_sha1(key, msg):
    return compute_digest(key, msg, "sha1")


def compute_sha224(key, msg):
    return compute_digest(key, msg, "sha224")


def compute_sha256(key, msg):
    return compute_digest(key, msg, "sha256")


def compute_sha384(key, msg):
    return compute_digest(key, msg, "sha384")


def compute_sha512(key, msg):
    return compute_digest(key, msg, "sha512")


def compute_sha3_224(key, msg):
    return compute_digest(key, msg, "sha3_224")


def compute_sha3_256(key, msg):
    return compute_digest(key, msg, "sha3_256")


def compute_sha3_384(key, msg):
    return compute_digest(key, msg, "sha3_384")


def compute_sha3_512(key, msg):
    return compute_digest(key, msg, "sha3_512")


def compute_blake2b_32(key, msg):
    return compute_digest(key, msg, "blake2b")


def compute_blake2s_32(key, msg):
    return compute_digest(key, msg, "blake2s")


__all__ = [
    "HMAC",
    "UnknownHashError",
    "_GIL_MINSIZE",
    "compute_blake2b_32",
    "compute_blake2s_32",
    "compute_digest",
    "compute_md5",
    "compute_sha1",
    "compute_sha224",
    "compute_sha256",
    "compute_sha384",
    "compute_sha3_224",
    "compute_sha3_256",
    "compute_sha3_384",
    "compute_sha3_512",
    "compute_sha512",
    "new",
]
