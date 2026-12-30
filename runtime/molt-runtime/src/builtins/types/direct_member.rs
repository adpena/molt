//! Which function a member of an import class runs, without the attribute read
//! (`docs/design/foundation/import_native_default_finders.md`, 15.6).
//!
//! The runtime makes the finder and loader classes, and a program may replace
//! any member of them. Each question reads the class again, so a replaced
//! member takes the normal call.

use super::*;

fn none_bits() -> u64 {
    MoltObject::none().bits()
}

pub(super) fn is_function(bits: u64) -> bool {
    obj_from_bits(bits)
        .as_ptr()
        .is_some_and(|ptr| unsafe { object_type_id(ptr) } == crate::TYPE_ID_FUNCTION)
}

fn defined(py: &PyToken<'_>, class: u64, name: crate::NameId) -> Result<Option<u64>, u64> {
    let key = name.bits(py);
    if key == 0 {
        return Err(none_bits());
    }
    let Some(class) = obj_from_bits(class).as_ptr() else {
        return Ok(None);
    };
    unsafe { crate::builtins::attr::class_attr_lookup_raw_mro(py, class, key) }
        .map_err(|()| none_bits())
}

fn runs(function: u64, body: u64) -> bool {
    unsafe { crate::call::type_policy::callable_matches_runtime_symbol(Some(function), body) }
}

/// Whether `object` is a direct instance of the runtime class `class`, and the
/// class has the attribute protocol of `object`.
pub(super) fn is_plain_instance(py: &PyToken<'_>, object: u64, class: u64) -> Result<bool, u64> {
    if class == 0 || type_of_bits(py, object) != class {
        return Ok(false);
    }
    match obj_from_bits(class).as_ptr() {
        Some(class) => {
            crate::builtins::attributes::reads_as_object(py, class).map_err(|()| none_bits())
        }
        None => Ok(false),
    }
}

/// The function that `object.name()` runs on `object`, a plain instance of
/// `class` (borrowed). None when only an attribute read can tell.
pub(super) fn plain_method(
    py: &PyToken<'_>,
    object: u64,
    class: u64,
    name: crate::NameId,
) -> Result<Option<u64>, u64> {
    let key = name.bits(py);
    if key == 0 {
        return Err(none_bits());
    }
    let own = obj_from_bits(object)
        .as_ptr()
        .map(|ptr| unsafe { crate::object::instance_dict_bits(ptr) })
        .filter(|&dict| dict != 0)
        .and_then(|dict| obj_from_bits(dict).as_ptr());
    if let Some(dict) = own
        && unsafe { dict_get_in_place(py, dict, key) }
            .map_err(|_| none_bits())?
            .is_some()
    {
        return Ok(None);
    }
    Ok(defined(py, class, name)?.filter(|&bits| is_function(bits)))
}

/// Whether `object.name()` runs the native `body`, for a direct instance of
/// `class`.
pub(crate) fn instance_runs(
    py: &PyToken<'_>,
    object: u64,
    class: u64,
    name: crate::NameId,
    body: u64,
) -> Result<bool, u64> {
    Ok(is_plain_instance(py, object, class)?
        && plain_method(py, object, class, name)?.is_some_and(|function| runs(function, body)))
}

/// Whether `class.name()` runs the native `body`, a class or static method. The
/// attribute protocol of `type` decides, so another metaclass takes the normal
/// call.
pub(crate) fn class_runs(
    py: &PyToken<'_>,
    class: u64,
    name: crate::NameId,
    body: u64,
) -> Result<bool, u64> {
    if type_of_bits(py, class) != builtin_classes(py).type_obj {
        return Ok(false);
    }
    let Some(method) = defined(py, class, name)?.and_then(|bits| obj_from_bits(bits).as_ptr())
    else {
        return Ok(false);
    };
    let function = match unsafe { object_type_id(method) } {
        crate::TYPE_ID_CLASSMETHOD => unsafe { crate::classmethod_func_bits(method) },
        crate::TYPE_ID_STATICMETHOD => unsafe { crate::staticmethod_func_bits(method) },
        _ => return Ok(false),
    };
    Ok(runs(function, body))
}
