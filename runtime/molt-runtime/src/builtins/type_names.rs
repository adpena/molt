//! The name of a type in a message.
//!
//! Every message that names a type calls one of these two functions with the
//! form that CPython uses there. [`TypeNameForm`] owns the length, the module
//! and the `None` rule of each form.

use crate::{PyToken, TYPE_ID_FOREIGN, obj_from_bits, object_type_id, type_of_bits};
use molt_cpython_abi::{abi_types::PyObject, api::typeobj};
use molt_obj_model::TypeNameForm;

/// The name of the type of `object`.
pub(crate) fn object_type_name(py: &PyToken<'_>, form: TypeNameForm, object: u64) -> String {
    let value = obj_from_bits(object);
    if form.spells_none() && value.is_none() {
        return "None".to_owned();
    }
    // A foreign object's native type names itself.
    if let Some(native) = foreign_object(object) {
        return unsafe { typeobj::object_type_name(native, form) };
    }
    class_type_name(py, form, type_of_bits(py, object))
}

/// The name of the type `class`.
pub(crate) fn class_type_name(py: &PyToken<'_>, form: TypeNameForm, class: u64) -> String {
    if let Some(native) = foreign_object(class)
        && unsafe { typeobj::PyType_Check(native) } != 0
    {
        return unsafe { typeobj::type_name(native.cast(), form) };
    }
    if form == TypeNameForm::FullName {
        let name = super::classes::class_fully_qualified_name(py, class);
        return String::from_utf8_lossy(&name).into_owned();
    }
    typeobj::c_type_name(&super::classes::class_tp_name(py, class), form)
}

/// `form` before CPython 3.`minor`, `%T` from it.
pub(crate) fn full_name_from(py: &PyToken<'_>, minor: i64, form: TypeNameForm) -> TypeNameForm {
    form.or_full_name(crate::object::ops_sys::runtime_target_at_least(
        py, 3, minor,
    ))
}

/// The native object behind a foreign handle.
pub(super) fn foreign_object(bits: u64) -> Option<*mut PyObject> {
    let ptr = obj_from_bits(bits).as_ptr()?;
    (unsafe { object_type_id(ptr) } == TYPE_ID_FOREIGN).then(|| {
        std::ptr::with_exposed_provenance_mut(unsafe {
            crate::object::foreign::foreign_ptr_from_obj(ptr)
        })
    })
}
