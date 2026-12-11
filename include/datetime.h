#ifndef MOLT_C_API_DATETIME_H
#define MOLT_C_API_DATETIME_H

#include <Python.h>

#ifdef __cplusplus
extern "C" {
#endif

#include <molt/shared/_molt_datetime_abi.generated.h>

/* Real type checks against the imported capsule's type objects. */
static inline int PyDate_Check(PyObject *op) {
    return PyDateTimeAPI != NULL && PyObject_TypeCheck(op, PyDateTimeAPI->DateType);
}
static inline int PyDate_CheckExact(PyObject *op) {
    return PyDateTimeAPI != NULL && Py_IS_TYPE(op, PyDateTimeAPI->DateType);
}
static inline int PyDateTime_Check(PyObject *op) {
    return PyDateTimeAPI != NULL && PyObject_TypeCheck(op, PyDateTimeAPI->DateTimeType);
}
static inline int PyDateTime_CheckExact(PyObject *op) {
    return PyDateTimeAPI != NULL && Py_IS_TYPE(op, PyDateTimeAPI->DateTimeType);
}
static inline int PyTime_Check(PyObject *op) {
    return PyDateTimeAPI != NULL && PyObject_TypeCheck(op, PyDateTimeAPI->TimeType);
}
static inline int PyTime_CheckExact(PyObject *op) {
    return PyDateTimeAPI != NULL && Py_IS_TYPE(op, PyDateTimeAPI->TimeType);
}
static inline int PyDelta_Check(PyObject *op) {
    return PyDateTimeAPI != NULL && PyObject_TypeCheck(op, PyDateTimeAPI->DeltaType);
}
static inline int PyDelta_CheckExact(PyObject *op) {
    return PyDateTimeAPI != NULL && Py_IS_TYPE(op, PyDateTimeAPI->DeltaType);
}
static inline int PyTZInfo_Check(PyObject *op) {
    return PyDateTimeAPI != NULL && PyObject_TypeCheck(op, PyDateTimeAPI->TZInfoType);
}
static inline int PyTZInfo_CheckExact(PyObject *op) {
    return PyDateTimeAPI != NULL && Py_IS_TYPE(op, PyDateTimeAPI->TZInfoType);
}

#ifdef __cplusplus
}
#endif

#endif /* MOLT_C_API_DATETIME_H */
