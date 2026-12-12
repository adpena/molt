//! Native bootstrap type predicates must not require managed class hooks.
mod support;

use molt_cpython_abi::abi_types::*;
use molt_cpython_abi::api::{errors, sequences, typeobj};

#[repr(C)]
struct NativeMro {
    first: PyTupleObject,
    second: *mut PyObject,
}

#[test]
fn exact_native_tuple_predicate_terminates_with_a_materialized_tuple_mro() {
    let _abi_test = support::enter_abi_test(support::stub_runtime_hooks());
    unsafe {
        let tuple_type = &raw mut PyTuple_Type;
        let object_type = &raw mut PyBaseObject_Type;
        let mut mro = NativeMro {
            first: PyTupleObject {
                ob_base: PyVarObject {
                    ob_base: PyObject::new(1, tuple_type),
                    ob_size: 2,
                },
                ob_hash: std::sync::atomic::AtomicIsize::new(C_SEQUENCE_HASH_UNSET),
                ob_item: [tuple_type.cast()],
            },
            second: object_type.cast(),
        };
        let _restore =
            std::mem::DropGuard::new((tuple_type, (*tuple_type).tp_mro), |(state0, state1)| {
                (*state0).tp_mro = state1;
            });
        (*tuple_type).tp_mro = (&raw mut mro).cast();
        let mut value = PyTupleObject {
            ob_base: PyVarObject {
                ob_base: PyObject::new(1, tuple_type),
                ob_size: 0,
            },
            ob_hash: std::sync::atomic::AtomicIsize::new(C_SEQUENCE_HASH_UNSET),
            ob_item: [std::ptr::null_mut()],
        };
        let value = (&raw mut value).cast();
        assert_eq!(sequences::PyTuple_Check(value), 1);
        assert_eq!(sequences::PyTuple_CheckExact(value), 1);
        assert_eq!(sequences::PyTuple_Size(value), 0);
        assert_eq!(typeobj::PyType_IsSubtype(tuple_type, object_type), 1);
        assert!(errors::PyErr_Occurred().is_null());
    }
}
