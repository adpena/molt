//! Indexed sequence reads shared by IMPORT_STAR and the boxed C-API.
//! Mapping subscription and iterator exhaustion have different contracts.
use crate::BuiltinExc;
use crate::TypeNameForm;
use crate::builtins::type_names::{class_type_name, object_type_name};
use crate::object::class_storage::class_native_protocols;
use crate::object::foreign::NativeObjectOwner;
use crate::*;
use molt_cpython_abi::abi_types::SsizeArgFunc;
use molt_cpython_abi::api::abstract_sequence::{PySequence_Size, sequence_item_slot};
use molt_cpython_abi::bridge::{GLOBAL_BRIDGE, owned_native_result_to_runtime};
use molt_cpython_abi::hooks::{DecodedHandleResult, NativeProtocolMask, NativeProtocolSlot};

/// Sequence slot selection for a caller that supplies nonnegative indices.
/// A physical item slot is retained across callbacks, as CPython does for
/// repeated bisection probes. Keep either receiver alive through the last read.
pub(crate) struct SequenceIndexReader<'py>(SequenceIndexSource<'py>);

enum SequenceIndexSource<'py> {
    Builtin {
        receiver: u64,
        _owner: PtrDropGuard<'py>,
    },
    Protocol {
        receiver: NativeObjectOwner,
        item: SsizeArgFunc,
    },
}

impl<'py> SequenceIndexReader<'py> {
    pub(crate) fn prepare(
        py: &'py PyToken<'py>,
        receiver: u64,
        needs_length: bool,
    ) -> Option<(Self, Option<i64>)> {
        // Length dispatch precedes item admission only when the bound is absent.
        let length = if needs_length {
            Some(sequence_length(py, receiver)?)
        } else {
            None
        };
        if let Some(ptr) = obj_from_bits(receiver).as_ptr()
            && unsafe { crate::object::object_is_exact_builtin_list(py, ptr) }
        {
            inc_ref_bits(py, receiver);
            let reader = Self(SequenceIndexSource::Builtin {
                receiver,
                _owner: PtrDropGuard::new(py, ptr),
            });
            return Some((reader, length));
        }

        if let Some(ptr) = obj_from_bits(receiver).as_ptr()
            && unsafe { object_type_id(ptr) } != TYPE_ID_FOREIGN
        {
            let class = type_of_bits(py, receiver);
            if let Some(class_ptr) = obj_from_bits(class).as_ptr()
                && let Some(protocols) = native_protocols(py, class_ptr)
            {
                if !protocols.contains(NativeProtocolSlot::SequenceItem) {
                    let name = class_type_name(py, TypeNameForm::TpName200, class);
                    let message = if protocols.contains(NativeProtocolSlot::MappingSubscript) {
                        format!("{name} is not a sequence")
                    } else {
                        format!("'{name}' object does not support indexing")
                    };
                    return raise_exception(py, BuiltinExc::TypeError, &message);
                }
                inc_ref_bits(py, receiver);
                let reader = Self(SequenceIndexSource::Builtin {
                    receiver,
                    _owner: PtrDropGuard::new(py, ptr),
                });
                return Some((reader, length));
            }
        }

        let object = unsafe {
            NativeObjectOwner::from_owned(GLOBAL_BRIDGE.borrowed_handle_to_new_pyobj(receiver))
        };
        let ptr = object.as_ptr();
        if ptr.is_null() {
            crate::cpython_abi_hooks::propagate_native_failure(py, "sequence receiver");
            return None;
        }
        let Some(item) = (unsafe { sequence_item_slot(ptr) }) else {
            crate::cpython_abi_hooks::propagate_native_failure(py, "sequence item slot");
            return None;
        };
        Some((
            Self(SequenceIndexSource::Protocol {
                receiver: object,
                item,
            }),
            length,
        ))
    }

    pub(crate) fn read(&self, py: &PyToken<'_>, index: isize) -> u64 {
        match &self.0 {
            SequenceIndexSource::Builtin { receiver, .. } => {
                with_boxed_index(py, index as i64, |key| {
                    crate::object::ops::index_impl(py, *receiver, key, true, false)
                        .unwrap_or_else(|()| MoltObject::none().bits())
                })
            }
            SequenceIndexSource::Protocol { receiver, item } => {
                let result =
                    unsafe { owned_native_result_to_runtime(item(receiver.as_ptr(), index)) };
                match result.decode() {
                    DecodedHandleResult::Ok(bits) => bits,
                    _ => {
                        crate::cpython_abi_hooks::propagate_native_failure(py, "sequence item");
                        MoltObject::none().bits()
                    }
                }
            }
        }
    }
}

/// `PySequence_Size`: a mapping has no sequence length.
pub(crate) fn sequence_length(py: &PyToken<'_>, receiver: u64) -> Option<i64> {
    if let Some(ptr) = obj_from_bits(receiver).as_ptr()
        && unsafe { object_type_id(ptr) } != TYPE_ID_FOREIGN
    {
        if unsafe { crate::object::object_is_exact_builtin_list(py, ptr) } {
            return Some(unsafe { list_len(ptr) as i64 });
        }
        let class = type_of_bits(py, receiver);
        if let Some(class_ptr) = obj_from_bits(class).as_ptr()
            && let Some(protocols) = native_protocols(py, class_ptr)
        {
            return builtin_sequence_length(py, receiver, class, protocols);
        }
    }
    let object = unsafe {
        NativeObjectOwner::from_owned(GLOBAL_BRIDGE.borrowed_handle_to_new_pyobj(receiver))
    };
    if object.as_ptr().is_null() {
        crate::cpython_abi_hooks::propagate_native_failure(py, "sequence receiver");
        return None;
    }
    let length = unsafe { PySequence_Size(object.as_ptr()) };
    if length < 0 {
        crate::cpython_abi_hooks::propagate_native_failure(py, "sequence length");
        return None;
    }
    Some(length as i64)
}

/// Managed builtins declare both protocol families at class construction.
/// Their sequence operations use managed storage even if the C shell is bare.
fn builtin_sequence_length(
    py: &PyToken<'_>,
    receiver: u64,
    class: u64,
    protocols: NativeProtocolMask,
) -> Option<i64> {
    if !protocols.contains(NativeProtocolSlot::SequenceLength) {
        let name = class_type_name(py, TypeNameForm::TpName200, class);
        let message = if protocols.contains(NativeProtocolSlot::MappingLength) {
            format!("{name} is not a sequence")
        } else {
            format!("object of type '{name}' has no len()")
        };
        return raise_exception(py, BuiltinExc::TypeError, &message);
    }
    let bits = crate::object::ops_sys::molt_len_builtin_attached_body(py, receiver);
    let _owner = obj_from_bits(bits)
        .as_ptr()
        .map(|ptr| PtrDropGuard::new(py, ptr));
    if exception_pending(py) {
        return None;
    }
    to_i64(obj_from_bits(bits)).or_else(|| {
        raise_exception(
            py,
            BuiltinExc::OverflowError,
            "cannot fit 'int' into an index-sized integer",
        )
    })
}

fn with_boxed_index(py: &PyToken<'_>, index: i64, read: impl FnOnce(u64) -> u64) -> u64 {
    let bits = int_bits_from_i64(py, index);
    let _owner = obj_from_bits(bits)
        .as_ptr()
        .map(|ptr| PtrDropGuard::new(py, ptr));
    if exception_pending(py) {
        return MoltObject::none().bits();
    }
    read(bits)
}

#[derive(Clone, Copy)]
pub(crate) enum SequenceReadSlot {
    Builtin,
    Special,
}

/// The slots of a native class, its own and those it inherits. None for a heap
/// class, whose slots follow its special methods.
fn native_protocols(py: &PyToken<'_>, class: *mut u8) -> Option<NativeProtocolMask> {
    unsafe {
        class_native_protocols(class)?;
        let bits = crate::builtins::type_ops::class_mro_view(py, class)
            .iter()
            .filter_map(|&base| obj_from_bits(base).as_ptr())
            .filter_map(|base| class_native_protocols(base))
            .fold(0, |bits, protocols| bits | protocols.bits());
        NativeProtocolMask::from_word(bits)
    }
}

/// The `__getitem__` that a class finds, with the class that declares it.
unsafe fn item_method(py: &PyToken<'_>, class: *mut u8) -> Result<Option<(*mut u8, u64)>, ()> {
    unsafe {
        for &base in crate::builtins::type_ops::class_mro_view(py, class).iter() {
            let Some(base) = obj_from_bits(base).as_ptr() else {
                continue;
            };
            let method = if class_native_protocols(base).is_some() {
                let name = NameId::DunderGetitem.bits(py);
                crate::builtins::attr::class_namespace_lookup_raw(py, base, name)?
            } else {
                super::native_base::namespace(base).and_then(|namespace| {
                    dict_get_str_bytes_borrowed(
                        py,
                        namespace,
                        NameId::DunderGetitem.as_str().as_bytes(),
                    )
                })
            };
            if let Some(method) = method {
                return Ok(Some((base, method)));
            }
        }
        Ok(None)
    }
}

/// Managed sq_item admission is class-owned metadata: a native class declares
/// or inherits the slot. A heap class follows CPython's `update_one_slot` over
/// the `__getitem__` that it finds. Only a slot wrapper named `__getitem__` can
/// carry a native slot. The wrapper of a class without a mapping slot carries
/// its item slot. The wrapper of any other class carries the mapping slot; the
/// item slot then exists only when a base has it, and calls the method. Every
/// other value, `list.__getitem__` included, gives a slot that calls the
/// method. No descriptor is bound here.
pub(crate) fn sequence_read_slot(py: &PyToken<'_>, receiver: u64) -> Option<SequenceReadSlot> {
    let class = obj_from_bits(type_of_bits(py, receiver)).as_ptr()?;
    let has_item = |mask: NativeProtocolMask| mask.contains(NativeProtocolSlot::SequenceItem);
    if let Some(protocols) = native_protocols(py, class) {
        return has_item(protocols).then_some(SequenceReadSlot::Builtin);
    }
    let is_wrapper = |method: u64| unsafe {
        crate::cpython_abi_hooks::builtin_slot_owner(py, method, NameId::DunderGetitem).is_some()
    };
    unsafe {
        let (owner, method) = item_method(py, class).ok()??;
        if !is_wrapper(method) {
            return Some(SequenceReadSlot::Special);
        }
        if native_protocols(py, owner).is_some_and(|mask| {
            has_item(mask) && !mask.contains(NativeProtocolSlot::MappingSubscript)
        }) {
            return Some(SequenceReadSlot::Builtin);
        }
        for &base in crate::builtins::type_ops::class_mro_view(py, class)
            .iter()
            .skip(1)
        {
            let Some(base) = obj_from_bits(base).as_ptr() else {
                continue;
            };
            let inherited = match native_protocols(py, base) {
                Some(protocols) => has_item(protocols),
                None => item_method(py, base)
                    .ok()?
                    .is_some_and(|(_, method)| !is_wrapper(method)),
            };
            if inherited {
                return Some(SequenceReadSlot::Special);
            }
        }
    }
    None
}

/// `PyMapping_Check`: whether a managed object has the `mp_subscript` slot. A
/// native class declares or inherits it. A heap class gets it for each
/// `__getitem__` except the wrapper of a class that has only an item slot, such
/// as `deque`: that wrapper carries the item slot.
pub(crate) fn has_mapping_subscript(py: &PyToken<'_>, receiver: u64) -> Result<bool, ()> {
    use NativeProtocolSlot::{MappingSubscript, SequenceItem};
    let Some(class) = obj_from_bits(type_of_bits(py, receiver)).as_ptr() else {
        return Ok(false);
    };
    if let Some(protocols) = native_protocols(py, class) {
        return Ok(protocols.contains(MappingSubscript));
    }
    unsafe {
        let Some((owner, method)) = item_method(py, class)? else {
            return Ok(false);
        };
        let item_only = native_protocols(py, owner)
            .is_some_and(|mask| mask.contains(SequenceItem) && !mask.contains(MappingSubscript));
        Ok(!item_only
            || crate::cpython_abi_hooks::builtin_slot_owner(py, method, NameId::DunderGetitem)
                .is_none())
    }
}

/// Whether the class of an object has a sequence table: each heap class has one,
/// a native class that declares or inherits a sequence slot, and a C type that
/// sets `tp_as_sequence`.
pub(crate) fn has_sequence_table(py: &PyToken<'_>, receiver: u64) -> bool {
    let Some(class) = obj_from_bits(type_of_bits(py, receiver)).as_ptr() else {
        return false;
    };
    if let Some(view) = unsafe { super::native_base::view(class) } {
        return !unsafe { (*view).tp_as_sequence }.is_null();
    }
    native_protocols(py, class).is_some_and(NativeProtocolMask::has_sequence)
        || unsafe { crate::object::class_storage::class_is_heap_type(class) }
}

/// New-reference result; a pending error returns None. Only callers implementing
/// sequence exhaustion may clear IndexError. This routine never consumes it.
pub(crate) fn sequence_item_at_index(py: &PyToken<'_>, receiver: u64, mut index: i64) -> u64 {
    if exception_pending(py) {
        return MoltObject::none().bits();
    }
    inc_ref_bits(py, receiver);
    let _receiver_owner = obj_from_bits(receiver)
        .as_ptr()
        .map(|__ptr| PtrDropGuard::new(py, __ptr));
    if let Some(ptr) = obj_from_bits(receiver).as_ptr()
        && unsafe { object_type_id(ptr) } == TYPE_ID_FOREIGN
    {
        let Ok(native_index) = isize::try_from(index) else {
            return raise_exception::<_>(
                py,
                BuiltinExc::OverflowError,
                "cannot fit 'int' into an index-sized integer",
            );
        };
        let result = unsafe {
            molt_cpython_abi::bridge::molt_foreign_sequence_item(
                crate::object::foreign::foreign_ptr_from_obj(ptr),
                native_index,
            )
        };
        return match result.decode() {
            molt_cpython_abi::hooks::DecodedHandleResult::Ok(bits) => bits,
            _ => {
                crate::cpython_abi_hooks::propagate_native_failure(py, "native sequence read");
                MoltObject::none().bits()
            }
        };
    }
    let slot = sequence_read_slot(py, receiver);
    if exception_pending(py) {
        return MoltObject::none().bits();
    }
    let Some(slot) = slot else {
        let mapping = match unsafe {
            crate::builtins::attr::has_special_method(py, receiver, crate::NameId::DunderGetitem)
        } {
            Ok(present) => present,
            Err(()) => return MoltObject::none().bits(),
        };
        let name = object_type_name(py, TypeNameForm::TpName200, receiver);
        let message = if mapping {
            format!("{name} is not a sequence")
        } else {
            format!("'{name}' object does not support indexing")
        };
        return raise_exception::<_>(py, BuiltinExc::TypeError, &message);
    };
    if index < 0 {
        // Normalize exactly once, after sq_item admission. An inherited native
        // item slot still observes an overridden heap-class length slot.
        let has_length = matches!(slot, SequenceReadSlot::Builtin)
            || match unsafe {
                crate::builtins::attr::has_special_method(py, receiver, crate::NameId::DunderLen)
            } {
                Ok(present) => present,
                Err(()) => return MoltObject::none().bits(),
            };
        if has_length {
            let length_bits = molt_len_attached_body(py, receiver);
            let _length_owner = obj_from_bits(length_bits)
                .as_ptr()
                .map(|__ptr| PtrDropGuard::new(py, __ptr));
            if exception_pending(py) {
                return MoltObject::none().bits();
            }
            let Some(length) = to_i64(obj_from_bits(length_bits)) else {
                return raise_exception::<_>(
                    py,
                    BuiltinExc::OverflowError,
                    "cannot fit 'int' into an index-sized integer",
                );
            };
            if length < 0 {
                return raise_exception::<_>(
                    py,
                    BuiltinExc::ValueError,
                    "__len__() should return >= 0",
                );
            }
            index += length;
        }
    }
    with_boxed_index(py, index, |index_bits| match slot {
        SequenceReadSlot::Builtin => {
            crate::object::ops::molt_sequence_item_builtin(receiver, index_bits)
        }
        SequenceReadSlot::Special => {
            let method = match unsafe {
                crate::builtins::attr::lookup_special_method(
                    py,
                    receiver,
                    crate::NameId::DunderGetitem,
                )
                .into_result()
            } {
                Ok(method) => method,
                Err(()) => return MoltObject::none().bits(),
            };
            let Some(method) = method else {
                let name = object_type_name(py, TypeNameForm::TpName200, receiver);
                return raise_exception::<_>(
                    py,
                    BuiltinExc::TypeError,
                    &format!("'{name}' object is not subscriptable"),
                );
            };
            let value = unsafe { call_callable1(py, method, index_bits) };
            dec_ref_bits(py, method);
            value
        }
    })
}
