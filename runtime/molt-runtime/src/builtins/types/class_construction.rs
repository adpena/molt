use super::*;
use crate::BuiltinExc;
use crate::RuntimeName;
use crate::TypeNameForm;
use crate::builtins::type_names::{class_type_name, object_type_name};
use crate::object::class_layout::{try_is_real_instance, try_is_real_subtype};
use crate::object::seq_access::with_immutable_tuple_slice;

struct PreparedClassState {
    metaclass_bits: u64,
    namespace_bits: u64,
    kwds_bits: u64,
}

pub(crate) fn call_vararg_args(
    _py: &PyToken<'_>,
    func_name: &str,
    args_bits: u64,
) -> Option<Vec<u64>> {
    let Some(args_ptr) = obj_from_bits(args_bits).as_ptr() else {
        let msg = format!("{func_name}() expects positional arguments tuple");
        let _ = raise_exception::<u64>(_py, BuiltinExc::TypeError, &msg);
        return None;
    };
    unsafe {
        if object_type_id(args_ptr) != TYPE_ID_TUPLE {
            let msg = format!("{func_name}() expects positional arguments tuple");
            let _ = raise_exception::<u64>(_py, BuiltinExc::TypeError, &msg);
            return None;
        }
    }
    unsafe { with_immutable_tuple_slice(args_ptr, |args| args.to_vec()) }
}

/// Keyword names and their retained source values share one callback lifetime.
pub(crate) struct CallKeywords<'a, 'py> {
    entries: crate::object::seq_access::PinnedSequenceSnapshot<'a, 'py>,
}

impl CallKeywords<'_, '_> {
    pub(crate) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
    pub(crate) fn iter(&self) -> impl Iterator<Item = (u64, u64)> + '_ {
        self.entries
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&[name, value]| (name, value))
    }
}

pub(crate) fn call_vararg_kwargs<'a, 'py>(
    _py: &'a PyToken<'py>,
    func_name: &str,
    kwargs_bits: u64,
) -> Option<CallKeywords<'a, 'py>> {
    let Some(kwargs_ptr) = obj_from_bits(kwargs_bits).as_ptr() else {
        let msg = format!("{func_name}() expects keyword arguments dict");
        let _ = raise_exception::<u64>(_py, BuiltinExc::TypeError, &msg);
        return None;
    };
    unsafe {
        if object_type_id(kwargs_ptr) != TYPE_ID_DICT {
            let msg = format!("{func_name}() expects keyword arguments dict");
            let _ = raise_exception::<u64>(_py, BuiltinExc::TypeError, &msg);
            return None;
        }
    }
    let order = unsafe {
        crate::object::ops_dict::dict_snapshot(
            _py,
            kwargs_ptr,
            crate::object::ops_dict::DictSnapshotKind::Entries,
        )
    }?;
    for &[name, _] in order.as_chunks::<2>().0 {
        if !obj_from_bits(name)
            .as_ptr()
            .is_some_and(|ptr| unsafe { object_type_id(ptr) == TYPE_ID_STRING })
        {
            return raise_exception::<_>(_py, BuiltinExc::TypeError, "keywords must be strings");
        }
    }
    Some(CallKeywords { entries: order })
}

fn copy_kwds_mapping(_py: &PyToken<'_>, kwds_bits: u64) -> Option<u64> {
    let dict_ptr = alloc_dict_with_pairs(_py, &[]);
    if dict_ptr.is_null() {
        return None;
    }
    let dict_bits = MoltObject::from_ptr(dict_ptr).bits();
    if !obj_from_bits(kwds_bits).is_none()
        && !unsafe {
            dict_update_apply(_py, crate::DictUpdateTarget::Storage(dict_bits), kwds_bits)
        }
    {
        dec_ref_bits(_py, dict_bits);
        return None;
    }
    Some(dict_bits)
}

pub(crate) fn call_with_kwargs(
    _py: &PyToken<'_>,
    callable_bits: u64,
    positional: &[u64],
    kwargs_bits: u64,
) -> u64 {
    let mapping = if let Some(kwargs_ptr) = obj_from_bits(kwargs_bits).as_ptr() {
        if unsafe { object_type_id(kwargs_ptr) } != TYPE_ID_DICT {
            return raise_exception::<_>(
                _py,
                BuiltinExc::TypeError,
                "keyword arguments must be a dict",
            );
        }
        kwargs_bits
    } else {
        MoltObject::none().bits()
    };
    unsafe { crate::call::bind::call_bind_capi(_py, callable_bits, None, positional, mapping) }
}

/// CPython's `_PyType_CalculateMetaclass`: the most derived class among
/// `metaclass` and the classes of `bases`. The answer is owned; `None` leaves
/// the error set.
pub(super) fn calculate_metaclass(py: &PyToken<'_>, metaclass: u64, bases: &[u64]) -> Option<u64> {
    inc_ref_bits(py, metaclass);
    let mut winner = metaclass;
    for &base in bases {
        let candidate = class_model::type_of_owned(py, base);
        // `Some(true)` takes the candidate, `Some(false)` keeps the winner.
        let choice = if exception_pending(py) {
            None
        } else {
            let relation = unsafe {
                try_is_real_subtype(py, winner, candidate).and_then(|keeps| {
                    if keeps {
                        return Ok(Some(false));
                    }
                    let takes = try_is_real_subtype(py, candidate, winner)?;
                    Ok(takes.then_some(true))
                })
            };
            match relation {
                Ok(Some(choice)) => Some(choice),
                Ok(None) => {
                    raise_exception::<()>(
                        py,
                        BuiltinExc::TypeError,
                        "metaclass conflict: the metaclass of a derived class must be a (non-strict) subclass of the metaclasses of all its bases",
                    );
                    None
                }
                Err(()) => {
                    crate::cpython_abi_hooks::propagate_native_failure(py, "metaclass relation");
                    None
                }
            }
        };
        match choice {
            Some(true) => dec_ref_bits(py, std::mem::replace(&mut winner, candidate)),
            Some(false) => dec_ref_bits(py, candidate),
            None => {
                dec_ref_bits(py, candidate);
                dec_ref_bits(py, winner);
                return None;
            }
        }
    }
    Some(winner)
}

/// Refuse a class whose metaclass is a C type, before that type runs. The text
/// of CPython for a base that it refuses comes first.
pub(super) fn refuse_native_metaclass(
    py: &PyToken<'_>,
    metaclass: u64,
    bases: &[u64],
) -> Result<(), ()> {
    use crate::object::native_base::{BaseRefusal, is_native_metaclass};
    if !unsafe { is_native_metaclass(metaclass) } {
        return Ok(());
    }
    class_model::prepare_class_base_layout(py, bases, None)?;
    BaseRefusal::NativeMetaclass(metaclass).raise(py);
    Err(())
}

/// `type.__new__` takes real bases only. A value that stands for other bases
/// goes through `types.new_class` or a class statement first.
pub(super) fn refuse_unresolved_bases(py: &PyToken<'_>, bases: &[u64]) -> Result<(), ()> {
    for &base in bases {
        match unsafe { try_is_real_instance(py, base, builtin_classes(py).type_obj) } {
            Ok(true) => continue,
            Ok(false) => {}
            Err(()) => {
                crate::cpython_abi_hooks::propagate_native_failure(py, "base type");
                return Err(());
            }
        }
        let name = crate::NameId::DunderMroEntries.bits(py);
        if exception_pending(py) {
            return Err(());
        }
        match crate::lookup_attribute(py, base, name) {
            crate::AttributeLookup::Missing => {}
            crate::AttributeLookup::Error => return Err(()),
            crate::AttributeLookup::Found(entries) => {
                dec_ref_bits(py, entries);
                raise_exception::<()>(
                    py,
                    BuiltinExc::TypeError,
                    "type() doesn't support MRO entry resolution; use types.new_class()",
                );
                return Err(());
            }
        }
    }
    Ok(())
}

fn resolve_bases_impl(_py: &PyToken<'_>, bases_bits: u64) -> u64 {
    let Some(bases_tuple_bits) = (unsafe { tuple_from_iter_bits(_py, bases_bits) }) else {
        return MoltObject::none().bits();
    };
    let Some(bases_tuple_ptr) = obj_from_bits(bases_tuple_bits).as_ptr() else {
        dec_ref_bits(_py, bases_tuple_bits);
        return MoltObject::none().bits();
    };
    let Some(bases) =
        (unsafe { with_immutable_tuple_slice(bases_tuple_ptr, |bases| bases.to_vec()) })
    else {
        dec_ref_bits(_py, bases_tuple_bits);
        return MoltObject::none().bits();
    };
    let Some(mro_entries_name_bits) = crate::NameId::DunderMroEntries.owned_bits(_py) else {
        dec_ref_bits(_py, bases_tuple_bits);
        return MoltObject::none().bits();
    };
    let mut out: Vec<u64> = Vec::new();
    let mut updated = false;
    // Keep any temporary tuples (including bases_tuple_bits and __mro_entries__ results) alive
    // until we materialize the final resolved bases tuple. Otherwise, elements that are only
    // referenced by those temporary tuples may be freed, leaving dangling bits in `out`.
    let mut keepalive_tuples: Vec<u64> = Vec::new();

    for (idx, base_bits) in bases.iter().copied().enumerate() {
        // Type inquiry is semantic. A native class has foreign storage, but
        // must never enter the non-type __mro_entries__ protocol.
        let is_type =
            match unsafe { try_is_real_instance(_py, base_bits, builtin_classes(_py).type_obj) } {
                Ok(value) => value,
                Err(()) => {
                    crate::cpython_abi_hooks::propagate_native_failure(_py, "base type");
                    for bits in keepalive_tuples.drain(..) {
                        dec_ref_bits(_py, bits);
                    }
                    dec_ref_bits(_py, mro_entries_name_bits);
                    dec_ref_bits(_py, bases_tuple_bits);
                    return MoltObject::none().bits();
                }
            };
        if is_type {
            if updated {
                out.push(base_bits);
            }
            continue;
        }
        let mro_entries_bits = match crate::lookup_attribute(_py, base_bits, mro_entries_name_bits)
        {
            crate::AttributeLookup::Found(bits) => bits,
            crate::AttributeLookup::Missing => {
                if updated {
                    out.push(base_bits);
                }
                continue;
            }
            crate::AttributeLookup::Error => {
                for bits in keepalive_tuples.drain(..) {
                    dec_ref_bits(_py, bits);
                }
                dec_ref_bits(_py, mro_entries_name_bits);
                dec_ref_bits(_py, bases_tuple_bits);
                return MoltObject::none().bits();
            }
        };
        if !updated {
            out.extend_from_slice(&bases[..idx]);
            updated = true;
        }
        let resolved_bits = unsafe { call_callable1(_py, mro_entries_bits, bases_bits) };
        dec_ref_bits(_py, mro_entries_bits);
        if exception_pending(_py) {
            for bits in keepalive_tuples.drain(..) {
                dec_ref_bits(_py, bits);
            }
            dec_ref_bits(_py, mro_entries_name_bits);
            dec_ref_bits(_py, bases_tuple_bits);
            return MoltObject::none().bits();
        }
        let Some(resolved_ptr) = obj_from_bits(resolved_bits).as_ptr() else {
            for bits in keepalive_tuples.drain(..) {
                dec_ref_bits(_py, bits);
            }
            dec_ref_bits(_py, mro_entries_name_bits);
            dec_ref_bits(_py, bases_tuple_bits);
            return MoltObject::none().bits();
        };
        unsafe {
            if object_type_id(resolved_ptr) != TYPE_ID_TUPLE {
                dec_ref_bits(_py, resolved_bits);
                for bits in keepalive_tuples.drain(..) {
                    dec_ref_bits(_py, bits);
                }
                dec_ref_bits(_py, mro_entries_name_bits);
                dec_ref_bits(_py, bases_tuple_bits);
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::TypeError,
                    "__mro_entries__ must return a tuple",
                );
            }
            let copied = with_immutable_tuple_slice(resolved_ptr, |resolved| {
                out.extend_from_slice(resolved);
            });
            if copied.is_none() {
                dec_ref_bits(_py, resolved_bits);
                for bits in keepalive_tuples.drain(..) {
                    dec_ref_bits(_py, bits);
                }
                dec_ref_bits(_py, mro_entries_name_bits);
                dec_ref_bits(_py, bases_tuple_bits);
                return MoltObject::none().bits();
            }
        }
        // Keep the returned tuple alive until after we allocate the final output tuple.
        keepalive_tuples.push(resolved_bits);
    }

    dec_ref_bits(_py, mro_entries_name_bits);
    if !updated {
        dec_ref_bits(_py, bases_tuple_bits);
        inc_ref_bits(_py, bases_bits);
        return bases_bits;
    }
    let out_ptr = alloc_tuple(_py, out.as_slice());
    // Now that `out_ptr` has taken ownership (via inc-refs) of the elements, we can drop the
    // temporary tuples that were keeping the elements alive.
    for bits in keepalive_tuples.drain(..) {
        dec_ref_bits(_py, bits);
    }
    dec_ref_bits(_py, bases_tuple_bits);
    if out_ptr.is_null() {
        return MoltObject::none().bits();
    }
    MoltObject::from_ptr(out_ptr).bits()
}

fn prepare_class_impl(
    _py: &PyToken<'_>,
    name_bits: u64,
    bases_bits: u64,
    kwds_bits: u64,
) -> Option<PreparedClassState> {
    let kwds_copy_bits = copy_kwds_mapping(_py, kwds_bits)?;
    let Some(kwds_copy_ptr) = obj_from_bits(kwds_copy_bits).as_ptr() else {
        dec_ref_bits(_py, kwds_copy_bits);
        return None;
    };
    unsafe {
        if object_type_id(kwds_copy_ptr) != TYPE_ID_DICT {
            dec_ref_bits(_py, kwds_copy_bits);
            let _ = raise_exception::<u64>(_py, BuiltinExc::TypeError, "kwds must be a mapping");
            return None;
        }
    }

    let Some(metaclass_name_bits) = crate::NameId::Metaclass.owned_bits(_py) else {
        dec_ref_bits(_py, kwds_copy_bits);
        return None;
    };
    let metaclass_bits = match unsafe { dict_get_in_place(_py, kwds_copy_ptr, metaclass_name_bits) }
    {
        Ok(value) => value,
        Err(()) => {
            dec_ref_bits(_py, metaclass_name_bits);
            dec_ref_bits(_py, kwds_copy_bits);
            return None;
        }
    };
    if let Some(bits) = metaclass_bits {
        // `dict_get_in_place` returns a borrowed reference into `kwds_copy`.
        // The following `dict_del_in_place` drops the dict's strong reference to
        // this value, which frees the object outright when the dict held the
        // only reference (the common `prepare_class(name, (), {'metaclass':
        // Factory()})` literal case). Acquire an owned reference *before* the
        // delete so the metaclass survives — without this, `winner_bits` below
        // would dangle and `__prepare__` would be read from freed memory (a
        // use-after-free that release-mode codegen happened to mask while
        // dev-mode codegen surfaced as a missing namespace key).
        inc_ref_bits(_py, bits);
        if unsafe { dict_del_in_place(_py, kwds_copy_ptr, metaclass_name_bits) }.is_err() {
            dec_ref_bits(_py, bits);
            dec_ref_bits(_py, metaclass_name_bits);
            dec_ref_bits(_py, kwds_copy_bits);
            return None;
        }
    }
    dec_ref_bits(_py, metaclass_name_bits);

    // `winner_bits` is held as an OWNED reference for the whole function and is
    // returned as an owned reference in `PreparedClassState.metaclass_bits`
    // (both callers decref it, symmetric with `namespace_bits`/`kwds_bits`).
    // The dict branch is already owned (incref'd above); actual type
    // projection returns an owned reference too. Only the builtin default
    // below is borrowed from the registry.
    let mut winner_bits = if let Some(bits) = metaclass_bits {
        bits
    } else if is_truthy(_py, obj_from_bits(bases_bits)) {
        let index_zero = MoltObject::from_int(0).bits();
        let first_base_bits = molt_index_attached_body(_py, bases_bits, index_zero);
        if exception_pending(_py) {
            dec_ref_bits(_py, kwds_copy_bits);
            return None;
        }
        let bits = class_model::type_of_owned(_py, first_base_bits);
        dec_ref_bits(_py, first_base_bits);
        if exception_pending(_py) {
            dec_ref_bits(_py, bits);
            dec_ref_bits(_py, kwds_copy_bits);
            return None;
        }
        bits
    } else {
        let bits = builtin_classes(_py).type_obj;
        inc_ref_bits(_py, bits);
        bits
    };

    let winner_is_type =
        match unsafe { try_is_real_instance(_py, winner_bits, builtin_classes(_py).type_obj) } {
            Ok(value) => value,
            Err(()) => {
                crate::cpython_abi_hooks::propagate_native_failure(_py, "metaclass type");
                dec_ref_bits(_py, winner_bits);
                dec_ref_bits(_py, kwds_copy_bits);
                return None;
            }
        };
    if winner_is_type {
        let Some(bases_tuple_bits) = (unsafe { tuple_from_iter_bits(_py, bases_bits) }) else {
            dec_ref_bits(_py, winner_bits);
            dec_ref_bits(_py, kwds_copy_bits);
            return None;
        };
        let Some(bases_tuple_ptr) = obj_from_bits(bases_tuple_bits).as_ptr() else {
            dec_ref_bits(_py, bases_tuple_bits);
            dec_ref_bits(_py, winner_bits);
            dec_ref_bits(_py, kwds_copy_bits);
            return None;
        };
        let Some(bases) =
            (unsafe { with_immutable_tuple_slice(bases_tuple_ptr, |bases| bases.to_vec()) })
        else {
            dec_ref_bits(_py, bases_tuple_bits);
            dec_ref_bits(_py, winner_bits);
            dec_ref_bits(_py, kwds_copy_bits);
            return None;
        };
        let winner = calculate_metaclass(_py, winner_bits, &bases);
        dec_ref_bits(_py, winner_bits);
        let Some(winner) = winner else {
            dec_ref_bits(_py, bases_tuple_bits);
            dec_ref_bits(_py, kwds_copy_bits);
            return None;
        };
        winner_bits = winner;
        dec_ref_bits(_py, bases_tuple_bits);
    }

    let missing = missing_bits(_py);
    let prepare_bits = if winner_bits == builtin_classes(_py).type_obj {
        missing
    } else {
        let Some(prepare_name_bits) = crate::NameId::DunderPrepare.owned_bits(_py) else {
            dec_ref_bits(_py, winner_bits);
            dec_ref_bits(_py, kwds_copy_bits);
            return None;
        };
        let result = crate::lookup_attribute(_py, winner_bits, prepare_name_bits);
        dec_ref_bits(_py, prepare_name_bits);
        match result {
            crate::AttributeLookup::Found(bits) => bits,
            crate::AttributeLookup::Missing => missing,
            crate::AttributeLookup::Error => {
                dec_ref_bits(_py, winner_bits);
                dec_ref_bits(_py, kwds_copy_bits);
                return None;
            }
        }
    };
    let namespace_bits = if crate::is_missing_bits(_py, prepare_bits) {
        let ptr = alloc_dict_with_pairs(_py, &[]);
        if ptr.is_null() {
            dec_ref_bits(_py, winner_bits);
            dec_ref_bits(_py, kwds_copy_bits);
            return None;
        }
        MoltObject::from_ptr(ptr).bits()
    } else {
        let val_bits =
            call_with_kwargs(_py, prepare_bits, &[name_bits, bases_bits], kwds_copy_bits);
        dec_ref_bits(_py, prepare_bits);
        if exception_pending(_py) {
            dec_ref_bits(_py, winner_bits);
            dec_ref_bits(_py, kwds_copy_bits);
            return None;
        }
        // CPython parity (3.12+): `__build_class__` rejects a `__prepare__`
        // result that is not a mapping with
        //   TypeError: <metaclass>.__prepare__() must return a mapping, not <type>
        // The runtime check is `PyMapping_Check` (`tp_as_mapping->mp_subscript`).
        // `value_supports_mp_subscript` is the single source of truth for that
        // contract: an exact dict, a dict subclass / custom mapping (class with
        // `__getitem__`), and even list/tuple/str/bytes/bytearray/range/
        // memoryview all pass — the latter then fail downstream on the first
        // string-keyed store with their own "indices must be integers" message,
        // exactly as CPython does.  int/object/set/slice/dict-views (no
        // `mp_subscript`) are rejected here.
        let mapping = match crate::object::ops::value_supports_mp_subscript(_py, val_bits) {
            Ok(mapping) => mapping,
            Err(()) => {
                dec_ref_bits(_py, val_bits);
                dec_ref_bits(_py, winner_bits);
                dec_ref_bits(_py, kwds_copy_bits);
                return None;
            }
        };
        if !mapping {
            let meta_name = class_type_name(_py, TypeNameForm::TpName200, winner_bits);
            let ns_type = object_type_name(_py, TypeNameForm::TpName200, val_bits);
            dec_ref_bits(_py, val_bits);
            dec_ref_bits(_py, winner_bits);
            dec_ref_bits(_py, kwds_copy_bits);
            let msg = format!("{meta_name}.__prepare__() must return a mapping, not {ns_type}");
            let _ = raise_exception::<u64>(_py, BuiltinExc::TypeError, &msg);
            return None;
        }
        val_bits
    };

    Some(PreparedClassState {
        metaclass_bits: winner_bits,
        namespace_bits,
        kwds_bits: kwds_copy_bits,
    })
}

pub(crate) fn molt_types_get_original_bases_attached_body(
    _py: &crate::PyToken<'_>,
    cls_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        use crate::builtins::exceptions::{
            ExceptionFieldSlot, ExceptionStackScope, ExceptionValue, exception_context_set,
            exception_replace_field_bits, molt_exception_last_pending_attached_body,
        };
        let _input = ExceptionValue::pin(_py, cls_bits);
        // Lib/types.py uses the normal namespace protocol, not an inherited
        // __orig_bases__ lookup or a storage-tag type test. This also permits
        // metaclass overrides and objects implementing that exact protocol.
        let read = |object, name: crate::NameId| {
            let name = name.bits(_py);
            if name == 0 {
                return None;
            }
            crate::builtins::attributes::get_attr_name(_py, object, name)
                .ok()
                .map(|value| ExceptionValue::adopt(_py, value))
        };
        let result = (|| {
            let namespace = read(cls_bits, crate::NameId::DunderDict)?;
            let get = read(namespace.bits(), crate::NameId::Get);
            // Attribute lookup has consumed the namespace receiver. The bound
            // method, if any, owns it across the following eager default lookup.
            drop(namespace);
            let get = get?;
            let name = ExceptionValue::adopt(_py, crate::NameId::DunderOrigBases.owned_bits(_py)?);
            let bases = read(cls_bits, crate::NameId::DunderBases)?;
            let result = ExceptionValue::adopt(_py, unsafe {
                call_callable2(_py, get.bits(), name.bits(), bases.bits())
            });
            if exception_pending(_py) {
                None
            } else {
                Some(result.into_bits())
            }
        })();
        if let Some(result) = result {
            return result;
        }
        let original = ExceptionValue::adopt(_py, molt_exception_last_pending_attached_body(_py));
        if !crate::builtins::attr::exception_is_attribute_error(_py, original.bits()) {
            return MoltObject::none().bits();
        }
        // Only AttributeError is normalized, with the original handled context
        // retained and explicit `from None` on the resulting TypeError.
        let _handler = ExceptionStackScope::push(_py);
        exception_context_set(_py, original.bits());
        clear_exception(_py);
        let class = ExceptionValue::adopt(_py, class_model::type_of_owned(_py, cls_bits));
        if exception_pending(_py) {
            return MoltObject::none().bits();
        }
        let Some(name) = read(class.bits(), crate::NameId::DunderName) else {
            return MoltObject::none().bits();
        };
        let rendered = crate::object::ops_format::format_obj_bytes(_py, obj_from_bits(name.bits()));
        if exception_pending(_py) {
            return MoltObject::none().bits();
        }
        let mut message = b"Expected an instance of type, not ".to_vec();
        message.extend_from_slice(&rendered);
        let raised = crate::builtins::exceptions::alloc_exception_bytes(
            _py,
            BuiltinExc::TypeError,
            &message,
        );
        if raised.is_null() {
            if !exception_pending(_py) {
                crate::builtins::exceptions::record_memory_error_without_allocation(_py);
            }
            return MoltObject::none().bits();
        }
        let raised_owner = ExceptionValue::adopt(_py, MoltObject::from_ptr(raised).bits());
        if let Err(message) = exception_replace_field_bits(
            _py,
            raised_owner.bits(),
            ExceptionFieldSlot::Cause,
            MoltObject::none().bits(),
        ) {
            if !exception_pending(_py) {
                return raise_exception::<u64>(_py, BuiltinExc::SystemError, message);
            }
            return MoltObject::none().bits();
        }
        let _ = raised_owner.into_bits();
        crate::builtins::exceptions::record_exception_owned(_py, raised);
        MoltObject::none().bits()
    })
}

pub(crate) fn molt_types_prepare_class_attached_body(
    _py: &crate::PyToken<'_>,
    args_bits: u64,
    kwargs_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let Some(positional) = call_vararg_args(_py, "prepare_class", args_bits) else {
            return MoltObject::none().bits();
        };
        let Some(keywords) = call_vararg_kwargs(_py, "prepare_class", kwargs_bits) else {
            return MoltObject::none().bits();
        };
        if positional.len() > 3 {
            let msg = format!(
                "prepare_class() takes at most 3 positional arguments ({} given)",
                positional.len()
            );
            return raise_exception::<_>(_py, BuiltinExc::TypeError, &msg);
        }
        let mut name_bits = positional.first().copied().unwrap_or(0);
        let mut bases_bits = positional.get(1).copied().unwrap_or(0);
        let mut kwds_arg_bits = positional
            .get(2)
            .copied()
            .unwrap_or(MoltObject::none().bits());
        let mut has_name = !positional.is_empty();
        let mut has_bases = positional.len() >= 2;
        let mut has_kwds = positional.len() >= 3;
        for (key, val_bits) in keywords.iter() {
            match crate::NameId::from_bits(_py, key) {
                Some(crate::NameId::Name) => {
                    if has_name {
                        return raise_exception::<_>(
                            _py,
                            BuiltinExc::TypeError,
                            "prepare_class() got multiple values for argument 'name'",
                        );
                    }
                    name_bits = val_bits;
                    has_name = true;
                }
                Some(crate::NameId::Bases) => {
                    if has_bases {
                        return raise_exception::<_>(
                            _py,
                            BuiltinExc::TypeError,
                            "prepare_class() got multiple values for argument 'bases'",
                        );
                    }
                    bases_bits = val_bits;
                    has_bases = true;
                }
                Some(crate::NameId::Kwds) => {
                    if has_kwds {
                        return raise_exception::<_>(
                            _py,
                            BuiltinExc::TypeError,
                            "prepare_class() got multiple values for argument 'kwds'",
                        );
                    }
                    kwds_arg_bits = val_bits;
                    has_kwds = true;
                }
                _ => {
                    let key =
                        string_obj_to_owned(obj_from_bits(key)).expect("validated keyword name");
                    let msg = format!(
                        "prepare_class() got an unexpected keyword argument '{}'",
                        key
                    );
                    return raise_exception::<_>(_py, BuiltinExc::TypeError, &msg);
                }
            }
        }
        if !has_name {
            return raise_exception::<_>(
                _py,
                BuiltinExc::TypeError,
                "prepare_class() missing 1 required positional argument: 'name'",
            );
        }
        let mut owned_bases = false;
        if !has_bases {
            let ptr = alloc_tuple(_py, &[]);
            if ptr.is_null() {
                return MoltObject::none().bits();
            }
            bases_bits = MoltObject::from_ptr(ptr).bits();
            owned_bases = true;
        }
        let Some(state) = prepare_class_impl(_py, name_bits, bases_bits, kwds_arg_bits) else {
            if owned_bases {
                dec_ref_bits(_py, bases_bits);
            }
            return MoltObject::none().bits();
        };
        let out_ptr = alloc_tuple(
            _py,
            &[state.metaclass_bits, state.namespace_bits, state.kwds_bits],
        );
        if owned_bases {
            dec_ref_bits(_py, bases_bits);
        }
        // `prepare_class_impl` returns all three state fields as owned
        // references; `alloc_tuple` took its own reference on each element, so
        // release ours.
        dec_ref_bits(_py, state.metaclass_bits);
        dec_ref_bits(_py, state.namespace_bits);
        dec_ref_bits(_py, state.kwds_bits);
        if out_ptr.is_null() {
            return MoltObject::none().bits();
        }
        MoltObject::from_ptr(out_ptr).bits()
    })
}

pub(crate) fn molt_types_resolve_bases_attached_body(
    _py: &crate::PyToken<'_>,
    args_bits: u64,
    kwargs_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let Some(positional) = call_vararg_args(_py, "resolve_bases", args_bits) else {
            return MoltObject::none().bits();
        };
        let Some(keywords) = call_vararg_kwargs(_py, "resolve_bases", kwargs_bits) else {
            return MoltObject::none().bits();
        };
        if positional.len() > 1 {
            let msg = format!(
                "resolve_bases() takes 1 positional argument but {} were given",
                positional.len()
            );
            return raise_exception::<_>(_py, BuiltinExc::TypeError, &msg);
        }
        let mut bases_bits = positional.first().copied().unwrap_or(0);
        let mut has_bases = !positional.is_empty();
        for (key, val_bits) in keywords.iter() {
            match crate::NameId::from_bits(_py, key) {
                Some(crate::NameId::Bases) => {
                    if has_bases {
                        return raise_exception::<_>(
                            _py,
                            BuiltinExc::TypeError,
                            "resolve_bases() got multiple values for argument 'bases'",
                        );
                    }
                    bases_bits = val_bits;
                    has_bases = true;
                }
                _ => {
                    let key =
                        string_obj_to_owned(obj_from_bits(key)).expect("validated keyword name");
                    let msg = format!(
                        "resolve_bases() got an unexpected keyword argument '{}'",
                        key
                    );
                    return raise_exception::<_>(_py, BuiltinExc::TypeError, &msg);
                }
            }
        }
        if !has_bases {
            return raise_exception::<_>(
                _py,
                BuiltinExc::TypeError,
                "resolve_bases() missing 1 required positional argument: 'bases'",
            );
        }
        resolve_bases_impl(_py, bases_bits)
    })
}

fn finish_prepared_class(
    py: &PyToken<'_>,
    name: u64,
    original_bases: u64,
    resolved_bases: u64,
    state: &PreparedClassState,
) -> u64 {
    if original_bases != resolved_bases {
        let key = crate::NameId::DunderOrigBases.bits(py);
        if key == 0 {
            return MoltObject::none().bits();
        }
        molt_setitem_method_attached_body(py, state.namespace_bits, key, original_bases);
        if exception_pending(py) {
            return MoltObject::none().bits();
        }
    }
    let bases = obj_from_bits(resolved_bases)
        .as_ptr()
        .and_then(|bases| unsafe { with_immutable_tuple_slice(bases, |bases| bases.to_vec()) })
        .unwrap_or_default();
    if refuse_native_metaclass(py, state.metaclass_bits, &bases).is_err() {
        return MoltObject::none().bits();
    }
    call_with_kwargs(
        py,
        state.metaclass_bits,
        &[name, resolved_bases, state.namespace_bits],
        state.kwds_bits,
    )
}

/// Class statements have already evaluated their bases and keywords. Enter
/// the same preparation as the public helpers without creating their Python
/// callable objects or packing general call arguments.
pub(crate) fn molt_class_prepare_statement_attached_body(
    py: &PyToken<'_>,
    name: u64,
    original_bases: u64,
    keywords: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(py, py, {
        let bases = resolve_bases_impl(py, original_bases);
        if obj_from_bits(bases).is_none() {
            return bases;
        }
        let Some(state) = prepare_class_impl(py, name, bases, keywords) else {
            dec_ref_bits(py, bases);
            return MoltObject::none().bits();
        };
        // Only the first field (the namespace) is consumed by the body.
        // The remaining fields stay together for publication after the body.
        let fields = [
            state.namespace_bits,
            state.metaclass_bits,
            bases,
            state.kwds_bits,
        ];
        let ptr = alloc_tuple(py, &fields);
        for value in fields {
            dec_ref_bits(py, value);
        }
        if ptr.is_null() {
            MoltObject::none().bits()
        } else {
            MoltObject::from_ptr(ptr).bits()
        }
    })
}

pub(crate) fn molt_class_finish_statement_attached_body(
    py: &PyToken<'_>,
    name: u64,
    original_bases: u64,
    prepared: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(py, py, {
        let Some(ptr) = obj_from_bits(prepared)
            .as_ptr()
            .filter(|ptr| unsafe { object_type_id(*ptr) == TYPE_ID_TUPLE })
        else {
            return raise_exception(py, BuiltinExc::SystemError, "invalid prepared class");
        };
        // Keep the immutable tuple, not an allocated copy of its fields,
        // alive while the namespace and metaclass run arbitrary Python code.
        inc_ref_bits(py, prepared);
        let _prepared_owner = crate::PtrDropGuard::new(py, ptr);
        let fields =
            unsafe { with_immutable_tuple_slice(ptr, |fields| <[u64; 4]>::try_from(fields).ok()) };
        let Some(Some([namespace_bits, metaclass_bits, bases, kwds_bits])) = fields else {
            return raise_exception(py, BuiltinExc::SystemError, "invalid prepared class");
        };
        let state = PreparedClassState {
            metaclass_bits,
            namespace_bits,
            kwds_bits,
        };
        finish_prepared_class(py, name, original_bases, bases, &state)
    })
}

/// The end of a pinned `class` statement whose class the runtime owns
/// (`docs/design/foundation/import_native_class_binding.md`). Store what the
/// body bound on that class and return it.
pub(crate) fn molt_class_publish_statement_attached_body(
    py: &PyToken<'_>,
    class: u64,
    namespace: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(py, py, {
        let none = MoltObject::none().bits();
        let (Some(class_ptr), Some(namespace)) = (
            obj_from_bits(class)
                .as_ptr()
                .filter(|ptr| unsafe { object_type_id(*ptr) == TYPE_ID_TYPE }),
            obj_from_bits(namespace)
                .as_ptr()
                .filter(|ptr| unsafe { object_type_id(*ptr) == TYPE_ID_DICT }),
        ) else {
            return raise_exception(py, BuiltinExc::SystemError, "invalid pinned class");
        };
        let Some(entries) = (unsafe {
            crate::object::ops_dict::dict_snapshot(
                py,
                namespace,
                crate::object::ops_dict::DictSnapshotKind::Entries,
            )
        }) else {
            return none;
        };
        // The cells close over the class. Every other member is data that the
        // class has, or a function whose body it waits for.
        let cells = [
            (crate::NameId::DunderClasscell, class),
            (crate::NameId::DunderClassdictcell, unsafe {
                crate::class_dict_bits(class_ptr)
            }),
        ];
        for &[name, value] in entries.as_chunks::<2>().0 {
            let id = crate::NameId::from_bits(py, name);
            if let Some((_, cell_value)) = cells.iter().find(|(cell, _)| id == Some(*cell)) {
                let Some(cell) = crate::object::cells::cell_ptr_from_bits(value) else {
                    return raise_exception(py, BuiltinExc::SystemError, "invalid class cell");
                };
                unsafe { crate::object::cells::cell_replace_value(py, cell, *cell_value) };
                continue;
            }
            if super::pinned_members::bind_pinned_body(py, value).is_err() {
                return none;
            }
        }
        inc_ref_bits(py, class);
        class
    })
}

pub(crate) fn molt_class_verify_cell_attached_body(
    py: &PyToken<'_>,
    name: u64,
    cell: u64,
    result: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(py, py, {
        let none = MoltObject::none().bits();
        if !obj_from_bits(result)
            .as_ptr()
            .is_some_and(|ptr| unsafe { object_type_id(ptr) == TYPE_ID_TYPE })
        {
            return none;
        }
        // The original cell can be consumed by the metaclass. Its current
        // value also needs an owned reference while either repr can call Python.
        let owner = crate::object::cells::molt_cell_get_attached_body(py, cell);
        let _owner = obj_from_bits(owner)
            .as_ptr()
            .map(|ptr| crate::PtrDropGuard::new(py, ptr));
        if exception_pending(py) || owner == result {
            return none;
        }
        let append_repr = |value, message: &mut Vec<u8>| {
            let repr = crate::object::ops_convert::molt_repr_from_obj_attached_body(py, value);
            let text = (!exception_pending(py))
                .then(|| crate::object::ops_format::string_obj_bytes(obj_from_bits(repr)))
                .flatten();
            dec_ref_bits(py, repr);
            let Some(text) = text else {
                return false;
            };
            message.extend(text);
            true
        };
        let empty = crate::is_missing_bits(py, owner);
        let mut message = if empty {
            b"__class__ not set defining ".to_vec()
        } else {
            let mut message = b"__class__ set to ".to_vec();
            if !append_repr(owner, &mut message) {
                return none;
            }
            message.extend_from_slice(b" defining ");
            message
        };
        if !append_repr(name, &mut message) {
            return none;
        }
        message.extend_from_slice(b" as ");
        if !append_repr(result, &mut message) {
            return none;
        }
        let kind = if empty {
            message.extend_from_slice(b". Was __classcell__ propagated to type.__new__?");
            BuiltinExc::RuntimeError
        } else {
            BuiltinExc::TypeError
        };
        crate::builtins::exceptions::raise_exception_bytes(py, kind, &message)
    })
}

pub(crate) fn molt_types_new_class_attached_body(
    _py: &crate::PyToken<'_>,
    args_bits: u64,
    kwargs_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let Some(positional) = call_vararg_args(_py, "new_class", args_bits) else {
            return MoltObject::none().bits();
        };
        let Some(keywords) = call_vararg_kwargs(_py, "new_class", kwargs_bits) else {
            return MoltObject::none().bits();
        };
        if positional.len() > 4 {
            let msg = format!(
                "new_class() takes at most 4 positional arguments ({} given)",
                positional.len()
            );
            return raise_exception::<_>(_py, BuiltinExc::TypeError, &msg);
        }
        let mut name_bits = positional.first().copied().unwrap_or(0);
        let mut bases_bits = positional.get(1).copied().unwrap_or(0);
        let mut kwds_arg_bits = positional
            .get(2)
            .copied()
            .unwrap_or(MoltObject::none().bits());
        let mut exec_body_bits = positional
            .get(3)
            .copied()
            .unwrap_or(MoltObject::none().bits());
        let mut has_name = !positional.is_empty();
        let mut has_bases = positional.len() >= 2;
        let mut has_kwds = positional.len() >= 3;
        let mut has_exec = positional.len() >= 4;
        for (key, val_bits) in keywords.iter() {
            match crate::NameId::from_bits(_py, key) {
                Some(crate::NameId::Name) => {
                    if has_name {
                        return raise_exception::<_>(
                            _py,
                            BuiltinExc::TypeError,
                            "new_class() got multiple values for argument 'name'",
                        );
                    }
                    name_bits = val_bits;
                    has_name = true;
                }
                Some(crate::NameId::Bases) => {
                    if has_bases {
                        return raise_exception::<_>(
                            _py,
                            BuiltinExc::TypeError,
                            "new_class() got multiple values for argument 'bases'",
                        );
                    }
                    bases_bits = val_bits;
                    has_bases = true;
                }
                Some(crate::NameId::Kwds) => {
                    if has_kwds {
                        return raise_exception::<_>(
                            _py,
                            BuiltinExc::TypeError,
                            "new_class() got multiple values for argument 'kwds'",
                        );
                    }
                    kwds_arg_bits = val_bits;
                    has_kwds = true;
                }
                Some(crate::NameId::ExecBody) => {
                    if has_exec {
                        return raise_exception::<_>(
                            _py,
                            BuiltinExc::TypeError,
                            "new_class() got multiple values for argument 'exec_body'",
                        );
                    }
                    exec_body_bits = val_bits;
                    has_exec = true;
                }
                _ => {
                    let key =
                        string_obj_to_owned(obj_from_bits(key)).expect("validated keyword name");
                    let msg = format!("new_class() got an unexpected keyword argument '{}'", key);
                    return raise_exception::<_>(_py, BuiltinExc::TypeError, &msg);
                }
            }
        }
        if !has_name {
            return raise_exception::<_>(
                _py,
                BuiltinExc::TypeError,
                "new_class() missing 1 required positional argument: 'name'",
            );
        }
        let mut owned_bases = false;
        if !has_bases {
            let ptr = alloc_tuple(_py, &[]);
            if ptr.is_null() {
                return MoltObject::none().bits();
            }
            bases_bits = MoltObject::from_ptr(ptr).bits();
            owned_bases = true;
        }
        let resolved_bases_bits = resolve_bases_impl(_py, bases_bits);
        if obj_from_bits(resolved_bases_bits).is_none() {
            if owned_bases {
                dec_ref_bits(_py, bases_bits);
            }
            return MoltObject::none().bits();
        }
        let Some(state) = prepare_class_impl(_py, name_bits, resolved_bases_bits, kwds_arg_bits)
        else {
            dec_ref_bits(_py, resolved_bases_bits);
            if owned_bases {
                dec_ref_bits(_py, bases_bits);
            }
            return MoltObject::none().bits();
        };
        if !obj_from_bits(exec_body_bits).is_none() {
            let _ = unsafe { call_callable1(_py, exec_body_bits, state.namespace_bits) };
            if exception_pending(_py) {
                dec_ref_bits(_py, state.metaclass_bits);
                dec_ref_bits(_py, state.namespace_bits);
                dec_ref_bits(_py, state.kwds_bits);
                dec_ref_bits(_py, resolved_bases_bits);
                if owned_bases {
                    dec_ref_bits(_py, bases_bits);
                }
                return MoltObject::none().bits();
            }
        }
        let class_bits =
            finish_prepared_class(_py, name_bits, bases_bits, resolved_bases_bits, &state);
        // `prepare_class_impl` returns `metaclass_bits` as an owned reference;
        // release it now that the metaclass has been called.
        dec_ref_bits(_py, state.metaclass_bits);
        dec_ref_bits(_py, state.namespace_bits);
        dec_ref_bits(_py, state.kwds_bits);
        dec_ref_bits(_py, resolved_bases_bits);
        if owned_bases {
            dec_ref_bits(_py, bases_bits);
        }
        if exception_pending(_py) {
            return MoltObject::none().bits();
        }
        class_bits
    })
}

#[cfg(test)]
mod keyword_snapshot_tests {
    use super::*;
    use crate::header_from_obj_ptr;

    #[test]
    fn keyword_selection_keeps_values_owned_after_source_mapping_is_destroyed() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            let name = dynamic_attr_name_bits(py, b"selected").expect("keyword name");
            let value_ptr = alloc_list(py, &[]);
            assert!(!value_ptr.is_null());
            let value = MoltObject::from_ptr(value_ptr).bits();
            let dict_ptr = alloc_dict_with_pairs(py, &[name, value]);
            assert!(!dict_ptr.is_null());
            let dict = MoltObject::from_ptr(dict_ptr).bits();
            let keywords = call_vararg_kwargs(py, "probe", dict).expect("keyword selection");
            dec_ref_bits(py, dict);
            // A raw copied handle would now have only the test's reference.
            assert_eq!(
                unsafe { (*header_from_obj_ptr(value_ptr)).ref_count_snapshot() },
                2
            );
            let pairs: Vec<_> = keywords.iter().collect();
            assert_eq!(pairs, vec![(name, value)]);
            drop(keywords);
            assert_eq!(
                unsafe { (*header_from_obj_ptr(value_ptr)).ref_count_snapshot() },
                1
            );
            dec_ref_bits(py, name);
            dec_ref_bits(py, value);
            assert!(!exception_pending(py));
        });
    }
}

#[cfg(test)]
mod native_base_tests {
    use super::*;
    use molt_cpython_abi::abi_types::*;
    use molt_cpython_abi::api::{errors, object, refcount::OwnedPyObject, strings, typeobj};
    use molt_cpython_abi::bridge::GLOBAL_BRIDGE;

    /// The owner of one reference that a test made. A failed assertion drops it
    /// too: a C type that stays alive stops the next teardown of the runtime.
    fn owned<'py>(py: &'py PyToken<'py>, bits: u64) -> crate::PtrDropGuard<'py> {
        let ptr = obj_from_bits(bits).as_ptr();
        crate::PtrDropGuard::preserving(py, ptr.unwrap_or(std::ptr::null_mut()))
    }

    #[test]
    fn native_base_resolution_and_prepare_preserve_identity_until_layout_admission() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            unsafe {
                for (name, flags) in [
                    (c"native.NotABase", Py_TPFLAGS_DEFAULT),
                    (
                        c"native.AllowedBase",
                        Py_TPFLAGS_DEFAULT | Py_TPFLAGS_BASETYPE,
                    ),
                ] {
                    let mut slots = [PyType_Slot {
                        slot: molt_cpython_abi::type_slots::TypeSlotCode::END,
                        pfunc: std::ptr::null_mut(),
                    }];
                    let mut spec = PyType_Spec {
                        name: name.as_ptr(),
                        basicsize: std::mem::size_of::<PyObject>() as i32,
                        itemsize: 0,
                        flags: flags as u32,
                        slots: slots.as_mut_ptr(),
                    };
                    let native = OwnedPyObject::from_owned(typeobj::PyType_FromSpec(&mut spec));
                    assert!(!native.as_ptr().is_null());
                    let class = GLOBAL_BRIDGE.molt_value_for_pyobj(native.as_ptr()).unwrap();
                    let class_owner = owned(py, class);
                    assert_eq!(
                        object_type_id(obj_from_bits(class).as_ptr().unwrap()),
                        crate::TYPE_ID_FOREIGN
                    );
                    let bases = MoltObject::from_ptr(alloc_tuple(py, &[class])).bits();
                    let bases_owner = owned(py, bases);
                    drop(class_owner);
                    let child_name = dynamic_attr_name_bits(py, b"NativeChild").unwrap();
                    let name_owner = owned(py, child_name);
                    let count = (*native.as_ptr()).refcount.get();
                    for _ in 0..2 {
                        let original_bases = molt_types_get_original_bases_attached_body(py, class);
                        let original_owner = owned(py, original_bases);
                        assert!(!exception_pending(py));
                        assert_eq!(
                            with_immutable_tuple_slice(
                                obj_from_bits(original_bases).as_ptr().unwrap(),
                                |items| items.to_vec()
                            ),
                            Some(vec![builtin_classes(py).object]),
                        );
                        drop(original_owner);
                        let resolved = resolve_bases_impl(py, bases);
                        let resolved_owner = owned(py, resolved);
                        assert!(!exception_pending(py));
                        assert_eq!(resolved, bases, "a real class bypasses __mro_entries__");
                        drop(resolved_owner);
                        let state =
                            prepare_class_impl(py, child_name, bases, MoltObject::none().bits())
                                .expect("native bases participate in metaclass selection");
                        let state_owners =
                            [state.metaclass_bits, state.namespace_bits, state.kwds_bits]
                                .map(|bits| owned(py, bits));
                        assert_eq!(state.metaclass_bits, builtin_classes(py).type_obj);
                        assert!(!exception_pending(py));
                        if flags & Py_TPFLAGS_BASETYPE == 0 {
                            let result = molt_type_new_attached_body(
                                py,
                                state.metaclass_bits,
                                child_name,
                                bases,
                                state.namespace_bits,
                                state.kwds_bits,
                            );
                            dec_ref_bits(py, result);
                            assert_ne!(
                                errors::PyErr_ExceptionMatches((&raw mut PyExc_TypeError).cast()),
                                0
                            );
                            let error =
                                OwnedPyObject::from_owned(errors::PyErr_GetRaisedException());
                            assert!(!error.as_ptr().is_null());
                            let message =
                                OwnedPyObject::from_owned(typeobj::PyObject_Str(error.as_ptr()));
                            assert!(!message.as_ptr().is_null());
                            let text = strings::PyUnicode_AsUTF8(message.as_ptr());
                            assert!(!text.is_null());
                            assert_eq!(
                                std::ffi::CStr::from_ptr(text).to_bytes(),
                                b"type 'native.NotABase' is not an acceptable base type"
                            );
                            drop(message);
                            drop(error);
                        }
                        drop(state_owners);
                        assert_eq!(
                            (*native.as_ptr()).refcount.get(),
                            count,
                            "temporary class inquiries must retire"
                        );
                        assert!(errors::PyErr_Occurred().is_null());
                        assert!(!exception_pending(py));
                    }
                    drop((name_owner, bases_owner));
                }
            }
        });
    }

    /// A C struct with one field after its head.
    #[repr(C)]
    struct Counter {
        head: PyObject,
        count: isize,
    }

    static ENDED: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

    unsafe extern "C" fn counter_new(
        class: *mut PyTypeObject,
        _args: *mut PyObject,
        _kwargs: *mut PyObject,
    ) -> *mut PyObject {
        unsafe {
            let object = (*class).tp_alloc.unwrap()(class, 0);
            if !object.is_null() {
                (*object.cast::<Counter>()).count = 7;
            }
            object
        }
    }

    unsafe extern "C" fn counter_dealloc(object: *mut PyObject) {
        unsafe {
            let class = (*object).ob_type;
            ENDED.fetch_add(
                (*object.cast::<Counter>()).count,
                std::sync::atomic::Ordering::Relaxed,
            );
            (*class).tp_free.unwrap()(object.cast());
            molt_cpython_abi::api::refcount::Py_DECREF(class.cast());
        }
    }

    unsafe fn native_type(name: &'static std::ffi::CStr, base: *mut PyObject) -> OwnedPyObject {
        use molt_cpython_abi::type_slots as ts;
        let slot = |slot, pfunc| PyType_Slot { slot, pfunc };
        let mut slots = [
            slot(ts::Py_tp_new, counter_new as *mut std::ffi::c_void),
            slot(ts::Py_tp_dealloc, counter_dealloc as *mut std::ffi::c_void),
            slot(ts::TypeSlotCode::END, std::ptr::null_mut()),
        ];
        let mut spec = PyType_Spec {
            name: name.as_ptr(),
            basicsize: std::mem::size_of::<Counter>() as i32,
            itemsize: 0,
            flags: (Py_TPFLAGS_DEFAULT | Py_TPFLAGS_BASETYPE) as u32,
            slots: slots.as_mut_ptr(),
        };
        unsafe { OwnedPyObject::from_owned(typeobj::PyType_FromSpecWithBases(&mut spec, base)) }
    }

    unsafe fn define(py: &PyToken<'_>, bases: &[u64], slots: Option<&[&[u8]]>) -> u64 {
        unsafe {
            let namespace = crate::alloc_dict_with_pairs(py, &[]);
            let namespace_bits = MoltObject::from_ptr(namespace).bits();
            if let Some(slots) = slots {
                let slots: Vec<_> = (slots.iter())
                    .map(|name| dynamic_attr_name_bits(py, name).unwrap())
                    .collect();
                let tuple = MoltObject::from_ptr(alloc_tuple(py, &slots)).bits();
                let key = crate::NameId::DunderSlots.bits(py);
                assert!(crate::object::ops::dict_set_in_place(
                    py, namespace, key, tuple
                ));
                for bits in slots.into_iter().chain([tuple]) {
                    dec_ref_bits(py, bits);
                }
            }
            let name = dynamic_attr_name_bits(py, b"Child").unwrap();
            let bases = MoltObject::from_ptr(alloc_tuple(py, bases)).bits();
            let class = molt_type_new_attached_body(
                py,
                builtin_classes(py).type_obj,
                name,
                bases,
                namespace_bits,
                MoltObject::none().bits(),
            );
            for bits in [name, bases, namespace_bits] {
                dec_ref_bits(py, bits);
            }
            class
        }
    }

    unsafe fn refusal(py: &PyToken<'_>, bases: &[u64]) -> String {
        unsafe {
            let class = define(py, bases, None);
            assert!(obj_from_bits(class).is_none());
            pending_text(py)
        }
    }

    /// The text of the pending exception, which this clears.
    fn pending_text(py: &PyToken<'_>) -> String {
        assert!(
            crate::cpython_abi_hooks::transfer_pending_cpython_exception() || exception_pending(py)
        );
        let error = crate::molt_exception_last_pending_attached_body(py);
        crate::clear_exception(py);
        let text = crate::molt_str_from_obj_attached_body(py, error);
        let message = crate::string_obj_to_owned(obj_from_bits(text)).unwrap();
        dec_ref_bits(py, text);
        dec_ref_bits(py, error);
        message
    }

    /// Each class of base that Molt refuses and CPython accepts, by its reason.
    /// CPython refuses the type without `Py_TPFLAGS_BASETYPE`, with this text.
    #[test]
    fn a_c_type_over_a_runtime_class_is_refused_by_what_its_storage_lacks() {
        use molt_cpython_abi::abi_types::{
            PyDict_Type, PyFloat_Type, PyList_Type, PyLong_Type, PySet_Type, PyUnicode_Type,
        };
        use molt_cpython_abi::api::sequences;
        use molt_cpython_abi::type_slots as ts;
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            unsafe {
                let over = |name: &'static std::ffi::CStr, root: *mut PyObject, new, flags| {
                    let end = || PyType_Slot {
                        slot: ts::TypeSlotCode::END,
                        pfunc: std::ptr::null_mut(),
                    };
                    let mut slots = [end(), end()];
                    if new {
                        slots[0] = PyType_Slot {
                            slot: ts::Py_tp_new,
                            pfunc: counter_new as *mut std::ffi::c_void,
                        };
                    }
                    let mut spec = PyType_Spec {
                        name: name.as_ptr(),
                        basicsize: 0,
                        itemsize: 0,
                        flags: (Py_TPFLAGS_DEFAULT | flags) as u32,
                        slots: slots.as_mut_ptr(),
                    };
                    let class = OwnedPyObject::from_owned(typeobj::PyType_FromSpecWithBases(
                        &mut spec, root,
                    ));
                    assert!(!class.as_ptr().is_null(), "{name:?}");
                    class
                };
                let plain = define(py, &[builtin_classes(py).object], None);
                let plain_owner = owned(py, plain);
                let plain_view = GLOBAL_BRIDGE.handle_to_borrowed_pyobj(plain);
                let base = Py_TPFLAGS_BASETYPE;
                for (class, message) in [
                    (
                        over(
                            c"native.OverType",
                            (&raw mut PyType_Type).cast(),
                            true,
                            base,
                        ),
                        "C type 'native.OverType' cannot be a base: it is a metaclass over 'type'",
                    ),
                    (
                        over(
                            c"native.OverError",
                            (&raw mut PyExc_TypeError).cast(),
                            true,
                            base,
                        ),
                        "C type 'native.OverError' cannot be a base: \
                         it is an exception over 'TypeError'",
                    ),
                    (
                        over(
                            c"native.OverDict",
                            (&raw mut PyDict_Type).cast(),
                            true,
                            base,
                        ),
                        "C type 'native.OverDict' cannot be a base: \
                         Molt owns the storage of 'dict'",
                    ),
                    (
                        over(c"native.OverPlain", plain_view, true, base),
                        "C type 'native.OverPlain' cannot be a base: \
                         Molt owns the storage of 'Child'",
                    ),
                    (
                        over(
                            c"native.OverInt",
                            (&raw mut PyLong_Type).cast(),
                            false,
                            base,
                        ),
                        "C type 'native.OverInt' cannot be a base: \
                         it has no tp_new of its own, and 'int' makes Molt objects",
                    ),
                    (
                        over(c"native.Final", (&raw mut PyDict_Type).cast(), true, 0),
                        "type 'native.Final' is not an acceptable base type",
                    ),
                ] {
                    let bits = GLOBAL_BRIDGE.molt_value_for_pyobj(class.as_ptr()).unwrap();
                    let _owner = owned(py, bits);
                    assert_eq!(refusal(py, &[bits]), message);
                }
                // A C metaclass, through `type(...)` and through the statement.
                let meta = over(c"native.Meta", (&raw mut PyType_Type).cast(), false, base);
                let mut end = PyType_Slot {
                    slot: ts::TypeSlotCode::END,
                    pfunc: std::ptr::null_mut(),
                };
                let mut spec = PyType_Spec {
                    name: c"native.WithMeta".as_ptr(),
                    basicsize: 0,
                    itemsize: 0,
                    flags: (Py_TPFLAGS_DEFAULT | base) as u32,
                    slots: &mut end,
                };
                let made = OwnedPyObject::from_owned(typeobj::PyType_FromMetaclass(
                    meta.as_ptr().cast(),
                    std::ptr::null_mut(),
                    &mut spec,
                    std::ptr::null_mut(),
                ));
                assert!(!made.as_ptr().is_null());
                let made = GLOBAL_BRIDGE.molt_value_for_pyobj(made.as_ptr()).unwrap();
                let made_owner = owned(py, made);
                let message = "C type 'native.Meta' cannot be the metaclass of a Python class: \
                               Molt owns the storage of a class";
                assert_eq!(refusal(py, &[made]), message);
                let name = dynamic_attr_name_bits(py, b"Child").unwrap();
                let bases = MoltObject::from_ptr(alloc_tuple(py, &[made])).bits();
                let none = MoltObject::none().bits();
                let prepared = molt_class_prepare_statement_attached_body(py, name, bases, none);
                let statement_owners = [prepared, bases, name].map(|bits| owned(py, bits));
                assert!(!exception_pending(py));
                let class = molt_class_finish_statement_attached_body(py, name, bases, prepared);
                assert!(obj_from_bits(class).is_none());
                assert_eq!(pending_text(py), message);
                // C code calls the metaclass, or its constructor chains to the
                // slots of `type`.
                let empty = MoltObject::from_ptr(alloc_tuple(py, &[])).bits();
                let namespace = MoltObject::from_ptr(alloc_dict_with_pairs(py, &[])).bits();
                let operands =
                    MoltObject::from_ptr(alloc_tuple(py, &[name, empty, namespace])).bits();
                let call_owners = [operands, namespace, empty].map(|bits| owned(py, bits));
                let arguments = GLOBAL_BRIDGE.handle_to_borrowed_pyobj(operands);
                let new = (&raw const PyType_Type.tp_new).read().unwrap();
                let none_given = std::ptr::null_mut();
                for chained in [false, true] {
                    let class = if chained {
                        new(meta.as_ptr().cast(), arguments, none_given)
                    } else {
                        object::PyObject_Call(meta.as_ptr(), arguments, none_given)
                    };
                    assert!(class.is_null(), "chained: {chained}");
                    crate::cpython_abi_hooks::propagate_native_failure(py, "metaclass call");
                    assert_eq!(pending_text(py), message);
                }
                let class =
                    OwnedPyObject::from_owned(new(&raw mut PyType_Type, arguments, none_given));
                assert!(!class.as_ptr().is_null());
                let init = (&raw const PyType_Type.tp_init).read().unwrap();
                assert_eq!(init(class.as_ptr(), arguments, none_given), 0);
                drop(class);
                drop((call_owners, statement_owners, made_owner));
                // A C constructor chains to the slots of a builtin base. Only the
                // struct of a list is a list. The others are refused.
                let words =
                    MoltObject::from_ptr(alloc_tuple(py, &[MoltObject::from_int(1).bits()])).bits();
                let words = MoltObject::from_ptr(alloc_tuple(py, &[words])).bits();
                let words_owner = owned(py, words);
                let arguments = GLOBAL_BRIDGE.handle_to_borrowed_pyobj(words);
                for (root, reason) in [
                    (&raw mut PyList_Type, None),
                    (
                        &raw mut PyDict_Type,
                        Some("Molt owns the storage of 'dict'"),
                    ),
                    (&raw mut PySet_Type, Some("Molt owns the storage of 'set'")),
                    (&raw mut PyFloat_Type, Some("'float' makes Molt objects")),
                    (&raw mut PyUnicode_Type, Some("'str' makes Molt objects")),
                ] {
                    let class = over(c"native.Chained", root.cast(), false, base);
                    let made = OwnedPyObject::from_owned((*root).tp_new.unwrap()(
                        class.as_ptr().cast(),
                        arguments,
                        none_given,
                    ));
                    if let Some(reason) = reason {
                        assert!(made.as_ptr().is_null());
                        crate::cpython_abi_hooks::propagate_native_failure(py, "constructor");
                        let message = format!("cannot create 'native.Chained' instances: {reason}");
                        assert_eq!(pending_text(py), message);
                    } else {
                        let init = (*root).tp_init.unwrap();
                        assert_eq!((*made.as_ptr()).ob_type, class.as_ptr().cast());
                        assert_eq!(init(made.as_ptr(), arguments, none_given), 0);
                        assert_eq!(sequences::PyList_Size(made.as_ptr()), 1);
                    }
                }
                // A C type without a constructor is a base when the inherited one
                // makes its struct. The class then makes C objects too.
                let inherits = over(
                    c"native.OverList",
                    (&raw mut PyList_Type).cast(),
                    false,
                    base,
                );
                let bits = GLOBAL_BRIDGE
                    .molt_value_for_pyobj(inherits.as_ptr())
                    .unwrap();
                let class_owner = owned(py, bits);
                let child = define(py, &[bits], None);
                let child_owner = owned(py, child);
                assert!(!exception_pending(py));
                assert!(crate::object::native_base::makes_c_objects(
                    obj_from_bits(child).as_ptr().unwrap()
                ));
                let view = GLOBAL_BRIDGE.handle_to_borrowed_pyobj(child);
                for class in [inherits.as_ptr(), view] {
                    let made = OwnedPyObject::from_owned(object::PyObject_Call(
                        class, arguments, none_given,
                    ));
                    assert!(!made.as_ptr().is_null());
                    assert_eq!((*made.as_ptr()).ob_type, class.cast());
                    assert_eq!(sequences::PyList_Size(made.as_ptr()), 1);
                }
                drop((child_owner, class_owner, words_owner));
                // A C scalar type makes its own instances over the C struct.
                let scalar = over(
                    c"native.OverFloat",
                    (&raw mut PyFloat_Type).cast(),
                    true,
                    base,
                );
                let bits = GLOBAL_BRIDGE.molt_value_for_pyobj(scalar.as_ptr()).unwrap();
                let class_owner = owned(py, bits);
                let child = define(py, &[bits], None);
                let child_owner = owned(py, child);
                assert!(!exception_pending(py));
                assert!(crate::object::native_base::makes_c_objects(
                    obj_from_bits(child).as_ptr().unwrap()
                ));
                drop((child_owner, class_owner, plain_owner));
                assert!(errors::PyErr_Occurred().is_null());
                assert!(!exception_pending(py));
            }
        });
    }

    /// A collection can clear the wrapper of a C base before it releases the
    /// class. The edge must leave then too, or a later walk reads freed memory.
    #[test]
    fn a_class_leaves_the_edges_of_a_c_base_that_a_collection_cleared() {
        use crate::object::class_subclasses::has_native_subclass;
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            unsafe {
                let native = native_type(c"native.Cleared", std::ptr::null_mut());
                assert!(!native.as_ptr().is_null());
                let base = GLOBAL_BRIDGE.molt_value_for_pyobj(native.as_ptr()).unwrap();
                let base_owner = owned(py, base);
                let class = define(py, &[base], None);
                let class_owner = owned(py, class);
                assert!(!exception_pending(py));
                let wrapper = obj_from_bits(base).as_ptr().unwrap();
                assert!(has_native_subclass(wrapper));
                crate::object::heap_lifecycle::clear_cycle_edges(py, wrapper);
                let class_ptr = obj_from_bits(class).as_ptr().unwrap();
                crate::object::class_subclasses::forget(
                    class_ptr,
                    crate::object::layout::class_bases_bits(class_ptr),
                );
                assert!(!has_native_subclass(wrapper));
                drop((class_owner, base_owner));
                assert!(!exception_pending(py));
            }
        });
    }

    /// CPython 3.12 to 3.15 agree for a class over `_random.Random` on the slot
    /// bytes, the dictionary that adds no size, the cleared weak reference and
    /// the conflict text.
    #[test]
    fn a_class_over_a_c_type_adds_slots_a_dictionary_and_weak_references() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            unsafe {
                let counter = native_type(c"native.Counter", std::ptr::null_mut());
                assert!(!counter.as_ptr().is_null());
                let base = GLOBAL_BRIDGE
                    .molt_value_for_pyobj(counter.as_ptr())
                    .unwrap();
                let base_owner = owned(py, base);
                let slotted = define(py, &[base], Some(&[b"right", b"left"]));
                let slotted_owner = owned(py, slotted);
                assert!(!exception_pending(py));
                let open = define(py, &[slotted], None);
                let open_owner = owned(py, open);
                assert!(!exception_pending(py));
                let struct_size = std::mem::size_of::<Counter>() as isize;
                let view = |class| {
                    &*GLOBAL_BRIDGE
                        .handle_to_borrowed_pyobj(class)
                        .cast::<PyTypeObject>()
                };
                assert_eq!(view(slotted).tp_basicsize, struct_size + 16);
                assert_eq!(view(slotted).tp_dictoffset, 0);
                assert_eq!(view(open).tp_dictoffset, -1);
                assert_eq!(view(open).tp_basicsize, struct_size + 16);
                // The struct of a C subtype starts at `tp_basicsize`. A write to
                // its first field must not reach the dictionary of the class.
                let field = view(open).tp_basicsize as usize;
                let open_view = GLOBAL_BRIDGE.handle_to_borrowed_pyobj(open);
                let mut end = PyType_Slot {
                    slot: molt_cpython_abi::type_slots::TypeSlotCode::END,
                    pfunc: std::ptr::null_mut(),
                };
                let mut spec = PyType_Spec {
                    name: c"native.Wider".as_ptr(),
                    basicsize: field as i32 + 8,
                    itemsize: 0,
                    flags: (Py_TPFLAGS_DEFAULT | Py_TPFLAGS_BASETYPE) as u32,
                    slots: &mut end,
                };
                let wider = OwnedPyObject::from_owned(typeobj::PyType_FromSpecWithBases(
                    &mut spec, open_view,
                ));
                assert!(!wider.as_ptr().is_null());
                let instance = OwnedPyObject::from_owned(typeobj::PyType_GenericAlloc(
                    wider.as_ptr().cast(),
                    0,
                ));
                let dictionary =
                    molt_cpython_abi::api::object::_PyObject_GetDictPtr(instance.as_ptr());
                assert_eq!(dictionary, instance.as_ptr().cast::<*mut PyObject>().sub(1));
                instance
                    .as_ptr()
                    .byte_add(field)
                    .cast::<u64>()
                    .write(u64::MAX);
                assert!((*dictionary).is_null());
                let set = molt_cpython_abi::api::object::PyObject_SetAttrString;
                assert_eq!(set(instance.as_ptr(), c"free".as_ptr(), open_view), 0);
                assert_eq!(
                    instance.as_ptr().byte_add(field).cast::<u64>().read(),
                    u64::MAX
                );
                drop(instance);
                drop(wider);

                let ended = || ENDED.load(std::sync::atomic::Ordering::Relaxed);
                let before = ended();
                let value = crate::call_callable0(py, open);
                let value_owner = owned(py, value);
                assert!(!exception_pending(py));
                let object = GLOBAL_BRIDGE.handle_to_borrowed_pyobj(value);
                assert_eq!(
                    (*object).ob_type.cast_const(),
                    std::ptr::from_ref(view(open))
                );
                assert_eq!((*object.cast::<Counter>()).count, 7);
                let list = MoltObject::from_ptr(crate::alloc_list(py, &[])).bits();
                let list_owner = owned(py, list);
                // The C view of a value holds one runtime reference as long as the
                // value lives. Make the view before the count.
                let list_view = GLOBAL_BRIDGE.handle_to_borrowed_pyobj(list);
                let references = || {
                    (*crate::object::header_from_obj_ptr(obj_from_bits(list).as_ptr().unwrap()))
                        .ref_count_snapshot()
                };
                let held = references();
                let missing = MoltObject::none().bits();
                for name in [&b"left"[..], b"right", b"free"] {
                    let name = dynamic_attr_name_bits(py, name).unwrap();
                    let empty = crate::molt_getattr_builtin_attached_body(py, value, name, missing);
                    assert!(obj_from_bits(empty).is_none());
                    let done = crate::molt_set_attr_name_attached_body(py, value, name, list);
                    dec_ref_bits(py, done);
                    assert!(!exception_pending(py));
                    let read = crate::molt_getattr_builtin_attached_body(py, value, name, missing);
                    assert_eq!(read, list);
                    dec_ref_bits(py, read);
                    dec_ref_bits(py, name);
                }
                assert_eq!(
                    (*object.cast::<Counter>()).count,
                    7,
                    "the tail follows the struct"
                );
                // A change of the C type reaches the classes below it.
                let late = dynamic_attr_name_bits(py, b"late").unwrap();
                let read =
                    |name| crate::molt_getattr_builtin_attached_body(py, value, name, missing);
                assert!(obj_from_bits(read(late)).is_none());
                let set = molt_cpython_abi::api::object::PyObject_SetAttrString;
                assert_eq!(set(counter.as_ptr(), c"late".as_ptr(), list_view), 0);
                let found = read(late);
                assert_eq!(found, list);
                dec_ref_bits(py, found);
                assert_eq!(
                    set(counter.as_ptr(), c"late".as_ptr(), std::ptr::null_mut()),
                    0
                );
                assert!(obj_from_bits(read(late)).is_none());
                dec_ref_bits(py, late);
                use molt_cpython_abi::api::weakref::{PyWeakref_GetObject, PyWeakref_NewRef};
                let weak =
                    OwnedPyObject::from_owned(PyWeakref_NewRef(object, std::ptr::null_mut()));
                assert_eq!(PyWeakref_GetObject(weak.as_ptr()), object);
                drop(value_owner);
                assert_eq!(ended() - before, 7, "the C destructor runs once");
                assert_eq!(references(), held, "the dictionary retires");
                assert!(!GLOBAL_BRIDGE.has_direct_c_refs(list), "the slots retire");
                assert_eq!(PyWeakref_GetObject(weak.as_ptr()), &raw mut Py_None);
                drop(list_owner);

                let other = native_type(c"native.Other", std::ptr::null_mut());
                let other_bits = GLOBAL_BRIDGE.molt_value_for_pyobj(other.as_ptr()).unwrap();
                let other_owner = owned(py, other_bits);
                assert_eq!(
                    refusal(py, &[base, other_bits]),
                    "multiple bases have instance lay-out conflict"
                );
                drop((other_owner, open_owner, slotted_owner, base_owner));
                assert!(errors::PyErr_Occurred().is_null());
                assert!(!exception_pending(py));
            }
        });
    }
}

include!("../../attached_exports_generated/builtins/types/class_construction.rs");
