//! Foreign (C-extension) object custody.
//!
//! A `TYPE_ID_FOREIGN` heap object is Molt's first-class representation of a
//! genuine C-extension `PyObject*` (a numpy static type, an extension instance,
//! a descriptor, …) that has crossed *into* compiled Python. Before this, such
//! objects reached Molt as the bridge's synthetic `0xA11C…` identity tokens,
//! which are NOT valid `MoltObject` bit patterns — so any Molt-side operation on
//! them (`DType.__name__`, calling `DType(...)`, `setattr(obj, k, v)`) failed
//! because the runtime could not decode the handle.
//!
//! The wrapper stores the raw C `PyObject*` and routes attribute access and
//! calls back through the object's OWN CPython type slots (`tp_getattro` /
//! `tp_setattro` / `tp_call`) via the `molt-cpython-abi` bridge. The wrapper
//! holds ONE strong reference to the C object for its lifetime: the bridge
//! `Py_INCREF`s at mint time (in `molt_value_for_pyobj`) and this module's
//! `foreign_release` calls back into the bridge to `Py_DECREF` + drop the identity
//! mapping when the Molt wrapper is collected.

use crate::{BuiltinExc, MoltObject, PyToken, TYPE_ID_FOREIGN, dec_ref_bits, obj_from_bits};
use molt_cpython_abi::abi_types::PyObject;

use super::{ObjectAuxPreselection, alloc_object_zeroed_unpublished_with_aux, bits_from_ptr};

/// The payload of a `TYPE_ID_FOREIGN` wrapper.
#[repr(C)]
struct ForeignPayload {
    /// The C object. The wrapper owns one strong C reference to it.
    object: usize,
    /// The wrapper of the C type that [`class_of`] read last: one strong
    /// reference, or 0. `ob_type` stays the only authority for the class; this
    /// word only keeps the borrowed answer alive.
    class: u64,
}

/// Allocate a `TYPE_ID_FOREIGN` wrapper around the C `PyObject*` at address
/// `c_ptr`. The strong reference custody (`Py_INCREF`) is the caller's
/// responsibility (the bridge does it at mint time so cache hits do not
/// double-count).
///
/// Returns the wrapper's NaN-boxed handle bits, or reserved zero on failure.
pub(crate) fn foreign_new(_py: &PyToken<'_>, c_ptr: usize) -> u64 {
    if unsafe { molt_cpython_abi::bridge::molt_foreign_object_is_gc_capable(c_ptr) }
        && !super::gc::native_gc_is_enrolled(c_ptr)
    {
        crate::raise_exception::<()>(
            _py,
            BuiltinExc::TypeError,
            "GC-capable foreign object was not enrolled in the runtime GC authority",
        );
        return 0;
    }
    let total = std::mem::size_of::<crate::MoltHeader>() + std::mem::size_of::<ForeignPayload>();
    let ptr = alloc_object_zeroed_unpublished_with_aux(
        _py,
        total,
        TYPE_ID_FOREIGN,
        ObjectAuxPreselection::Default,
    );
    if ptr.is_null() {
        return 0;
    }
    unsafe {
        ptr.cast::<ForeignPayload>().write(ForeignPayload {
            object: c_ptr,
            class: 0,
        });
        super::gc::gc_publish_initialized(_py, ptr);
    }
    bits_from_ptr(ptr)
}

/// Read the wrapped C `PyObject*` (as a `usize`) directly from an already
/// type-checked foreign wrapper object pointer.
///
/// # Safety
/// `ptr` must point to a live `TYPE_ID_FOREIGN` object.
pub(crate) unsafe fn foreign_ptr_from_obj(ptr: *mut u8) -> usize {
    unsafe { (*ptr.cast::<ForeignPayload>()).object }
}

/// The class of a C object, borrowed: `ob_type` as the runtime sees it. The C
/// object keeps a managed class alive through its reference to the C view, and
/// the wrapper keeps the wrapper of a C type. 0 when the type has no runtime
/// value.
///
/// # Safety
/// `wrapper` must point to a live `TYPE_ID_FOREIGN` object.
pub(crate) unsafe fn class_of(py: &PyToken<'_>, wrapper: *mut u8) -> u64 {
    crate::gil_assert();
    unsafe {
        let payload = wrapper.cast::<ForeignPayload>();
        let object = std::ptr::with_exposed_provenance_mut::<PyObject>((*payload).object);
        if object.is_null() {
            return 0;
        }
        let known = (*payload).class;
        if let Some(class) = obj_from_bits(known).as_ptr()
            && foreign_ptr_from_obj(class) == (*object).ob_type.addr()
        {
            return known;
        }
        let class = molt_cpython_abi::bridge::molt_capi_semantic_type(object);
        if std::ptr::addr_eq(class, object) {
            // A metatype that is its own type owns no reference to itself.
            return MoltObject::from_ptr(wrapper).bits();
        }
        let Some(bits) = molt_cpython_abi::bridge::GLOBAL_BRIDGE.molt_value_for_pyobj(class.cast())
        else {
            return 0;
        };
        let native = obj_from_bits(bits)
            .as_ptr()
            .is_some_and(|class| super::object_type_id(class) == TYPE_ID_FOREIGN);
        // The store comes first: the release can run a C deallocator.
        let previous = std::mem::replace(&mut (*payload).class, if native { bits } else { 0 });
        if !native {
            dec_ref_bits(py, bits);
        }
        if previous != 0 {
            dec_ref_bits(py, previous);
        }
        bits
    }
}

/// The strong class reference of a wrapper, for the lifecycle authority.
///
/// # Safety
/// `ptr` must point to a `TYPE_ID_FOREIGN` object.
pub(crate) unsafe fn foreign_class_slot(ptr: *mut u8) -> *mut u64 {
    unsafe { &raw mut (*ptr.cast::<ForeignPayload>()).class }
}

/// Drop hook for a `TYPE_ID_FOREIGN` object: release the bridge identity mapping
/// and the strong reference the wrapper held on the C object. Called from the
/// object drop dispatch when the wrapper's Molt refcount reaches zero.
pub(crate) fn foreign_detach(ptr: *mut u8) -> usize {
    unsafe { std::mem::replace(&mut (*ptr.cast::<ForeignPayload>()).object, 0) }
}

pub(crate) fn foreign_release(c_ptr: usize) {
    if c_ptr == 0 {
        return;
    }
    // Route back into the ABI bridge: remove the c_ptr <-> wrapper identity
    // entries and Py_DECREF the C object (balances the Py_INCREF the bridge did
    // when it minted this wrapper). Direct cross-crate call — the ABI is
    // statically linked into the same binary as the runtime.
    retire_native_reference(|| unsafe {
        molt_cpython_abi::bridge::molt_foreign_object_release(c_ptr);
    });
}

pub(crate) use molt_runtime_capi::{
    NativeObjectOwner, NativeReferenceRetirement, RuntimeBufferLease, retire_native_reference,
};
