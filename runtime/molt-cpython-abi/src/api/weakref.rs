//! Weak references to and from C objects.
//!
//! The runtime's registry owns every registration. A C object that has a list
//! slot carries only a mirror of that fact, because destructors read the slot
//! to decide whether to call `PyObject_ClearWeakRefs`.

use crate::abi_types::{Py_None, Py_TPFLAGS_MANAGED_WEAKREF, PyObject, PyTypeObject};
use crate::bridge::{GLOBAL_BRIDGE, RuntimeValue};
use crate::hooks::{DecodedHandleResult, OwnedHandleResult, hooks_or_stubs};
use std::os::raw::c_int;
use std::ptr;

/// Where a C type keeps the head of its instances' weak reference list.
#[derive(Clone, Copy)]
enum WeakList {
    Unsupported,
    /// `Py_TPFLAGS_MANAGED_WEAKREF`: the interpreter owns the list, so the
    /// instance has no field that C code may read.
    Managed,
    Slot(isize),
}

unsafe fn weak_list(type_: *mut PyTypeObject) -> WeakList {
    unsafe {
        let offset = (*type_).tp_weaklistoffset;
        if offset > 0 {
            WeakList::Slot(offset)
        } else if (*type_).tp_flags & Py_TPFLAGS_MANAGED_WEAKREF != 0 {
            WeakList::Managed
        } else {
            WeakList::Unsupported
        }
    }
}

/// CPython's `_PyType_SUPPORTS_WEAKREFS` for the object's live C type.
///
/// # Safety
/// `address` must name a live C object.
pub unsafe fn native_supports_weakrefs(address: usize) -> bool {
    let object = ptr::with_exposed_provenance_mut::<PyObject>(address);
    !matches!(
        unsafe { weak_list((*object).ob_type) },
        WeakList::Unsupported
    )
}

/// Mirror registry membership into the object's list slot, if it has one. The
/// value only answers "is it NULL"; `None` keeps every other read valid.
///
/// # Safety
/// `address` must name a C object whose storage is still allocated.
pub unsafe fn native_publish_weakrefs(address: usize, registered: bool) {
    let object = ptr::with_exposed_provenance_mut::<PyObject>(address);
    unsafe {
        if let WeakList::Slot(offset) = weak_list((*object).ob_type) {
            object
                .cast::<u8>()
                .offset(offset)
                .cast::<*mut PyObject>()
                .write(if registered {
                    &raw mut Py_None
                } else {
                    ptr::null_mut()
                });
        }
    }
}

unsafe fn clear_registrations(object: *mut PyObject) {
    // A destructor runs inside its caller's error state.
    crate::api::errors::with_preserved_error(|| unsafe {
        (hooks_or_stubs().native_weakrefs_clear)(object.expose_provenance());
    });
}

/// Clear what a heap subtype added over `base`, which clears its own list.
/// A Python class adds the capability without a slot in the C layout.
pub(crate) unsafe fn clear_subtype_weakrefs(object: *mut PyObject, base: *mut PyTypeObject) {
    unsafe {
        if !matches!(weak_list(base), WeakList::Unsupported) {
            return;
        }
        let type_ = (*object).ob_type;
        match weak_list(type_) {
            WeakList::Unsupported => {
                if GLOBAL_BRIDGE
                    .managed_handle_for_pyobj(type_.cast())
                    .is_some()
                {
                    clear_registrations(object);
                }
            }
            WeakList::Managed | WeakList::Slot(_) => PyObject_ClearWeakRefs(object),
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyObject_ClearWeakRefs(object: *mut PyObject) {
    unsafe {
        if object.is_null() || (*object).ob_type.is_null() || (*object).refcount.get() != 0 {
            crate::api::errors::PyErr_BadInternalCall();
            return;
        }
        match weak_list((*object).ob_type) {
            WeakList::Unsupported => crate::api::errors::PyErr_BadInternalCall(),
            WeakList::Slot(offset)
                if (*object.cast::<u8>().offset(offset).cast::<*mut PyObject>()).is_null() => {}
            WeakList::Slot(_) | WeakList::Managed => clear_registrations(object),
        }
    }
}

unsafe fn new_weak_handle(
    object: *mut PyObject,
    callback: *mut PyObject,
    proxy: bool,
) -> *mut PyObject {
    unsafe {
        if object.is_null() {
            crate::api::errors::PyErr_BadInternalCall();
            return ptr::null_mut();
        }
        let callback = if callback.is_null() {
            &raw mut Py_None
        } else {
            callback
        };
        let Some(object) = RuntimeValue::acquire(object) else {
            return ptr::null_mut();
        };
        let Some(callback) = RuntimeValue::acquire(callback) else {
            return ptr::null_mut();
        };
        let handle = (hooks_or_stubs().weakref_new)(object.bits(), callback.bits(), proxy);
        GLOBAL_BRIDGE.owned_result_to_pyobj(handle)
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyWeakref_NewRef(
    object: *mut PyObject,
    callback: *mut PyObject,
) -> *mut PyObject {
    unsafe { new_weak_handle(object, callback, false) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyWeakref_NewProxy(
    object: *mut PyObject,
    callback: *mut PyObject,
) -> *mut PyObject {
    unsafe { new_weak_handle(object, callback, true) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyWeakref_Check(object: *mut PyObject) -> c_int {
    if object.is_null() {
        return 0;
    }
    GLOBAL_BRIDGE
        .managed_handle_for_pyobj(object)
        .map_or(0, |bits| unsafe { (hooks_or_stubs().weakref_check)(bits) })
}

/// The referent of an object that passed `PyWeakref_Check`.
unsafe fn referent(reference: *mut PyObject) -> OwnedHandleResult {
    let bits = GLOBAL_BRIDGE
        .managed_handle_for_pyobj(reference)
        .expect("a checked weak reference is a runtime object");
    unsafe { (hooks_or_stubs().weakref_referent)(bits) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyWeakref_GetRef(
    reference: *mut PyObject,
    out: *mut *mut PyObject,
) -> c_int {
    unsafe {
        *out = ptr::null_mut();
        if reference.is_null() {
            crate::api::errors::PyErr_BadInternalCall();
            return -1;
        }
        if PyWeakref_Check(reference) == 0 {
            crate::api::errors::PyErr_SetString(
                (&raw mut crate::abi_types::PyExc_TypeError).cast(),
                c"expected a weakref".as_ptr(),
            );
            return -1;
        }
        let result = referent(reference);
        if matches!(result.decode(), DecodedHandleResult::Missing) {
            return 0;
        }
        *out = GLOBAL_BRIDGE.owned_result_to_pyobj(result);
        if (*out).is_null() { -1 } else { 1 }
    }
}

/// Stable ABI only since 3.15. The result is borrowed from the other owners.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyWeakref_GetObject(reference: *mut PyObject) -> *mut PyObject {
    unsafe {
        if PyWeakref_Check(reference) == 0 {
            crate::api::errors::PyErr_BadInternalCall();
            return ptr::null_mut();
        }
        let mut object = ptr::null_mut();
        match PyWeakref_GetRef(reference, &raw mut object) {
            0 => &raw mut Py_None,
            1 => {
                crate::api::refcount::Py_DECREF(object);
                object
            }
            _ => ptr::null_mut(),
        }
    }
}
