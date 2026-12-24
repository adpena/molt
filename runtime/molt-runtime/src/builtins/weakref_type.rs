//! Native weak reference and weak proxy constructors and reference descriptors.

use crate::RuntimeName;
use crate::{BuiltinExc, NameId};
use molt_obj_model::MoltObject;

use crate::builtins::attributes::attr_lookup_ptr;
use crate::builtins::classes::builtin_classes;
use crate::builtins::type_ops::type_of_bits;
use crate::call::class_init::alloc_native_instance_for_class;
use crate::{
    TYPE_ID_STRING, TYPE_ID_WEAKREF, alloc_string, dec_ref_bits, exception_pending, inc_ref_bits,
    int_bits_from_i64, obj_from_bits, object_type_id, raise_exception, string_obj_to_owned,
    type_name,
};

fn referent_name(_py: &crate::PyToken<'_>, target_ptr: *mut u8) -> Result<Option<String>, ()> {
    let name_attr = crate::NameId::DunderName.owned_bits(_py).ok_or(())?;
    let name_bits = unsafe { attr_lookup_ptr(_py, target_ptr, name_attr).into_result() };
    dec_ref_bits(_py, name_attr);
    let Some(name_bits) = name_bits? else {
        return Ok(None);
    };
    let name = obj_from_bits(name_bits)
        .as_ptr()
        .filter(|ptr| unsafe { object_type_id(*ptr) == TYPE_ID_STRING })
        .and_then(|_| string_obj_to_owned(obj_from_bits(name_bits)));
    dec_ref_bits(_py, name_bits);
    Ok(name)
}

fn weakref_receiver(_py: &crate::PyToken<'_>, self_bits: u64, method: NameId) -> Option<*mut u8> {
    let self_obj = obj_from_bits(self_bits);
    if let Some(ptr) = self_obj.as_ptr()
        && unsafe { object_type_id(ptr) } == TYPE_ID_WEAKREF
        && !builtin_classes(_py).is_weak_proxy_class(unsafe { crate::object_class_bits(ptr) })
    {
        return Some(ptr);
    }
    let self_type = type_name(_py, self_obj);
    let message = format!(
        "descriptor '{}' requires a 'weakref.ReferenceType' object but received a '{self_type}'",
        method.as_str(),
    );
    raise_exception::<()>(_py, BuiltinExc::TypeError, &message);
    None
}

pub(crate) fn molt_weakref_reference_type_attached_body(_py: &crate::PyToken<'_>) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let bits = builtin_classes(_py).reference_type;
        inc_ref_bits(_py, bits);
        bits
    })
}

pub(crate) extern "C" fn weakref_new_method(__context: u64, args: u64, kwargs: u64) -> u64 {
    let __attached_py = unsafe { crate::PyToken::from_attached_context(__context) };

    crate::with_attached_entry_nopanic!(__attached_py, py, {
        let Some(call) = crate::builtins::native_arguments::NativeArguments::read(
            py,
            NameId::DunderNew.as_str(),
            args,
            kwargs,
        ) else {
            return MoltObject::none().bits();
        };
        let Some((class, _)) = crate::builtins::type_ops::native_constructor_receiver(
            py,
            builtin_classes(py).reference_type,
            call.positional.first().copied(),
            "weakref.ReferenceType",
        ) else {
            return MoltObject::none().bits();
        };
        // weakref.__new__ ignores kwargs; the published __init__ rejects them.
        new_from_positional(py, class, call.values())
    })
}

/// The immutable ReferenceType's __init__ only checks its receiver. A positional
/// call to that exact class can return the owner produced by __new__ directly.
pub(crate) fn new_from_positional(py: &crate::PyToken<'_>, class: u64, values: &[u64]) -> u64 {
    let (target, callback) = match values {
        [target] => (*target, MoltObject::none().bits()),
        [target, callback] => (*target, *callback),
        [] => {
            return raise_exception::<_>(
                py,
                BuiltinExc::TypeError,
                "__new__ expected at least 1 argument, got 0",
            );
        }
        _ => {
            return raise_exception::<_>(
                py,
                BuiltinExc::TypeError,
                &format!("__new__ expected at most 2 arguments, got {}", values.len()),
            );
        }
    };
    molt_weakref_new_attached_body(py, class, target, callback)
}

pub(crate) fn molt_weakref_new_attached_body(
    _py: &crate::PyToken<'_>,
    class_bits: u64,
    target_bits: u64,
    callback_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let builtins = builtin_classes(_py);
        let Some((_, class_ptr)) = crate::builtins::type_ops::native_constructor_receiver(
            _py,
            builtins.reference_type,
            Some(class_bits),
            "weakref.ReferenceType",
        ) else {
            return MoltObject::none().bits();
        };
        new_registered(_py, class_ptr, target_bits, callback_bits)
    })
}

pub(crate) fn molt_weakref_proxy_type_attached_body(py: &crate::PyToken<'_>) -> u64 {
    crate::with_attached_entry_nopanic!(py, py, {
        let class = builtin_classes(py).proxy_type;
        inc_ref_bits(py, class);
        class
    })
}

pub(crate) fn molt_weakref_callable_proxy_type_attached_body(py: &crate::PyToken<'_>) -> u64 {
    crate::with_attached_entry_nopanic!(py, py, {
        let class = builtin_classes(py).callable_proxy_type;
        inc_ref_bits(py, class);
        class
    })
}

pub(crate) fn molt_weakref_proxy_attached_body(
    py: &crate::PyToken<'_>,
    target: u64,
    callback: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(py, py, {
        let classes = builtin_classes(py);
        let class = if crate::builtins::callable::is_callable_impl(py, target) {
            classes.callable_proxy_type
        } else {
            classes.proxy_type
        };
        if exception_pending(py) {
            return MoltObject::none().bits();
        }
        let ptr = obj_from_bits(class)
            .as_ptr()
            .expect("initialized proxy class");
        new_registered(py, ptr, target, callback)
    })
}

/// `PyWeakref_NewRef`.
pub(crate) fn new_reference(py: &crate::PyToken<'_>, target: u64, callback: u64) -> u64 {
    let class = obj_from_bits(builtin_classes(py).reference_type)
        .as_ptr()
        .expect("initialized reference class");
    new_registered(py, class, target, callback)
}

fn new_registered(
    _py: &crate::PyToken<'_>,
    class_ptr: *mut u8,
    target_bits: u64,
    callback_bits: u64,
) -> u64 {
    if obj_from_bits(callback_bits).is_none() {
        let cached = crate::object::weakref::weakref_find_basic(
            _py,
            target_bits,
            MoltObject::from_ptr(class_ptr).bits(),
        );
        if !obj_from_bits(cached).is_none() || exception_pending(_py) {
            return cached;
        }
    }
    let instance_bits = unsafe { alloc_native_instance_for_class(_py, class_ptr) };
    let Some(instance_ptr) = obj_from_bits(instance_bits).as_ptr() else {
        return instance_bits;
    };
    if unsafe { object_type_id(instance_ptr) } != TYPE_ID_WEAKREF {
        dec_ref_bits(_py, instance_bits);
        return raise_exception::<_>(
            _py,
            BuiltinExc::SystemError,
            "weak handle allocation did not produce the WEAKREF heap kind",
        );
    }
    use crate::object::weakref::{WeakRegistration, register_weakref};
    let result = register_weakref(_py, instance_bits, target_bits, callback_bits);
    let replacement = match result {
        Some(WeakRegistration::Inserted) => return instance_bits,
        Some(WeakRegistration::Existing(bits)) => bits,
        None => MoltObject::none().bits(),
        Some(WeakRegistration::AlreadyRegistered) => raise_exception::<_>(
            _py,
            BuiltinExc::SystemError,
            "weakref registration was not unique",
        ),
    };
    dec_ref_bits(_py, instance_bits);
    replacement
}

pub(crate) fn molt_weakref_remove_dead_attached_body(
    py: &crate::PyToken<'_>,
    dict: u64,
    key: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(py, py, {
        let storage = match crate::object::ops::dict_backing_bits(py, dict) {
            Ok(Some(storage)) => storage,
            Ok(None) => {
                return raise_exception::<_>(
                    py,
                    BuiltinExc::TypeError,
                    &format!(
                        "_remove_dead_weakref() argument 1 must be dict, not {}",
                        if obj_from_bits(dict).is_none() {
                            "None".to_owned()
                        } else {
                            crate::object::ops::protocol_type_name(py, dict, 50)
                        }
                    ),
                );
            }
            Err(()) => return MoltObject::none().bits(),
        };
        let ptr = obj_from_bits(storage)
            .as_ptr()
            .expect("validated dict storage");
        unsafe { crate::object::ops::dict_remove_dead_weakref(py, ptr, key) };
        MoltObject::none().bits()
    })
}

/// Invoke the fixed native call slot of an exact ReferenceType with no arguments.
///
/// # Safety
/// `ptr` is the live weak-reference payload of `bits`.
pub(crate) unsafe fn call_exact_no_args(
    py: &crate::PyToken<'_>,
    bits: u64,
    ptr: *mut u8,
) -> Option<u64> {
    (unsafe { crate::object_class_bits(ptr) } == builtin_classes(py).reference_type)
        .then(|| molt_weakref_call_attached_body(py, bits))
}

pub(crate) fn molt_weakref_call_attached_body(_py: &crate::PyToken<'_>, self_bits: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        if weakref_receiver(_py, self_bits, NameId::DunderCall).is_none() {
            return MoltObject::none().bits();
        }
        crate::object::weakref::molt_weakref_get_attached_body(_py, self_bits)
    })
}

pub(crate) fn molt_weakref_init_attached_body(
    _py: &crate::PyToken<'_>,
    self_bits: u64,
    _target_bits: u64,
    _callback_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        if weakref_receiver(_py, self_bits, NameId::DunderInit).is_none() {
            return MoltObject::none().bits();
        }
        MoltObject::none().bits()
    })
}

pub(crate) fn molt_weakref_callback_get_attached_body(
    _py: &crate::PyToken<'_>,
    _descriptor_bits: u64,
    self_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        if weakref_receiver(_py, self_bits, NameId::DunderCallback).is_none() {
            return MoltObject::none().bits();
        }
        crate::object::weakref::weakref_callback_owned(_py, self_bits)
    })
}

pub(crate) fn molt_weakref_eq_attached_body(
    _py: &crate::PyToken<'_>,
    self_bits: u64,
    other_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        weakref_richcompare(_py, self_bits, other_bits, false)
    })
}

pub(crate) fn molt_weakref_ne_attached_body(
    _py: &crate::PyToken<'_>,
    self_bits: u64,
    other_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        weakref_richcompare(_py, self_bits, other_bits, true)
    })
}

fn weakref_richcompare(
    _py: &crate::PyToken<'_>,
    self_bits: u64,
    other_bits: u64,
    is_ne: bool,
) -> u64 {
    let method = if is_ne {
        NameId::DunderNe
    } else {
        NameId::DunderEq
    };
    if weakref_receiver(_py, self_bits, method).is_none() {
        return MoltObject::none().bits();
    }
    let other_is_weakref = obj_from_bits(other_bits)
        .as_ptr()
        .is_some_and(|ptr| unsafe { object_type_id(ptr) } == TYPE_ID_WEAKREF);
    if !other_is_weakref {
        return crate::builtins::methods::not_implemented_bits(_py);
    }
    let left = match crate::object::weakref::weakref_peek_owned(_py, self_bits) {
        Ok(left) => left,
        Err(error) => return error,
    };
    let right = match crate::object::weakref::weakref_peek_owned(_py, other_bits) {
        Ok(right) => right,
        Err(error) => {
            if let Some(left) = left {
                dec_ref_bits(_py, left);
            }
            return error;
        }
    };
    let result = if let (Some(left), Some(right)) = (left, right) {
        let operation = if is_ne {
            molt_scalar::comparison::RichCompareOp::Ne
        } else {
            molt_scalar::comparison::RichCompareOp::Eq
        };
        match crate::object::ops_compare::rich_compare_value(
            _py,
            obj_from_bits(left),
            obj_from_bits(right),
            operation,
        ) {
            crate::object::ops_compare::CompareValueOutcome::Value(bits) => bits,
            crate::object::ops_compare::CompareValueOutcome::Error => MoltObject::none().bits(),
            crate::object::ops_compare::CompareValueOutcome::NotComparable => {
                MoltObject::from_bool(if is_ne { left != right } else { left == right }).bits()
            }
        }
    } else {
        MoltObject::from_bool(if is_ne {
            self_bits != other_bits
        } else {
            self_bits == other_bits
        })
        .bits()
    };
    if let Some(left) = left {
        dec_ref_bits(_py, left);
    }
    if let Some(right) = right {
        dec_ref_bits(_py, right);
    }
    result
}

pub(crate) fn molt_weakref_hash_attached_body(_py: &crate::PyToken<'_>, self_bits: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        if weakref_receiver(_py, self_bits, NameId::DunderHash).is_none() {
            return MoltObject::none().bits();
        }
        let hash = crate::object::weakref::weakref_cached_hash_or_compute(_py, self_bits);
        if hash == -1 {
            MoltObject::none().bits()
        } else {
            int_bits_from_i64(_py, hash)
        }
    })
}

pub(crate) fn molt_weakref_repr_attached_body(_py: &crate::PyToken<'_>, self_bits: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let Some(self_ptr) = weakref_receiver(_py, self_bits, NameId::DunderRepr) else {
            return MoltObject::none().bits();
        };
        let target = match crate::object::weakref::weakref_peek_owned(_py, self_bits) {
            Ok(target) => target,
            Err(error) => return error,
        };
        let text = if let Some(target_bits) = target {
            let target_ptr = obj_from_bits(target_bits)
                .as_ptr()
                .unwrap_or_else(|| std::process::abort());
            let target_type = type_name(_py, obj_from_bits(target_bits));
            let target_class = type_of_bits(_py, target_bits);
            let target_name = if target_class == builtin_classes(_py).type_obj {
                "type".to_string()
            } else {
                target_type.into_owned()
            };
            let mut text = format!(
                "<weakref at 0x{:x}; to '{}' at 0x{:x}>",
                self_ptr as usize, target_name, target_ptr as usize
            );
            let referent = match referent_name(_py, target_ptr) {
                Ok(value) => value,
                Err(()) => {
                    dec_ref_bits(_py, target_bits);
                    return MoltObject::none().bits();
                }
            };
            if let Some(name) = referent {
                text.pop();
                text.push_str(" (");
                text.push_str(&name);
                text.push_str(")>");
            }
            text
        } else {
            format!("<weakref at 0x{:x}; dead>", self_ptr as usize)
        };
        if let Some(target_bits) = target {
            dec_ref_bits(_py, target_bits);
        }
        let ptr = alloc_string(_py, text.as_bytes());
        if ptr.is_null() {
            MoltObject::none().bits()
        } else {
            MoltObject::from_ptr(ptr).bits()
        }
    })
}

include!("../attached_exports_generated/builtins/weakref_type.rs");
