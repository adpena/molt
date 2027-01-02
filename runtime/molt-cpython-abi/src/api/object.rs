//! Object protocol — PyObject_* generic operations.
//!
//! These are the abstract object protocol functions that work on any
//! PyObject regardless of type. They delegate to type-specific slots
//! (tp_repr, tp_hash, tp_getattro, etc.) when available, falling back
//! to reasonable defaults.

use crate::abi_types::{
    CGilState, CIterSendStatus, LenFunc, PY_VECTORCALL_ARGUMENTS_OFFSET, Py_False, Py_None,
    Py_TPFLAGS_DEFAULT, Py_TPFLAGS_HAVE_GC, Py_TPFLAGS_HAVE_VECTORCALL, Py_True, Py_ssize_t,
    PyBaseObject_Type, PyCFunction, PyCFunctionObject, PyCodeObject, PyFrameObject, PyGcVisitProc,
    PyInterpreterState, PyMethodDef, PyMethodObject, PyMutex, PyObject, PySeqIterObject,
    PyThreadState, PyTypeObject, PyVarObject, PyVectorcallFunc,
};
use crate::api::callback::CallbackOperands;
use crate::api::errors::raised_error_pending as exception_already_pending;
use crate::api::refcount::OwnedPyObject;
use crate::bridge::{GLOBAL_BRIDGE, resolved_molt_handle};
use crate::hooks::{AttributeAccess, AttributeMutation, hooks_or_stubs};
use molt_codegen_abi::NameId;
use molt_lang_obj_model::{AttributeLookup, MoltObject, TypeNameForm};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ffi::c_void;
use std::os::raw::{c_char, c_int};
use std::ptr;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{LazyLock, Mutex};

/// Molt handle bits for the singleton `None`. Used where an absent bound `self`
/// is correctly represented as Python `None` (e.g. an unbound `PyCFunction`).
/// This is a real, correct value — NOT a fail-open placeholder for a missing
/// result — so it is centralized here rather than materialized inline.
#[inline]
fn none_bits() -> u64 {
    MoltObject::none().bits()
}

// ─── Attribute access ─────────────────────────────────────────────────────

/// Attribute names are admitted before any user-owned native slot is invoked.
/// The C-API's object and generic variants share Python's string-subtype rule.
pub(crate) unsafe fn require_attribute_name(name: *mut PyObject) -> bool {
    if unsafe { crate::api::strings::PyUnicode_Check(name) } != 0 {
        return true;
    }
    let tp = unsafe { crate::bridge::semantic_type(name) };
    if tp.is_null() {
        if !exception_already_pending() {
            unsafe { crate::api::errors::PyErr_BadInternalCall() };
        }
        return false;
    }
    let label = unsafe { (*tp).tp_name };
    let label = if label.is_null() {
        c"object".as_ptr()
    } else {
        label
    };
    unsafe {
        crate::api::errors::PyErr_Format(
            (&raw mut crate::abi_types::PyExc_TypeError).cast(),
            c"attribute name must be string, not '%.200s'".as_ptr(),
            label,
        );
    }
    false
}

unsafe fn bridge_get_attr_from_name_bits(obj_bits: u64, name_bits: u64) -> *mut PyObject {
    let result = unsafe {
        (hooks_or_stubs().object_get_attr)(
            obj_bits,
            name_bits,
            AttributeAccess::Normal,
            ptr::null(),
            false,
        )
    };
    unsafe { GLOBAL_BRIDGE.owned_result_to_pyobj(result) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyObject_GetAttr(
    o: *mut PyObject,
    attr_name: *mut PyObject,
) -> *mut PyObject {
    if o.is_null() || attr_name.is_null() {
        unsafe { crate::api::errors::PyErr_BadInternalCall() };
        return ptr::null_mut();
    }
    if !unsafe { require_attribute_name(attr_name) } {
        return ptr::null_mut();
    }
    if let (Some(obj_bits), Some(name_bits)) =
        (resolved_molt_handle(o), resolved_molt_handle(attr_name))
    {
        return unsafe { bridge_get_attr_from_name_bits(obj_bits.bits(), name_bits.bits()) };
    }
    unsafe { native_get_attr(o, attr_name) }
}

/// Physical native attribute protocol shared by C callers and foreign wrappers.
/// PyType_Ready owns base readiness and paired slot inheritance. Attribute reads
/// consume that published protocol directly; they never reconstruct inheritance.
pub(crate) unsafe fn native_get_attr(o: *mut PyObject, attr_name: *mut PyObject) -> *mut PyObject {
    let result = unsafe { native_lookup_attr(o, attr_name) };
    unsafe { required_attribute_result(o, attr_name, result) }
}

/// Consume one validated slot/projection result. Ordinary absence is constructed
/// at its namespace boundary, never inferred from the error indicator.
pub(crate) unsafe fn owned_attribute_result(
    result: *mut PyObject,
) -> AttributeLookup<OwnedPyObject> {
    if result.is_null() {
        AttributeLookup::Error
    } else {
        AttributeLookup::Found(unsafe { OwnedPyObject::from_owned(result) })
    }
}

pub(crate) unsafe fn required_attribute_result(
    o: *mut PyObject,
    name: *mut PyObject,
    result: AttributeLookup<OwnedPyObject>,
) -> *mut PyObject {
    match result {
        AttributeLookup::Found(value) => value.into_ptr(),
        AttributeLookup::Missing => {
            unsafe { attribute_error_missing_obj(o, name) };
            ptr::null_mut()
        }
        AttributeLookup::Error => unsafe {
            crate::api::errors::check_native_result(ptr::null_mut(), "attribute lookup")
        },
    }
}

unsafe fn attribute_result_from_handle(
    result: crate::hooks::OwnedHandleResult,
) -> AttributeLookup<OwnedPyObject> {
    match result.decode() {
        crate::hooks::DecodedHandleResult::Ok(_) => unsafe {
            owned_attribute_result(GLOBAL_BRIDGE.owned_result_to_pyobj(result))
        },
        crate::hooks::DecodedHandleResult::Missing => AttributeLookup::Missing,
        crate::hooks::DecodedHandleResult::Error => {
            unsafe { GLOBAL_BRIDGE.owned_result_to_pyobj(result) };
            AttributeLookup::Error
        }
    }
}

/// Native default generic and type slots report an explicit miss; custom slots
/// retain their required-result contract, including malformed-slot diagnostics.
pub(crate) unsafe fn native_lookup_attr(
    o: *mut PyObject,
    attr_name: *mut PyObject,
) -> AttributeLookup<OwnedPyObject> {
    let _object = unsafe { crate::api::refcount::OwnedPyObject::from_borrowed(o) };
    let _name = unsafe { crate::api::refcount::OwnedPyObject::from_borrowed(attr_name) };
    let tp = unsafe { crate::bridge::native_type(o) };
    if tp.is_null() && exception_already_pending() {
        return AttributeLookup::Error;
    }
    let _type = unsafe { crate::api::refcount::OwnedPyObject::from_borrowed(tp.cast()) };
    if !tp.is_null() {
        if let Some(getattro) = unsafe { (*tp).tp_getattro } {
            type GetAttr = unsafe extern "C" fn(*mut PyObject, *mut PyObject) -> *mut PyObject;
            if std::ptr::fn_addr_eq(getattro, PyObject_GenericGetAttr as GetAttr) {
                return unsafe {
                    generic_lookup_with_optional_dict(o, attr_name, ptr::null_mut(), 0)
                };
            }
            if std::ptr::fn_addr_eq(getattro, crate::api::typeobj::type_getattro as GetAttr) {
                return unsafe { crate::api::typeobj::type_lookup_attr(o, attr_name) };
            }
            return unsafe {
                owned_attribute_result(crate::api::errors::check_native_result(
                    getattro(o, attr_name),
                    "tp_getattro",
                ))
            };
        }
        if let Some(getattr) = unsafe { (*tp).tp_getattr } {
            let name = unsafe { crate::api::strings::PyUnicode_AsUTF8(attr_name) };
            if name.is_null() {
                return AttributeLookup::Error;
            }
            return unsafe {
                owned_attribute_result(crate::api::errors::check_native_result(
                    getattr(o, name),
                    "tp_getattr",
                ))
            };
        }
    }
    AttributeLookup::Missing
}

/// Set `AttributeError` for a missing attribute named by a `str` object,
/// Called only after a successful lookup has established a genuine miss.
unsafe fn attribute_error_missing_obj(o: *mut PyObject, attr_name: *mut PyObject) {
    let Some(attr) = (unsafe { crate::api::strings::unicode_bytes(attr_name) }) else {
        unsafe { crate::api::errors::PyErr_BadArgument() };
        return;
    };
    crate::capi_trace::record_silent_failure(
        "PyObject_GetAttr",
        Some(&String::from_utf8_lossy(attr)),
    );
    let type_name = unsafe { crate::api::typeobj::object_type_name(o, TypeNameForm::TpName100) };
    let mut message = format!("'{type_name}' object has no attribute '").into_bytes();
    message.extend_from_slice(attr);
    message.push(b'\'');
    unsafe {
        crate::api::errors::set_python_error_bytes(
            (&raw mut crate::abi_types::PyExc_AttributeError).cast(),
            &message,
        )
    };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyObject_GetAttrString(
    o: *mut PyObject,
    attr_name: *const c_char,
) -> *mut PyObject {
    if o.is_null() || attr_name.is_null() {
        unsafe { crate::api::errors::PyErr_BadInternalCall() };
        return ptr::null_mut();
    }
    let _object = unsafe { crate::api::refcount::OwnedPyObject::from_borrowed(o) };
    let tp = unsafe { crate::bridge::native_type(o) };
    if tp.is_null() && exception_already_pending() {
        return ptr::null_mut();
    }
    let _type = unsafe { crate::api::refcount::OwnedPyObject::from_borrowed(tp.cast()) };
    // CPython's C-string API gives the legacy slot first refusal. Every other
    // case uses the object-name protocol and its single managed/native boundary.
    if GLOBAL_BRIDGE.molt_handle_for_pyobj(o).is_none()
        && !tp.is_null()
        && let Some(getattr) = unsafe { (*tp).tp_getattr }
    {
        return unsafe {
            crate::api::errors::check_native_result(getattr(o, attr_name), "tp_getattr")
        };
    }
    let name = unsafe { crate::api::strings::PyUnicode_FromString(attr_name) };
    if name.is_null() {
        return ptr::null_mut();
    }
    let result = unsafe { PyObject_GetAttr(o, name) };
    unsafe { crate::api::errors::release_preserving_error(&[name]) };
    result
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyObject_SetAttr(
    o: *mut PyObject,
    attr_name: *mut PyObject,
    v: *mut PyObject,
) -> c_int {
    if o.is_null() || attr_name.is_null() {
        unsafe { crate::api::errors::PyErr_BadInternalCall() };
        return -1;
    }
    if !unsafe { require_attribute_name(attr_name) } {
        return -1;
    }
    if GLOBAL_BRIDGE.molt_handle_for_pyobj(o).is_some() {
        return unsafe { managed_set_attr(o, attr_name, v, AttributeMutation::Normal) };
    }
    let _object = unsafe { crate::api::refcount::OwnedPyObject::from_borrowed(o) };
    let tp = unsafe { crate::bridge::semantic_type(o) };
    if tp.is_null() {
        return unsafe { crate::api::errors::check_native_status(-1, "attribute type resolution") };
    }
    let _type = unsafe { crate::api::refcount::OwnedPyObject::from_borrowed(tp.cast()) };
    if let Some(setattro) = unsafe { (*tp).tp_setattro } {
        return unsafe {
            crate::api::errors::check_native_status(setattro(o, attr_name, v), "tp_setattro")
        };
    }
    // CPython PyObject_SetAttr also tries the legacy `char*` `tp_setattr`
    // slot before giving up.
    if let Some(setattr) = unsafe { (*tp).tp_setattr } {
        let name_ptr = unsafe { crate::api::strings::PyUnicode_AsUTF8(attr_name) };
        if name_ptr.is_null() {
            return -1;
        }
        return unsafe {
            crate::api::errors::check_native_status(setattr(o, name_ptr, v), "tp_setattr")
        };
    }
    // Genuinely slot-less foreign type: CPython raises TypeError, never -1.
    unsafe { setattr_no_slot_type_error(o, attr_name, v) };
    -1
}

/// Set the CPython-shaped `TypeError` for `setattr`/`delattr` on an object whose
/// type exposes no assignment slot (`Objects/object.c PyObject_SetAttr`):
/// `'X' object has {no,only read-only} attributes ({assign to,del} .name)`.
unsafe fn setattr_no_slot_type_error(o: *mut PyObject, attr_name: *mut PyObject, v: *mut PyObject) {
    crate::capi_trace::record_silent_failure("PyObject_SetAttr", None);
    let tp = unsafe { crate::bridge::semantic_type(o) };
    let has_read = !tp.is_null()
        && (unsafe { (*tp).tp_getattro }.is_some() || unsafe { (*tp).tp_getattr }.is_some());
    let kind = if has_read {
        "only read-only attributes"
    } else {
        "no attributes"
    };
    let verb = if v.is_null() { "del" } else { "assign to" };
    let type_name = unsafe { crate::api::typeobj::object_type_name(o, TypeNameForm::TpName100) };
    let Some(attr) = (unsafe { crate::api::strings::unicode_bytes(attr_name) }) else {
        unsafe { crate::api::errors::PyErr_BadArgument() };
        return;
    };
    let mut message = format!("'{type_name}' object has {kind} ({verb} .").into_bytes();
    message.extend_from_slice(attr);
    message.push(b')');
    unsafe {
        crate::api::errors::set_python_error_bytes(
            (&raw mut crate::abi_types::PyExc_TypeError).cast(),
            &message,
        )
    };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyObject_SetAttrString(
    o: *mut PyObject,
    attr_name: *const c_char,
    v: *mut PyObject,
) -> c_int {
    if o.is_null() || attr_name.is_null() {
        unsafe { crate::api::errors::PyErr_BadInternalCall() };
        return -1;
    }
    let _object = unsafe { crate::api::refcount::OwnedPyObject::from_borrowed(o) };
    // Legacy `char*` fast path: dispatch `tp_setattr` directly without minting a
    // str (preserved byte-identical for types that install it).
    let tp = unsafe { crate::bridge::semantic_type(o) };
    if tp.is_null() {
        return unsafe { crate::api::errors::check_native_status(-1, "attribute type resolution") };
    }
    let _type = unsafe { crate::api::refcount::OwnedPyObject::from_borrowed(tp.cast()) };
    if GLOBAL_BRIDGE.molt_handle_for_pyobj(o).is_none()
        && let Some(setattr) = unsafe { (*tp).tp_setattr }
    {
        return unsafe {
            crate::api::errors::check_native_status(setattr(o, attr_name, v), "tp_setattr")
        };
    }
    // Otherwise build a str key and route through the single `PyObject_SetAttr`
    // authority (CPython `PyObject_SetAttrString`), which dispatches `tp_setattro`,
    // routes bridge objects through `object_set_attr`, and raises the
    // no-attributes `TypeError` — the prior bare -1 dropped the assignment.
    let name_obj = unsafe { crate::api::strings::PyUnicode_FromString(attr_name) };
    if name_obj.is_null() {
        return -1;
    }
    let result = unsafe { PyObject_SetAttr(o, name_obj, v) };
    unsafe { crate::api::errors::release_preserving_error(&[name_obj]) };
    result
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyObject_HasAttr(o: *mut PyObject, attr_name: *mut PyObject) -> c_int {
    let mut result = ptr::null_mut();
    let status = unsafe { PyObject_GetOptionalAttr(o, attr_name, &raw mut result) };
    if status > 0 {
        unsafe { crate::api::refcount::Py_DECREF(result) };
        1
    } else {
        // Legacy C hasattr clears the error indicator, including an admitted
        // incoming error. A plain miss itself never manufactured an exception.
        unsafe { crate::api::errors::PyErr_Clear() };
        0
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyObject_GetOptionalAttr(
    o: *mut PyObject,
    attr_name: *mut PyObject,
    result: *mut *mut PyObject,
) -> c_int {
    if result.is_null() {
        unsafe {
            crate::api::errors::PyErr_SetString(
                (&raw mut crate::abi_types::PyExc_SystemError).cast(),
                c"PyObject_GetOptionalAttr result pointer is NULL".as_ptr(),
            )
        };
        return -1;
    }
    unsafe {
        *result = ptr::null_mut();
    }
    if o.is_null() || attr_name.is_null() {
        unsafe { crate::api::errors::PyErr_BadInternalCall() };
        return -1;
    }
    if !unsafe { require_attribute_name(attr_name) } {
        return -1;
    }
    let lookup = if let (Some(object), Some(name)) =
        (resolved_molt_handle(o), resolved_molt_handle(attr_name))
    {
        let value = unsafe {
            (hooks_or_stubs().object_get_attr)(
                object.bits(),
                name.bits(),
                AttributeAccess::Normal,
                ptr::null(),
                true,
            )
        };
        unsafe { attribute_result_from_handle(value) }
    } else {
        unsafe { native_lookup_attr(o, attr_name) }
    };
    match lookup {
        AttributeLookup::Found(value) => {
            unsafe { *result = value.into_ptr() };
            1
        }
        AttributeLookup::Missing => 0,
        AttributeLookup::Error => {
            unsafe {
                crate::api::errors::check_native_result(
                    ptr::null_mut(),
                    "optional attribute lookup",
                )
            };
            if unsafe {
                crate::api::errors::PyErr_ExceptionMatches(
                    (&raw mut crate::abi_types::PyExc_AttributeError).cast(),
                )
            } != 0
            {
                unsafe { crate::api::errors::PyErr_Clear() };
                0
            } else {
                -1
            }
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _PyObject_LookupAttr(
    o: *mut PyObject,
    attr_name: *mut PyObject,
    result: *mut *mut PyObject,
) -> c_int {
    unsafe { PyObject_GetOptionalAttr(o, attr_name, result) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyObject_GetOptionalAttrString(
    o: *mut PyObject,
    attr_name: *const c_char,
    result: *mut *mut PyObject,
) -> c_int {
    if result.is_null() {
        unsafe {
            crate::api::errors::PyErr_SetString(
                (&raw mut crate::abi_types::PyExc_SystemError).cast::<crate::abi_types::PyObject>(),
                c"PyObject_GetOptionalAttrString result pointer is NULL".as_ptr(),
            );
        }
        return -1;
    }
    unsafe {
        *result = ptr::null_mut();
    }
    if attr_name.is_null() {
        return -1;
    }
    let name_obj = unsafe { crate::api::strings::PyUnicode_FromString(attr_name) };
    if name_obj.is_null() {
        return -1;
    }
    let rc = unsafe { PyObject_GetOptionalAttr(o, name_obj, result) };
    unsafe { crate::api::refcount::Py_DECREF(name_obj) };
    rc
}

/// Special methods come from the type MRO, bypassing the instance dictionary
/// and ordinary attribute hooks. Descriptor binding failures are distinct from
/// a missing method and from errors raised by the eventual call.
unsafe fn lookup_optional_special(
    o: *mut PyObject,
    name: NameId,
) -> Result<Option<crate::api::refcount::OwnedPyObject>, crate::ErrorIndicatorSet> {
    let name = unsafe { crate::api::strings::PyUnicode_FromString(name.as_c_str().as_ptr()) };
    if name.is_null() {
        return Err(crate::ErrorIndicatorSet);
    }
    let name = unsafe { crate::api::refcount::ProtectedPyObject::from_owned(name) };
    unsafe { lookup_type_special(o, name.as_ptr()) }
}

/// Type-only lookup that binds. `o` and `name` must be live C objects; the
/// returned descriptor binding owns its reference.
pub(crate) unsafe fn lookup_type_special(
    o: *mut PyObject,
    name: *mut PyObject,
) -> Result<Option<crate::api::refcount::OwnedPyObject>, crate::ErrorIndicatorSet> {
    let Some(lookup) = (unsafe { lookup_type_special_descriptor(o, name) })? else {
        return Ok(None);
    };
    unsafe { bind_type_special(lookup) }
}

/// A special method that is ready for one call.
pub(crate) struct TypeMethod {
    pub(crate) callable: crate::api::refcount::OwnedPyObject,
    /// The callable takes the receiver as its first argument.
    pub(crate) unbound: bool,
}

impl TypeMethod {
    /// One callable that needs no receiver argument.
    unsafe fn with_receiver(
        self,
        receiver: *mut PyObject,
    ) -> Result<crate::api::refcount::OwnedPyObject, crate::ErrorIndicatorSet> {
        if !self.unbound {
            return Ok(self.callable);
        }
        let method = unsafe { PyMethod_New(self.callable.as_ptr(), receiver) };
        if method.is_null() {
            return Err(crate::ErrorIndicatorSet);
        }
        Ok(unsafe { crate::api::refcount::OwnedPyObject::from_owned(method) })
    }
}

/// The special method of `o` as one callable, shared with runtime foreign
/// values. `unbound` is the answer of `slot_lookup::calls_unbound`.
pub unsafe fn lookup_type_callable(
    o: *mut PyObject,
    name: *mut PyObject,
    unbound: bool,
) -> Result<Option<crate::api::refcount::OwnedPyObject>, crate::ErrorIndicatorSet> {
    unsafe {
        if !unbound {
            return lookup_type_special(o, name);
        }
        lookup_type_method(o, name)?
            .map(|method| method.with_receiver(o))
            .transpose()
    }
}

/// CPython's `lookup_maybe_method`: a method descriptor is not bound, so its
/// call checks the receiver.
pub(crate) unsafe fn lookup_type_method(
    o: *mut PyObject,
    name: *mut PyObject,
) -> Result<Option<TypeMethod>, crate::ErrorIndicatorSet> {
    unsafe {
        let Some(lookup) = lookup_type_special_descriptor(o, name)? else {
            return Ok(None);
        };
        let kind = crate::bridge::semantic_type(lookup.descriptor.as_ptr());
        let unbound = !kind.is_null()
            && (*kind).tp_flags & crate::abi_types::Py_TPFLAGS_METHOD_DESCRIPTOR != 0;
        let callable = if unbound {
            Some(lookup.descriptor)
        } else {
            bind_type_special(lookup)?
        };
        Ok(callable.map(|callable| TypeMethod { callable, unbound }))
    }
}

unsafe fn bind_type_special(
    lookup: TypeSpecialDescriptor,
) -> Result<Option<crate::api::refcount::OwnedPyObject>, crate::ErrorIndicatorSet> {
    use crate::api::refcount::OwnedPyObject;
    match unsafe {
        crate::api::descriptor::get(
            lookup.descriptor.as_ptr(),
            lookup.receiver.as_ptr(),
            lookup.owner.as_ptr(),
        )
    } {
        None => Ok(Some(lookup.descriptor)),
        Some(bound) => {
            unsafe { crate::api::refcount::Py_DECREF(lookup.descriptor.into_ptr()) };
            if bound.is_null() {
                Err(crate::ErrorIndicatorSet)
            } else {
                Ok(Some(unsafe { OwnedPyObject::from_owned(bound) }))
            }
        }
    }
}

struct TypeSpecialDescriptor {
    // Drop the descriptor before either owner: its finalizer may reenter lookup.
    descriptor: crate::api::refcount::OwnedPyObject,
    owner: crate::api::refcount::OwnedPyObject,
    receiver: crate::api::refcount::OwnedPyObject,
}

/// Probe the same type MRO without binding or executing a descriptor.
pub unsafe fn has_type_special(
    o: *mut PyObject,
    name: *mut PyObject,
) -> Result<bool, crate::ErrorIndicatorSet> {
    Ok(unsafe { lookup_type_special_descriptor(o, name) }?.is_some())
}

unsafe fn lookup_type_special_descriptor(
    o: *mut PyObject,
    name: *mut PyObject,
) -> Result<Option<TypeSpecialDescriptor>, crate::ErrorIndicatorSet> {
    use crate::api::refcount::OwnedPyObject;
    if o.is_null() || name.is_null() {
        unsafe { crate::api::errors::PyErr_BadInternalCall() };
        return Err(crate::ErrorIndicatorSet);
    }
    let receiver = unsafe { crate::api::refcount::OwnedPyObject::from_borrowed(o) };
    let tp = unsafe { crate::bridge::semantic_type(o) };
    if tp.is_null() {
        if !exception_already_pending() {
            unsafe { crate::api::errors::PyErr_BadInternalCall() };
        }
        return Err(crate::ErrorIndicatorSet);
    }
    let owner = unsafe { OwnedPyObject::from_borrowed(tp.cast()) };
    let descriptor = unsafe { crate::api::typeobj::type_lookup_borrowed(tp, name) }?;
    if descriptor.is_null() {
        return Ok(None);
    }
    let descriptor = unsafe { OwnedPyObject::from_borrowed(descriptor) };
    Ok(Some(TypeSpecialDescriptor {
        receiver,
        owner,
        descriptor,
    }))
}

/// Shared type-special lookup and no-argument call for numeric protocols.
pub(crate) unsafe fn call_optional_special_noargs(
    o: *mut PyObject,
    name: NameId,
) -> Result<Option<*mut PyObject>, crate::ErrorIndicatorSet> {
    match unsafe { lookup_optional_special(o, name) }? {
        None => Ok(None),
        Some(method) => {
            let method = method.into_ptr();
            let result = unsafe { PyObject_CallNoArgs(method) };
            unsafe { crate::api::refcount::Py_DECREF(method) };
            if result.is_null() {
                Err(crate::ErrorIndicatorSet)
            } else {
                Ok(Some(result))
            }
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyObject_HasAttrString(
    o: *mut PyObject,
    attr_name: *const c_char,
) -> c_int {
    let mut result = ptr::null_mut();
    let status = unsafe { PyObject_GetOptionalAttrString(o, attr_name, &raw mut result) };
    if status > 0 {
        unsafe { crate::api::refcount::Py_DECREF(result) };
        1
    } else {
        // Legacy C hasattr clears the error indicator, including an admitted
        // incoming error. A plain miss itself never manufactured an exception.
        unsafe { crate::api::errors::PyErr_Clear() };
        0
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyObject_HasAttrWithError(
    o: *mut PyObject,
    attr_name: *mut PyObject,
) -> c_int {
    let mut result = ptr::null_mut();
    let rc = unsafe { PyObject_GetOptionalAttr(o, attr_name, &raw mut result) };
    if rc > 0 {
        unsafe { crate::api::refcount::Py_DECREF(result) };
        1
    } else {
        rc
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyObject_HasAttrStringWithError(
    o: *mut PyObject,
    attr_name: *const c_char,
) -> c_int {
    let mut result = ptr::null_mut();
    let rc = unsafe { PyObject_GetOptionalAttrString(o, attr_name, &raw mut result) };
    if rc > 0 {
        unsafe { crate::api::refcount::Py_DECREF(result) };
        1
    } else {
        rc
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyObject_GenericGetAttr(
    o: *mut PyObject,
    name: *mut PyObject,
) -> *mut PyObject {
    unsafe { generic_getattr_with_optional_dict(o, name, ptr::null_mut(), 0) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _PyObject_GenericGetAttrWithDict(
    o: *mut PyObject,
    name: *mut PyObject,
    dict: *mut PyObject,
    suppress: c_int,
) -> *mut PyObject {
    unsafe { generic_getattr_with_optional_dict(o, name, dict, suppress) }
}

unsafe fn generic_getattr_with_optional_dict(
    o: *mut PyObject,
    name: *mut PyObject,
    dict: *mut PyObject,
    suppress: c_int,
) -> *mut PyObject {
    match unsafe { generic_lookup_with_optional_dict(o, name, dict, suppress) } {
        AttributeLookup::Missing if suppress != 0 => ptr::null_mut(),
        result => unsafe { required_attribute_result(o, name, result) },
    }
}

pub(crate) unsafe fn generic_lookup_with_optional_dict(
    o: *mut PyObject,
    name: *mut PyObject,
    dict: *mut PyObject,
    suppress: c_int,
) -> AttributeLookup<OwnedPyObject> {
    if o.is_null() || name.is_null() {
        unsafe { crate::api::errors::PyErr_BadInternalCall() };
        return AttributeLookup::Error;
    }
    if !unsafe { require_attribute_name(name) } {
        return AttributeLookup::Error;
    }
    let _object_owner = unsafe { crate::api::refcount::OwnedPyObject::from_borrowed(o) };
    let _name_owner = unsafe { crate::api::refcount::OwnedPyObject::from_borrowed(name) };
    if GLOBAL_BRIDGE.molt_handle_for_pyobj(o).is_some() {
        let Some(object) = (unsafe { crate::bridge::RuntimeValue::acquire(o) }) else {
            return AttributeLookup::Error;
        };
        let logical_type = unsafe { crate::bridge::semantic_type(o) };
        if logical_type.is_null() {
            return AttributeLookup::Error;
        }
        // Dictionary equality may reassign __class__; retain the captured
        // logical owner while the runtime completes its lookup transaction.
        let _type_owner =
            unsafe { crate::api::refcount::OwnedPyObject::from_borrowed(logical_type.cast()) };
        let Some(name) = (unsafe { crate::bridge::RuntimeValue::acquire(name) }) else {
            return AttributeLookup::Error;
        };
        let dictionary = if dict.is_null() {
            None
        } else {
            let Some(dictionary) = (unsafe { crate::bridge::RuntimeValue::acquire(dict) }) else {
                return AttributeLookup::Error;
            };
            Some(dictionary)
        };
        let dictionary_bits = dictionary.as_ref().map(crate::bridge::RuntimeValue::bits);
        let result = unsafe {
            (hooks_or_stubs().object_get_attr)(
                object.bits(),
                name.bits(),
                AttributeAccess::Generic,
                dictionary_bits
                    .as_ref()
                    .map_or(ptr::null(), |bits| bits as *const u64),
                suppress != 0,
            )
        };
        return unsafe { attribute_result_from_handle(result) };
    }
    let tp = unsafe { crate::bridge::native_type(o) };
    if tp.is_null() {
        return AttributeLookup::Error;
    }
    let _type_owner = unsafe { crate::api::refcount::OwnedPyObject::from_borrowed(tp.cast()) };
    let descr = match unsafe { crate::api::typeobj::type_lookup_borrowed(tp, name) } {
        Ok(descr) => descr,
        Err(crate::ErrorIndicatorSet) => return AttributeLookup::Error,
    };
    let descr_owner = unsafe { crate::api::refcount::OwnedPyObject::from_borrowed(descr) };
    let descr = descr_owner.as_ptr();
    let is_data = match unsafe { crate::api::descriptor::is_data(descr) } {
        Ok(value) => value,
        Err(crate::ErrorIndicatorSet) => return AttributeLookup::Error,
    };
    if is_data && let Some(result) = unsafe { crate::api::descriptor::get(descr, o, tp.cast()) } {
        unsafe { crate::api::descriptor::suppress_attribute_error(suppress, result) };
        return if result.is_null() && suppress != 0 && !exception_already_pending() {
            AttributeLookup::Missing
        } else {
            unsafe { owned_attribute_result(result) }
        };
    }
    // Instance dict: when the caller passed none, load the object's OWN dict from
    // `tp_dictoffset` (CPython `_PyObject_GenericGetAttrWithDict` reads the
    // managed/computed instance dict between the data- and non-data-descriptor
    // tiers). The prior code only consulted an explicitly-passed dict, so every
    // instance attribute was invisible and never shadowed a non-data descriptor.
    // Read-only — no dict is materialized on the attribute-read hot path.
    let mut inst_dict = dict;
    if inst_dict.is_null() {
        let dictptr = unsafe { _PyObject_GetDictPtr(o) };
        if !dictptr.is_null() {
            inst_dict = unsafe { *dictptr };
        }
    }
    if !inst_dict.is_null() {
        let _dict_owner = unsafe { crate::api::refcount::OwnedPyObject::from_borrowed(inst_dict) };
        let mut result = ptr::null_mut();
        let status =
            unsafe { crate::api::mapping::PyDict_GetItemRef(inst_dict, name, &raw mut result) };
        drop(_dict_owner);
        match status {
            1 => return unsafe { owned_attribute_result(result) },
            -1 => {
                unsafe { crate::api::descriptor::suppress_attribute_error(suppress, result) };
                if exception_already_pending() {
                    return AttributeLookup::Error;
                }
            }
            _ => {}
        }
    }
    if !descr.is_null() {
        if let Some(result) = unsafe { crate::api::descriptor::get(descr, o, tp.cast()) } {
            unsafe { crate::api::descriptor::suppress_attribute_error(suppress, result) };
            return if result.is_null() && suppress != 0 && !exception_already_pending() {
                AttributeLookup::Missing
            } else {
                unsafe { owned_attribute_result(result) }
            };
        }
        unsafe { crate::api::refcount::Py_INCREF(descr) };
        return AttributeLookup::Found(unsafe { OwnedPyObject::from_owned(descr) });
    }
    AttributeLookup::Missing
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyObject_GenericGetDict(
    o: *mut PyObject,
    _context: *mut c_void,
) -> *mut PyObject {
    if o.is_null() {
        return ptr::null_mut();
    }
    let tp = unsafe { crate::bridge::native_type(o) };
    if tp.is_null() {
        return ptr::null_mut();
    }
    let slot = unsafe { _PyObject_GetDictPtr(o) };
    if slot.is_null() {
        // CPython `PyObject_GenericGetDict` raises `AttributeError: This object
        // has no __dict__` rather than returning a bare NULL. (Managed-dict /
        // storage has no native dictionary slot.)
        unsafe {
            crate::api::errors::PyErr_SetString(
                (&raw mut crate::abi_types::PyExc_AttributeError)
                    .cast::<crate::abi_types::PyObject>(),
                c"This object has no __dict__".as_ptr(),
            );
        }
        return ptr::null_mut();
    }
    let dict = unsafe { *slot };
    if dict.is_null() {
        let new_dict = unsafe { crate::api::mapping::PyDict_New() };
        if new_dict.is_null() {
            return ptr::null_mut();
        }
        unsafe {
            *slot = new_dict;
            crate::api::refcount::Py_INCREF(new_dict);
        }
        return new_dict;
    }
    unsafe { crate::api::refcount::Py_INCREF(dict) };
    dict
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyObject_GenericSetDict(
    o: *mut PyObject,
    value: *mut PyObject,
    _context: *mut c_void,
) -> c_int {
    if o.is_null() {
        return -1;
    }
    let tp = unsafe { crate::bridge::native_type(o) };
    if tp.is_null() {
        return -1;
    }
    if !value.is_null() && unsafe { crate::api::mapping::PyDict_Check(value) } == 0 {
        unsafe {
            crate::api::errors::PyErr_SetString(
                (&raw mut crate::abi_types::PyExc_TypeError).cast(),
                c"__dict__ must be set to a dictionary".as_ptr(),
            )
        };
        return -1;
    }
    let slot = unsafe { _PyObject_GetDictPtr(o) };
    if slot.is_null() {
        // CPython raises `AttributeError: This object has no __dict__` rather
        // than a bare -1.
        unsafe {
            crate::api::errors::PyErr_SetString(
                (&raw mut crate::abi_types::PyExc_AttributeError)
                    .cast::<crate::abi_types::PyObject>(),
                c"This object has no __dict__".as_ptr(),
            );
        }
        return -1;
    }
    unsafe {
        // A NULL `value` clears the dict (CPython permits `del obj.__dict__`),
        // rather than the prior blanket -1 rejection.
        if !value.is_null() {
            crate::api::refcount::Py_INCREF(value);
        }
        let old = *slot;
        *slot = value;
        crate::api::refcount::Py_XDECREF(old);
    }
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _PyObject_GetDictPtr(o: *mut PyObject) -> *mut *mut PyObject {
    if o.is_null() {
        return ptr::null_mut();
    }
    let tp = unsafe { crate::bridge::native_type(o) };
    if tp.is_null() {
        return ptr::null_mut();
    }
    if let Some(word) = unsafe { crate::api::typeobj::managed_dictionary(o, tp) } {
        return word;
    }
    let mut offset = unsafe { (*tp).tp_dictoffset };
    if offset == 0 {
        return ptr::null_mut();
    }
    if offset < 0 {
        let count = if unsafe { (*tp).tp_itemsize } != 0 {
            let Some(count) = (unsafe { (*o.cast::<PyVarObject>()).ob_size }).checked_abs() else {
                return ptr::null_mut();
            };
            count
        } else {
            0
        };
        let Some(size) =
            (unsafe { crate::api::memory::native_object_layout_size(tp, count, false) })
                .and_then(|size| isize::try_from(size).ok())
        else {
            return ptr::null_mut();
        };
        let Some(computed) = size.checked_add(offset) else {
            return ptr::null_mut();
        };
        if computed < std::mem::size_of::<PyObject>() as isize {
            return ptr::null_mut();
        }
        offset = computed;
    }
    unsafe { (o.cast::<u8>()).offset(offset) }.cast::<*mut PyObject>()
}

/// The public name from CPython 3.13.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyObject_ClearManagedDict(o: *mut PyObject) {
    unsafe { _PyObject_ClearManagedDict(o) }
}

/// The public name from CPython 3.13.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyObject_VisitManagedDict(
    o: *mut PyObject,
    visit: Option<crate::abi_types::PyGcVisitProc>,
    arg: *mut c_void,
) -> c_int {
    unsafe { _PyObject_VisitManagedDict(o, visit, arg) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _PyObject_ClearManagedDict(o: *mut PyObject) {
    if o.is_null() {
        return;
    }
    let tp = unsafe { crate::bridge::native_type(o) };
    if tp.is_null() {
        return;
    }
    let slot = unsafe { _PyObject_GetDictPtr(o) };
    if slot.is_null() {
        return;
    }
    unsafe {
        let old = *slot;
        *slot = ptr::null_mut();
        crate::api::refcount::Py_XDECREF(old);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _PyObject_VisitManagedDict(
    o: *mut PyObject,
    visit: Option<crate::abi_types::PyGcVisitProc>,
    arg: *mut c_void,
) -> c_int {
    if o.is_null() {
        return 0;
    }
    let Some(visit) = visit else {
        return 0;
    };
    let tp = unsafe { crate::bridge::native_type(o) };
    if tp.is_null() {
        return 0;
    }
    let slot = unsafe { _PyObject_GetDictPtr(o) };
    if slot.is_null() {
        return 0;
    }
    let dict = unsafe { *slot };
    if dict.is_null() {
        0
    } else {
        unsafe { visit(dict, arg) }
    }
}

fn code_result(object: crate::hooks::OwnedHandleResult) -> *mut PyCodeObject {
    match object.decode() {
        crate::hooks::DecodedHandleResult::Ok(bits) => {
            unsafe { GLOBAL_BRIDGE.owned_handle_to_pyobj(bits) }.cast()
        }
        _ => {
            unsafe { crate::bridge::ensure_result_error(c"could not create code metadata") };
            ptr::null_mut()
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyCode_Check(code: *mut PyObject) -> c_int {
    c_int::from(!code.is_null() && GLOBAL_BRIDGE.has_code_layout(code))
}

unsafe fn code_field(
    code: *mut PyCodeObject,
    field: impl FnOnce(*mut PyCodeObject) -> *mut PyObject,
) -> *mut PyObject {
    let _gil = crate::hooks::RuntimeGilGuard::ensure();
    if unsafe { PyCode_Check(code.cast()) } == 0 {
        unsafe { crate::api::errors::PyErr_BadInternalCall() };
        return ptr::null_mut();
    }
    unsafe { Py_XNewRef(field(code)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyCode_GetCode(code: *mut PyCodeObject) -> *mut PyObject {
    unsafe { code_field(code, |code| (*(*code)._co_cached)._co_code) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyCode_GetVarnames(code: *mut PyCodeObject) -> *mut PyObject {
    unsafe { code_field(code, |code| (*(*code)._co_cached)._co_varnames) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyCode_GetCellvars(code: *mut PyCodeObject) -> *mut PyObject {
    unsafe { code_field(code, |code| (*(*code)._co_cached)._co_cellvars) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyCode_GetFreevars(code: *mut PyCodeObject) -> *mut PyObject {
    unsafe { code_field(code, |code| (*(*code)._co_cached)._co_freevars) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyCode_GetFileName(code: *mut PyCodeObject) -> *mut PyObject {
    unsafe { code_field(code, |code| (*code).co_filename) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyCode_NewEmpty(
    filename: *const c_char,
    funcname: *const c_char,
    firstlineno: c_int,
) -> *mut PyCodeObject {
    if filename.is_null() || funcname.is_null() {
        unsafe { crate::api::errors::PyErr_BadInternalCall() };
        return ptr::null_mut();
    }
    let _gil = crate::hooks::RuntimeGilGuard::ensure();
    let filename = unsafe { std::ffi::CStr::from_ptr(filename) }.to_bytes();
    let name = unsafe { std::ffi::CStr::from_ptr(funcname) }.to_bytes();
    let object = unsafe {
        (crate::hooks::hooks_or_stubs().code_empty)(
            filename.as_ptr(),
            filename.len(),
            name.as_ptr(),
            name.len(),
            firstlineno,
        )
    };
    code_result(object)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyUnstable_Code_NewWithPosOnlyArgs(
    argcount: c_int,
    posonlyargcount: c_int,
    kwonlyargcount: c_int,
    nlocals: c_int,
    stacksize: c_int,
    flags: c_int,
    code: *mut PyObject,
    consts: *mut PyObject,
    names: *mut PyObject,
    varnames: *mut PyObject,
    freevars: *mut PyObject,
    cellvars: *mut PyObject,
    filename: *mut PyObject,
    name: *mut PyObject,
    qualname: *mut PyObject,
    firstlineno: c_int,
    linetable: *mut PyObject,
    exceptiontable: *mut PyObject,
) -> *mut PyCodeObject {
    let _gil = crate::hooks::RuntimeGilGuard::ensure();
    let mut metadata = [0; 11];
    for (dest, object) in metadata.iter_mut().zip([
        code,
        consts,
        names,
        varnames,
        freevars,
        cellvars,
        filename,
        name,
        qualname,
        linetable,
        exceptiontable,
    ]) {
        *dest = unsafe { crate::bridge::molt_capi_pyobj_to_handle(object) };
        if *dest == 0 {
            unsafe {
                crate::bridge::ensure_result_error(c"code metadata requires owned Python objects")
            };
            return ptr::null_mut();
        }
    }
    let [
        bytecode,
        consts,
        names,
        varnames,
        freevars,
        cellvars,
        filename,
        name,
        qualname,
        linetable,
        exceptiontable,
    ] = metadata;
    let metadata = crate::hooks::CodeInspectionInput {
        argcount,
        posonlyargcount,
        kwonlyargcount,
        nlocals,
        flags,
        stacksize,
        firstlineno,
        bytecode,
        consts,
        names,
        varnames,
        freevars,
        cellvars,
        filename,
        name,
        qualname,
        linetable,
        exceptiontable,
    };
    code_result(unsafe { (crate::hooks::hooks_or_stubs().code_from_metadata)(&raw const metadata) })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyUnstable_Object_IsUniquelyReferenced(obj: *mut PyObject) -> c_int {
    if obj.is_null() {
        return 0;
    }
    let _runtime_gil = crate::hooks::RuntimeGilGuard::ensure();
    if let Some(unique) = unsafe { GLOBAL_BRIDGE.managed_is_uniquely_referenced(obj) } {
        return c_int::from(unique);
    }
    unsafe { ((*obj).refcount.get() == 1) as c_int }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyUnstable_Object_IsUniqueReferencedTemporary(
    _obj: *mut PyObject,
) -> c_int {
    // A single semantic owner does not prove temporary argument provenance.
    // CPython additionally observes an owning operand-stack reference. The
    // compiled ABI does not expose that fact, so this optimization declines.
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyUnstable_Object_EnableDeferredRefcount(_obj: *mut PyObject) -> c_int {
    // This runtime does not implement deferred reference counting. CPython's
    // API permits refusal, including unconditionally on its GIL-enabled build.
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyUnstable_SetImmortal(obj: *mut PyObject) -> c_int {
    if obj.is_null() {
        return 0;
    }
    let _runtime_gil = crate::hooks::RuntimeGilGuard::ensure();
    // CPython's unstable API accepts only a uniquely referenced non-Unicode
    // object. A managed view's borrowed bias is not its Python owner count.
    if unsafe { crate::api::strings::PyUnicode_Check(obj) } != 0 {
        return 0;
    }
    let promoted = match unsafe { GLOBAL_BRIDGE.managed_try_set_immortal(obj) } {
        Some(promoted) => promoted,
        None => unsafe {
            if (*obj).refcount.get() != 1 {
                false
            } else {
                (*obj).refcount.set(crate::abi_types::IMMORTAL_REFCNT);
                true
            }
        },
    };
    if promoted {
        unsafe { crate::api::memory::PyObject_GC_UnTrack(obj.cast()) };
    }
    c_int::from(promoted)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _Py_IsOwnedByCurrentThread(_obj: *mut PyObject) -> c_int {
    1
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyFrame_New(
    tstate: *mut PyThreadState,
    code: *mut PyCodeObject,
    globals: *mut PyObject,
    locals: *mut PyObject,
) -> *mut PyFrameObject {
    let _gil = crate::hooks::RuntimeGilGuard::ensure();
    if tstate.is_null() || code.is_null() || globals.is_null() {
        unsafe { crate::api::errors::PyErr_BadInternalCall() };
        return ptr::null_mut();
    }
    assert_current_thread_state(tstate, "PyFrame_New");
    let code = unsafe { crate::bridge::molt_capi_pyobj_to_handle(code.cast()) };
    let globals = unsafe { crate::bridge::molt_capi_pyobj_to_handle(globals) };
    let locals_bits = unsafe { crate::bridge::molt_capi_pyobj_to_handle(locals) };
    if code == 0 || globals == 0 || (!locals.is_null() && locals_bits == 0) {
        unsafe { crate::bridge::ensure_result_error(c"invalid frame metadata operands") };
        return ptr::null_mut();
    }
    let result = unsafe { (hooks_or_stubs().frame_create)(code, globals, locals_bits) };
    frame_result(result).cast()
}

fn frame_result(result: crate::hooks::OwnedHandleResult) -> *mut PyObject {
    match result.decode() {
        crate::hooks::DecodedHandleResult::Ok(bits) => unsafe {
            GLOBAL_BRIDGE.owned_handle_to_pyobj(bits)
        },
        crate::hooks::DecodedHandleResult::Missing => ptr::null_mut(),
        crate::hooks::DecodedHandleResult::Error => {
            unsafe { crate::bridge::ensure_result_error(c"could not inspect a frame") };
            ptr::null_mut()
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyFrame_Check(frame: *mut PyObject) -> c_int {
    let _gil = crate::hooks::RuntimeGilGuard::ensure();
    let Some(handle) = GLOBAL_BRIDGE.molt_handle_for_pyobj(frame) else {
        return 0;
    };
    c_int::from(hooks_or_stubs().classify_heap.is_some_and(|classify| {
        (unsafe { classify(handle.bits()) }) == crate::abi_types::MoltTypeTag::Frame
    }))
}

unsafe fn frame_part(
    frame: *mut PyFrameObject,
    part: crate::hooks::FrameInspectionPart,
) -> *mut PyObject {
    let _gil = crate::hooks::RuntimeGilGuard::ensure();
    let handle = unsafe { crate::bridge::molt_capi_pyobj_to_handle(frame.cast()) };
    if handle == 0 {
        unsafe { crate::bridge::ensure_result_error(c"invalid frame operand") };
        return ptr::null_mut();
    }
    frame_result(unsafe { (hooks_or_stubs().frame_inspection)(handle, part) })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyFrame_GetCode(frame: *mut PyFrameObject) -> *mut PyCodeObject {
    unsafe { frame_part(frame, crate::hooks::FrameInspectionPart::Code) }.cast()
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyFrame_GetBack(frame: *mut PyFrameObject) -> *mut PyFrameObject {
    unsafe { frame_part(frame, crate::hooks::FrameInspectionPart::Back) }.cast()
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyFrame_GetBuiltins(frame: *mut PyFrameObject) -> *mut PyObject {
    unsafe { frame_part(frame, crate::hooks::FrameInspectionPart::Builtins) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyFrame_GetGlobals(frame: *mut PyFrameObject) -> *mut PyObject {
    unsafe { frame_part(frame, crate::hooks::FrameInspectionPart::Globals) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyFrame_GetLocals(frame: *mut PyFrameObject) -> *mut PyObject {
    unsafe { frame_part(frame, crate::hooks::FrameInspectionPart::Locals) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyFrame_GetGenerator(frame: *mut PyFrameObject) -> *mut PyObject {
    unsafe { frame_part(frame, crate::hooks::FrameInspectionPart::Generator) }
}

unsafe fn frame_position(
    frame: *mut PyFrameObject,
    part: crate::hooks::FrameInspectionPart,
) -> c_int {
    let number = unsafe { OwnedPyObject::from_owned(frame_part(frame, part)) };
    if number.as_ptr().is_null() {
        return -1;
    }
    let value = unsafe { crate::api::numbers::PyLong_AsLong(number.as_ptr()) };
    match c_int::try_from(value) {
        Ok(value) => value,
        Err(_) => {
            unsafe {
                crate::api::errors::PyErr_SetString(
                    (&raw mut crate::abi_types::PyExc_OverflowError).cast(),
                    c"frame position exceeds C int".as_ptr(),
                );
            }
            -1
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyFrame_GetLineNumber(frame: *mut PyFrameObject) -> c_int {
    unsafe { frame_position(frame, crate::hooks::FrameInspectionPart::Line) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyFrame_GetLasti(frame: *mut PyFrameObject) -> c_int {
    unsafe { frame_position(frame, crate::hooks::FrameInspectionPart::LastInstruction) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyFrame_GetVar(
    frame: *mut PyFrameObject,
    name: *mut PyObject,
) -> *mut PyObject {
    unsafe {
        if crate::api::strings::PyUnicode_Check(name) == 0 {
            crate::api::errors::PyErr_SetString(
                (&raw mut crate::abi_types::PyExc_TypeError).cast(),
                c"frame variable name must be str".as_ptr(),
            );
            return ptr::null_mut();
        }
        let locals = OwnedPyObject::from_owned(PyFrame_GetLocals(frame));
        if locals.as_ptr().is_null() {
            return ptr::null_mut();
        }
        let value = PyObject_GetItem(locals.as_ptr(), name);
        if value.is_null()
            && crate::api::errors::PyErr_ExceptionMatches(
                (&raw mut crate::abi_types::PyExc_KeyError).cast(),
            ) != 0
        {
            crate::api::errors::PyErr_Clear();
            return crate::api::errors::PyErr_Format(
                (&raw mut crate::abi_types::PyExc_NameError).cast(),
                c"variable %R does not exist".as_ptr(),
                name,
            );
        }
        value
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyFrame_GetVarString(
    frame: *mut PyFrameObject,
    name: *const c_char,
) -> *mut PyObject {
    let name =
        unsafe { OwnedPyObject::from_owned(crate::api::strings::PyUnicode_FromString(name)) };
    if name.as_ptr().is_null() {
        return ptr::null_mut();
    }
    unsafe { PyFrame_GetVar(frame, name.as_ptr()) }
}

unsafe fn frame_from_thread(tstate: *mut PyThreadState) -> crate::hooks::OwnedHandleResult {
    if let Some(identity) = frame_thread_identity(tstate) {
        unsafe { (hooks_or_stubs().frame_from_thread)(tstate, identity) }
    } else {
        crate::hooks::OwnedHandleResult::missing()
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyThreadState_GetFrame(tstate: *mut PyThreadState) -> *mut PyFrameObject {
    let _gil = crate::hooks::RuntimeGilGuard::ensure();
    let _ = registered_thread_state(tstate, "PyThreadState_GetFrame");
    frame_result(unsafe { frame_from_thread(tstate) }).cast()
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyEval_GetFrame() -> *mut PyFrameObject {
    let _gil = crate::hooks::RuntimeGilGuard::ensure();
    let Some(tstate) = existing_current_thread_state() else {
        return ptr::null_mut();
    };
    match unsafe { frame_from_thread(tstate) }.decode() {
        crate::hooks::DecodedHandleResult::Ok(bits) => {
            let result = unsafe { GLOBAL_BRIDGE.handle_to_borrowed_pyobj(bits) };
            unsafe { (hooks_or_stubs().dec_ref)(bits) };
            result.cast()
        }
        crate::hooks::DecodedHandleResult::Missing => ptr::null_mut(),
        crate::hooks::DecodedHandleResult::Error => {
            unsafe { crate::bridge::ensure_result_error(c"could not inspect the current frame") };
            ptr::null_mut()
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyTraceBack_Here(frame: *mut PyFrameObject) -> c_int {
    use crate::api::errors::{
        PyErr_BadInternalCall, PyErr_GetRaisedException, PyErr_SetRaisedException,
        PyException_GetTraceback, PyException_SetTraceback, chain_owned_exception_context,
    };
    let _gil = crate::hooks::RuntimeGilGuard::ensure();
    let exception = unsafe { OwnedPyObject::from_owned(PyErr_GetRaisedException()) };
    if exception.as_ptr().is_null() {
        unsafe { PyErr_BadInternalCall() };
        return -1;
    }
    let append = || unsafe {
        let frame = crate::bridge::molt_capi_pyobj_to_handle(frame.cast());
        if frame == 0 {
            return false;
        }
        let previous = OwnedPyObject::from_owned(PyException_GetTraceback(exception.as_ptr()));
        if exception_already_pending() {
            return false;
        }
        let bits = crate::bridge::molt_capi_pyobj_to_handle(previous.as_ptr());
        if bits == 0 && !previous.as_ptr().is_null() {
            return false;
        }
        let result = (hooks_or_stubs().traceback_create)(frame, bits);
        let crate::hooks::DecodedHandleResult::Ok(traceback) = result.decode() else {
            return false;
        };
        let traceback = OwnedPyObject::from_owned(GLOBAL_BRIDGE.owned_handle_to_pyobj(traceback));
        !traceback.as_ptr().is_null()
            && PyException_SetTraceback(exception.as_ptr(), traceback.as_ptr()) == 0
    };
    if append() {
        unsafe { PyErr_SetRaisedException(exception.into_ptr()) };
        if exception_already_pending() {
            return 0;
        }
        unsafe {
            crate::bridge::ensure_result_error(c"could not restore the traceback's exception")
        };
        return -1;
    }
    unsafe {
        crate::bridge::ensure_result_error(c"could not attach a traceback");
        let failure = OwnedPyObject::from_owned(PyErr_GetRaisedException());
        if !failure.as_ptr().is_null()
            && chain_owned_exception_context(failure.as_ptr(), exception.into_ptr())
        {
            PyErr_SetRaisedException(failure.into_ptr());
        }
    }
    -1
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyTraceBack_Print(traceback: *mut PyObject, file: *mut PyObject) -> c_int {
    if traceback.is_null() {
        return 0;
    }
    let _gil = crate::hooks::RuntimeGilGuard::ensure();
    let traceback = unsafe { crate::bridge::molt_capi_pyobj_to_handle(traceback) };
    if traceback == 0 {
        unsafe { crate::bridge::ensure_result_error(c"invalid traceback output operands") };
        return -1;
    }
    let Some(file) = (unsafe { GLOBAL_BRIDGE.molt_value_for_pyobj(file) }) else {
        unsafe { crate::bridge::ensure_result_error(c"invalid traceback output file") };
        return -1;
    };
    let hooks = hooks_or_stubs();
    let status = unsafe { (hooks.traceback_print)(traceback, file) };
    crate::api::errors::with_preserved_error(|| unsafe { (hooks.dec_ref)(file) });
    if status != 0 {
        unsafe { crate::bridge::ensure_result_error(c"could not write a traceback") };
    }
    status
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyObject_GenericSetAttr(
    o: *mut PyObject,
    name: *mut PyObject,
    value: *mut PyObject,
) -> c_int {
    if o.is_null() || name.is_null() {
        unsafe {
            crate::api::errors::PyErr_SetString(
                (&raw mut crate::abi_types::PyExc_TypeError).cast::<crate::abi_types::PyObject>(),
                c"NULL argument to PyObject_GenericSetAttr".as_ptr(),
            );
        }
        return -1;
    }
    if !unsafe { require_attribute_name(name) } {
        return -1;
    }
    if GLOBAL_BRIDGE.molt_handle_for_pyobj(o).is_some() {
        return unsafe { managed_set_attr(o, name, value, AttributeMutation::Generic) };
    }
    // ── Foreign object (bridge miss): CPython `_PyObject_GenericSetAttrWithDict`
    // — a data descriptor's `tp_descr_set` wins, else assign into the instance
    // `__dict__` at `tp_dictoffset`, else an honest `AttributeError`. The prior
    // bare -1 did none of this and left no exception. ──
    unsafe { foreign_generic_setattr(o, name, value) }
}

/// Normal and explicit generic mutations share operand custody and error
/// transfer. Recognition precedes observation so a failed managed commit never
/// falls through to foreign physical storage.
pub(crate) unsafe fn managed_set_attr(
    object: *mut PyObject,
    name: *mut PyObject,
    value: *mut PyObject,
    access: AttributeMutation,
) -> c_int {
    let Some(object) = (unsafe { crate::bridge::RuntimeValue::acquire(object) }) else {
        return -1;
    };
    let Some(name) = (unsafe { crate::bridge::RuntimeValue::acquire(name) }) else {
        return -1;
    };
    let value_owner = if value.is_null() {
        None
    } else {
        let Some(owner) = (unsafe { crate::bridge::RuntimeValue::acquire(value) }) else {
            return -1;
        };
        Some(owner)
    };
    let status = unsafe {
        (hooks_or_stubs().object_set_attr)(
            object.bits(),
            name.bits(),
            value_owner
                .as_ref()
                .map_or(0, crate::bridge::RuntimeValue::bits),
            value.is_null(),
            access,
        )
    };
    unsafe { crate::api::errors::check_native_status(status, "attribute mutation") }
}

/// Foreign-object `setattr`, mirroring CPython `_PyObject_GenericSetAttrWithDict`
/// (Objects/object.c): data-descriptor `tp_descr_set` → instance `__dict__`
/// (create-on-assign, delete-on-NULL) → CPython-shaped `AttributeError`.
unsafe fn foreign_generic_setattr(
    o: *mut PyObject,
    name: *mut PyObject,
    value: *mut PyObject,
) -> c_int {
    let tp = unsafe { crate::bridge::native_type(o) };
    if tp.is_null() {
        return -1;
    }
    // A data descriptor (one whose type defines `tp_descr_set`) takes priority.
    let _type_owner = unsafe { crate::api::refcount::OwnedPyObject::from_borrowed(tp.cast()) };
    let descr = match unsafe { crate::api::typeobj::type_lookup_borrowed(tp, name) } {
        Ok(descr) => descr,
        Err(crate::ErrorIndicatorSet) => return -1,
    };
    let descr_owner = unsafe { crate::api::refcount::OwnedPyObject::from_borrowed(descr) };
    let descr = descr_owner.as_ptr();
    if let Some(result) = unsafe { crate::api::descriptor::set(descr, o, value) } {
        return result;
    }
    // Instance `__dict__` at `tp_dictoffset`.
    let dictptr = unsafe { _PyObject_GetDictPtr(o) };
    if !dictptr.is_null() {
        if value.is_null() {
            // Delete: an absent key is an AttributeError (CPython maps the
            // dict's KeyError to AttributeError on the delattr path).
            let d = unsafe { *dictptr };
            if d.is_null() {
                unsafe { attribute_error_missing_obj(o, name) };
                return -1;
            }
            let _dict_owner = unsafe { crate::api::refcount::OwnedPyObject::from_borrowed(d) };
            let rc = unsafe { crate::api::mapping::PyDict_DelItem(d, name) };
            drop(_dict_owner);
            if rc < 0
                && unsafe {
                    crate::api::errors::PyErr_ExceptionMatches(
                        (&raw mut crate::abi_types::PyExc_KeyError)
                            .cast::<crate::abi_types::PyObject>(),
                    )
                } != 0
            {
                unsafe {
                    crate::api::errors::PyErr_Clear();
                    attribute_error_missing_obj(o, name);
                }
            }
            return rc;
        }
        let mut d = unsafe { *dictptr };
        if d.is_null() {
            d = unsafe { crate::api::mapping::PyDict_New() };
            if d.is_null() {
                return -1;
            }
            unsafe { *dictptr = d };
        }
        let _dict_owner = unsafe { crate::api::refcount::OwnedPyObject::from_borrowed(d) };
        return unsafe { crate::api::mapping::PyDict_SetItem(d, name, value) };
    }
    // No descriptor and no instance dict: CPython raises AttributeError — either
    // "has no attribute" (nothing found) or "attribute is read-only" (a non-data
    // descriptor exists but there is nowhere to store the value).
    crate::capi_trace::record_silent_failure("PyObject_GenericSetAttr", None);
    let type_name = unsafe { crate::api::typeobj::object_type_name(o, TypeNameForm::TpName100) };
    let Some(attr) = (unsafe { crate::api::strings::unicode_bytes(name) }) else {
        unsafe { crate::api::errors::PyErr_BadArgument() };
        return -1;
    };
    let mut message = if descr.is_null() {
        format!("'{type_name}' object has no attribute '").into_bytes()
    } else {
        format!("'{type_name}' object attribute '").into_bytes()
    };
    message.extend_from_slice(attr);
    message.extend_from_slice(if descr.is_null() {
        b"'"
    } else {
        b"' is read-only"
    });
    unsafe {
        crate::api::errors::set_python_error_bytes(
            (&raw mut crate::abi_types::PyExc_AttributeError).cast(),
            &message,
        )
    };

    -1
}

// ─── Truthiness / identity ────────────────────────────────────────────────

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyObject_IsTrue(o: *mut PyObject) -> c_int {
    if o.is_null() {
        return 0;
    }
    // ── Tier 1: singletons — byte-identical zero-overhead fast path. ──
    if std::ptr::eq(o, (&raw mut Py_True).cast::<PyObject>()) {
        return 1;
    }
    if std::ptr::eq(o, (&raw mut Py_False).cast::<PyObject>()) || std::ptr::eq(o, &raw mut Py_None)
    {
        return 0;
    }
    // Observation commits mutable C projections before Python reads them.
    // A failed managed commit must not enter the foreign slot fallback.
    let Some(observed) = crate::bridge::observe_pyobject(o) else {
        return -1;
    };
    if let crate::bridge::ResolvedPyObject::ManagedMolt(value) = observed {
        let bits = value.bits();
        let obj = value.decode();
        // Scalar fast paths — preserved byte-identical.
        if obj.is_none() {
            return 0;
        }
        if obj.is_bool() {
            return obj.as_bool().unwrap_or(false) as c_int;
        }
        if obj.is_int() {
            return (obj.as_int().unwrap_or(0) != 0) as c_int;
        }
        if obj.is_float() {
            return (obj.as_float().unwrap_or(0.0) != 0.0) as c_int;
        }
        // Storage kind cannot decide a managed object's truth: its actual
        // class owns __bool__/__len__, including overrides and exceptions.
        let truth = unsafe { (hooks_or_stubs().object_is_true)(bits) };
        if unsafe { crate::api::errors::check_native_status(truth, "object truth inquiry") } < 0 {
            return -1;
        }
        return c_int::from(truth != 0);
    }
    // ── Tier 3: foreign / slot dispatch — `nb_bool → mp_length → sq_length`,
    // byte-for-byte as Objects/object.c `PyObject_IsTrue`. The prior `None => 1`
    // never consulted a foreign object's slots (`bool(np.array(...))` was always
    // 1 and never raised for a multi-element array). ──
    unsafe { object_is_true_via_slots(o) }
}

/// Foreign / slot-based truthiness: dispatch `nb_bool → mp_length → sq_length`
/// and default to truthy, byte-for-byte as `Objects/object.c PyObject_IsTrue`.
/// Reads the type's slot structs directly (no bridge lock) so the always-on hot
/// path stays lean. Returns 0/1, or -1 with the slot's pending exception.
unsafe fn object_is_true_via_slots(o: *mut PyObject) -> c_int {
    let tp = unsafe { (*o).ob_type };
    if tp.is_null() {
        return 1;
    }
    // `nb_bool` (inquiry: `int (*)(PyObject*)`).
    let num = unsafe { (*tp).tp_as_number };
    if !num.is_null()
        && let Some(inquiry) = unsafe { (*num).nb_bool }
    {
        let res = unsafe { inquiry(o) };
        return if res > 0 { 1 } else { res };
    }
    // `mp_length`, then `sq_length` (lenfunc: `Py_ssize_t (*)(PyObject*)`).
    let m = unsafe { (*tp).tp_as_mapping };
    if !m.is_null()
        && let Some(slot) = unsafe { (*m).mp_length }
    {
        return unsafe { len_slot_truthiness(o, slot) };
    }
    let seq = unsafe { (*tp).tp_as_sequence };
    if !seq.is_null()
        && let Some(slot) = unsafe { (*seq).sq_length }
    {
        return unsafe { len_slot_truthiness(o, slot) };
    }
    // No `nb_bool`/`mp_length`/`sq_length`: CPython returns 1 (truthy default).
    1
}

/// Call a `lenfunc` slot and fold its result to a truthiness `c_int`, exactly as
/// CPython's `return (res > 0) ? 1 : Py_SAFE_DOWNCAST(res, Py_ssize_t, int);`
/// (a negative `res` is the slot's error sentinel and is propagated).
unsafe fn len_slot_truthiness(o: *mut PyObject, slot: LenFunc) -> c_int {
    let res = unsafe { slot(o) };
    if res > 0 { 1 } else { res as c_int }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyObject_Print(
    o: *mut PyObject,
    fp: *mut crate::platform::CFile,
    flags: c_int,
) -> c_int {
    if fp.is_null() {
        return -1;
    }
    // CPython prints "<nil>" for a NULL object and returns 0.
    if o.is_null() {
        let rc = unsafe { crate::platform::write_bytes(b"<nil>".as_ptr(), 5, fp) };
        return if rc < 0 { -1 } else { 0 };
    }
    // CPython `Objects/object.c PyObject_Print` selects `repr()` by default and
    // `str()` only when `Py_PRINT_RAW` (==1) is set; the prior code always used
    // `str`, so `PyObject_Print(o, fp, 0)` printed str(o) where CPython prints
    // repr(o).
    let rendered = if flags & crate::abi_types::C_PRINT_RAW != 0 {
        unsafe { crate::api::typeobj::PyObject_Str(o) }
    } else {
        unsafe { crate::api::typeobj::PyObject_Repr(o) }
    };
    if rendered.is_null() {
        return -1;
    }
    let encoded = unsafe {
        crate::api::strings::PyUnicode_AsEncodedString(
            rendered,
            c"utf-8".as_ptr(),
            c"backslashreplace".as_ptr(),
        )
    };
    unsafe { crate::api::refcount::Py_XDECREF(rendered) };
    if encoded.is_null() {
        return -1;
    }
    let mut data = ptr::null_mut();
    let mut length = 0;
    let status =
        unsafe { crate::api::strings::PyBytes_AsStringAndSize(encoded, &mut data, &mut length) };
    let rc = if status == 0 {
        unsafe { crate::platform::write_bytes(data.cast(), length as usize, fp) }
    } else {
        -1
    };
    unsafe { crate::api::refcount::Py_XDECREF(encoded) };
    if rc < 0 { -1 } else { 0 }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyObject_Format(
    o: *mut PyObject,
    format_spec: *mut PyObject,
) -> *mut PyObject {
    use crate::api::refcount::OwnedPyObject;
    if o.is_null() {
        unsafe { null_argument_error() };
        return ptr::null_mut();
    }
    let Some(observed) = crate::bridge::observe_pyobject(o) else {
        return ptr::null_mut();
    };
    if !format_spec.is_null() {
        if crate::bridge::observe_pyobject(format_spec).is_none() {
            return ptr::null_mut();
        }
        if unsafe { crate::api::strings::PyUnicode_Check(format_spec) } == 0 {
            let name = unsafe {
                crate::api::typeobj::object_type_name(format_spec, TypeNameForm::TpName200)
            };
            let message =
                std::ffi::CString::new(format!("Format specifier must be a string, not {name}"))
                    .unwrap();
            unsafe {
                crate::api::errors::PyErr_SetString(
                    (&raw mut crate::abi_types::PyExc_SystemError).cast(),
                    message.as_ptr(),
                )
            };
            return ptr::null_mut();
        }
    }
    let empty = if format_spec.is_null() {
        let spec = unsafe { crate::api::strings::PyUnicode_FromStringAndSize(c"".as_ptr(), 0) };
        if spec.is_null() {
            return ptr::null_mut();
        }
        Some(unsafe { OwnedPyObject::from_owned(spec) })
    } else {
        None
    };
    let spec = empty.as_ref().map_or(format_spec, OwnedPyObject::as_ptr);
    let result = match observed {
        crate::bridge::ResolvedPyObject::ManagedMolt(value) => {
            let Some(spec) = (unsafe { crate::bridge::RuntimeValue::acquire(spec) }) else {
                return ptr::null_mut();
            };
            let result = unsafe { (hooks_or_stubs().object_format)(value.bits(), spec.bits()) };
            unsafe { GLOBAL_BRIDGE.owned_result_to_pyobj(result) }
        }
        crate::bridge::ResolvedPyObject::Foreign => {
            match unsafe { lookup_optional_special(o, NameId::DunderFormat) } {
                Ok(Some(method)) => unsafe {
                    let method = method.into_ptr();
                    let result = PyObject_CallOneArg(method, spec);
                    crate::api::refcount::Py_DECREF(method);
                    result
                },
                Err(crate::ErrorIndicatorSet) => ptr::null_mut(),
                Ok(None) => {
                    let name = unsafe {
                        crate::api::typeobj::object_type_name(o, TypeNameForm::TpName100)
                    };
                    let message =
                        std::ffi::CString::new(format!("Type {name} doesn't define __format__"))
                            .unwrap();
                    unsafe {
                        crate::api::errors::PyErr_SetString(
                            (&raw mut crate::abi_types::PyExc_TypeError).cast(),
                            message.as_ptr(),
                        )
                    };
                    ptr::null_mut()
                }
            }
        }
    };
    if !result.is_null() && unsafe { crate::api::strings::PyUnicode_Check(result) } == 0 {
        unsafe {
            crate::slot_result::set_native_slot_result_error(
                crate::slot_result::SlotResult::Format,
                o,
                result,
            );
            crate::api::refcount::Py_DECREF(result);
        }
        return ptr::null_mut();
    }
    result
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyObject_Not(o: *mut PyObject) -> c_int {
    let truthy = unsafe { PyObject_IsTrue(o) };
    if truthy < 0 {
        truthy
    } else {
        (truthy == 0) as c_int
    }
}

/// CPython abstract.c null_error: retain an existing exception verbatim.
pub(crate) unsafe fn null_argument_error() {
    if !exception_already_pending() {
        unsafe {
            crate::api::errors::PyErr_SetString(
                (&raw mut crate::abi_types::PyExc_SystemError).cast(),
                c"null argument to internal routine".as_ptr(),
            )
        };
    }
}

// ─── Length ───────────────────────────────────────────────────────────────

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyObject_Length(o: *mut PyObject) -> Py_ssize_t {
    unsafe { PyObject_Size(o) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyObject_Size(o: *mut PyObject) -> Py_ssize_t {
    if o.is_null() {
        unsafe { null_argument_error() };
        return -1;
    }
    // Python len() owns subtype overrides, Unicode character counts and the
    // __index__/error contract. Raw container lengths serve physical C APIs.
    let Some(observed) = crate::bridge::observe_pyobject(o) else {
        return -1;
    };
    if let crate::bridge::ResolvedPyObject::ManagedMolt(value) = observed {
        let length = unsafe { (hooks_or_stubs().object_length)(value.bits()) };
        let status = if length < 0 { -1 } else { 0 };
        if unsafe { crate::api::errors::check_native_status(status, "object length inquiry") } < 0 {
            return -1;
        }
        return length;
    }
    // ── Foreign fallback: CPython `PyObject_Size` dispatches `sq_length`, then
    // `mp_length` (via `PyMapping_Size`), else raises `TypeError: object of type
    // 'X' has no len()`. The prior bare -1 consulted neither slot and left no
    // exception (`len(np.ndarray)` was a silent -1). ──
    unsafe { foreign_object_size(o) }
}

/// CPython `PyObject_Size` foreign path: `sq_length` then `mp_length`, else a
/// `TypeError: object of type '%.200s' has no len()`. Every -1 carries an
/// exception (the slot's own, or the `len()` TypeError). Reads the type's slots
/// directly (no bridge lock).
unsafe fn foreign_object_size(o: *mut PyObject) -> Py_ssize_t {
    let tp = unsafe { (*o).ob_type };
    if !tp.is_null() {
        let seq = unsafe { (*tp).tp_as_sequence };
        if !seq.is_null()
            && let Some(length) = unsafe { (*seq).sq_length }
        {
            return unsafe { length(o) };
        }
        let m = unsafe { (*tp).tp_as_mapping };
        if !m.is_null()
            && let Some(length) = unsafe { (*m).mp_length }
        {
            return unsafe { length(o) };
        }
    }
    let message = format!("object of type '{}' has no len()", unsafe {
        crate::api::typeobj::object_type_name(o, TypeNameForm::TpName200)
    });
    let _ = unsafe { item_type_error_obj(o, "PyObject_Size", message) };
    -1
}

// ─── Item access (mapping/sequence protocol) ──────────────────────────────

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyObject_LengthHint(
    o: *mut PyObject,
    defaultvalue: Py_ssize_t,
) -> Py_ssize_t {
    use crate::api::errors;
    if o.is_null() {
        unsafe { errors::PyErr_BadInternalCall() };
        return -1;
    }
    let Some(observed) = crate::bridge::observe_pyobject(o) else {
        return -1;
    };
    if let crate::bridge::ResolvedPyObject::ManagedMolt(value) = observed {
        let length = unsafe { (hooks_or_stubs().object_length_hint)(value.bits(), defaultvalue) };
        if exception_already_pending() {
            return -1;
        }
        // CPython permits a negative supplied default. Only an unexpected
        // negative result without an error violates the hook contract.
        if length < 0 && length != defaultvalue {
            unsafe { errors::check_native_status(-1, "object length hint") };
            return -1;
        }
        return length;
    }
    let _receiver = unsafe { crate::api::refcount::OwnedPyObject::from_borrowed(o) };
    let tp = unsafe { (*o).ob_type };
    if tp.is_null() {
        unsafe { errors::PyErr_BadInternalCall() };
        return -1;
    }
    let sequence = unsafe { (*tp).tp_as_sequence };
    let mapping = unsafe { (*tp).tp_as_mapping };
    let has_len = (!sequence.is_null() && unsafe { (*sequence).sq_length }.is_some())
        || (!mapping.is_null() && unsafe { (*mapping).mp_length }.is_some());
    if has_len {
        let length = unsafe { PyObject_Size(o) };
        if length >= 0 {
            return length;
        }
        unsafe { errors::check_native_status(-1, "object length inquiry") };
        if unsafe {
            errors::PyErr_ExceptionMatches((&raw mut crate::abi_types::PyExc_TypeError).cast())
        } == 0
        {
            return -1;
        }
        unsafe { errors::PyErr_Clear() };
    }
    let method = match unsafe { lookup_optional_special(o, NameId::DunderLengthHint) } {
        Ok(Some(method)) => method,
        Ok(None) => return defaultvalue,
        Err(crate::ErrorIndicatorSet) => return -1,
    };
    let method = method.into_ptr();
    let result = unsafe { PyObject_CallNoArgs(method) };
    unsafe { crate::api::refcount::Py_DECREF(method) };
    if result.is_null() {
        unsafe { errors::check_callable_result(result, "length hint call") };
        if unsafe {
            errors::PyErr_ExceptionMatches((&raw mut crate::abi_types::PyExc_TypeError).cast())
        } != 0
        {
            unsafe { errors::PyErr_Clear() };
            return defaultvalue;
        }
        return -1;
    }
    if result == &raw mut crate::abi_types::Py_NotImplementedSentinel {
        unsafe { crate::api::refcount::Py_DECREF(result) };
        return defaultvalue;
    }
    if unsafe { crate::api::numbers::PyLong_Check(result) } == 0 {
        unsafe {
            crate::slot_result::set_native_slot_result_error(
                crate::slot_result::SlotResult::LengthHint,
                o,
                result,
            );
            crate::api::refcount::Py_DECREF(result);
        }
        return -1;
    }
    let length = unsafe { crate::api::numbers::PyLong_AsSsize_t(result) };
    unsafe { crate::api::refcount::Py_DECREF(result) };
    if length < 0 && !exception_already_pending() {
        unsafe { crate::slot_result::set_native_negative_length_hint_error(o) };
    }
    if length < 0 { -1 } else { length }
}

/// Enforce the C-API contract that an object-returning item-access slot which
/// returns NULL leaves a pending exception. If a foreign slot broke that
/// contract, record the site on the permanent silent-failure surface
/// (`MOLT_TRACE_CAPI`) and raise `SystemError` so a bare NULL never escapes.
/// Mirrors `abstract_number::finalize_slot_result`.
unsafe fn finalize_item_slot_result(
    o: *mut PyObject,
    result: *mut PyObject,
    capi_name: &str,
) -> *mut PyObject {
    if result.is_null() && !exception_already_pending() {
        crate::capi_trace::record_silent_failure(
            capi_name,
            Some(&unsafe { crate::api::typeobj::object_type_name(o, TypeNameForm::TpName) }),
        );
        unsafe {
            crate::api::errors::PyErr_SetString(
                (&raw mut crate::abi_types::PyExc_SystemError).cast::<crate::abi_types::PyObject>(),
                c"item-access slot returned NULL without setting an exception".as_ptr(),
            );
        }
    }
    result
}

/// `int`-returning analogue of [`finalize_item_slot_result`] for the
/// item-assignment slots (`mp_ass_subscript` / `sq_ass_item`): a `-1` return
/// must carry a pending exception, else record + raise `SystemError`.
unsafe fn finalize_item_ass_result(o: *mut PyObject, res: c_int, capi_name: &str) -> c_int {
    if res < 0 && !exception_already_pending() {
        crate::capi_trace::record_silent_failure(
            capi_name,
            Some(&unsafe { crate::api::typeobj::object_type_name(o, TypeNameForm::TpName) }),
        );
        unsafe {
            crate::api::errors::PyErr_SetString(
                (&raw mut crate::abi_types::PyExc_SystemError).cast::<crate::abi_types::PyObject>(),
                c"item-assignment slot returned -1 without setting an exception".as_ptr(),
            );
        }
    }
    res
}

/// No native or foreign item access applied: record the site on the permanent
/// silent-failure surface and raise a CPython-shaped `TypeError` (`message`), so
/// a failing subscript is never a bare NULL. Object-returning variant.
unsafe fn item_type_error_obj(o: *mut PyObject, capi_name: &str, message: String) -> *mut PyObject {
    crate::capi_trace::record_silent_failure(
        capi_name,
        Some(&unsafe { crate::api::typeobj::object_type_name(o, TypeNameForm::TpName) }),
    );
    if !exception_already_pending()
        && let Ok(cmsg) = std::ffi::CString::new(message)
    {
        unsafe {
            crate::api::errors::PyErr_SetString(
                (&raw mut crate::abi_types::PyExc_TypeError).cast::<crate::abi_types::PyObject>(),
                cmsg.as_ptr(),
            );
        }
    }
    ptr::null_mut()
}

/// `int`-returning analogue of [`item_type_error_obj`] (returns the `-1`
/// sentinel for the assignment protocol).
unsafe fn item_type_error_int(o: *mut PyObject, capi_name: &str, message: String) -> c_int {
    let _ = unsafe { item_type_error_obj(o, capi_name, message) };
    -1
}

/// Convert an index-like `key` to a `Py_ssize_t` for the sequence protocol,
/// exactly as CPython's `PyObject_GetItem`/`PyObject_SetItem` sequence path
/// (`_PyIndex_Check` → `PyNumber_AsSsize_t(key, PyExc_IndexError)`), then apply
/// the negative-index adjustment `PySequence_GetItem`/`SetItem` performs via the
/// object's own `sq_length`. Returns `Ok(index)`, or `Err(crate::ErrorIndicatorSet)` when the key is
/// not index-like or the conversion raised (a pending exception is set, or the
/// caller must raise the "sequence index must be integer" `TypeError`).
unsafe fn sequence_index_from_key(
    o: *mut PyObject,
    key: *mut PyObject,
    seq: *mut crate::abi_types::PySequenceMethods,
) -> Result<Py_ssize_t, crate::ErrorIndicatorSet> {
    if unsafe { crate::api::abstract_number::PyIndex_Check(key) } == 0 {
        return Err(crate::ErrorIndicatorSet);
    }
    let mut idx = unsafe {
        crate::api::abstract_number::PyNumber_AsSsize_t(
            key,
            (&raw mut crate::abi_types::PyExc_IndexError).cast::<crate::abi_types::PyObject>(),
        )
    };
    if idx == -1 && exception_already_pending() {
        return Err(crate::ErrorIndicatorSet);
    }
    // Negative-index adjustment via sq_length (CPython PySequence_GetItem/SetItem).
    if idx < 0
        && let Some(length) = unsafe { (*seq).sq_length }
    {
        let l = unsafe { length(o) };
        if l < 0 {
            // sq_length raised — propagate its exception, not a synthetic one.
            return Err(crate::ErrorIndicatorSet);
        }
        idx += l;
    }
    Ok(idx)
}

/// Foreign (non-native) item read: dispatch the object's type slots in CPython's
/// order — `tp_as_mapping->mp_subscript`, then `tp_as_sequence->sq_item` (with
/// `__index__` conversion + negative-index adjustment via `sq_length`) — exactly
/// as `Objects/abstract.c` `PyObject_GetItem`. Returns NULL only with a pending
/// exception set. This is the FALLBACK tier below the Molt-native dict/list/tuple
/// fast paths, mirroring how `abstract_number::call_number_unary_slot` layers the
/// foreign number-slot dispatch below the native numeric fast path.
unsafe fn foreign_get_item(o: *mut PyObject, key: *mut PyObject) -> *mut PyObject {
    let tp = unsafe { (*o).ob_type };
    if tp.is_null() {
        let message = format!("'{}' object is not subscriptable", unsafe {
            crate::api::typeobj::object_type_name(o, TypeNameForm::TpName200)
        });
        return unsafe { item_type_error_obj(o, "PyObject_GetItem", message) };
    }
    // Mapping protocol first: mp_subscript(o, key).
    let m = unsafe { (*tp).tp_as_mapping };
    if !m.is_null()
        && let Some(subscript) = unsafe { (*m).mp_subscript }
    {
        let result = unsafe { subscript(o, key) };
        return unsafe { finalize_item_slot_result(o, result, "PyObject_GetItem") };
    }
    // Sequence protocol: sq_item(o, index).
    let seq = unsafe { (*tp).tp_as_sequence };
    if !seq.is_null()
        && let Some(item) = unsafe { (*seq).sq_item }
    {
        let idx = match unsafe { sequence_index_from_key(o, key, seq) } {
            Ok(i) => i,
            Err(crate::ErrorIndicatorSet) => {
                // A pending exception (conversion / sq_length) is the real
                // error; otherwise the key is not index-like.
                if exception_already_pending() {
                    return ptr::null_mut();
                }
                let message = format!("sequence index must be integer, not '{}'", unsafe {
                    crate::api::typeobj::object_type_name(key, TypeNameForm::TpName200)
                });
                return unsafe { item_type_error_obj(o, "PyObject_GetItem", message) };
            }
        };
        let result = unsafe { item(o, idx) };
        return unsafe { finalize_item_slot_result(o, result, "PyObject_GetItem") };
    }
    // No mapping or sequence protocol: honest TypeError (CPython
    // "'%.200s' object is not subscriptable").
    let message = format!("'{}' object is not subscriptable", unsafe {
        crate::api::typeobj::object_type_name(o, TypeNameForm::TpName200)
    });
    unsafe { item_type_error_obj(o, "PyObject_GetItem", message) }
}

/// Foreign (non-native) item write: dispatch the object's type slots in
/// CPython's order — `tp_as_mapping->mp_ass_subscript`, then
/// `tp_as_sequence->sq_ass_item` (index conversion + negative adjustment) — as
/// `Objects/abstract.c` `PyObject_SetItem`. Returns `-1` only with a pending
/// exception set. FALLBACK tier below the Molt-native dict lane.
unsafe fn foreign_set_item(o: *mut PyObject, key: *mut PyObject, v: *mut PyObject) -> c_int {
    let tp = unsafe { (*o).ob_type };
    if tp.is_null() {
        let message = format!("'{}' object does not support item assignment", unsafe {
            crate::api::typeobj::object_type_name(o, TypeNameForm::TpName200)
        });
        return unsafe { item_type_error_int(o, "PyObject_SetItem", message) };
    }
    // Mapping protocol first: mp_ass_subscript(o, key, v).
    let m = unsafe { (*tp).tp_as_mapping };
    if !m.is_null()
        && let Some(assign) = unsafe { (*m).mp_ass_subscript }
    {
        let res = unsafe { assign(o, key, v) };
        return unsafe { finalize_item_ass_result(o, res, "PyObject_SetItem") };
    }
    // Sequence protocol: sq_ass_item(o, index, v).
    let seq = unsafe { (*tp).tp_as_sequence };
    if !seq.is_null()
        && let Some(assign) = unsafe { (*seq).sq_ass_item }
    {
        let idx = match unsafe { sequence_index_from_key(o, key, seq) } {
            Ok(i) => i,
            Err(crate::ErrorIndicatorSet) => {
                if exception_already_pending() {
                    return -1;
                }
                let message = format!("sequence index must be integer, not '{}'", unsafe {
                    crate::api::typeobj::object_type_name(key, TypeNameForm::TpName200)
                });
                return unsafe { item_type_error_int(o, "PyObject_SetItem", message) };
            }
        };
        let res = unsafe { assign(o, idx, v) };
        return unsafe { finalize_item_ass_result(o, res, "PyObject_SetItem") };
    }
    // No mapping or sequence assignment protocol: honest TypeError.
    let message = format!("'{}' object does not support item assignment", unsafe {
        crate::api::typeobj::object_type_name(o, TypeNameForm::TpName200)
    });
    unsafe { item_type_error_int(o, "PyObject_SetItem", message) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyObject_GetItem(o: *mut PyObject, key: *mut PyObject) -> *mut PyObject {
    if o.is_null() || key.is_null() {
        unsafe { crate::api::errors::PyErr_BadInternalCall() };
        return ptr::null_mut();
    }
    match crate::bridge::resolve_pyobject(o) {
        Some(crate::bridge::ResolvedPyObject::ManagedMolt(_)) => {
            let Some(object) = (unsafe { crate::bridge::RuntimeValue::acquire(o) }) else {
                return ptr::null_mut();
            };
            let Some(key) = (unsafe { crate::bridge::RuntimeValue::acquire(key) }) else {
                return ptr::null_mut();
            };
            let result = unsafe { (hooks_or_stubs().object_get_item)(object.bits(), key.bits()) };
            return unsafe { GLOBAL_BRIDGE.owned_result_to_pyobj(result) };
        }
        None => return ptr::null_mut(),
        Some(crate::bridge::ResolvedPyObject::Foreign) => {}
    }
    // ── Foreign fallback tier: dispatch mp_subscript → sq_item, else TypeError.
    unsafe { foreign_get_item(o, key) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyObject_SetItem(
    o: *mut PyObject,
    key: *mut PyObject,
    v: *mut PyObject,
) -> c_int {
    if o.is_null() || key.is_null() || v.is_null() {
        unsafe { crate::api::errors::PyErr_BadInternalCall() };
        return -1;
    }
    match crate::bridge::resolve_pyobject(o) {
        Some(crate::bridge::ResolvedPyObject::ManagedMolt(_)) => {
            return unsafe { managed_set_item(o, key, v) };
        }
        None => return -1,
        Some(crate::bridge::ResolvedPyObject::Foreign) => {}
    }
    // ── Foreign fallback tier: mp_ass_subscript → sq_ass_item, else TypeError.
    unsafe { foreign_set_item(o, key, v) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyObject_DelItem(o: *mut PyObject, key: *mut PyObject) -> c_int {
    if o.is_null() || key.is_null() {
        unsafe { crate::api::errors::PyErr_BadInternalCall() };
        return -1;
    }
    match crate::bridge::resolve_pyobject(o) {
        Some(crate::bridge::ResolvedPyObject::ManagedMolt(_)) => {
            return unsafe { managed_set_item(o, key, ptr::null_mut()) };
        }
        None => return -1,
        Some(crate::bridge::ResolvedPyObject::Foreign) => {}
    }
    // ── Foreign fallback: dispatch `mp_ass_subscript(o, key, NULL)` then
    // `sq_ass_item(o, idx, NULL)`, else an honest TypeError — CPython
    // `PyObject_DelItem`. The prior bare -1 never dispatched a deletion slot
    // (`del seq[i]` on a foreign object silently failed). ──
    unsafe { foreign_del_item(o, key) }
}

/// Assignment and deletion share the runtime protocol and operand custody.
/// Physical container APIs remain separate because they bypass Python overrides.
unsafe fn managed_set_item(o: *mut PyObject, key: *mut PyObject, value: *mut PyObject) -> c_int {
    let Some(object) = (unsafe { crate::bridge::RuntimeValue::acquire(o) }) else {
        return -1;
    };
    let Some(key) = (unsafe { crate::bridge::RuntimeValue::acquire(key) }) else {
        return -1;
    };
    let value = if value.is_null() {
        None
    } else {
        let Some(value) = (unsafe { crate::bridge::RuntimeValue::acquire(value) }) else {
            return -1;
        };
        Some(value)
    };
    let value_bits = value.as_ref().map(crate::bridge::RuntimeValue::bits);
    let status = unsafe {
        (hooks_or_stubs().object_set_item)(
            object.bits(),
            key.bits(),
            value_bits.as_ref().map_or(ptr::null(), |bits| bits),
        )
    };
    unsafe { crate::api::errors::check_native_status(status, "managed item mutation") }
}

/// C assignment slots use NULL for deletion, unlike public PyObject_SetItem.
pub(crate) unsafe extern "C" fn molt_ass_subscript(
    o: *mut PyObject,
    key: *mut PyObject,
    value: *mut PyObject,
) -> c_int {
    if value.is_null() {
        unsafe { PyObject_DelItem(o, key) }
    } else {
        unsafe { PyObject_SetItem(o, key, value) }
    }
}

/// Foreign item deletion: `mp_ass_subscript(o, key, NULL)` then
/// `sq_ass_item(o, idx, NULL)`, else `TypeError: '%.200s' object doesn't support
/// item deletion` (CPython `Objects/abstract.c PyObject_DelItem`). Returns -1
/// only with a pending exception set.
unsafe fn foreign_del_item(o: *mut PyObject, key: *mut PyObject) -> c_int {
    let tp = unsafe { (*o).ob_type };
    if !tp.is_null() {
        let m = unsafe { (*tp).tp_as_mapping };
        if !m.is_null()
            && let Some(assign) = unsafe { (*m).mp_ass_subscript }
        {
            let res = unsafe { assign(o, key, ptr::null_mut()) };
            return unsafe { finalize_item_ass_result(o, res, "PyObject_DelItem") };
        }
        let seq = unsafe { (*tp).tp_as_sequence };
        if !seq.is_null()
            && let Some(assign) = unsafe { (*seq).sq_ass_item }
        {
            let idx = match unsafe { sequence_index_from_key(o, key, seq) } {
                Ok(i) => i,
                Err(crate::ErrorIndicatorSet) => {
                    if exception_already_pending() {
                        return -1;
                    }
                    let message = format!("sequence index must be integer, not '{}'", unsafe {
                        crate::api::typeobj::object_type_name(key, TypeNameForm::TpName200)
                    });
                    return unsafe { item_type_error_int(o, "PyObject_DelItem", message) };
                }
            };
            let res = unsafe { assign(o, idx, ptr::null_mut()) };
            return unsafe { finalize_item_ass_result(o, res, "PyObject_DelItem") };
        }
    }
    let message = format!("'{}' object doesn't support item deletion", unsafe {
        crate::api::typeobj::object_type_name(o, TypeNameForm::TpName200)
    });
    unsafe { item_type_error_int(o, "PyObject_DelItem", message) }
}

// ─── Iterator protocol ───────────────────────────────────────────────────

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyObject_GetIter(o: *mut PyObject) -> *mut PyObject {
    if o.is_null() {
        return ptr::null_mut();
    }
    if GLOBAL_BRIDGE.molt_handle_for_pyobj(o).is_some() {
        let Some(value) = (unsafe { crate::bridge::RuntimeValue::acquire(o) }) else {
            return ptr::null_mut();
        };
        let result = unsafe { (hooks_or_stubs().object_get_iter)(value.bits()) };
        return unsafe { GLOBAL_BRIDGE.owned_result_to_pyobj(result) };
    }
    let tp = unsafe { crate::bridge::native_type(o) };
    if tp.is_null() {
        return ptr::null_mut();
    }
    if let Some(iter_fn) = unsafe { (*tp).tp_iter } {
        // Validate the result is itself an iterator (CPython `Objects/abstract.c
        // PyObject_GetIter`: "iter() returned non-iterator of type '%.100s'").
        let res = unsafe { iter_fn(o) };
        if !res.is_null() && unsafe { PyIter_Check(res) } == 0 {
            if !exception_already_pending() {
                unsafe {
                    crate::slot_result::set_native_slot_result_error(
                        crate::slot_result::SlotResult::Iter,
                        o,
                        res,
                    );
                }
            }
            unsafe { crate::api::refcount::Py_DECREF(res) };
            return ptr::null_mut();
        }
        return res;
    }
    // No `tp_iter`: CPython falls back to an index-based sequence iterator for any
    // object supporting the sequence protocol (`sq_item`), else raises
    // `TypeError: '%.200s' object is not iterable`. The prior bare NULL returned
    // no iterator and set no exception.
    let Some(is_sequence) = (unsafe { crate::api::abstract_sequence::sequence_check(o) }) else {
        return ptr::null_mut();
    };
    if is_sequence {
        return unsafe { new_admitted_sequence_iterator(o) };
    }
    let message = format!("'{}' object is not iterable", unsafe {
        crate::api::typeobj::object_type_name(o, TypeNameForm::TpName200)
    });
    let _ = unsafe { item_type_error_obj(o, "PyObject_GetIter", message) };
    ptr::null_mut()
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyIter_Check(o: *mut PyObject) -> c_int {
    if o.is_null() {
        return 0;
    }
    if GLOBAL_BRIDGE.molt_handle_for_pyobj(o).is_some() {
        let Some(value) = (unsafe { crate::bridge::RuntimeValue::acquire(o) }) else {
            return 0;
        };
        return unsafe { (hooks_or_stubs().iter_check)(value.bits()) };
    }
    let tp = unsafe { crate::bridge::object_type(o) };
    if tp.is_null() {
        return 0;
    }
    unsafe { (*tp).tp_iternext.is_some() as c_int }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyIter_Next(iter: *mut PyObject) -> *mut PyObject {
    if iter.is_null() {
        return ptr::null_mut();
    }
    if GLOBAL_BRIDGE.molt_handle_for_pyobj(iter).is_some() {
        let mut result = ptr::null_mut();
        let status = unsafe { managed_iter_advance(iter, &raw mut result) };
        if status == CIterSendStatus::Next {
            return result;
        }
        // The normal completion payload belongs to Send; Next discards it.
        unsafe { crate::api::refcount::Py_XDECREF(result) };
        return ptr::null_mut();
    }
    let tp = unsafe { crate::bridge::native_type(iter) };
    if !tp.is_null()
        && let Some(iternext) = unsafe { (*tp).tp_iternext }
    {
        return unsafe { native_iter_next_with_slot(iter, iternext) };
    }
    ptr::null_mut()
}

pub(crate) type NativeIterNext = unsafe extern "C" fn(*mut PyObject) -> *mut PyObject;

/// CPython sequence consumers can retain this physical slot while an owned
/// iterator survives ordinary hint/next callbacks. Managed iterators still
/// route through their existing runtime advancement boundary.
pub(crate) unsafe fn capture_native_iter_next(iter: *mut PyObject) -> Option<NativeIterNext> {
    if iter.is_null() || GLOBAL_BRIDGE.molt_handle_for_pyobj(iter).is_some() {
        return None;
    }
    let ty = unsafe { (*iter).ob_type.as_ref() }?;
    ty.tp_iternext
}

pub(crate) unsafe fn native_iter_next_with_slot(
    iter: *mut PyObject,
    iternext: NativeIterNext,
) -> *mut PyObject {
    let result = unsafe { iternext(iter) };
    if result.is_null()
        && unsafe {
            crate::api::errors::PyErr_ExceptionMatches(
                (&raw mut crate::abi_types::PyExc_StopIteration)
                    .cast::<crate::abi_types::PyObject>(),
            )
        } != 0
    {
        // Next consumes normal exhaustion, but leaves every other error pending.
        unsafe { crate::api::errors::PyErr_Clear() };
    }
    result
}

/// Adapt one runtime-owned iterator step for both Next and Send(None).
unsafe fn managed_iter_advance(iter: *mut PyObject, result: *mut *mut PyObject) -> CIterSendStatus {
    let Some(value) = (unsafe { crate::bridge::RuntimeValue::acquire(iter) }) else {
        return CIterSendStatus::Error;
    };
    let mut exhausted = 0;
    let step = unsafe { (hooks_or_stubs().iter_next)(value.bits(), &raw mut exhausted) };
    let value = unsafe { GLOBAL_BRIDGE.owned_result_to_pyobj(step) };
    if value.is_null() {
        return CIterSendStatus::Error;
    }
    unsafe { *result = value };
    if exhausted != 0 {
        CIterSendStatus::Return
    } else {
        CIterSendStatus::Next
    }
}

/// Consume a pending `StopIteration` and return its exact `.value` as a new
/// reference. A NULL iterator result with no exception is normal exhaustion
/// and therefore returns a new reference to `None`.
unsafe fn fetch_stop_iteration_value(result: *mut *mut PyObject) -> c_int {
    if unsafe {
        crate::api::errors::PyErr_ExceptionMatches(
            (&raw mut crate::abi_types::PyExc_StopIteration).cast::<PyObject>(),
        )
    } == 0
    {
        if !unsafe { crate::api::errors::PyErr_Occurred() }.is_null() {
            return -1;
        }
        unsafe { *result = Py_NewRef(&raw mut Py_None) };
        return 0;
    }

    let mut exc_type = ptr::null_mut();
    let mut exc_value = ptr::null_mut();
    let mut traceback = ptr::null_mut();
    unsafe {
        crate::api::errors::PyErr_Fetch(&raw mut exc_type, &raw mut exc_value, &raw mut traceback);
        crate::api::errors::PyErr_NormalizeException(
            &raw mut exc_type,
            &raw mut exc_value,
            &raw mut traceback,
        );
    }
    if exc_value.is_null() {
        unsafe {
            crate::api::refcount::Py_XDECREF(exc_type);
            crate::api::refcount::Py_XDECREF(traceback);
        }
        return -1;
    }
    let value = unsafe { crate::api::errors::stop_iteration_value(exc_value) };
    unsafe {
        crate::api::refcount::Py_XDECREF(exc_type);
        crate::api::refcount::Py_DECREF(exc_value);
        crate::api::refcount::Py_XDECREF(traceback);
    }
    if value.is_null() {
        return -1;
    }
    unsafe { *result = value };
    0
}

/// Send one value into a generator, coroutine, or iterator, matching CPython
/// 3.15's dispatch and `StopIteration.value` transfer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyIter_Send(
    iter: *mut PyObject,
    arg: *mut PyObject,
    result: *mut *mut PyObject,
) -> c_int {
    (unsafe { iter_send(iter, arg, result) }) as c_int
}

unsafe fn iter_send(
    iter: *mut PyObject,
    arg: *mut PyObject,
    result: *mut *mut PyObject,
) -> CIterSendStatus {
    if iter.is_null() || arg.is_null() || result.is_null() {
        unsafe { crate::api::errors::PyErr_BadInternalCall() };
        return CIterSendStatus::Error;
    }
    unsafe { *result = ptr::null_mut() };

    if GLOBAL_BRIDGE.molt_handle_for_pyobj(iter).is_some()
        && std::ptr::eq(arg, &raw mut Py_None)
        && unsafe { PyIter_Check(iter) } != 0
    {
        return unsafe { managed_iter_advance(iter, result) };
    }
    let tp = unsafe { crate::bridge::native_type(iter) };
    if tp.is_null() {
        if !exception_already_pending() {
            unsafe { crate::api::errors::PyErr_BadInternalCall() };
        }
        return CIterSendStatus::Error;
    }
    let async_methods = unsafe { (*tp).tp_as_async };
    if let Some(send) = unsafe { async_methods.as_ref() }.and_then(|methods| methods.am_send) {
        let raw_status = unsafe { send(iter, arg, result) };
        if let Some(status) = CIterSendStatus::from_raw(raw_status) {
            return status;
        }
        unsafe {
            *result = ptr::null_mut();
            crate::api::errors::PyErr_SetString(
                (&raw mut crate::abi_types::PyExc_SystemError).cast::<PyObject>(),
                c"am_send returned an invalid PySendResult".as_ptr(),
            )
        };
        return CIterSendStatus::Error;
    }

    let yielded = if std::ptr::eq(arg, &raw mut Py_None) && unsafe { PyIter_Check(iter) } != 0 {
        let Some(iternext) = (unsafe { (*tp).tp_iternext }) else {
            unsafe { crate::api::errors::PyErr_BadInternalCall() };
            return CIterSendStatus::Error;
        };
        unsafe { iternext(iter) }
    } else {
        let method = unsafe { PyObject_GetAttrString(iter, c"send".as_ptr()) };
        if method.is_null() {
            ptr::null_mut()
        } else {
            let value = unsafe { PyObject_CallOneArg(method, arg) };
            unsafe { crate::api::refcount::Py_DECREF(method) };
            value
        }
    };
    unsafe { *result = yielded };
    if !yielded.is_null() {
        CIterSendStatus::Next
    } else if unsafe { fetch_stop_iteration_value(result) } == 0 {
        CIterSendStatus::Return
    } else {
        CIterSendStatus::Error
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyObject_Next(iter: *mut PyObject) -> *mut PyObject {
    unsafe { PyIter_Next(iter) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyObject_SelfIter(o: *mut PyObject) -> *mut PyObject {
    if o.is_null() {
        return ptr::null_mut();
    }
    unsafe { crate::api::refcount::Py_INCREF(o) };
    o
}

static mut MOLT_SEQITER_TYPE: PyTypeObject = unsafe { std::mem::zeroed() };
static MOLT_SEQITER_TYPE_INIT: std::sync::Once = std::sync::Once::new();

/// The process-owned sequence-iterator shell, without initializing it. Any
/// lazy `PyType_Ready` of it (an extension call or a type-attribute read)
/// gives it runtime roots, so it retires with each runtime.
pub(crate) fn sequence_iterator_type_shell() -> *mut PyTypeObject {
    &raw mut MOLT_SEQITER_TYPE
}

/// Initialize the process-owned geometry and slots. Type namespace roots are
/// initialized by readiness in the current runtime when requested.
unsafe fn molt_seqiter_type() -> *mut PyTypeObject {
    MOLT_SEQITER_TYPE_INIT.call_once(|| {
        let t = &raw mut MOLT_SEQITER_TYPE;
        unsafe {
            (*t).ob_base
                .ob_base
                .refcount
                .set(crate::abi_types::IMMORTAL_REFCNT);
            (*t).ob_base.ob_base.ob_type = &raw mut crate::abi_types::PyType_Type;
            (*t).tp_name = c"iterator".as_ptr();
            (*t).tp_basicsize = std::mem::size_of::<PySeqIterObject>() as Py_ssize_t;
            (*t).tp_base = &raw mut PyBaseObject_Type;
            (*t).tp_flags = Py_TPFLAGS_DEFAULT | Py_TPFLAGS_HAVE_GC;
            (*t).tp_iter = Some(PyObject_SelfIter);
            (*t).tp_iternext = Some(molt_seqiter_next);
            (*t).tp_dealloc = Some(molt_seqiter_dealloc);
            (*t).tp_traverse = Some(molt_seqiter_traverse);
            (*t).tp_clear = Some(molt_seqiter_clear);
            (*t).tp_free = Some(crate::api::memory::PyObject_GC_Del);
        }
    });
    &raw mut MOLT_SEQITER_TYPE
}

unsafe extern "C" fn molt_seqiter_next(it: *mut PyObject) -> *mut PyObject {
    let iter = it.cast::<PySeqIterObject>();
    let seq = unsafe { (*iter).it_seq };
    if seq.is_null() {
        return ptr::null_mut(); // already exhausted
    }
    let idx = unsafe { (*iter).it_index };
    if idx == Py_ssize_t::MAX {
        unsafe {
            crate::api::errors::PyErr_SetString(
                (&raw mut crate::abi_types::PyExc_OverflowError).cast(),
                c"iter index too large".as_ptr(),
            )
        };
        return ptr::null_mut();
    }
    // A sequence callback can reenter and exhaust this iterator. Keep the
    // operand live across that callback, and preserve its raised exception.
    let sequence = unsafe { crate::api::refcount::ProtectedPyObject::from_borrowed(seq) };
    let item = unsafe { crate::api::abstract_sequence::PySequence_GetItem(sequence.as_ptr(), idx) };
    if !item.is_null() {
        unsafe { (*iter).it_index = (*iter).it_index.saturating_add(1) };
        return item;
    }
    // End-of-iteration (IndexError/StopIteration) is cleared and drops the
    // sequence ref, exactly as CPython `iter_iternext`; any other exception
    // propagates.
    if unsafe {
        crate::api::errors::PyErr_ExceptionMatches(
            (&raw mut crate::abi_types::PyExc_IndexError).cast::<crate::abi_types::PyObject>(),
        )
    } != 0
        || unsafe {
            crate::api::errors::PyErr_ExceptionMatches(
                (&raw mut crate::abi_types::PyExc_StopIteration)
                    .cast::<crate::abi_types::PyObject>(),
            )
        } != 0
    {
        unsafe {
            crate::api::errors::PyErr_Clear();
            molt_seqiter_clear(it);
        }
    }
    ptr::null_mut()
}

unsafe extern "C" fn molt_seqiter_traverse(
    it: *mut PyObject,
    visit: Option<PyGcVisitProc>,
    arg: *mut c_void,
) -> c_int {
    let seq = unsafe { (*it.cast::<PySeqIterObject>()).it_seq };
    match visit {
        Some(visit) if !seq.is_null() => unsafe { visit(seq, arg) },
        _ => 0,
    }
}

unsafe extern "C" fn molt_seqiter_clear(it: *mut PyObject) -> c_int {
    let iter = it.cast::<PySeqIterObject>();
    let seq = unsafe { std::mem::replace(&mut (*iter).it_seq, ptr::null_mut()) };
    unsafe { crate::api::refcount::Py_XDECREF(seq) };
    0
}

unsafe extern "C" fn molt_seqiter_dealloc(it: *mut PyObject) {
    unsafe {
        crate::api::memory::PyObject_GC_UnTrack(it.cast());
        molt_seqiter_clear(it);
        crate::api::memory::PyObject_GC_Del(it.cast());
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PySeqIter_New(seq: *mut PyObject) -> *mut PyObject {
    match unsafe { crate::api::abstract_sequence::sequence_check(seq) } {
        Some(true) => unsafe { new_admitted_sequence_iterator(seq) },
        Some(false) => {
            unsafe { crate::api::errors::PyErr_BadInternalCall() };
            ptr::null_mut()
        }
        None => ptr::null_mut(),
    }
}

/// `iter(callable, sentinel)` without the callable check, as in CPython.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyCallIter_New(
    callable: *mut PyObject,
    sentinel: *mut PyObject,
) -> *mut PyObject {
    let Some(callable) = (unsafe { crate::bridge::RuntimeValue::acquire(callable) }) else {
        return ptr::null_mut();
    };
    let Some(sentinel) = (unsafe { crate::bridge::RuntimeValue::acquire(sentinel) }) else {
        return ptr::null_mut();
    };
    let result = unsafe { (hooks_or_stubs().call_iter_new)(callable.bits(), sentinel.bits()) };
    unsafe { GLOBAL_BRIDGE.owned_result_to_pyobj(result) }
}

unsafe fn new_admitted_sequence_iterator(seq: *mut PyObject) -> *mut PyObject {
    let ty = unsafe { molt_seqiter_type() };
    let object = unsafe { crate::api::memory::_PyObject_GC_New(ty) };
    if object.is_null() {
        return ptr::null_mut();
    }
    let iter = object.cast::<PySeqIterObject>();
    unsafe {
        crate::api::refcount::Py_INCREF(seq);
        (*iter).it_index = 0;
        (*iter).it_seq = seq;
        crate::api::memory::PyObject_GC_Track(object.cast());
    }
    object
}

// ─── Dir ──────────────────────────────────────────────────────────────────

/// `PyObject_Dir(o)` — return `dir(o)` as a sorted list (Objects/object.c).
///
/// Routes to the runtime dir authority (`object_dir` hook: MRO walk, `__dict__`,
/// `__dir__`). The previous stub returned an empty list ignoring `o`, so every
/// extension `PyObject_Dir(obj)` came back empty (a silent-wrong-answer fail-open).
///
/// `PyObject_Dir(NULL)` in CPython returns the *caller's* local names, which is a
/// frame-introspection operation the ABI layer has no frame for; we fail closed
/// with a precise SystemError rather than fabricating an answer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyObject_Dir(o: *mut PyObject) -> *mut PyObject {
    if o.is_null() {
        unsafe {
            crate::api::errors::PyErr_SetString(
                (&raw mut crate::abi_types::PyExc_SystemError).cast::<crate::abi_types::PyObject>(),
                c"PyObject_Dir(NULL) (frame-local dir) is not supported from the C-API bridge"
                    .as_ptr(),
            );
        }
        return ptr::null_mut();
    }
    let Some(value) = (unsafe { crate::bridge::RuntimeValue::acquire(o) }) else {
        return ptr::null_mut();
    };
    let result = unsafe { (hooks_or_stubs().object_dir)(value.bits()) };
    unsafe { GLOBAL_BRIDGE.owned_result_to_pyobj(result) }
}

// ─── Call protocol ────────────────────────────────────────────────────────

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyObject_Call(
    callable: *mut PyObject,
    args: *mut PyObject,
    kwargs: *mut PyObject,
) -> *mut PyObject {
    if callable.is_null() {
        return ptr::null_mut();
    }
    // A canonical managed view's runtime class is semantic identity, not the
    // C slot owner of its physical storage. In particular a managed Type view
    // has `ob_type == PyType_Type`, but its constructor is the runtime call
    // authority; sending it to `type.tp_call` reads the view's NULL `tp_new`.
    // Concrete CFunction/CMethod views are the one managed exception: they
    // intentionally publish a complete native callable layout and vectorcall
    // slot, so their physical dispatch remains authoritative.
    if unsafe { runtime_call_authority(callable, false) } {
        return unsafe { call_managed_callable(callable, args, kwargs) };
    }
    // Vectorcall-first (CPython 3.12 `_PyObject_Call`, Objects/call.c): if the
    // callable advertises a `vectorcallfunc`, invoke it via the PEP-590
    // `_PyVectorcall_Call` conversion (tuple/dict → flat stack) rather than
    // `tp_call`. This is what makes the documented `tp_call = PyVectorcall_Call`
    // pattern TERMINATE: the object's own slot is read directly here, so we never
    // fall into `tp_call → PyVectorcall_Call → PyObject_Call → tp_call → …`.
    let tp = unsafe { crate::bridge::native_type(callable) };
    if tp.is_null() {
        return ptr::null_mut();
    }
    if let Some(func) = unsafe { vectorcall_slot(callable, tp, true) } {
        return unsafe { vectorcall_call_with_tuple(func, callable, args, kwargs) };
    }
    if let Some(call) = unsafe { (*tp).tp_call } {
        type Call =
            unsafe extern "C" fn(*mut PyObject, *mut PyObject, *mut PyObject) -> *mut PyObject;
        if crate::api::typeobj::slot_wrapper_completes_call_operands(call)
            || crate::api::typeobj::method_descriptor_completes_call_operands(call)
            || std::ptr::fn_addr_eq(call, PyVectorcall_Call as Call)
            || std::ptr::fn_addr_eq(call, molt_cfunction_call as Call)
        {
            return unsafe { call(callable, args, kwargs) };
        }
        let Some(operands) =
            (unsafe { CallbackOperands::from_tuple_dict([callable, args, kwargs], args, kwargs) })
        else {
            return ptr::null_mut();
        };
        let result = unsafe { call(callable, args, kwargs) };
        return unsafe { operands.complete_callable_result(result, "native callable") };
    }
    // No physical tp_call slot: a foreign/raw C object is not callable through
    // this path. A static runtime class binding alone never licenses bypassing
    // the C object's slot protocol; `molt_type_call` handles bound builtin
    // class shells whose constructor is explicitly runtime-owned. CPython
    // raises TypeError here; a bare NULL is a silent failure that strands an
    // extension's error check with no pending exception.
    let type_name =
        unsafe { crate::api::typeobj::object_type_name(callable, TypeNameForm::TpName200) };
    crate::capi_trace::record_silent_failure("PyObject_Call", Some(&type_name));
    if !exception_already_pending() {
        let message = format!("'{type_name}' object is not callable");
        if let Ok(cmessage) = std::ffi::CString::new(message) {
            unsafe {
                crate::api::errors::PyErr_SetString(
                    (&raw mut crate::abi_types::PyExc_TypeError)
                        .cast::<crate::abi_types::PyObject>(),
                    cmessage.as_ptr(),
                );
            }
        }
    }
    ptr::null_mut()
}

/// Classify call ownership from the physical view, not from the semantic
/// class's slots. The `type_call` entry additionally admits a bound runtime
/// class shell without a constructor in C; native C classes with a real
/// constructor continue through the metaclass's slot protocol.
pub(crate) unsafe fn runtime_call_authority(
    callable: *mut PyObject,
    type_constructor: bool,
) -> bool {
    if callable.is_null() {
        return false;
    }
    // Cold static Context types have the same runtime constructor authority as
    // their warm bindings. Admission failure also stays on this path so it
    // cannot fall through to a foreign C constructor or overwrite the error.
    if GLOBAL_BRIDGE.admit_lazy_static_type(callable) != Ok(false) {
        return true;
    }
    if GLOBAL_BRIDGE.managed_handle_for_pyobj(callable).is_some() {
        let physical = unsafe { (*callable).ob_type };
        return !std::ptr::eq(physical, &raw mut crate::abi_types::PyCFunction_Type)
            && !std::ptr::eq(physical, &raw mut crate::abi_types::PyCMethod_Type);
    }
    type_constructor
        && unsafe { crate::abi_types::instance_maker(callable.cast()) }
            != crate::abi_types::InstanceMaker::Native
        && GLOBAL_BRIDGE.observed_handle_for_pyobj(callable).is_some()
}

/// Call a canonical managed view after validating its runtime class edge.
/// Also used by the direct `type.tp_call` entry point: callers may invoke that
/// slot without passing through `PyObject_Call`.
pub(crate) unsafe fn call_managed_callable(
    callable: *mut PyObject,
    args: *mut PyObject,
    kwargs: *mut PyObject,
) -> *mut PyObject {
    if unsafe { crate::bridge::semantic_type(callable) }.is_null() {
        return ptr::null_mut();
    }
    let Some(bits) = GLOBAL_BRIDGE.observed_handle_for_pyobj(callable) else {
        if !exception_already_pending() {
            unsafe {
                crate::api::errors::PyErr_SetString(
                    (&raw mut crate::abi_types::PyExc_SystemError).cast(),
                    c"managed callable has no runtime value".as_ptr(),
                )
            };
        }
        return ptr::null_mut();
    };
    unsafe { call_bridged_callable(bits.bits(), args, kwargs) }
}

/// Invoke a Molt callable handle through the runtime `object_call` hook,
/// translating the C-API `(args, kwargs)` pair to Molt handles. `args` /
/// `kwargs` may be NULL (and `kwargs` may be `Py_None`), per the
/// `PyObject_Call` contract. Fails loudly (TypeError/SystemError, never a bare
/// NULL) when a piece cannot be resolved — a silently dropped call argument is
/// a wrong answer, not a fallback.
unsafe fn call_bridged_callable(
    callable_bits: u64,
    args: *mut PyObject,
    kwargs: *mut PyObject,
) -> *mut PyObject {
    // Set when the args tuple was marshaled from a C-layout tuple: the fresh
    // Molt tuple is owned here and released after the call.
    let mut owned_args = None;
    let args_bits = if args.is_null() {
        0
    } else {
        let resolved = GLOBAL_BRIDGE.observed_handle_for_pyobj(args);
        match resolved {
            Some(bits) => bits.bits(),
            // The shim's `PyTuple_New` / `PyTuple_Pack` mint C-LAYOUT tuples
            // (`PyTupleObject`, not bridge proxies) — the normal shape for
            // `PyObject_CallFunction`-built args. Marshal the C tuple's items
            // into a fresh Molt tuple; each item resolves by identity
            // (bridge proxies, singletons, or raw-registered opaque tokens).
            None => match unsafe { molt_tuple_bits_from_c_tuple(args) } {
                Some(bits) => {
                    owned_args = Some(unsafe { crate::bridge::RuntimeValue::from_owned(bits) });
                    bits
                }
                None => {
                    crate::capi_trace::record_silent_failure(
                        "PyObject_Call",
                        Some("unresolved args tuple"),
                    );
                    if !exception_already_pending() {
                        unsafe {
                            crate::api::errors::PyErr_SetString(
                                (&raw mut crate::abi_types::PyExc_SystemError).cast::<crate::abi_types::PyObject>(),
                                c"PyObject_Call: args tuple is not a bridge-managed object and has no C tuple layout"
                                    .as_ptr(),
                            );
                        }
                    }
                    return ptr::null_mut();
                }
            },
        }
    };
    let kwargs_bits = if kwargs.is_null()
        || std::ptr::eq(kwargs, &raw mut crate::abi_types::Py_None)
    {
        0
    } else {
        let kwargs_handle = GLOBAL_BRIDGE.observed_handle_for_pyobj(kwargs);
        match kwargs_handle {
            Some(bits) => bits.bits(),
            None => {
                crate::capi_trace::record_silent_failure(
                    "PyObject_Call",
                    Some("unresolved kwargs dict"),
                );
                if !exception_already_pending() {
                    unsafe {
                        crate::api::errors::PyErr_SetString(
                            (&raw mut crate::abi_types::PyExc_SystemError)
                                .cast::<crate::abi_types::PyObject>(),
                            c"PyObject_Call: kwargs dict is not a bridge-managed object".as_ptr(),
                        );
                    }
                }
                return ptr::null_mut();
            }
        }
    };
    let h = hooks_or_stubs();
    let result_bits = unsafe { (h.object_call)(callable_bits, args_bits, kwargs_bits) };
    drop(owned_args);
    let result = unsafe { GLOBAL_BRIDGE.owned_result_to_pyobj(result_bits) };
    unsafe { crate::api::errors::check_callable_result(result, "managed callable") }
}

/// Marshal a C-layout tuple (`PyTupleObject` minted by the shim's
/// `PyTuple_New`/`PyTuple_Pack`) into a fresh, owned Molt tuple handle. Every
/// item uses the shared semantic crossing custody — borrowed canonical values
/// or a temporary owned foreign wrapper. Returns
/// `None` (caller fails loudly) when `args` has no C tuple layout or an item
/// does not resolve.
pub(crate) unsafe fn molt_tuple_bits_from_c_tuple(args: *mut PyObject) -> Option<u64> {
    let tuple = unsafe { crate::api::sequences::tuple_layout_object(args) }?;
    let len = unsafe { (*tuple).ob_base.ob_size };
    if len < 0 {
        return None;
    }
    let n = len as usize;
    let items = unsafe { crate::api::sequences::tuple_items_ptr(tuple) };
    let mut values = Vec::new();
    if values.try_reserve_exact(n).is_err() {
        unsafe { crate::api::errors::PyErr_NoMemory() };
        return None;
    }
    for i in 0..n {
        let value = unsafe { crate::bridge::RuntimeValue::acquire(*items.add(i)) }?;
        values.push(value);
    }
    let h = hooks_or_stubs();
    let tuple_bits = unsafe { h.alloc_tuple(n) };
    if tuple_bits == 0 {
        if !exception_already_pending() {
            unsafe { crate::api::errors::PyErr_NoMemory() };
        }
        return None;
    }
    let tuple_owner = unsafe { crate::bridge::RuntimeValue::from_owned(tuple_bits) };
    for (i, value) in values.iter().enumerate() {
        let pointer = unsafe { *items.add(i) };
        match unsafe { h.tuple_set(tuple_bits, i, value.bits(), pointer) }.decode() {
            crate::hooks::DecodedHandleResult::Ok(old_bits) if old_bits != 0 => {
                drop(unsafe { crate::bridge::RuntimeValue::from_owned(old_bits) });
            }
            crate::hooks::DecodedHandleResult::Ok(_)
            | crate::hooks::DecodedHandleResult::Missing => {}
            crate::hooks::DecodedHandleResult::Error => {
                if !exception_already_pending() {
                    unsafe { crate::api::errors::PyErr_BadInternalCall() };
                }
                return None;
            }
        }
    }
    Some(tuple_owner.into_owned_bits())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyObject_CallObject(
    callable: *mut PyObject,
    args: *mut PyObject,
) -> *mut PyObject {
    // CPython contract (Objects/call.c::PyObject_CallObject): when `args` is
    // NULL the object is called with NO arguments via `_PyObject_CallNoArgs`,
    // which hands the callee's `tp_call` the empty-tuple singleton — a real
    // tuple, NEVER a NULL `args` pointer. numpy's `use_new_as_default`
    // (dtypemeta.c) depends on this: it does
    // `PyObject_CallObject((PyObject *)DTypeClass, NULL)` and the DType's
    // `tp_new` (e.g. numpy `stringdtype_new`) parses `args` as a tuple. Passing
    // the NULL straight through to `tp_new` violates the contract and strands
    // parametric DType constructors, so route NULL args through `CallNoArgs`.
    if args.is_null() {
        return unsafe { PyObject_CallNoArgs(callable) };
    }
    unsafe { PyObject_Call(callable, args, ptr::null_mut()) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyObject_CallNoArgs(callable: *mut PyObject) -> *mut PyObject {
    unsafe { PyObject_Vectorcall(callable, ptr::null_mut(), 0, ptr::null_mut()) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyObject_CallOneArg(
    callable: *mut PyObject,
    arg: *mut PyObject,
) -> *mut PyObject {
    if callable.is_null() || arg.is_null() {
        return ptr::null_mut();
    }
    let mut arg = arg;
    unsafe { PyObject_Vectorcall(callable, &raw mut arg, 1, ptr::null_mut()) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyObject_CallMethodNoArgs(
    obj: *mut PyObject,
    name: *mut PyObject,
) -> *mut PyObject {
    if obj.is_null() || name.is_null() {
        return ptr::null_mut();
    }
    let method = unsafe { PyObject_GetAttr(obj, name) };
    if method.is_null() {
        return ptr::null_mut();
    }
    let result = unsafe { PyObject_CallNoArgs(method) };
    unsafe { crate::api::refcount::Py_DECREF(method) };
    result
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyObject_CallMethodOneArg(
    obj: *mut PyObject,
    name: *mut PyObject,
    arg: *mut PyObject,
) -> *mut PyObject {
    if obj.is_null() || name.is_null() || arg.is_null() {
        return ptr::null_mut();
    }
    let method = unsafe { PyObject_GetAttr(obj, name) };
    if method.is_null() {
        return ptr::null_mut();
    }
    let result = unsafe { PyObject_CallOneArg(method, arg) };
    unsafe { crate::api::refcount::Py_DECREF(method) };
    result
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn Py_GenericAlias(
    origin: *mut PyObject,
    args: *mut PyObject,
) -> *mut PyObject {
    if origin.is_null() || args.is_null() {
        unsafe {
            crate::api::errors::PyErr_SetString(
                (&raw mut crate::abi_types::PyExc_TypeError).cast::<crate::abi_types::PyObject>(),
                c"Py_GenericAlias origin and args must not be NULL".as_ptr(),
            );
        }
        return ptr::null_mut();
    }
    let constructor = (&raw mut crate::abi_types::Py_GenericAliasType).cast::<PyObject>();
    if !unsafe { runtime_call_authority(constructor, true) } {
        unsafe {
            crate::api::errors::PyErr_SetString(
                (&raw mut crate::abi_types::PyExc_SystemError).cast(),
                c"generic alias construction requires initialized runtime authority".as_ptr(),
            );
        }
        return ptr::null_mut();
    }
    // The C API and Python constructor publish one runtime owner. The ordinary
    // type-call boundary validates the actual constructor and preserves errors.
    let values = [origin, args];
    let Some(packed) = (unsafe {
        crate::api::cfunction::TupleDictArguments::from_vector(&values, 2, ptr::null_mut())
    }) else {
        return ptr::null_mut();
    };
    let result =
        unsafe { crate::api::typeobj::molt_type_call(constructor, packed.tuple, packed.dict) };
    crate::api::errors::with_preserved_error(|| drop(packed));
    result
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyObject_AsFileDescriptor(o: *mut PyObject) -> c_int {
    if o.is_null() {
        unsafe {
            crate::api::errors::PyErr_SetString(
                (&raw mut crate::abi_types::PyExc_TypeError).cast::<crate::abi_types::PyObject>(),
                c"argument must be an int, or have a fileno() method".as_ptr(),
            );
        }
        return -1;
    }
    // CPython Objects/fileobject.c admits integers, not arbitrary __index__
    // values, and checks the C int range on both routes before accepting an fd.
    let fd = if unsafe { crate::api::numbers::PyLong_Check(o) } != 0 {
        unsafe { crate::api::numbers::_PyLong_AsInt(o) }
    } else {
        let mut fileno = ptr::null_mut();
        match unsafe { PyObject_GetOptionalAttrString(o, c"fileno".as_ptr(), &raw mut fileno) } {
            -1 => return -1,
            0 => {
                unsafe {
                    crate::api::errors::PyErr_SetString(
                        (&raw mut crate::abi_types::PyExc_TypeError).cast(),
                        c"argument must be an int, or have a fileno() method.".as_ptr(),
                    );
                }
                return -1;
            }
            _ => {}
        }
        let result = unsafe { PyObject_CallNoArgs(fileno) };
        unsafe { crate::api::refcount::Py_DECREF(fileno) };
        if result.is_null() {
            return -1;
        }
        let fd = if unsafe { crate::api::numbers::PyLong_Check(result) } != 0 {
            unsafe { crate::api::numbers::_PyLong_AsInt(result) }
        } else {
            unsafe {
                crate::api::errors::PyErr_SetString(
                    (&raw mut crate::abi_types::PyExc_TypeError).cast(),
                    c"fileno() returned a non-integer".as_ptr(),
                );
            }
            -1
        };
        unsafe { crate::api::refcount::Py_DECREF(result) };
        fd
    };
    if fd == -1 && exception_already_pending() {
        return -1;
    }
    if fd < 0 {
        unsafe {
            crate::api::errors::PyErr_Format(
                (&raw mut crate::abi_types::PyExc_ValueError).cast(),
                c"file descriptor cannot be a negative integer (%i)".as_ptr(),
                fd,
            );
        }
        return -1;
    }
    fd
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyMapping_HasKeyWithError(
    obj: *mut PyObject,
    key: *mut PyObject,
) -> c_int {
    let item = unsafe { PyObject_GetItem(obj, key) };
    if item.is_null() {
        unsafe { crate::api::errors::PyErr_Clear() };
        0
    } else {
        unsafe { crate::api::refcount::Py_DECREF(item) };
        1
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyMapping_HasKeyStringWithError(
    obj: *mut PyObject,
    key: *const c_char,
) -> c_int {
    if key.is_null() {
        return -1;
    }
    let key_obj = unsafe { crate::api::strings::PyUnicode_FromString(key) };
    if key_obj.is_null() {
        return -1;
    }
    let rc = unsafe { PyMapping_HasKeyWithError(obj, key_obj) };
    unsafe { crate::api::refcount::Py_DECREF(key_obj) };
    rc
}

pub(crate) fn vectorcall_nargs(nargsf: usize) -> isize {
    (nargsf & !PY_VECTORCALL_ARGUMENTS_OFFSET) as isize
}

unsafe fn tuple_from_vectorcall_args(args: *const *mut PyObject, nargs: isize) -> *mut PyObject {
    if nargs < 0 || (nargs > 0 && args.is_null()) {
        unsafe { crate::api::errors::PyErr_BadInternalCall() };
        return ptr::null_mut();
    }
    let items = if nargs == 0 {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(args, nargs as usize) }
    };
    unsafe { crate::api::sequences::native_call_args(items) }
}

/// Read a callable's `vectorcallfunc`, mirroring CPython 3.12
/// `_PyVectorcall_FunctionInline` (`Include/internal/pycore_call.h`) and the
/// public `PyVectorcall_Function` (`Objects/call.c`): return the pointer stored
/// at `Py_TYPE(callable)->tp_vectorcall_offset` inside the object, but ONLY when
/// the type advertises `Py_TPFLAGS_HAVE_VECTORCALL`. Returns `None` (CPython's
/// NULL — the "fall back to `tp_call`" signal) when the flag is absent, the
/// offset is non-positive, or the per-object slot itself is NULL.
///
/// The slot read is unaligned on purpose: a statically-declared C object on
/// wasm32 is only 4-byte aligned, so its pointer-sized `vectorcall` field can be
/// under-aligned relative to `align_of::<*const ()>()` (the `bridge.rs`
/// wasm32-alignment class). `read_unaligned` is correct on every target.
unsafe fn vectorcall_function(callable: *mut PyObject) -> Option<AdmittedVectorcall> {
    if callable.is_null() {
        return None;
    }
    unsafe { vectorcall_slot(callable, crate::bridge::native_type(callable), true) }
}

#[derive(Clone, Copy)]
enum VectorcallCompletion {
    Ingress,
    Thunk,
}

#[derive(Clone, Copy)]
struct AdmittedVectorcall {
    entry: PyVectorcallFunc,
    completion: VectorcallCompletion,
}

impl AdmittedVectorcall {
    fn from_slot(entry: PyVectorcallFunc, expected: Option<PyVectorcallFunc>) -> Self {
        // The physical type admits one internal thunk. A C extension can
        // replace the public field, so guard that entry before transferring
        // publication custody to the thunk.
        let completion = if expected.is_some_and(|expected| std::ptr::fn_addr_eq(entry, expected)) {
            VectorcallCompletion::Thunk
        } else {
            VectorcallCompletion::Ingress
        };
        Self { entry, completion }
    }
}

fn declaring_vectorcall_thunk(tp: *mut PyTypeObject) -> Option<PyVectorcallFunc> {
    use crate::abi_types::{PyCFunction_Type, PyCMethod_Type, PyMethod_Type, PyMethodDescr_Type};

    if std::ptr::eq(tp, &raw const PyCFunction_Type) || std::ptr::eq(tp, &raw const PyCMethod_Type)
    {
        Some(molt_cfunction_vectorcall)
    } else if std::ptr::eq(tp, &raw const PyMethod_Type) {
        Some(molt_method_vectorcall)
    } else if std::ptr::eq(tp, &raw const PyMethodDescr_Type) {
        Some(crate::api::typeobj::method_descriptor_vectorcall)
    } else {
        None
    }
}

/// Resolve storage once for both the flag-gated accessor and PyVectorcall_Call,
/// whose documented tp_call entry deliberately does not require the flag.
/// `tp` is the admitted type of `callable`, NULL after a refusal.
unsafe fn vectorcall_slot(
    callable: *mut PyObject,
    tp: *mut PyTypeObject,
    require_flag: bool,
) -> Option<AdmittedVectorcall> {
    if tp.is_null() {
        return None;
    }
    if std::ptr::eq(tp, &raw const crate::abi_types::MoltManaged_Type)
        && let Some(function) = GLOBAL_BRIDGE.runtime_vectorcall(callable)
    {
        return Some(AdmittedVectorcall::from_slot(
            function,
            Some(molt_runtime_vectorcall),
        ));
    }
    if require_flag && unsafe { (*tp).tp_flags } & Py_TPFLAGS_HAVE_VECTORCALL == 0 {
        return None;
    }
    let offset = unsafe { (*tp).tp_vectorcall_offset };
    if offset <= 0 {
        return None;
    }
    // memcpy(&ptr, (char *)callable + offset, sizeof(ptr)); a NULL slot decodes
    // to `None` via the fn-pointer niche, which the callers treat as "no slot".
    let slot =
        unsafe { (callable as *const u8).add(offset as usize) }.cast::<Option<PyVectorcallFunc>>();
    let entry = unsafe { ptr::read_unaligned(slot) }?;
    Some(AdmittedVectorcall::from_slot(
        entry,
        declaring_vectorcall_thunk(tp),
    ))
}

/// CPython 3.12 `PyVectorcall_Function` (`Objects/call.c`): public accessor for a
/// callable's `vectorcallfunc` (or NULL). Declared in `include/Python.h` and
/// consumed by Cython's `__Pyx_PyVectorcall_Function` fast path (scipy/pandas);
/// previously absent from the runtime — an undefined-symbol build break for
/// Cython-generated modules.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyVectorcall_Function(
    callable: *mut PyObject,
) -> Option<PyVectorcallFunc> {
    unsafe { vectorcall_function(callable) }.map(|target| target.entry)
}

/// Borrow a validated complete vectorcall span. The caller supplies its extent
/// by contract; checked arithmetic prevents manufacturing an oversized slice.
pub(crate) unsafe fn vectorcall_argument_span<'a>(
    args: *const *mut PyObject,
    nargsf: usize,
    kwnames: *mut PyObject,
) -> Option<&'a [*mut PyObject]> {
    let positional = vectorcall_nargs(nargsf) as usize;
    let keywords = unsafe { crate::api::cfunction::keyword_count(kwnames) }?;
    let Some(total) = positional.checked_add(keywords) else {
        unsafe { crate::api::errors::PyErr_BadInternalCall() };
        return None;
    };
    if total > isize::MAX as usize / std::mem::size_of::<*mut PyObject>()
        || ((total != 0 || nargsf & PY_VECTORCALL_ARGUMENTS_OFFSET != 0) && args.is_null())
    {
        unsafe { crate::api::errors::PyErr_BadInternalCall() };
        return None;
    }
    Some(if args.is_null() {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(args, total) }
    })
}

/// Preserve the caller's full vectorcall carrier, including the offset bit and
/// keyword values. Runtime thunks own runtime publication; the CFunction thunk
/// completes at its actual C callback so it can include hidden self/class roots.
unsafe fn invoke_native_vectorcall(
    target: AdmittedVectorcall,
    callable: *mut PyObject,
    args: *const *mut PyObject,
    nargsf: usize,
    kwnames: *mut PyObject,
) -> *mut PyObject {
    if matches!(target.completion, VectorcallCompletion::Thunk) {
        let result = unsafe { (target.entry)(callable, args, nargsf, kwnames) };
        return unsafe { crate::api::errors::check_callable_result(result, "native callable") };
    }
    let Some(values) = (unsafe { vectorcall_argument_span(args, nargsf, kwnames) }) else {
        return ptr::null_mut();
    };
    let Some(operands) = (unsafe { CallbackOperands::from_vector([callable, kwnames], values) })
    else {
        return ptr::null_mut();
    };
    let result = unsafe { (target.entry)(callable, args, nargsf, kwnames) };
    unsafe { operands.complete_callable_result(result, "native callable") }
}

/// Own the flattened dict values across reentry: the callee may clear or mutate
/// the original kwargs dict. Slot zero is borrowed scratch, never an owned edge.
struct VectorcallOwnedArgs {
    stack: Vec<*mut PyObject>,
    keys: Vec<*mut PyObject>,
    names: *mut PyObject,
}

impl Drop for VectorcallOwnedArgs {
    fn drop(&mut self) {
        unsafe {
            for &object in &self.stack[1..] {
                crate::api::refcount::Py_XDECREF(object);
            }
            for &object in &self.keys {
                crate::api::refcount::Py_XDECREF(object);
            }
            crate::api::refcount::Py_XDECREF(self.names);
        }
    }
}

/// Flatten tuple/dict input into the canonical borrowed vectorcall carrier.
/// Both generic calls and direct C-function tp_call slots use this adapter.
unsafe fn vectorcall_call_with_tuple(
    func: AdmittedVectorcall,
    callable: *mut PyObject,
    args_tuple: *mut PyObject,
    kwargs: *mut PyObject,
) -> *mut PyObject {
    let Some(positional) = (unsafe { tuple_arg_vec(args_tuple) }) else {
        return ptr::null_mut();
    };
    unsafe { vectorcall_with_kwargs_dict(func, callable, &positional, positional.len(), kwargs) }
}

unsafe fn vectorcall_with_kwargs_dict(
    func: AdmittedVectorcall,
    callable: *mut PyObject,
    positional: &[*mut PyObject],
    nargsf: usize,
    kwargs: *mut PyObject,
) -> *mut PyObject {
    let keywords = if kwargs.is_null() {
        0
    } else {
        let count = unsafe { crate::api::mapping::PyDict_Size(kwargs) };
        if count < 0 {
            return ptr::null_mut();
        }
        count as usize
    };
    if keywords == 0 {
        return unsafe {
            invoke_native_vectorcall(func, callable, positional.as_ptr(), nargsf, ptr::null_mut())
        };
    }
    let mut packed = VectorcallOwnedArgs {
        stack: Vec::with_capacity(1 + positional.len() + keywords),
        keys: Vec::with_capacity(keywords),
        names: ptr::null_mut(),
    };
    packed.stack.push(ptr::null_mut());
    for &value in positional {
        unsafe { crate::api::refcount::Py_INCREF(value) };
        packed.stack.push(value);
    }
    let (mut pos, mut key, mut value) = (0, ptr::null_mut(), ptr::null_mut());
    while unsafe {
        crate::api::mapping::PyDict_Next(kwargs, &raw mut pos, &raw mut key, &raw mut value)
    } != 0
    {
        if key.is_null() || value.is_null() {
            unsafe { crate::api::errors::PyErr_BadInternalCall() };
            return ptr::null_mut();
        }
        if unsafe { crate::api::strings::PyUnicode_Check(key) } == 0 {
            unsafe {
                crate::api::errors::PyErr_SetString(
                    (&raw mut crate::abi_types::PyExc_TypeError).cast(),
                    c"keywords must be strings".as_ptr(),
                );
            }
            return ptr::null_mut();
        }
        unsafe {
            crate::api::refcount::Py_INCREF(key);
            crate::api::refcount::Py_INCREF(value);
        }
        packed.keys.push(key);
        packed.stack.push(value);
    }
    if packed.keys.len() != keywords {
        unsafe { crate::api::errors::PyErr_BadInternalCall() };
        return ptr::null_mut();
    }
    packed.names = unsafe { crate::api::sequences::native_call_args(&packed.keys) };
    if packed.names.is_null() {
        return ptr::null_mut();
    }
    unsafe {
        invoke_native_vectorcall(
            func,
            callable,
            packed.stack.as_mut_ptr().add(1),
            positional.len() | PY_VECTORCALL_ARGUMENTS_OFFSET,
            packed.names,
        )
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyObject_Vectorcall(
    callable: *mut PyObject,
    args: *const *mut PyObject,
    nargsf: usize,
    kwnames: *mut PyObject,
) -> *mut PyObject {
    if callable.is_null() {
        return ptr::null_mut();
    }
    // PEP-590 fast path (CPython `_PyObject_VectorcallTstate`): if the callable
    // carries a `vectorcallfunc`, call it DIRECTLY with the caller's argument
    // array + `kwnames` tuple. `nargsf` is forwarded UNMASKED — the callee
    // applies `PyVectorcall_NARGS` itself and may read
    // `PY_VECTORCALL_ARGUMENTS_OFFSET`.
    if let Some(func) = unsafe { vectorcall_function(callable) } {
        return unsafe { invoke_native_vectorcall(func, callable, args, nargsf, kwnames) };
    }
    // No vectorcall slot → `_PyObject_MakeTpCall`: build a positional tuple and
    // (when `kwnames` is non-empty) a keyword dict, then route through
    // `PyObject_Call`. We are here only because `callable` has NO slot, so
    // `PyObject_Call`'s own vectorcall-first probe also misses — no re-entry.
    unsafe { vectorcall_tpcall_fallback(callable, args, nargsf, kwnames) }
}

/// CPython `_PyObject_MakeTpCall` shape (the vectorcall→`tp_call` slow path):
/// materialise a positional args tuple from the vectorcall stack, a keyword dict
/// from the `kwnames` tuple (`kwnames[i] -> args[nargs + i]`), then dispatch via
/// `PyObject_Call` (which itself handles a real `tp_call` and molt's
/// bridge-managed callables). Refcount-clean: temporaries are released here.
unsafe fn vectorcall_tpcall_fallback(
    callable: *mut PyObject,
    args: *const *mut PyObject,
    nargsf: usize,
    kwnames: *mut PyObject,
) -> *mut PyObject {
    let Some(values) = (unsafe { vectorcall_argument_span(args, nargsf, kwnames) }) else {
        return ptr::null_mut();
    };
    let Some(packed) = (unsafe {
        crate::api::cfunction::TupleDictArguments::from_vector(
            values,
            vectorcall_nargs(nargsf) as usize,
            kwnames,
        )
    }) else {
        return ptr::null_mut();
    };
    let result = unsafe { PyObject_Call(callable, packed.tuple, packed.dict) };
    unsafe { crate::api::errors::check_callable_result(result, "native callable") }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _PyObject_Vectorcall(
    callable: *mut PyObject,
    args: *const *mut PyObject,
    nargsf: usize,
    kwnames: *mut PyObject,
) -> *mut PyObject {
    unsafe { PyObject_Vectorcall(callable, args, nargsf, kwnames) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyObject_VectorcallDict(
    callable: *mut PyObject,
    args: *const *mut PyObject,
    nargsf: usize,
    kwargs: *mut PyObject,
) -> *mut PyObject {
    if callable.is_null() {
        return ptr::null_mut();
    }
    // CPython `_PyObject_FastCallDictTstate`: MASK `PY_VECTORCALL_ARGUMENTS_OFFSET`
    // out of `nargsf` — the previous `nargs as isize` leaked the high offset bit
    // into a negative / bogus count and dropped the call. Vectorcall-first, else
    // the `_PyObject_MakeTpCall` tuple/dict fallback.
    let nargs = vectorcall_nargs(nargsf);
    if let Some(func) = unsafe { vectorcall_function(callable) } {
        let Some(values) = (unsafe { vectorcall_argument_span(args, nargsf, ptr::null_mut()) })
        else {
            return ptr::null_mut();
        };
        return unsafe { vectorcall_with_kwargs_dict(func, callable, values, nargsf, kwargs) };
    }
    let argstuple = unsafe { tuple_from_vectorcall_args(args, nargs) };
    if argstuple.is_null() {
        return ptr::null_mut();
    }
    let result = unsafe { PyObject_Call(callable, argstuple, kwargs) };
    unsafe { crate::api::refcount::Py_XDECREF(argstuple) };
    result
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyVectorcall_Call(
    callable: *mut PyObject,
    args: *mut PyObject,
    kwargs: *mut PyObject,
) -> *mut PyObject {
    if callable.is_null() {
        return ptr::null_mut();
    }
    // CPython 3.12 `PyVectorcall_Call` (`Objects/call.c`): read
    // `tp_vectorcall_offset` DIRECTLY — deliberately WITHOUT the
    // `Py_TPFLAGS_HAVE_VECTORCALL` gate, because this function is the documented
    // value for a vectorcall type's `tp_call`, so the object already claims
    // support. A missing offset or NULL slot raises `TypeError`; it NEVER
    // re-enters `PyObject_Call`, so `tp_call = PyVectorcall_Call` TERMINATES
    // instead of `tp_call → PyVectorcall_Call → PyObject_Call → tp_call → …`.
    let Some(func) =
        (unsafe { vectorcall_slot(callable, crate::bridge::native_type(callable), false) })
    else {
        if !exception_already_pending() {
            let type_name =
                unsafe { crate::api::typeobj::object_type_name(callable, TypeNameForm::TpName200) };
            crate::capi_trace::record_silent_failure("PyVectorcall_Call", Some(&type_name));
            let message = format!("'{type_name}' object does not support vectorcall");
            if let Ok(cmessage) = std::ffi::CString::new(message) {
                unsafe {
                    crate::api::errors::PyErr_SetString(
                        (&raw mut crate::abi_types::PyExc_TypeError)
                            .cast::<crate::abi_types::PyObject>(),
                        cmessage.as_ptr(),
                    );
                }
            }
        }
        return ptr::null_mut();
    };
    unsafe { vectorcall_call_with_tuple(func, callable, args, kwargs) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyObject_VectorcallMethod(
    name: *mut PyObject,
    args: *const *mut PyObject,
    nargsf: usize,
    kwnames: *mut PyObject,
) -> *mut PyObject {
    let nargs = vectorcall_nargs(nargsf);
    if name.is_null() || nargs < 1 || args.is_null() {
        return ptr::null_mut();
    }
    let receiver = unsafe { *args };
    let method = unsafe { PyObject_GetAttr(receiver, name) };
    if method.is_null() {
        return ptr::null_mut();
    }
    let result = unsafe {
        PyObject_Vectorcall(
            method,
            args.add(1),
            (nargs as usize - 1) | (nargsf & PY_VECTORCALL_ARGUMENTS_OFFSET),
            kwnames,
        )
    };
    unsafe { crate::api::refcount::Py_DECREF(method) };
    result
}

// ─── Type queries ─────────────────────────────────────────────────────────

#[unsafe(no_mangle)]
pub unsafe extern "C" fn Py_TYPE(op: *mut PyObject) -> *mut PyTypeObject {
    unsafe { crate::bridge::semantic_type(op) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn Py_IS_TYPE(op: *mut PyObject, tp: *mut PyTypeObject) -> c_int {
    if op.is_null() || tp.is_null() {
        return 0;
    }
    std::ptr::eq(unsafe { crate::bridge::semantic_type(op) }, tp) as c_int
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyObject_IsSubclass(derived: *mut PyObject, cls: *mut PyObject) -> c_int {
    unsafe { classinfo_match(crate::hooks::ClassInfoOperation::Subclass, derived, cls) }
}

/// Public C and Python class queries share the generic protocol authority.
/// The default metaclass's structural success can be answered without a bridge
/// projection; overrides, tuple short circuit and errors belong to the runtime.
pub(crate) unsafe fn classinfo_match(
    operation: crate::hooks::ClassInfoOperation,
    value: *mut PyObject,
    classinfo: *mut PyObject,
) -> c_int {
    use crate::hooks::ClassInfoOperation;
    if value.is_null() || classinfo.is_null() {
        unsafe { crate::api::errors::PyErr_BadInternalCall() };
        return -1;
    }
    if crate::bridge::resolve_pyobject(value).is_none()
        || crate::bridge::resolve_pyobject(classinfo).is_none()
    {
        return -1;
    }
    let class_is_type = unsafe { crate::api::typeobj::PyType_Check(classinfo) } != 0;
    if class_is_type
        && unsafe { crate::bridge::semantic_type(classinfo) }
            == &raw mut crate::abi_types::PyType_Type
    {
        match operation {
            ClassInfoOperation::Subclass
                if unsafe { crate::api::typeobj::PyType_Check(value) } != 0 =>
            {
                return unsafe {
                    crate::api::typeobj::PyType_IsSubtype(value.cast(), classinfo.cast())
                };
            }
            ClassInfoOperation::Instance => {
                let matched =
                    unsafe { crate::api::typeobj::PyObject_TypeCheck(value, classinfo.cast()) };
                if matched != 0 {
                    return matched;
                }
            }
            _ => {}
        }
    }
    if !crate::hooks::classinfo_match_available() {
        // Pre-runtime C fixtures can inspect genuine physical classes. They
        // cannot execute Python protocols without the runtime that owns them.
        if class_is_type
            && unsafe { crate::bridge::semantic_type(classinfo) }
                == &raw mut crate::abi_types::PyType_Type
            && matches!(operation, ClassInfoOperation::Instance)
        {
            return 0;
        }
        unsafe {
            crate::api::errors::PyErr_SetString(
                (&raw mut crate::abi_types::PyExc_SystemError).cast(),
                c"class protocol requires initialized runtime authority".as_ptr(),
            )
        };
        return -1;
    }
    let hooks = crate::hooks::hooks_or_stubs();
    let Some(value_bits) = (unsafe { GLOBAL_BRIDGE.molt_value_for_pyobj(value) }) else {
        return unsafe {
            crate::api::errors::check_native_status(-1, "class query value projection")
        };
    };
    let class_bits = unsafe { GLOBAL_BRIDGE.molt_value_for_pyobj(classinfo) };
    let result = match class_bits {
        Some(class_bits) => unsafe {
            hooks.object_classinfo_match(operation, value_bits, class_bits)
        },
        None => -1,
    };
    crate::api::errors::transfer_runtime_pending_to_current();
    unsafe {
        (hooks.dec_ref)(value_bits);
        if let Some(class_bits) = class_bits {
            (hooks.dec_ref)(class_bits);
        }
    }
    // This query is also valid while admitting an already raised exception.
    // Its typed producer distinguishes failure from the caller's prior state.
    if result < 0 {
        unsafe { crate::api::errors::check_native_status(result, "class protocol query") };
    }
    result
}

// ─── Py_NewRef / Py_XNewRef (CPython 3.10+) ──────────────────────────────

#[unsafe(no_mangle)]
pub unsafe extern "C" fn Py_NewRef(op: *mut PyObject) -> *mut PyObject {
    unsafe { crate::api::refcount::Py_INCREF(op) };
    op
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn Py_XNewRef(op: *mut PyObject) -> *mut PyObject {
    if !op.is_null() {
        unsafe { crate::api::refcount::Py_INCREF(op) };
    }
    op
}

// ─── Py_RETURN helpers ────────────────────────────────────────────────────

unsafe fn tuple_arg_len(args: *mut PyObject) -> Option<Py_ssize_t> {
    if args.is_null() {
        return Some(0);
    }
    let len = unsafe { crate::api::sequences::PyTuple_Size(args) };
    if len < 0 { None } else { Some(len) }
}

unsafe fn tuple_arg_item(args: *mut PyObject, index: Py_ssize_t) -> *mut PyObject {
    if args.is_null() {
        ptr::null_mut()
    } else {
        unsafe { crate::api::sequences::PyTuple_GetItem(args, index) }
    }
}

unsafe fn tuple_arg_vec(args: *mut PyObject) -> Option<Vec<*mut PyObject>> {
    let len = unsafe { tuple_arg_len(args) }?;
    let mut items = Vec::with_capacity(len as usize);
    for index in 0..len {
        let item = unsafe { tuple_arg_item(args, index) };
        if item.is_null() {
            return None;
        }
        items.push(item);
    }
    Some(items)
}

pub unsafe extern "C" fn molt_cfunction_call(
    callable: *mut PyObject,
    args: *mut PyObject,
    kwargs: *mut PyObject,
) -> *mut PyObject {
    if unsafe { runtime_call_authority(callable, false) } {
        return unsafe { call_managed_callable(callable, args, kwargs) };
    }
    if unsafe { PyCFunction_Check(callable) } == 0 {
        unsafe { crate::api::errors::PyErr_BadInternalCall() };
        return ptr::null_mut();
    }
    let cfunc = callable.cast::<PyCFunctionObject>();
    let Some(method) = (unsafe { (*cfunc).m_ml.as_ref() }) else {
        unsafe { crate::api::errors::PyErr_BadInternalCall() };
        return ptr::null_mut();
    };
    let (Some(convention), Some(target)) = (
        crate::api::cfunction::CFunctionConvention::from_flags(method.ml_flags),
        method.ml_meth,
    ) else {
        unsafe { crate::api::errors::PyErr_BadInternalCall() };
        return ptr::null_mut();
    };
    if !convention.uses_tuple_arguments() {
        let admitted = AdmittedVectorcall {
            entry: molt_cfunction_vectorcall,
            completion: VectorcallCompletion::Thunk,
        };
        return unsafe { vectorcall_call_with_tuple(admitted, callable, args, kwargs) };
    }
    let self_ = unsafe { PyCFunction_GetSelf(callable) };
    let Some(operands) = (unsafe {
        CallbackOperands::from_tuple_dict([callable, self_, args, kwargs], args, kwargs)
    }) else {
        return ptr::null_mut();
    };
    let result = unsafe {
        convention.invoke(
            target as *const (),
            self_,
            ptr::null_mut(),
            crate::api::cfunction::CFunctionArguments::Mapping {
                positional: args,
                keywords: kwargs,
            },
            || cfunction_name(cfunc),
        )
    };
    unsafe { operands.complete_callable_result(result, "native callable") }
}

/// The vectorcall tail of a runtime function or bound-method carrier. The native call
/// convention adapter is not applicable: no PyMethodDef exists for this value.
pub(crate) unsafe extern "C" fn molt_runtime_vectorcall(
    callable: *mut PyObject,
    args: *const *mut PyObject,
    nargsf: usize,
    kwnames: *mut PyObject,
) -> *mut PyObject {
    let Some(values) = (unsafe { vectorcall_argument_span(args, nargsf, kwnames) }) else {
        return ptr::null_mut();
    };
    if unsafe { crate::bridge::semantic_type(callable) }.is_null() {
        return ptr::null_mut();
    }
    let Some(callable_owner) = (unsafe { crate::bridge::RuntimeValue::acquire(callable) }) else {
        return ptr::null_mut();
    };
    let positional_count = vectorcall_nargs(nargsf) as usize;
    let keyword_count = values.len() - positional_count;
    let Some(total_handles) = values.len().checked_add(keyword_count) else {
        unsafe { crate::api::errors::PyErr_NoMemory() };
        return ptr::null_mut();
    };
    // RuntimeValue is the existing crossing authority: canonical managed values
    // are borrowed; temporary foreign wrappers stay owned until dispatch ends.
    // A flat handle array supplies the stable C hook spans without containers.
    let mut owners = Vec::new();
    let mut handles = Vec::new();
    if handles.try_reserve_exact(total_handles).is_err() {
        unsafe { crate::api::errors::PyErr_NoMemory() };
        return ptr::null_mut();
    }
    for &value in values {
        let Some(owner) = (unsafe { crate::bridge::RuntimeValue::acquire(value) }) else {
            return ptr::null_mut();
        };
        handles.push(owner.bits());
        if let Some(owner) = owner.into_temporary_owner() {
            if owners.try_reserve(1).is_err() {
                unsafe { crate::api::errors::PyErr_NoMemory() };
                return ptr::null_mut();
            }
            owners.push(owner);
        }
    }
    for index in 0..keyword_count {
        let name = unsafe { crate::api::sequences::PyTuple_GetItem(kwnames, index as isize) };
        if name.is_null() {
            return ptr::null_mut();
        }
        if unsafe { crate::api::strings::PyUnicode_Check(name) } == 0 {
            unsafe {
                crate::api::errors::PyErr_SetString(
                    (&raw mut crate::abi_types::PyExc_TypeError).cast(),
                    c"keywords must be strings".as_ptr(),
                )
            };
            return ptr::null_mut();
        }
        let Some(owner) = (unsafe { crate::bridge::RuntimeValue::acquire(name) }) else {
            return ptr::null_mut();
        };
        handles.push(owner.bits());
        if let Some(owner) = owner.into_temporary_owner() {
            if owners.try_reserve(1).is_err() {
                unsafe { crate::api::errors::PyErr_NoMemory() };
                return ptr::null_mut();
            }
            owners.push(owner);
        }
    }
    let result = unsafe {
        (hooks_or_stubs().object_vectorcall)(
            callable_owner.bits(),
            handles.as_ptr(),
            positional_count,
            handles[values.len()..].as_ptr(),
            keyword_count,
        )
    };
    drop(owners);
    let result = unsafe { GLOBAL_BRIDGE.owned_result_to_pyobj(result) };
    unsafe { crate::api::errors::check_callable_result(result, "managed vectorcall") }
}

pub unsafe extern "C" fn molt_cfunction_vectorcall(
    callable: *mut PyObject,
    args: *const *mut PyObject,
    nargsf: usize,
    kwnames: *mut PyObject,
) -> *mut PyObject {
    if unsafe { PyCFunction_Check(callable) } == 0 {
        unsafe { crate::api::errors::PyErr_BadInternalCall() };
        return ptr::null_mut();
    }
    let cfunc = callable.cast::<PyCFunctionObject>();
    let ml = unsafe { (*cfunc).m_ml };
    let Some(method) = (unsafe { ml.as_ref() }) else {
        unsafe { crate::api::errors::PyErr_BadInternalCall() };
        return ptr::null_mut();
    };
    let (Some(convention), Some(target)) = (
        crate::api::cfunction::CFunctionConvention::from_flags(method.ml_flags),
        method.ml_meth,
    ) else {
        unsafe { crate::api::errors::PyErr_BadInternalCall() };
        return ptr::null_mut();
    };
    let Some(values) = (unsafe { vectorcall_argument_span(args, nargsf, kwnames) }) else {
        return ptr::null_mut();
    };
    let class = if convention == crate::api::cfunction::CFunctionConvention::Method {
        if !std::ptr::eq(
            unsafe { (*callable).ob_type },
            &raw mut crate::abi_types::PyCMethod_Type,
        ) {
            unsafe { crate::api::errors::PyErr_BadInternalCall() };
            return ptr::null_mut();
        }
        unsafe { (*callable.cast::<crate::abi_types::PyCMethodObject>()).mm_class }
    } else {
        ptr::null_mut()
    };
    let self_ = unsafe { PyCFunction_GetSelf(callable) };
    let Some(operands) = (unsafe {
        CallbackOperands::from_vector([callable, self_, class.cast(), kwnames], values)
    }) else {
        return ptr::null_mut();
    };
    let result = unsafe {
        convention.invoke(
            target as *const (),
            self_,
            class,
            crate::api::cfunction::CFunctionArguments::Vector(
                crate::api::cfunction::VectorcallArguments {
                    values,
                    positional_count: vectorcall_nargs(nargsf) as usize,
                    kwnames,
                },
            ),
            || cfunction_name(cfunc),
        )
    };
    unsafe { operands.complete_callable_result(result, "native callable") }
}

/// Best-effort `__name__` of a `PyCFunctionObject` for error messages.
unsafe fn cfunction_name(cfunc: *mut PyCFunctionObject) -> String {
    let ml = unsafe { (*cfunc).m_ml };
    if ml.is_null() {
        return "function".to_string();
    }
    let name = unsafe { (*ml).ml_name };
    if name.is_null() {
        return "function".to_string();
    }
    unsafe { std::ffi::CStr::from_ptr(name) }
        .to_string_lossy()
        .into_owned()
}

/// Set `exc(message)` for a `cfunction_call` arg/flag mismatch and return NULL,
/// recording the site. No-op on the exception when one is already pending, so a
/// callee-set error is never clobbered. (CPython `Objects/methodobject.c`.)
unsafe fn cfunction_error(exc: *mut PyObject, message: String) -> *mut PyObject {
    crate::capi_trace::record_silent_failure("molt_cfunction_call", None);
    if !exception_already_pending()
        && let Ok(cmsg) = std::ffi::CString::new(message)
    {
        unsafe { crate::api::errors::PyErr_SetString(exc, cmsg.as_ptr()) };
    }
    ptr::null_mut()
}

pub unsafe extern "C" fn molt_cfunction_dealloc(op: *mut PyObject) {
    if op.is_null() {
        return;
    }
    // Detach all owners before callbacks; CMethod owns an additional class and
    // must be freed with its actual allocation layout, not a CFunction prefix.
    let cfunc = op.cast::<PyCFunctionObject>();
    let is_method = std::ptr::eq(
        unsafe { (*op).ob_type },
        &raw mut crate::abi_types::PyCMethod_Type,
    );
    let self_ = unsafe { std::mem::replace(&mut (*cfunc).m_self, ptr::null_mut()) };
    let module = unsafe { std::mem::replace(&mut (*cfunc).m_module, ptr::null_mut()) };
    let class = if is_method {
        unsafe {
            std::mem::replace(
                &mut (*op.cast::<crate::abi_types::PyCMethodObject>()).mm_class,
                ptr::null_mut(),
            )
            .cast()
        }
    } else {
        ptr::null_mut()
    };
    unsafe {
        for &object in &[self_, module, class] {
            crate::api::refcount::Py_XDECREF(object);
        }
        if is_method {
            drop(Box::from_raw(
                op.cast::<crate::abi_types::PyCMethodObject>(),
            ));
        } else {
            drop(Box::from_raw(cfunc));
        }
    }
}

/// CPython method_vectorcall: borrow the caller's scratch slot when offered,
/// otherwise prepend self in bounded stack storage or one fallible spill.
/// The underlying callable's public vector boundary owns native publication.
pub(crate) unsafe extern "C" fn molt_method_vectorcall(
    callable: *mut PyObject,
    args: *const *mut PyObject,
    nargsf: usize,
    kwnames: *mut PyObject,
) -> *mut PyObject {
    if unsafe { PyMethod_Check(callable) } == 0 {
        unsafe { crate::api::errors::PyErr_BadInternalCall() };
        return ptr::null_mut();
    }
    let Some(values) = (unsafe { vectorcall_argument_span(args, nargsf, kwnames) }) else {
        return ptr::null_mut();
    };
    let method = callable.cast::<PyMethodObject>();
    let func = unsafe { (*method).im_func };
    let self_ = unsafe { (*method).im_self };
    if func.is_null() || self_.is_null() {
        unsafe { crate::api::errors::PyErr_BadInternalCall() };
        return ptr::null_mut();
    }
    let positional = vectorcall_nargs(nargsf) as usize;
    if nargsf & PY_VECTORCALL_ARGUMENTS_OFFSET != 0 {
        let scratch = unsafe { args.sub(1).cast_mut() };
        let saved = unsafe { *scratch };
        unsafe { *scratch = self_ };
        let result = unsafe { PyObject_Vectorcall(func, scratch, positional + 1, kwnames) };
        unsafe { *scratch = saved };
        return result;
    }
    let Some(total) = values.len().checked_add(1) else {
        unsafe { crate::api::errors::PyErr_NoMemory() };
        return ptr::null_mut();
    };
    let mut inline = [ptr::null_mut(); 8];
    let mut spill = Vec::new();
    let arguments = if total <= inline.len() {
        &mut inline[..total]
    } else {
        if spill.try_reserve_exact(total).is_err() {
            unsafe { crate::api::errors::PyErr_NoMemory() };
            return ptr::null_mut();
        }
        spill.resize(total, ptr::null_mut());
        spill.as_mut_slice()
    };
    arguments[0] = self_;
    arguments[1..].copy_from_slice(values);
    unsafe { PyObject_Vectorcall(func, arguments.as_mut_ptr(), positional + 1, kwnames) }
}

pub unsafe extern "C" fn molt_method_dealloc(op: *mut PyObject) {
    if op.is_null() {
        return;
    }
    let method = op.cast::<PyMethodObject>();
    unsafe {
        let function = std::mem::replace(&mut (*method).im_func, ptr::null_mut());
        let receiver = std::mem::replace(&mut (*method).im_self, ptr::null_mut());
        for &object in &[function, receiver] {
            crate::api::refcount::Py_XDECREF(object);
        }
        drop(Box::from_raw(method));
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyCFunction_New(
    ml: *mut PyMethodDef,
    self_: *mut PyObject,
) -> *mut PyObject {
    unsafe { PyCFunction_NewEx(ml, self_, ptr::null_mut()) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyCFunction_NewEx(
    ml: *mut PyMethodDef,
    self_: *mut PyObject,
    module: *mut PyObject,
) -> *mut PyObject {
    unsafe { PyCMethod_New(ml, self_, module, ptr::null_mut()) }
}

/// Both constructors admit flags and owners before publishing either a runtime
/// handle or an ABI object. A real runtime registration failure never falls
/// back to a callable-shaped object with different semantics.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyCMethod_New(
    ml: *mut PyMethodDef,
    self_: *mut PyObject,
    module: *mut PyObject,
    cls: *mut PyTypeObject,
) -> *mut PyObject {
    let Some(method) = (unsafe { ml.as_ref() }) else {
        unsafe { crate::api::errors::PyErr_BadInternalCall() };
        return ptr::null_mut();
    };
    let (Some(convention), Some(target)) = (
        crate::api::cfunction::CFunctionConvention::from_flags(method.ml_flags),
        method.ml_meth,
    ) else {
        return unsafe {
            cfunction_error(
                (&raw mut crate::abi_types::PyExc_SystemError).cast(),
                format!(
                    "invalid C function method definition (flags {:#x})",
                    method.ml_flags
                ),
            )
        };
    };
    if (convention == crate::api::cfunction::CFunctionConvention::Method) == cls.is_null() {
        return unsafe {
            cfunction_error(
                (&raw mut crate::abi_types::PyExc_SystemError).cast(),
                "METH_METHOD requires a defining class; other conventions forbid one".to_owned(),
            )
        };
    }

    let mut handle = None;
    if crate::hooks::cfunction_registration_available() {
        let optional_owner = |object: *mut PyObject| {
            if object.is_null() {
                Some(None)
            } else {
                unsafe { crate::bridge::RuntimeValue::acquire(object) }.map(Some)
            }
        };
        let Some(self_owner) = optional_owner(self_) else {
            return unsafe { cfunction_construction_error() };
        };
        let Some(class_owner) = optional_owner(cls.cast()) else {
            return unsafe { cfunction_construction_error() };
        };
        let name = if method.ml_name.is_null() {
            &[][..]
        } else {
            unsafe { std::ffi::CStr::from_ptr(method.ml_name) }.to_bytes()
        };
        let bits = unsafe {
            hooks_or_stubs().register_c_function(
                target as *const () as usize as u64,
                method.ml_flags,
                self_owner
                    .as_ref()
                    .map_or_else(none_bits, crate::bridge::RuntimeValue::bits),
                self_.is_null(),
                class_owner
                    .as_ref()
                    .map_or_else(none_bits, crate::bridge::RuntimeValue::bits),
                name.as_ptr(),
                name.len(),
            )
        };
        if bits == 0 {
            return unsafe { cfunction_construction_error() };
        }
        if exception_already_pending() {
            unsafe { (hooks_or_stubs().dec_ref)(bits) };
            return unsafe { cfunction_construction_error() };
        }
        handle = Some(bits);
    }

    let func = PyCFunctionObject {
        ob_base: PyObject::new(
            1,
            if cls.is_null() {
                &raw mut crate::abi_types::PyCFunction_Type
            } else {
                &raw mut crate::abi_types::PyCMethod_Type
            },
        ),
        m_ml: ml,
        m_self: self_,
        m_module: module,
        m_weakreflist: ptr::null_mut(),
        // CPython's tuple-based C conventions have no vectorcall slot.
        // PyObject_Call therefore preserves the caller's original mapping.
        vectorcall: if convention.uses_tuple_arguments() {
            None
        } else {
            Some(molt_cfunction_vectorcall)
        },
    };
    if let Some(bits) = handle {
        // A runtime-backed callable is a canonical managed view: its physical
        // layout and member edges live as long as any runtime owner, not only
        // as long as the constructor C reference.
        return unsafe {
            GLOBAL_BRIDGE.publish_cfunction_view(
                bits,
                crate::abi_types::PyCMethodObject {
                    func,
                    mm_class: cls,
                },
            )
        };
    }
    // Without runtime registration the native type dealloc owns the members.
    unsafe {
        crate::api::refcount::Py_XINCREF(self_);
        crate::api::refcount::Py_XINCREF(module);
        crate::api::refcount::Py_XINCREF(cls.cast());
    }
    if cls.is_null() {
        Box::into_raw(Box::new(func)).cast::<PyObject>()
    } else {
        Box::into_raw(Box::new(crate::abi_types::PyCMethodObject {
            func,
            mm_class: cls,
        }))
        .cast::<PyObject>()
    }
}

unsafe fn cfunction_construction_error() -> *mut PyObject {
    unsafe {
        cfunction_error(
            (&raw mut crate::abi_types::PyExc_SystemError).cast(),
            "C function runtime registration failed".to_owned(),
        )
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyMethod_New(func: *mut PyObject, self_: *mut PyObject) -> *mut PyObject {
    if func.is_null() || self_.is_null() {
        unsafe { crate::api::errors::PyErr_BadInternalCall() };
        return ptr::null_mut();
    }
    if crate::hooks::method_construction_available() {
        let Some(function) = (unsafe { crate::bridge::RuntimeValue::acquire(func) }) else {
            return ptr::null_mut();
        };
        let Some(receiver) = (unsafe { crate::bridge::RuntimeValue::acquire(self_) }) else {
            return ptr::null_mut();
        };
        let result =
            unsafe { crate::hooks::hooks_or_stubs().method_new(function.bits(), receiver.bits()) };
        let method = unsafe { GLOBAL_BRIDGE.owned_result_to_pyobj(result) };
        if method.is_null() {
            return method;
        }
        let Some(bits) = GLOBAL_BRIDGE.managed_handle_for_pyobj(method) else {
            unsafe {
                crate::api::refcount::Py_DECREF(method);
                crate::api::errors::PyErr_BadInternalCall();
            }
            return ptr::null_mut();
        };
        if !GLOBAL_BRIDGE.refresh_method_view_with_origins(bits, Some([func, self_])) {
            unsafe {
                crate::api::refcount::Py_DECREF(method);
            }
            return ptr::null_mut();
        }
        return method;
    }
    unsafe {
        crate::api::refcount::Py_INCREF(func);
        crate::api::refcount::Py_XINCREF(self_);
    }
    let obj = Box::new(PyMethodObject {
        ob_base: PyObject::new(1, &raw mut crate::abi_types::PyMethod_Type),
        im_func: func,
        im_self: self_,
        im_weakreflist: ptr::null_mut(),
        vectorcall: Some(molt_method_vectorcall),
    });
    Box::into_raw(obj).cast::<PyObject>()
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyMethod_Check(op: *mut PyObject) -> c_int {
    if op.is_null() {
        return 0;
    }
    std::ptr::eq(
        unsafe { (*op).ob_type },
        &raw mut crate::abi_types::PyMethod_Type,
    ) as c_int
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyMethod_GET_FUNCTION(op: *mut PyObject) -> *mut PyObject {
    if unsafe { PyMethod_Check(op) } == 0 {
        return ptr::null_mut();
    }
    let method = op.cast::<PyMethodObject>();
    unsafe { (*method).im_func }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyMethod_GET_SELF(op: *mut PyObject) -> *mut PyObject {
    if unsafe { PyMethod_Check(op) } == 0 {
        return ptr::null_mut();
    }
    let method = op.cast::<PyMethodObject>();
    unsafe { (*method).im_self }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyCFunction_Check(op: *mut PyObject) -> c_int {
    if op.is_null() {
        return 0;
    }
    let typ = unsafe { (*op).ob_type };
    (std::ptr::eq(typ, &raw mut crate::abi_types::PyCFunction_Type)
        || std::ptr::eq(typ, &raw mut crate::abi_types::PyCMethod_Type)) as c_int
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyCFunction_GetFunction(op: *mut PyObject) -> Option<PyCFunction> {
    let func = unsafe { checked_native_cfunction(op) }?;
    unsafe { (*(*func).m_ml).ml_meth }
}

/// Native implementation extraction requires an actual C method definition,
/// not merely builtin-function semantic identity or runtime vectorcall storage.
unsafe fn checked_native_cfunction(op: *mut PyObject) -> Option<*mut PyCFunctionObject> {
    if unsafe { PyCFunction_Check(op) } == 0 {
        if GLOBAL_BRIDGE.runtime_vectorcall(op).is_some() {
            unsafe {
                cfunction_error(
                    (&raw mut crate::abi_types::PyExc_TypeError).cast(),
                    "runtime callable has no native C method definition".to_owned(),
                )
            };
        } else {
            unsafe { crate::api::errors::PyErr_BadInternalCall() };
        }
        return None;
    }
    let func = op.cast::<PyCFunctionObject>();
    if unsafe { (*func).m_ml.is_null() } {
        unsafe { crate::api::errors::PyErr_BadInternalCall() };
        return None;
    }
    Some(func)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyCFunction_GetSelf(op: *mut PyObject) -> *mut PyObject {
    let Some(func) = (unsafe { checked_native_cfunction(op) }) else {
        return ptr::null_mut();
    };
    if unsafe { (*(*func).m_ml).ml_flags } & crate::abi_types::METH_STATIC != 0 {
        ptr::null_mut()
    } else {
        unsafe { (*func).m_self }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyCFunction_GetFlags(op: *mut PyObject) -> c_int {
    let Some(func) = (unsafe { checked_native_cfunction(op) }) else {
        return -1;
    };
    unsafe { (*(*func).m_ml).ml_flags }
}

static mut MOLT_INTERPRETER_STATE: c_int = 0;

fn main_interpreter_token() -> *mut PyInterpreterState {
    (&raw mut MOLT_INTERPRETER_STATE).cast()
}

static NEXT_THREAD_STATE_ID: AtomicU64 = AtomicU64::new(1);
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ThreadStateRegistration {
    runtime_owner: usize,
    owner: std::thread::ThreadId,
    id: u64,
    frame_record: Option<crate::hooks::ExecutionThreadAddress>,
}

static THREAD_STATE_REGISTRY: LazyLock<Mutex<HashMap<usize, ThreadStateRegistration>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

pub struct OwnedCError {
    pub exc_type: *mut PyObject,
    pub value: *mut PyObject,
    pub traceback: *mut PyObject,
}

impl Drop for OwnedCError {
    fn drop(&mut self) {
        unsafe {
            crate::api::refcount::Py_XDECREF(self.exc_type);
            crate::api::refcount::Py_XDECREF(self.value);
            crate::api::refcount::Py_XDECREF(self.traceback);
        }
    }
}

impl OwnedCError {
    pub fn type_bits(&self) -> u64 {
        GLOBAL_BRIDGE
            .molt_handle_for_pyobj(self.exc_type)
            .map(|value| value.bits())
            .unwrap_or(0)
    }
}

struct ThreadStateRecord {
    runtime_owner: usize,
    state: PyThreadState,
    current_error: Option<OwnedCError>,
    native_deallocation: crate::api::refcount::NativeDeallocationState,
    tearing_down: bool,
}

struct ThreadStateDropCustody(Option<std::num::NonZeroU64>);

struct ThreadStateDrainPhase;

impl ThreadStateDropCustody {
    fn enter() -> Self {
        let runtime_owner = MOLT_THREAD_STATE.with(|slot| {
            slot.borrow()
                .as_deref()
                .expect("thread-state destruction requires its published origin")
                .runtime_owner
        });
        let token = std::num::NonZeroU64::new(unsafe {
            (hooks_or_stubs().thread_state_drop_enter)(runtime_owner as u64)
        });
        #[cfg(not(test))]
        assert!(
            token.is_some(),
            "managed PyThreadState destruction requires live runtime/GIL custody"
        );
        Self(token)
    }
}

impl Drop for ThreadStateDropCustody {
    fn drop(&mut self) {
        if let Some(token) = self.0 {
            unsafe { (hooks_or_stubs().thread_state_drop_leave)(token.get()) };
        }
    }
}

impl ThreadStateDrainPhase {
    fn enter() -> Self {
        MOLT_THREAD_STATE.with(|slot| {
            let mut slot = slot.borrow_mut();
            let record = slot
                .as_deref_mut()
                .expect("draining a missing PyThreadState");
            assert!(
                !record.state.is_attached(),
                "draining an attached PyThreadState"
            );
            assert!(!record.tearing_down, "reentrant PyThreadState drain");
            record.tearing_down = true;
            record.state.publish_attachment(true);
        });
        Self
    }
}

impl Drop for ThreadStateDrainPhase {
    fn drop(&mut self) {
        let _ = MOLT_THREAD_STATE.try_with(|slot| {
            let mut slot = slot.borrow_mut();
            if let Some(record) = slot.as_deref_mut() {
                record.state.publish_attachment(false);
                record.tearing_down = false;
            }
        });
    }
}

impl ThreadStateRecord {
    fn replace_error(&mut self, error: Option<OwnedCError>) -> Option<OwnedCError> {
        self.state.current_exception = error.as_ref().map_or(ptr::null_mut(), |error| error.value);
        std::mem::replace(&mut self.current_error, error)
    }

    fn new(runtime_owner: usize) -> Box<Self> {
        assert_ne!(runtime_owner, 0, "PyThreadState requires a runtime owner");
        let id = NEXT_THREAD_STATE_ID
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
            .expect("PyThreadState ID space exhausted");
        assert_ne!(id, 0, "PyThreadState IDs must be nonzero");
        let mut record = Box::new(Self {
            runtime_owner,
            state: PyThreadState::native_view(main_interpreter_token(), id),
            current_error: None,
            native_deallocation: crate::api::refcount::NativeDeallocationState::default(),
            tearing_down: false,
        });
        record.state.exc_info = &raw mut record.state.exc_state;
        let ptr = (&raw mut record.state) as usize;
        let previous = THREAD_STATE_REGISTRY.lock().unwrap().insert(
            ptr,
            ThreadStateRegistration {
                runtime_owner,
                owner: std::thread::current().id(),
                id,
                frame_record: crate::hooks::ExecutionThreadAddress::new(unsafe {
                    (hooks_or_stubs().frame_thread_record)()
                }),
            },
        );
        assert!(
            previous.is_none(),
            "PyThreadState pointer already registered"
        );
        RETAINED_THREAD_STATE_COUNT.fetch_add(1, Ordering::AcqRel);
        record
    }
}

impl Drop for ThreadStateRecord {
    fn drop(&mut self) {
        self.native_deallocation.assert_idle();
        assert!(
            !self.state.is_attached(),
            "dropping an attached PyThreadState"
        );
        assert!(!self.tearing_down, "dropping a draining PyThreadState");
        assert!(
            self.state.dict.is_null() && self.current_error.is_none(),
            "dropping PyThreadState before managed-edge drain completed"
        );
        let ptr = (&raw mut self.state) as usize;
        let removed = THREAD_STATE_REGISTRY
            .lock()
            .unwrap()
            .remove(&ptr)
            .expect("missing PyThreadState registration");
        assert_eq!(
            (removed.runtime_owner, removed.owner, removed.id),
            (
                self.runtime_owner,
                std::thread::current().id(),
                self.state.id
            ),
        );

        let previous = RETAINED_THREAD_STATE_COUNT.fetch_sub(1, Ordering::AcqRel);
        assert_ne!(previous, 0, "retained PyThreadState count underflow");
    }
}

thread_local! {
    // Explicit destruction belongs to RuntimeThreadStateLifetime (or a late
    // boundary). The storage itself must remain available to foreign TLS
    // destructors that run after that sentinel, just like ExecutionTls.
    static MOLT_THREAD_STATE: std::mem::ManuallyDrop<RefCell<Option<Box<ThreadStateRecord>>>> =
        const { std::mem::ManuallyDrop::new(RefCell::new(None)) };
    static GILSTATE_ATTACHMENT: Cell<(usize, bool)> = const { Cell::new((0, false)) };
    static RUNTIME_EXECUTION_ATTACHMENT: Cell<bool> = const { Cell::new(false) };
    static RUNTIME_THREAD_STATE_LIFETIME: RuntimeThreadStateLifetime = const { RuntimeThreadStateLifetime };
    static RUNTIME_THREAD_STATE_PREPARATION: Cell<RuntimeThreadStatePreparation> = const { Cell::new(RuntimeThreadStatePreparation::Unprepared) };
    #[cfg(feature = "runtime-test-support")]
    static THREAD_STATE_FINALIZER_TEST_PANIC: Cell<bool> = const { Cell::new(false) };
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum RuntimeThreadStatePreparation {
    Unprepared,
    SlotPrepared,
    LifetimeArmed,
    /// A late foreign boundary must own a complete scoped record lifecycle;
    /// the actual sentinel cannot be initialized again after TLS destruction.
    LifetimeRetired,
}

#[derive(Clone, Copy)]
enum ThreadStatePanicBoundary {
    Propagate,
    AbortProcess,
}

#[derive(Clone, Copy)]
enum ThreadStateDropCustodyMode {
    Acquire,
    RuntimeOwner,
}

struct RuntimeThreadStateLifetime;

impl Drop for RuntimeThreadStateLifetime {
    fn drop(&mut self) {
        if existing_current_thread_state().is_some() {
            clear_current_thread_state_for_runtime_thread_exit();
        }
        RUNTIME_THREAD_STATE_PREPARATION.with(|state| {
            state.set(RuntimeThreadStatePreparation::LifetimeRetired);
        });
    }
}

/// Register the empty CPython TLS slot before Molt initializes any runtime TLS.
/// [`arm_runtime_thread_state_lifetime`] must be called after the runtime TLS
/// anchors are initialized, making its sentinel the first destructor to run.
/// Record creation is deliberately deferred until after lifecycle admission.
pub fn prepare_runtime_thread_state_lifetime() {
    MOLT_THREAD_STATE.with(|_| {});
    RUNTIME_THREAD_STATE_PREPARATION.with(|state| {
        if state.get() == RuntimeThreadStatePreparation::Unprepared {
            state.set(RuntimeThreadStatePreparation::SlotPrepared);
        }
    });
}

pub fn arm_runtime_thread_state_lifetime() {
    if runtime_thread_state_lifetime_is_retired() {
        return;
    }
    RUNTIME_THREAD_STATE_PREPARATION.with(|state| {
        assert_ne!(
            state.get(),
            RuntimeThreadStatePreparation::Unprepared,
            "thread-state lifetime armed before its TLS slot was prepared"
        );
        state.set(RuntimeThreadStatePreparation::LifetimeArmed);
    });
    // Reentrant runtime work from a decref/finalizer may cross an ordinary
    // execution boundary while this very sentinel is draining the published
    // record. The lifetime is already armed in that case; trying to access its
    // TLS key with `with` would panic during destruction.
    let _ = RUNTIME_THREAD_STATE_LIFETIME.try_with(|_| {});
}

/// Late native TLS callbacks use a scoped runtime execution boundary, which
/// must retire any record it creates instead of relying on a destroyed key.
pub fn runtime_thread_state_lifetime_is_retired() -> bool {
    RUNTIME_THREAD_STATE_PREPARATION
        .with(|state| state.get() == RuntimeThreadStatePreparation::LifetimeRetired)
}

pub(crate) fn thread_state_dict_or_insert_with(
    create: impl FnOnce() -> *mut PyObject,
) -> *mut PyObject {
    let existing = MOLT_THREAD_STATE.with(|slot| {
        let mut slot = slot.borrow_mut();
        let record = slot
            .as_deref_mut()
            .expect("thread-state dictionary used before runtime TLS lifetime preparation");
        (!record.state.dict.is_null()).then_some(record.state.dict)
    });
    if let Some(existing) = existing {
        return existing;
    }

    // Allocation can report a Python error, which re-enters the thread-state
    // error slot. Never invoke foreign/runtime code while holding the RefCell
    // borrow that protects the publication slot.
    let created = create();
    MOLT_THREAD_STATE.with(|slot| {
        let mut slot = slot.borrow_mut();
        let record = slot
            .as_deref_mut()
            .expect("thread-state dictionary publish crossed lifetime preparation");
        debug_assert!(record.state.dict.is_null());
        record.state.dict = created;
        record.state.dict
    })
}

pub(crate) fn replace_thread_state_error(state: Option<OwnedCError>) -> Option<OwnedCError> {
    MOLT_THREAD_STATE.with(|slot| {
        let mut slot = slot.borrow_mut();
        let record = slot
            .as_deref_mut()
            .expect("C error state used before runtime TLS lifetime preparation");
        record.replace_error(state)
    })
}

pub(crate) fn take_thread_state_error() -> Option<OwnedCError> {
    MOLT_THREAD_STATE.with(|slot| {
        slot.borrow_mut()
            .as_deref_mut()
            .and_then(|record| record.replace_error(None))
    })
}

pub(crate) fn thread_state_error_type() -> Option<*mut PyObject> {
    MOLT_THREAD_STATE.with(|slot| {
        slot.borrow()
            .as_deref()
            .and_then(|record| record.current_error.as_ref().map(|error| error.exc_type))
    })
}

fn destroy_current_thread_state(
    panic_boundary: ThreadStatePanicBoundary,
    custody_mode: ThreadStateDropCustodyMode,
    mut cleanup_runtime_tls: impl FnMut() -> bool,
) {
    let drain = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        drain_current_thread_state_managed_edges(custody_mode, &mut cleanup_runtime_tls)
    }));
    let drained_record = match drain {
        Ok(drained_record) => drained_record,
        Err(payload) => match panic_boundary {
            ThreadStatePanicBoundary::Propagate => std::panic::resume_unwind(payload),
            ThreadStatePanicBoundary::AbortProcess => {
                // TLS destructors cannot unwind. A refcount/finalizer panic is
                // an unknown memory-safety condition, so preserve fail-closed
                // semantics instead of continuing with a partially drained
                // ownership graph.
                std::process::abort();
            }
        },
    };
    if !drained_record {
        return;
    }
    retire_empty_current_thread_state();
}

fn retire_empty_current_thread_state() {
    let record = MOLT_THREAD_STATE.with(|slot| {
        let mut slot = slot.borrow_mut();
        let record = slot.as_deref().expect("destroying a missing PyThreadState");
        // Failed validation must leave the exact owner published for runtime
        // quarantine; never drop an invalid owned record under this borrow.
        assert!(
            !record.state.is_attached(),
            "destroying an attached PyThreadState"
        );
        assert!(!record.tearing_down, "destroying a draining PyThreadState");
        assert!(record.state.dict.is_null() && record.current_error.is_none());
        record.native_deallocation.assert_idle();
        slot.take().expect("validated thread state disappeared")
    });
    drop(record);
}

/// Whether this thread's C record holds managed edges (its state dictionary or
/// current error) that the next drain pass destroys.
pub fn current_thread_state_has_managed_edges() -> bool {
    MOLT_THREAD_STATE.with(|slot| {
        slot.borrow()
            .as_deref()
            .is_some_and(|record| !record.state.dict.is_null() || record.current_error.is_some())
    })
}

/// Drain runtime-owned TLS until either it reaches a fixed point or its
/// callbacks publish the CPython thread-state domain that the caller must
/// continue draining. Returning `false` means both domains are absent/quiet;
/// no empty `PyThreadState` is fabricated solely for teardown.
fn drain_runtime_tls_until_thread_state_or_quiescent(
    cleanup_runtime_tls: &mut impl FnMut() -> bool,
) -> bool {
    while existing_current_thread_state().is_none() {
        let runtime_changed = cleanup_runtime_tls();
        if !runtime_changed && existing_current_thread_state().is_none() {
            return false;
        }
    }
    true
}

fn drain_current_thread_state_managed_edges(
    custody_mode: ThreadStateDropCustodyMode,
    cleanup_runtime_tls: &mut impl FnMut() -> bool,
) -> bool {
    // A C record with no managed edges may still own the origin of runtime
    // TLS roots. Acquire custody and drain both domains before retiring it.
    let _custody = match custody_mode {
        ThreadStateDropCustodyMode::Acquire => Some(ThreadStateDropCustody::enter()),
        ThreadStateDropCustodyMode::RuntimeOwner => {
            assert_ne!(
                unsafe { (hooks_or_stubs().gil_check)() },
                0,
                "runtime-owned PyThreadState drain requires GIL custody"
            );
            None
        }
    };
    // Runtime TLS cleanup can itself enter the C API. Give it one custody-held
    // opportunity to publish a record before deciding there is nothing to
    // destroy; do not fabricate an otherwise-missing PyThreadState merely to
    // host an empty drain phase.
    if !drain_runtime_tls_until_thread_state_or_quiescent(cleanup_runtime_tls) {
        return false;
    }
    let _phase = ThreadStateDrainPhase::enter();
    #[cfg(feature = "runtime-test-support")]
    THREAD_STATE_FINALIZER_TEST_PANIC.with(|panic_next| {
        if panic_next.replace(false) {
            panic!("injected thread-state finalizer panic");
        }
    });
    loop {
        // Keep Molt TLS and the CPython error/dict domain inside one
        // quiescence loop. C-edge destruction below may run a finalizer that
        // repopulates Molt TLS; a non-empty pass forces another cleanup before
        // the next C managed-edge pass.
        let runtime_changed = cleanup_runtime_tls()
            | (matches!(custody_mode, ThreadStateDropCustodyMode::Acquire)
                && unsafe { (hooks_or_stubs().thread_state_drop_cleanup)() } != 0);
        let owned = MOLT_THREAD_STATE.with(|slot| {
            let mut slot = slot.borrow_mut();
            let record = slot
                .as_deref_mut()
                .expect("PyThreadState disappeared during managed-edge drain");
            (
                std::mem::replace(&mut record.state.dict, ptr::null_mut()),
                record.replace_error(None),
            )
        });
        let empty = owned.0.is_null() && owned.1.is_none();
        #[cfg(feature = "runtime-test-support")]
        if !empty {
            let hook = THREAD_STATE_DRAIN_REENTRY_TEST_HOOK.lock().unwrap().take();
            if let Some(hook) = hook {
                hook();
            }
        }
        unsafe { crate::api::refcount::Py_XDECREF(owned.0) };
        drop(owned.1);
        if crate::api::errors::raised_error_pending() {
            // A foreign finalizer must not leak an exception out of TLS
            // teardown. The unraisable transaction consumes and reports it;
            // any state created by reporting is picked up by the next pass.
            unsafe { crate::api::errors::PyErr_WriteUnraisable(ptr::null_mut()) };
        }
        if empty && !runtime_changed && !current_thread_state_has_managed_edges() {
            break;
        }
    }
    MOLT_THREAD_STATE.with(|slot| {
        let mut slot = slot.borrow_mut();
        let record = slot
            .as_deref_mut()
            .expect("PyThreadState disappeared after managed-edge drain");
        assert!(record.state.dict.is_null() && record.current_error.is_none());
    });
    true
}

fn create_prepared_current_thread_state(runtime_owner: usize) -> bool {
    RUNTIME_THREAD_STATE_PREPARATION.with(|state| {
        assert!(
            matches!(
                state.get(),
                RuntimeThreadStatePreparation::LifetimeArmed
                    | RuntimeThreadStatePreparation::LifetimeRetired
            ),
            "PyThreadState creation requires an armed runtime TLS lifetime"
        );
    });
    MOLT_THREAD_STATE.with(|slot| {
        let mut slot = slot.borrow_mut();
        if let Some(record) = slot.as_deref() {
            assert_eq!(
                record.runtime_owner, runtime_owner,
                "PyThreadState crossed runtime ownership"
            );
            false
        } else {
            *slot = Some(ThreadStateRecord::new(runtime_owner));
            true
        }
    })
}

#[cfg(feature = "runtime-test-support")]
pub fn inject_thread_state_finalizer_panic_for_test() {
    THREAD_STATE_FINALIZER_TEST_PANIC.with(|panic_next| panic_next.set(true));
}

#[cfg(feature = "runtime-test-support")]
static THREAD_STATE_DRAIN_REENTRY_TEST_HOOK: Mutex<Option<extern "C" fn()>> = Mutex::new(None);

#[cfg(feature = "runtime-test-support")]
pub fn set_thread_state_drain_reentry_test_hook(hook: Option<extern "C" fn()>) {
    *THREAD_STATE_DRAIN_REENTRY_TEST_HOOK.lock().unwrap() = hook;
}

fn ensure_current_thread_state() -> *mut PyThreadState {
    MOLT_THREAD_STATE.with(|slot| {
        let mut slot = slot.borrow_mut();
        let record = slot
            .as_deref_mut()
            .expect("PyThreadState used before runtime TLS lifetime preparation");
        &raw mut record.state
    })
}

/// Borrow only queue bookkeeping; callers must release this borrow before
/// native GC transitions, destructor callbacks, or any runtime reentry.
pub(crate) fn with_native_deallocation_state<R>(
    action: impl FnOnce(&mut crate::api::refcount::NativeDeallocationState) -> R,
) -> R {
    MOLT_THREAD_STATE.with(|slot| {
        let mut slot = slot.borrow_mut();
        let record = slot
            .as_deref_mut()
            .expect("native deallocation requires the current runtime thread state");
        action(&mut record.native_deallocation)
    })
}

fn existing_current_thread_state() -> Option<*mut PyThreadState> {
    MOLT_THREAD_STATE.with(|slot| {
        slot.borrow_mut()
            .as_deref_mut()
            .map(|record| &raw mut record.state)
    })
}

/// Owns the detached CPython thread state used while the runtime is still in
/// its private initialization phase.
///
/// Runtime hook publication and static-type readiness happen before the
/// process-wide Ready pointer may become visible.  Readiness legitimately uses
/// C error APIs, so it needs a real thread-state record even though ordinary
/// execution attachment is not yet admissible.  This guard is the sole bridge
/// for that phase: the TLS lifetime must already be armed, the record is never
/// marked attached, and every owned edge is drained before initialization can
/// publish Ready.
#[must_use = "runtime initialization must retain its CPython thread-state guard through readiness"]
pub struct RuntimeInitializationThreadStateGuard {
    created: bool,
}

impl RuntimeInitializationThreadStateGuard {
    pub fn enter(runtime_owner: usize) -> Self {
        assert!(
            existing_current_thread_state().is_none(),
            "runtime initialization inherited a CPython thread state"
        );
        let created = create_prepared_current_thread_state(runtime_owner);
        assert!(
            created,
            "runtime initialization thread-state publication lost"
        );
        Self { created }
    }
}

impl Drop for RuntimeInitializationThreadStateGuard {
    fn drop(&mut self) {
        if self.created {
            assert!(
                !current_thread_state_attached(),
                "runtime initialization thread state became execution-attached"
            );
            // This private initialization owner precedes ordinary execution.
            // An empty record has no Python edges to finalize, and no runtime
            // TLS domain was admitted by this guard. Retire it through the
            // canonical empty-record checks without requesting unavailable
            // runtime custody. Ordinary thread teardown must still drain both
            // domains, even when its C record is empty.
            if current_thread_state_has_managed_edges() {
                destroy_current_thread_state(
                    ThreadStatePanicBoundary::Propagate,
                    ThreadStateDropCustodyMode::Acquire,
                    || false,
                );
            } else {
                retire_empty_current_thread_state();
            }
            self.created = false;
        }
    }
}

/// Owns the complete CPython thread-state lifecycle for an isolated ABI unit
/// test. Production remains fail-closed: only the real runtime boundary may
/// prepare and publish a production record. Unit tests that exercise C error,
/// context, or state-dict APIs use this transaction so every test starts with
/// an empty record and releases every managed edge before returning its test
/// harness thread.
#[cfg(test)]
#[must_use = "the ABI test thread-state transaction must live for the whole C-API test"]
pub(crate) struct AbiTestThreadStateTransaction;

#[cfg(test)]
#[derive(Clone, Copy, Default)]
struct AbiTestNativeGcState {
    tracked: bool,
    finalized: bool,
    deferred: Option<(usize, bool)>,
}

#[cfg(test)]
thread_local! {
    static ABI_TEST_NATIVE_GC_ACTIVE: Cell<bool> = const { Cell::new(false) };
    static ABI_TEST_NATIVE_GC_NODES: RefCell<HashMap<usize, AbiTestNativeGcState>> =
        RefCell::new(HashMap::new());
}

#[cfg(test)]
fn abi_test_native_gc_active() -> bool {
    ABI_TEST_NATIVE_GC_ACTIVE.with(Cell::get)
}

#[cfg(test)]
unsafe extern "C" fn abi_test_runtime_is_initialized() -> c_int {
    c_int::from(abi_test_native_gc_active())
}

#[cfg(test)]
unsafe extern "C" fn abi_test_native_gc_allocate(addr: usize) -> c_int {
    if addr == 0 || !abi_test_native_gc_active() {
        return -1;
    }
    ABI_TEST_NATIVE_GC_NODES.with(|nodes| {
        nodes.borrow_mut().entry(addr).or_default();
    });
    0
}

#[cfg(test)]
unsafe extern "C" fn abi_test_native_gc_track(addr: usize) -> c_int {
    if !abi_test_native_gc_active() {
        return -1;
    }
    ABI_TEST_NATIVE_GC_NODES.with(|nodes| {
        let mut nodes = nodes.borrow_mut();
        let Some(node) = nodes.get_mut(&addr) else {
            return -1;
        };
        if node.deferred.is_some() {
            return -1;
        }
        node.tracked = true;
        0
    })
}

#[cfg(test)]
unsafe extern "C" fn abi_test_native_gc_untrack(addr: usize) {
    ABI_TEST_NATIVE_GC_NODES.with(|nodes| {
        if let Some(node) = nodes.borrow_mut().get_mut(&addr) {
            node.tracked = false;
        }
    });
}

#[cfg(test)]
unsafe extern "C" fn abi_test_native_gc_deallocate(addr: usize) {
    ABI_TEST_NATIVE_GC_NODES.with(|nodes| {
        if let Some(node) = nodes.borrow_mut().remove(&addr) {
            assert!(node.deferred.is_none(), "freeing a queued native test node");
        }
    });
}

#[cfg(test)]
unsafe extern "C" fn abi_test_native_gc_defer(
    addr: usize,
    next: usize,
    restore_tracking: bool,
) -> c_int {
    ABI_TEST_NATIVE_GC_NODES.with(|nodes| {
        let mut nodes = nodes.borrow_mut();
        let Some(node) = nodes.get_mut(&addr) else {
            return -1;
        };
        if node.deferred.is_some() {
            return -1;
        }
        node.deferred = Some((next, restore_tracking && node.tracked));
        node.tracked = false;
        0
    })
}

#[cfg(test)]
unsafe extern "C" fn abi_test_native_gc_resume(addr: usize) -> usize {
    ABI_TEST_NATIVE_GC_NODES.with(|nodes| {
        let mut nodes = nodes.borrow_mut();
        let node = nodes
            .get_mut(&addr)
            .expect("unknown queued native test node");
        let (next, tracked) = node
            .deferred
            .take()
            .expect("native test node was not queued");
        node.tracked = tracked;
        next
    })
}

#[cfg(test)]
unsafe extern "C" fn abi_test_native_gc_is_tracked(addr: usize) -> c_int {
    ABI_TEST_NATIVE_GC_NODES
        .with(|nodes| c_int::from(nodes.borrow().get(&addr).is_some_and(|node| node.tracked)))
}

#[cfg(test)]
unsafe extern "C" fn abi_test_native_gc_is_finalized(addr: usize) -> c_int {
    ABI_TEST_NATIVE_GC_NODES
        .with(|nodes| c_int::from(nodes.borrow().get(&addr).is_some_and(|node| node.finalized)))
}

#[cfg(test)]
unsafe extern "C" fn abi_test_native_gc_claim_finalizer(addr: usize) -> c_int {
    if !abi_test_native_gc_active() {
        return -1;
    }
    ABI_TEST_NATIVE_GC_NODES.with(|nodes| {
        let mut nodes = nodes.borrow_mut();
        let Some(node) = nodes.get_mut(&addr) else {
            return -1;
        };
        if node.finalized {
            0
        } else {
            node.finalized = true;
            1
        }
    })
}

#[cfg(test)]
unsafe extern "C" fn abi_test_foreign_execution_capture() -> crate::hooks::ForeignExecutionSnapshot
{
    use crate::hooks::{ForeignExecutionDomain, ForeignExecutionSnapshot};
    if !abi_test_native_gc_active() {
        return ForeignExecutionSnapshot::UNAVAILABLE;
    }
    MOLT_THREAD_STATE.with(|slot| {
        let slot = slot.borrow();
        let Some(record) = slot.as_deref() else {
            return ForeignExecutionSnapshot::UNAVAILABLE;
        };
        ForeignExecutionSnapshot {
            domain: ForeignExecutionDomain::StandaloneHost,
            thread_record: std::ptr::from_ref(record) as u64,
            runtime_identity: record.runtime_owner as u64,
            thread_state: std::ptr::from_ref(&record.state) as u64,
            ensure_scope: record.state.id,
            ..ForeignExecutionSnapshot::UNAVAILABLE
        }
    })
}

#[cfg(test)]
unsafe extern "C" fn abi_test_foreign_execution_validate(
    expected: crate::hooks::ForeignExecutionSnapshot,
) -> i32 {
    i32::from(
        expected.domain == crate::hooks::ForeignExecutionDomain::StandaloneHost
            && expected == unsafe { abi_test_foreign_execution_capture() },
    )
}

#[cfg(test)]
fn install_abi_unit_test_native_gc_hooks() {
    static INSTALL: std::sync::Once = std::sync::Once::new();
    INSTALL.call_once(|| {
        let mut hooks = crate::hooks::STUB_HOOKS;
        hooks.runtime_is_initialized = abi_test_runtime_is_initialized;
        // The existing unit transaction owns this exact standalone C record.
        // It cannot issue an AttachedRuntime receipt or outlive its record.
        hooks.foreign_execution_capture = abi_test_foreign_execution_capture;
        hooks.foreign_execution_validate = abi_test_foreign_execution_validate;
        hooks.native_gc_allocate = Some(abi_test_native_gc_allocate);
        hooks.native_gc_track = abi_test_native_gc_track;
        hooks.native_gc_untrack = abi_test_native_gc_untrack;
        hooks.native_gc_deallocate = abi_test_native_gc_deallocate;
        hooks.native_gc_defer = abi_test_native_gc_defer;
        hooks.native_gc_resume = abi_test_native_gc_resume;
        hooks.native_gc_is_tracked = abi_test_native_gc_is_tracked;
        hooks.native_gc_is_finalized = abi_test_native_gc_is_finalized;
        hooks.native_gc_claim_finalizer = abi_test_native_gc_claim_finalizer;
        assert!(unsafe { crate::hooks::try_set_runtime_hooks(hooks) });
    });
}

#[cfg(test)]
impl AbiTestThreadStateTransaction {
    pub(crate) fn new() -> Self {
        assert!(
            existing_current_thread_state().is_none(),
            "ABI unit test inherited a live PyThreadState from another transaction"
        );
        prepare_runtime_thread_state_lifetime();
        arm_runtime_thread_state_lifetime();
        assert!(
            create_prepared_current_thread_state(main_interpreter_token().expose_provenance()),
            "ABI unit-test PyThreadState publication must be exclusive"
        );
        install_abi_unit_test_native_gc_hooks();
        ABI_TEST_NATIVE_GC_ACTIVE.with(|active| {
            assert!(!active.replace(true), "nested ABI unit-test transaction");
        });
        ABI_TEST_NATIVE_GC_NODES.with(|nodes| {
            assert!(
                nodes.borrow().is_empty(),
                "ABI unit test inherited native GC identities"
            );
        });
        crate::bridge::molt_cpython_abi_init();
        Self
    }
}

#[cfg(test)]
impl Drop for AbiTestThreadStateTransaction {
    fn drop(&mut self) {
        if existing_current_thread_state().is_some() {
            destroy_current_thread_state(
                ThreadStatePanicBoundary::Propagate,
                ThreadStateDropCustodyMode::Acquire,
                || false,
            );
        }
        ABI_TEST_NATIVE_GC_ACTIVE.with(|active| {
            assert!(
                active.replace(false),
                "ABI unit-test transaction lost activation"
            );
        });
        ABI_TEST_NATIVE_GC_NODES.with(|nodes| {
            assert!(
                nodes.borrow().is_empty(),
                "ABI unit-test transaction leaked native GC identities"
            );
        });
    }
}

fn current_thread_state_attached() -> bool {
    MOLT_THREAD_STATE.with(|slot| {
        slot.borrow()
            .as_deref()
            .is_some_and(|record| record.state.is_attached())
    })
}

fn set_current_thread_state_attached(attached: bool) {
    MOLT_THREAD_STATE.with(|slot| {
        let mut slot = slot.borrow_mut();
        let record = slot
            .as_deref_mut()
            .expect("changing attachment before runtime TLS lifetime preparation");
        record.state.publish_attachment(attached);
    });
}

/// Establish the CPython thread-state half of the outer compiled-execution
/// boundary. Runtime initialization alone is deliberately insufficient: the
/// compiled main/embedding boundary must hold execution custody and call this
/// after acquiring it.
pub fn attach_runtime_execution_thread(runtime_owner: usize) -> bool {
    assert_ne!(
        runtime_owner, 0,
        "runtime execution attachment requires an owner"
    );
    assert_runtime_initialized("runtime execution attachment");
    assert_ne!(
        unsafe { (hooks_or_stubs().gil_check)() },
        0,
        "runtime execution attachment requires current-thread execution custody"
    );
    RUNTIME_EXECUTION_ATTACHMENT.with(|owned| {
        // Verify even nested attachment: an existing C record must never silently
        // lend its exception/dictionary owners to a different interpreter.
        MOLT_THREAD_STATE.with(|slot| {
            if let Some(record) = slot.borrow().as_deref() {
                assert_eq!(
                    record.runtime_owner, runtime_owner,
                    "PyThreadState crossed runtime ownership"
                );
            }
        });
        if owned.get() || current_thread_state_attached() {
            return false;
        }
        let created = create_prepared_current_thread_state(runtime_owner);
        let _ = ensure_current_thread_state();
        set_current_thread_state_attached(true);
        owned.set(true);
        RUNTIME_EXECUTION_ATTACHMENT_COUNT.fetch_add(1, Ordering::AcqRel);
        created
    })
}

/// Clear only attachment established by [`attach_runtime_execution_thread`].
/// An embedding-owned `PyGILState_Ensure` attachment is never stolen.
pub fn detach_runtime_execution_thread() {
    RUNTIME_EXECUTION_ATTACHMENT.with(|owned| {
        if !owned.replace(false) {
            return;
        }
        GILSTATE_ATTACHMENT.with(|state| {
            assert_eq!(
                state.get().0,
                0,
                "runtime execution detach crossed live PyGILState custody"
            );
        });
        set_current_thread_state_attached(false);
        RUNTIME_EXECUTION_ATTACHMENT_COUNT.fetch_sub(1, Ordering::AcqRel);
    });
}

/// Destroy a detached CPython thread state created by runtime execution.
///
/// Ordinary C-API calls detach execution custody without invoking this: the
/// pending-error indicator and context must survive until the next call on the
/// same native thread. True embedding/worker boundaries invoke this after
/// their final detach so owned state is still released deterministically.
/// The caller retains GIL/execution custody through the complete two-domain
/// drain. Runtime TLS activity forces another pass, including when no initial
/// C record exists; C finalizers may republish runtime TLS in that same drain.
pub fn clear_runtime_execution_thread_state(cleanup_runtime_tls: impl FnMut() -> bool) {
    assert!(
        !runtime_execution_thread_is_attached(),
        "runtime execution thread-state cleanup requires a detached boundary"
    );
    GILSTATE_ATTACHMENT.with(|state| {
        assert_eq!(
            state.get().0,
            0,
            "runtime execution thread-state cleanup crossed live PyGILState custody"
        );
    });
    destroy_current_thread_state(
        ThreadStatePanicBoundary::Propagate,
        ThreadStateDropCustodyMode::RuntimeOwner,
        cleanup_runtime_tls,
    );
}

static RUNTIME_EXECUTION_ATTACHMENT_COUNT: AtomicUsize = AtomicUsize::new(0);
static RETAINED_THREAD_STATE_COUNT: AtomicUsize = AtomicUsize::new(0);

pub fn runtime_execution_attachment_count() -> usize {
    RUNTIME_EXECUTION_ATTACHMENT_COUNT.load(Ordering::Acquire)
}

pub fn runtime_execution_thread_is_attached() -> bool {
    RUNTIME_EXECUTION_ATTACHMENT.with(|owned| owned.get())
}

/// The exact existing record a callback may borrow. Lifetime ownership stays
/// with the dormant runtime boundary or the attached thread-state drain.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BorrowedRuntimeThreadAttachment {
    Absent,
    Current,
    Resumed,
}

pub fn borrow_runtime_execution_thread(runtime_owner: usize) -> BorrowedRuntimeThreadAttachment {
    MOLT_THREAD_STATE.with(|slot| {
        let mut slot = slot.borrow_mut();
        let Some(record) = slot.as_deref_mut() else {
            return BorrowedRuntimeThreadAttachment::Absent;
        };
        assert_eq!(
            record.runtime_owner, runtime_owner,
            "callback crossed runtime ownership"
        );
        if record.state.is_attached() {
            BorrowedRuntimeThreadAttachment::Current
        } else if record.tearing_down || runtime_execution_thread_is_attached() {
            record.state.publish_attachment(true);
            BorrowedRuntimeThreadAttachment::Resumed
        } else {
            BorrowedRuntimeThreadAttachment::Absent
        }
    })
}

pub fn suspend_resumed_runtime_execution_thread() {
    assert!(current_thread_state_attached());
    set_current_thread_state_attached(false);
}

/// Process-wide number of native threads retaining a CPython thread-state
/// record, whether attached or detached.
///
/// A detached record may still own managed exception, context, and dictionary
/// edges. Runtime shutdown therefore treats this count as a lifetime authority,
/// not merely as diagnostics: no `RuntimeState` may be freed while a foreign
/// retained owner remains.
pub fn runtime_retained_thread_state_count() -> usize {
    RETAINED_THREAD_STATE_COUNT.load(Ordering::Acquire)
}

/// Count retained C owner records for one runtime without adding a second
/// ledger. Called at retirement, never on the ordinary attachment hot path.
pub fn runtime_retained_thread_state_count_for(runtime_owner: usize) -> usize {
    assert_ne!(
        runtime_owner, 0,
        "retained-state inquiry requires a runtime owner"
    );
    THREAD_STATE_REGISTRY
        .lock()
        .unwrap()
        .values()
        .filter(|record| record.runtime_owner == runtime_owner)
        .count()
}

pub fn current_thread_has_retained_runtime_state() -> bool {
    existing_current_thread_state().is_some()
}

/// Preserve an existing C owner after its runtime enters terminal failure.
///
/// The caller must identify the failing owner before clearing its runtime TLS
/// binding. No callback is safe after that failure: remove the record from TLS
/// destructor custody while retaining its allocation, managed edges, registry
/// identity and retained-owner count until process exit. A missing record is a
/// no-op; an inaccessible slot or a different owner refuses without mutation.
pub fn retain_current_thread_state_after_runtime_failure(runtime_owner: usize) -> bool {
    MOLT_THREAD_STATE
        .try_with(|slot| {
            let Ok(mut slot) = slot.try_borrow_mut() else {
                return false;
            };
            if slot
                .as_deref()
                .is_some_and(|record| record.runtime_owner != runtime_owner)
            {
                return false;
            }
            if let Some(record) = slot.take() {
                std::mem::forget(record);
            }
            true
        })
        .unwrap_or(false)
}

#[cfg(feature = "runtime-test-support")]
pub fn retained_thread_state_identity_for_test(address: usize) -> Option<(usize, u64)> {
    THREAD_STATE_REGISTRY
        .lock()
        .unwrap()
        .get(&address)
        .map(|record| (record.runtime_owner, record.id))
}

/// Retain the shutdown owner's actual C record through callback-capable
/// projection retirement. Draining its managed edges is distinct from retiring
/// the record: native decrefs still require its deallocation queue afterwards.
/// A failed teardown leaves this record with the existing failed-runtime owner.
#[must_use = "shutdown must finish its C record after the last callback drain"]
pub struct RuntimeShutdownThreadState {
    runtime_owner: usize,
    id: u64,
    owns_attachment: bool,
    _not_send_sync: std::marker::PhantomData<std::rc::Rc<()>>,
}

/// Evidence from a completed two-domain drain, borrowed from its shutdown owner.
/// No general empty-record query can substitute for this phase-specific value:
/// a saved error may be invisible while a drain callback is still on the stack.
pub struct DrainedRuntimeShutdownThreadState<'a> {
    owner: &'a RuntimeShutdownThreadState,
}

impl RuntimeShutdownThreadState {
    pub fn begin(runtime_owner: usize) -> Self {
        // An isolate can fail before ordinary execution, or its last WorkerEnd
        // can already have retired C state. Teardown is a real owner boundary:
        // establish its attached record before any callbacks, never lazily at
        // decref. The lifecycle detaches it before the managed-edge drain.
        assert_runtime_initialized("runtime shutdown C owner");
        assert_ne!(unsafe { (hooks_or_stubs().gil_check)() }, 0);
        let was_attached = runtime_execution_thread_is_attached();
        attach_runtime_execution_thread(runtime_owner);
        let owns_attachment = !was_attached && runtime_execution_thread_is_attached();
        let id = MOLT_THREAD_STATE.with(|slot| slot.borrow().as_deref().unwrap().state.id);
        Self {
            runtime_owner,
            id,
            owns_attachment,
            _not_send_sync: std::marker::PhantomData,
        }
    }

    fn is_empty_current_owner(&self) -> bool {
        MOLT_THREAD_STATE.with(|slot| {
            let slot = slot.borrow();
            let Some(record) = slot.as_deref() else {
                return false;
            };
            if record.runtime_owner != self.runtime_owner
                || record.state.id != self.id
                || record.state.is_attached()
                || record.tearing_down
                || !record.state.dict.is_null()
                || record.current_error.is_some()
            {
                return false;
            }
            record.native_deallocation.assert_idle();
            true
        })
    }

    pub fn drain(
        &mut self,
        mut cleanup_runtime_tls: impl FnMut() -> bool,
    ) -> DrainedRuntimeShutdownThreadState<'_> {
        assert!(!runtime_execution_thread_is_attached());
        GILSTATE_ATTACHMENT.with(|state| {
            assert_eq!(
                state.get().0,
                0,
                "runtime shutdown thread-state cleanup crossed PyGILState custody"
            )
        });
        assert!(drain_current_thread_state_managed_edges(
            ThreadStateDropCustodyMode::RuntimeOwner,
            &mut cleanup_runtime_tls
        ));
        assert!(
            self.is_empty_current_owner(),
            "shutdown drain lost its exact empty C owner"
        );
        DrainedRuntimeShutdownThreadState { owner: self }
    }

    pub fn finish(self) {
        assert!(
            self.is_empty_current_owner(),
            "shutdown C owner refilled after its final drain"
        );
        retire_empty_current_thread_state();
    }
}

impl Drop for RuntimeShutdownThreadState {
    fn drop(&mut self) {
        if !self.owns_attachment || !runtime_execution_thread_is_attached() {
            return;
        }
        // An early teardown refusal still owns its exact record and managed
        // edges. Revoke only this transaction's attachment; its caller retains
        // the record for normal TLS retirement or terminal-runtime quarantine.
        // Never panic while unwinding, steal a caller's PyGILState attachment,
        // or mutate a replaced/borrowed record after reentrant cleanup failed.
        let exact_owner = MOLT_THREAD_STATE
            .try_with(|slot| {
                slot.try_borrow_mut().is_ok_and(|slot| {
                    slot.as_deref().is_some_and(|record| {
                        record.runtime_owner == self.runtime_owner && record.state.id == self.id
                    })
                })
            })
            .unwrap_or(false);
        let no_gilstate_owner = GILSTATE_ATTACHMENT
            .try_with(|state| state.get().0 == 0)
            .unwrap_or(false);
        if exact_owner && no_gilstate_owner {
            detach_runtime_execution_thread();
        }
    }
}

impl DrainedRuntimeShutdownThreadState<'_> {
    /// Projection retirement may exclude only this exact drained record. All
    /// other records remain conservative owners, including saved-error owners
    /// on foreign threads and records belonging to another runtime.
    pub fn permits_projection_retirement(&self, runtime_owner: usize, process_owner: bool) -> bool {
        if runtime_owner != self.owner.runtime_owner || !self.owner.is_empty_current_owner() {
            return false;
        }
        let retained = if process_owner {
            runtime_retained_thread_state_count()
        } else {
            runtime_retained_thread_state_count_for(runtime_owner)
        };
        retained == 1
    }
}

fn clear_current_thread_state_for_runtime_thread_exit() {
    assert!(
        !current_thread_state_attached(),
        "runtime thread exit crossed an attached PyThreadState"
    );
    assert!(
        !runtime_execution_thread_is_attached(),
        "runtime thread exit crossed execution attachment custody"
    );
    GILSTATE_ATTACHMENT.with(|state| {
        assert_eq!(
            state.get().0,
            0,
            "runtime thread exit crossed PyGILState custody"
        );
    });
    destroy_current_thread_state(
        ThreadStatePanicBoundary::AbortProcess,
        ThreadStateDropCustodyMode::Acquire,
        || false,
    );
}

fn registered_thread_state(tstate: *mut PyThreadState, operation: &str) -> ThreadStateRegistration {
    assert!(
        !tstate.is_null(),
        "{operation} requires non-null PyThreadState"
    );
    THREAD_STATE_REGISTRY
        .lock()
        .unwrap()
        .get(&(tstate as usize))
        .copied()
        .unwrap_or_else(|| panic!("{operation} requires a live registered PyThreadState"))
}

/// The thread's frame-chain address borrows the live C registration. Consumers
/// must hold runtime execution custody and revalidate after Python callbacks.
pub fn frame_thread_identity(
    tstate: *mut PyThreadState,
) -> Option<crate::hooks::FrameThreadIdentity> {
    let registry = THREAD_STATE_REGISTRY.lock().unwrap();
    let registration = registry.get(&tstate.addr())?;
    Some(crate::hooks::FrameThreadIdentity {
        runtime: registration.runtime_owner as u64,
        registration: registration.id,
        record: registration.frame_record?,
    })
}

fn assert_current_thread_state(tstate: *mut PyThreadState, operation: &str) {
    let registration = registered_thread_state(tstate, operation);
    assert_eq!(
        registration.owner,
        std::thread::current().id(),
        "{operation} requires a PyThreadState owned by the current thread"
    );
    assert_eq!(
        Some(tstate),
        existing_current_thread_state(),
        "{operation} requires the current thread's active PyThreadState"
    );
}

fn begin_gilstate_attachment() {
    GILSTATE_ATTACHMENT.with(|state| {
        let (depth, initially_attached) = state.get();
        if depth == 0 {
            let was_attached = current_thread_state_attached();
            assert!(
                existing_current_thread_state().is_some(),
                "PyGILState_Ensure requires prepared/armed thread-state lifetime"
            );
            set_current_thread_state_attached(true);
            // The outer RuntimeExecutionGuard is cleanup-owned and retires the
            // prepared record after the final Release. PyGILState itself never
            // fabricates a second lazy-creation authority.
            state.set((1, was_attached));
        } else {
            assert!(
                current_thread_state_attached(),
                "nested PyGILState_Ensure requires the outer attachment"
            );
            state.set((
                depth.checked_add(1).expect("PyGILState nesting overflow"),
                initially_attached,
            ));
        }
    });
}

fn end_gilstate_attachment() {
    GILSTATE_ATTACHMENT.with(|state| {
        let (depth, initially_attached) = state.get();
        assert_ne!(depth, 0, "PyGILState_Release without matching attachment");
        if depth == 1 {
            state.set((0, false));
            if !initially_attached {
                set_current_thread_state_attached(false);
            }
        } else {
            state.set((depth - 1, initially_attached));
        }
    });
}

pub(crate) fn runtime_is_initialized() -> bool {
    unsafe { (hooks_or_stubs().runtime_is_initialized)() != 0 }
}

fn assert_runtime_initialized(operation: &str) {
    assert!(
        runtime_is_initialized(),
        "{operation} requires an initialized runtime"
    );
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyThreadState_Get() -> *mut PyThreadState {
    assert_runtime_initialized("PyThreadState_Get");
    assert_ne!(
        unsafe { (hooks_or_stubs().gil_check)() },
        0,
        "PyThreadState_Get requires attached current-thread GIL custody"
    );
    let tstate = ensure_current_thread_state();
    set_current_thread_state_attached(true);
    tstate
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn Py_IsInitialized() -> c_int {
    c_int::from(runtime_is_initialized())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyGILState_Ensure() -> CGilState {
    assert_runtime_initialized("PyGILState_Ensure");
    let state = unsafe { (hooks_or_stubs().gil_ensure)() };
    if !runtime_is_initialized() {
        // A detached thread may have blocked behind the finalization owner.
        // Revalidate after acquiring the GIL: otherwise it could wake after
        // Shutdown and fabricate a successful attachment to a dead runtime.
        unsafe { (hooks_or_stubs().gil_leave)(state) };
        panic!("PyGILState_Ensure crossed runtime finalization");
    }
    begin_gilstate_attachment();
    state
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyGILState_Release(state: CGilState) {
    assert!(
        state.is_valid(),
        "PyGILState_Release received an invalid state"
    );
    assert!(
        current_thread_state_attached(),
        "PyGILState_Release requires an attached PyThreadState"
    );
    end_gilstate_attachment();
    unsafe { (hooks_or_stubs().gil_leave)(state) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyGILState_Check() -> c_int {
    unsafe { (hooks_or_stubs().gil_check)() }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyMutex_Lock(mutex: *mut PyMutex) {
    use parking_lot::lock_api::RawMutex as _;

    if let Some(mutex) = unsafe { mutex.as_ref() }
        && mutex.raw.try_lock().is_none()
    {
        without_attached_gil(|| {
            let _acquired = mutex.raw.lock();
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyMutex_Unlock(mutex: *mut PyMutex) {
    use parking_lot::lock_api::RawMutex as _;

    if let Some(mutex) = unsafe { mutex.as_ref() } {
        if !mutex.raw.is_locked() {
            unsafe {
                crate::api::memory::Py_FatalError(c"unlocking an unlocked PyMutex".as_ptr());
            }
        }
        // The C lock/unlock pair owns the acquired raw state. The pinned
        // parking mutex's marker carries no state across that ABI.
        unsafe { mutex.raw.unlock(Default::default()) };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyMutex_IsLocked(mutex: *mut PyMutex) -> c_int {
    use parking_lot::lock_api::RawMutex as _;

    c_int::from(unsafe { mutex.as_ref() }.is_some_and(|mutex| mutex.raw.is_locked()))
}

pub(crate) fn without_attached_gil<T>(blocked: impl FnOnce() -> T) -> T {
    struct RestoreThread(*mut PyThreadState);

    impl Drop for RestoreThread {
        fn drop(&mut self) {
            unsafe { PyEval_RestoreThread(self.0) }
        }
    }

    let _restore = if unsafe { _PyThreadState_UncheckedGet() }.is_null() {
        None
    } else {
        Some(RestoreThread(unsafe { PyEval_SaveThread() }))
    };
    blocked()
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _PyThreadState_UncheckedGet() -> *mut PyThreadState {
    if !runtime_is_initialized()
        || unsafe { (hooks_or_stubs().gil_check)() } == 0
        || !current_thread_state_attached()
    {
        return ptr::null_mut();
    }
    existing_current_thread_state().unwrap_or(ptr::null_mut())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyEval_SaveThread() -> *mut PyThreadState {
    let tstate = unsafe { PyThreadState_Get() };
    unsafe { (hooks_or_stubs().gil_release)() };
    set_current_thread_state_attached(false);
    tstate
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyEval_RestoreThread(tstate: *mut PyThreadState) {
    assert_runtime_initialized("PyEval_RestoreThread");
    assert_current_thread_state(tstate, "PyEval_RestoreThread");
    assert!(
        !current_thread_state_attached(),
        "PyEval_RestoreThread requires a detached PyThreadState"
    );
    unsafe { (hooks_or_stubs().gil_restore)() };
    if !runtime_is_initialized() {
        // As with Ensure, Restore can wait behind finalization. Release the
        // reacquired custody before failing closed; never attach to Shutdown.
        unsafe { (hooks_or_stubs().gil_release)() };
        panic!("PyEval_RestoreThread crossed runtime finalization");
    }
    set_current_thread_state_attached(true);
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyInterpreterState_Get() -> *mut PyInterpreterState {
    let _ = unsafe { PyThreadState_Get() };
    main_interpreter_token()
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyInterpreterState_Main() -> *mut PyInterpreterState {
    assert_runtime_initialized("PyInterpreterState_Main");
    main_interpreter_token()
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyThreadState_GetInterpreter(
    tstate: *mut PyThreadState,
) -> *mut PyInterpreterState {
    assert_runtime_initialized("PyThreadState_GetInterpreter");
    let _ = registered_thread_state(tstate, "PyThreadState_GetInterpreter");
    main_interpreter_token()
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyThreadState_GetID(tstate: *mut PyThreadState) -> u64 {
    assert_runtime_initialized("PyThreadState_GetID");
    registered_thread_state(tstate, "PyThreadState_GetID").id
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyInterpreterState_GetID(interp: *mut PyInterpreterState) -> i64 {
    assert_runtime_initialized("PyInterpreterState_GetID");
    assert_eq!(
        interp,
        main_interpreter_token(),
        "PyInterpreterState_GetID requires the canonical interpreter"
    );
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyInterpreterState_GetIDFromThreadState(
    tstate: *mut PyThreadState,
) -> i64 {
    assert_runtime_initialized("PyInterpreterState_GetIDFromThreadState");
    let _ = registered_thread_state(tstate, "PyInterpreterState_GetIDFromThreadState");
    0
}

/// `_Py_NoneStruct` — the canonical CPython data symbol for `None` (genuine
/// CPython headers define `#define Py_None (&_Py_NoneStruct)`). Immortal via the
/// ONE authority and typed `PyNone_Type` so `Py_TYPE(Py_None)` is non-null (was
/// `ob_type = NULL` → null-deref); `bridge::pyobj_to_handle_static` resolves it
/// to the SAME canonical `None` handle as the molt-header `Py_None`, so
/// `_Py_NoneStruct is None` holds across the header boundary (matrix L1 #3/#4).
#[unsafe(no_mangle)]
pub static mut _Py_NoneStruct: PyObject =
    PyObject::static_immortal(&raw mut crate::abi_types::PyNone_Type);

/// `_Py_TrueStruct` — canonical CPython `True`, a real value-carrying
/// `PyLongObject` (CPython v3.12.0 Objects/boolobject.c:
/// `PyObject_HEAD_INIT(&PyBool_Type) { .lv_tag = _PyLong_TRUE_TAG, { 1 } }`), so
/// an extension's inlined `((PyLongObject*)Py_True)->long_value.ob_digit[0]`
/// reads `1` IN BOUNDS instead of OOB past a bare `PyObject` (matrix L1 #5).
/// `_PyLong_TRUE_TAG = TAG_FROM_SIGN_AND_SIZE(1,1) = (1-1)|(1<<3) = 8`
/// (Include/internal/pycore_long.h). Resolves to the canonical `True` handle.
pub use crate::abi_types::_Py_TrueStruct;

/// `_Py_FalseStruct` — canonical CPython `False`, a `PyLongObject` with
/// `_PyLong_FALSE_TAG = TAG_FROM_SIGN_AND_SIZE(0,0) = (1-0)|(0<<3) = 1` and
/// `ob_digit[0] = 0` (CPython v3.12.0 boolobject.c / pycore_long.h).
pub use crate::abi_types::_Py_FalseStruct;

// ─── Comparison constants ─────────────────────────────────────────────────

pub const PY_LT: c_int = 0;
pub const PY_LE: c_int = 1;
pub const PY_EQ: c_int = 2;
pub const PY_NE: c_int = 3;
pub const PY_GT: c_int = 4;
pub const PY_GE: c_int = 5;

/// Exported comparison constants for C extensions.
#[unsafe(no_mangle)]
pub static Py_LT: c_int = 0;
#[unsafe(no_mangle)]
pub static Py_LE: c_int = 1;
#[unsafe(no_mangle)]
pub static Py_EQ: c_int = 2;
#[unsafe(no_mangle)]
pub static Py_NE: c_int = 3;
#[unsafe(no_mangle)]
pub static Py_GT: c_int = 4;
#[unsafe(no_mangle)]
pub static Py_GE: c_int = 5;

// ─── PyObject_Bytes / PyObject_ASCII ──────────────────────────────────────

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyObject_Bytes(o: *mut PyObject) -> *mut PyObject {
    if o.is_null() {
        return unsafe { crate::api::strings::PyBytes_FromString(c"<NULL>".as_ptr()) };
    }
    let Some(observed) = crate::bridge::observe_pyobject(o) else {
        return ptr::null_mut();
    };
    if unsafe { crate::api::strings::PyBytes_CheckExact(o) } != 0 {
        unsafe { crate::api::refcount::Py_INCREF(o) };
        return o;
    }
    if let crate::bridge::ResolvedPyObject::ManagedMolt(value) = observed {
        let result = unsafe { (hooks_or_stubs().object_bytes)(value.bits(), true) };
        return unsafe { GLOBAL_BRIDGE.owned_result_to_pyobj(result) };
    }
    match unsafe { call_optional_special_noargs(o, NameId::DunderBytes) } {
        Err(crate::ErrorIndicatorSet) => return ptr::null_mut(),
        Ok(Some(result)) => {
            if unsafe { crate::api::strings::PyBytes_Check(result) } != 0 {
                return result;
            }
            unsafe {
                crate::slot_result::set_native_slot_result_error(
                    crate::slot_result::SlotResult::Bytes,
                    o,
                    result,
                );
                crate::api::refcount::Py_DECREF(result);
            }
            return ptr::null_mut();
        }
        Ok(None) => {}
    }
    let Some(value) = (unsafe { crate::bridge::RuntimeValue::acquire(o) }) else {
        return ptr::null_mut();
    };
    let result = unsafe { (hooks_or_stubs().object_bytes)(value.bits(), false) };
    unsafe { GLOBAL_BRIDGE.owned_result_to_pyobj(result) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyObject_ASCII(o: *mut PyObject) -> *mut PyObject {
    let repr = unsafe { crate::api::typeobj::PyObject_Repr(o) };
    if repr.is_null() {
        return repr;
    }
    let Some(bytes) = (unsafe { crate::api::strings::unicode_bytes(repr) }) else {
        unsafe {
            crate::api::errors::PyErr_BadArgument();
            crate::api::refcount::Py_XDECREF(repr);
        }
        return ptr::null_mut();
    };
    if bytes.is_ascii() {
        return repr;
    }
    let Some(text) = crate::api::strings::PythonStringBytes::from_bytes(bytes) else {
        unsafe {
            crate::api::errors::PyErr_BadArgument();
            crate::api::refcount::Py_XDECREF(repr);
        }
        return ptr::null_mut();
    };
    let escaped = crate::api::strings::ascii_escape(text);
    unsafe { crate::api::refcount::Py_XDECREF(repr) };
    unsafe { crate::api::strings::unicode_from_python_bytes(&escaped) }
}

#[cfg(test)]
mod thread_state_tests {
    use super::*;
    use std::sync::{Arc, Barrier};

    #[test]
    fn thread_state_identity_is_stable_and_self_linked() {
        let _thread_state = AbiTestThreadStateTransaction::new();
        let first = ensure_current_thread_state();
        let second = ensure_current_thread_state();
        assert_eq!(first, second);
        assert_ne!(registered_thread_state(first, "test thread state").id, 0);
        assert_eq!(unsafe { (*first).exc_info }, unsafe {
            &raw mut (*first).exc_state
        });

        // CPython's C readers see the atomic int state and the separate GIL flag.
        let c_state = unsafe { (&raw const (*first).state).cast::<std::sync::atomic::AtomicI32>() };
        set_current_thread_state_attached(true);
        assert!(current_thread_state_attached());
        assert_eq!(unsafe { (*c_state).load(Ordering::Relaxed) }, 1);
        assert_eq!(unsafe { (*first).holds_gil }, 1);
        set_current_thread_state_attached(false);
        assert!(!current_thread_state_attached());
        assert_eq!(unsafe { (*c_state).load(Ordering::Relaxed) }, 0);
        assert_eq!(unsafe { (*first).holds_gil }, 0);
        assert_eq!(existing_current_thread_state(), Some(first));
    }

    #[test]
    fn unit_host_foreign_receipts_follow_the_exact_record_lifetime() {
        let transaction = AbiTestThreadStateTransaction::new();
        let snapshot = unsafe { abi_test_foreign_execution_capture() };
        assert_eq!(
            snapshot.domain,
            crate::hooks::ForeignExecutionDomain::StandaloneHost
        );
        assert_eq!(snapshot.thread_state, ensure_current_thread_state() as u64);
        assert_eq!(unsafe { abi_test_foreign_execution_validate(snapshot) }, 1);
        let mut changed = snapshot;
        changed.thread_state ^= 8;
        assert_eq!(unsafe { abi_test_foreign_execution_validate(changed) }, 0);
        assert_eq!(
            std::thread::spawn(move || unsafe { abi_test_foreign_execution_validate(snapshot) })
                .join()
                .unwrap(),
            0
        );
        drop(transaction);
        assert_eq!(unsafe { abi_test_foreign_execution_validate(snapshot) }, 0);
        let _next = AbiTestThreadStateTransaction::new();
        assert_ne!(
            unsafe { abi_test_foreign_execution_capture() }.ensure_scope,
            snapshot.ensure_scope
        );
        assert_eq!(unsafe { abi_test_foreign_execution_validate(snapshot) }, 0);
    }

    #[test]
    fn thread_state_identity_and_custody_are_thread_local() {
        let _thread_state = AbiTestThreadStateTransaction::new();
        let local = ensure_current_thread_state();
        let local_id = registered_thread_state(local, "test local thread state").id;
        let release = Arc::new(Barrier::new(2));
        let worker_release = Arc::clone(&release);
        let (tx, rx) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            let _thread_state = AbiTestThreadStateTransaction::new();
            let worker_state = ensure_current_thread_state();
            let worker_id = registered_thread_state(worker_state, "test worker thread state").id;
            tx.send((worker_state as usize, worker_id)).unwrap();
            worker_release.wait();
        });

        let (worker_state, worker_id) = rx.recv().unwrap();
        assert_ne!(worker_state, local as usize);
        assert_ne!(worker_id, local_id);
        assert_eq!(
            registered_thread_state(
                worker_state as *mut PyThreadState,
                "cross-thread metadata tooth"
            )
            .id,
            worker_id,
            "read-only metadata accepts any live registered PyThreadState"
        );
        assert!(
            std::panic::catch_unwind(|| {
                assert_current_thread_state(
                    worker_state as *mut PyThreadState,
                    "cross-thread validation tooth",
                );
            })
            .is_err(),
            "a foreign thread's PyThreadState must never validate locally"
        );
        release.wait();
        worker.join().unwrap();
    }

    #[test]
    fn explicit_thread_state_destruction_releases_every_owned_python_edge() {
        let thread_state = AbiTestThreadStateTransaction::new();
        let mut dict = Box::new(PyObject::new(2, ptr::null_mut()));
        let mut error = Box::new(PyObject::new(4, ptr::null_mut()));
        let dict_ptr = &raw mut *dict;
        let error_ptr = &raw mut *error;

        assert_eq!(thread_state_dict_or_insert_with(|| dict_ptr), dict_ptr);
        assert!(
            replace_thread_state_error(Some(OwnedCError {
                exc_type: error_ptr,
                value: error_ptr,
                traceback: error_ptr,
            }))
            .is_none()
        );

        drop(thread_state);
        assert!(existing_current_thread_state().is_none());
        assert_eq!(
            dict.refcount.get(),
            1,
            "state dict owner must be released once"
        );
        assert_eq!(
            error.refcount.get(),
            1,
            "the exact C error triple must release all three owned edges"
        );
    }

    #[test]
    fn thread_state_drain_quiesces_runtime_cleanup_with_c_managed_edges() {
        let thread_state = AbiTestThreadStateTransaction::new();
        let mut context_value = Box::new(PyObject::new(2, ptr::null_mut()));
        let context_ptr = &raw mut *context_value;
        assert_eq!(
            thread_state_dict_or_insert_with(|| context_ptr),
            context_ptr
        );
        let cleanup_calls = Cell::new(0);

        destroy_current_thread_state(
            ThreadStatePanicBoundary::Propagate,
            ThreadStateDropCustodyMode::Acquire,
            || {
                assert!(
                    current_thread_state_attached(),
                    "runtime TLS cleanup must remain inside the managed drain phase"
                );
                let pass = cleanup_calls.get();
                cleanup_calls.set(pass + 1);
                false
            },
        );

        assert!(existing_current_thread_state().is_none());
        assert_eq!(
            cleanup_calls.get(),
            2,
            "a non-empty C pass must force another runtime TLS cleanup pass"
        );
        assert_eq!(
            context_value.refcount.get(),
            1,
            "the C dictionary edge must be released inside the shared drain"
        );
        drop(thread_state);
    }

    #[test]
    fn runtime_only_thread_state_drain_reaches_fixed_point_without_c_record() {
        assert!(
            existing_current_thread_state().is_none(),
            "runtime-only drain proof inherited a C thread-state record"
        );
        let runtime_edges = Cell::new(1u8);
        let cleanup_calls = Cell::new(0u8);

        let published_c_state = drain_runtime_tls_until_thread_state_or_quiescent(&mut || {
            let pass = cleanup_calls.get();
            cleanup_calls.set(pass + 1);
            if runtime_edges.replace(0) == 0 {
                return false;
            }
            // Model a decref callback from the first detached runtime-TLS edge
            // repopulating a different runtime-TLS cache. The true activity
            // result must force another pass even though no C state exists.
            if pass == 0 {
                runtime_edges.set(1);
            }
            true
        });

        assert!(!published_c_state);
        assert_eq!(
            cleanup_calls.get(),
            3,
            "runtime-only true, true, false activity must reach a real fixed point"
        );
        assert_eq!(runtime_edges.get(), 0);
        assert!(
            existing_current_thread_state().is_none(),
            "runtime-only activity must not fabricate an empty C thread state"
        );
    }

    #[test]
    fn empty_c_record_still_drains_runtime_tls_before_retirement() {
        let thread_state = AbiTestThreadStateTransaction::new();
        let cleanup_calls = Cell::new(0);
        destroy_current_thread_state(
            ThreadStatePanicBoundary::Propagate,
            ThreadStateDropCustodyMode::Acquire,
            || {
                cleanup_calls.set(cleanup_calls.get() + 1);
                false
            },
        );

        // An empty C record does not prove the separate runtime TLS domain is empty.
        // Its first custody-held cleanup can execute a Python finalizer.
        assert_eq!(cleanup_calls.get(), 1);
        assert!(
            existing_current_thread_state().is_none(),
            "an empty ordinary record must still be retired"
        );
        drop(thread_state);
    }
}

#[cfg(test)]
mod item_access_slot_tests {
    //! Gate tests for the item-access protocol (`PyObject_GetItem` /
    //! `PyObject_SetItem`) foreign-slot dispatch. These mirror
    //! `abstract_number::conversion_slot_tests`: a foreign object's own type
    //! slots must be dispatched, and an unresolvable path must record the site
    //! on the silent-failure surface and set an honest exception — never a bare
    //! NULL / -1. They run on `STUB_HOOKS` (no runtime), reading the fake type's
    //! slots directly exactly as production reads a numpy/foreign object's.
    use super::*;
    use crate::abi_types::{PyMappingMethods, PyObject, PySequenceMethods, PyTypeObject};
    use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};

    // Stand-in "looked-up value" the fake slots hand back. Contents irrelevant;
    // tests only check pointer identity.
    static mut FAKE_ITEM_RESULT: PyObject = PyObject::new(1, ptr::null_mut());

    unsafe extern "C" fn fake_mp_subscript(
        _o: *mut PyObject,
        _key: *mut PyObject,
    ) -> *mut PyObject {
        &raw mut FAKE_ITEM_RESULT
    }

    /// (a) A foreign object whose type exposes `mp_subscript` must have
    /// `PyObject_GetItem` dispatch to that slot (the numpy-mapping path the
    /// prior bare-NULL return skipped entirely).
    #[test]
    fn get_item_dispatches_to_foreign_mp_subscript() {
        let _thread_state = AbiTestThreadStateTransaction::new();
        let _ = crate::capi_trace::take_last_silent_failure();
        unsafe { crate::api::errors::PyErr_Clear() };
        let mut mapping: PyMappingMethods = unsafe { std::mem::zeroed() };
        mapping.mp_subscript = Some(fake_mp_subscript);
        let mut ty: PyTypeObject = unsafe { std::mem::zeroed() };
        ty.tp_as_mapping = &raw mut mapping;
        ty.tp_name = c"fake_mapping".as_ptr();
        let mut obj = PyObject::new(1, &raw mut ty);
        let mut key = PyObject::new(1, ptr::null_mut());
        let result = unsafe { PyObject_GetItem(&raw mut obj, &raw mut key) };
        assert_eq!(result, &raw mut FAKE_ITEM_RESULT);
    }

    static SQ_ITEM_INDEX: AtomicI64 = AtomicI64::new(i64::MIN);

    unsafe extern "C" fn fake_sq_item(_o: *mut PyObject, i: Py_ssize_t) -> *mut PyObject {
        SQ_ITEM_INDEX.store(i as i64, Ordering::SeqCst);
        &raw mut FAKE_ITEM_RESULT
    }

    unsafe extern "C" fn fake_sq_length(_o: *mut PyObject) -> Py_ssize_t {
        5
    }

    /// The sequence lane of `PyObject_GetItem`: an index-like key is converted
    /// via `PyNumber_AsSsize_t` and a NEGATIVE index is adjusted by the object's
    /// own `sq_length` before `sq_item` is called (CPython `PySequence_GetItem`).
    /// This proves the disambiguation that a legitimate `-1` index is NOT the
    /// `PyNumber_AsSsize_t` error sentinel.
    #[test]
    fn get_item_sequence_path_adjusts_negative_index_via_sq_length() {
        let _thread_state = AbiTestThreadStateTransaction::new();
        unsafe { crate::api::errors::PyErr_Clear() };
        SQ_ITEM_INDEX.store(i64::MIN, Ordering::SeqCst);
        // A native int `-1` key so `PyIndex_Check`/`PyNumber_AsSsize_t` resolve it.
        let key = unsafe { GLOBAL_BRIDGE.owned_handle_to_pyobj(MoltObject::from_int(-1).bits()) };
        let mut seq: PySequenceMethods = unsafe { std::mem::zeroed() };
        seq.sq_item = Some(fake_sq_item);
        seq.sq_length = Some(fake_sq_length);
        let mut ty: PyTypeObject = unsafe { std::mem::zeroed() };
        ty.tp_as_sequence = &raw mut seq;
        ty.tp_name = c"fake_sequence".as_ptr();
        let mut obj = PyObject::new(1, &raw mut ty);
        let result = unsafe { PyObject_GetItem(&raw mut obj, key) };
        assert_eq!(result, &raw mut FAKE_ITEM_RESULT);
        assert_eq!(
            SQ_ITEM_INDEX.load(Ordering::SeqCst),
            4,
            "negative index -1 must be adjusted to 4 via sq_length()==5"
        );
    }

    /// (b) A foreign object with NO mapping/sequence item slot must never return
    /// a bare NULL: `PyObject_GetItem` records the site on the permanent
    /// silent-failure surface and raises an honest `TypeError`.
    #[test]
    fn get_item_without_slot_is_never_a_silent_null() {
        let _thread_state = AbiTestThreadStateTransaction::new();
        let _ = crate::capi_trace::take_last_silent_failure();
        unsafe { crate::api::errors::PyErr_Clear() };
        let mut ty: PyTypeObject = unsafe { std::mem::zeroed() };
        ty.tp_name = c"opaque".as_ptr();
        // tp_as_mapping and tp_as_sequence left NULL.
        let mut obj = PyObject::new(1, &raw mut ty);
        let mut key = PyObject::new(1, ptr::null_mut());
        let result = unsafe { PyObject_GetItem(&raw mut obj, &raw mut key) };
        assert!(result.is_null());
        let recorded = crate::capi_trace::take_last_silent_failure();
        assert!(
            recorded
                .as_deref()
                .unwrap_or("")
                .contains("PyObject_GetItem"),
            "expected PyObject_GetItem on the silent-failure surface, got {recorded:?}"
        );
        assert!(
            !unsafe { crate::api::errors::PyErr_Occurred() }.is_null(),
            "PyObject_GetItem must leave a pending exception, never a bare NULL"
        );
        unsafe { crate::api::errors::PyErr_Clear() };
    }

    static SET_CALLS: AtomicUsize = AtomicUsize::new(0);

    unsafe extern "C" fn fake_mp_ass_subscript(
        _o: *mut PyObject,
        _key: *mut PyObject,
        _v: *mut PyObject,
    ) -> c_int {
        SET_CALLS.fetch_add(1, Ordering::SeqCst);
        0
    }

    /// (d) `PyObject_SetItem` foreign dispatch analog: a foreign object whose
    /// type exposes `mp_ass_subscript` must dispatch to it (return 0), not the
    /// prior bare -1.
    #[test]
    fn set_item_dispatches_to_foreign_mp_ass_subscript() {
        let _thread_state = AbiTestThreadStateTransaction::new();
        unsafe { crate::api::errors::PyErr_Clear() };
        SET_CALLS.store(0, Ordering::SeqCst);
        let mut mapping: PyMappingMethods = unsafe { std::mem::zeroed() };
        mapping.mp_ass_subscript = Some(fake_mp_ass_subscript);
        let mut ty: PyTypeObject = unsafe { std::mem::zeroed() };
        ty.tp_as_mapping = &raw mut mapping;
        ty.tp_name = c"fake_mapping".as_ptr();
        let mut obj = PyObject::new(1, &raw mut ty);
        let mut key = PyObject::new(1, ptr::null_mut());
        let mut val = PyObject::new(1, ptr::null_mut());
        let rc = unsafe { PyObject_SetItem(&raw mut obj, &raw mut key, &raw mut val) };
        assert_eq!(rc, 0);
        assert_eq!(
            SET_CALLS.load(Ordering::SeqCst),
            1,
            "mp_ass_subscript must be dispatched exactly once"
        );
    }

    /// A foreign object with no item-assignment slot must never return a bare
    /// -1: record + honest `TypeError` (the SetItem analog of (b)).
    #[test]
    fn set_item_without_slot_is_never_a_silent_minus_one() {
        let _thread_state = AbiTestThreadStateTransaction::new();
        let _ = crate::capi_trace::take_last_silent_failure();
        unsafe { crate::api::errors::PyErr_Clear() };
        let mut ty: PyTypeObject = unsafe { std::mem::zeroed() };
        ty.tp_name = c"opaque".as_ptr();
        let mut obj = PyObject::new(1, &raw mut ty);
        let mut key = PyObject::new(1, ptr::null_mut());
        let mut val = PyObject::new(1, ptr::null_mut());
        let rc = unsafe { PyObject_SetItem(&raw mut obj, &raw mut key, &raw mut val) };
        assert_eq!(rc, -1);
        let recorded = crate::capi_trace::take_last_silent_failure();
        assert!(
            recorded
                .as_deref()
                .unwrap_or("")
                .contains("PyObject_SetItem"),
            "expected PyObject_SetItem on the silent-failure surface, got {recorded:?}"
        );
        assert!(
            !unsafe { crate::api::errors::PyErr_Occurred() }.is_null(),
            "PyObject_SetItem must leave a pending exception, never a bare -1"
        );
        unsafe { crate::api::errors::PyErr_Clear() };
    }

    /// The bytes fast path is preserved: `PyObject_Bytes` on a genuine bytes
    /// object returns a NEW reference to it (never a fabricated value). The
    /// non-bytes fabrication-removal is covered in the `test_item_access`
    /// integration binary, where `alloc_str` is wired so the `__bytes__` lookup
    /// reaches the honest TypeError path.
    #[test]
    fn object_bytes_passthrough_preserves_bytes_identity() {
        // A stand-in bytes object: its type IS `PyBytes_Type`, so `PyBytes_Check`
        // succeeds and the fast path returns it with an incremented refcount.
        let mut obj = PyObject::new(1, &raw mut crate::abi_types::PyBytes_Type);
        let result = unsafe { PyObject_Bytes(&raw mut obj) };
        assert_eq!(
            result, &raw mut obj,
            "PyObject_Bytes must return the same bytes object (passthrough)"
        );
        assert_eq!(
            obj.refcount.get(),
            2,
            "passthrough must take a new reference"
        );
    }
}

/// Mask-proof gate for the CPYTHON-ABI-AUDIT lane F3 fixes in this file. Each
/// test asserts a CPython-3.12 semantic that a fix restored; a revert of that fix
/// flips the test red. Foreign-slot tests run on STUB hooks with fake types
/// (bridge miss → the foreign dispatch tier, exactly as a numpy object).
#[cfg(test)]
mod f3_divergence_tests {
    use super::*;
    use crate::abi_types::{
        PyAsyncMethods, PyMappingMethods, PyNumberMethods, PyObject, PySequenceMethods,
        PyTypeObject,
    };
    use std::sync::atomic::{AtomicI64, Ordering};

    static NB_BOOL_RET: AtomicI64 = AtomicI64::new(0);
    unsafe extern "C" fn fake_nb_bool(_o: *mut PyObject) -> c_int {
        NB_BOOL_RET.load(Ordering::SeqCst) as c_int
    }
    unsafe extern "C" fn fake_len_zero(_o: *mut PyObject) -> Py_ssize_t {
        0
    }
    unsafe extern "C" fn fake_len_three(_o: *mut PyObject) -> Py_ssize_t {
        3
    }

    unsafe extern "C" fn fake_am_send(
        _iter: *mut PyObject,
        arg: *mut PyObject,
        result: *mut *mut PyObject,
    ) -> c_int {
        unsafe { *result = Py_NewRef(arg) };
        CIterSendStatus::Next as c_int
    }

    unsafe extern "C" fn invalid_am_send(
        _iter: *mut PyObject,
        _arg: *mut PyObject,
        _result: *mut *mut PyObject,
    ) -> c_int {
        42
    }

    unsafe extern "C" fn fake_stop_iteration(_iter: *mut PyObject) -> *mut PyObject {
        let payload =
            unsafe { GLOBAL_BRIDGE.owned_handle_to_pyobj(MoltObject::from_int(42).bits()) };
        unsafe {
            crate::api::errors::PyErr_SetObject(
                (&raw mut crate::abi_types::PyExc_StopIteration).cast::<PyObject>(),
                payload,
            );
            crate::api::refcount::Py_DECREF(payload);
        }
        ptr::null_mut()
    }

    #[repr(C)]
    struct SendableTestObject {
        ob_base: PyObject,
        method: *mut PyObject,
    }

    unsafe extern "C" fn sendable_getattr(
        object: *mut PyObject,
        _name: *const c_char,
    ) -> *mut PyObject {
        let method = unsafe { (*object.cast::<SendableTestObject>()).method };
        unsafe { Py_NewRef(method) }
    }

    unsafe extern "C" fn send_method_call(
        _callable: *mut PyObject,
        args: *mut PyObject,
        _kwargs: *mut PyObject,
    ) -> *mut PyObject {
        let arg = unsafe { crate::api::sequences::PyTuple_GetItem(args, 0) };
        unsafe { Py_NewRef(arg) }
    }

    #[test]
    fn iter_send_dispatches_am_send_with_exact_result_contract() {
        let _thread_state = AbiTestThreadStateTransaction::new();
        unsafe { crate::api::errors::PyErr_Clear() };
        let mut async_methods: PyAsyncMethods = unsafe { std::mem::zeroed() };
        async_methods.am_send = Some(fake_am_send);
        let mut ty: PyTypeObject = unsafe { std::mem::zeroed() };
        ty.tp_as_async = &raw mut async_methods;
        let mut iter = PyObject::new(1, &raw mut ty);
        let mut arg = PyObject::new(1, ptr::null_mut());
        let mut result = ptr::null_mut();
        assert_eq!(
            unsafe { PyIter_Send(&raw mut iter, &raw mut arg, &raw mut result) },
            1
        );
        assert!(std::ptr::eq(result, &raw mut arg));
        assert_eq!(arg.refcount.get(), 2);
        unsafe { crate::api::refcount::Py_DECREF(result) };
        unsafe { (*ty.tp_as_async).am_send = Some(invalid_am_send) };
        assert_eq!(
            unsafe { PyIter_Send(&raw mut iter, &raw mut arg, &raw mut result) },
            -1
        );
        assert!(result.is_null());
        unsafe {
            assert_ne!(
                crate::api::errors::PyErr_ExceptionMatches(
                    (&raw mut crate::abi_types::PyExc_SystemError).cast::<PyObject>()
                ),
                0,
            );
            crate::api::errors::PyErr_Clear();
        }
    }

    #[test]
    fn iter_send_transfers_stop_iteration_value_and_clears_error() {
        let _thread_state = AbiTestThreadStateTransaction::new();
        crate::bridge::molt_cpython_abi_init();
        unsafe { crate::api::errors::PyErr_Clear() };
        let mut ty: PyTypeObject = unsafe { std::mem::zeroed() };
        ty.tp_iternext = Some(fake_stop_iteration);
        let mut iter = PyObject::new(1, &raw mut ty);
        let mut result = ptr::null_mut();
        assert_eq!(
            unsafe { PyIter_Send(&raw mut iter, &raw mut Py_None, &raw mut result,) },
            0
        );
        assert!(!result.is_null());
        assert_eq!(unsafe { crate::api::numbers::PyLong_AsLong(result) }, 42);
        assert!(unsafe { crate::api::errors::PyErr_Occurred() }.is_null());
        unsafe { crate::api::refcount::Py_DECREF(result) };
    }

    #[test]
    fn iter_send_falls_back_to_send_method_for_non_none_argument() {
        let _thread_state = AbiTestThreadStateTransaction::new();
        crate::bridge::molt_cpython_abi_init();
        unsafe { crate::api::errors::PyErr_Clear() };
        let mut method_type: PyTypeObject = unsafe { std::mem::zeroed() };
        method_type.tp_call = Some(send_method_call);
        let mut method = PyObject::new(1, &raw mut method_type);
        let mut iter_type: PyTypeObject = unsafe { std::mem::zeroed() };
        iter_type.tp_getattr = Some(sendable_getattr);
        let mut iter = SendableTestObject {
            ob_base: PyObject::new(1, &raw mut iter_type),
            method: &raw mut method,
        };
        let mut arg = PyObject::new(1, ptr::null_mut());
        let mut result = ptr::null_mut();
        assert_eq!(
            unsafe {
                PyIter_Send(
                    (&raw mut iter).cast::<PyObject>(),
                    &raw mut arg,
                    &raw mut result,
                )
            },
            1
        );
        assert!(std::ptr::eq(result, &raw mut arg));
        assert_eq!(
            method.refcount.get(),
            1,
            "temporary bound method ref must be released"
        );
        unsafe { crate::api::refcount::Py_DECREF(result) };
    }

    /// `PyObject_IsTrue` must dispatch a foreign object's `nb_bool` (the numpy
    /// `bool(np.array(...))` path) — the prior `None => 1` reported every
    /// bridge-miss object as truthy without ever consulting a slot.
    #[test]
    fn is_true_dispatches_foreign_nb_bool() {
        let _thread_state = AbiTestThreadStateTransaction::new();
        unsafe { crate::api::errors::PyErr_Clear() };
        let mut num: PyNumberMethods = unsafe { std::mem::zeroed() };
        num.nb_bool = Some(fake_nb_bool);
        let mut ty: PyTypeObject = unsafe { std::mem::zeroed() };
        ty.tp_as_number = &raw mut num;
        ty.tp_name = c"fake_bool".as_ptr();
        let mut obj = PyObject::new(1, &raw mut ty);
        NB_BOOL_RET.store(0, Ordering::SeqCst);
        assert_eq!(
            unsafe { PyObject_IsTrue(&raw mut obj) },
            0,
            "nb_bool()==0 must make the object falsy"
        );
        NB_BOOL_RET.store(1, Ordering::SeqCst);
        assert_eq!(
            unsafe { PyObject_IsTrue(&raw mut obj) },
            1,
            "nb_bool()==1 must make the object truthy"
        );
    }

    /// An empty foreign container (`mp_length`/`sq_length` == 0) is FALSY, and a
    /// non-empty one is truthy — CPython's mp_length/sq_length truthiness tier.
    #[test]
    fn is_true_empty_container_is_falsy_via_length_slots() {
        let _thread_state = AbiTestThreadStateTransaction::new();
        unsafe { crate::api::errors::PyErr_Clear() };
        // mp_length == 0 -> falsy.
        let mut mapping: PyMappingMethods = unsafe { std::mem::zeroed() };
        mapping.mp_length = Some(fake_len_zero);
        let mut ty_m: PyTypeObject = unsafe { std::mem::zeroed() };
        ty_m.tp_as_mapping = &raw mut mapping;
        ty_m.tp_name = c"fake_map".as_ptr();
        let mut empty = PyObject::new(1, &raw mut ty_m);
        assert_eq!(
            unsafe { PyObject_IsTrue(&raw mut empty) },
            0,
            "mp_length()==0 must be falsy (bool of an empty container)"
        );
        // sq_length == 3 -> truthy.
        let mut seq: PySequenceMethods = unsafe { std::mem::zeroed() };
        seq.sq_length = Some(fake_len_three);
        let mut ty_s: PyTypeObject = unsafe { std::mem::zeroed() };
        ty_s.tp_as_sequence = &raw mut seq;
        ty_s.tp_name = c"fake_seq".as_ptr();
        let mut full = PyObject::new(1, &raw mut ty_s);
        assert_eq!(
            unsafe { PyObject_IsTrue(&raw mut full) },
            1,
            "sq_length()==3 must be truthy"
        );
    }

    /// An object with no `nb_bool`/`mp_length`/`sq_length` is truthy (CPython
    /// default), never -1.
    #[test]
    fn is_true_no_slots_defaults_truthy() {
        let mut ty: PyTypeObject = unsafe { std::mem::zeroed() };
        ty.tp_name = c"opaque".as_ptr();
        let mut obj = PyObject::new(1, &raw mut ty);
        assert_eq!(unsafe { PyObject_IsTrue(&raw mut obj) }, 1);
    }

    /// `PyObject_Size` foreign path dispatches `sq_length` (the numpy
    /// `len(ndarray)` path) instead of the prior silent -1.
    #[test]
    fn size_dispatches_foreign_sq_length() {
        let _thread_state = AbiTestThreadStateTransaction::new();
        unsafe { crate::api::errors::PyErr_Clear() };
        let mut seq: PySequenceMethods = unsafe { std::mem::zeroed() };
        seq.sq_length = Some(fake_len_three);
        let mut ty: PyTypeObject = unsafe { std::mem::zeroed() };
        ty.tp_as_sequence = &raw mut seq;
        ty.tp_name = c"fake_seq".as_ptr();
        let mut obj = PyObject::new(1, &raw mut ty);
        assert_eq!(unsafe { PyObject_Size(&raw mut obj) }, 3);
    }

    /// A slot-less object's `PyObject_Size` must raise the len() TypeError, never
    /// a bare -1.
    #[test]
    fn size_without_len_slot_raises_typeerror() {
        let _thread_state = AbiTestThreadStateTransaction::new();
        let _ = crate::capi_trace::take_last_silent_failure();
        unsafe { crate::api::errors::PyErr_Clear() };
        let mut ty: PyTypeObject = unsafe { std::mem::zeroed() };
        ty.tp_name = c"opaque".as_ptr();
        let mut obj = PyObject::new(1, &raw mut ty);
        assert_eq!(unsafe { PyObject_Size(&raw mut obj) }, -1);
        assert!(
            !unsafe { crate::api::errors::PyErr_Occurred() }.is_null(),
            "PyObject_Size(-1) must leave a pending exception (has no len())"
        );
        unsafe { crate::api::errors::PyErr_Clear() };
    }

    unsafe extern "C" fn getattro_raises_memory(
        _o: *mut PyObject,
        _name: *mut PyObject,
    ) -> *mut PyObject {
        unsafe {
            crate::api::errors::PyErr_SetString(
                (&raw mut crate::abi_types::PyExc_MemoryError).cast::<crate::abi_types::PyObject>(),
                c"out of memory in __array__".as_ptr(),
            );
        }
        ptr::null_mut()
    }
    unsafe extern "C" fn getattro_raises_attribute(
        _o: *mut PyObject,
        _name: *mut PyObject,
    ) -> *mut PyObject {
        unsafe {
            crate::api::errors::PyErr_SetString(
                (&raw mut crate::abi_types::PyExc_AttributeError)
                    .cast::<crate::abi_types::PyObject>(),
                c"no such attribute".as_ptr(),
            );
        }
        ptr::null_mut()
    }

    /// `PyObject_GetOptionalAttr` must PROPAGATE a non-AttributeError from an
    /// optional-dunder getter (MemoryError from numpy `__array__`) as -1 with the
    /// exception pending — the prior unconditional `PyErr_Clear` swallowed it as
    /// "absent" (silent-wrong-answer on coercion). Load-bearing.
    #[test]
    fn get_optional_attr_propagates_non_attribute_error() {
        let _thread_state = AbiTestThreadStateTransaction::new();
        crate::bridge::molt_cpython_abi_init();
        unsafe { crate::api::errors::PyErr_Clear() };
        let mut ty: PyTypeObject = unsafe { std::mem::zeroed() };
        ty.tp_getattro = Some(getattro_raises_memory);
        ty.tp_name = c"raiser".as_ptr();
        let mut obj = PyObject::new(1, &raw mut ty);
        let mut name = PyObject::new(1, &raw mut crate::abi_types::PyUnicode_Type);
        let mut result: *mut PyObject = ptr::null_mut();
        let rc = unsafe { PyObject_GetOptionalAttr(&raw mut obj, &raw mut name, &raw mut result) };
        assert_eq!(rc, -1, "a MemoryError getter must propagate as -1, not 0");
        assert!(result.is_null());
        assert!(
            !unsafe { crate::api::errors::PyErr_Occurred() }.is_null(),
            "the MemoryError must stay pending, never swallowed as 'absent'"
        );
        assert_ne!(
            unsafe {
                crate::api::errors::PyErr_ExceptionMatches(
                    (&raw mut crate::abi_types::PyExc_MemoryError)
                        .cast::<crate::abi_types::PyObject>(),
                )
            },
            0,
            "the pending exception must still be MemoryError"
        );
        unsafe { crate::api::errors::PyErr_Clear() };
    }

    /// The complement: an `AttributeError` getter means "absent" — cleared, return
    /// 0 (so a genuinely-missing optional dunder is still detected).
    #[test]
    fn get_optional_attr_absent_on_attribute_error() {
        let _thread_state = AbiTestThreadStateTransaction::new();
        crate::bridge::molt_cpython_abi_init();
        unsafe { crate::api::errors::PyErr_Clear() };
        let mut ty: PyTypeObject = unsafe { std::mem::zeroed() };
        ty.tp_getattro = Some(getattro_raises_attribute);
        ty.tp_name = c"raiser".as_ptr();
        let mut obj = PyObject::new(1, &raw mut ty);
        let mut name = PyObject::new(1, &raw mut crate::abi_types::PyUnicode_Type);
        let mut result: *mut PyObject = ptr::null_mut();
        let rc = unsafe { PyObject_GetOptionalAttr(&raw mut obj, &raw mut name, &raw mut result) };
        assert_eq!(rc, 0, "an AttributeError getter means absent (0)");
        assert!(result.is_null());
        assert!(
            unsafe { crate::api::errors::PyErr_Occurred() }.is_null(),
            "the AttributeError must be cleared on the absent path"
        );
    }

    /// `PyObject_ASCII` backslash-escapes non-ASCII code points (the load-bearing
    /// escaping logic) as CPython's `ascii()` does.
    #[test]
    fn ascii_escape_matches_cpython() {
        use crate::api::strings::{PythonStringBytes, ascii_escape};
        assert_eq!(ascii_escape(PythonStringBytes::from_utf8("ABC")), b"ABC");
        assert_eq!(
            ascii_escape(PythonStringBytes::from_utf8("café")),
            b"caf\\xe9"
        );
        assert_eq!(ascii_escape(PythonStringBytes::from_utf8("λ")), b"\\u03bb");
        assert_eq!(
            ascii_escape(PythonStringBytes::from_utf8("\u{1F600}")),
            b"\\U0001f600"
        );
    }

    #[test]
    fn seqiter_rejects_nonsequences_and_protects_the_index_ceiling() {
        let _thread_state = AbiTestThreadStateTransaction::new();
        crate::bridge::molt_cpython_abi_init();
        unsafe { crate::api::errors::PyErr_Clear() };
        assert!(unsafe { PySeqIter_New(ptr::null_mut()) }.is_null());
        assert!(!unsafe { crate::api::errors::PyErr_Occurred() }.is_null());
        unsafe { crate::api::errors::PyErr_Clear() };
        let mut nonsequence = PyObject::new(1, &raw mut PyBaseObject_Type);
        assert!(unsafe { PySeqIter_New(&raw mut nonsequence) }.is_null());
        assert!(!unsafe { crate::api::errors::PyErr_Occurred() }.is_null());
        unsafe { crate::api::errors::PyErr_Clear() };

        let mut iterator = PySeqIterObject {
            ob_base: PyObject::new(1, ptr::null_mut()),
            it_index: Py_ssize_t::MAX,
            it_seq: &raw mut nonsequence,
        };
        assert!(unsafe { molt_seqiter_next(&raw mut iterator.ob_base) }.is_null());
        let overflow = (&raw mut crate::abi_types::PyExc_OverflowError).cast();
        assert_eq!(
            unsafe { crate::api::errors::PyErr_ExceptionMatches(overflow) },
            1
        );
        assert_eq!(iterator.it_index, Py_ssize_t::MAX);
        unsafe { crate::api::errors::PyErr_Clear() };
    }
}
