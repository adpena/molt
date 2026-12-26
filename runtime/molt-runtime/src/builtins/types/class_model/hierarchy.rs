use super::*;
use crate::BuiltinExc;
use crate::RuntimeName;
use crate::object::class_layout::{BestBase, NativeLayout};
use crate::object::seq_access::snapshot;
use crate::runtime_flags::{self, RuntimeFlag};

/// The MRO, or the classes that no order can place.
fn compute_mro(class_bits: u64, bases: &[u64]) -> Result<Vec<u64>, Vec<u64>> {
    let mut seqs = Vec::with_capacity(bases.len() + 1);
    for base in bases {
        seqs.push(class_mro_vec(*base));
    }
    seqs.push(bases.to_vec());
    let mut out = vec![class_bits];
    let merged = molt_obj_model::hierarchy::c3_merge(&seqs)?;
    out.extend(merged);
    Ok(out)
}

/// CPython's `set_mro_error`: it asks each class for `__name__` and writes the
/// names as C strings into a buffer of 1000 bytes.
fn raise_mro_error(py: &PyToken<'_>, classes: &[u64]) {
    const TEXT_BYTES: usize = 999;
    let space = if crate::object::ops_sys::runtime_target_at_least(py, 3, 13) {
        ' '
    } else {
        '\n'
    };
    let mut text =
        format!("Cannot create a consistent method resolution{space}order (MRO) for bases")
            .into_bytes();
    for (index, &class) in classes.iter().enumerate() {
        if text.len() > TEXT_BYTES {
            break;
        }
        if index != 0 {
            text.push(b',');
        }
        text.push(b' ');
        let name = match crate::lookup_attribute(py, class, crate::NameId::DunderName.bits(py))
            .into_result()
        {
            Ok(Some(name)) => name,
            Ok(None) => crate::molt_repr_from_obj_attached_body(py, class),
            Err(()) => return,
        };
        if crate::exception_pending(py) {
            dec_ref_bits(py, name);
            return;
        }
        let value = crate::object::ops_format::string_obj_bytes(obj_from_bits(name));
        let strict = value.is_none() || crate::object::ops_string::require_strict_utf8(py, name);
        dec_ref_bits(py, name);
        if !strict {
            return;
        }
        let value = value.unwrap_or_else(|| b"?".to_vec());
        text.extend(value.iter().copied().take_while(|&byte| byte != 0));
    }
    text.truncate(TEXT_BYTES);
    match crate::object::ops_encoding::decode_bytes_text("utf-8", "strict", &text) {
        Ok((text, _)) => {
            crate::builtins::exceptions::raise_exception_bytes(py, BuiltinExc::TypeError, &text)
        }
        Err(error) => error.raise(py, &text),
    }
}

/// `__bases__` assignment is outside Molt's verified subset (spec 0216): class
/// layouts, method resolution orders and devirtualized calls are compiled
/// against the bases a class is created with.
pub(crate) const BASES_REASSIGNMENT_ERROR: &str = "cannot assign __bases__ once a class's layout is fixed; \
     Molt compiles layouts and method resolution against the bases given at class creation";

/// Validate class-independent base layout facts before dynamic type allocation.
/// The static base setter consumes this same authority; duplicate-base/MRO
/// rejection remains a postallocation type-construction phase.
pub(crate) fn prepare_class_base_layout(
    _py: &PyToken<'_>,
    bases: &[u64],
    class_ptr: Option<*mut u8>,
) -> Result<Option<BestBase>, ()> {
    for &base in bases {
        let Some(base_ptr) = obj_from_bits(base).as_ptr() else {
            raise_exception::<()>(_py, BuiltinExc::TypeError, "base must be a type object");
            return Err(());
        };
        unsafe {
            if object_type_id(base_ptr) != TYPE_ID_TYPE {
                // Native classes carry their own readiness and BASETYPE fact.
                // Admission belongs here, after metaclass preparation and the
                // class body, never in resolve_bases or namespace preparation.
                let native = match crate::object::class_layout::real_class_view(base) {
                    Ok(Some(native)) => native,
                    Ok(None) => {
                        raise_exception::<()>(
                            _py,
                            BuiltinExc::TypeError,
                            "base must be a type object",
                        );
                        return Err(());
                    }
                    Err(()) => {
                        crate::cpython_abi_hooks::propagate_native_failure(_py, "base type");
                        return Err(());
                    }
                };
                if molt_cpython_abi::api::typeobj::PyType_Ready(native) < 0 {
                    crate::cpython_abi_hooks::propagate_native_failure(_py, "base readiness");
                    return Err(());
                }
                if (*native).tp_flags & molt_cpython_abi::abi_types::Py_TPFLAGS_BASETYPE == 0 {
                    let name =
                        molt_cpython_abi::api::typeobj::type_name_with_precision(native, 100);
                    raise_exception::<()>(
                        _py,
                        BuiltinExc::TypeError,
                        &format!("type '{name}' is not an acceptable base type"),
                    );
                } else {
                    // A semantic class view does not make foreign C storage a
                    // managed field layout. Keep the existing capability boundary.
                    raise_exception::<()>(
                        _py,
                        BuiltinExc::TypeError,
                        "native C class storage cannot be inherited by a managed class",
                    );
                }
                return Err(());
            }
            // Py_TPFLAGS_BASETYPE limits Python class creation. A class with
            // declared native slots is one the runtime itself builds.
            if crate::object::class_is_not_base(_py, base_ptr)
                && !class_ptr.is_some_and(|class| {
                    crate::object::class_storage::class_declares(
                        class,
                        crate::object::class_storage::ClassDeclaration::NativeSlotLayout,
                    )
                })
            {
                let name = crate::builtins::classes::class_tp_name_text(_py, base);
                raise_exception::<()>(
                    _py,
                    BuiltinExc::TypeError,
                    &format!("type '{name}' is not an acceptable base type"),
                );
                return Err(());
            }
            if Some(base_ptr) == class_ptr {
                raise_exception::<()>(
                    _py,
                    BuiltinExc::TypeError,
                    "class cannot inherit from itself",
                );
                return Err(());
            }
        }
    }
    unsafe { crate::object::class_layout::select_best_base(_py, bases) }
}

pub(crate) fn molt_class_set_base_attached_body(
    _py: &crate::PyToken<'_>,
    class: u64,
    bases: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        let _ = class_set_base(py, class, bases);
        MoltObject::none().bits()
    })
}

pub(crate) fn class_set_base(_py: &PyToken<'_>, class_bits: u64, base_bits: u64) -> Result<(), ()> {
    let class_obj = obj_from_bits(class_bits);
    let Some(class_ptr) = class_obj.as_ptr() else {
        return Err(());
    };
    unsafe {
        if object_type_id(class_ptr) != TYPE_ID_TYPE {
            return Err(());
        }
        if crate::object::class_definition_is_finished(class_ptr)
            || crate::object::layout::class_slot_declaration_bits(class_ptr) != 0
        {
            raise_exception::<()>(_py, BuiltinExc::TypeError, BASES_REASSIGNMENT_ERROR);
            return Err(());
        }
    }
    inc_ref_bits(_py, class_bits);
    let _class_owner = crate::PtrDropGuard::new(_py, class_ptr);
    let original_bases = unsafe { class_bases_bits(class_ptr) };
    if original_bases != 0 {
        inc_ref_bits(_py, original_bases);
    }
    let _original_bases_owner = obj_from_bits(original_bases)
        .as_ptr()
        .map(|__ptr| crate::PtrDropGuard::new(_py, __ptr));
    let mut bases_vec = Vec::new();
    let bases_bits = if obj_from_bits(base_bits).is_none() || base_bits == 0 {
        let tuple_ptr = alloc_tuple(_py, &[]);
        if tuple_ptr.is_null() {
            return Err(());
        }
        MoltObject::from_ptr(tuple_ptr).bits()
    } else {
        let base_obj = obj_from_bits(base_bits);
        let Some(base_ptr) = base_obj.as_ptr() else {
            raise_exception::<()>(
                _py,
                BuiltinExc::TypeError,
                "base must be a type object or tuple of types",
            );
            return Err(());
        };
        unsafe {
            match object_type_id(base_ptr) {
                TYPE_ID_TYPE => {
                    bases_vec.push(base_bits);
                    let tuple_ptr = alloc_tuple(_py, &[base_bits]);
                    if tuple_ptr.is_null() {
                        return Err(());
                    }
                    MoltObject::from_ptr(tuple_ptr).bits()
                }
                TYPE_ID_TUPLE => {
                    let Some(bases) = snapshot(_py, base_ptr, "class base tuple allocation failed")
                    else {
                        return Err(());
                    };
                    bases_vec.extend_from_slice(&bases);
                    let tuple_ptr = alloc_tuple(_py, &bases_vec);
                    if tuple_ptr.is_null() {
                        return Err(());
                    }
                    MoltObject::from_ptr(tuple_ptr).bits()
                }
                _ => {
                    raise_exception::<()>(
                        _py,
                        BuiltinExc::TypeError,
                        "base must be a type object or tuple of types",
                    );
                    return Err(());
                }
            }
        }
    };

    let mut bases_owner = crate::PtrDropGuard::new(
        _py,
        obj_from_bits(bases_bits)
            .as_ptr()
            .expect("owned base tuple"),
    );
    if bases_vec.is_empty() {
        bases_vec = class_bases_vec(bases_bits);
    }
    let mut seen = HashSet::new();
    for base in &bases_vec {
        if !seen.insert(*base) {
            let name = class_name_for_error(*base);
            let msg = format!("duplicate base class {name}");
            raise_exception::<()>(_py, BuiltinExc::TypeError, &msg);
            return Err(());
        }
    }
    let best = prepare_class_base_layout(_py, &bases_vec, Some(class_ptr))?;
    let inherited = NativeLayout::inherited(best);
    if !unsafe { crate::object::class_can_inherit_instance_shape_id(class_ptr, inherited.shape) } {
        raise_exception::<()>(
            _py,
            BuiltinExc::TypeError,
            "inherited native payload shape conflicts with class layout",
        );
        return Err(());
    }
    if !unsafe { crate::object::class_can_inherit_instance_type_id(class_ptr, inherited.type_id) } {
        raise_exception::<()>(
            _py,
            BuiltinExc::TypeError,
            "inherited native instance kind conflicts with class layout",
        );
        return Err(());
    }
    if !unsafe {
        crate::object::class_can_inherit_exception_layout_root(class_ptr, inherited.exception)
    } {
        raise_exception::<()>(
            _py,
            BuiltinExc::TypeError,
            "inherited exception payload conflicts with class layout",
        );
        return Err(());
    }

    if unsafe {
        class_bases_bits(class_ptr) != original_bases
            || crate::object::class_definition_is_finished(class_ptr)
            || crate::object::layout::class_slot_declaration_bits(class_ptr) != 0
    } {
        raise_exception::<()>(
            _py,
            BuiltinExc::RuntimeError,
            "class bases changed during hierarchy admission",
        );
        return Err(());
    }

    let mro = match compute_mro(class_bits, &bases_vec) {
        Ok(mro) => mro,
        Err(classes) => {
            raise_mro_error(_py, &classes);
            return Err(());
        }
    };
    let mro_ptr = alloc_tuple(_py, &mro);
    if mro_ptr.is_null() {
        return Err(());
    }
    let mro_bits = MoltObject::from_ptr(mro_ptr).bits();

    unsafe {
        use crate::object::class_storage::ClassReferenceSlot;
        let bases_name = crate::NameId::DunderBases.bits(_py);
        let Some(mut publication) =
            crate::builtins::attributes::TypeMutation::prepare(_py, class_ptr, bases_name)
        else {
            dec_ref_bits(_py, mro_bits);
            return Err(());
        };
        // The typed slots are the only home of `__bases__` and `__mro__`;
        // `type`'s data descriptors serve them, as CPython's type getsets do,
        // so the class namespace never mirrors them. Adopt both new edges
        // before releasing either old one, and keep the displaced owners
        // through layout publication: an earlier release could run a
        // finalizer that observes a half-published hierarchy.
        let old_bases = ClassReferenceSlot::Bases.exchange_owned(class_ptr, bases_bits);
        crate::object::class_subclasses::rebase(class_ptr, old_bases, bases_bits);
        bases_owner.release();
        let old_mro = ClassReferenceSlot::Mro.exchange_owned(class_ptr, mro_bits);
        let bases_updated = old_bases != bases_bits;
        let mro_updated = old_mro != mro_bits;
        if bases_updated || mro_updated {
            let published =
                crate::object::class_inherit_instance_type_id(class_ptr, inherited.type_id);
            debug_assert!(
                published,
                "validated instance-kind publication must succeed"
            );
            let shape_published =
                crate::object::class_inherit_instance_shape_id(class_ptr, inherited.shape);
            debug_assert!(
                shape_published,
                "validated instance-shape publication must succeed"
            );
            let exception_layout_published =
                crate::object::class_inherit_exception_layout_root(class_ptr, inherited.exception);
            debug_assert!(
                exception_layout_published,
                "validated exception-layout publication must succeed"
            );
            if let Some(best) = best {
                crate::object::class_subclasses::inherit_under_walk_lock(|| {
                    crate::object::class_storage::class_inherit_pattern_flags(
                        class_ptr,
                        best,
                        &mro[1..],
                    );
                });
            }
        }
        // Invalidate the committed hierarchy before the first displaced owner
        // can reenter Python.
        let published = publication.publish();
        dec_ref_bits(_py, old_bases);
        dec_ref_bits(_py, old_mro);
        if !published {
            return Err(());
        }
    }
    Ok(())
}

pub(crate) fn molt_class_apply_set_name_attached_body(
    _py: &crate::PyToken<'_>,
    class_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let Some(class_ptr) = obj_from_bits(class_bits).as_ptr() else {
            return MoltObject::none().bits();
        };
        unsafe {
            if object_type_id(class_ptr) != TYPE_ID_TYPE {
                return MoltObject::none().bits();
            }
            // The public finalization entrypoint includes slot layout. The
            // canonical type constructor calls the descriptor phase directly
            // because it has already established layout and published cells.
            if crate::object::class_finish_definition(_py, class_ptr).is_ok() {
                class_apply_descriptor_names(_py, class_ptr);
            }
        }
        MoltObject::none().bits()
    })
}

/// Apply descriptor names in snapshot order through special-method lookup.
/// The caller has established layout and published both compiler cells.
pub(crate) unsafe fn class_apply_descriptor_names(_py: &PyToken<'_>, class_ptr: *mut u8) -> bool {
    unsafe {
        let class_bits = MoltObject::from_ptr(class_ptr).bits();
        let trace_set_name = runtime_flags::enabled(RuntimeFlag::MOLT_TRACE_SET_NAME);
        let dict_bits = class_dict_bits(class_ptr);
        let Some(dict_ptr) = obj_from_bits(dict_bits).as_ptr() else {
            return false;
        };
        let Some(entries) = crate::object::ops_dict::dict_snapshot(
            _py,
            dict_ptr,
            crate::object::ops_dict::DictSnapshotKind::Entries,
        ) else {
            return false;
        };
        for pair in entries.as_chunks::<2>().0 {
            let name_bits = pair[0];
            let value_bits = pair[1];
            let set_name = match crate::builtins::attr::lookup_special_method(
                _py,
                value_bits,
                crate::NameId::DunderSetName,
            )
            .into_result()
            {
                Ok(Some(value)) => value,
                Ok(None) => continue,
                Err(()) => return false,
            };
            if trace_set_name {
                let class_name = class_name_for_error(class_bits);
                let key = string_obj_to_owned(obj_from_bits(name_bits))
                    .unwrap_or_else(|| "<non-str>".to_string());
                let value_type_id = obj_from_bits(value_bits)
                    .as_ptr()
                    .map(|ptr| object_type_id(ptr))
                    .unwrap_or(0);
                let set_name_type_id = obj_from_bits(set_name)
                    .as_ptr()
                    .map(|ptr| object_type_id(ptr))
                    .unwrap_or(0);
                let set_name_type = type_name(_py, obj_from_bits(set_name));
                eprintln!(
                    "molt set_name: class={} key={} val_type_id={} set_name_type_id={} set_name_type={}",
                    class_name, key, value_type_id, set_name_type_id, set_name_type,
                );
            }
            let result = call_callable2(_py, set_name, class_bits, name_bits);
            crate::call::discard_owned_call_result(_py, result);
            dec_ref_bits(_py, set_name);
            if exception_pending(_py) {
                class_set_name_error_note(_py, class_bits, name_bits, value_bits);
                return false;
            }
        }
        true
    }
}

// All pinned reference interpreters (3.12.13/3.13.11/3.14.3) preserve the
// descriptor exception and append this note. A failure while constructing
// the note instead chains the original exception as its context.
unsafe fn class_set_name_error_note(
    _py: &PyToken<'_>,
    class_bits: u64,
    name_bits: u64,
    value_bits: u64,
) {
    use crate::builtins::exceptions::{ExceptionFieldSlot, exception_replace_field_bits};
    let Some(original) = crate::exception_last_bits_noinc(_py) else {
        return;
    };
    inc_ref_bits(_py, original);
    crate::molt_exception_clear_attached_body(_py);
    let name_repr_bits = crate::molt_repr_builtin_attached_body(_py, name_bits);
    if !exception_pending(_py) {
        let name_repr = string_obj_to_owned(obj_from_bits(name_repr_bits));
        if let Some(name_repr) = name_repr {
            let descriptor_name: String = type_name(_py, obj_from_bits(value_bits))
                .chars()
                .take(100)
                .collect();
            let class_name: String = class_name_for_error(class_bits).chars().take(100).collect();
            let note = format!(
                "Error calling __set_name__ on '{}' instance {} in '{}'",
                descriptor_name, name_repr, class_name,
            );
            let note_ptr = alloc_string(_py, note.as_bytes());
            if !note_ptr.is_null() {
                let note_bits = MoltObject::from_ptr(note_ptr).bits();
                let result = crate::builtins::exceptions::molt_exception_add_note_attached_body(
                    _py, original, note_bits,
                );
                crate::call::discard_owned_call_result(_py, result);
                dec_ref_bits(_py, note_bits);
            }
        }
    }
    dec_ref_bits(_py, name_repr_bits);
    if let Some(note_error) = crate::exception_last_bits_noinc(_py) {
        if let Err(message) =
            exception_replace_field_bits(_py, note_error, ExceptionFieldSlot::Context, original)
        {
            let _ = raise_exception::<u64>(_py, BuiltinExc::RuntimeError, message);
        }
    } else {
        crate::molt_exception_set_last_attached_body(_py, original);
    }
    dec_ref_bits(_py, original);
}

pub(crate) fn molt_class_layout_version_attached_body(
    _py: &crate::PyToken<'_>,
    class_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let class_obj = obj_from_bits(class_bits);
        let Some(class_ptr) = class_obj.as_ptr() else {
            return MoltObject::none().bits();
        };
        unsafe {
            if object_type_id(class_ptr) != TYPE_ID_TYPE {
                return MoltObject::none().bits();
            }
            MoltObject::from_int(class_layout_version_bits(class_ptr) as i64).bits()
        }
    })
}

/// Stamp the class a compiled class statement just created with that
/// statement's identity (HF-220). `definition_slot` is the raw program slot the
/// program bound to the statement's definition symbol. Layout guards compare
/// this identity, never a class binding, so rebinding a name cannot redirect
/// them. A class takes one identity, from the statement that created it.
pub(crate) fn molt_class_set_definition_attached_body(
    _py: &crate::PyToken<'_>,
    class_bits: u64,
    definition_slot: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let Some(class_ptr) = obj_from_bits(class_bits).as_ptr() else {
            return raise_exception::<_>(
                _py,
                BuiltinExc::SystemError,
                "class definition expects a class",
            );
        };
        let Some(definition) =
            crate::object::layout::ClassDefinition::from_program_slot(definition_slot)
        else {
            return raise_exception::<_>(
                _py,
                BuiltinExc::SystemError,
                "class definition slot out of range",
            );
        };
        unsafe {
            if object_type_id(class_ptr) != TYPE_ID_TYPE {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::SystemError,
                    "class definition expects a class",
                );
            }
            if !crate::object::layout::class_set_definition(class_ptr, definition) {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::SystemError,
                    "class already carries a class statement identity",
                );
            }
        }
        MoltObject::none().bits()
    })
}

include!("../../../attached_exports_generated/builtins/types/class_model/hierarchy.rs");
