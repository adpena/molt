use crate::BuiltinExc;
use crate::RuntimeName;
use crate::TypeNameForm;
use crate::builtins::type_names::{class_type_name, object_type_name};
use crate::runtime_flags::{self, RuntimeFlag};

use super::*;
use crate::TYPE_ID_FUNCTION;
use crate::builtins::exceptions::ExceptionSentinel;
use crate::object::seq_access::{snapshot, with_immutable_tuple_slice};
use crate::object::type_ids::TYPE_ID_OBJECT;
use crate::object::{
    ClassEdgeOwnership, object_init_class_edge_unpublished, object_replace_class_edge,
};

mod hierarchy;

pub use self::hierarchy::*;

#[cfg(test)]
#[path = "class_namespace_tests.rs"]
mod class_namespace_tests;

#[cfg(test)]
#[path = "class_attachment_tests.rs"]
mod class_attachment_tests;

/// Consume structural metadata from a freshly copied class namespace.
///
/// Namespace entries are installed directly into the unpublished class
/// dictionary. Only metadata that owns dedicated type storage is consumed;
/// replaying the namespace through `type.__setattr__` changes descriptor
/// precedence and can observe a partially published type.
pub(crate) unsafe fn class_finalize_namespace_metadata(
    _py: &PyToken<'_>,
    class_ptr: *mut u8,
    default_qualname_bits: u64,
) -> bool {
    if exception_pending(_py) {
        return false;
    }
    let dict_bits = unsafe { class_dict_bits(class_ptr) };
    let Some(dict_ptr) = obj_from_bits(dict_bits).as_ptr() else {
        return false;
    };
    if unsafe { object_type_id(dict_ptr) } != TYPE_ID_DICT {
        return false;
    }
    let qualname_name_bits = crate::NameId::DunderQualname.bits(_py);
    if exception_pending(_py) {
        return false;
    }
    let mut qualname_bits = default_qualname_bits;
    let mut qualname_owned = false;
    let qualname = match unsafe { dict_get_in_place(_py, dict_ptr, qualname_name_bits) } {
        Ok(value) => value,
        Err(()) => return false,
    };
    if let Some(bits) = qualname {
        qualname_bits = bits;
        inc_ref_bits(_py, qualname_bits);
        qualname_owned = true;
        if unsafe { dict_del_in_place(_py, dict_ptr, qualname_name_bits) }.is_err() {
            dec_ref_bits(_py, qualname_bits);
            return false;
        }
    }
    // Validate identity before publishing either compiler cell: failed type
    // construction must not expose a class through an otherwise valid cell.
    let qualname_obj = obj_from_bits(qualname_bits);
    if !qualname_obj
        .as_ptr()
        .is_some_and(|ptr| unsafe { object_type_id(ptr) == TYPE_ID_STRING })
    {
        let type_label = object_type_name(_py, TypeNameForm::TpName, qualname_obj.bits());
        if qualname_owned {
            dec_ref_bits(_py, qualname_bits);
        }
        let _ = raise_exception::<u64>(
            _py,
            BuiltinExc::TypeError,
            &format!("type __qualname__ must be a str, not {type_label}"),
        );
        return false;
    }
    let published = unsafe { class_set_qualname_bits(_py, class_ptr, qualname_bits) };
    if qualname_owned {
        dec_ref_bits(_py, qualname_bits);
    }
    if !published {
        return false;
    }
    if unsafe { !crate::object::class_storage::class_capture_creation_doc(_py, class_ptr) } {
        return false;
    }
    // CPython only normalizes plain Python functions, never descriptors or
    // native builtin-function objects supplied by a namespace provider.
    for (name, static_method) in [
        (crate::NameId::DunderNew, true),
        (crate::NameId::DunderInitSubclass, false),
        (crate::NameId::DunderClassGetitem, false),
    ] {
        let Some(key_bits) = name.owned_bits(_py) else {
            return false;
        };
        let lookup = match unsafe { dict_get_in_place(_py, dict_ptr, key_bits) } {
            Ok(value) => value,
            Err(()) => {
                dec_ref_bits(_py, key_bits);
                return false;
            }
        };
        if let Some(function) = lookup {
            let plain_function = obj_from_bits(function).as_ptr().is_some_and(|ptr| unsafe {
                object_type_id(ptr) == TYPE_ID_FUNCTION
                    && !builtin_classes(_py).is_native_callable_class(crate::object_class_bits(ptr))
            });
            if plain_function {
                let descriptor = if static_method {
                    molt_staticmethod_new_attached_body(_py, function)
                } else {
                    molt_classmethod_new_attached_body(_py, function)
                };
                if !exception_pending(_py)
                    && !unsafe { dict_set_in_place(_py, dict_ptr, key_bits, descriptor) }
                {
                    dec_ref_bits(_py, descriptor);
                    dec_ref_bits(_py, key_bits);
                    return false;
                }
                dec_ref_bits(_py, descriptor);
            }
        }
        dec_ref_bits(_py, key_bits);
        if exception_pending(_py) {
            return false;
        }
    }
    // CPython installs the implicit unhashable slot once, from the completed
    // own namespace. Runtime hash lookup must not repeat this inference after
    // a later __eq__ assignment, which preserves the inherited __hash__ slot.
    let hash_name = crate::NameId::DunderHash.bits(_py);
    let eq_name = crate::NameId::DunderEq.bits(_py);
    if exception_pending(_py) {
        return false;
    }
    unsafe {
        let hash = match dict_get_in_place(_py, dict_ptr, hash_name) {
            Ok(value) => value,
            Err(()) => return false,
        };
        if hash.is_none() {
            let eq = match dict_get_in_place(_py, dict_ptr, eq_name) {
                Ok(value) => value,
                Err(()) => return false,
            };
            if eq.is_some()
                && !dict_set_in_place(_py, dict_ptr, hash_name, MoltObject::none().bits())
            {
                return false;
            }
        }
    }
    if exception_pending(_py) {
        return false;
    }
    // The two compiler cells share validation, ownership, and publication.
    // Populate the class cell first, matching type.__new__, then publish the
    // finished dictionary; neither metadata key survives on the class itself.
    for (name, value) in [
        (
            crate::NameId::DunderClasscell,
            MoltObject::from_ptr(class_ptr).bits(),
        ),
        (crate::NameId::DunderClassdictcell, dict_bits),
    ] {
        let Some(key_bits) = name.owned_bits(_py) else {
            return false;
        };
        let lookup = match unsafe { dict_get_in_place(_py, dict_ptr, key_bits) } {
            Ok(value) => value,
            Err(()) => {
                dec_ref_bits(_py, key_bits);
                return false;
            }
        };
        if let Some(cell_bits) = lookup {
            let cell_ptr = crate::object::cells::cell_ptr_from_bits(cell_bits);
            let Some(cell_ptr) = cell_ptr else {
                dec_ref_bits(_py, key_bits);
                let type_repr_bits =
                    crate::molt_repr_builtin_attached_body(_py, type_of_bits(_py, cell_bits));
                if exception_pending(_py) {
                    dec_ref_bits(_py, type_repr_bits);
                    return false;
                }
                let type_repr = string_obj_to_owned(obj_from_bits(type_repr_bits));
                dec_ref_bits(_py, type_repr_bits);
                let Some(type_repr) = type_repr else {
                    return false;
                };
                let message = format!(
                    "{} must be a nonlocal cell, not {}",
                    name.as_str(),
                    type_repr,
                );
                let _ = raise_exception::<u64>(_py, BuiltinExc::TypeError, &message);
                return false;
            };
            unsafe { crate::object::cells::cell_replace_value(_py, cell_ptr, value) };
            if unsafe { dict_del_in_place(_py, dict_ptr, key_bits) }.is_err() {
                dec_ref_bits(_py, key_bits);
                return false;
            }
        }
        dec_ref_bits(_py, key_bits);
        if exception_pending(_py) {
            return false;
        }
    }

    true
}

/// Cached `MOLT_TRACE_BUILTIN_TYPE` flag. `molt_builtin_type` resolves builtin
/// type objects (`int`, `str`, ...) and is on a very hot dispatch path; read
/// the env var once rather than per call (per-call `std::env::var` takes the
/// libc environ lock and heap-allocates).
#[inline]
fn trace_builtin_type_enabled() -> bool {
    runtime_flags::enabled(RuntimeFlag::MOLT_TRACE_BUILTIN_TYPE)
}

/// Cached `MOLT_TRACE_ISINSTANCE` flag. `molt_isinstance` runs on every
/// `isinstance()` call; read the env var once rather than per call.
#[inline]
fn trace_isinstance_enabled() -> bool {
    runtime_flags::enabled(RuntimeFlag::MOLT_TRACE_ISINSTANCE)
}

pub(crate) fn molt_class_new_attached_body(_py: &crate::PyToken<'_>, name_bits: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let name_obj = obj_from_bits(name_bits);
        let Some(name_ptr) = name_obj.as_ptr() else {
            return raise_exception::<_>(_py, BuiltinExc::TypeError, "class name must be str");
        };
        unsafe {
            if object_type_id(name_ptr) != TYPE_ID_STRING {
                return raise_exception::<_>(_py, BuiltinExc::TypeError, "class name must be str");
            }
        }
        let ptr = alloc_class_obj(_py, name_bits);
        if ptr.is_null() {
            return MoltObject::none().bits();
        }
        // `class` statements lowered via `molt_class_new` are only used on the
        // static fast-path where the metaclass is known to be `type`. Ensure the
        // new class object is an instance of `type` (CPython parity).
        unsafe {
            let builtins = builtin_classes(_py);
            if !object_init_class_edge_unpublished(
                _py,
                ptr,
                builtins.type_obj,
                ClassEdgeOwnership::Owned,
            ) {
                dec_ref_bits(_py, MoltObject::from_ptr(ptr).bits());
                return MoltObject::none().bits();
            }
        }
        // `__doc__ = None` is published at class birth
        // (class_storage::class_capture_creation_doc), never during the body.
        MoltObject::from_ptr(ptr).bits()
    })
}

pub(crate) fn molt_builtin_type_attached_body(_py: &crate::PyToken<'_>, tag_bits: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let tag = match to_i64(obj_from_bits(tag_bits)) {
            Some(val) => val,
            None => {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::TypeError,
                    "builtin type tag must be int",
                );
            }
        };
        let Some(bits) = molt_codegen_abi::BuiltinTypeTag::from_abi(tag)
            .and_then(|tag| builtin_type_bits(_py, tag))
        else {
            return raise_exception::<_>(_py, BuiltinExc::TypeError, "unknown builtin type tag");
        };
        if trace_builtin_type_enabled() {
            eprintln!("molt builtin_type tag={} bits=0x{:x}", tag, bits);
        }
        inc_ref_bits(_py, bits);
        bits
    })
}

/// Return the owned public type identity under the caller's execution custody.
/// Generic `type(value)` and the lowered intrinsic share native projection and
/// failure transfer; physical borrowed class queries remain a separate contract.
pub(crate) fn type_of_owned(py: &PyToken<'_>, val_bits: u64) -> u64 {
    match unsafe { crate::object::class_layout::real_type_bits(py, val_bits) } {
        Ok(bits) => bits,
        Err(()) => {
            crate::cpython_abi_hooks::propagate_native_failure(py, "object type");
            MoltObject::none().bits()
        }
    }
}

pub(crate) fn molt_type_of_attached_body(_py: &crate::PyToken<'_>, val_bits: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, { type_of_owned(_py, val_bits) })
}

/// Populate a dynamic type's copied namespace from the executing Python
/// frame, as CPython's type_new_set_module does before class hooks run.
fn set_default_type_module(py: &PyToken<'_>, namespace: *mut u8) -> Result<(), ()> {
    let globals = crate::builtins::frames::frame_stack_active_globals_bits();
    if globals == 0 {
        return Ok(());
    }
    let module_key = crate::NameId::DunderModule.bits(py);
    if module_key == 0 {
        return Err(());
    }
    if unsafe { dict_get_in_place(py, namespace, module_key) }?.is_some() {
        return Ok(());
    }
    let Some(storage) = crate::builtins::frames::globals_namespace_storage_bits(py, globals)?
    else {
        return Ok(());
    };
    let name_key = crate::NameId::DunderName.bits(py);
    if name_key == 0 {
        return Err(());
    }
    let Some(module) = crate::builtins::modules::lookup_namespace_item(py, storage, name_key)?
    else {
        return Ok(());
    };
    let stored = unsafe { dict_set_in_place(py, namespace, module_key, module) };
    dec_ref_bits(py, module);
    stored.then_some(()).ok_or(())
}

/// `type.__new__` reads `(name, bases, namespace)` in this order, before it
/// looks at a base. Return the bases and the dictionary storage of the
/// namespace, which a subclass can wrap, or `None` with the error set.
pub(crate) fn admit_class_arguments(
    py: &PyToken<'_>,
    name: u64,
    bases: u64,
    namespace: u64,
) -> Option<(Vec<u64>, u64)> {
    use molt_obj_model::type_name_form::TypeNameForm::{BadArgument, FullName};
    let kind = |bits| {
        obj_from_bits(bits)
            .as_ptr()
            .map(|ptr| unsafe { object_type_id(ptr) })
    };
    // From 3.15 a frozendict is a namespace too.
    let modern = crate::object::ops_sys::runtime_target_at_least(py, 3, 15);
    let storage = if modern {
        crate::object::ops::dict_read_backing_bits(py, namespace)
    } else {
        crate::object::ops::dict_backing_bits(py, namespace)
    }
    .ok()?;
    let (position, expected, form, value) = if kind(name) != Some(TYPE_ID_STRING) {
        (1, "str", BadArgument, name)
    } else if kind(bases) != Some(TYPE_ID_TUPLE) {
        (2, "tuple", BadArgument, bases)
    } else if let Some(storage) = storage {
        let bases = obj_from_bits(bases).as_ptr()?;
        let bases = unsafe { with_immutable_tuple_slice(bases, |bases| bases.to_vec()) }?;
        return Some((bases, storage));
    } else {
        let (expected, form) = if modern {
            ("dict or frozendict", FullName)
        } else {
            ("dict", BadArgument)
        };
        (3, expected, form, namespace)
    };
    let actual = crate::builtins::type_names::object_type_name(py, form, value);
    raise_exception::<()>(
        py,
        BuiltinExc::TypeError,
        &format!("type.__new__() argument {position} must be {expected}, not {actual}"),
    );
    None
}

pub(crate) fn molt_type_new_attached_body(
    _py: &crate::PyToken<'_>,
    cls_bits: u64,
    name_bits: u64,
    bases_bits: u64,
    namespace_bits: u64,
    kwargs_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        // Namespace providers, slot iterators, cell replacement, and class
        // hooks may release caller-visible owners. Keep every borrowed input
        // alive throughout preparation, publication, and failure finalization.
        let _input_owners =
            [cls_bits, name_bits, bases_bits, namespace_bits, kwargs_bits].map(|bits| {
                inc_ref_bits(_py, bits);
                obj_from_bits(bits)
                    .as_ptr()
                    .map(|__ptr| crate::PtrDropGuard::new(_py, __ptr))
            });
        let cls_obj = obj_from_bits(cls_bits);
        let Some(cls_ptr) = cls_obj.as_ptr() else {
            return raise_exception::<_>(_py, BuiltinExc::TypeError, "type.__new__ expects type");
        };
        unsafe {
            if object_type_id(cls_ptr) != TYPE_ID_TYPE
                && !crate::object::native_base::is_native_metaclass(cls_bits)
            {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::TypeError,
                    "type.__new__ expects type",
                );
            }
        }
        let Some((mut bases_vec, namespace_storage)) =
            admit_class_arguments(_py, name_bits, bases_bits, namespace_bits)
        else {
            return MoltObject::none().bits();
        };
        // `type.__new__` chooses the metaclass itself. A winner with its own
        // `__new__` makes the class.
        if class_construction::refuse_unresolved_bases(_py, &bases_vec).is_err() {
            return MoltObject::none().bits();
        }
        let Some(winner_bits) = class_construction::calculate_metaclass(_py, cls_bits, &bases_vec)
        else {
            return MoltObject::none().bits();
        };
        let winner_ptr = obj_from_bits(winner_bits).as_ptr().expect("a metaclass");
        let _winner_owner = crate::PtrDropGuard::new(_py, winner_ptr);
        let mut cls_bits = cls_bits;
        if class_construction::refuse_native_metaclass(_py, winner_bits, &bases_vec).is_err() {
            return MoltObject::none().bits();
        }
        if winner_bits != cls_bits {
            let operands = [name_bits, bases_bits, namespace_bits];
            match unsafe {
                crate::call::bind::call_overridden_type_new(_py, winner_ptr, &operands, kwargs_bits)
            } {
                Some(result) => return result,
                None => cls_bits = winner_bits,
            }
        }

        let kwargs_obj = obj_from_bits(kwargs_bits);
        // Keep the canonical snapshot alive through namespace mutations and callbacks.
        let keyword_snapshot = if let Some(ptr) = kwargs_obj.as_ptr()
            && unsafe { object_type_id(ptr) == TYPE_ID_DICT }
        {
            let Some(snapshot) = (unsafe {
                crate::object::ops_dict::dict_snapshot(
                    _py,
                    ptr,
                    crate::object::ops_dict::DictSnapshotKind::Entries,
                )
            }) else {
                return MoltObject::none().bits();
            };
            Some(snapshot)
        } else {
            None
        };
        let (kw_names, kw_values): (Vec<_>, Vec<_>) = keyword_snapshot
            .as_deref()
            .unwrap_or(&[])
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| (pair[0], pair[1]))
            .unzip();

        let mut bases_tuple_bits = bases_bits;
        let mut bases_owned = false;
        if bases_vec.is_empty() {
            let builtins = builtin_classes(_py);
            let tuple_ptr = alloc_tuple(_py, &[builtins.object]);
            if tuple_ptr.is_null() {
                return MoltObject::none().bits();
            }
            bases_tuple_bits = MoltObject::from_ptr(tuple_ptr).bits();
            bases_owned = true;
            bases_vec.push(builtins.object);
        }

        if prepare_class_base_layout(_py, &bases_vec, None).is_err() {
            if bases_owned {
                dec_ref_bits(_py, bases_tuple_bits);
            }
            return MoltObject::none().bits();
        }

        // Slot iteration/validation belongs before class allocation: unlike
        // later namespace metadata errors, these failures cannot finalize a
        // class that CPython never created. Copy once and reuse the same private
        // dictionary as the eventual class namespace.
        let namespace_ptr = alloc_dict_with_pairs(_py, &[]);
        if namespace_ptr.is_null() {
            if bases_owned {
                dec_ref_bits(_py, bases_tuple_bits);
            }
            return MoltObject::none().bits();
        }
        let copied_namespace = MoltObject::from_ptr(namespace_ptr).bits();
        let _namespace_owner = crate::PtrDropGuard::new(_py, namespace_ptr);
        if !unsafe {
            dict_update_apply(
                _py,
                crate::DictUpdateTarget::Storage(copied_namespace),
                namespace_storage,
            )
        } {
            if bases_owned {
                dec_ref_bits(_py, bases_tuple_bits);
            }
            return MoltObject::none().bits();
        }
        let Some(slot_declaration) = (unsafe {
            crate::builtins::attr::prepare_class_slot_declaration(
                _py,
                namespace_ptr,
                name_bits,
                &bases_vec,
                None,
            )
        }) else {
            if bases_owned {
                dec_ref_bits(_py, bases_tuple_bits);
            }
            return MoltObject::none().bits();
        };
        let mut slot_owner = obj_from_bits(slot_declaration)
            .as_ptr()
            .map(|__ptr| crate::PtrDropGuard::new(_py, __ptr));
        let class_ptr = crate::object::builders::alloc_class_obj_with_namespace(
            _py,
            name_bits,
            copied_namespace,
        );
        if class_ptr.is_null() {
            if bases_owned {
                dec_ref_bits(_py, bases_tuple_bits);
            }
            return MoltObject::none().bits();
        }
        let class_bits = MoltObject::from_ptr(class_ptr).bits();
        // The payload is completely initialized before attaching its metaclass.
        // Postallocation metadata failure intentionally invokes metaclass __del__
        // (including resurrection), matching type.__new__. Layout sealing is a
        // separate admission boundary, not a finalizer-suppression state.
        let mut class_owner = crate::PtrDropGuard::new(_py, class_ptr);
        unsafe {
            if !object_init_class_edge_unpublished(
                _py,
                class_ptr,
                cls_bits,
                ClassEdgeOwnership::Owned,
            ) {
                if bases_owned {
                    dec_ref_bits(_py, bases_tuple_bits);
                }
                return MoltObject::none().bits();
            }
        }

        if set_default_type_module(_py, namespace_ptr).is_err()
            || unsafe { !class_finalize_namespace_metadata(_py, class_ptr, name_bits) }
        {
            if bases_owned {
                dec_ref_bits(_py, bases_tuple_bits);
            }
            return MoltObject::none().bits();
        }

        let _ = molt_class_set_base_attached_body(_py, class_bits, bases_tuple_bits);
        if exception_pending(_py) {
            if bases_owned {
                dec_ref_bits(_py, bases_tuple_bits);
            }
            return MoltObject::none().bits();
        }
        // Admission consumed the original names before allocation. Publish its
        // record only after the hierarchy, so mangled names are never validated
        // a second time and a published record makes the hierarchy immutable.
        unsafe {
            crate::object::layout::class_set_slot_declaration_owned(class_ptr, slot_declaration);
        }
        if let Some(owner) = &mut slot_owner {
            owner.release();
        }
        if unsafe { crate::object::class_finish_definition(_py, class_ptr) }.is_err() {
            if bases_owned {
                dec_ref_bits(_py, bases_tuple_bits);
            }
            return MoltObject::none().bits();
        }

        if unsafe { !class_apply_descriptor_names(_py, class_ptr) } {
            if bases_owned {
                dec_ref_bits(_py, bases_tuple_bits);
            }
            return MoltObject::none().bits();
        }
        if unsafe {
            !crate::call::bind::dispatch_init_subclass_hooks(_py, class_bits, &kw_names, &kw_values)
        } {
            if bases_owned {
                dec_ref_bits(_py, bases_tuple_bits);
            }
            return MoltObject::none().bits();
        }
        if bases_owned {
            dec_ref_bits(_py, bases_tuple_bits);
        }
        class_owner.release();
        class_bits
    })
}

pub(crate) fn molt_type_init_attached_body(
    _py: &crate::PyToken<'_>,
    _cls_bits: u64,
    _name_bits: u64,
    _bases_bits: u64,
    _namespace_bits: u64,
    kwargs_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let _ = kwargs_bits;
        MoltObject::none().bits()
    })
}

pub(crate) fn molt_type_prepare_attached_body(_py: &crate::PyToken<'_>) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let dict_ptr = alloc_dict_with_pairs(_py, &[]);
        if dict_ptr.is_null() {
            MoltObject::none().bits()
        } else {
            MoltObject::from_ptr(dict_ptr).bits()
        }
    })
}

pub(crate) fn molt_type_mro_attached_body(_py: &crate::PyToken<'_>, cls_bits: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let cls_obj = obj_from_bits(cls_bits);
        let Some(cls_ptr) = cls_obj.as_ptr() else {
            return raise_exception::<_>(_py, BuiltinExc::TypeError, "mro expects type");
        };
        unsafe {
            if object_type_id(cls_ptr) != TYPE_ID_TYPE {
                return raise_exception::<_>(_py, BuiltinExc::TypeError, "mro expects type");
            }
        }
        let mro = class_mro_vec(cls_bits);
        let list_ptr = alloc_list(_py, &mro);
        if list_ptr.is_null() {
            return MoltObject::none().bits();
        }
        MoltObject::from_ptr(list_ptr).bits()
    })
}

pub(crate) fn molt_type_instancecheck_attached_body(
    _py: &crate::PyToken<'_>,
    cls_bits: u64,
    inst_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        match crate::builtins::type_ops::instancecheck_default(_py, inst_bits, cls_bits) {
            Some(matched) => MoltObject::from_bool(matched).bits(),
            None => MoltObject::none().bits(),
        }
    })
}

pub(crate) fn molt_type_subclasscheck_attached_body(
    _py: &crate::PyToken<'_>,
    cls_bits: u64,
    sub_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        match crate::builtins::type_ops::subclasscheck_default(_py, sub_bits, cls_bits) {
            Some(matched) => MoltObject::from_bool(matched).bits(),
            None => MoltObject::none().bits(),
        }
    })
}

pub(crate) fn molt_isinstance_attached_body(
    _py: &crate::PyToken<'_>,
    val_bits: u64,
    class_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let Some(result) = isinstance_runtime(_py, val_bits, class_bits) else {
            return MoltObject::none().bits();
        };
        if trace_isinstance_enabled() {
            eprintln!(
                "molt isinstance val_type={} class_type={} result={}",
                object_type_name(_py, TypeNameForm::TpName, val_bits),
                object_type_name(_py, TypeNameForm::TpName, class_bits),
                result
            );
        }
        MoltObject::from_bool(result).bits()
    })
}

pub(crate) fn molt_issubclass_attached_body(
    _py: &crate::PyToken<'_>,
    sub_bits: u64,
    class_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        issubclass_runtime(_py, sub_bits, class_bits).map_or_else(
            || MoltObject::none().bits(),
            |matched| MoltObject::from_bool(matched).bits(),
        )
    })
}

pub(crate) fn molt_object_new_attached_body(_py: &crate::PyToken<'_>) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        // `object()`: the sealed root class allocates from its lifecycle plan.
        let class_bits = builtin_classes(_py).object;
        let obj_bits = crate::object::builders::alloc_class_instance(
            _py,
            std::mem::size_of::<u64>(),
            class_bits,
        );
        let Some(obj_ptr) = obj_from_bits(obj_bits).as_ptr() else {
            return MoltObject::none().bits();
        };
        unsafe { crate::object::gc::gc_publish_initialized(_py, obj_ptr) };
        obj_bits
    })
}

/// Intrinsic storage can share a physical kind while requiring a distinct
/// native owner. Ordinary slot declarations do not introduce such an owner.
unsafe fn intrinsic_layout_owner(py: &PyToken<'_>, class: *mut u8) -> Option<u64> {
    unsafe {
        crate::class_mro_view(py, class)
            .iter()
            .copied()
            .find(|&base| {
                use crate::object::class_storage::{ClassDeclaration, class_declares};
                let base = obj_from_bits(base).as_ptr().expect("sealed class MRO");
                class_declares(base, ClassDeclaration::IntrinsicLayout)
                    || class_declares(base, ClassDeclaration::IntValue)
                    || class_declares(base, ClassDeclaration::FloatValue)
            })
    }
}

pub(crate) fn molt_object_new_bound_attached_body(_py: &crate::PyToken<'_>, cls_bits: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let cls_obj = obj_from_bits(cls_bits);
        let Some(cls_ptr) = cls_obj
            .as_ptr()
            .filter(|&ptr| unsafe { object_type_id(ptr) == TYPE_ID_TYPE })
        else {
            let _ = unsafe { admit_object_new(_py, Some(cls_bits)) };
            return MoltObject::none().bits();
        };
        unsafe {
            // The plan holds the answer of `tp_new_wrapper` for a plain class.
            let plan = crate::object::lifecycle_plan::plan(cls_ptr);
            if !plan.admits_object_new()
                && crate::builtins::type_ops::native_constructor_receiver(
                    _py,
                    builtin_classes(_py).object,
                    Some(cls_bits),
                )
                .is_none()
            {
                return MoltObject::none().bits();
            }
            allocate_default_object(_py, cls_ptr)
        }
    })
}

/// CPython's `object_new` on a class whose `tp_new` it is: `type.__call__` and
/// an admitted `object.__new__` make their instance here.
pub(crate) unsafe fn allocate_default_object(py: &PyToken<'_>, class: *mut u8) -> u64 {
    unsafe {
        // A sealed plain class that is not abstract allocates from its
        // lifecycle plan, which every admission below already decided.
        // This is also the miss path of a compiled planned allocation
        // (`ObjectAllocPlanned`), whose size its class plan fixes: that
        // op raises nothing, so a failure here ends the process.
        let plan = crate::object::lifecycle_plan::plan(class);
        if plan.allocates_inline() {
            let bits = crate::object::builders::alloc_planned_instance(py, class, plan);
            let Some(ptr) = obj_from_bits(bits).as_ptr() else {
                crate::object::fatal_allocation_failure(
                    crate::object::AllocationKind::Instance,
                    plan.payload_bytes(),
                );
            };
            crate::object::gc::gc_publish_initialized(py, ptr);
            return bits;
        }
        let bits = MoltObject::from_ptr(class).bits();
        if admit_object_storage(py, bits, class).is_none() || reject_abstract_object_new(py, class)
        {
            return MoltObject::none().bits();
        }
        if crate::object::class_instance_type_id(class) == crate::TYPE_ID_FILE_HANDLE {
            return crate::builtins::io::new_stream(py, bits);
        }
        if crate::object::native_base::makes_c_objects(class) {
            return crate::object::native_base::allocate(py, class);
        }
        alloc_instance_for_class(py, class)
    }
}

/// The class that `object.__new__` may allocate, or its TypeError. CPython's
/// `tp_new_wrapper` decides this before `object_new` reads extra arguments.
pub(crate) unsafe fn admit_object_new(
    py: &crate::PyToken<'_>,
    receiver: Option<u64>,
) -> Option<*mut u8> {
    unsafe {
        let (bits, class) = crate::builtins::type_ops::native_constructor_receiver(
            py,
            builtin_classes(py).object,
            receiver,
        )?;
        admit_object_storage(py, bits, class)
    }
}

/// The class if `object`'s allocator can make its storage, or the TypeError.
unsafe fn admit_object_storage(
    py: &crate::PyToken<'_>,
    bits: u64,
    class: *mut u8,
) -> Option<*mut u8> {
    unsafe {
        crate::object::class_finish_definition(py, class).ok()?;
        let admitted = match crate::object::class_instance_type_id(class) {
            TYPE_ID_OBJECT => {
                crate::object::class_instance_shape_id(class).allows_object_new()
                    && intrinsic_layout_owner(py, class).is_none()
            }
            crate::TYPE_ID_FILE_HANDLE => crate::builtins::io::StreamClass::of(py, bits)
                .is_some_and(crate::builtins::io::StreamClass::wraps_stream),
            crate::TYPE_ID_FOREIGN => {
                crate::object::class_storage::object_new_makes(py, class).ok()?
            }
            _ => false,
        };
        if admitted {
            return Some(class);
        }
        crate::object::class_storage::refuse_unsafe_new(py, builtin_classes(py).object, class);
        None
    }
}

/// Abstractness constrains object_new, not type_call or custom/native allocators.
/// Reproduce the iterable/sort/join protocol so its exceptions and live method
/// names are observed even when the abstract bit was latched before mutation.
unsafe fn reject_abstract_object_new(py: &PyToken<'_>, class: *mut u8) -> bool {
    unsafe {
        if !crate::object::class_storage::class_is_abstract(class) {
            return false;
        }
        let class_bits = MoltObject::from_ptr(class).bits();
        let methods = match crate::builtins::attributes::type_metadata::read(
            py,
            class_bits,
            molt_cpython_abi::api::typeobj::TypeAttributeField::AbstractMethods,
        ) {
            Ok(methods) => methods,
            Err(()) => return true,
        };
        let _methods = obj_from_bits(methods)
            .as_ptr()
            .map(|__ptr| crate::PtrDropGuard::new(py, __ptr));
        let Some(sorted) = crate::object::ops::list_from_iter_bits(py, methods) else {
            return true;
        };
        let sorted_ptr = obj_from_bits(sorted)
            .as_ptr()
            .expect("owned abstract method list");
        let _sorted = crate::PtrDropGuard::new(py, sorted_ptr);
        crate::molt_list_sort_attached_body(
            py,
            sorted,
            MoltObject::none().bits(),
            MoltObject::from_bool(false).bits(),
        );
        if exception_pending(py) {
            return true;
        }
        let separator = alloc_string(py, b"', '");
        if separator.is_null() {
            return true;
        }
        let _separator = crate::PtrDropGuard::preserving(py, separator);
        let joined = crate::molt_string_join_attached_body(
            py,
            MoltObject::from_ptr(separator).bits(),
            sorted,
        );
        let _joined = obj_from_bits(joined)
            .as_ptr()
            .map(|__ptr| crate::PtrDropGuard::preserving(py, __ptr));
        if exception_pending(py) {
            return true;
        }
        let joined = string_obj_to_owned(obj_from_bits(joined)).expect("string join result");
        let plural = if crate::list_len(sorted_ptr) > 1 {
            "s"
        } else {
            ""
        };
        raise_exception::<()>(
            py,
            BuiltinExc::TypeError,
            &format!(
                "Can't instantiate abstract class {} without an implementation for abstract method{plural} '{joined}'",
                class_type_name(py, TypeNameForm::TpName, class_bits),
            ),
        );
        true
    }
}

pub(crate) fn molt_tuple_new_bound_attached_body(
    _py: &crate::PyToken<'_>,
    cls_bits: u64,
    iterable_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let builtins = builtin_classes(_py);
        if cls_bits == builtins.tuple {
            if iterable_bits == missing_bits(_py) {
                let ptr = alloc_tuple(_py, &[]);
                return if ptr.is_null() {
                    MoltObject::none().bits()
                } else {
                    MoltObject::from_ptr(ptr).bits()
                };
            }
            return unsafe { tuple_from_iter_bits(_py, iterable_bits) }
                .unwrap_or_else(|| MoltObject::none().bits());
        }
        if unsafe { crate::object::native_instance::NativePayload::Tuple.admit(_py, cls_bits) }
            .is_none()
        {
            return MoltObject::none().bits();
        }
        if iterable_bits == missing_bits(_py) {
            return unsafe { crate::object::builders::alloc_tuple_subclass(_py, cls_bits, &[]) };
        }

        let Some(tuple_bits) = (unsafe { tuple_from_iter_bits(_py, iterable_bits) }) else {
            return MoltObject::none().bits();
        };
        let Some(tuple_ptr) = obj_from_bits(tuple_bits).as_ptr() else {
            dec_ref_bits(_py, tuple_bits);
            return MoltObject::none().bits();
        };
        let Some(elems) = (unsafe { snapshot(_py, tuple_ptr, "tuple subclass allocation failed") })
        else {
            dec_ref_bits(_py, tuple_bits);
            return MoltObject::none().bits();
        };
        let result =
            unsafe { crate::object::builders::alloc_tuple_subclass(_py, cls_bits, &elems) };
        dec_ref_bits(_py, tuple_bits);
        result
    })
}

const CLASS_ATTACHMENT_LAYOUT_ERROR: &str =
    "object class assignment requires an identical sealed instance layout";

/// How an instance keeps its attributes across a compatible `__class__`
/// assignment. Inferred rows are Molt's private representation of instance
/// dictionary entries, so they never decide compatibility: CPython's
/// `compatible_for_assignment` reads only the visible layout.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ClassAttachment {
    /// Every row agrees, so the instance's inline words stay valid as they are.
    Inline,
    /// Only inferred rows differ. The attributes move to the instance
    /// dictionary first, as CPython materializes a managed dictionary before
    /// it changes the type; a dictionary-backed instance never reads its
    /// inferred rows again, so the target's rows need not fit its allocation.
    Dictionary,
}

/// `None` when the Python-visible layouts differ.
unsafe fn class_attachment(
    _py: &PyToken<'_>,
    obj_ptr: *mut u8,
    current_class: *mut u8,
    target_class: *mut u8,
) -> Option<ClassAttachment> {
    unsafe {
        let current_size = crate::object::layout::class_cached_layout_size(current_class)?;
        let target_size = crate::object::layout::class_cached_layout_size(target_class)?;
        if object_type_id(obj_ptr) != crate::object::class_instance_type_id(current_class)
            || object_type_id(obj_ptr) != crate::object::class_instance_type_id(target_class)
            || crate::object::object_shape_id(obj_ptr)
                != crate::object::class_instance_shape_id(current_class)
            || crate::object::class_instance_shape_id(current_class)
                != crate::object::class_instance_shape_id(target_class)
            || crate::object::class_exception_layout_root(current_class)
                != crate::object::class_exception_layout_root(target_class)
            || intrinsic_layout_owner(_py, current_class)
                != intrinsic_layout_owner(_py, target_class)
        {
            return None;
        }

        let current_slots = crate::builtins::attr::class_slots_info(_py, current_class)?;
        let target_slots = crate::builtins::attr::class_slots_info(_py, target_class)?;
        if current_slots != target_slots {
            return None;
        }

        // Ordinary slots may have different solid owners: same-slot siblings
        // remain compatible after their intrinsic storage owner agrees.
        if !crate::object::class_layout::visible_fields_match(_py, current_class, target_class) {
            return None;
        }
        let dictionary_backed = crate::object::field_storage::dictionary_backed(obj_ptr);
        if current_size == target_size
            && crate::object::class_layout::fields_match(_py, current_class, target_class)
            && (dictionary_backed
                || crate::object::native_instance::field_payload_size(obj_ptr) >= target_size)
        {
            return Some(ClassAttachment::Inline);
        }
        // Native payloads keep inferred attributes in their dictionary and
        // have no inferred rows, so only a plain instance reaches this point.
        (current_slots.allows_dict
            && crate::object::object_has_class_shape(obj_ptr)
            && !crate::object::native_instance::has_fields(obj_ptr))
        .then_some(ClassAttachment::Dictionary)
    }
}

fn reject_class_attachment<T: ExceptionSentinel>(_py: &PyToken<'_>) -> T {
    raise_exception::<T>(_py, BuiltinExc::TypeError, CLASS_ATTACHMENT_LAYOUT_ERROR)
}

fn reject_immutable_class(py: &PyToken<'_>) -> Result<(), ()> {
    raise_exception::<()>(
        py,
        BuiltinExc::TypeError,
        "__class__ assignment only supported for mutable types or ModuleType subclasses",
    );
    Err(())
}

/// `object.__class__ = value` (CPython `object_set_class`).
pub(crate) unsafe fn object_set_class(
    _py: &PyToken<'_>,
    object: u64,
    class_bits: u64,
) -> Result<(), ()> {
    unsafe {
        let Some(class_ptr) = obj_from_bits(class_bits)
            .as_ptr()
            .filter(|class| object_type_id(*class) == TYPE_ID_TYPE)
        else {
            let received = crate::builtins::type_names::object_type_name(
                _py,
                TypeNameForm::TpName,
                class_bits,
            );
            raise_exception::<()>(
                _py,
                BuiltinExc::TypeError,
                &format!("__class__ must be set to a class, not '{received}' object"),
            );
            return Err(());
        };
        if crate::object::class_finish_definition(_py, class_ptr).is_err() {
            return Err(());
        }

        // An immediate value, a task and a native kind without a class edge are
        // instances of an immutable class.
        let Some((obj_ptr, current_class_bits, current_class)) = obj_from_bits(object)
            .as_ptr()
            .filter(|object| {
                !crate::object::object_shape_is_task(crate::object::object_shape_id(*object))
            })
            .and_then(|object| {
                let class = object_class_bits(object);
                Some((object, class, obj_from_bits(class).as_ptr()?))
            })
        else {
            return reject_immutable_class(_py);
        };
        if object_type_id(current_class) != TYPE_ID_TYPE
            || crate::object::class_finish_definition(_py, current_class).is_err()
        {
            return Err(());
        }
        // The exact class's declared immutable policy controls reassignment;
        // neither bank membership nor static ancestry makes a heap subclass
        // immutable. Modules retain Python's explicit reassignment exception.
        let module_assignment = crate::object::class_instance_type_id(current_class)
            == crate::TYPE_ID_MODULE
            && crate::object::class_instance_type_id(class_ptr) == crate::TYPE_ID_MODULE;
        if !module_assignment
            && (crate::object::class_is_immutable(_py, current_class)
                || crate::object::class_is_immutable(_py, class_ptr))
        {
            return reject_immutable_class(_py);
        }
        if current_class_bits == class_bits {
            return Ok(());
        }
        let Some(attachment) = class_attachment(_py, obj_ptr, current_class, class_ptr) else {
            raise_exception::<()>(
                _py,
                BuiltinExc::TypeError,
                &format!(
                    "__class__ assignment: '{}' object layout differs from '{}'",
                    class_type_name(_py, TypeNameForm::TpName, class_bits),
                    class_type_name(_py, TypeNameForm::TpName, current_class_bits),
                ),
            );
            return Err(());
        };
        if attachment == ClassAttachment::Dictionary {
            // Materialize only for a replacement that will commit, so a refused
            // edge leaves the instance exactly as it was.
            if !crate::object::object_admits_class_edge(_py, obj_ptr, class_bits) {
                reject_class_attachment::<()>(_py);
                return Err(());
            }
            if crate::object::field_storage::materialize(_py, obj_ptr).is_none() {
                return Err(());
            }
        }
        if !object_replace_class_edge(_py, obj_ptr, class_bits, ClassEdgeOwnership::Owned) {
            reject_class_attachment::<()>(_py);
            return Err(());
        }
        Ok(())
    }
}

/// # Safety
/// `obj_ptr_bits` must encode a valid Molt object header that can be mutated,
/// and `class_bits` must encode a valid Molt type object.
pub(crate) unsafe fn molt_object_set_class_attached_body(
    _py: &crate::PyToken<'_>,
    obj_ptr_bits: u64,
    class_bits: u64,
) -> u64 {
    unsafe {
        crate::with_attached_entry_nopanic!(_py, _py, {
            let Some(obj_ptr) = crate::provenance::abi::mut_ptr::<u8>(obj_ptr_bits) else {
                return MoltObject::none().bits();
            };
            let _ = object_set_class(_py, MoltObject::from_ptr(obj_ptr).bits(), class_bits);
            MoltObject::none().bits()
        })
    }
}

include!("../../attached_exports_generated/builtins/types/class_model.rs");
