//! Weak references follow the C object, not the runtime wrapper around it.

use super::native_test_fixture::NativeType;
use crate::concurrency::gil::with_gil;
use molt_cpython_abi::abi_types::*;
use molt_cpython_abi::api::weakref::{
    PyObject_ClearWeakRefs, PyWeakref_Check, PyWeakref_GetRef, PyWeakref_NewRef,
};
use molt_cpython_abi::api::{errors, mapping, memory, object, refcount, sequences, typeobj};
use refcount::OwnedPyObject;
use std::ffi::c_void;
use std::ptr;

/// The shape of `re.Pattern` and `deque`: collected, with a list slot that the
/// type's own destructor reads.
#[repr(C)]
struct Node {
    header: PyObject,
    child: *mut PyObject,
    weakreflist: *mut PyObject,
}

unsafe extern "C" fn node_traverse(
    object: *mut PyObject,
    visit: Option<PyGcVisitProc>,
    context: *mut c_void,
) -> std::os::raw::c_int {
    unsafe {
        let child = (*object.cast::<Node>()).child;
        if child.is_null() {
            0
        } else {
            visit.expect("a visitor")(child, context)
        }
    }
}

unsafe extern "C" fn node_clear(object: *mut PyObject) -> std::os::raw::c_int {
    unsafe { refcount::Py_CLEAR(&raw mut (*object.cast::<Node>()).child) };
    0
}

unsafe extern "C" fn node_dealloc(object: *mut PyObject) {
    unsafe {
        memory::PyObject_GC_UnTrack(object.cast());
        if !(*object.cast::<Node>()).weakreflist.is_null() {
            PyObject_ClearWeakRefs(object);
            assert!((*object.cast::<Node>()).weakreflist.is_null());
        }
        node_clear(object);
        memory::PyObject_GC_Del(object.cast());
    }
}

fn node_type(name: &'static std::ffi::CStr) -> NativeType<PyTypeObject> {
    let mut class = NativeType::<PyTypeObject>::subtype(&raw mut PyBaseObject_Type, name);
    class.tp_basicsize = std::mem::size_of::<Node>() as isize;
    class.tp_weaklistoffset = std::mem::offset_of!(Node, weakreflist) as isize;
    class.tp_flags |= Py_TPFLAGS_HAVE_GC;
    class.tp_dealloc = Some(node_dealloc);
    class.tp_traverse = Some(node_traverse);
    class.tp_clear = Some(node_clear);
    assert_eq!(unsafe { class.ready() }, 0);
    class
}

unsafe fn new_node(class: *mut PyTypeObject) -> OwnedPyObject {
    let node = unsafe { OwnedPyObject::from_owned(typeobj::PyType_GenericAlloc(class, 0)) };
    assert!(!node.as_ptr().is_null());
    node
}

/// A list and its bound `append`: each callback records its weak reference.
unsafe fn recorder() -> (OwnedPyObject, OwnedPyObject) {
    unsafe {
        let list = OwnedPyObject::from_owned(sequences::PyList_New(0));
        let append = OwnedPyObject::from_owned(object::PyObject_GetAttrString(
            list.as_ptr(),
            c"append".as_ptr(),
        ));
        assert!(!append.as_ptr().is_null());
        (list, append)
    }
}

unsafe fn referent(reference: &OwnedPyObject) -> Option<OwnedPyObject> {
    unsafe {
        let mut object = ptr::null_mut();
        match PyWeakref_GetRef(reference.as_ptr(), &raw mut object) {
            0 => None,
            1 => Some(OwnedPyObject::from_owned(object)),
            _ => panic!("the referent read failed"),
        }
    }
}

unsafe fn assert_dead_and_recorded(reference: &OwnedPyObject, list: &OwnedPyObject) {
    unsafe {
        assert!(referent(reference).is_none());
        assert_eq!(sequences::PyList_Size(list.as_ptr()), 1);
        assert_eq!(
            sequences::PyList_GetItem(list.as_ptr(), 0),
            reference.as_ptr()
        );
        assert!(errors::PyErr_Occurred().is_null());
    }
}

#[test]
fn weak_reference_outlives_the_wrapper_and_dies_with_the_c_object() {
    let _transaction = crate::test_support::RuntimeTestTransaction::with_gc_isolation();
    with_gil(|py| unsafe {
        let mut class = node_type(c"weak.Node");
        let node = new_node(&raw mut *class);
        let (list, append) = recorder();
        // The wrapper lives only for this call. The C object lives on.
        let reference = OwnedPyObject::from_owned(PyWeakref_NewRef(node.as_ptr(), append.as_ptr()));
        assert_eq!(PyWeakref_Check(reference.as_ptr()), 1);
        assert_eq!((*node.as_ptr()).refcount.get(), 1);
        assert!(!(*node.as_ptr().cast::<Node>()).weakreflist.is_null());
        assert_eq!(
            referent(&reference).expect("a live referent").as_ptr(),
            node.as_ptr()
        );

        // Dropping the last registration empties the slot of a live object.
        let other = new_node(&raw mut *class);
        drop(OwnedPyObject::from_owned(PyWeakref_NewRef(
            other.as_ptr(),
            ptr::null_mut(),
        )));
        assert!((*other.as_ptr().cast::<Node>()).weakreflist.is_null());

        drop(node);
        assert_dead_and_recorded(&reference, &list);
        assert!(!crate::exception_pending(py));
    });
}

#[test]
fn collected_native_cycle_clears_its_weak_references_first() {
    let _transaction = crate::test_support::RuntimeTestTransaction::with_gc_isolation();
    with_gil(|py| unsafe {
        let mut class = node_type(c"weak.Cycle");
        let first = new_node(&raw mut *class);
        let second = new_node(&raw mut *class);
        (*first.as_ptr().cast::<Node>()).child = object::Py_NewRef(second.as_ptr());
        (*second.as_ptr().cast::<Node>()).child = object::Py_NewRef(first.as_ptr());
        let (list, append) = recorder();
        let reference =
            OwnedPyObject::from_owned(PyWeakref_NewRef(first.as_ptr(), append.as_ptr()));
        let address = first.as_ptr().addr();
        drop(first);
        drop(second);
        assert!(referent(&reference).is_some());
        assert_eq!(
            crate::object::gc::collect_cycles(py).status,
            crate::object::gc::GcCollectStatus::Completed
        );
        assert!(!crate::object::gc::native_gc_is_enrolled(address));
        assert_dead_and_recorded(&reference, &list);
        assert!(!crate::exception_pending(py));
    });
}

#[test]
fn heap_subtypes_clear_the_weak_references_they_add() {
    let _transaction = crate::test_support::RuntimeTestTransaction::with_gc_isolation();
    with_gil(|py| unsafe {
        // A spec without a destructor: subtype_dealloc owns the clear.
        let mut members = [
            PyMemberDef {
                name: c"__weaklistoffset__".as_ptr(),
                type_: MemberType::PYSSIZET,
                offset: std::mem::size_of::<PyObject>() as isize,
                flags: MemberFlags::READONLY,
                doc: ptr::null(),
            },
            std::mem::zeroed(),
        ];
        let mut slots = [
            PyType_Slot {
                slot: molt_cpython_abi::type_slots::Py_tp_members,
                pfunc: members.as_mut_ptr().cast(),
            },
            PyType_Slot {
                slot: molt_cpython_abi::type_slots::TypeSlotCode::END,
                pfunc: ptr::null_mut(),
            },
        ];
        let mut spec = PyType_Spec {
            name: c"weak.Spec".as_ptr(),
            basicsize: (std::mem::size_of::<PyObject>() + std::mem::size_of::<*mut PyObject>())
                as i32,
            itemsize: 0,
            flags: PyType_Spec::flags_from_tp_flags(Py_TPFLAGS_DEFAULT | Py_TPFLAGS_BASETYPE),
            slots: slots.as_mut_ptr(),
        };
        let spec_class = OwnedPyObject::from_owned(typeobj::PyType_FromSpec(&raw mut spec));
        assert!(!spec_class.as_ptr().is_null());

        // `class Python(Plain): pass` adds the capability, not a C slot.
        let mut plain =
            NativeType::<PyTypeObject>::subtype(&raw mut PyBaseObject_Type, c"weak.Plain");
        plain.tp_basicsize = std::mem::size_of::<Node>() as isize;
        assert_eq!(plain.ready(), 0);
        let refused = new_node(&raw mut *plain);
        assert!(PyWeakref_NewRef(refused.as_ptr(), ptr::null_mut()).is_null());
        assert_ne!(
            errors::PyErr_ExceptionMatches((&raw mut PyExc_TypeError).cast()),
            0
        );
        errors::PyErr_Clear();
        drop(refused);
        let bases = OwnedPyObject::from_owned(sequences::PyTuple_New(1));
        assert_eq!(
            sequences::PyTuple_SetItem(
                bases.as_ptr(),
                0,
                object::Py_NewRef((&raw mut *plain).cast())
            ),
            0
        );
        let namespace = OwnedPyObject::from_owned(mapping::PyDict_New());
        let name = OwnedPyObject::from_owned(molt_cpython_abi::api::strings::PyUnicode_FromString(
            c"Python".as_ptr(),
        ));
        let args = OwnedPyObject::from_owned(sequences::PyTuple_New(3));
        for (index, value) in [&name, &bases, &namespace].into_iter().enumerate() {
            assert_eq!(
                sequences::PyTuple_SetItem(
                    args.as_ptr(),
                    index as isize,
                    object::Py_NewRef(value.as_ptr())
                ),
                0
            );
        }
        let python_class = OwnedPyObject::from_owned(object::PyObject_CallObject(
            (&raw mut PyType_Type).cast(),
            args.as_ptr(),
        ));
        assert!(!python_class.as_ptr().is_null());

        for class in [&spec_class, &python_class] {
            let instance = new_node(class.as_ptr().cast());
            let (list, append) = recorder();
            let reference =
                OwnedPyObject::from_owned(PyWeakref_NewRef(instance.as_ptr(), append.as_ptr()));
            assert!(!reference.as_ptr().is_null());
            assert_eq!(
                referent(&reference).expect("a live referent").as_ptr(),
                instance.as_ptr()
            );
            drop(instance);
            assert_dead_and_recorded(&reference, &list);
        }

        // The class object is itself a C object with a weak list.
        let (list, append) = recorder();
        let reference =
            OwnedPyObject::from_owned(PyWeakref_NewRef(spec_class.as_ptr(), append.as_ptr()));
        assert!(!reference.as_ptr().is_null());
        drop(spec_class);
        assert_eq!(
            crate::object::gc::collect_cycles(py).status,
            crate::object::gc::GcCollectStatus::Completed
        );
        assert_dead_and_recorded(&reference, &list);
        drop(args);
        drop(bases);
        drop(python_class);
        assert_eq!(
            crate::object::gc::collect_cycles(py).status,
            crate::object::gc::GcCollectStatus::Completed
        );
        assert!(!crate::exception_pending(py));
    });
}
