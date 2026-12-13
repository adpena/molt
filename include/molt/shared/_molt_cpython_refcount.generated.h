/* @generated from runtime/runtime_abi.toml. CPython 3.15 GIL C-view prefix. */
#ifndef MOLT_CPYTHON_REFCNT_H
#define MOLT_CPYTHON_REFCNT_H

#include "_c_data_model.h"

#if SIZEOF_VOID_P == 8
#if defined(__BYTE_ORDER__) && (__BYTE_ORDER__ == __ORDER_BIG_ENDIAN__)
#define _MOLT_CPYTHON_REFCNT_FIELDS struct { uint16_t ob_flags; uint16_t ob_overflow; uint32_t ob_refcnt; };
#define _MOLT_CPYTHON_FLAGS_OFFSET 0u
#define _MOLT_CPYTHON_OVERFLOW_OFFSET 2u
#define _MOLT_CPYTHON_COUNT_OFFSET 4u
#elif defined(_WIN32) || (defined(__BYTE_ORDER__) && (__BYTE_ORDER__ == __ORDER_LITTLE_ENDIAN__))
#define _MOLT_CPYTHON_REFCNT_FIELDS struct { uint32_t ob_refcnt; uint16_t ob_overflow; uint16_t ob_flags; };
#define _MOLT_CPYTHON_COUNT_OFFSET 0u
#define _MOLT_CPYTHON_OVERFLOW_OFFSET 4u
#define _MOLT_CPYTHON_FLAGS_OFFSET 6u
#else
#error "Molt CPython ABI cannot determine the target byte order"
#endif
#define _MOLT_CPYTHON_COUNT_WIDTH 4u
#define _MOLT_CPYTHON_OVERFLOW_WIDTH 2u
#define _MOLT_CPYTHON_FLAGS_WIDTH 2u
#define _MOLT_CPYTHON_REFCNT_PREFIX union { int64_t ob_refcnt_full; _MOLT_CPYTHON_REFCNT_FIELDS };
#define _Py_STATIC_IMMORTAL_INITIAL_REFCNT INT64_C(0x00050000c0000000)
#define _Py_IMMORTAL_INITIAL_REFCNT ((Py_ssize_t)0xc0000000u)
#define _Py_IMMORTAL_MINIMUM_REFCNT ((Py_ssize_t)0x80000000u)
#define _MOLT_CPYTHON_REFCNT_INIT { _Py_STATIC_IMMORTAL_INITIAL_REFCNT }
#else
#define _MOLT_CPYTHON_REFCNT_PREFIX Py_ssize_t ob_refcnt;
#define _MOLT_CPYTHON_COUNT_OFFSET 0u
#define _MOLT_CPYTHON_COUNT_WIDTH SIZEOF_VOID_P
#define _Py_STATIC_IMMORTAL_INITIAL_REFCNT ((Py_ssize_t)0x70000000u)
#define _Py_IMMORTAL_INITIAL_REFCNT ((Py_ssize_t)0x50000000u)
#define _Py_IMMORTAL_MINIMUM_REFCNT ((Py_ssize_t)0x40000000u)
#define _MOLT_CPYTHON_REFCNT_INIT _Py_STATIC_IMMORTAL_INITIAL_REFCNT
#endif

#define _Py_IsImmortal(op) (((Py_ssize_t)((PyObject *)(op))->ob_refcnt) >= _Py_IMMORTAL_MINIMUM_REFCNT)
#define Py_IsImmortal(op) _Py_IsImmortal(op)
#define PyObject_HEAD_INIT(type) _MOLT_CPYTHON_REFCNT_INIT, (type),
#define PyVarObject_HEAD_INIT(type, size) PyObject_HEAD_INIT(type) (size),

#endif /* MOLT_CPYTHON_REFCNT_H */
