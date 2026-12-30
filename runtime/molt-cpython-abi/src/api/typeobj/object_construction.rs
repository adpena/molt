//! object owns real C slots. Python namespace resolution preserves these exact
//! functions, including the asymmetric CPython object constructor argument rule.
use super::*;
use crate::abi_types::*;
use crate::api::{abstract_sequence, mapping, object, refcount::OwnedPyObject, sequences, strings};
use molt_codegen_abi::NameId;

unsafe fn excess_args(
    args: *mut PyObject,
    kwds: *mut PyObject,
) -> Result<bool, crate::ErrorIndicatorSet> {
    unsafe {
        let positional = sequences::PyTuple_Size(args);
        if positional < 0 {
            return Err(crate::ErrorIndicatorSet);
        }
        let keywords = if kwds.is_null() {
            0
        } else {
            mapping::PyDict_Size(kwds)
        };
        if keywords < 0 {
            return Err(crate::ErrorIndicatorSet);
        }
        Ok(positional != 0 || keywords != 0)
    }
}

pub(crate) unsafe extern "C" fn object_init(
    receiver: *mut PyObject,
    args: *mut PyObject,
    kwds: *mut PyObject,
) -> c_int {
    unsafe {
        let tp = crate::bridge::semantic_type(receiver);
        if tp.is_null() {
            return -1;
        }
        match excess_args(args, kwds) {
            Err(crate::ErrorIndicatorSet) => return -1,
            Ok(false) => return 0,
            Ok(true) => {}
        }
        if (*tp).tp_init.map(|f| f as *const ()) != Some(object_init as *const ()) {
            descriptors::type_error(
                "object.__init__() takes exactly one argument (the instance to initialize)",
            );
            return -1;
        }
        if (*tp).tp_new.map(|f| f as *const ()) == Some(object_new as *const ()) {
            descriptors::type_error(&format!(
                "{}.__init__() takes exactly one argument (the instance to initialize)",
                object_type_name(receiver, TypeNameForm::TpName200)
            ));
            return -1;
        }
        0
    }
}

unsafe fn reject_abstract(tp: *mut PyTypeObject) -> bool {
    unsafe {
        if (*tp).tp_flags & Py_TPFLAGS_IS_ABSTRACT == 0 {
            return false;
        }
        let methods = OwnedPyObject::from_owned(object::PyObject_GetAttrString(
            tp.cast(),
            NameId::DunderAbstractmethods.as_c_str().as_ptr(),
        ));
        if methods.as_ptr().is_null() {
            return true;
        }
        let sorted =
            OwnedPyObject::from_owned(abstract_sequence::PySequence_List(methods.as_ptr()));
        drop(methods);
        if sorted.as_ptr().is_null() || sequences::PyList_Sort(sorted.as_ptr()) < 0 {
            return true;
        }
        let count = sequences::PyList_Size(sorted.as_ptr());
        if count < 0 {
            return true;
        }
        let separator = crate::api::refcount::OwnedPyObject::from_owned(
            strings::PyUnicode_FromString(c"', '".as_ptr()),
        );
        if separator.as_ptr().is_null() {
            return true;
        }
        let joined = crate::api::refcount::OwnedPyObject::from_owned(strings::PyUnicode_Join(
            separator.as_ptr(),
            sorted.as_ptr(),
        ));
        drop(sorted);
        if joined.as_ptr().is_null() {
            return true;
        }
        let Some(bytes) = strings::unicode_bytes(joined.as_ptr()) else {
            return true;
        };
        let name = type_name(tp, TypeNameForm::TpName);
        descriptors::type_error(&format!(
            "Can't instantiate abstract class {name} without an implementation for abstract method{} '{}'",
            if count > 1 { "s" } else { "" },
            String::from_utf8_lossy(bytes)
        ));
        true
    }
}

pub(crate) unsafe extern "C" fn object_new(
    tp: *mut PyTypeObject,
    args: *mut PyObject,
    kwds: *mut PyObject,
) -> *mut PyObject {
    unsafe {
        let _owner = crate::api::refcount::OwnedPyObject::from_borrowed(tp.cast());
        match excess_args(args, kwds) {
            Err(crate::ErrorIndicatorSet) => return ptr::null_mut(),
            Ok(false) => {}
            Ok(true) => {
                if (*tp).tp_new.map(|f| f as *const ()) != Some(object_new as *const ()) {
                    return descriptors::type_error(
                        "object.__new__() takes exactly one argument (the type to instantiate)",
                    );
                }
                if (*tp).tp_init.map(|f| f as *const ()) == Some(object_init as *const ()) {
                    return descriptors::type_error(&format!(
                        "{}() takes no arguments",
                        type_name(tp, TypeNameForm::TpName200)
                    ));
                }
            }
        }
        if reject_abstract(tp) {
            return ptr::null_mut();
        }
        // The allocator owns physical initialization, including zeroed native
        // dictionary storage. Generic attributes initialize that dictionary
        // through the existing layout/storage authority on first use.
        let Some(allocate) = (*tp).tp_alloc else {
            descriptors::system_error(c"object type has no allocator");
            return ptr::null_mut();
        };
        allocate(tp, 0)
    }
}

/// The `tp_new` of `type`. The runtime makes every class that a call makes, so
/// the slot is its `type.__new__`. That refuses a metaclass which is a C type.
pub(crate) unsafe extern "C" fn type_new(
    metaclass: *mut PyTypeObject,
    args: *mut PyObject,
    kwds: *mut PyObject,
) -> *mut PyObject {
    unsafe {
        native_slot_dispatch::call_declared::<{ ts::Py_tp_new.as_abi() }>(
            &raw mut PyType_Type,
            metaclass.cast(),
            args,
            kwds,
        )
    }
}

/// What the adapter of a static type makes for one type at or below it.
#[derive(Clone, Copy, Eq, PartialEq)]
enum RuntimeInstance {
    /// An object of the runtime.
    Molt,
    /// A zeroed C struct, which is a value of the static type.
    Struct,
    /// Nothing: the type needs a C struct that is no value of the static type.
    Refused,
}

impl RuntimeMaker {
    /// The one answer to what the adapter makes for `tp`. The adapter acts on
    /// it, and `makes_c_instances` tells it to the layout and the class model.
    ///
    /// One C type below `declaring` makes the instance a C struct. That is a
    /// struct of `declaring` only when a C type is the direct subtype: the
    /// instances of a Python subclass are Molt objects.
    unsafe fn instance(self, tp: *mut PyTypeObject) -> RuntimeInstance {
        let (mut native, mut extends_struct) = (false, false);
        let mut current = tp;
        while !current.is_null() && current != self.declaring {
            unsafe {
                extends_struct = !is_runtime_class(current);
                native |= extends_struct;
                current = (*current).tp_base;
            }
        }
        match self.subtype {
            _ if !native => RuntimeInstance::Molt,
            NativeSubtype::Allocates if extends_struct => RuntimeInstance::Struct,
            _ => RuntimeInstance::Refused,
        }
    }
}

/// Whether the constructor of the C type `tp` makes C objects: a constructor in
/// C, or the adapter of a static type that allocates the struct.
///
/// # Safety
/// `tp` is a live type that passed `PyType_Ready`.
pub unsafe fn makes_c_instances(tp: *mut PyTypeObject) -> bool {
    unsafe {
        match instance_maker(tp) {
            InstanceMaker::Nobody => false,
            InstanceMaker::Runtime(maker) => maker.instance(tp) == RuntimeInstance::Struct,
            InstanceMaker::Native => true,
        }
    }
}

/// The `tp_new` of a static type whose instances the runtime makes: the
/// `__new__` of its runtime class. A C constructor chains to it with its own
/// type. The instance of that type is a C struct, which the runtime does not
/// make.
pub(crate) unsafe fn runtime_new(
    maker: RuntimeMaker,
    tp: *mut PyTypeObject,
    args: *mut PyObject,
    kwds: *mut PyObject,
) -> *mut PyObject {
    let declaring = maker.declaring;
    unsafe {
        if !is_runtime_class(declaring) {
            if !descriptors::pending() {
                descriptors::type_error(&format!(
                    "cannot create '{}' instances: Molt has no class that makes them",
                    type_name(tp, TypeNameForm::TpName200)
                ));
            }
            return ptr::null_mut();
        }
        let instance = maker.instance(tp);
        if descriptors::pending() {
            return ptr::null_mut();
        }
        match (instance, (*tp).tp_alloc) {
            (RuntimeInstance::Molt, _) => native_slot_dispatch::call_declared::<
                { ts::Py_tp_new.as_abi() },
            >(declaring, tp.cast(), args, kwds),
            (RuntimeInstance::Struct, Some(allocate)) => allocate(tp, 0),
            _ => descriptors::type_error(&super::instance_refusal(tp, declaring)),
        }
    }
}

/// The `tp_init` of a static type whose runtime class has its own `__init__`.
/// That method refuses a C struct that it cannot fill.
pub(crate) unsafe fn runtime_init(
    declaring: *mut PyTypeObject,
    receiver: *mut PyObject,
    args: *mut PyObject,
    kwds: *mut PyObject,
) -> c_int {
    unsafe {
        native_slot_dispatch::init_status(native_slot_dispatch::call_declared::<
            { ts::Py_tp_init.as_abi() },
        >(declaring, receiver, args, kwds))
    }
}

/// Whether the runtime owns the class behind `tp`: the binding of a static type
/// or the C view of a managed class. A C type has neither.
unsafe fn is_runtime_class(tp: *mut PyTypeObject) -> bool {
    GLOBAL_BRIDGE.observed_handle_for_pyobj(tp.cast()).is_some()
}

/// The `tp_init` of `type`: it only counts its arguments.
pub(crate) unsafe extern "C" fn type_init(
    _class: *mut PyObject,
    args: *mut PyObject,
    kwds: *mut PyObject,
) -> c_int {
    unsafe {
        let positional = sequences::PyTuple_Size(args);
        if positional < 0 {
            return -1;
        }
        let keywords = if positional != 1 || kwds.is_null() {
            0
        } else {
            mapping::PyDict_Size(kwds)
        };
        if keywords < 0 {
            return -1;
        }
        if keywords != 0 {
            descriptors::type_error("type.__init__() takes no keyword arguments");
            return -1;
        }
        if !matches!(positional, 1 | 3) {
            descriptors::type_error("type.__init__() takes 1 or 3 arguments");
            return -1;
        }
        0
    }
}

/// CPython `object_repr` (Objects/typeobject.c).
///
/// # Safety
/// `receiver` must be a live object.
pub unsafe extern "C" fn object_repr(receiver: *mut PyObject) -> *mut PyObject {
    unsafe {
        let name =
            OwnedPyObject::from_owned(repr_type_name(crate::bridge::semantic_type(receiver)));
        if name.as_ptr().is_null() {
            return ptr::null_mut();
        }
        crate::api::errors::PyUnicode_FromFormat(
            c"<%U object at %p>".as_ptr(),
            name.as_ptr(),
            receiver,
        )
    }
}

pub(crate) unsafe extern "C" fn object_str(receiver: *mut PyObject) -> *mut PyObject {
    unsafe { PyObject_Repr(receiver) }
}

pub(crate) unsafe extern "C" fn object_richcompare(
    receiver: *mut PyObject,
    other: *mut PyObject,
    operation: c_int,
) -> *mut PyObject {
    unsafe {
        match RichCompareOp::from_i32(operation) {
            Some(RichCompareOp::Eq) if receiver == other => cmp_bool_result(true),
            Some(RichCompareOp::Ne) => {
                let tp = crate::bridge::semantic_type(receiver);
                if tp.is_null() {
                    return ptr::null_mut();
                }
                let Some(compare) = (*tp).tp_richcompare else {
                    return richcmp_not_implemented();
                };
                let result =
                    OwnedPyObject::from_owned(compare(receiver, other, RichCompareOp::Eq as c_int));
                if result.as_ptr().is_null() {
                    return ptr::null_mut();
                }
                if is_not_implemented(result.as_ptr()) {
                    return richcmp_not_implemented();
                }
                match object::PyObject_IsTrue(result.as_ptr()) {
                    -1 => ptr::null_mut(),
                    truth => cmp_bool_result(truth == 0),
                }
            }
            _ => richcmp_not_implemented(),
        }
    }
}

/// CPython's native __new__ callable retains a declaring type and invokes its
/// physical constructor after checking subtype and static-base safety.
unsafe extern "C" fn tp_new_wrapper(
    owner: *mut PyObject,
    args: *mut PyObject,
    kwds: *mut PyObject,
) -> *mut PyObject {
    unsafe {
        if owner.is_null() || PyType_Check(owner) == 0 {
            descriptors::system_error(c"__new__() called with non-type 'self'");
            return ptr::null_mut();
        }
        let count = sequences::PyTuple_Size(args);
        if count < 0 {
            return ptr::null_mut();
        }
        let tp = owner.cast::<PyTypeObject>();
        let name = |tp| type_name(tp, TypeNameForm::TpName);
        if count < 1 {
            return descriptors::type_error(&format!(
                "{}.__new__(): not enough arguments",
                name(tp)
            ));
        }
        let subtype = sequences::PyTuple_GetItem(args, 0);
        if subtype.is_null() {
            return ptr::null_mut();
        }
        if PyType_Check(subtype) == 0 {
            return descriptors::type_error(&format!(
                "{}.__new__(X): X is not a type object ({})",
                name(tp),
                super::object_type_name(subtype, TypeNameForm::TpName),
            ));
        }
        let subtype = subtype.cast::<PyTypeObject>();
        if PyType_IsSubtype(subtype, tp) == 0 {
            let (declaring, subtype) = (name(tp), name(subtype));
            return descriptors::type_error(&format!(
                "{declaring}.__new__({subtype}): {subtype} is not a subtype of {declaring}"
            ));
        }
        let constructor = (*tp).tp_new.map(|f| f as *const () as *mut c_void);
        let mut staticbase = subtype;
        while !staticbase.is_null()
            && (*staticbase).tp_new.map(|f| f as *const () as *mut c_void)
                == Some(native_slot_dispatch::dispatcher(SlotWrapper::Direct(
                    DirectSlot::New,
                )))
        {
            staticbase = (*staticbase).tp_base;
        }
        if !staticbase.is_null()
            && (*staticbase).tp_new.map(|f| f as *const () as *mut c_void) != constructor
        {
            return descriptors::type_error(&format!(
                "{}.__new__({}) is not safe, use {}.__new__()",
                name(tp),
                name(subtype),
                name(staticbase),
            ));
        }
        let tail = OwnedPyObject::from_owned(sequences::PyTuple_GetSlice(args, 1, count));
        if tail.as_ptr().is_null() {
            return ptr::null_mut();
        }
        let Some(new) = (*tp).tp_new else {
            return descriptors::type_error("type has no constructor");
        };
        new(subtype, tail.as_ptr(), kwds)
    }
}

pub(super) unsafe fn is_new_wrapper(descriptor: *mut PyObject) -> bool {
    unsafe {
        if (*descriptor).ob_type != &raw mut PyCFunction_Type {
            return false;
        }
        let method = (*descriptor.cast::<PyCFunctionObject>()).m_ml;
        !method.is_null()
            && (*method).ml_meth.map(|f| f as *const ()) == Some(tp_new_wrapper as *const ())
    }
}

static mut NEW_METHOD: PyMethodDef = PyMethodDef {
    ml_name: NameId::DunderNew.as_c_str().as_ptr(),
    ml_meth: Some(unsafe {
        std::mem::transmute::<
            unsafe extern "C" fn(*mut PyObject, *mut PyObject, *mut PyObject) -> *mut PyObject,
            PyCFunction,
        >(tp_new_wrapper)
    }),
    ml_flags: METH_VARARGS | METH_KEYWORDS,
    ml_doc: c"__new__($type, *args, **kwargs)\n--\n\nCreate and return a new object.".as_ptr(),
};

pub(super) unsafe fn add_new_wrapper(tp: *mut PyTypeObject) -> c_int {
    unsafe {
        if (*tp).tp_new.is_none() {
            return 0;
        }
        let existing = mapping::_PyDict_GetItemStringWithError(
            (*tp).tp_dict,
            NameId::DunderNew.as_c_str().as_ptr(),
        );
        if descriptors::pending() {
            return -1;
        }
        if !existing.is_null() {
            return 0;
        }
        let wrapper = OwnedPyObject::from_owned(object::PyCFunction_NewEx(
            &raw mut NEW_METHOD,
            tp.cast(),
            ptr::null_mut(),
        ));
        if wrapper.as_ptr().is_null() {
            return -1;
        }
        mapping::PyDict_SetItemString(
            (*tp).tp_dict,
            NameId::DunderNew.as_c_str().as_ptr(),
            wrapper.as_ptr(),
        )
    }
}
