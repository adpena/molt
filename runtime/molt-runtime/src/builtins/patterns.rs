//! CPython's match protocols. A miss returns None without an exception.
//! Results already fetched remain owned across later user callbacks.
use crate::TypeNameForm;
use crate::builtins::type_names::{class_type_name, object_type_name};
use crate::builtins::{
    attr::lookup_attribute, attributes::get_attr_name, exceptions::ExceptionValue,
    type_ops::isinstance_runtime,
};
use crate::object::{
    class_storage::class_pattern_flags,
    ops_set::{SetContainsPolicy, set_contains},
    seq_access::{PinnedTuple, pin_tuple},
};
use crate::{
    AttributeLookup, BuiltinExc, NameId, PyToken, RuntimeName, builtin_classes, exception_pending,
    obj_from_bits, raise_exception, type_of_bits,
};
use molt_cpython_abi::abi_types::{
    _Py_TPFLAGS_MATCH_SELF, Py_TPFLAGS_MAPPING, Py_TPFLAGS_SEQUENCE,
};
use molt_obj_model::MoltObject;

fn none() -> u64 {
    MoltObject::none().bits()
}

fn collection(py: &PyToken<'_>, subject: u64, flag: std::os::raw::c_ulong) -> u64 {
    let matches = obj_from_bits(type_of_bits(py, subject))
        .as_ptr()
        .is_some_and(|class| unsafe { class_pattern_flags(class) & flag != 0 });
    MoltObject::from_bool(matches).bits()
}
pub(crate) fn molt_match_sequence_attached_body(_py: &PyToken<'_>, subject: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, { collection(py, subject, Py_TPFLAGS_SEQUENCE) })
}
pub(crate) fn molt_match_mapping_attached_body(_py: &PyToken<'_>, subject: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, { collection(py, subject, Py_TPFLAGS_MAPPING) })
}

fn tuple<'a, 'py>(py: &'a PyToken<'py>, bits: u64) -> Option<PinnedTuple<'a, 'py>> {
    unsafe { pin_tuple(py, obj_from_bits(bits).as_ptr()?) }
}

fn values_tuple(py: &PyToken<'_>, values: &[ExceptionValue<'_, '_>]) -> u64 {
    let bits: Vec<_> = values.iter().map(ExceptionValue::bits).collect();
    let ptr = crate::alloc_tuple(py, &bits);
    if ptr.is_null() {
        none()
    } else {
        MoltObject::from_ptr(ptr).bits()
    }
}

fn unique(py: &PyToken<'_>, seen: u64, key: u64, attribute_of: Option<u64>) -> bool {
    match set_contains(py, seen, key, SetContainsPolicy::ExactKey) {
        Err(()) => false,
        Ok(false) => {
            let _ = crate::molt_set_add_attached_body(py, seen, key);
            !exception_pending(py)
        }
        Ok(true) => {
            let repr = ExceptionValue::adopt(py, crate::molt_repr_from_obj_attached_body(py, key));
            if !exception_pending(py)
                && let Some(name) = crate::string_obj_to_owned(obj_from_bits(repr.bits()))
            {
                if let Some(class) = attribute_of {
                    raise_exception::<()>(
                        py,
                        BuiltinExc::TypeError,
                        &format!(
                            "{}() got multiple sub-patterns for attribute {name}",
                            class_type_name(py, TypeNameForm::TpName, class)
                        ),
                    );
                } else {
                    raise_exception::<()>(
                        py,
                        BuiltinExc::ValueError,
                        &format!("mapping pattern checks duplicate key ({name})"),
                    );
                }
            }
            false
        }
    }
}

pub(crate) fn molt_match_keys_attached_body(_py: &PyToken<'_>, subject: u64, keys: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        let Some(keys) = tuple(py, keys) else {
            return none();
        };
        if keys.is_empty() {
            return values_tuple(py, &[]);
        }
        let Ok(get) = get_attr_name(py, subject, NameId::Get.bits(py)) else {
            return none();
        };
        let get = ExceptionValue::adopt(py, get);
        let seen = ExceptionValue::adopt(py, crate::molt_set_new_attached_body(py, 0));
        if exception_pending(py) {
            return none();
        }
        // The mapping can retain the default. Each match needs a fresh identity.
        let missing = ExceptionValue::adopt(py, crate::molt_object_new_attached_body(py));
        if exception_pending(py) {
            return none();
        }
        let mut values = Vec::with_capacity(keys.len());
        for &key in keys.iter() {
            if !unique(py, seen.bits(), key, None) {
                return none();
            }
            let result = ExceptionValue::adopt(py, unsafe {
                crate::call_callable2(py, get.bits(), key, missing.bits())
            });
            if exception_pending(py) || result.bits() == missing.bits() {
                return none();
            }
            values.push(result);
        }
        values_tuple(py, &values)
    })
}

pub(crate) fn molt_match_class_attached_body(
    _py: &PyToken<'_>,
    subject: u64,
    class: u64,
    positional: u64,
    names: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        let Some(ptr) = obj_from_bits(class)
            .as_ptr()
            .filter(|&p| unsafe { crate::object_type_id(p) == crate::TYPE_ID_TYPE })
        else {
            return raise_exception::<_>(
                py,
                BuiltinExc::TypeError,
                "class pattern must refer to a class",
            );
        };
        if isinstance_runtime(py, subject, class) != Some(true) {
            return none();
        }
        let Some(names) = tuple(py, names) else {
            return none();
        };
        let Some(count) =
            crate::to_i64(obj_from_bits(positional)).and_then(|n| usize::try_from(n).ok())
        else {
            return none();
        };
        let seen = (count > 0 && count + names.len() > 1)
            .then(|| ExceptionValue::adopt(py, crate::molt_set_new_attached_body(py, 0)));
        if exception_pending(py) {
            return none();
        }
        let mut values = Vec::with_capacity(count + names.len());
        let read = |name| {
            if let Some(seen) = &seen
                && !unique(py, seen.bits(), name, Some(class))
            {
                return None;
            }
            match lookup_attribute(py, subject, name) {
                AttributeLookup::Found(bits) => Some(ExceptionValue::adopt(py, bits)),
                AttributeLookup::Error | AttributeLookup::Missing => None,
            }
        };
        if count > 0 {
            let args = match lookup_attribute(py, class, NameId::DunderMatchArgs.bits(py)) {
                AttributeLookup::Error => return none(),
                AttributeLookup::Missing => None,
                AttributeLookup::Found(bits) => {
                    let args = ExceptionValue::adopt(py, bits);
                    if type_of_bits(py, bits) != builtin_classes(py).tuple {
                        return raise_exception::<_>(
                            py,
                            BuiltinExc::TypeError,
                            &format!(
                                "{}.__match_args__ must be a tuple (got {})",
                                class_type_name(py, TypeNameForm::TpName, class),
                                object_type_name(py, TypeNameForm::TpName, bits)
                            ),
                        );
                    }
                    Some(args)
                }
            };
            let items = args.as_ref().and_then(|value| tuple(py, value.bits()));
            if args.is_some() && items.is_none() {
                return none();
            }
            let allowed = items.as_ref().map_or_else(
                || usize::from(unsafe { class_pattern_flags(ptr) & _Py_TPFLAGS_MATCH_SELF != 0 }),
                |v| v.len(),
            );
            if count > allowed {
                let plural = if allowed == 1 { "" } else { "s" };
                return raise_exception::<_>(
                    py,
                    BuiltinExc::TypeError,
                    &format!(
                        "{}() accepts {allowed} positional sub-pattern{plural} ({count} given)",
                        class_type_name(py, TypeNameForm::TpName, class)
                    ),
                );
            }
            if let Some(items) = items {
                for &name in &items[..count] {
                    if type_of_bits(py, name) != builtin_classes(py).str {
                        return raise_exception::<_>(
                            py,
                            BuiltinExc::TypeError,
                            &format!(
                                "__match_args__ elements must be strings (got {})",
                                object_type_name(py, TypeNameForm::TpName, name)
                            ),
                        );
                    }
                    let Some(value) = read(name) else {
                        return none();
                    };
                    values.push(value);
                }
            } else {
                values.push(ExceptionValue::pin(py, subject));
            }
        }
        for &name in names.iter() {
            let Some(value) = read(name) else {
                return none();
            };
            values.push(value);
        }
        values_tuple(py, &values)
    })
}

include!("../attached_exports_generated/builtins/patterns.rs");
