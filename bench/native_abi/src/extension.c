#include <Python.h>

unsigned long abi_probe_step_u16(unsigned long value);

static PyObject *step(PyObject *self, PyObject *arg) {
    (void)self;
    long value = PyLong_AsLong(arg);
    if (value == -1 && PyErr_Occurred()) {
        return NULL;
    }
    if (value < 0 || value > 65535) {
        PyErr_SetString(PyExc_ValueError, "step input is outside uint16");
        return NULL;
    }
    return PyLong_FromLong((long)abi_probe_step_u16((unsigned long)value));
}

static PyObject *call_step(PyObject *self, PyObject *args) {
    (void)self;
    PyObject *callable;
    PyObject *value;
    if (!PyArg_UnpackTuple(args, "call_step", 2, 2, &callable, &value)) {
        return NULL;
    }
    return PyObject_CallOneArg(callable, value);
}

static PyMethodDef methods[] = {
    {"step", step, METH_O, "Transform one unsigned 16-bit input."},
    {"call_step", call_step, METH_VARARGS, "Call Python with one signed value."},
    {NULL, NULL, 0, NULL},
};

static struct PyModuleDef module = {
    PyModuleDef_HEAD_INIT, "_native", NULL, -1, methods,
};

PyMODINIT_FUNC PyInit__native(void) {
    return PyModule_Create(&module);
}
