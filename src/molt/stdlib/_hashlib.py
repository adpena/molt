"""Intrinsic-backed `_hashlib` provider.

CPython builds `_hashlib` in C, and `hashlib` and `hmac` import it. So this
module owns the native hash state and imports neither of them.
"""

from _intrinsics import require_intrinsic as _require_intrinsic

_molt_hash_new = _require_intrinsic("molt_hash_new")
_molt_hash_update = _require_intrinsic("molt_hash_update")
_molt_hash_copy = _require_intrinsic("molt_hash_copy")
_molt_hash_digest = _require_intrinsic("molt_hash_digest")
_molt_hmac_new = _require_intrinsic("molt_hmac_new")
_molt_hmac_update = _require_intrinsic("molt_hmac_update")
_molt_hmac_copy = _require_intrinsic("molt_hmac_copy")
_molt_hmac_digest = _require_intrinsic("molt_hmac_digest")
_molt_compare_digest = _require_intrinsic("molt_compare_digest")
_molt_pbkdf2_hmac = _require_intrinsic("molt_pbkdf2_hmac")
_molt_scrypt = _require_intrinsic("molt_scrypt")
_molt_function_set_builtin = _require_intrinsic("molt_function_set_builtin")

_GIL_MINSIZE = 2048

# The closed roles of the intrinsic's HmacOperation. The single-shot roles
# acquire both buffers before they resolve the digest.
_NEW = 0
_SINGLESHOT = 1
_BUILTIN_NEW = 2
_BUILTIN_SINGLESHOT = 3

_MISSING = object()


class UnsupportedDigestmodError(ValueError):
    pass


# The native state keeps its class when a program rebinds the public name.
_UnsupportedDigestmodError = UnsupportedDigestmodError


class _Hash:
    """The native hash state that every hash provider shares."""

    __slots__ = ("_handle", "name", "digest_size", "block_size")

    def __init__(self, name, data=b"", options=None, unsupported_error=None):
        self._handle, self.name, self.digest_size, self.block_size = _molt_hash_new(
            name, data, options, unsupported_error
        )

    def update(self, data):
        _molt_hash_update(self._handle, data)

    def copy(self):
        other = object.__new__(type(self))
        other._handle = _molt_hash_copy(self._handle)
        other.name = self.name
        other.digest_size = self.digest_size
        other.block_size = self.block_size
        return other

    def digest(self):
        return _molt_hash_digest(self._handle, None)

    def hexdigest(self):
        return self.digest().hex()


class _ExtendableHash(_Hash):
    """A hash state whose caller gives the length of the digest."""

    __slots__ = ()

    def digest(self, length):
        return _molt_hash_digest(self._handle, length)

    def hexdigest(self, length):
        return self.digest(length).hex()


class HASH(_Hash):
    __slots__ = ()


class HASHXOF(HASH):
    __slots__ = ()

    digest = _ExtendableHash.digest
    hexdigest = _ExtendableHash.hexdigest


class _Hmac:
    """The native HMAC state that `_hashlib` and `_hmac` share."""

    __slots__ = ("_handle", "name", "digest_size", "block_size")

    def update(self, msg):
        _molt_hmac_update(self._handle, msg)

    def copy(self):
        other = object.__new__(type(self))
        other._handle = _molt_hmac_copy(self._handle)
        other.name = self.name
        other.digest_size = self.digest_size
        other.block_size = self.block_size
        return other

    def digest(self):
        return _molt_hmac_digest(self._handle)

    def hexdigest(self):
        return self.digest().hex()


def _hmac_object(cls, state):
    result = object.__new__(cls)
    result._handle, name, result.digest_size, result.block_size = state
    result.name = "hmac-" + name
    return result


class HMAC(_Hmac):
    __slots__ = ()


def _hash_object(name, data, usedforsecurity):
    state = _molt_hash_new(
        name, data, {"usedforsecurity": usedforsecurity}, _UnsupportedDigestmodError
    )
    result = object.__new__(
        HASHXOF if state[1] in ("shake_128", "shake_256") else HASH
    )
    result._handle, result.name, result.digest_size, result.block_size = state
    return result


def new(name, data=b"", *, usedforsecurity=True):
    return _hash_object(name, data, usedforsecurity)


def openssl_md5(data=b"", *, usedforsecurity=True):
    return _hash_object("md5", data, usedforsecurity)


def openssl_sha1(data=b"", *, usedforsecurity=True):
    return _hash_object("sha1", data, usedforsecurity)


def openssl_sha224(data=b"", *, usedforsecurity=True):
    return _hash_object("sha224", data, usedforsecurity)


def openssl_sha256(data=b"", *, usedforsecurity=True):
    return _hash_object("sha256", data, usedforsecurity)


def openssl_sha384(data=b"", *, usedforsecurity=True):
    return _hash_object("sha384", data, usedforsecurity)


def openssl_sha512(data=b"", *, usedforsecurity=True):
    return _hash_object("sha512", data, usedforsecurity)


def openssl_sha3_224(data=b"", *, usedforsecurity=True):
    return _hash_object("sha3_224", data, usedforsecurity)


def openssl_sha3_256(data=b"", *, usedforsecurity=True):
    return _hash_object("sha3_256", data, usedforsecurity)


def openssl_sha3_384(data=b"", *, usedforsecurity=True):
    return _hash_object("sha3_384", data, usedforsecurity)


def openssl_sha3_512(data=b"", *, usedforsecurity=True):
    return _hash_object("sha3_512", data, usedforsecurity)


def openssl_shake_128(data=b"", *, usedforsecurity=True):
    return _hash_object("shake_128", data, usedforsecurity)


def openssl_shake_256(data=b"", *, usedforsecurity=True):
    return _hash_object("shake_256", data, usedforsecurity)


_constructor_table = {
    openssl_md5: "md5",
    openssl_sha1: "sha1",
    openssl_sha224: "sha224",
    openssl_sha256: "sha256",
    openssl_sha384: "sha384",
    openssl_sha512: "sha512",
    openssl_sha3_224: "sha3_224",
    openssl_sha3_256: "sha3_256",
    openssl_sha3_384: "sha3_384",
    openssl_sha3_512: "sha3_512",
    openssl_shake_128: "shake_128",
    openssl_shake_256: "shake_256",
}
_constructors = type(type.__dict__)(_constructor_table)

openssl_md_meth_names = frozenset(
    {
        "blake2b",
        "blake2s",
        "md4",
        "ripemd160",
        "sha512_224",
        "sha512_256",
        *_constructor_table.values(),
    }
)


def hmac_new(key, msg=b"", digestmod=_MISSING):
    return _hmac_object(
        HMAC,
        _molt_hmac_new(
            key,
            msg,
            digestmod,
            _constructor_table,
            _NEW,
            _UnsupportedDigestmodError,
            digestmod is not _MISSING,
        ),
    )


def hmac_digest(key, msg, digest):
    return _molt_hmac_new(
        key,
        msg,
        digest,
        _constructor_table,
        _SINGLESHOT,
        _UnsupportedDigestmodError,
        True,
    )


def pbkdf2_hmac(hash_name, password, salt, iterations, dklen=None):
    return _molt_pbkdf2_hmac(
        hash_name, password, salt, iterations, dklen, _UnsupportedDigestmodError
    )


def scrypt(password, *, salt, n, r, p, maxmem=0, dklen=64):
    return _molt_scrypt(password, salt, n, r, p, maxmem, dklen)


def compare_digest(a, b, /):
    return _molt_compare_digest(a, b)


def get_fips_mode():
    return 0


# `hmac` reads the type of a constructor to tell a native digest from a Python
# factory, so these functions carry the builtin function type.
for _function in (
    new,
    hmac_new,
    hmac_digest,
    pbkdf2_hmac,
    scrypt,
    compare_digest,
    get_fips_mode,
    *_constructor_table,
):
    _molt_function_set_builtin(_function)
del _function
