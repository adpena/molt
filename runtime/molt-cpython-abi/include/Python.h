/*
 * Python.h — Molt CPython ABI compatibility header (SECONDARY).
 *
 * WARNING: This is NOT the canonical Molt Python.h header. Most users should
 * use the top-level header instead:
 *
 *   cc -I include myext.c          (uses include/Python.h -> include/molt/Python.h)
 *
 * This header provides the linked declaration surface. Object and numeric
 * scalar, module-definition, and C-callable layouts and entry points are
 * shared with include/molt/Python.h through include/molt/shared; the headers
 * differ only in how the remaining operations are transported.
 *
 * If you are unsure which to use, use the top-level one:
 *   cc -O2 -shared -fPIC -I include myext.c -o _myext.so
 *
 * Extensions compiled against THIS header link to the image that owns both
 * the Molt runtime and CPython ABI. On Windows, define
 * MOLT_CPYTHON_ABI_SHARED=1 when importing C-API data from that DLL.
 *
 * Add include/molt/shared as a second include root (source or installed).
 * CPython 3.15 GIL layouts use the shared ABI authority for the target C
 * data model.
 */
#pragma once
#ifndef Py_PYTHON_H
#define Py_PYTHON_H

#ifndef _POSIX_C_SOURCE
#define _POSIX_C_SOURCE 200809L
#endif
#ifndef _GNU_SOURCE
#define _GNU_SOURCE 1
#endif

#include <assert.h>
#include <ctype.h>
#include <errno.h>
#include <math.h>
#include <stdarg.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/types.h>
#include <_c_data_model.h>
#include <_c_api_linkage.h>

#ifndef PyAPI_FUNC
#define PyAPI_FUNC(RTYPE) extern RTYPE
#endif
#define MOLT_CPYTHON_ABI 1
/*
 * Source-recompiled extensions sometimes vendor pythoncapi-compat to emulate
 * newer CPython APIs with static CPython-private field access. The Molt ABI
 * owns that surface as linkable primitives instead, so those vendored polyfills
 * must not create a duplicate local authority.
 */
#ifndef PYTHONCAPI_COMPAT
#define PYTHONCAPI_COMPAT 1
#define MOLT_CPYTHON_ABI_OWNS_PYTHONCAPI_COMPAT 1
#endif

#ifdef __cplusplus
extern "C" {
#endif

/* ── Version ──────────────────────────────────────────────────────────────── */

#include <_molt_python_version.generated.h>

#define CO_OPTIMIZED 0x0001
#define CO_NEWLOCALS 0x0002
#define CO_VARARGS 0x0004
#define CO_VARKEYWORDS 0x0008
#define CO_GENERATOR 0x0020
#define CO_COROUTINE 0x0080
#define CO_ASYNC_GENERATOR 0x0200

/* ── Primitive types ──────────────────────────────────────────────────────── */

typedef intptr_t Py_ssize_t;
typedef intptr_t Py_hash_t;
typedef size_t  Py_uhash_t;
typedef int64_t PY_INT64_T;
typedef uint64_t PY_UINT64_T;
typedef wchar_t Py_UNICODE;
typedef uintptr_t Py_uintptr_t;
typedef intptr_t Py_intptr_t;

#define Py_USING_UNICODE 1

#define PY_LONG_LONG long long

#define PY_SSIZE_T_MAX  ((Py_ssize_t)(((size_t)-1)>>1))
#define PY_SSIZE_T_MIN  (-PY_SSIZE_T_MAX - 1)

#define Py_ASNATIVEBYTES_DEFAULTS -1
#define Py_ASNATIVEBYTES_BIG_ENDIAN 0
#define Py_ASNATIVEBYTES_LITTLE_ENDIAN 1
#define Py_ASNATIVEBYTES_NATIVE_ENDIAN 3
#define Py_ASNATIVEBYTES_UNSIGNED_BUFFER 4
#define Py_ASNATIVEBYTES_REJECT_NEGATIVE 8
#define Py_ASNATIVEBYTES_ALLOW_INDEX 16

/* ── Forward declarations ─────────────────────────────────────────────────── */

#include <_numeric_scalar_abi.h>
#include <_molt_cpython_source_records.generated.h>
#include <_molt_cpython_inspection.generated.h>
#include <_molt_cpython_unicode.generated.h>

/* ── Ob_refcnt / Ob_type helpers ──────────────────────────────────────────── */

/* ── PyObject ─────────────────────────────────────────────────────────────── */

/* ── Function pointer typedefs ────────────────────────────────────────────── */

#include <_type_abi.h>
#include <_molt_capsule_abi.generated.h>
#include <_sequence_abi.h>
#include <_sequence_exports.h>
#include <_container_exports.h>
#include <_call_exports.h>

/* ── Number / Sequence / Mapping protocol structs ────────────────────────── */

#include <_buffer_abi.h>

#ifndef Py_ABS
#define Py_ABS(x) ((x) >= 0 ? (x) : -(x))
#endif
#ifndef Py_MIN
#define Py_MIN(x, y) (((x) > (y)) ? (y) : (x))
#endif
#ifndef Py_MAX
#define Py_MAX(x, y) (((x) > (y)) ? (x) : (y))
#endif
#ifndef _Py_STATIC_CAST
#ifdef __cplusplus
#define _Py_STATIC_CAST(type, expr) static_cast<type>(expr)
#else
#define _Py_STATIC_CAST(type, expr) ((type)(expr))
#endif
#endif
#ifndef Py_SAFE_DOWNCAST
#ifdef Py_DEBUG
#define Py_SAFE_DOWNCAST(VALUE, WIDE, NARROW) \
    (assert(_Py_STATIC_CAST(WIDE, _Py_STATIC_CAST(NARROW, (VALUE))) == (VALUE)), \
     _Py_STATIC_CAST(NARROW, (VALUE)))
#else
#define Py_SAFE_DOWNCAST(VALUE, WIDE, NARROW) _Py_STATIC_CAST(NARROW, (VALUE))
#endif
#endif
#define Py_CHARMASK(c) ((unsigned char)((c) & 0xff))

#include <_molt_cpython_bytearray.generated.h>
#include <_molt_cpython_dict.generated.h>

/* The runtime owns mappingproxy semantics; C receives an opaque bridge view. */
typedef PyObject PyDictProxyObject;

/* GenericAlias is opaque; Py_GenericAlias returns the runtime-owned view. */

/* PyMethodDef, call conventions, and concrete callable layouts are shared. */

#include <_molt_cpython_thread_state.generated.h>

#include <_gil_state_abi.h>

#include <_molt_cpython_exceptions.generated.h>

#include <_descriptor_abi.h>
#include <_descriptor_exports.h>

#include <_type_spec_abi.h>

/* PyModuleDef and its initializer are shared with the source header. */
#include <_module_definition_abi.h>

#include <_module_callable_exports.h>
#include <_exception_attribute_exports.h>

/* ── PyMODINIT_FUNC ───────────────────────────────────────────────────────── */

/* The source and linked ABI headers share one platform export contract. */
#include <_module_init_export.h>
#define PyMODINIT_FUNC MOLT_PYMODINIT_FUNC

/* ── Singleton singletons ─────────────────────────────────────────────────── */

PyAPI_DATA(PyObject) Py_None;
PyAPI_DATA(PyLongObject) _Py_TrueStruct;
PyAPI_DATA(PyLongObject) _Py_FalseStruct;
PyAPI_DATA(PyObject) Py_NotImplementedSentinel;
PyAPI_DATA(PyObject) Py_EllipsisObject;

PyAPI_DATA(PyTypeObject) PyLong_Type;
PyAPI_DATA(PyTypeObject) PyFloat_Type;
PyAPI_DATA(PyTypeObject) PyComplex_Type;
PyAPI_DATA(PyTypeObject) PyUnicode_Type;
PyAPI_DATA(PyTypeObject) PyBytes_Type;
PyAPI_DATA(PyTypeObject) PyByteArray_Type;
PyAPI_DATA(PyTypeObject) PyBool_Type;
PyAPI_DATA(PyTypeObject) PyDictProxy_Type;
PyAPI_DATA(PyTypeObject) Py_GenericAliasType;
PyAPI_DATA(PyTypeObject) PyMemoryView_Type;
PyAPI_DATA(PyTypeObject) PyRange_Type;
PyAPI_DATA(PyTypeObject) PyType_Type;
PyAPI_DATA(PyTypeObject) PyBaseObject_Type;
PyAPI_DATA(PyTypeObject) PyNone_Type;
PyAPI_DATA(PyTypeObject) PyNotImplemented_Type;
PyAPI_DATA(PyTypeObject) PyEllipsis_Type;
PyAPI_DATA(PyTypeObject) PyCapsule_Type;
PyAPI_DATA(PyTypeObject) PyTraceBack_Type;

#define Py_None  (&Py_None)
#define Py_True  ((PyObject *)&_Py_TrueStruct)
#define Py_False ((PyObject *)&_Py_FalseStruct)
#define Py_NotImplemented (&Py_NotImplementedSentinel)
#define Py_Ellipsis (&Py_EllipsisObject)

/* ── Refcount macros ──────────────────────────────────────────────────────── */

extern void Py_INCREF(PyObject *op);
extern void Py_DECREF(PyObject *op);
extern void _Py_Dealloc(PyObject *op);
extern PyObject *Py_NewRef(PyObject *op);
extern PyObject *Py_XNewRef(PyObject *op);

#ifndef _PyObject_CAST
#define _PyObject_CAST(op) ((PyObject *)(op))
#endif

#ifndef Py_NewRef
#define Py_NewRef(op) Py_NewRef(_PyObject_CAST(op))
#endif

#ifndef Py_XNewRef
#define Py_XNewRef(op) Py_XNewRef(_PyObject_CAST(op))
#endif

#define Py_INCREF(op) Py_INCREF((PyObject *)(op))
#define Py_DECREF(op) Py_DECREF((PyObject *)(op))
#define Py_XINCREF(op) do { if ((op) != NULL) Py_INCREF((PyObject *)(op)); } while(0)
#define Py_XDECREF(op) do { if ((op) != NULL) Py_DECREF((PyObject *)(op)); } while(0)

#define Py_SETREF(dst, src) do {          \
    PyObject *_py_tmp = (PyObject *)(dst); \
    (dst) = (src);                         \
    Py_DECREF(_py_tmp);                    \
} while(0)

#define Py_XSETREF(dst, src) do {         \
    PyObject *_py_tmp = (PyObject *)(dst); \
    (dst) = (src);                         \
    Py_XDECREF(_py_tmp);                   \
} while(0)

#define Py_CLEAR(op) do {          \
    PyObject *_py_tmp = (PyObject *)(op); \
    if (_py_tmp != NULL) {          \
        (op) = NULL;                \
        Py_DECREF(_py_tmp);         \
    }                               \
} while(0)

#define Py_IS_TYPE(ob, type) (Py_TYPE(ob) == (type))
#define Py_Is(x, y) ((x) == (y))
#define Py_IsNone(ob) Py_Is((ob), Py_None)
#define Py_IsTrue(ob) Py_Is((ob), Py_True)
#define Py_IsFalse(ob) Py_Is((ob), Py_False)


/* ── Return helpers ───────────────────────────────────────────────────────── */

#define Py_RETURN_NONE                \
    do { Py_INCREF(Py_None); return Py_None; } while(0)

#define Py_RETURN_TRUE                \
    do { Py_INCREF(Py_True); return Py_True; } while(0)

#define Py_RETURN_FALSE               \
    do { Py_INCREF(Py_False); return Py_False; } while(0)

#define Py_RETURN_NOTIMPLEMENTED      \
    do { Py_INCREF(Py_NotImplemented); return Py_NotImplemented; } while(0)

/* ── Numeric comparison ops ───────────────────────────────────────────────── */


/* ── API declarations ─────────────────────────────────────────────────────── */

/* Object / type */
#include <_typeobject_exports.h>
#include <_object_observation_exports.h>
extern PyObject *PyType_GenericAlloc(PyTypeObject *tp, Py_ssize_t nitems);
extern PyObject *PyType_GenericNew(PyTypeObject *tp, PyObject *args, PyObject *kwds);
extern PyObject    *_PyType_Lookup      (PyTypeObject *tp, PyObject *name);
extern PyTypeObject *molt_cpython_abi_type_canonicalize(uint32_t kind, PyTypeObject *type_obj);
extern PyObject    *PyObject_ASCII      (PyObject *op);
extern int          PyObject_Print      (PyObject *op, FILE *fp, int flags);
extern PyObject    *Py_GenericAlias     (PyObject *origin, PyObject *args);
extern int          PyObject_AsFileDescriptor(PyObject *op);
extern PyObject  **_PyObject_GetDictPtr(PyObject *op);
extern void         _PyObject_ClearManagedDict(PyObject *op);
extern int          _PyObject_VisitManagedDict(PyObject *op, visitproc visit, void *arg);
extern void         PyObject_ClearWeakRefs(PyObject *op);
extern int          _PyObject_LookupAttr(PyObject *op, PyObject *name, PyObject **result);

#define Py_VISIT(op) do { if ((op) && visit((PyObject *)(op), arg)) return -1; } while (0)

/* Integer */
extern PyObject *PyLong_FromLong         (long v);
extern PyObject *PyLong_FromLongLong     (long long v);
extern PyObject *PyLong_FromSsize_t      (Py_ssize_t v);
extern PyObject *PyLong_FromSize_t       (size_t v);
extern PyObject *PyLong_FromDouble       (double v);
extern PyObject *PyLong_FromString       (const char *str, char **pend, int base);
extern PyObject *PyLong_FromUnicodeObject(PyObject *u, int base);
extern PyObject *PyLong_FromUnsignedLong (unsigned long v);
extern PyObject *PyLong_FromUnsignedLongLong(unsigned long long v);
extern PyObject *PyLong_FromVoidPtr      (void *p);
extern long      PyLong_AsLong           (PyObject *op);
extern long      PyLong_AsLongAndOverflow(PyObject *op, int *overflow);
extern long long PyLong_AsLongLong       (PyObject *op);
extern long long PyLong_AsLongLongAndOverflow(PyObject *op, int *overflow);
extern int       PyLong_IsZero           (PyObject *op);
extern double    PyLong_AsDouble         (PyObject *op);
extern Py_ssize_t PyLong_AsSsize_t       (PyObject *op);
extern size_t    PyLong_AsSize_t         (PyObject *op);
extern unsigned long PyLong_AsUnsignedLong(PyObject *op);
extern unsigned long long PyLong_AsUnsignedLongLong(PyObject *op);
extern unsigned long PyLong_AsUnsignedLongMask(PyObject *op);
extern unsigned long long PyLong_AsUnsignedLongLongMask(PyObject *op);
extern void     *PyLong_AsVoidPtr        (PyObject *op);
extern Py_ssize_t PyLong_AsNativeBytes   (PyObject *op, void *buffer, Py_ssize_t n_bytes, int flags);
extern PyObject *PyLong_FromNativeBytes  (const void *buffer, size_t n_bytes, int flags);
extern PyObject *PyLong_FromUnsignedNativeBytes(const void *buffer, size_t n_bytes, int flags);
extern int       PyLong_Check            (PyObject *op);
extern int       _PyLong_AsInt           (PyObject *op);
extern int       PyLong_AsInt            (PyObject *op);
extern PyObject *_PyLong_FromByteArray   (const unsigned char *bytes, size_t n, int little_endian, int is_signed);
/* CPython 3.13 added `with_exceptions`. An earlier target always raises. */
extern int _PyLong_AsByteArray(PyLongObject *v, unsigned char *bytes, size_t n, int little_endian, int is_signed, int with_exceptions);
#if PY_VERSION_HEX < 0x030d0000
#define _PyLong_AsByteArray(v, bytes, n, little_endian, is_signed) \
    _PyLong_AsByteArray((v), (bytes), (n), (little_endian), (is_signed), 1)
#endif
extern int       _PyLong_Sign            (PyObject *op);
extern size_t    _PyLong_NumBits         (PyObject *op);
extern int       PyUnstable_Long_IsCompact(const PyLongObject *op);
extern Py_ssize_t PyUnstable_Long_CompactValue(const PyLongObject *op);
extern int       _PyLong_Size_t_Converter(PyObject *op, void *out);
extern int       _PyLong_UnsignedShort_Converter(PyObject *op, void *out);
extern int       _PyLong_UnsignedInt_Converter(PyObject *op, void *out);
extern int       _PyLong_UnsignedLong_Converter(PyObject *op, void *out);
extern int       _PyLong_UnsignedLongLong_Converter(PyObject *op, void *out);
extern PyObject *PyLong_GetInfo          (void);

extern int PyLong_CheckExact(PyObject *op);

/* Float */
extern PyObject *PyFloat_FromDouble (double v);
extern PyObject *PyFloat_FromString (PyObject *v);
extern double    PyFloat_AsDouble   (PyObject *op);
extern int       PyFloat_Check      (PyObject *op);
extern double    PyFloat_GetMax     (void);
extern double    PyFloat_GetMin     (void);
extern PyObject *PyFloat_GetInfo    (void);
extern int       PyFloat_Pack2      (double x, char *p, int le);
extern int       PyFloat_Pack4      (double x, char *p, int le);
extern int       PyFloat_Pack8      (double x, char *p, int le);
extern double    PyFloat_Unpack2    (const char *p, int le);
extern double    PyFloat_Unpack4    (const char *p, int le);
extern double    PyFloat_Unpack8    (const char *p, int le);
extern Py_hash_t _Py_HashDouble     (PyObject *inst, double v);
#define PyFloat_AS_DOUBLE(op) PyFloat_AsDouble((PyObject *)(op))
extern int PyFloat_CheckExact(PyObject *op);

/* Complex */
extern PyObject   *PyComplex_FromDoubles(double real, double imag);
extern PyObject   *PyComplex_FromCComplex(Py_complex value);
extern Py_complex  PyComplex_AsCComplex(PyObject *op);
extern double      PyComplex_RealAsDouble(PyObject *op);
extern double      PyComplex_ImagAsDouble(PyObject *op);
extern int       PyComplex_Check    (PyObject *op);
extern Py_complex _Py_c_sum         (Py_complex a, Py_complex b);
extern Py_complex _Py_c_diff        (Py_complex a, Py_complex b);
extern Py_complex _Py_c_neg         (Py_complex a);
extern Py_complex _Py_c_prod        (Py_complex a, Py_complex b);
extern Py_complex _Py_c_quot        (Py_complex a, Py_complex b);
extern Py_complex _Py_c_pow         (Py_complex a, Py_complex b);
extern double     _Py_c_abs         (Py_complex a);
extern int PyComplex_CheckExact(PyObject *op);

/* Bool */
extern PyObject *PyBool_FromLong (long v);
extern int       PyBool_Check    (PyObject *op);

/* Unicode / str */
extern PyObject    *PyUnicode_FromString          (const char *s);
extern PyObject    *PyUnicode_FromStringAndSize   (const char *s, Py_ssize_t size);
extern PyObject    *PyUnicode_FromObject          (PyObject *obj);
extern PyObject    *PyUnicode_New                 (Py_ssize_t size, Py_UCS4 maxchar);
extern const char  *PyUnicode_AsUTF8              (PyObject *op);
extern PyObject    *PyUnicode_AsUTF8String        (PyObject *op);
extern PyObject    *PyUnicode_AsASCIIString       (PyObject *op);
extern PyObject    *PyUnicode_AsLatin1String      (PyObject *op);
extern const char  *PyUnicode_AsUTF8AndSize       (PyObject *op, Py_ssize_t *size);
extern int          PyUnicode_Check               (PyObject *op);
extern int          PyUnicode_CompareWithASCIIString(PyObject *op, const char *s);
extern PyObject    *PyUnicode_FromKindAndData     (int kind, const void *buffer, Py_ssize_t size);
extern Py_UCS4     *PyUnicode_AsUCS4              (PyObject *unicode, Py_UCS4 *target, Py_ssize_t targetsize, int copy_null);
extern Py_UCS4     *PyUnicode_AsUCS4Copy          (PyObject *unicode);
extern int          PyUnicode_Compare             (PyObject *left, PyObject *right);
extern PyObject    *PyUnicode_Concat              (PyObject *left, PyObject *right);
extern PyObject    *PyUnicode_Join                (PyObject *separator, PyObject *seq);
extern PyObject    *PyUnicode_Format              (PyObject *format, PyObject *args);
extern Py_ssize_t   PyUnicode_FindChar            (PyObject *unicode, Py_UCS4 ch, Py_ssize_t start, Py_ssize_t end, int direction);
extern Py_ssize_t   PyUnicode_Tailmatch          (PyObject *str, PyObject *substr, Py_ssize_t start, Py_ssize_t end, int direction);
extern PyObject    *PyUnicode_Replace            (PyObject *str, PyObject *substr, PyObject *repl, Py_ssize_t maxcount);
extern PyObject    *PyUnicode_Substring          (PyObject *str, Py_ssize_t start, Py_ssize_t end);
extern int          PyUnicode_Contains           (PyObject *container, PyObject *element);
extern PyObject    *PyUnicode_Decode              (const char *s, Py_ssize_t size, const char *encoding, const char *errors);
extern PyObject    *PyUnicode_DecodeUTF8          (const char *s, Py_ssize_t size, const char *errors);
extern PyObject    *PyUnicode_DecodeLatin1        (const char *s, Py_ssize_t size, const char *errors);
extern PyObject    *PyUnicode_DecodeASCII         (const char *s, Py_ssize_t size, const char *errors);
extern PyObject    *PyUnicode_DecodeUTF16         (const char *s, Py_ssize_t size, const char *errors, int *byteorder);
extern PyObject    *PyUnicode_FromOrdinal         (int ordinal);
extern PyObject    *PyUnicode_FromEncodedObject   (PyObject *obj, const char *encoding, const char *errors);
extern PyObject    *PyUnicode_AsEncodedString     (PyObject *unicode, const char *encoding, const char *errors);
extern PyObject    *PyUnicode_FromFormat          (const char *format, ...);
extern PyObject    *PyUnicode_FromFormatV         (const char *format, va_list vargs);
extern void         PyUnicode_InternInPlace       (PyObject **p);
extern PyObject    *PyUnicode_InternFromString    (const char *s);
extern Py_UCS4      PyUnicode_ReadChar            (PyObject *unicode, Py_ssize_t index);

extern int PyUnicode_CheckExact(PyObject *op);
extern unsigned int molt_capi_unicode_kind(PyObject *op);
extern void *molt_capi_unicode_data(PyObject *op);
extern Py_UCS4 molt_capi_unicode_maxchar(PyObject *op);
extern int PyUnicode_WriteChar(PyObject *op, Py_ssize_t index, Py_UCS4 character);
#define PyUnicode_KIND(op) molt_capi_unicode_kind((PyObject *)(op))
#define PyUnicode_DATA(op) molt_capi_unicode_data((PyObject *)(op))
#define PyUnicode_1BYTE_DATA(op) ((Py_UCS1 *)PyUnicode_DATA(op))
#define PyUnicode_2BYTE_DATA(op) ((Py_UCS2 *)PyUnicode_DATA(op))
#define PyUnicode_4BYTE_DATA(op) ((Py_UCS4 *)PyUnicode_DATA(op))
#define PyUnicode_READ_CHAR(op, index) PyUnicode_READ(PyUnicode_KIND(op), PyUnicode_DATA(op), (index))
#define PyUnicode_IS_READY(op) ((void)(op), 1)
#define PyUnicode_READY(op) ((void)(op), 0)
#define PyUnicode_MAX_CHAR_VALUE(op) molt_capi_unicode_maxchar((PyObject *)(op))
extern int _PyUnicode_IsLowercase(Py_UCS4 ch);
extern int _PyUnicode_IsUppercase(Py_UCS4 ch);
extern int _PyUnicode_IsTitlecase(Py_UCS4 ch);
extern int _PyUnicode_IsWhitespace(const Py_UCS4 ch);
extern int _PyUnicode_IsLinebreak(const Py_UCS4 ch);
extern int _PyUnicode_IsDecimalDigit(Py_UCS4 ch);
extern int _PyUnicode_IsDigit(Py_UCS4 ch);
extern int _PyUnicode_IsNumeric(Py_UCS4 ch);
extern int _PyUnicode_IsPrintable(Py_UCS4 ch);
extern int _PyUnicode_IsAlpha(Py_UCS4 ch);

static inline int Py_UNICODE_ISSPACE(Py_UCS4 ch) {
    if (ch < 128U) {
        return ch == 0x20U || (ch >= 0x09U && ch <= 0x0dU) || (ch >= 0x1cU && ch <= 0x1fU);
    }
    return _PyUnicode_IsWhitespace(ch);
}

#define Py_UNICODE_ISLOWER(ch) _PyUnicode_IsLowercase((Py_UCS4)(ch))
#define Py_UNICODE_ISUPPER(ch) _PyUnicode_IsUppercase((Py_UCS4)(ch))
#define Py_UNICODE_ISTITLE(ch) _PyUnicode_IsTitlecase((Py_UCS4)(ch))
#define Py_UNICODE_ISLINEBREAK(ch) _PyUnicode_IsLinebreak((Py_UCS4)(ch))
#define Py_UNICODE_ISDECIMAL(ch) _PyUnicode_IsDecimalDigit((Py_UCS4)(ch))
#define Py_UNICODE_ISDIGIT(ch) _PyUnicode_IsDigit((Py_UCS4)(ch))
#define Py_UNICODE_ISNUMERIC(ch) _PyUnicode_IsNumeric((Py_UCS4)(ch))
#define Py_UNICODE_ISPRINTABLE(ch) _PyUnicode_IsPrintable((Py_UCS4)(ch))
#define Py_UNICODE_ISALPHA(ch) _PyUnicode_IsAlpha((Py_UCS4)(ch))
static inline int Py_UNICODE_ISALNUM(Py_UCS4 ch) {
    return Py_UNICODE_ISALPHA(ch)
        || Py_UNICODE_ISDECIMAL(ch)
        || Py_UNICODE_ISDIGIT(ch)
        || Py_UNICODE_ISNUMERIC(ch);
}

/* Bytearray */
extern PyObject *PyByteArray_FromStringAndSize(const char *s, Py_ssize_t len);
extern int       PyByteArray_Check(PyObject *op);
extern char     *PyByteArray_AsString(PyObject *op);
extern Py_ssize_t PyByteArray_Size(PyObject *op);

#define PyByteArray_AS_STRING(op) PyByteArray_AsString((PyObject *)(op))
#define PyByteArray_GET_SIZE(op) PyByteArray_Size((PyObject *)(op))
extern int PyByteArray_CheckExact(PyObject *op);

#include <_buffer_exports.h>

/* Abstract sequence protocol */


/* Slice */

/* List */

/* Tuple */

/* Set */

/* Dict */

/* Module and state entry points come from _module_callable_exports.h. */

/* Errors */
extern int32_t   molt_err_pending (void);
extern PyObject *PyErr_Format     (PyObject *exc_type, const char *format, ...);
extern PyObject *PyErr_SetFromErrno(PyObject *exc_type);
extern int       PyException_SetTraceback(PyObject *exc, PyObject *tb);
extern PyObject *PyException_GetCause(PyObject *exc);
extern void      PyException_SetContext(PyObject *exc, PyObject *context);
extern void      PyException_SetCause(PyObject *exc, PyObject *cause);
extern PyObject *PyException_GetContext(PyObject *exc);
extern PyObject *PyException_GetArgs(PyObject *exc);
extern void      PyException_SetArgs(PyObject *exc, PyObject *args);
extern PyObject *PyErr_FormatV   (PyObject *exc_type, const char *format, va_list vargs);
extern void      PyErr_FormatUnraisable(const char *format, ...);
extern void      PyErr_WriteUnraisable(PyObject *obj);
extern int       PyErr_CheckSignals(void);
extern void      PyErr_SetInterrupt(void);
extern int       PyErr_SetInterruptEx(int signum);
extern int       PyOS_InterruptOccurred(void);
extern PyObject *PyException_GetTraceback(PyObject *exc);

/* System, import, memory, and process-fatal ABI */
extern PyObject *PySys_GetObject       (const char *name);
extern void      PySys_WriteStderr     (const char *format, ...);
extern const char *Py_GetVersion       (void);
extern PyObject *PyImport_ImportModule (const char *name);
extern PyObject *PyImport_AddModule    (const char *name);
extern PyObject *PyImport_GetModuleDict(void);
extern PyObject *PyImport_GetModule(PyObject *name);
extern PyObject *PyImport_ImportModuleLevel(const char *name, PyObject *globals, PyObject *locals, PyObject *fromlist, int level);
extern PyObject *PyImport_ImportModuleLevelObject(PyObject *name, PyObject *globals, PyObject *locals, PyObject *fromlist, int level);
extern PyObject *PyImport_Import(PyObject *name);
extern void     *PyMem_Malloc          (size_t size);
extern void     *PyMem_Calloc          (size_t nelem, size_t elsize);
extern void     *PyMem_Realloc         (void *ptr, size_t new_size);
extern void      PyMem_Free            (void *ptr);
extern void     *PyMem_RawMalloc       (size_t size);
extern void     *PyMem_RawCalloc       (size_t nelem, size_t elsize);
extern void     *PyMem_RawRealloc      (void *ptr, size_t new_size);
extern void      PyMem_RawFree         (void *ptr);
extern PyObject *PyObject_Init         (PyObject *op, PyTypeObject *typeobj);
extern PyVarObject *PyObject_InitVar   (PyVarObject *op, PyTypeObject *typeobj, Py_ssize_t size);
extern PyObject *_PyObject_New         (PyTypeObject *typeobj);
extern PyVarObject *_PyObject_NewVar   (PyTypeObject *typeobj, Py_ssize_t nitems);
extern int       PyObject_CallFinalizerFromDealloc(PyObject *op);
extern void      Py_FatalError         (const char *message);
extern int       Py_EnterRecursiveCall (const char *where);
extern void      Py_LeaveRecursiveCall (void);

#define PyObject_INIT(op, typeobj) PyObject_Init((PyObject *)(op), (typeobj))
#define PyObject_INIT_VAR(op, typeobj, size) PyObject_InitVar((PyVarObject *)(op), (typeobj), (size))
#define PyObject_New(type, typeobj) ((type *)_PyObject_New((typeobj)))
#define PyObject_NewVar(type, typeobj, nitems) ((type *)_PyObject_NewVar((typeobj), (nitems)))
#include <_gc_exports.h>
/* Extensions store these functions in type slots, so each name is a function. */
extern void *PyObject_Malloc(size_t size);
extern void *PyObject_Calloc(size_t nelem, size_t elsize);
extern void *PyObject_Realloc(void *ptr, size_t new_size);
extern void PyObject_Free(void *ptr);
#define PyObject_Del PyObject_Free
#define PyObject_MALLOC PyObject_Malloc
#define PyObject_CALLOC PyObject_Calloc
#define PyObject_REALLOC PyObject_Realloc
#define PyObject_FREE PyObject_Free
#define PyMem_MALLOC(size) PyMem_Malloc(size)
#define PyMem_CALLOC(nelem, elsize) PyMem_Calloc((nelem), (elsize))
#define PyMem_REALLOC(ptr, size) PyMem_Realloc((ptr), (size))
#define PyMem_FREE(ptr) PyMem_Free(ptr)

static inline size_t _Py_SIZE_ROUND_UP(size_t n, size_t alignment) {
    return (n + alignment - 1U) & ~(alignment - 1U);
}

static inline size_t _PyObject_VAR_SIZE(PyTypeObject *typeobj, Py_ssize_t nitems) {
    size_t size;
    if (typeobj == NULL || nitems < 0) {
        return 0;
    }
    size = (size_t)typeobj->tp_basicsize;
    size += (size_t)nitems * (size_t)typeobj->tp_itemsize;
    return _Py_SIZE_ROUND_UP(size, SIZEOF_VOID_P);
}

extern int       PyTraceMalloc_Track   (unsigned int domain, uintptr_t ptr, size_t size);
extern int       PyTraceMalloc_Untrack (unsigned int domain, uintptr_t ptr);

/* Context variables: opaque runtime-owned objects. */
#include <_context_exports.h>
#include <_marshal_exports.h>

/* Function objects */

/* Thread state */
extern int Py_IsInitialized(void);
extern PyThreadState *_PyThreadState_UncheckedGet(void);
extern int Py_AddPendingCall(int (*func)(void *), void *arg);
extern int Py_MakePendingCalls(void);

/* GIL allow-threads block macros. Verbatim from CPython 3.12 Include/ceval.h
 * (python/cpython v3.12.0); defined unconditionally there (no WITH_THREAD /
 * Py_LIMITED_API guard). numpy's _multiarray_umath wraps blocking sections in
 * NPY_BEGIN/END_ALLOW_THREADS, which expand to these; without them the
 * cpython-abi source-recompiled build fails
 * `use of undeclared identifier 'Py_BEGIN_ALLOW_THREADS'`. The underlying
 * PyEval_SaveThread/PyEval_RestoreThread are already declared above. */
#define Py_BEGIN_ALLOW_THREADS { \
                        PyThreadState *_save; \
                        _save = PyEval_SaveThread();
#define Py_BLOCK_THREADS        PyEval_RestoreThread(_save);
#define Py_UNBLOCK_THREADS      _save = PyEval_SaveThread();
#define Py_END_ALLOW_THREADS    PyEval_RestoreThread(_save); \
                 }
extern int64_t PyInterpreterState_GetIDFromThreadState(PyThreadState *tstate);
extern PyObject *PyEval_GetBuiltins(void);
extern PyObject *PyEval_EvalCode(PyObject *co, PyObject *globals, PyObject *locals);
extern int _Py_IsFinalizing(void);
extern int Py_IsFinalizing(void);
#define PyThreadState_GET() PyThreadState_Get()

/* Argument parsing (variadic — implemented in C shim) */

/* Builtin exception symbols are declared by _exception_attribute_exports.h. */

/* ── Convenience macros ───────────────────────────────────────────────────── */

extern PyTypeObject *molt_capi_semantic_type(PyObject *obj);
extern int molt_capi_set_semantic_type(PyObject *obj, PyTypeObject *type_obj);
extern void molt_capi_set_refcnt(PyObject *obj, Py_ssize_t refcnt);
PyAPI_DATA(PyTypeObject) MoltManaged_Type;
static inline PyTypeObject *_molt_py_typeof(PyObject *obj) {
    if (obj == NULL) {
        return NULL;
    }
    /* Physical carriers preserve layout; the bridge owns Python class identity. */
    return molt_capi_semantic_type(obj);
}
#define Py_TYPE(ob)     _molt_py_typeof((PyObject *)(ob))
static inline Py_ssize_t Py_REFCNT(PyObject *ob) {
    return ob->ob_refcnt;
}
#define Py_REFCNT(ob) Py_REFCNT((PyObject *)(ob))
static inline Py_ssize_t Py_SIZE(PyObject *ob) {
    return ((PyVarObject *)ob)->ob_size;
}
#define Py_SIZE(ob) Py_SIZE((PyObject *)(ob))
/* The bridge publishes managed C ownership and refcounts as one transaction.
 * Like CPython 3.12+, existing immortals cannot be made mortal. */
#define Py_SET_REFCNT(ob, refcnt) \
    molt_capi_set_refcnt((PyObject *)(ob), (Py_ssize_t)(refcnt))
#define Py_SET_TYPE(ob, type) ((void)molt_capi_set_semantic_type((PyObject *)(ob), (PyTypeObject *)(type)))
static inline void _molt_Py_SET_SIZE(PyObject *ob, Py_ssize_t size) {
    ((PyVarObject *)ob)->ob_size = size;
}
#define Py_SET_SIZE(ob, size) _molt_Py_SET_SIZE((PyObject *)(ob), (size))
#define PyExceptionInstance_Class(x) ((PyObject *)Py_TYPE(x))

#ifndef _PyObject_CAST
#define _PyObject_CAST(op) ((PyObject *)(op))
#endif

#ifndef PyObject_TypeCheck
#define PyObject_TypeCheck(op, type) PyObject_TypeCheck(_PyObject_CAST(op), (type))
#endif

#ifndef PyType_Check
#define PyType_Check(op) PyType_Check(_PyObject_CAST(op))
#endif

/* Number check shorthands */
extern PyObject *PyNumber_Add(PyObject *o1, PyObject *o2);
extern PyObject *PyNumber_Subtract(PyObject *o1, PyObject *o2);
extern PyObject *PyNumber_Multiply(PyObject *o1, PyObject *o2);
extern PyObject *PyNumber_TrueDivide(PyObject *o1, PyObject *o2);
extern PyObject *PyNumber_FloorDivide(PyObject *o1, PyObject *o2);
extern PyObject *PyNumber_Remainder(PyObject *o1, PyObject *o2);
extern PyObject *PyNumber_Power(PyObject *o1, PyObject *o2, PyObject *o3);
extern PyObject *PyNumber_Negative(PyObject *op);
extern PyObject *PyNumber_Positive(PyObject *op);
extern PyObject *PyNumber_Absolute(PyObject *op);
extern PyObject *PyNumber_Invert(PyObject *op);
extern PyObject *PyNumber_Lshift(PyObject *o1, PyObject *o2);
extern PyObject *PyNumber_Rshift(PyObject *o1, PyObject *o2);
extern PyObject *PyNumber_And(PyObject *o1, PyObject *o2);
extern PyObject *PyNumber_Or(PyObject *o1, PyObject *o2);
extern PyObject *PyNumber_Xor(PyObject *o1, PyObject *o2);
extern PyObject *PyNumber_Long(PyObject *op);
extern PyObject *PyNumber_Int(PyObject *op);
extern PyObject *PyNumber_Float(PyObject *op);
extern PyObject *PyNumber_Index(PyObject *op);
extern int PyIndex_Check(PyObject *op);
extern Py_ssize_t PyNumber_AsSsize_t(PyObject *op, PyObject *exc);
extern PyObject *PyNumber_InPlaceAdd(PyObject *o1, PyObject *o2);
extern PyObject *PyNumber_InPlaceSubtract(PyObject *o1, PyObject *o2);
extern PyObject *PyNumber_InPlaceMultiply(PyObject *o1, PyObject *o2);
extern PyObject *PyNumber_InPlaceTrueDivide(PyObject *o1, PyObject *o2);
extern PyObject *PyNumber_InPlaceFloorDivide(PyObject *o1, PyObject *o2);
extern PyObject *PyNumber_InPlaceRemainder(PyObject *o1, PyObject *o2);
extern PyObject *PyNumber_InPlaceLshift(PyObject *o1, PyObject *o2);
extern PyObject *PyNumber_InPlaceRshift(PyObject *o1, PyObject *o2);
extern PyObject *PyNumber_InPlaceAnd(PyObject *o1, PyObject *o2);
extern PyObject *PyNumber_InPlaceOr(PyObject *o1, PyObject *o2);
extern PyObject *PyNumber_InPlaceXor(PyObject *o1, PyObject *o2);
extern PyObject *PyNumber_Divmod(PyObject *o1, PyObject *o2);
extern PyObject *PyNumber_MatrixMultiply(PyObject *o1, PyObject *o2);

/* The runtime owns numeric protocol classification.  A header-local union of
 * scalar predicates silently excluded complex values and every foreign type
 * that supplies number slots. */
extern int PyNumber_Check(PyObject *op);
#define PyType_FastSubclass(type, flag) ((((PyTypeObject *)(type))->tp_flags & (flag)) != 0)
#define PyExceptionClass_Check(x) (PyType_Check((PyObject *)(x)) && PyType_FastSubclass((PyTypeObject *)(x), Py_TPFLAGS_BASE_EXC_SUBCLASS))

PyAPI_DATA(const unsigned long) Py_Version;
PyAPI_DATA(int) Py_OptimizeFlag;
extern int PyUnstable_Object_IsUniqueReferencedTemporary(PyObject *obj);
extern int PyUnstable_Object_IsUniquelyReferenced(PyObject *obj);
extern int PyUnstable_Object_EnableDeferredRefcount(PyObject *obj);
extern int PyUnstable_SetImmortal(PyObject *obj);
extern int _Py_IsOwnedByCurrentThread(PyObject *obj);
extern int PyOS_snprintf(char *str, size_t size, const char *format, ...);
extern int PyOS_vsnprintf(char *str, size_t size, const char *format, va_list va);
extern double PyOS_string_to_double(const char *str, char **endptr, PyObject *overflow_exception);
extern long PyOS_strtol(const char *str, char **endptr, int base);
extern unsigned long PyOS_strtoul(const char *str, char **endptr, int base);
extern int PyWeakref_Check(PyObject *op);
extern PyObject *PyWeakref_GetObject(PyObject *ref);

/* ── Module API version used by PyModule_Create macro ────────────────────── */


/*
 * Single-authority layout enforcement.
 *
 * Every traditional-representation struct declared above (PyObject, PyTypeObject,
 * PyMethodDef, Py_buffer, …) mirrors a Rust `#[repr(C)]` struct in
 * runtime/molt-cpython-abi/src/abi_types.rs, which is the SOLE authority for the
 * standalone libmolt_cpython_abi object model. The generated header below asserts,
 * at compile time, that these C declarations have byte-identical layout to that
 * authority; a drift in either file fails to compile here rather than corrupting
 * memory at runtime. Regenerate after editing abi_types.rs:
 *   python tools/gen_cpython_abi_layout.py --write
 */
#include <_molt_abi_layout.generated.h>

/* ========================================================================
 * CPython 3.12 ABI surface required by Cython-generated extension C.
 *
 * Cython emits calls to a broad slice of the public/stable CPython C-API.
 * These entry points were absent from this standalone cpython-abi header, so
 * Cython-generated extensions (e.g. scipy.ndimage._ni_label) failed to compile
 * with implicit-declaration errors. Each is defined here as a macro or a
 * static inline over the ABI primitives this header ALREADY declares — one
 * header authority, no new runtime export, standard CPython 3.12 semantics.
 * ======================================================================== */

#ifndef PyDoc_STR
#define PyDoc_STR(str) str
#endif
#ifndef PyDoc_STRVAR
#define PyDoc_STRVAR(name, str) static const char name[] = PyDoc_STR(str)
#endif

#ifndef PyType_IS_GC
#define PyType_IS_GC(t) PyType_HasFeature((t), Py_TPFLAGS_HAVE_GC)
#endif

#ifndef PyExceptionInstance_Check
#define PyExceptionInstance_Check(x) \
    PyType_FastSubclass(Py_TYPE(x), Py_TPFLAGS_BASE_EXC_SUBCLASS)
#endif

static inline int PyTraceBack_Check(PyObject *ob) {
    return ob != NULL && Py_IS_TYPE(ob, &PyTraceBack_Type);
}

/* Remove key from dict, returning a new ref to its value; on absence return a
 * new ref to deflt, or NULL+KeyError when deflt is NULL. */
static inline PyObject *_PyDict_Pop(PyObject *dict, PyObject *key, PyObject *fallback) {
    PyObject *result = NULL;
    int found = PyDict_Pop(dict, key, &result);
    if (found != 0) return result;
    if (fallback != NULL) { Py_INCREF(fallback); return fallback; }
    PyErr_SetObject(PyExc_KeyError, key);
    return NULL;
}

/* sys.modules[name], new ref, or NULL (without error) when absent. */
extern PyObject *PyErr_NewException(const char *name, PyObject *base, PyObject *dict);
extern PyObject *PyErr_NewExceptionWithDoc(const char *name, const char *doc, PyObject *base, PyObject *dict);
/* Validate that every key of a keyword dict is a str. 1 = ok, 0 = TypeError. */
/* Copy how_many code points from `from` into `to` via the kind/data macros. */
extern void _PyUnicode_FastCopyCharacters(PyObject *to, Py_ssize_t to_start, PyObject *from, Py_ssize_t from_start, Py_ssize_t how_many);

#ifdef __cplusplus
}
#endif

#endif /* Py_PYTHON_H */
