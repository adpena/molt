//! One owner for ordinary instance attributes: inline until dictionary exposure,
//! dictionary-backed afterwards. Declared and intrinsic slots never move.
//! Function public dictionaries use this same physical owner, staged
//! publication, validation, and retirement protocol. Typed callable metadata
//! lives in function_metadata and never depends on dictionary contents.

pub(crate) use super::class_layout::ClassField as InstanceField;
use crate::TypeNameForm;
use crate::builtins::type_names::object_type_name;
use crate::*;
use molt_codegen_abi::SEQUENCE_STORAGE_WORD_BYTES;

#[path = "field_storage_debug.rs"]
pub(crate) mod debug;

/// The same layout traversal serves backing transitions, GC, and serialization.
/// Concrete typed rows retain every physical owner, including hidden inherited
/// slots. The pinned class record outlives callback-capable visits.
pub(crate) struct InstanceFields<'rows> {
    fields: super::class_layout::ClassFields<'rows>,
    base: *mut u8,
    extent: usize,
    /// A dictionary-backed instance owns its inferred attributes in the
    /// dictionary. Its inferred rows are not physical: after a `__class__`
    /// assignment they may describe words past its allocation.
    skip_inferred: bool,
    remaining: usize,
}

impl InstanceFields<'_> {
    fn empty() -> InstanceFields<'static> {
        InstanceFields {
            fields: super::class_layout::ClassFields::empty(),
            base: std::ptr::null_mut(),
            extent: 0,
            skip_inferred: false,
            remaining: 0,
        }
    }

    fn new<'rows>(
        fields: super::class_layout::ClassFields<'rows>,
        base: *mut u8,
        extent: usize,
        skip_inferred: bool,
    ) -> InstanceFields<'rows> {
        let remaining = if skip_inferred {
            fields
                .clone()
                .filter(|field| !field.kind.is_inferred())
                .count()
        } else {
            fields.len()
        };
        InstanceFields {
            fields,
            base,
            extent,
            skip_inferred,
            remaining,
        }
    }
}

impl Iterator for InstanceFields<'_> {
    type Item = (InstanceField, *mut u64);

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        let field = loop {
            let field = self.fields.next()?;
            if !(self.skip_inferred && field.kind.is_inferred()) {
                break field;
            }
        };
        self.remaining -= 1;
        assert!(
            field.offset % SEQUENCE_STORAGE_WORD_BYTES == 0
                && field
                    .offset
                    .checked_add(SEQUENCE_STORAGE_WORD_BYTES)
                    .is_some_and(|end| end <= self.extent),
            "sealed physical field must fit the instance extent"
        );
        Some((field, unsafe { self.base.add(field.offset).cast() }))
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.remaining, Some(self.remaining))
    }
}

impl ExactSizeIterator for InstanceFields<'_> {
    #[inline]
    fn len(&self) -> usize {
        self.remaining
    }
}

#[inline]
/// # Safety
/// The caller keeps `object` alive and unmoved throughout the callback, with
/// `class` its admitted sealed layout. Rows snapshot that layout; compatible
/// class replacement may retire metadata but cannot move/reclassify slots.
/// Copied slot pointers and name handles are not lifetime-checked owners.
/// Do not hold Rust references across reentrant calls, or mutate receiver
/// ownership from a GC visitor. Stage transitions before reentrant releases.
pub(crate) unsafe fn with_instance_fields<R>(
    py: &PyToken<'_>,
    object: *mut u8,
    class: *mut u8,
    read: impl for<'rows> FnOnce(InstanceFields<'rows>) -> R,
) -> R {
    unsafe {
        if !super::object_has_class_shape(object) && !super::native_instance::has_fields(object) {
            return read(InstanceFields::empty());
        }
        super::class_layout::with_fields(py, class, |fields| {
            if fields.len() == 0 {
                return read(InstanceFields::empty());
            }
            // Layout-compatible __class__ assignment cannot move this payload.
            let extent = super::native_instance::field_payload_size(object)
                .saturating_sub(SEQUENCE_STORAGE_WORD_BYTES);
            let base = super::native_instance::field_base(object);
            let skip_inferred = dictionary_backed(object);
            read(InstanceFields::new(fields, base, extent, skip_inferred))
        })
    }
}

/// Heap and stack construction share the same empty-field representation.
/// The missing singleton is immortal: initializing it neither retains an owner
/// nor sets HAS_PTRS. Inline readers must admit the loaded word as an immediate
/// before returning it; scalar writers can replace the empty word directly.
pub(crate) unsafe fn initialize_fields(
    py: &PyToken<'_>,
    object: *mut u8,
    class: *mut u8,
    payload_bytes: usize,
) -> Result<(), ()> {
    unsafe {
        super::class_layout::with_fields(py, class, |fields| {
            if fields.len() == 0 {
                return Ok(());
            }
            let missing = missing_bits(py);
            if obj_from_bits(missing).as_ptr().is_none() {
                return Err(());
            }
            let extent = payload_bytes.saturating_sub(SEQUENCE_STORAGE_WORD_BYTES);
            let base = super::native_instance::field_base_for_class(object, class);
            for (_, slot) in InstanceFields::new(fields, base, extent, false) {
                *slot = missing;
            }
            Ok(())
        })
    }
}

pub(crate) unsafe fn field_at_offset(
    _py: &PyToken<'_>,
    object: *mut u8,
    offset: usize,
) -> Option<InstanceField> {
    unsafe {
        if !super::object_has_class_shape(object) && !super::native_instance::has_fields(object) {
            return None;
        }
        let class = obj_from_bits(object_class_bits(object)).as_ptr()?;
        if object_type_id(class) != TYPE_ID_TYPE {
            return None;
        }
        let field = super::class_layout::field_at_offset(class, offset)?;
        if field.kind.is_inferred() && dictionary_backed(object) {
            // A dictionary-backed instance resolves this row by name only.
            return Some(field);
        }
        let extent = super::native_instance::field_payload_size(object)
            .saturating_sub(SEQUENCE_STORAGE_WORD_BYTES);
        assert!(
            field.offset % SEQUENCE_STORAGE_WORD_BYTES == 0
                && field
                    .offset
                    .checked_add(SEQUENCE_STORAGE_WORD_BYTES)
                    .is_some_and(|end| end <= extent),
            "sealed physical field must fit the instance extent"
        );
        Some(field)
    }
}

pub(crate) enum FieldStorage {
    Inline(*mut u64),
    Dictionary { dictionary: Option<u64>, name: u64 },
}

/// The runtime uses the same sticky backing state as compiled field accesses.
/// The dictionary owner itself can be absent after deletion; inferred words
/// remain retired, including when a different class now describes the payload.
#[inline]
pub(crate) unsafe fn dictionary_backed(object: *mut u8) -> bool {
    unsafe {
        if object_type_id(object) == TYPE_ID_OBJECT {
            (*header_from_obj_ptr(object)).has_flag(super::HEADER_FLAG_HAS_INSTANCE_DICT)
        } else {
            instance_dict_bits(object) != 0
        }
    }
}

/// Validate backing without allocating or changing ownership. Corrupt backing
/// must not be silently reset, which would strand its existing owner.
pub(crate) unsafe fn current_dictionary(
    py: &PyToken<'_>,
    object: *mut u8,
) -> Result<Option<u64>, ()> {
    unsafe {
        let bits = instance_dict_bits(object);
        if bits == 0 {
            return Ok(None);
        }
        if obj_from_bits(bits)
            .as_ptr()
            .is_some_and(|ptr| object_type_id(ptr) == TYPE_ID_DICT)
        {
            return Ok(Some(bits));
        }
        raise_exception::<()>(
            py,
            BuiltinExc::SystemError,
            "invalid instance dictionary backing",
        );
        Err(())
    }
}

unsafe fn inferred_inline_owners(
    py: &PyToken<'_>,
    object: *mut u8,
) -> Result<Vec<(u64, *mut u64, u64)>, ()> {
    unsafe {
        let mut fields = Vec::new();
        // Native payloads can own dictionaries without hosting managed inline
        // fields. Their typed prefix/items must never be interpreted as slots.
        if !super::object_has_class_shape(object) {
            return Ok(fields);
        }
        if let Some(class) = obj_from_bits(object_class_bits(object)).as_ptr()
            && object_type_id(class) == TYPE_ID_TYPE
        {
            with_instance_fields(py, object, class, |physical| {
                if physical.len() == 0 {
                    return Ok(());
                }
                // Prepare the singleton before examining any physical owner.
                if obj_from_bits(missing_bits(py)).as_ptr().is_none() {
                    return Err(());
                }
                for (field, slot) in physical {
                    if field.kind.is_inferred() && !is_missing_bits(py, *slot) {
                        fields.push((field.name, slot, *slot));
                    }
                }
                Ok(())
            })?;
        }
        Ok(fields)
    }
}

/// Consumes the incoming dictionary owner. Publication and all physical-word
/// retirement precede releases so finalizers observe the complete new state.
unsafe fn publish(
    py: &PyToken<'_>,
    object: *mut u8,
    dictionary: u64,
    fields: Vec<(u64, *mut u64, u64)>,
) -> bool {
    unsafe {
        // The dictionary location and this publication row are the only
        // representation-specific steps. Exception projection must succeed
        // before the previous dictionary owner can be retired.
        if object_type_id(object) == TYPE_ID_EXCEPTION {
            debug::instance(py, "publish_previous", object);
            debug::dictionary(py, "publish_incoming", object, dictionary, None, None);
            debug_assert!(fields.is_empty());
            let result = crate::builtins::exceptions::exception_replace_field_bits(
                py,
                MoltObject::from_ptr(object).bits(),
                crate::builtins::exceptions::ExceptionFieldSlot::Dict,
                if dictionary == 0 {
                    MoltObject::none().bits()
                } else {
                    dictionary
                },
            );
            if dictionary != 0 {
                dec_ref_bits(py, dictionary);
            }
            if let Err(message) = result {
                if !exception_pending(py) {
                    raise_exception::<()>(py, BuiltinExc::SystemError, message);
                }
                return false;
            }
            return true;
        }
        let missing = if fields.is_empty() {
            0
        } else {
            missing_bits(py)
        };
        if !fields.is_empty() && obj_from_bits(missing).as_ptr().is_none() {
            if dictionary != 0 {
                dec_ref_bits(py, dictionary);
            }
            return false;
        }
        let previous = instance_dict_bits(object);
        debug::dictionary(py, "publish_previous", object, previous, None, None);
        debug::dictionary(py, "publish_incoming", object, dictionary, None, None);
        // Reset can retire initialized scalar fields without publishing a dict.
        // Their empty words must still pass through missing/class-fallback lookup.
        object_mark_has_ptrs(py, object);
        instance_set_dict_bits(py, object, dictionary);
        for (_, slot, _) in &fields {
            **slot = missing;
        }
        debug::fields(py, "inline_retired", object, dictionary, &fields);
        for (_, _, value) in fields {
            dec_ref_bits(py, value);
        }
        if previous != 0 {
            debug::dictionary(py, "previous_release", object, previous, None, None);
            dec_ref_bits(py, previous);
        }
        true
    }
}

/// `Some` replaces __dict__; `None` restores lazy empty instance backing.
/// Function dictionaries follow PyObject_GenericSetDict and cannot be deleted.
/// Declared slots and their same-name dictionary entries are independent.
pub(crate) unsafe fn replace_dictionary(
    py: &PyToken<'_>,
    object: *mut u8,
    replacement: Option<u64>,
) -> Result<(), ()> {
    unsafe {
        if !allows_dictionary(py, object) {
            raise_exception::<()>(
                py,
                BuiltinExc::AttributeError,
                "object has no instance dictionary",
            );
            return Err(());
        }
        if replacement.is_none() && object_type_id(object) == TYPE_ID_FUNCTION {
            raise_exception::<()>(py, BuiltinExc::TypeError, "cannot delete __dict__");
            return Err(());
        }
        if let Some(bits) = replacement
            && obj_from_bits(bits)
                .as_ptr()
                .is_none_or(|ptr| object_type_id(ptr) != TYPE_ID_DICT)
        {
            let message = format!(
                "__dict__ must be set to a dictionary, not a '{}'",
                object_type_name(py, TypeNameForm::TpName200, bits)
            );
            raise_exception::<()>(py, BuiltinExc::TypeError, &message);
            return Err(());
        }
        current_dictionary(py, object)?;
        let fields = inferred_inline_owners(py, object)?;
        let bits = replacement.unwrap_or(0);
        if bits != 0 {
            inc_ref_bits(py, bits);
        }
        publish(py, object, bits, fields).then_some(()).ok_or(())
    }
}

/// Resolve an already admitted physical field. Once a dictionary exists, an
/// inferred field may never read or reacquire ownership in its retired word.
pub(crate) unsafe fn resolve(
    py: &PyToken<'_>,
    object: *mut u8,
    offset: usize,
) -> Option<FieldStorage> {
    unsafe {
        if object.is_null() {
            return None;
        }
        if object_class_bits(object) != 0
            && !super::object_shape_is_task(super::object_shape_id(object))
            && dictionary_backed(object)
        {
            let dictionary = current_dictionary(py, object).ok()?;
            let Some(field) = field_at_offset(py, object, offset) else {
                raise_exception::<()>(
                    py,
                    BuiltinExc::SystemError,
                    "field offset is absent from instance layout",
                );
                return None;
            };
            if field.kind.is_inferred() {
                return Some(FieldStorage::Dictionary {
                    dictionary,
                    name: field.name,
                });
            }
        }
        // The row owns a physical word. A dictionary-only row can have an
        // offset beyond this allocation, so form the address only after admission.
        super::accessors::object_field_slot_ptr(py, object, offset).map(FieldStorage::Inline)
    }
}

/// Inline inferred owners are enumerated in increasing offset order during
/// materialization and teardown. Appending an absent name before a live higher
/// row would invert Python's insertion order. Publish those owners and the
/// new pair in a single dictionary transaction before performing such a store.
pub(super) unsafe fn insert_out_of_order(
    py: &PyToken<'_>,
    object: *mut u8,
    offset: usize,
    slot: *mut u64,
    value: u64,
) -> Result<bool, ()> {
    unsafe {
        if obj_from_bits(*slot).as_ptr().is_none()
            || !super::object_has_class_shape(object)
            || super::object_shape_is_task(super::object_shape_id(object))
            || !is_missing_bits(py, *slot)
        {
            return Ok(false);
        }
        let Some(class) = obj_from_bits(object_class_bits(object)).as_ptr() else {
            return Ok(false);
        };
        let prior_name = with_instance_fields(py, object, class, |fields| {
            let mut name = None;
            for (field, word) in fields {
                if field.offset == offset {
                    if !field.kind.is_inferred() {
                        return None;
                    }
                    name = Some(field.name);
                } else if name.is_some() && field.kind.is_inferred() && !is_missing_bits(py, *word)
                {
                    return name;
                }
            }
            None
        });
        let Some(name) = prior_name else {
            return Ok(false);
        };
        materialize_with_pairs(py, object, &[name, value]).ok_or(())?;
        Ok(true)
    }
}

/// Stage a first dictionary, including its first insertion, before publishing
/// any owner. Public reads and private callable writers share this transition.
pub(crate) unsafe fn materialize_with_pairs(
    py: &PyToken<'_>,
    object: *mut u8,
    initial_pairs: &[u64],
) -> Option<u64> {
    unsafe {
        debug_assert!(current_dictionary(py, object).ok().flatten().is_none());
        let fields = inferred_inline_owners(py, object).ok()?;
        let pairs: Vec<u64> = fields
            .iter()
            .flat_map(|(name, _, value)| [*name, *value])
            .chain(initial_pairs.iter().copied())
            .collect();
        debug::fields(py, "materialize_inline", object, 0, &fields);
        let dict = alloc_dict_with_pairs(py, &pairs);
        if dict.is_null() {
            return None;
        }
        let bits = MoltObject::from_ptr(dict).bits();
        debug::dictionary(py, "materialize_staged", object, bits, None, None);
        publish(py, object, bits, fields).then_some(bits)
    }
}

/// Return a borrowed public dictionary, moving inferred inline owners exactly
/// once. Allocation failure leaves the object and all existing owners unchanged.
pub(crate) unsafe fn materialize(py: &PyToken<'_>, object: *mut u8) -> Option<u64> {
    unsafe {
        if !allows_dictionary(py, object) {
            raise_exception::<()>(
                py,
                BuiltinExc::AttributeError,
                "object has no instance dictionary",
            );
            return None;
        }
        if let Some(existing) = current_dictionary(py, object).ok()? {
            return Some(existing);
        }
        materialize_with_pairs(py, object, &[])
    }
}

/// Update an admitted physical dictionary owner, retaining displaced entries
/// until the caller commits dependent metadata. Public callers must first check
/// class capability; runtime callable metadata may use its private backing.
pub(crate) unsafe fn set_item_deferred<'a, 'py>(
    py: &'a PyToken<'py>,
    object: *mut u8,
    name: u64,
    value: u64,
) -> Result<Option<super::ops::DetachedDictReferences<'a, 'py>>, ()> {
    unsafe {
        if super::instance_dict_bits_ptr(object).is_null() {
            raise_exception::<()>(
                py,
                BuiltinExc::AttributeError,
                "object has no instance dictionary",
            );
            return Err(());
        }
        let Some(dictionary) = current_dictionary(py, object)? else {
            return materialize_with_pairs(py, object, &[name, value])
                .map(|_| None)
                .ok_or(());
        };
        // Key equality may replace the object's dictionary. Pin the original
        // mapping throughout the update and preserve errors when retiring it.
        inc_ref_bits(py, dictionary);
        debug::dictionary(
            py,
            "instance_set_before",
            object,
            dictionary,
            Some(name),
            Some(value),
        );
        let result = super::ops::dict_set_deferred(
            py,
            obj_from_bits(dictionary).as_ptr().unwrap(),
            name,
            value,
        );
        debug::dictionary(
            py,
            "instance_set_after",
            object,
            dictionary,
            Some(name),
            Some(value),
        );
        dec_ref_bits(py, dictionary);
        result.map(Some)
    }
}

/// Ordinary instance writers use the same staged first insertion
/// as private callable metadata. Public capability remains a sealed class fact.
pub(crate) unsafe fn set_item(
    py: &PyToken<'_>,
    object: *mut u8,
    name: u64,
    value: u64,
) -> Result<(), ()> {
    unsafe {
        if !allows_dictionary(py, object) {
            raise_exception::<()>(
                py,
                BuiltinExc::AttributeError,
                "object has no instance dictionary",
            );
            return Err(());
        }
        let retired = set_item_deferred(py, object, name, value)?;
        drop(retired);
        Ok(())
    }
}

/// Whether the sealed representation provides ordinary dictionary attributes.
pub(crate) unsafe fn allows_dictionary(py: &PyToken<'_>, object: *mut u8) -> bool {
    unsafe {
        !crate::object::instance_dict_bits_ptr(object).is_null()
            && class_allows_dictionary(py, object)
    }
}

/// Public dictionary capability is sealed on the real Python type. Native
/// functions use this policy independently of their private metadata backing.
pub(crate) unsafe fn class_allows_dictionary(py: &PyToken<'_>, object: *mut u8) -> bool {
    unsafe {
        obj_from_bits(crate::type_of_bits(py, MoltObject::from_ptr(object).bits()))
            .as_ptr()
            .is_some_and(|class| {
                crate::builtins::attr::class_slots_info(py, class)
                    .is_some_and(|info| info.allows_dict)
            })
    }
}

/// Reset every physical owner and dictionary in one callback-free publication.
/// Pickle reconstruction must not consult mutable namespace offset maps or
/// release any old value while sibling slots still expose the previous state.
/// A dictionary-backed instance ends with a fresh empty dictionary.
pub(crate) unsafe fn reset(py: &PyToken<'_>, object: *mut u8) {
    unsafe {
        if super::instance_dict_bits_ptr(object).is_null() {
            return;
        }
        let Some(class) = obj_from_bits(object_class_bits(object)).as_ptr() else {
            return;
        };
        let missing = missing_bits(py);
        if obj_from_bits(missing).as_ptr().is_none() {
            return;
        }
        let count = with_instance_fields(py, object, class, |fields| fields.len());
        let Some(detached) =
            super::backing::tracked_vec_box_with_capacity::<(*mut u64, u64)>(count)
        else {
            crate::record_memory_error_without_allocation(py);
            return;
        };
        let mut detached = super::backing::tracked_vec_box_from_raw(detached);
        // Sealed physical offsets are unique.
        // Reserve and collect the complete transition before destructive writes.
        with_instance_fields(py, object, class, |fields| {
            for (_, slot) in fields {
                detached.push((slot, *slot));
            }
        });
        let old_dict = instance_dict_bits(object);
        // Dictionary backing is one-way: after `__class__` assignment the
        // inferred rows of a dictionary-backed instance may lie past its
        // allocation, so it keeps an empty dictionary instead of inline rows.
        let new_dict = if old_dict == 0 {
            0
        } else {
            let dict = alloc_dict_with_pairs(py, &[]);
            if dict.is_null() {
                return;
            }
            MoltObject::from_ptr(dict).bits()
        };
        debug::dictionary(py, "instance_reset", object, old_dict, None, None);
        for &(slot, _) in detached.iter() {
            *slot = missing;
        }
        instance_set_dict_bits(py, object, new_dict);
        object_mark_has_ptrs(py, object);
        for &(_, bits) in detached.iter() {
            dec_ref_bits(py, bits);
        }
        if old_dict != 0 {
            dec_ref_bits(py, old_dict);
        }
    }
}

/// Snapshot declared attribute names, not physical values, in MRO order.
/// Duplicate declarations remain observable repeated attribute reads;
/// GC/reset retain the separate complete physical traversal.
pub(crate) unsafe fn slot_state_names<'a, 'py>(
    py: &'a PyToken<'py>,
    object: *mut u8,
) -> Option<super::seq_access::PinnedSequenceSnapshot<'a, 'py>> {
    unsafe {
        if super::object_shape_is_task(super::object_shape_id(object)) {
            return None;
        }
        let class = crate::type_of_bits(py, MoltObject::from_ptr(object).bits());
        let class = obj_from_bits(class).as_ptr()?;
        if object_type_id(class) != TYPE_ID_TYPE {
            return None;
        }
        let mro = class_mro_view(py, class);
        let visit_declarations = |visit: &mut dyn FnMut(u64)| {
            for &class in mro.iter() {
                let Some(class) = obj_from_bits(class)
                    .as_ptr()
                    .filter(|&class| object_type_id(class) == TYPE_ID_TYPE)
                else {
                    continue;
                };
                if let super::layout::ClassSlotDeclaration::Names(names) =
                    super::layout::class_slot_declaration(class)
                    && let Some(names) = obj_from_bits(names).as_ptr()
                {
                    super::seq_access::with_immutable_tuple_slice(names, |names| {
                        for &name in names {
                            let key = obj_from_bits(name).as_ptr().expect("sealed slot name");
                            let bytes =
                                std::slice::from_raw_parts(string_bytes(key), string_len(key));
                            if !matches!(
                                crate::NameId::from_bytes(bytes),
                                Some(crate::NameId::DunderDict | crate::NameId::DunderWeakref)
                            ) {
                                visit(name);
                            }
                        }
                    });
                }
            }
        };
        let mut count = 0usize;
        visit_declarations(&mut |_| {
            count = count.saturating_add(1);
        });
        if count == 0 {
            return None;
        }
        let Some(names) = super::backing::tracked_vec_box_with_capacity::<u64>(count) else {
            crate::record_memory_error_without_allocation(py);
            return None;
        };
        let mut names = super::backing::tracked_vec_box_from_raw(names);
        visit_declarations(&mut |name| {
            inc_ref_bits(py, name);
            names.push(name);
        });

        Some(super::seq_access::PinnedSequenceSnapshot::from_owned_values(py, names))
    }
}
