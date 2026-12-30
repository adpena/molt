"""Intrinsic-backed `_hashlib` provider.

CPython builds `_hashlib` in C, and `hashlib` and `hmac` import it. So this
module owns the native hash state and imports neither of them.
"""

import sys as _sys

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

if _sys.version_info >= (3, 15):
    from _warnings import warn as _warn


class UnsupportedDigestmodError(ValueError):
    pass


# The native state keeps its class when a program rebinds the public name.
_UnsupportedDigestmodError = UnsupportedDigestmodError


def _no_constructor(cls):
    # The module functions make these objects.
    return TypeError(f"cannot create '{cls.__module__}.{cls.__qualname__}' instances")


class _Hash:
    """The native hash state that every hash provider shares."""

    __slots__ = ("_handle", "name", "digest_size", "block_size")

    def __new__(cls, *args, **kwargs):
        raise _no_constructor(cls)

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

    def __new__(cls, *args, **kwargs):
        raise _no_constructor(cls)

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


def _hash_from_state(cls, state):
    result = object.__new__(cls)
    result._handle, result.name, result.digest_size, result.block_size = state
    return result


def _hash_object(cls, name, data, options):
    return _hash_from_state(cls, _molt_hash_new(name, data, options, None))


# Every constructor takes the bytes to hash as one parameter. 3.12 names it
# `string`; the types of `_sha3` and `_blake2` take it by position only. 3.13
# names it `data` and keeps `string` as a keyword. The two forms below state
# this once for the functions and once for the types.
if _sys.version_info >= (3, 13):

    def _hash_data(data, string):
        """`_Py_hashlib_data_argument`, called by the constructor itself."""
        if string is _MISSING:
            return b"" if data is _MISSING else data
        if data is not _MISSING:
            raise TypeError(
                "'data' and 'string' are mutually exclusive and support for "
                "'string' keyword parameter is slated for removal in a future "
                "version."
            )
        if _sys.version_info >= (3, 15):
            _warn(
                "the 'string' keyword parameter is deprecated since Python 3.15 "
                "and slated for removal in Python 3.19; use the 'data' keyword "
                "parameter or pass the data to hash as a positional argument "
                "instead",
                DeprecationWarning,
                3,
            )
        return string

    def new(name, data=_MISSING, *, usedforsecurity=True, string=_MISSING):
        return _openssl_object(name, _hash_data(data, string), usedforsecurity)

    new.__text_signature__ = (
        "($module, /, name, data=b'', *, usedforsecurity=True, string=None)"
    )

    def _constructor(make, algorithm):
        def constructor(data=_MISSING, *, usedforsecurity=True, string=_MISSING):
            return make(algorithm, _hash_data(data, string), usedforsecurity)

        return constructor

    def _constructor_signature(name):
        # Argument Clinic starts a new line after 79 columns.
        space = "\n" + " " * (len(name) + 1) if len(name) > 13 else " "
        return f"($module, /, data=b'', *, usedforsecurity=True,{space}string=None)"

    class _HashType(_Hash):
        """A hash type that is its own constructor. `_algorithm` names it."""

        __slots__ = ()

        def __new__(cls, data=_MISSING, *, usedforsecurity=True, string=_MISSING):
            options = {"usedforsecurity": usedforsecurity}
            return _hash_object(cls, cls._algorithm, _hash_data(data, string), options)

else:

    def new(name, string=b"", *, usedforsecurity=True):
        return _openssl_object(name, string, usedforsecurity)

    new.__text_signature__ = (
        "($module, /, name, string=b'', *, usedforsecurity=True)"
    )

    def _constructor(make, algorithm):
        def constructor(string=b"", *, usedforsecurity=True):
            return make(algorithm, string, usedforsecurity)

        return constructor

    def _constructor_signature(name):
        return "($module, /, string=b'', *, usedforsecurity=True)"

    class _HashType(_Hash):
        """A hash type that is its own constructor. `_algorithm` names it."""

        __slots__ = ()

        def __new__(cls, data=b"", /, *, usedforsecurity=True):
            options = {"usedforsecurity": usedforsecurity}
            return _hash_object(cls, cls._algorithm, data, options)


def _hash_constructor(name, algorithm, make, module):
    """The builtin function `module.name` that hashes with `algorithm`."""
    function = _constructor(make, algorithm)
    function.__name__ = function.__qualname__ = name
    function.__module__ = module
    function.__text_signature__ = _constructor_signature(name)
    _molt_function_set_builtin(function)
    return function


def _type_constructor(cls, name):
    """The builtin function that makes objects of a type without a constructor."""

    def make(algorithm, data, usedforsecurity):
        return _hash_object(
            cls, algorithm, data, {"usedforsecurity": usedforsecurity}
        )

    return _hash_constructor(name, name, make, cls.__module__)


def _openssl_object(name, data, usedforsecurity):
    state = _molt_hash_new(
        name, data, {"usedforsecurity": usedforsecurity}, _UnsupportedDigestmodError
    )
    extendable = state[1] in ("shake_128", "shake_256")
    return _hash_from_state(HASHXOF if extendable else HASH, state)


def _openssl_constructor(algorithm):
    return _hash_constructor(
        "openssl_" + algorithm, algorithm, _openssl_object, "_hashlib"
    )


openssl_md5 = _openssl_constructor("md5")
openssl_sha1 = _openssl_constructor("sha1")
openssl_sha224 = _openssl_constructor("sha224")
openssl_sha256 = _openssl_constructor("sha256")
openssl_sha384 = _openssl_constructor("sha384")
openssl_sha512 = _openssl_constructor("sha512")
openssl_sha3_224 = _openssl_constructor("sha3_224")
openssl_sha3_256 = _openssl_constructor("sha3_256")
openssl_sha3_384 = _openssl_constructor("sha3_384")
openssl_sha3_512 = _openssl_constructor("sha3_512")
openssl_shake_128 = _openssl_constructor("shake_128")
openssl_shake_256 = _openssl_constructor("shake_256")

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
):
    _molt_function_set_builtin(_function)
del _function
