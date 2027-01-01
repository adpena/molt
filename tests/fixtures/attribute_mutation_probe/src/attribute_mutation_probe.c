/* Independent CPython oracle. Uses only Python's public C API and real slots. */
#define PY_SSIZE_T_CLEAN
#include <Python.h>
#include <structmember.h>
#include <stddef.h>

typedef struct {
    PyObject_HEAD
    PyObject *dictionary;
    Py_ssize_t sets;
    Py_ssize_t deletes;
    int fail;
    char blocking;
} Probe;

static PyObject *probe_new(PyTypeObject *type, PyObject *args, PyObject *kwargs) {
    Probe *self = (Probe *)type->tp_alloc(type, 0);
    if (self) self->blocking = 1;
    return (PyObject *)self;
}

static void probe_dealloc(Probe *self) {
    Py_XDECREF(self->dictionary);
    Py_TYPE(self)->tp_free((PyObject *)self);
}

static int probe_setattro(PyObject *object, PyObject *name, PyObject *value) {
    Probe *self = (Probe *)object;
    if (value) self->sets++;
    else self->deletes++;
    if (self->fail) {
        PyErr_SetString(PyExc_ValueError, "native mutation sentinel");
        return -1;
    }
    return PyObject_GenericSetAttr(object, name, value);
}

static PyGetSetDef probe_getset[] = {
    {"__dict__", PyObject_GenericGetDict, PyObject_GenericSetDict, NULL, NULL},
    {NULL}
};

static PyMemberDef probe_members[] = {
    {"_asyncio_future_blocking", T_BOOL, offsetof(Probe, blocking), 0, NULL},
    {NULL}
};

static PyTypeObject Probe_Type = {
    PyVarObject_HEAD_INIT(NULL, 0)
    .tp_name = "attribute_mutation_probe._native.Probe",
    .tp_basicsize = sizeof(Probe),
    .tp_flags = Py_TPFLAGS_DEFAULT | Py_TPFLAGS_BASETYPE,
    .tp_new = probe_new,
    .tp_dealloc = (destructor)probe_dealloc,
    .tp_setattro = probe_setattro,
    .tp_getattro = PyObject_GenericGetAttr,
    .tp_dictoffset = offsetof(Probe, dictionary),
    .tp_getset = probe_getset,
    .tp_members = probe_members,
};

static PyObject *raw_set(PyObject *module, PyObject *args) {
    PyObject *object, *name, *value;
    if (!PyArg_ParseTuple(args, "OOO", &object, &name, &value)) return NULL;
    if (PyObject_GenericSetAttr(object, name, value) < 0) return NULL;
    Py_RETURN_NONE;
}

static PyObject *raw_delete(PyObject *module, PyObject *args) {
    PyObject *object, *name;
    if (!PyArg_ParseTuple(args, "OO", &object, &name)) return NULL;
    if (PyObject_GenericSetAttr(object, name, NULL) < 0) return NULL;
    Py_RETURN_NONE;
}

static PyObject *counts(PyObject *module, PyObject *object) {
    if (!PyObject_TypeCheck(object, &Probe_Type)) {
        PyErr_SetString(PyExc_TypeError, "expected Probe");
        return NULL;
    }
    Probe *self = (Probe *)object;
    return Py_BuildValue("nn", self->sets, self->deletes);
}

static PyObject *set_failure(PyObject *module, PyObject *args) {
    Probe *self;
    int fail;
    if (!PyArg_ParseTuple(args, "O!p", &Probe_Type, &self, &fail)) return NULL;
    self->fail = fail;
    Py_RETURN_NONE;
}

static PyObject *slot_type(PyObject *module, PyObject *unused) {
    PyType_Slot slots[] = {
        {Py_tp_new, PyType_GenericNew},
        {Py_tp_getattro, PyObject_GenericGetAttr},
        {0, NULL}
    };
    PyType_Spec spec = {"attribute_mutation_probe._native.NativeSlots", sizeof(PyObject), 0,
                        Py_TPFLAGS_DEFAULT | Py_TPFLAGS_BASETYPE, slots};
    return PyType_FromSpec(&spec);
}

/* Bases for native_subclass.py. Each has the storage or the slots that one
 * rule of a Python class over a C type reads. */
static PyTypeObject Plain_Type = {
    PyVarObject_HEAD_INIT(NULL, 0)
    .tp_name = "attribute_mutation_probe._native.Plain",
    .tp_basicsize = sizeof(PyObject),
    .tp_flags = Py_TPFLAGS_DEFAULT | Py_TPFLAGS_BASETYPE,
    .tp_new = PyType_GenericNew,
};

static PyObject *number_add(PyObject *left, PyObject *right) {
    if (PyLong_Check(left) || PyLong_Check(right)) return PyUnicode_FromString("nb_add");
    Py_RETURN_NOTIMPLEMENTED;
}

static PyNumberMethods number_methods = {.nb_add = number_add};

static PyTypeObject Number_Type = {
    PyVarObject_HEAD_INIT(NULL, 0)
    .tp_name = "attribute_mutation_probe._native.Number",
    .tp_basicsize = sizeof(PyObject),
    .tp_flags = Py_TPFLAGS_DEFAULT | Py_TPFLAGS_BASETYPE,
    .tp_new = PyType_GenericNew,
    .tp_as_number = &number_methods,
};

static PyObject *joined_concat(PyObject *self, PyObject *other) {
    return PyUnicode_FromString("sq_concat");
}

static PyObject *joined_repeat(PyObject *self, Py_ssize_t count) {
    return PyUnicode_FromFormat("sq_repeat %zd", count);
}

static PySequenceMethods joined_methods = {
    .sq_concat = joined_concat,
    .sq_repeat = joined_repeat,
};

static PyTypeObject Joined_Type = {
    PyVarObject_HEAD_INIT(NULL, 0)
    .tp_name = "attribute_mutation_probe._native.Joined",
    .tp_basicsize = sizeof(PyObject),
    .tp_flags = Py_TPFLAGS_DEFAULT | Py_TPFLAGS_BASETYPE,
    .tp_new = PyType_GenericNew,
    .tp_as_sequence = &joined_methods,
};

/* A variable-size type that the collector tracks. */
typedef struct {
    PyObject_VAR_HEAD
    PyObject *items[1];
} Vector;

static PyObject *vector_new(PyTypeObject *type, PyObject *args, PyObject *kwargs) {
    Py_ssize_t count = PyTuple_GET_SIZE(args);
    Vector *self = (Vector *)type->tp_alloc(type, count);
    if (!self) return NULL;
    for (Py_ssize_t index = 0; index < count; index++)
        self->items[index] = Py_NewRef(PyTuple_GET_ITEM(args, index));
    return (PyObject *)self;
}

static int vector_traverse(Vector *self, visitproc visit, void *arg) {
    for (Py_ssize_t index = 0; index < Py_SIZE(self); index++) Py_VISIT(self->items[index]);
    return 0;
}

static int vector_clear(Vector *self) {
    for (Py_ssize_t index = 0; index < Py_SIZE(self); index++) Py_CLEAR(self->items[index]);
    return 0;
}

static void vector_dealloc(Vector *self) {
    PyObject_GC_UnTrack(self);
    vector_clear(self);
    Py_TYPE(self)->tp_free((PyObject *)self);
}

static Py_ssize_t vector_length(PyObject *self) { return Py_SIZE(self); }

static PyObject *vector_item(PyObject *self, Py_ssize_t index) {
    if (index < 0 || index >= Py_SIZE(self)) {
        PyErr_SetString(PyExc_IndexError, "vector index out of range");
        return NULL;
    }
    return Py_NewRef(((Vector *)self)->items[index]);
}

static PySequenceMethods vector_methods = {
    .sq_length = vector_length,
    .sq_item = vector_item,
};

static PyTypeObject Vector_Type = {
    PyVarObject_HEAD_INIT(NULL, 0)
    .tp_name = "attribute_mutation_probe._native.Vector",
    .tp_basicsize = offsetof(Vector, items),
    .tp_itemsize = sizeof(PyObject *),
    .tp_flags = Py_TPFLAGS_DEFAULT | Py_TPFLAGS_BASETYPE | Py_TPFLAGS_HAVE_GC,
    .tp_new = vector_new,
    .tp_dealloc = (destructor)vector_dealloc,
    .tp_traverse = (traverseproc)vector_traverse,
    .tp_clear = (inquiry)vector_clear,
    .tp_as_sequence = &vector_methods,
};

/* A C metaclass and a base that it made. */
/* The constructor of a C metatype chains to the slots of `type`. */
static PyObject *meta_new(PyTypeObject *type, PyObject *args, PyObject *kwargs) {
    return PyType_Type.tp_new(type, args, kwargs);
}

static int meta_init(PyObject *type, PyObject *args, PyObject *kwargs) {
    return PyType_Type.tp_init(type, args, kwargs);
}

static PyTypeObject Meta_Type = {
    PyVarObject_HEAD_INIT(NULL, 0)
    .tp_name = "attribute_mutation_probe._native.Meta",
    .tp_flags = Py_TPFLAGS_DEFAULT | Py_TPFLAGS_BASETYPE,
    .tp_new = meta_new,
    .tp_init = meta_init,
};

static PyTypeObject WithMeta_Type = {
    PyVarObject_HEAD_INIT(NULL, 0)
    .tp_name = "attribute_mutation_probe._native.WithMeta",
    .tp_basicsize = sizeof(PyObject),
    .tp_flags = Py_TPFLAGS_DEFAULT | Py_TPFLAGS_BASETYPE,
    .tp_new = PyType_GenericNew,
};

/* A subtype of dict that allows no subclass. */
static PyTypeObject Final_Type = {
    PyVarObject_HEAD_INIT(NULL, 0)
    .tp_name = "attribute_mutation_probe._native.Final",
    .tp_flags = Py_TPFLAGS_DEFAULT,
};

/* A subtype of float that makes its own instances. */
static PyObject *scaled_new(PyTypeObject *type, PyObject *args, PyObject *kwargs) {
    double value;
    if (!PyArg_ParseTuple(args, "d", &value)) return NULL;
    PyFloatObject *self = (PyFloatObject *)type->tp_alloc(type, 0);
    if (self) self->ob_fval = value;
    return (PyObject *)self;
}

static PyTypeObject Scaled_Type = {
    PyVarObject_HEAD_INIT(NULL, 0)
    .tp_name = "attribute_mutation_probe._native.Scaled",
    .tp_basicsize = sizeof(PyFloatObject),
    .tp_flags = Py_TPFLAGS_DEFAULT | Py_TPFLAGS_BASETYPE,
    .tp_new = scaled_new,
};

/* Subtypes whose constructors chain to the slots of the base: a container, a
 * mapping and a scalar. */
static PyObject *listed_new(PyTypeObject *type, PyObject *args, PyObject *kwargs) {
    return PyList_Type.tp_new(type, args, kwargs);
}

static int listed_init(PyObject *self, PyObject *args, PyObject *kwargs) {
    return PyList_Type.tp_init(self, args, kwargs);
}

static PyTypeObject Listed_Type = {
    PyVarObject_HEAD_INIT(NULL, 0)
    .tp_name = "attribute_mutation_probe._native.Listed",
    .tp_flags = Py_TPFLAGS_DEFAULT | Py_TPFLAGS_BASETYPE,
    .tp_new = listed_new,
    .tp_init = listed_init,
};

/* A subtype that states no constructor: it inherits both slots. */
static PyTypeObject Extended_Type = {
    PyVarObject_HEAD_INIT(NULL, 0)
    .tp_name = "attribute_mutation_probe._native.Extended",
    .tp_flags = Py_TPFLAGS_DEFAULT | Py_TPFLAGS_BASETYPE,
};

static PyObject *mapped_new(PyTypeObject *type, PyObject *args, PyObject *kwargs) {
    return PyDict_Type.tp_new(type, args, kwargs);
}

static int mapped_init(PyObject *self, PyObject *args, PyObject *kwargs) {
    return PyDict_Type.tp_init(self, args, kwargs);
}

static PyTypeObject Mapped_Type = {
    PyVarObject_HEAD_INIT(NULL, 0)
    .tp_name = "attribute_mutation_probe._native.Mapped",
    .tp_flags = Py_TPFLAGS_DEFAULT | Py_TPFLAGS_BASETYPE,
    .tp_new = mapped_new,
    .tp_init = mapped_init,
};

static PyObject *measured_new(PyTypeObject *type, PyObject *args, PyObject *kwargs) {
    return PyFloat_Type.tp_new(type, args, kwargs);
}

static int measured_init(PyObject *self, PyObject *args, PyObject *kwargs) {
    return PyFloat_Type.tp_init(self, args, kwargs);
}

static PyTypeObject Measured_Type = {
    PyVarObject_HEAD_INIT(NULL, 0)
    .tp_name = "attribute_mutation_probe._native.Measured",
    .tp_flags = Py_TPFLAGS_DEFAULT | Py_TPFLAGS_BASETYPE,
    .tp_new = measured_new,
    .tp_init = measured_init,
};

/* Make an instance by the constructor slots of a type, as such a subtype does. */
static PyObject *construct(PyObject *module, PyObject *operands) {
    PyTypeObject *type;
    PyObject *args, *kwargs = NULL;
    if (!PyArg_ParseTuple(operands, "O!O!|O!", &PyType_Type, &type, &PyTuple_Type, &args,
                          &PyDict_Type, &kwargs)) {
        return NULL;
    }
    PyObject *self = type->tp_new(type, args, kwargs);
    if (self && PyObject_TypeCheck(self, type) && type->tp_init(self, args, kwargs) < 0) {
        Py_CLEAR(self);
    }
    return self;
}

/* A heap type whose instances keep `__dict__` before the head. */
static int managed_traverse(PyObject *self, visitproc visit, void *arg) {
    Py_VISIT(Py_TYPE(self));
#if PY_VERSION_HEX < 0x030D0000
    return _PyObject_VisitManagedDict(self, visit, arg);
#else
    return PyObject_VisitManagedDict(self, visit, arg);
#endif
}

static int managed_clear(PyObject *self) {
#if PY_VERSION_HEX < 0x030D0000
    _PyObject_ClearManagedDict(self);
#else
    PyObject_ClearManagedDict(self);
#endif
    return 0;
}

static void managed_dealloc(PyObject *self) {
    PyTypeObject *type = Py_TYPE(self);
    PyObject_GC_UnTrack(self);
    managed_clear(self);
    type->tp_free(self);
    Py_DECREF(type);
}

static PyObject *managed_type(PyObject *module, PyObject *unused) {
    PyType_Slot slots[] = {
        {Py_tp_new, PyType_GenericNew},
        {Py_tp_traverse, managed_traverse},
        {Py_tp_clear, managed_clear},
        {Py_tp_dealloc, managed_dealloc},
        {0, NULL}
    };
    PyType_Spec spec = {"attribute_mutation_probe._native.Managed", sizeof(PyObject), 0,
                        Py_TPFLAGS_DEFAULT | Py_TPFLAGS_BASETYPE | Py_TPFLAGS_HAVE_GC |
                            Py_TPFLAGS_MANAGED_DICT,
                        slots};
    return PyType_FromSpec(&spec);
}

/* A C subtype of `base` whose own field follows the struct of `base`. */
static PyObject *widen(PyObject *module, PyObject *base) {
    if (!PyType_Check(base)) {
        PyErr_SetString(PyExc_TypeError, "expected type");
        return NULL;
    }
    PyType_Slot slots[] = {{0, NULL}};
    Py_ssize_t size = ((PyTypeObject *)base)->tp_basicsize + (Py_ssize_t)sizeof(void *);
    PyType_Spec spec = {"attribute_mutation_probe._native.Wide", (int)size, 0,
                        Py_TPFLAGS_DEFAULT | Py_TPFLAGS_BASETYPE, slots};
    return PyType_FromSpecWithBases(&spec, base);
}

/* Fill the last word of the struct, and say whether it holds that value. */
static PyObject *fill_field(PyObject *module, PyObject *object) {
    char *end = (char *)object + Py_TYPE(object)->tp_basicsize;
    memset(end - sizeof(void *), 0xA5, sizeof(void *));
    Py_RETURN_NONE;
}

static PyObject *field_intact(PyObject *module, PyObject *object) {
    char expected[sizeof(void *)];
    memset(expected, 0xA5, sizeof(expected));
    char *end = (char *)object + Py_TYPE(object)->tp_basicsize;
    return PyBool_FromLong(memcmp(end - sizeof(void *), expected, sizeof(expected)) == 0);
}

static int watcher_id = -1;
static Py_ssize_t watcher_calls = 0;

static int watch_callback(PyTypeObject *type) {
    watcher_calls++;
    return 0;
}

static PyObject *watch_start(PyObject *module, PyObject *type) {
    if (watcher_id >= 0) {
        PyErr_SetString(PyExc_RuntimeError, "watch already active");
        return NULL;
    }
    watcher_id = PyType_AddWatcher(watch_callback);
    if (watcher_id < 0) return NULL;
    if (PyType_Watch(watcher_id, type) < 0) {
        PyType_ClearWatcher(watcher_id);
        watcher_id = -1;
        return NULL;
    }
    watcher_calls = 0;
    Py_RETURN_NONE;
}

static PyObject *watch_arm(PyObject *module, PyObject *type) {
    if (!PyType_Check(type)) {
        PyErr_SetString(PyExc_TypeError, "expected type");
        return NULL;
    }
    if (!PyUnstable_Type_AssignVersionTag((PyTypeObject *)type)) {
        PyErr_SetString(PyExc_RuntimeError, "version tag assignment failed");
        return NULL;
    }
    watcher_calls = 0;
    Py_RETURN_NONE;
}

static PyObject *watch_state(PyObject *module, PyObject *type) {
    if (!PyType_Check(type)) {
        PyErr_SetString(PyExc_TypeError, "expected type");
        return NULL;
    }
    return Py_BuildValue("nI", watcher_calls, ((PyTypeObject *)type)->tp_version_tag);
}

static PyObject *is_abstract(PyObject *module, PyObject *type) {
    if (!PyType_Check(type)) {
        PyErr_SetString(PyExc_TypeError, "expected type");
        return NULL;
    }
    return PyBool_FromLong((((PyTypeObject *)type)->tp_flags & Py_TPFLAGS_IS_ABSTRACT) != 0);
}

static PyObject *watch_stop(PyObject *module, PyObject *type) {
    if (watcher_id >= 0) {
        if (PyType_Unwatch(watcher_id, type) < 0) return NULL;
        if (PyType_ClearWatcher(watcher_id) < 0) return NULL;
        watcher_id = -1;
    }
    Py_RETURN_NONE;
}

static PyMethodDef methods[] = {
    {"is_abstract", is_abstract, METH_O, NULL},
    {"watch_start", watch_start, METH_O, NULL},
    {"watch_arm", watch_arm, METH_O, NULL},
    {"watch_state", watch_state, METH_O, NULL},
    {"watch_stop", watch_stop, METH_O, NULL},
    {"slot_type", slot_type, METH_NOARGS, NULL},
    {"managed_type", managed_type, METH_NOARGS, NULL},
    {"construct", construct, METH_VARARGS, NULL},
    {"widen", widen, METH_O, NULL},
    {"fill_field", fill_field, METH_O, NULL},
    {"field_intact", field_intact, METH_O, NULL},
    {"raw_set", raw_set, METH_VARARGS, NULL},
    {"raw_delete", raw_delete, METH_VARARGS, NULL},
    {"counts", counts, METH_O, NULL},
    {"set_failure", set_failure, METH_VARARGS, NULL},
    {NULL}
};

static struct PyModuleDef definition = {
    PyModuleDef_HEAD_INIT, "_native", NULL, -1, methods
};

PyMODINIT_FUNC PyInit__native(void) {
    if (PyType_Ready(&Probe_Type) < 0) return NULL;
    Meta_Type.tp_base = &PyType_Type;
    Final_Type.tp_base = &PyDict_Type;
    Scaled_Type.tp_base = &PyFloat_Type;
    Listed_Type.tp_base = &PyList_Type;
    Extended_Type.tp_base = &PyList_Type;
    Mapped_Type.tp_base = &PyDict_Type;
    Measured_Type.tp_base = &PyFloat_Type;
    if (PyType_Ready(&Meta_Type) < 0) return NULL;
    Py_SET_TYPE(&WithMeta_Type, &Meta_Type);
    PyObject *module = PyModule_Create(&definition);
    if (!module) return NULL;
    PyTypeObject *types[] = {&Probe_Type, &Plain_Type, &Number_Type, &Joined_Type,
                             &Vector_Type, &Meta_Type, &WithMeta_Type, &Final_Type,
                             &Scaled_Type, &Listed_Type, &Extended_Type, &Mapped_Type,
                             &Measured_Type};
    for (size_t index = 0; index < sizeof(types) / sizeof(types[0]); index++) {
        if (PyModule_AddType(module, types[index]) < 0) {
            Py_DECREF(module);
            return NULL;
        }
    }
    return module;
}
