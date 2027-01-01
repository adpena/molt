"""Intrinsic-backed array for Molt."""

from __future__ import annotations

from collections.abc import MutableSequence

from _intrinsics import require_intrinsic as _require_intrinsic

_MOLT_ARRAY_DECLARE_BUFFER = _require_intrinsic("molt_array_declare_buffer")
_MOLT_ARRAY_NEW = _require_intrinsic("molt_array_new")
_MOLT_ARRAY_FROM_LIST = _require_intrinsic("molt_array_from_list")
_MOLT_ARRAY_APPEND = _require_intrinsic("molt_array_append")
_MOLT_ARRAY_BUFFER_INFO = _require_intrinsic("molt_array_buffer_info")
_MOLT_ARRAY_COUNT = _require_intrinsic("molt_array_count")
_MOLT_ARRAY_RICHCOMPARE = _require_intrinsic("molt_array_richcompare")
_MOLT_ARRAY_DELITEM = _require_intrinsic("molt_array_delitem")
_MOLT_ARRAY_EXTEND = _require_intrinsic("molt_array_extend")
_MOLT_ARRAY_FROMBYTES = _require_intrinsic("molt_array_frombytes")
_MOLT_ARRAY_GETITEM = _require_intrinsic("molt_array_getitem")
_MOLT_ARRAY_INDEX = _require_intrinsic("molt_array_index")
_MOLT_ARRAY_INSERT = _require_intrinsic("molt_array_insert")
_MOLT_ARRAY_ITEMSIZE = _require_intrinsic("molt_array_itemsize")
_MOLT_ARRAY_LEN = _require_intrinsic("molt_array_len")
_MOLT_ARRAY_POP = _require_intrinsic("molt_array_pop")
_MOLT_ARRAY_REPEAT = _require_intrinsic("molt_array_repeat")
_MOLT_ARRAY_REPEAT_IN_PLACE = _require_intrinsic("molt_array_repeat_in_place")
_MOLT_ARRAY_REMOVE = _require_intrinsic("molt_array_remove")
_MOLT_ARRAY_REVERSE = _require_intrinsic("molt_array_reverse")
_MOLT_ARRAY_SETITEM = _require_intrinsic("molt_array_setitem")
_MOLT_ARRAY_TOBYTES = _require_intrinsic("molt_array_tobytes")
_MOLT_ARRAY_TOLIST = _require_intrinsic("molt_array_tolist")
_MOLT_ARRAY_TYPECODE = _require_intrinsic("molt_array_typecode")

__all__ = ["array", "typecodes", "ArrayType"]

typecodes: str = "bBuhHiIlLqQfd"


class array:
    """array(typecode [, initializer]) -> array

    Return a new array whose items are restricted by typecode, and
    initialized from the optional initializer value, which must be a
    list, a bytes-like object, or iterable over elements of the
    appropriate type.
    """

    def __init__(self, typecode: str, initializer=None) -> None:
        if not isinstance(typecode, str) or len(typecode) != 1:
            raise TypeError(
                "array() argument 1 must be a unicode character, not "
                + type(typecode).__name__
            )
        if typecode not in typecodes:
            raise ValueError(
                "bad typecode (must be b, B, u, h, H, i, I, l, L, q, Q, f, or d)"
            )
        if initializer is not None:
            if isinstance(initializer, (list, tuple)):
                self._handle = _MOLT_ARRAY_FROM_LIST(typecode, list(initializer))
            elif isinstance(initializer, (bytes, bytearray)):
                self._handle = _MOLT_ARRAY_NEW(typecode)
                _MOLT_ARRAY_FROMBYTES(self._handle, initializer)
            else:
                self._handle = _MOLT_ARRAY_FROM_LIST(typecode, list(initializer))
        else:
            self._handle = _MOLT_ARRAY_NEW(typecode)

    @property
    def typecode(self) -> str:
        """The typecode character used to create the array."""
        return _MOLT_ARRAY_TYPECODE(self._handle)

    @property
    def itemsize(self) -> int:
        """The length in bytes of one array item."""
        return _MOLT_ARRAY_ITEMSIZE(self._handle)

    def append(self, v) -> None:
        """Append new value v to the end of the array."""
        _MOLT_ARRAY_APPEND(self._handle, v)

    def buffer_info(self) -> tuple:
        """Return a tuple (address, length) giving the current memory address
        and the length in elements of the buffer."""
        return _MOLT_ARRAY_BUFFER_INFO(self._handle)

    def count(self, v) -> int:
        """Return number of occurrences of v in the array."""
        return _MOLT_ARRAY_COUNT(self._handle, v)

    def extend(self, items) -> None:
        """Append items to the end of the array."""
        if isinstance(items, array):
            _MOLT_ARRAY_EXTEND(self._handle, items.tolist())
        elif isinstance(items, (list, tuple)):
            _MOLT_ARRAY_EXTEND(self._handle, list(items))
        else:
            _MOLT_ARRAY_EXTEND(self._handle, list(items))

    def frombytes(self, data: bytes) -> None:
        """Appends items from the bytes object."""
        _MOLT_ARRAY_FROMBYTES(self._handle, data)

    def index(self, v) -> int:
        """Return index of first occurrence of v in the array."""
        return _MOLT_ARRAY_INDEX(self._handle, v)

    def insert(self, i: int, v) -> None:
        """Insert a new item v into the array before position i."""
        _MOLT_ARRAY_INSERT(self._handle, i, v)

    def pop(self, i: int = -1):
        """Remove the item with the index i from the array and return it."""
        return _MOLT_ARRAY_POP(self._handle, i)

    @classmethod
    def _from_handle(cls, handle):
        obj = cls.__new__(cls)
        obj._handle = handle
        return obj

    def __mul__(self, count):
        return type(self)._from_handle(_MOLT_ARRAY_REPEAT(self._handle, count))

    def __rmul__(self, count):
        return type(self)._from_handle(_MOLT_ARRAY_REPEAT(self._handle, count))

    def __imul__(self, count):
        _MOLT_ARRAY_REPEAT_IN_PLACE(self._handle, count)
        return self

    def remove(self, v) -> None:
        """Remove the first occurrence of v in the array."""
        _MOLT_ARRAY_REMOVE(self._handle, v)

    def reverse(self) -> None:
        """Reverse the order of the items in the array."""
        _MOLT_ARRAY_REVERSE(self._handle)

    def tobytes(self) -> bytes:
        """Convert the array to an array of machine values and return the
        bytes representation."""
        return _MOLT_ARRAY_TOBYTES(self._handle)

    def tolist(self) -> list:
        """Convert array to an ordinary list with the same items."""
        return _MOLT_ARRAY_TOLIST(self._handle)

    def __lt__(self, other):
        if not isinstance(other, array):
            return NotImplemented
        return _MOLT_ARRAY_RICHCOMPARE(self._handle, other._handle, 0)

    def __le__(self, other):
        if not isinstance(other, array):
            return NotImplemented
        return _MOLT_ARRAY_RICHCOMPARE(self._handle, other._handle, 1)

    def __eq__(self, other):
        if not isinstance(other, array):
            return NotImplemented
        return _MOLT_ARRAY_RICHCOMPARE(self._handle, other._handle, 2)

    def __ne__(self, other):
        if not isinstance(other, array):
            return NotImplemented
        return _MOLT_ARRAY_RICHCOMPARE(self._handle, other._handle, 3)

    def __gt__(self, other):
        if not isinstance(other, array):
            return NotImplemented
        return _MOLT_ARRAY_RICHCOMPARE(self._handle, other._handle, 4)

    def __ge__(self, other):
        if not isinstance(other, array):
            return NotImplemented
        return _MOLT_ARRAY_RICHCOMPARE(self._handle, other._handle, 5)

    def __len__(self) -> int:
        return _MOLT_ARRAY_LEN(self._handle)

    def __getitem__(self, index):
        out = _MOLT_ARRAY_GETITEM(self._handle, index)
        if isinstance(index, slice):
            return type(self)._from_handle(out)
        return out

    def __setitem__(self, index, value) -> None:
        if isinstance(index, slice):
            if not isinstance(value, array):
                name = type(value).__name__
                raise TypeError(
                    'can only assign array (not "' + name + '") to array slice'
                )
            _MOLT_ARRAY_SETITEM(self._handle, index, value._handle)
            return
        _MOLT_ARRAY_SETITEM(self._handle, index, value)

    def __delitem__(self, index) -> None:
        _MOLT_ARRAY_DELITEM(self._handle, index)

    def __repr__(self) -> str:
        tc = self.typecode
        items = self.tolist()
        if tc == "u":
            return f"array('{tc}', {items!r})"
        return f"array('{tc}', {items!r})"


_MOLT_ARRAY_DECLARE_BUFFER(array)

ArrayType = array

# As `array_modexec` of CPython: the module imports `collections.abc`.
MutableSequence.register(array)
del MutableSequence

globals().pop("_require_intrinsic", None)
