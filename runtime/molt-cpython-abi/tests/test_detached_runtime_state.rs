//! Detached-runtime contracts live in their own integration binary so the
//! process-global hook table remains genuinely unregistered.

use molt_cpython_abi::abi_types::{CGilState, Py_OptimizeFlag, PyMutex, PyObject};
use std::ptr;

#[test]
fn detached_abi_does_not_fabricate_runtime_or_thread_state() {
    molt_cpython_abi::bridge::molt_cpython_abi_init();
    assert_eq!(
        unsafe { molt_cpython_abi::api::object::Py_IsInitialized() },
        0
    );
    assert_eq!(
        unsafe { molt_cpython_abi::api::object::PyGILState_Check() },
        0
    );
    assert!(unsafe { molt_cpython_abi::api::object::_PyThreadState_UncheckedGet() }.is_null());
    assert_eq!(CGilState::LOCKED.as_abi(), 0);
    assert_eq!(CGilState::UNLOCKED.as_abi(), 1);
}

#[test]
fn detached_mutex_and_unique_reference_queries_keep_real_state() {
    molt_cpython_abi::bridge::molt_cpython_abi_init();
    assert_eq!(
        unsafe { molt_cpython_abi::api::object::PyGILState_Check() },
        0
    );

    let mut mutex = PyMutex::new();
    unsafe { molt_cpython_abi::api::object::PyMutex_Lock(&mut mutex) };
    assert_eq!(
        unsafe { molt_cpython_abi::api::object::PyMutex_IsLocked(&mut mutex) },
        1
    );
    unsafe { molt_cpython_abi::api::object::PyMutex_Unlock(&mut mutex) };
    assert_eq!(
        unsafe { molt_cpython_abi::api::object::PyMutex_IsLocked(&mut mutex) },
        0
    );

    let mut obj = PyObject::new(1, ptr::null_mut());
    assert_eq!(
        unsafe { molt_cpython_abi::api::object::PyUnstable_Object_IsUniquelyReferenced(&mut obj) },
        1
    );
    assert_eq!(
        unsafe {
            molt_cpython_abi::api::object::PyUnstable_Object_IsUniqueReferencedTemporary(&mut obj)
        },
        0
    );
    obj.refcount.set(2);
    assert_eq!(
        unsafe { molt_cpython_abi::api::object::PyUnstable_Object_IsUniquelyReferenced(&mut obj) },
        0
    );
    assert_eq!(
        unsafe {
            molt_cpython_abi::api::object::PyUnstable_Object_IsUniquelyReferenced(ptr::null_mut())
        },
        0
    );
    assert_eq!(unsafe { Py_OptimizeFlag }, 0);
}

#[test]
fn detached_immortal_promotion_reports_status_and_rejects_shared_or_unicode_objects() {
    use molt_cpython_abi::abi_types::{
        IMMORTAL_REFCNT, PyBaseObject_Type, PyTypeObject, PyUnicode_Type,
    };
    use molt_cpython_abi::api::{object, refcount};

    molt_cpython_abi::bridge::molt_cpython_abi_init();
    let mut shared = PyObject::new(2, &raw mut PyBaseObject_Type);
    assert_eq!(unsafe { object::PyUnstable_SetImmortal(&mut shared) }, 0);
    assert_eq!(shared.refcount.get(), 2);

    let mut unicode_subtype: PyTypeObject = unsafe { std::mem::zeroed() };
    unicode_subtype.tp_base = &raw mut PyUnicode_Type;
    for kind in [&raw mut PyUnicode_Type, &raw mut unicode_subtype] {
        let mut unicode = PyObject::new(1, kind);
        assert_eq!(unsafe { object::PyUnstable_SetImmortal(&mut unicode) }, 0);
        assert_eq!(unicode.refcount.get(), 1);
    }

    let mut unique = PyObject::new(1, &raw mut PyBaseObject_Type);
    assert_eq!(
        unsafe { object::PyUnstable_Object_EnableDeferredRefcount(&mut unique) },
        0
    );
    assert_eq!(unique.refcount.get(), 1);
    assert_eq!(unsafe { object::PyUnstable_SetImmortal(&mut unique) }, 1);
    assert_eq!(unique.refcount.get(), IMMORTAL_REFCNT);
    unsafe {
        refcount::Py_INCREF(&mut unique);
        refcount::Py_DECREF(&mut unique);
    }
    assert_eq!(unique.refcount.get(), IMMORTAL_REFCNT);
    assert_eq!(
        unsafe { object::PyUnstable_Object_IsUniquelyReferenced(&mut unique) },
        0
    );
    assert_eq!(unsafe { object::PyUnstable_SetImmortal(&mut unique) }, 0);
    assert_eq!(
        unsafe { object::PyUnstable_SetImmortal(ptr::null_mut()) },
        0
    );
    assert!(unsafe { object::_PyThreadState_UncheckedGet() }.is_null());
}
