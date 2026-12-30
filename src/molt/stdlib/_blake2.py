"""Intrinsic-backed `_blake2` compatibility surface."""

import sys as _sys

from _hashlib import (
    _FROM_TYPE,
    _MISSING,
    _Hash,
    _hash_data,
    _hash_from_state,
    _molt_hash_new,
)

_GIL_MINSIZE = 2048

BLAKE2B_MAX_DIGEST_SIZE = 64
BLAKE2B_MAX_KEY_SIZE = 64
BLAKE2B_SALT_SIZE = 16
BLAKE2B_PERSON_SIZE = 16

BLAKE2S_MAX_DIGEST_SIZE = 32
BLAKE2S_MAX_KEY_SIZE = 32
BLAKE2S_SALT_SIZE = 8
BLAKE2S_PERSON_SIZE = 8


def _blake2_object(
    cls,
    data,
    digest_size,
    key,
    salt,
    person,
    fanout,
    depth,
    leaf_size,
    node_offset,
    node_depth,
    inner_size,
    last_node,
    usedforsecurity,
    string=_MISSING,
):
    options = {
        "digest_size": cls.MAX_DIGEST_SIZE if digest_size is _MISSING else digest_size,
        "key": key,
        "salt": salt,
        "person": person,
        "fanout": fanout,
        "depth": depth,
        "leaf_size": leaf_size,
        "node_offset": node_offset,
        "node_depth": node_depth,
        "inner_size": inner_size,
        "last_node": last_node,
        "usedforsecurity": usedforsecurity,
    }
    data = _hash_data(data, string, options, _FROM_TYPE)
    return _hash_from_state(cls, _molt_hash_new(cls._algorithm, data, options, None))


class _Blake2(_Hash):
    """The constructor that both types share, in the form of each version."""

    __slots__ = ()

    if _sys.version_info >= (3, 13):

        def __new__(
            cls,
            data=_MISSING,
            *,
            digest_size=_MISSING,
            key=b"",
            salt=b"",
            person=b"",
            fanout=1,
            depth=1,
            leaf_size=0,
            node_offset=0,
            node_depth=0,
            inner_size=0,
            last_node=False,
            usedforsecurity=True,
            string=_MISSING,
        ):
            return _blake2_object(
                cls,
                data,
                digest_size,
                key,
                salt,
                person,
                fanout,
                depth,
                leaf_size,
                node_offset,
                node_depth,
                inner_size,
                last_node,
                usedforsecurity,
                string,
            )

    else:

        def __new__(
            cls,
            data=b"",
            /,
            *,
            digest_size=_MISSING,
            key=b"",
            salt=b"",
            person=b"",
            fanout=1,
            depth=1,
            leaf_size=0,
            node_offset=0,
            node_depth=0,
            inner_size=0,
            last_node=False,
            usedforsecurity=True,
        ):
            return _blake2_object(
                cls,
                data,
                digest_size,
                key,
                salt,
                person,
                fanout,
                depth,
                leaf_size,
                node_offset,
                node_depth,
                inner_size,
                last_node,
                usedforsecurity,
            )


class blake2b(_Blake2):
    __slots__ = ()
    _algorithm = "blake2b"

    SALT_SIZE = BLAKE2B_SALT_SIZE
    PERSON_SIZE = BLAKE2B_PERSON_SIZE
    MAX_KEY_SIZE = BLAKE2B_MAX_KEY_SIZE
    MAX_DIGEST_SIZE = BLAKE2B_MAX_DIGEST_SIZE


class blake2s(_Blake2):
    __slots__ = ()
    _algorithm = "blake2s"

    SALT_SIZE = BLAKE2S_SALT_SIZE
    PERSON_SIZE = BLAKE2S_PERSON_SIZE
    MAX_KEY_SIZE = BLAKE2S_MAX_KEY_SIZE
    MAX_DIGEST_SIZE = BLAKE2S_MAX_DIGEST_SIZE
