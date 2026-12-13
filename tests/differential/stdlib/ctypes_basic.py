# MOLT_ENV: MOLT_CAPABILITIES=ffi.unsafe
"""Purpose: differential coverage for ctypes basics and the scalar
constructors' numeric protocol (__float__, __index__, __int__, subclasses)."""

import ctypes


class Point(ctypes.Structure):
    _fields_ = [("x", ctypes.c_int), ("y", ctypes.c_int)]


p = Point(3, 4)
print(ctypes.sizeof(Point), p.x, p.y)
ptr = ctypes.pointer(p)
ptr.contents.x = 10
print(p.x)
arr = (ctypes.c_int * 3)(1, 2, 3)
print(list(arr))
print(ctypes.sizeof(arr))


class ConstFloat:
    def __init__(self, value):
        self.value_payload = value

    def __float__(self):
        return self.value_payload

    def __int__(self):
        return int(self.value_payload)


class IndexLike:
    def __index__(self):
        return 260


class IntOnly:
    def __int__(self):
        return 7


class Box:
    value = 3


class FloatSubclass(float):
    __slots__ = ("bits",)

    def __new__(cls, value):
        obj = super().__new__(cls, value)
        obj.bits = 99
        return obj


class IntSubclass(int):
    def __new__(cls, value):
        obj = super().__new__(cls, value)
        obj.bits = 77
        return obj


sub = FloatSubclass(2.25)
isub = IntSubclass(12)
print(ctypes.c_float(ConstFloat(1.5)).value)
print(ctypes.c_int8(IndexLike()).value)
print(type(sub).__name__)
print(float(sub))
print(float.__float__(sub))
print(ctypes.c_float(sub).value)
print(type(isub).__name__)
print(int(isub))
print(isub.bits)
print(ctypes.c_int(isub).value)
for value in (IntOnly(), Box(), 7.0):
    try:
        ctypes.c_int(value)
    except Exception as exc:
        print(type(exc).__name__)
    else:
        print("no-error")
