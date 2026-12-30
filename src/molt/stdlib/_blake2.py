"""Intrinsic-backed `_blake2` compatibility surface."""

from _hashlib import _Hash

_GIL_MINSIZE = 2048

BLAKE2B_MAX_DIGEST_SIZE = 64
BLAKE2B_MAX_KEY_SIZE = 64
BLAKE2B_SALT_SIZE = 16
BLAKE2B_PERSON_SIZE = 16

BLAKE2S_MAX_DIGEST_SIZE = 32
BLAKE2S_MAX_KEY_SIZE = 32
BLAKE2S_SALT_SIZE = 8
BLAKE2S_PERSON_SIZE = 8


class blake2b(_Hash):
    def __init__(
        self,
        data=b"",
        *,
        digest_size=BLAKE2B_MAX_DIGEST_SIZE,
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
        options = {
            "digest_size": digest_size,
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
        super().__init__("blake2b", data, options)


class blake2s(_Hash):
    def __init__(
        self,
        data=b"",
        *,
        digest_size=BLAKE2S_MAX_DIGEST_SIZE,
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
        options = {
            "digest_size": digest_size,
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
        super().__init__("blake2s", data, options)
