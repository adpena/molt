//! Canonical `importlib.machinery.ModuleSpec` class.
//!
//! One runtime-owned class serves the Python facade, runtime importlib
//! consumers and extension initialization. Runtime construction runs the
//! same initializer as `ModuleSpec.__init__` without importing
//! `importlib.machinery`, so static initializers and direct dynamic loaders
//! need no application bootstrap. The class is an ordinary mutable,
//! subclassable heap type cached in the `types` runtime state; shutdown
//! releases it with the other mutable runtime classes.

use super::pinned_members::{NativeBody, positional, publish_pinned_members};
use super::*;
use crate::RuntimeName;
use crate::intrinsics::generated::IntrinsicDefaultValue;
use crate::intrinsics::public_objects_generated::{PublicObjectId, PublicSignatureSpec};

/// Return the borrowed canonical class, or zero with an exception pending.
fn module_spec_class(py: &PyToken<'_>) -> u64 {
    let state = types_state(py);
    init_cached_runtime_class_configured(
        py,
        &state.module_spec_class,
        crate::NameId::ModuleSpec.as_str(),
        RuntimeClassLayout::PYTHON_HEAP_DICT,
        |_, dict_ptr| configure_module_spec_class(py, dict_ptr),
    )
}

/// Construct one owned spec as `ModuleSpec(name, loader, origin, is_package)`
/// does. The canonical initializer runs directly; neither the facade module
/// nor a replaced `ModuleSpec.__init__` is consulted. Returns `None` with an
/// exception pending on failure.
pub(crate) fn alloc_module_spec(
    py: &PyToken<'_>,
    name_bits: u64,
    loader_bits: u64,
    origin_bits: u64,
    is_package_bits: u64,
) -> Option<u64> {
    if exception_pending(py) {
        return None;
    }
    let class_bits = module_spec_class(py);
    if class_bits == 0 {
        return None;
    }
    let class_ptr = obj_from_bits(class_bits).as_ptr()?;
    let spec_bits = unsafe { alloc_instance_for_class(py, class_ptr) };
    if exception_pending(py) || obj_from_bits(spec_bits).as_ptr().is_none() {
        dec_ref_bits(py, spec_bits);
        return None;
    }
    if !initialize_module_spec(
        py,
        spec_bits,
        name_bits,
        loader_bits,
        origin_bits,
        MoltObject::none().bits(),
        is_package_bits,
    ) {
        dec_ref_bits(py, spec_bits);
        return None;
    }
    Some(spec_bits)
}

/// The owned spec of a built-in module, as `BuiltinImporter.find_spec` makes
/// it: no location, and the class itself as the loader.
pub(crate) fn builtin_module_spec(py: &PyToken<'_>, name_bits: u64) -> Option<u64> {
    let origin = alloc_string(py, b"built-in");
    if origin.is_null() {
        return None;
    }
    let origin = MoltObject::from_ptr(origin).bits();
    let spec = alloc_module_spec(
        py,
        name_bits,
        super::compiled_loader_builtin_class(py),
        origin,
        MoltObject::from_bool(false).bits(),
    );
    dec_ref_bits(py, origin);
    spec
}

fn configure_module_spec_class(py: &PyToken<'_>, dict_ptr: *mut u8) -> bool {
    let module_ptr = alloc_string(py, b"_frozen_importlib");
    if module_ptr.is_null() {
        return false;
    }
    let module_bits = MoltObject::from_ptr(module_ptr).bits();
    let published = set_class_method(py, dict_ptr, crate::NameId::DunderModule, module_bits);
    dec_ref_bits(py, module_bits);
    if !published {
        return false;
    }
    // The pinned class body defines `__eq__` and no `__hash__`.
    if !set_class_method(
        py,
        dict_ptr,
        crate::NameId::DunderHash,
        MoltObject::none().bits(),
    ) {
        return false;
    }
    const SELF: PublicSignatureSpec = positional(&[b"self"]);
    const SET_CACHED: PublicSignatureSpec = positional(&[b"self", b"cached"]);
    const SET_LOCATION: PublicSignatureSpec = positional(&[b"self", b"value"]);
    // `__init__(self, name, loader, *, origin=None, loader_state=None,
    // is_package=None)`.
    const INIT: PublicSignatureSpec = PublicSignatureSpec {
        arity: 6,
        positional: &[b"self", b"name", b"loader"],
        kwonly: &["origin", "loader_state", "is_package"],
        kwdefaults: &[
            IntrinsicDefaultValue::None,
            IntrinsicDefaultValue::None,
            IntrinsicDefaultValue::None,
        ],
        ..positional(&[])
    };
    let property = |name, getter, setter, signature| NativeBody {
        setter: Some((setter, signature)),
        ..NativeBody::new(name, getter, SELF)
    };
    publish_pinned_members(
        py,
        PublicObjectId::ImportlibModuleSpecType,
        dict_ptr,
        &[
            NativeBody::new(
                crate::NameId::DunderInit,
                fn_ref!(molt_importlib_module_spec_init),
                INIT,
            ),
            NativeBody::new(
                crate::NameId::DunderRepr,
                fn_ref!(molt_importlib_module_spec_repr),
                SELF,
            ),
            NativeBody::new(
                crate::NameId::DunderEq,
                fn_ref!(molt_importlib_module_spec_eq),
                positional(&[b"self", b"other"]),
            ),
            NativeBody::new(
                crate::NameId::Parent,
                fn_ref!(molt_importlib_module_spec_parent),
                SELF,
            ),
            property(
                crate::NameId::Cached,
                fn_ref!(molt_importlib_module_spec_cached_get),
                fn_ref!(molt_importlib_module_spec_cached_set),
                SET_CACHED,
            ),
            property(
                crate::NameId::HasLocation,
                fn_ref!(molt_importlib_module_spec_has_location_get),
                fn_ref!(molt_importlib_module_spec_has_location_set),
                SET_LOCATION,
            ),
        ],
    )
}

fn exact_str_ptr(py: &PyToken<'_>, bits: u64) -> Option<*mut u8> {
    obj_from_bits(bits).as_ptr().filter(|&ptr| {
        (unsafe { object_type_id(ptr) }) == TYPE_ID_STRING
            && type_of_bits(py, bits) == builtin_classes(py).str
    })
}

/// `self.<name> = value` through the full attribute protocol.
fn set_spec_attr(py: &PyToken<'_>, spec_bits: u64, name: crate::NameId, value_bits: u64) -> bool {
    let Some(name_bits) = name.owned_bits(py) else {
        return false;
    };
    let _ = crate::molt_set_attr_name_attached_body(py, spec_bits, name_bits, value_bits);
    dec_ref_bits(py, name_bits);
    !exception_pending(py)
}

/// Owned `obj.<name>` through the full attribute protocol.
fn get_spec_attr(py: &PyToken<'_>, obj_bits: u64, name: crate::NameId) -> Option<u64> {
    let name_bits = name.owned_bits(py)?;
    let value_bits = crate::molt_get_attr_name_attached_body(py, obj_bits, name_bits);
    dec_ref_bits(py, name_bits);
    if exception_pending(py) {
        dec_ref_bits(py, value_bits);
        return None;
    }
    Some(value_bits)
}

/// The one initializer shared by `ModuleSpec.__init__` and runtime
/// construction, in the pinned statement order.
fn initialize_module_spec(
    py: &PyToken<'_>,
    spec_bits: u64,
    name_bits: u64,
    loader_bits: u64,
    origin_bits: u64,
    loader_state_bits: u64,
    is_package_bits: u64,
) -> bool {
    if exception_pending(py) {
        return false;
    }
    let none = MoltObject::none().bits();
    for (name, value) in [
        (crate::NameId::Name, name_bits),
        (crate::NameId::Loader, loader_bits),
        (crate::NameId::Origin, origin_bits),
        (crate::NameId::LoaderState, loader_state_bits),
    ] {
        if !set_spec_attr(py, spec_bits, name, value) {
            return false;
        }
    }
    let is_package = is_truthy(py, obj_from_bits(is_package_bits));
    if exception_pending(py) {
        return false;
    }
    let locations_bits = if is_package {
        let list_ptr = alloc_list(py, &[]);
        if list_ptr.is_null() {
            return false;
        }
        MoltObject::from_ptr(list_ptr).bits()
    } else {
        none
    };
    let located = set_spec_attr(
        py,
        spec_bits,
        crate::NameId::SubmoduleSearchLocations,
        locations_bits,
    );
    dec_ref_bits(py, locations_bits);
    if !located {
        return false;
    }
    let submodules = alloc_list(py, &[]);
    if submodules.is_null() {
        return false;
    }
    let submodules = MoltObject::from_ptr(submodules).bits();
    let stored = set_spec_attr(
        py,
        spec_bits,
        crate::NameId::PrivateUninitializedSubmodules,
        submodules,
    );
    dec_ref_bits(py, submodules);
    // ModuleSpec's origin is descriptive. File factories separately admit
    // has_location from their actual file provenance, as CPython _set_fileattr.
    let has_location = MoltObject::from_bool(false).bits();
    stored
        && set_spec_attr(
            py,
            spec_bits,
            crate::NameId::PrivateSetFileattr,
            has_location,
        )
        && set_spec_attr(py, spec_bits, crate::NameId::PrivateCached, none)
}

/// The suffix list `name` of `_frozen_importlib_external` (owned). A program
/// can change or rebind it, so the module's own globals decide once its body
/// has completed. Before that no program can reach the list, and the runtime
/// makes the pinned value.
pub(crate) fn module_spec_suffix_value(py: &PyToken<'_>, name: crate::NameId) -> Option<u64> {
    let root = molt_runtime_core::RuntimeRoot::PrivateFrozenImportlibExternal;
    let Some(globals) = crate::builtins::module_table::completed_globals(py, root) else {
        return pinned_suffixes(py, name);
    };
    crate::builtins::module_table::completed_global(py, globals, name)
}

fn pinned_suffixes(py: &PyToken<'_>, name: crate::NameId) -> Option<u64> {
    let suffixes: &[&str] = match name {
        crate::NameId::BytecodeSuffixes => &[".pyc"],
        _ if crate::builtins::platform::sys_platform().is_windows() => &[".py", ".pyw"],
        _ => &[".py"],
    };
    let values: Vec<u64> = suffixes
        .iter()
        .map(|suffix| alloc_string(py, suffix.as_bytes()))
        .take_while(|ptr| !ptr.is_null())
        .map(|ptr| MoltObject::from_ptr(ptr).bits())
        .collect();
    let list = if values.len() == suffixes.len() {
        alloc_list(py, &values)
    } else {
        std::ptr::null_mut()
    };
    for value in values {
        dec_ref_bits(py, value);
    }
    (!list.is_null()).then(|| MoltObject::from_ptr(list).bits())
}

/// CPython's `_get_cached`: suffix dispatch is a Python method call, while
/// source cache paths use the same runtime policy as cache_from_source.
fn module_spec_cached_from_origin(py: &PyToken<'_>, origin: u64) -> Option<u64> {
    use crate::builtins::exceptions::ExceptionValue;
    for name in [
        crate::NameId::SourceSuffixes,
        crate::NameId::BytecodeSuffixes,
    ] {
        let endswith =
            ExceptionValue::adopt(py, get_spec_attr(py, origin, crate::NameId::Endswith)?);
        let policy = ExceptionValue::adopt(py, module_spec_suffix_value(py, name)?);
        let suffixes =
            ExceptionValue::adopt(py, unsafe { tuple_from_iter_bits(py, policy.bits()) }?);
        let result = ExceptionValue::adopt(py, unsafe {
            call_callable1(py, endswith.bits(), suffixes.bits())
        });
        if exception_pending(py) {
            return None;
        }
        if !crate::object::ops::truth_value(py, obj_from_bits(result.bits())).ok()? {
            continue;
        }
        if name == crate::NameId::BytecodeSuffixes {
            inc_ref_bits(py, origin);
            return Some(origin);
        }
        let cached = crate::builtins::platform::cache_from_source(py, origin);
        if exception_pending(py) {
            dec_ref_bits(py, cached);
            if crate::builtins::platform::clear_pending_if_kind(
                py,
                &[crate::BuiltinExc::NotImplementedError],
            ) {
                return Some(MoltObject::none().bits());
            }
            return None;
        }
        return Some(cached);
    }
    Some(MoltObject::none().bits())
}

pub(crate) fn molt_importlib_module_spec_cached_get_attached_body(
    _py: &crate::PyToken<'_>,
    self_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        use crate::builtins::exceptions::ExceptionValue;
        let result = (|| -> Option<u64> {
            let cached = ExceptionValue::adopt(
                py,
                get_spec_attr(py, self_bits, crate::NameId::PrivateCached)?,
            );
            if obj_from_bits(cached.bits()).is_none() {
                let origin =
                    ExceptionValue::adopt(py, get_spec_attr(py, self_bits, crate::NameId::Origin)?);
                if !obj_from_bits(origin.bits()).is_none() {
                    let located = ExceptionValue::adopt(
                        py,
                        get_spec_attr(py, self_bits, crate::NameId::PrivateSetFileattr)?,
                    );
                    if crate::object::ops::truth_value(py, obj_from_bits(located.bits())).ok()? {
                        let origin = ExceptionValue::adopt(
                            py,
                            get_spec_attr(py, self_bits, crate::NameId::Origin)?,
                        );
                        let cached = ExceptionValue::adopt(
                            py,
                            module_spec_cached_from_origin(py, origin.bits())?,
                        );
                        if !set_spec_attr(
                            py,
                            self_bits,
                            crate::NameId::PrivateCached,
                            cached.bits(),
                        ) {
                            return None;
                        }
                    }
                }
            }
            get_spec_attr(py, self_bits, crate::NameId::PrivateCached)
        })();
        result.unwrap_or_else(|| MoltObject::none().bits())
    })
}

pub(crate) fn molt_importlib_module_spec_cached_set_attached_body(
    _py: &crate::PyToken<'_>,
    self_bits: u64,
    value_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        let _ = set_spec_attr(py, self_bits, crate::NameId::PrivateCached, value_bits);
        MoltObject::none().bits()
    })
}

pub(crate) fn molt_importlib_module_spec_has_location_get_attached_body(
    _py: &crate::PyToken<'_>,
    self_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        get_spec_attr(py, self_bits, crate::NameId::PrivateSetFileattr)
            .unwrap_or_else(|| MoltObject::none().bits())
    })
}

pub(crate) fn molt_importlib_module_spec_has_location_set_attached_body(
    _py: &crate::PyToken<'_>,
    self_bits: u64,
    value_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        if let Ok(value) = crate::object::ops::truth_value(py, obj_from_bits(value_bits)) {
            let _ = set_spec_attr(
                py,
                self_bits,
                crate::NameId::PrivateSetFileattr,
                MoltObject::from_bool(value).bits(),
            );
        }
        MoltObject::none().bits()
    })
}

/// Owned `name.rpartition(".")[0]`.
fn module_parent_of_name(py: &PyToken<'_>, name_bits: u64) -> u64 {
    if let Some(name_ptr) = exact_str_ptr(py, name_bits) {
        let bytes = unsafe {
            std::slice::from_raw_parts(crate::string_bytes(name_ptr), crate::string_len(name_ptr))
        };
        let head = bytes
            .iter()
            .rposition(|&byte| byte == b'.')
            .map_or(&bytes[..0], |index| &bytes[..index]);
        let head_ptr = alloc_string(py, head);
        if head_ptr.is_null() {
            return MoltObject::none().bits();
        }
        return MoltObject::from_ptr(head_ptr).bits();
    }
    let Some(rpartition_bits) = get_spec_attr(py, name_bits, crate::NameId::Rpartition) else {
        return MoltObject::none().bits();
    };
    let dot_ptr = alloc_string(py, b".");
    if dot_ptr.is_null() {
        dec_ref_bits(py, rpartition_bits);
        return MoltObject::none().bits();
    }
    let dot_bits = MoltObject::from_ptr(dot_ptr).bits();
    let parts_bits = unsafe { call_callable1(py, rpartition_bits, dot_bits) };
    dec_ref_bits(py, dot_bits);
    dec_ref_bits(py, rpartition_bits);
    if exception_pending(py) {
        dec_ref_bits(py, parts_bits);
        return MoltObject::none().bits();
    }
    let head_bits = crate::molt_index_attached_body(py, parts_bits, MoltObject::from_int(0).bits());
    dec_ref_bits(py, parts_bits);
    head_bits
}

pub(crate) fn molt_importlib_module_spec_init_attached_body(
    _py: &crate::PyToken<'_>,
    self_bits: u64,
    name_bits: u64,
    loader_bits: u64,
    origin_bits: u64,
    loader_state_bits: u64,
    is_package_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        let _ = initialize_module_spec(
            py,
            self_bits,
            name_bits,
            loader_bits,
            origin_bits,
            loader_state_bits,
            is_package_bits,
        );
        MoltObject::none().bits()
    })
}

/// Getter of the `ModuleSpec.parent` property.
pub(crate) fn molt_importlib_module_spec_parent_attached_body(
    _py: &crate::PyToken<'_>,
    self_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        let Some(locations_bits) =
            get_spec_attr(py, self_bits, crate::NameId::SubmoduleSearchLocations)
        else {
            return MoltObject::none().bits();
        };
        let is_package = !obj_from_bits(locations_bits).is_none();
        dec_ref_bits(py, locations_bits);
        let Some(name_bits) = get_spec_attr(py, self_bits, crate::NameId::Name) else {
            return MoltObject::none().bits();
        };
        if is_package {
            return name_bits;
        }
        let parent_bits = module_parent_of_name(py, name_bits);
        dec_ref_bits(py, name_bits);
        parent_bits
    })
}

/// `ModuleSpec.__eq__`: six attribute comparisons in the pinned order. An
/// AttributeError from any of them means NotImplemented.
pub(crate) fn molt_importlib_module_spec_eq_attached_body(
    _py: &crate::PyToken<'_>,
    self_bits: u64,
    other_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        use crate::builtins::exceptions::ExceptionValue;
        use crate::object::ops_compare::{CompareValueOutcome, compare_object_eq_value};
        let result = (|| -> Option<u64> {
            // The pinned body reads the search locations of `self` first.
            let locations = ExceptionValue::adopt(
                py,
                get_spec_attr(py, self_bits, crate::NameId::SubmoduleSearchLocations)?,
            );
            let names = [
                crate::NameId::Name,
                crate::NameId::Loader,
                crate::NameId::Origin,
                crate::NameId::SubmoduleSearchLocations,
                crate::NameId::Cached,
                crate::NameId::HasLocation,
            ];
            for (index, name) in names.into_iter().enumerate() {
                let own = (name != crate::NameId::SubmoduleSearchLocations)
                    .then(|| get_spec_attr(py, self_bits, name))
                    .map(|bits| bits.map(|bits| ExceptionValue::adopt(py, bits)));
                let own = match &own {
                    Some(Some(value)) => value.bits(),
                    Some(None) => return None,
                    None => locations.bits(),
                };
                let other = ExceptionValue::adopt(py, get_spec_attr(py, other_bits, name)?);
                let CompareValueOutcome::Value(outcome) =
                    compare_object_eq_value(py, obj_from_bits(own), obj_from_bits(other.bits()))
                else {
                    return None;
                };
                let outcome = ExceptionValue::adopt(py, outcome);
                // `and` returns the first false operand, or the last one.
                if index + 1 == names.len()
                    || !crate::object::ops::truth_value(py, obj_from_bits(outcome.bits())).ok()?
                {
                    let bits = outcome.bits();
                    inc_ref_bits(py, bits);
                    return Some(bits);
                }
            }
            None
        })();
        match result {
            Some(bits) => bits,
            None if crate::builtins::attr::clear_attribute_error_if_pending(py) => {
                let bits = crate::builtins::methods::not_implemented_bits(py);
                inc_ref_bits(py, bits);
                bits
            }
            None => MoltObject::none().bits(),
        }
    })
}

pub(crate) fn molt_importlib_module_spec_repr_attached_body(
    _py: &crate::PyToken<'_>,
    self_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        // CPython's field order is observable through attribute getters and
        // __repr__/__format__: read each optional field for the condition,
        // then read it again only when the field is included.
        let mut fields = Vec::new();
        for (attr, optional, use_repr) in [
            (crate::NameId::Name, false, true),
            (crate::NameId::Loader, false, true),
            (crate::NameId::Origin, true, true),
            (crate::NameId::SubmoduleSearchLocations, true, false),
        ] {
            if optional {
                let Some(probe) = get_spec_attr(py, self_bits, attr) else {
                    return MoltObject::none().bits();
                };
                let include = !obj_from_bits(probe).is_none();
                dec_ref_bits(py, probe);
                if !include {
                    continue;
                }
            }
            if !fields.is_empty() {
                fields.extend_from_slice(b", ");
            }
            fields.extend_from_slice(attr.as_str().as_bytes());
            fields.push(b'=');
            let Some(value) = get_spec_attr(py, self_bits, attr) else {
                return MoltObject::none().bits();
            };
            if !append_spec_formatted_value(py, value, use_repr, &mut fields) {
                return MoltObject::none().bits();
            }
        }
        let Some(class_bits) = get_spec_attr(py, self_bits, crate::NameId::DunderClass) else {
            return MoltObject::none().bits();
        };
        let class_name = get_spec_attr(py, class_bits, crate::NameId::DunderName);
        dec_ref_bits(py, class_bits);
        let Some(class_name) = class_name else {
            return MoltObject::none().bits();
        };
        let mut out = Vec::new();
        if !append_spec_formatted_value(py, class_name, false, &mut out) {
            return MoltObject::none().bits();
        }
        out.push(b'(');
        out.extend_from_slice(&fields);
        out.push(b')');
        let out_ptr = alloc_string(py, &out);
        if out_ptr.is_null() {
            return MoltObject::none().bits();
        }
        MoltObject::from_ptr(out_ptr).bits()
    })
}

fn append_spec_formatted_value(
    py: &PyToken<'_>,
    value_bits: u64,
    use_repr: bool,
    out: &mut Vec<u8>,
) -> bool {
    let formatted = if use_repr {
        molt_repr_from_obj_attached_body(py, value_bits)
    } else {
        let empty_ptr = alloc_string(py, b"");
        if empty_ptr.is_null() {
            dec_ref_bits(py, value_bits);
            return false;
        }
        let empty = MoltObject::from_ptr(empty_ptr).bits();
        let formatted = crate::molt_format_builtin_attached_body(py, value_bits, empty);
        dec_ref_bits(py, empty);
        formatted
    };
    dec_ref_bits(py, value_bits);
    if exception_pending(py) {
        dec_ref_bits(py, formatted);
        return false;
    }
    // Both public renderer entrypoints own callback validation and cleanup.
    let ptr = obj_from_bits(formatted)
        .as_ptr()
        .expect("validated renderer string");
    out.extend_from_slice(unsafe {
        std::slice::from_raw_parts(crate::string_bytes(ptr), crate::string_len(ptr))
    });
    dec_ref_bits(py, formatted);
    true
}

/// The canonical class for the `importlib.machinery` facade (owned).
pub(crate) fn molt_importlib_module_spec_type_attached_body(_py: &crate::PyToken<'_>) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        crate::state::cache::retain_cached_result(py, module_spec_class(py))
    })
}

#[cfg(test)]
#[path = "module_spec/tests.rs"]
mod tests;

include!("../../attached_exports_generated/builtins/types/module_spec.rs");
