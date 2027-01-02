use super::*;
use crate::resource::{LimitedTracker, ResourceLimits, UnlimitedTracker, set_tracker};

struct AllocationDenial;

impl AllocationDenial {
    fn enter() -> Self {
        set_tracker(Box::new(LimitedTracker::new(&ResourceLimits {
            max_memory: Some(0),
            ..Default::default()
        })));
        Self
    }
}

impl Drop for AllocationDenial {
    fn drop(&mut self) {
        set_tracker(Box::new(UnlimitedTracker));
    }
}

#[test]
fn public_gil_ensure_exposes_types_before_foreign_control_returns() {
    crate::test_support::RuntimeTestTransaction::with_trusted_fresh_runtime(|| unsafe {
        let kind = &raw mut molt_cpython_abi::abi_types::PyExc_ZeroDivisionError;
        assert!((*kind).tp_dict.is_null());
        let state = molt_cpython_abi::api::object::PyGILState_Ensure();
        assert!(!(*kind).tp_dict.is_null());
        assert!(!(*kind).tp_bases.is_null());
        assert!(!(*kind).tp_mro.is_null());
        molt_cpython_abi::api::object::PyGILState_Release(state);
    });
}

#[test]
fn c_type_exposure_failure_keeps_hooks_live_and_can_retry() {
    crate::test_support::RuntimeTestTransaction::with_trusted_fresh_runtime(|| {
        with_gil(|py| unsafe {
            let runtime = crate::runtime_state(py);
            assert!(
                molt_cpython_abi::abi_types::PyExc_ZeroDivisionError
                    .tp_dict
                    .is_null()
            );
            let hooks = molt_cpython_abi::hooks::hooks().expect("bootstrap published hooks");
            assert_eq!((hooks.runtime_is_initialized)(), 1);
            {
                let _denial = AllocationDenial::enter();
                assert!(!expose_cpython_types());
            }
            assert_eq!((hooks.runtime_is_initialized)(), 1);
            assert!(crate::exception_pending(py));
            assert!(!molt_cpython_abi::api::errors::PyErr_Occurred().is_null());
            assert_eq!(
                *runtime.cpython.registration.lock().unwrap(),
                HookRegistrationState::Prepared
            );
            molt_cpython_abi::api::errors::PyErr_Clear();
            crate::clear_exception(py);
            assert!(expose_cpython_types());
            for pointer in molt_cpython_abi::abi_types::type_static_ptrs()
                .chain(molt_cpython_abi::abi_types::exc_singletons().map(|(_, pointer)| pointer))
            {
                let ty = pointer.cast::<PyTypeObject>();
                assert!(!(*ty).tp_dict.is_null());
                assert!(!(*ty).tp_mro.is_null());
                assert!(!(*ty).tp_bases.is_null());
                let name = std::ffi::CStr::from_ptr((*ty).tp_name).to_bytes();
                assert_eq!(
                    (*ty).tp_new.is_none(),
                    NULL_CONSTRUCTORS.contains(&name),
                    "tp_new of {}",
                    String::from_utf8_lossy(name)
                );
            }
            assert!(!crate::exception_pending(py));
        });
    });
}

/// The `tp_name` of each exposed static type whose `tp_new` is null, by
/// `PyType_GetSlot` on CPython 3.12.16 and 3.15.2, and Molt's own carrier. C
/// code calls the `tp_new` of every other type through the pointer.
const NULL_CONSTRUCTORS: &[&[u8]] = &[
    b"PyCapsule",
    b"builtin_function_or_method",
    b"builtin_method",
    b"classmethod_descriptor",
    b"getset_descriptor",
    b"member_descriptor",
    b"method-wrapper",
    b"method_descriptor",
    b"molt.managed",
    b"moduledef",
    b"wrapper_descriptor",
];
