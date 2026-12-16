use super::*;
use crate::BuiltinExc;
use crate::builtins::compatibility_error::CompatibilityError;
use crate::object::memoryview::{
    memoryview_adjust_format, memoryview_assign_slice, memoryview_is_index_key,
    memoryview_read_item_at, memoryview_slice, memoryview_write_item_at,
};
use crate::object::ops_string::wtf8_step;

#[cfg(test)]
mod comparison_consumer_tests;
#[cfg(test)]
mod index_status_tests;

pub(crate) fn value_supports_mp_subscript(_py: &PyToken<'_>, obj_bits: u64) -> Result<bool, ()> {
    if let Some(ptr) = obj_from_bits(obj_bits).as_ptr()
        && unsafe { object_type_id(ptr) } == crate::TYPE_ID_FOREIGN
    {
        let native = unsafe { crate::object::foreign::foreign_ptr_from_obj(ptr) };
        let status = unsafe {
            molt_cpython_abi::api::abstract_mapping::PyMapping_Check(
                std::ptr::with_exposed_provenance_mut(native),
            )
        };
        return Ok(status != 0);
    }
    unsafe {
        crate::builtins::attr::has_special_method(_py, obj_bits, crate::NameId::DunderGetitem)
    }
}

pub(crate) fn molt_index_attached_body(
    _py: &crate::PyToken<'_>,
    obj_bits: u64,
    key_bits: u64,
) -> u64 {
    index_impl(_py, obj_bits, key_bits, false, true).unwrap_or_else(|()| MoltObject::none().bits())
}

pub(crate) fn molt_getitem_builtin_attached_body(
    _py: &crate::PyToken<'_>,
    obj_bits: u64,
    key_bits: u64,
) -> u64 {
    index_impl(_py, obj_bits, key_bits, true, true).unwrap_or_else(|()| MoltObject::none().bits())
}

/// Invoke an admitted native sq_item with an already normalized index.
pub(crate) fn molt_sequence_item_builtin(obj_bits: u64, key_bits: u64) -> u64 {
    crate::with_gil_entry_nopanic!(_py, {
        index_impl(_py, obj_bits, key_bits, true, false)
            .unwrap_or_else(|()| MoltObject::none().bits())
    })
}

/// The item of an exact generic list without a C view at an inline-int
/// index, retained for the caller, or None when any of that does not hold or
/// the index is out of range. One borrowed read takes the length and the
/// item; the retain runs no code.
#[inline]
unsafe fn exact_list_item(
    py: &PyToken<'_>,
    ptr: *mut u8,
    index: i64,
    normalize_negative: bool,
) -> Option<u64> {
    unsafe {
        if object_type_id(ptr) != TYPE_ID_LIST
            || !crate::object::object_is_exact_builtin_list(py, ptr)
            || (*header_from_obj_ptr(ptr)).has_flag(crate::object::HEADER_FLAG_HAS_ABI_VIEW)
            || crate::object::layout::seq_vec_ptr(ptr).is_null()
        {
            return None;
        }
        crate::object::seq_access::with_borrowed(ptr, |items| {
            let index = if normalize_negative && index < 0 {
                index.checked_add(i64::try_from(items.len()).ok()?)?
            } else {
                index
            };
            let item = *items.get(usize::try_from(index).ok()?)?;
            inc_ref_bits(py, item);
            Some(item)
        })
    }
}

/// The item of an exact tuple at an inline-int index, retained for the
/// caller, or None when the tuple is a subclass instance or the index is out
/// of range. A tuple is immutable: the read takes no lock.
#[inline]
unsafe fn exact_tuple_item(
    py: &PyToken<'_>,
    ptr: *mut u8,
    index: i64,
    normalize_negative: bool,
) -> Option<u64> {
    unsafe {
        let class_bits = object_class_bits(ptr);
        if class_bits != 0 && class_bits != builtin_classes(py).tuple {
            return None;
        }
        crate::object::seq_access::with_immutable_tuple_slice(ptr, |items| {
            let index = if normalize_negative && index < 0 {
                index.checked_add(i64::try_from(items.len()).ok()?)?
            } else {
                index
            };
            let item = *items.get(usize::try_from(index).ok()?)?;
            inc_ref_bits(py, item);
            Some(item)
        })?
    }
}

/// Store `value` into an exact generic list without a C view at an
/// inline-int index in range: `Some(stored)`, where a failed store has raised.
/// `None`, having changed nothing, when any of that does not hold, including
/// a store the list's own authority declined without raising.
#[inline]
unsafe fn store_exact_list_item(
    py: &PyToken<'_>,
    ptr: *mut u8,
    index: i64,
    value: u64,
) -> Option<bool> {
    unsafe {
        if object_type_id(ptr) != TYPE_ID_LIST
            || !crate::object::object_is_exact_builtin_list(py, ptr)
            || (*header_from_obj_ptr(ptr)).has_flag(crate::object::HEADER_FLAG_HAS_ABI_VIEW)
        {
            return None;
        }
        if crate::object::layout::seq_vec_ptr(ptr).is_null() {
            return None;
        }
        let len = crate::object::seq_access::len(ptr) as i64;
        let index = if index < 0 { index + len } else { index };
        if !(0..len).contains(&index) {
            return None;
        }
        if crate::object::list_mutation::replace_one_with_projection(
            py,
            ptr,
            index as usize,
            value,
            std::ptr::null_mut(),
        ) {
            Some(true)
        } else {
            exception_pending(py).then_some(false)
        }
    }
}

/// The builtin containers whose exact instances a subscript reads first, on
/// one type-id switch: an exact tuple or list read at an inline int in range
/// is one bounds check and one load; an exact dict reads its table. An exact
/// builtin is a builtin receiver, neither foreign nor a native tuple, so no
/// protocol check applies to it.
///
/// The switch is the one authority for which builtin types own a subscript
/// primitive. An item site's record names such a type by its type id and
/// calls [`ExactSubscript::site_entry`], so a hit skips the switch (design 78
/// section 5.13).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ExactSubscript {
    Tuple,
    List,
    Dict,
}

impl ExactSubscript {
    pub(crate) fn of_type_id(type_id: u32) -> Option<Self> {
        match type_id {
            TYPE_ID_TUPLE => Some(Self::Tuple),
            TYPE_ID_LIST => Some(Self::List),
            TYPE_ID_DICT => Some(Self::Dict),
            _ => None,
        }
    }

    /// The read of an exact instance, or None when the receiver is not exact
    /// or the key or index takes the protocol. Err: an exception is pending.
    ///
    /// # Safety
    /// `ptr` is a live object of this type id; the GIL is held.
    #[inline(always)]
    unsafe fn read(
        self,
        py: &PyToken<'_>,
        ptr: *mut u8,
        key_bits: u64,
        normalize_negative: bool,
    ) -> Option<Result<u64, ()>> {
        unsafe {
            match self {
                Self::Tuple => obj_from_bits(key_bits)
                    .as_int()
                    .and_then(|index| exact_tuple_item(py, ptr, index, normalize_negative))
                    .map(Ok),
                Self::List => obj_from_bits(key_bits)
                    .as_int()
                    .and_then(|index| exact_list_item(py, ptr, index, normalize_negative))
                    .map(Ok),
                Self::Dict if object_is_exact_builtin_dict(py, ptr) => {
                    Some(match dict_get_in_place(py, ptr, key_bits) {
                        Ok(Some(val)) => {
                            if obj_from_bits(val).as_ptr().is_some() {
                                inc_ref_bits(py, val);
                            }
                            Ok(val)
                        }
                        Ok(None) => {
                            raise_key_error_with_key::<()>(py, key_bits);
                            Err(())
                        }
                        Err(()) => Err(()),
                    })
                }
                Self::Dict => None,
            }
        }
    }

    /// The entry an item site's record holds for this type: the compiled
    /// entry ABI, `(context, receiver, key) -> owned`, borrowing both words,
    /// with the type's own read and no type switch. None on wasm32: there a
    /// record's entry indexes the compiled module's table, which holds no
    /// runtime function.
    pub(crate) fn site_entry(self) -> Option<u64> {
        if cfg!(target_arch = "wasm32") {
            return None;
        }
        let entry: unsafe extern "C" fn(u64, u64, u64) -> u64 = match self {
            Self::Tuple => tuple_site_entry,
            Self::List => list_site_entry,
            Self::Dict => dict_site_entry,
        };
        Some(entry as usize as u64)
    }
}

/// `x[k]` for an item site whose record names `kind`: the type's read, then
/// the protocol for any other key or index.
#[inline(always)]
unsafe fn site_subscript(kind: ExactSubscript, context: u64, obj_bits: u64, key_bits: u64) -> u64 {
    let py: &PyToken<'_> = unsafe { &*std::ptr::with_exposed_provenance(context as usize) };
    let read = obj_from_bits(obj_bits)
        .as_ptr()
        .and_then(|ptr| unsafe { kind.read(py, ptr, key_bits, true) });
    read.unwrap_or_else(|| index_impl(py, obj_bits, key_bits, false, true))
        .unwrap_or_else(|()| MoltObject::none().bits())
}

unsafe extern "C" fn tuple_site_entry(context: u64, obj_bits: u64, key_bits: u64) -> u64 {
    unsafe { site_subscript(ExactSubscript::Tuple, context, obj_bits, key_bits) }
}

unsafe extern "C" fn list_site_entry(context: u64, obj_bits: u64, key_bits: u64) -> u64 {
    unsafe { site_subscript(ExactSubscript::List, context, obj_bits, key_bits) }
}

unsafe extern "C" fn dict_site_entry(context: u64, obj_bits: u64, key_bits: u64) -> u64 {
    unsafe { site_subscript(ExactSubscript::Dict, context, obj_bits, key_bits) }
}

pub(crate) fn index_impl(
    _py: &PyToken<'_>,
    obj_bits: u64,
    key_bits: u64,
    builtin_only: bool,
    normalize_negative: bool,
) -> Result<u64, ()> {
    if let Some(obj_ptr) = obj_from_bits(obj_bits).as_ptr()
        && let Some(kind) = ExactSubscript::of_type_id(unsafe { object_type_id(obj_ptr) })
        && let Some(read) = unsafe { kind.read(_py, obj_ptr, key_bits, normalize_negative) }
    {
        return read;
    }
    {
        if let Some(obj_ptr) = obj_from_bits(obj_bits).as_ptr() {
            unsafe {
                if !builtin_only && object_type_id(obj_ptr) == crate::TYPE_ID_FOREIGN {
                    use crate::object::foreign::NativeObjectOwner;
                    use molt_cpython_abi::{bridge::GLOBAL_BRIDGE, hooks::DecodedHandleResult};
                    let receiver = NativeObjectOwner::from_owned(
                        GLOBAL_BRIDGE.borrowed_handle_to_new_pyobj(obj_bits),
                    );
                    if receiver.as_ptr().is_null() {
                        crate::cpython_abi_hooks::propagate_native_failure(
                            _py,
                            "subscript receiver",
                        );
                        return Err(());
                    }
                    let key = NativeObjectOwner::from_owned(
                        GLOBAL_BRIDGE.borrowed_handle_to_new_pyobj(key_bits),
                    );
                    if key.as_ptr().is_null() {
                        crate::cpython_abi_hooks::propagate_native_failure(_py, "subscript key");
                        return Err(());
                    }
                    let result = molt_cpython_abi::api::object::PyObject_GetItem(
                        receiver.as_ptr(),
                        key.as_ptr(),
                    );
                    return match molt_cpython_abi::bridge::owned_native_result_to_runtime(result)
                        .decode()
                    {
                        DecodedHandleResult::Ok(bits) => Ok(bits),
                        DecodedHandleResult::Missing | DecodedHandleResult::Error => {
                            crate::cpython_abi_hooks::propagate_native_failure(
                                _py,
                                "native subscript",
                            );
                            Err(())
                        }
                    };
                }
                if !builtin_only && !crate::object::iterable::builtin_receiver(_py, obj_ptr) {
                    if let Some(method) = match crate::builtins::attr::lookup_special_method(
                        _py,
                        obj_bits,
                        crate::NameId::DunderGetitem,
                    )
                    .into_result()
                    {
                        Ok(value) => value,
                        Err(()) => return Err(()),
                    } {
                        let result = call_callable1(_py, method, key_bits);
                        let failed = exception_pending(_py);
                        dec_ref_bits(_py, method);
                        if failed {
                            dec_ref_bits(_py, result);
                            return Err(());
                        }
                        return Ok(result);
                    }
                    // Classes also support __class_getitem__; ordinary values
                    // have exhausted their live protocol at this boundary.
                    if object_type_id(obj_ptr) != TYPE_ID_TYPE {
                        raise_exception::<()>(
                            _py,
                            BuiltinExc::TypeError,
                            &format!(
                                "'{}' object is not subscriptable",
                                type_name(_py, obj_from_bits(obj_bits))
                            ),
                        );
                        return Err(());
                    }
                }
                if builtin_only && crate::object::tuple_storage::native_tuple(obj_bits).is_some() {
                    let tuple =
                        crate::object::tuple_storage::TupleStorage::from_bits(_py, obj_bits)
                            .unwrap();
                    return tuple.getitem(key_bits, normalize_negative);
                }
                // list_int: flat i64 storage — delegate to specialized getitem
                let tid = object_type_id(obj_ptr);
                if tid == TYPE_ID_LIST_INT {
                    return super::specialized_list::list_int_getitem_impl(
                        obj_bits,
                        key_bits,
                        normalize_negative,
                    );
                }
                // list_bool: flat u8 storage — delegate to specialized getitem
                if tid == TYPE_ID_LIST_BOOL {
                    return super::specialized_list::list_bool_getitem_impl(
                        obj_bits,
                        key_bits,
                        normalize_negative,
                    );
                }
            }
        }
        let obj = obj_from_bits(obj_bits);
        let key = obj_from_bits(key_bits);
        if let Some(ptr) = obj.as_ptr() {
            unsafe {
                let type_id = object_type_id(ptr);
                if type_id == TYPE_ID_MEMORYVIEW {
                    if let Some(slice_ptr) = key.as_ptr()
                        && object_type_id(slice_ptr) == TYPE_ID_SLICE
                    {
                        return {
                            let bits = memoryview_slice(
                                _py,
                                ptr,
                                slice_start_bits(slice_ptr),
                                slice_stop_bits(slice_ptr),
                                slice_step_bits(slice_ptr),
                            );
                            if obj_from_bits(bits).is_none() {
                                Err(())
                            } else {
                                Ok(bits)
                            }
                        };
                    }
                    if memoryview_released(ptr) {
                        raise_released_memoryview::<()>(_py);
                        return Err(());
                    }
                    if memoryview_data(ptr).is_null() {
                        raise_exception::<()>(
                            _py,
                            BuiltinExc::BufferError,
                            "invalid memoryview storage",
                        );
                        return Err(());
                    }
                    let shape = memoryview_shape(ptr).unwrap_or(&[]);
                    let strides = memoryview_strides(ptr).unwrap_or(&[]);
                    let ndim = shape.len();
                    if ndim == 0 {
                        if key
                            .as_ptr()
                            .is_some_and(|key| object_type_id(key) == TYPE_ID_ELLIPSIS)
                        {
                            inc_ref_bits(_py, obj_bits);
                            return Ok(obj_bits);
                        }
                        if let Some(tup_ptr) = key.as_ptr()
                            && object_type_id(tup_ptr) == TYPE_ID_TUPLE
                            && crate::object::seq_access::with_immutable_tuple_slice(
                                tup_ptr,
                                |elems| elems.is_empty(),
                            )
                            .unwrap_or(false)
                        {
                            let Some(format) = memoryview_adjust_format(_py, ptr) else {
                                return Err(());
                            };
                            let val = memoryview_read_item_at(_py, ptr, 0, &format);
                            return val.ok_or(());
                        }
                        raise_exception::<()>(
                            _py,
                            BuiltinExc::TypeError,
                            "invalid indexing of 0-dim memory",
                        );
                        return Err(());
                    }
                    if let Some(tup_ptr) = key.as_ptr()
                        && object_type_id(tup_ptr) == TYPE_ID_TUPLE
                    {
                        let Some(elems) = crate::object::seq_access::snapshot(
                            _py,
                            tup_ptr,
                            "memoryview index tuple snapshot allocation failed",
                        ) else {
                            return Err(());
                        };
                        let mut has_slice = false;
                        let mut all_slice = true;
                        for &elem_bits in elems.iter() {
                            let elem_obj = obj_from_bits(elem_bits);
                            if let Some(elem_ptr) = elem_obj.as_ptr() {
                                if object_type_id(elem_ptr) == TYPE_ID_SLICE {
                                    has_slice = true;
                                } else {
                                    all_slice = false;
                                }
                            } else {
                                all_slice = false;
                            }
                        }
                        if has_slice {
                            if all_slice {
                                CompatibilityError::MemoryviewSlice {
                                    rank: ndim,
                                    slices: elems.len(),
                                    tuple: true,
                                    assignment: false,
                                }
                                .raise::<()>(_py);
                                return Err(());
                            }
                            raise_exception::<()>(
                                _py,
                                BuiltinExc::TypeError,
                                "memoryview: invalid slice key",
                            );
                            return Err(());
                        }
                        if !match elems.iter().try_fold(true, |valid, &key| {
                            if valid {
                                memoryview_is_index_key(_py, key)
                            } else {
                                Ok(false)
                            }
                        }) {
                            Ok(valid) => valid,
                            Err(()) => return Err(()),
                        } {
                            raise_exception::<()>(
                                _py,
                                BuiltinExc::TypeError,
                                "memoryview: invalid slice key",
                            );
                            return Err(());
                        }
                        let Some(format) = memoryview_adjust_format(_py, ptr) else {
                            return Err(());
                        };
                        if elems.len() < ndim {
                            CompatibilityError::MemoryviewSubView {
                                rank: ndim,
                                indices: elems.len(),
                                tuple: true,
                                assignment: false,
                            }
                            .raise::<()>(_py);
                            return Err(());
                        }
                        if elems.len() > ndim {
                            let msg = format!(
                                "cannot index {}-dimension view with {}-element tuple",
                                ndim,
                                elems.len()
                            );
                            raise_exception::<()>(_py, BuiltinExc::TypeError, &msg);
                            return Err(());
                        }
                        if shape.len() != strides.len() {
                            raise_exception::<()>(
                                _py,
                                BuiltinExc::BufferError,
                                "invalid memoryview strides",
                            );
                            return Err(());
                        }
                        let mut indices = Vec::with_capacity(elems.len());
                        for (dim, &elem_bits) in elems.iter().enumerate() {
                            let Some(idx) = sequence_index_i64_with_type_error(
                                _py,
                                elem_bits,
                                "memoryview: invalid slice key",
                            ) else {
                                return Err(());
                            };
                            let mut i = idx;
                            let dim_len = shape[dim];
                            let dim_len_i64 = dim_len as i64;
                            if normalize_negative && i < 0 {
                                i += dim_len_i64;
                            }
                            if i < 0 || i >= dim_len_i64 {
                                let msg = format!("index out of bounds on dimension {}", dim + 1);
                                raise_exception::<()>(_py, BuiltinExc::IndexError, &msg);
                                return Err(());
                            }
                            indices.push(i as isize);
                        }
                        let Some(pos) = memoryview_strided_offset(&indices, strides) else {
                            raise_exception::<()>(
                                _py,
                                BuiltinExc::BufferError,
                                "invalid memoryview index offset",
                            );
                            return Err(());
                        };
                        let val = memoryview_read_item_at(_py, ptr, pos, &format);
                        return val.ok_or(());
                    }
                    let Some(idx) = sequence_index_i64_with_type_error(
                        _py,
                        key_bits,
                        "memoryview: invalid slice key",
                    ) else {
                        return Err(());
                    };
                    if memoryview_released(ptr) {
                        raise_released_memoryview::<()>(_py);
                        return Err(());
                    }
                    let Some(format) = memoryview_adjust_format(_py, ptr) else {
                        return Err(());
                    };
                    if ndim > 1 {
                        CompatibilityError::MemoryviewSubView {
                            rank: ndim,
                            indices: 1,
                            tuple: false,
                            assignment: false,
                        }
                        .raise::<()>(_py);
                        return Err(());
                    }
                    let len = shape[0] as i64;
                    let mut i = idx;
                    if normalize_negative && i < 0 {
                        i += len;
                    }
                    if i < 0 || i >= len {
                        raise_exception::<()>(
                            _py,
                            BuiltinExc::IndexError,
                            "index out of bounds on dimension 1",
                        );
                        return Err(());
                    }
                    let Some(pos) = memoryview_linear_offset(i as usize, strides[0]) else {
                        raise_exception::<()>(
                            _py,
                            BuiltinExc::BufferError,
                            "invalid memoryview index offset",
                        );
                        return Err(());
                    };
                    let val = memoryview_read_item_at(_py, ptr, pos, &format);
                    return val.ok_or(());
                }
                if type_id == TYPE_ID_STRING
                    || type_id == TYPE_ID_BYTES
                    || type_id == TYPE_ID_BYTEARRAY
                {
                    if let Some(slice_ptr) = key.as_ptr()
                        && object_type_id(slice_ptr) == TYPE_ID_SLICE
                    {
                        let start_obj = obj_from_bits(slice_start_bits(slice_ptr));
                        let stop_obj = obj_from_bits(slice_stop_bits(slice_ptr));
                        let step_obj = obj_from_bits(slice_step_bits(slice_ptr));
                        let slice = match crate::object::ops_sys::DecodedSlice::decode(
                            _py, start_obj, stop_obj, step_obj,
                        ) {
                            Ok(slice) => slice,
                            Err(err) => {
                                return {
                                    slice_error(_py, err);
                                    Err(())
                                };
                            }
                        };
                        let bytes = if type_id == TYPE_ID_STRING {
                            std::slice::from_raw_parts(string_bytes(ptr), string_len(ptr))
                        } else {
                            std::slice::from_raw_parts(bytes_data(ptr), bytes_len(ptr))
                        };
                        let len = if type_id == TYPE_ID_STRING {
                            utf8_codepoint_count_cached(_py, bytes, Some(ptr as usize)) as isize
                        } else {
                            bytes.len() as isize
                        };
                        let (start, stop, step) = slice.adjust(len);
                        let out_ptr = if step == 1 {
                            let s = start as usize;
                            let e = stop as usize;
                            if s >= e {
                                if type_id == TYPE_ID_STRING {
                                    alloc_string(_py, &[])
                                } else if type_id == TYPE_ID_BYTES {
                                    alloc_bytes(_py, &[])
                                } else {
                                    alloc_bytearray(_py, &[])
                                }
                            } else if type_id == TYPE_ID_STRING {
                                let start_byte = utf8_char_to_byte_index_cached(
                                    _py,
                                    bytes,
                                    s as i64,
                                    Some(ptr as usize),
                                );
                                let end_byte = utf8_char_to_byte_index_cached(
                                    _py,
                                    bytes,
                                    e as i64,
                                    Some(ptr as usize),
                                );
                                alloc_string(_py, &bytes[start_byte..end_byte])
                            } else if type_id == TYPE_ID_BYTES {
                                alloc_bytes(_py, &bytes[s..e])
                            } else {
                                alloc_bytearray(_py, &bytes[s..e])
                            }
                        } else {
                            let indices = slice_positions(start, stop, step);
                            let mut out = Vec::with_capacity(indices.len());
                            if type_id == TYPE_ID_STRING {
                                if let Some(first) = indices.clone().next() {
                                    let mut character = first;
                                    let mut byte = utf8_char_to_byte_index_cached(
                                        _py,
                                        bytes,
                                        first as i64,
                                        Some(ptr as usize),
                                    );
                                    // Adjusted slice indices are monotonic. Locate the
                                    // first once, then visit each intervening code point
                                    // at most once instead of restarting prefix walks.
                                    for idx in indices {
                                        while character < idx {
                                            byte = wtf8_step(bytes, byte, false)
                                                .expect("normalized string slice boundary")
                                                .0;
                                            character += 1;
                                        }
                                        while character > idx {
                                            byte = wtf8_step(bytes, byte, true)
                                                .expect("normalized string slice boundary")
                                                .0;
                                            character -= 1;
                                        }
                                        let end = wtf8_step(bytes, byte, false)
                                            .expect("normalized string slice element")
                                            .0;
                                        out.extend_from_slice(&bytes[byte..end]);
                                    }
                                }
                            } else {
                                for idx in indices {
                                    out.push(bytes[idx]);
                                }
                            }
                            if type_id == TYPE_ID_STRING {
                                alloc_string(_py, &out)
                            } else if type_id == TYPE_ID_BYTES {
                                alloc_bytes(_py, &out)
                            } else {
                                alloc_bytearray(_py, &out)
                            }
                        };
                        if out_ptr.is_null() {
                            return Err(());
                        }
                        return Ok(MoltObject::from_ptr(out_ptr).bits());
                    }
                    let idx = match type_id {
                        TYPE_ID_BYTEARRAY => sequence_index_i64(_py, key_bits, "bytearray"),
                        TYPE_ID_STRING => crate::builtins::numbers::string_index_i64(_py, key_bits),
                        _ => sequence_index_i64_with_type_error(
                            _py,
                            key_bits,
                            crate::builtins::numbers::LazyMessage(|| {
                                format!(
                                    "byte indices must be integers or slices, not {}",
                                    type_name(_py, key)
                                )
                            }),
                        ),
                    };
                    let Some(idx) = idx else {
                        return Err(());
                    };
                    if type_id == TYPE_ID_STRING {
                        let bytes = std::slice::from_raw_parts(string_bytes(ptr), string_len(ptr));
                        let mut i = idx;
                        let len = utf8_codepoint_count_cached(_py, bytes, Some(ptr as usize));
                        if normalize_negative && i < 0 {
                            i += len;
                        }
                        if i < 0 || i >= len {
                            raise_exception::<()>(
                                _py,
                                BuiltinExc::IndexError,
                                "string index out of range",
                            );
                            return Err(());
                        }
                        let start =
                            utf8_char_to_byte_index_cached(_py, bytes, i, Some(ptr as usize));
                        let Some((_, code)) = wtf8_step(bytes, start, false) else {
                            raise_exception::<()>(
                                _py,
                                BuiltinExc::IndexError,
                                "string index out of range",
                            );
                            return Err(());
                        };
                        let out_ptr = crate::object::builders::alloc_character(_py, code);
                        if out_ptr.is_null() {
                            return Err(());
                        }
                        return Ok(MoltObject::from_ptr(out_ptr).bits());
                    }
                    let bytes = std::slice::from_raw_parts(bytes_data(ptr), bytes_len(ptr));
                    let len = bytes.len() as i64;
                    let mut i = idx;
                    if normalize_negative && i < 0 {
                        i += len;
                    }
                    if i < 0 || i >= len {
                        if type_id == TYPE_ID_BYTEARRAY {
                            raise_exception::<()>(
                                _py,
                                BuiltinExc::IndexError,
                                "bytearray index out of range",
                            );
                            return Err(());
                        }
                        raise_exception::<()>(_py, BuiltinExc::IndexError, "index out of range");
                        return Err(());
                    }
                    return Ok(MoltObject::from_int(bytes[i as usize] as i64).bits());
                }
                let type_id = object_type_id(ptr);
                if type_id == TYPE_ID_LIST {
                    if let Some(slice_ptr) = key.as_ptr()
                        && object_type_id(slice_ptr) == TYPE_ID_SLICE
                    {
                        let slice = match crate::object::ops_sys::DecodedSlice::decode(
                            _py,
                            obj_from_bits(slice_start_bits(slice_ptr)),
                            obj_from_bits(slice_stop_bits(slice_ptr)),
                            obj_from_bits(slice_step_bits(slice_ptr)),
                        ) {
                            Ok(slice) => slice,
                            Err(err) => {
                                return {
                                    slice_error(_py, err);
                                    Err(())
                                };
                            }
                        };
                        let Some(selected) = crate::object::seq_access::snapshot_slice(
                            _py,
                            ptr,
                            &slice,
                            "list slice snapshot allocation failed",
                        ) else {
                            return Err(());
                        };
                        let out_ptr =
                            crate::object::builders::alloc_list_from_snapshot(_py, selected);
                        if out_ptr.is_null() {
                            return Err(());
                        }
                        return Ok(MoltObject::from_ptr(out_ptr).bits());
                    }
                    // CPython sequence subscript requires the integer protocol
                    // (`__index__`): int / bool / int-subclass / object with
                    // `__index__`. A float — even an integral `2.0` — has no
                    // `nb_index` and must raise TypeError, never be truncated.
                    // `sequence_index_i64` is the single authority enforcing this;
                    // never reintroduce `to_i64` here (it accepts integral floats
                    // and silently diverges from CPython).
                    let Some(idx) = sequence_index_i64(_py, key_bits, "list") else {
                        return Err(());
                    };
                    let len = list_len(ptr) as i64;
                    let mut i = idx;
                    if normalize_negative && i < 0 {
                        i += len;
                    }
                    if i < 0 || i >= len {
                        if debug_index_enabled() {
                            let task = crate::current_task_key()
                                .map(|slot| slot.0 as usize)
                                .unwrap_or(0);
                            eprintln!(
                                "molt index oob task=0x{:x} type=list len={} idx={}",
                                task, len, i
                            );
                        }
                        raise_exception::<()>(
                            _py,
                            BuiltinExc::IndexError,
                            "list index out of range",
                        );
                        return Err(());
                    }
                    let Some(val_item) = crate::object::seq_access::pin_item(_py, ptr, i as usize)
                    else {
                        raise_exception::<()>(
                            _py,
                            BuiltinExc::IndexError,
                            "list index out of range",
                        );
                        return Err(());
                    };
                    let val = val_item.bits();
                    if debug_index_list_enabled() {
                        let val_obj = obj_from_bits(val);
                        eprintln!(
                            "molt_index list obj=0x{:x} idx={} val_type={} val_bits=0x{:x}",
                            obj_bits,
                            i,
                            type_name(_py, val_obj),
                            val
                        );
                    }
                    inc_ref_bits(_py, val);
                    drop(val_item);
                    return Ok(val);
                }
                if type_id == TYPE_ID_TUPLE {
                    if let Some(slice_ptr) = key.as_ptr()
                        && object_type_id(slice_ptr) == TYPE_ID_SLICE
                    {
                        // A tuple is immutable and the caller keeps it alive:
                        // its items are read borrowed, with no snapshot, and
                        // the result is allocated once at its final length.
                        // Index conversion may run `__index__` first; it
                        // cannot change the tuple.
                        let len = tuple_len(ptr) as isize;
                        let start_obj = obj_from_bits(slice_start_bits(slice_ptr));
                        let stop_obj = obj_from_bits(slice_stop_bits(slice_ptr));
                        let step_obj = obj_from_bits(slice_step_bits(slice_ptr));
                        let (start, stop, step) = match normalize_slice_indices(
                            _py, len, start_obj, stop_obj, step_obj,
                        ) {
                            Ok(vals) => vals,
                            Err(err) => {
                                return {
                                    slice_error(_py, err);
                                    Err(())
                                };
                            }
                        };
                        let out_ptr =
                            crate::object::seq_access::with_immutable_tuple_slice(ptr, |items| {
                                if step == 1 {
                                    let range = start as usize..(stop as usize).max(start as usize);
                                    alloc_tuple(_py, &items[range])
                                } else {
                                    let picked: Vec<u64> = slice_positions(start, stop, step)
                                        .map(|position| items[position])
                                        .collect();
                                    alloc_tuple(_py, &picked)
                                }
                            })
                            .expect("type-checked tuple must expose immutable storage");
                        if out_ptr.is_null() {
                            return Err(());
                        }
                        return Ok(MoltObject::from_ptr(out_ptr).bits());
                    }
                    // `__index__`-only key coercion (see the list branch above):
                    // float keys raise TypeError, they are not truncated.
                    let Some(idx) = sequence_index_i64(_py, key_bits, "tuple") else {
                        return Err(());
                    };
                    let len = tuple_len(ptr) as i64;
                    let mut i = idx;
                    if normalize_negative && i < 0 {
                        i += len;
                    }
                    if i < 0 || i >= len {
                        if debug_index_enabled() {
                            let task = crate::current_task_key()
                                .map(|slot| slot.0 as usize)
                                .unwrap_or(0);
                            eprintln!(
                                "molt index oob task=0x{:x} type=tuple len={} idx={}",
                                task, len, i
                            );
                        }
                        raise_exception::<()>(
                            _py,
                            BuiltinExc::IndexError,
                            "tuple index out of range",
                        );
                        return Err(());
                    }
                    let Some(val) = crate::object::seq_access::item(ptr, i as usize) else {
                        raise_exception::<()>(
                            _py,
                            BuiltinExc::IndexError,
                            "tuple index out of range",
                        );
                        return Err(());
                    };
                    inc_ref_bits(_py, val);
                    return Ok(val);
                }
                if type_id == TYPE_ID_RANGE {
                    // `__index__`-only key coercion: `index_i64_integral_bits`
                    // accepts int / bool / int-subclass but rejects float, so a
                    // float key falls through to the bigint fallback below, which
                    // raises the standard TypeError. A bare bigint / `__index__`
                    // object also routes to the fallback (correct, just colder).
                    if let Some((start_i64, stop_i64, step_i64)) = range_components_i64(ptr)
                        && let Some(mut idx_i64) = index_i64_integral_bits(key_bits)
                    {
                        if normalize_negative && idx_i64 < 0 {
                            let len = range_len_i128(start_i64, stop_i64, step_i64);
                            let adj = (idx_i64 as i128) + len;
                            if adj < 0 {
                                raise_exception::<()>(
                                    _py,
                                    BuiltinExc::IndexError,
                                    "range object index out of range",
                                );
                                return Err(());
                            }
                            idx_i64 = match i64::try_from(adj) {
                                Ok(v) => v,
                                Err(_) => {
                                    raise_exception::<()>(
                                        _py,
                                        BuiltinExc::IndexError,
                                        "range object index out of range",
                                    );
                                    return Err(());
                                }
                            };
                        }
                        if let Some(value) =
                            range_value_at_index_i64(start_i64, stop_i64, step_i64, idx_i64 as i128)
                        {
                            return {
                                let bits = int_bits_from_i64(_py, value);
                                if obj_from_bits(bits).is_none() {
                                    Err(())
                                } else {
                                    Ok(bits)
                                }
                            };
                        }
                        raise_exception::<()>(
                            _py,
                            BuiltinExc::IndexError,
                            "range object index out of range",
                        );
                        return Err(());
                    }
                    if let Some(slice_ptr) = key.as_ptr()
                        && object_type_id(slice_ptr) == TYPE_ID_SLICE
                    {
                        let Some((start, stop, step)) = range_components_bigint(ptr) else {
                            return Err(());
                        };
                        let len = range_len_bigint(&start, &stop, &step);
                        let Some((slice_start, slice_stop, slice_step)) =
                            crate::object::ops_slice::slice_indices_bigint(_py, slice_ptr, &len)
                        else {
                            return Err(());
                        };
                        // Preserve exact range parameters, including empty
                        // results and steps wider than the host word. Work is
                        // bounded by integer bit widths, never element count.
                        let substart = &start + &step * slice_start;
                        let substop = start + &step * slice_stop;
                        let substep = step * slice_step;
                        let result = alloc_range_from_bigints(_py, substart, substop, substep);
                        return if obj_from_bits(result).is_none() {
                            Err(())
                        } else {
                            Ok(result)
                        };
                    }
                    let Some(mut idx) = sequence_index_bigint(_py, key_bits, "range") else {
                        return Err(());
                    };
                    let Some((start, stop, step)) = range_components_bigint(ptr) else {
                        return Err(());
                    };
                    let len = range_len_bigint(&start, &stop, &step);
                    if normalize_negative && idx.is_negative() {
                        idx += &len;
                    }
                    if idx.is_negative() || idx >= len {
                        raise_exception::<()>(
                            _py,
                            BuiltinExc::IndexError,
                            "range object index out of range",
                        );
                        return Err(());
                    }
                    let val = start + step * idx;
                    return {
                        let bits = int_bits_from_bigint(_py, val);
                        if obj_from_bits(bits).is_none() {
                            Err(())
                        } else {
                            Ok(bits)
                        }
                    };
                }
                if let Some(dict_bits) = match dict_backing_bits(_py, obj_bits) {
                    Ok(storage) => storage,
                    Err(()) => return Err(()),
                } {
                    let Some(dict_ptr) = obj_from_bits(dict_bits).as_ptr() else {
                        return Err(());
                    };
                    if let Some(val) = match dict_get_in_place(_py, dict_ptr, key_bits) {
                        Ok(value) => value,
                        Err(()) => return Err(()),
                    } {
                        // Skip inc_ref for inline values (ints, bools, None).
                        if obj_from_bits(val).as_ptr().is_some() {
                            inc_ref_bits(_py, val);
                        }
                        return Ok(val);
                    }
                    if !object_is_exact_builtin_dict(_py, ptr)
                        && let Some(call_bits) = match crate::builtins::attr::lookup_special_method(
                            _py,
                            obj_bits,
                            crate::NameId::DunderMissing,
                        )
                        .into_result()
                        {
                            Ok(value) => value,
                            Err(()) => return Err(()),
                        }
                    {
                        exception_stack_push();
                        let res = call_callable1(_py, call_bits, key_bits);
                        let failed = exception_pending(_py);
                        dec_ref_bits(_py, call_bits);
                        if failed {
                            dec_ref_bits(_py, res);
                            exception_stack_pop(_py);
                            return Err(());
                        }
                        exception_stack_pop(_py);
                        return Ok(res);
                    }
                    raise_key_error_with_key::<()>(_py, key_bits);
                    return Err(());
                }
                if type_id == TYPE_ID_DICT_KEYS_VIEW
                    || type_id == TYPE_ID_DICT_VALUES_VIEW
                    || type_id == TYPE_ID_DICT_ITEMS_VIEW
                {
                    let view_name = type_name(_py, obj);
                    let msg = format!("'{}' object is not subscriptable", view_name);
                    raise_exception::<()>(_py, BuiltinExc::TypeError, &msg);
                    return Err(());
                }
                if type_id == TYPE_ID_TYPE {
                    // Try explicit __class_getitem__ first (handles custom
                    // implementations in user-defined classes).
                    {
                        let name_bits = crate::NameId::DunderClassGetitem
                            .owned_bits(_py)
                            .ok_or(())?;
                        let lookup =
                            class_attr_lookup(_py, ptr, ptr, Some(ptr), name_bits).into_result();
                        dec_ref_bits(_py, name_bits);
                        let lookup = match lookup {
                            Ok(value) => value,
                            Err(()) => return Err(()),
                        };
                        if let Some(call_bits) = lookup {
                            exception_stack_push();
                            let res = call_callable1(_py, call_bits, key_bits);
                            let failed = exception_pending(_py);
                            dec_ref_bits(_py, call_bits);
                            if failed {
                                dec_ref_bits(_py, res);
                                exception_stack_pop(_py);
                                return Err(());
                            }
                            exception_stack_pop(_py);
                            return Ok(res);
                        }
                    }
                    // CPython rule: a type is subscriptable IFF `__class_getitem__`
                    // is resolvable on it. The explicit-call path above handles a
                    // *bindable* `__class_getitem__` (user classes with a plain
                    // `def __class_getitem__`). The remaining case is the DEFAULT
                    // `__class_getitem__ = classmethod(GenericAlias)` carried by the
                    // generic-capable builtins, `collections.abc.*`, `typing.*`, and
                    // PEP 695 generics — whose bound form is a classmethod wrapping
                    // the `GenericAlias` *type* (not a function) that the call path
                    // intentionally does not invoke. For those we PRESENCE-check
                    // `__class_getitem__` in the MRO (no bind/call) and, when found,
                    // produce the default `GenericAlias(cls, params)` directly — the
                    // exact value `classmethod(GenericAlias)(cls, params)` yields.
                    //
                    // When `__class_getitem__` is ABSENT from the entire MRO
                    // (`int`, `str`, `float`, `bool`, `bytes`, `complex`, `object`,
                    // `range`, `slice`, `bytearray`, a bare user `class C: ...`),
                    // the type is NOT subscriptable: fall through to the shared
                    // not-subscriptable raise, which emits
                    // `TypeError: type 'X' is not subscriptable` for a
                    // `TYPE_ID_TYPE` receiver — byte-identical to CPython
                    // 3.12/3.13/3.14. This removes molt's prior unconditional
                    // default-GenericAlias-for-every-type divergence.
                    {
                        let cgi_name_bits = crate::NameId::DunderClassGetitem
                            .owned_bits(_py)
                            .ok_or(())?;
                        let present = class_attr_lookup_raw_mro(_py, ptr, cgi_name_bits);
                        dec_ref_bits(_py, cgi_name_bits);
                        let present = match present {
                            Ok(value) => value.is_some(),
                            Err(()) => return Err(()),
                        };
                        if present {
                            return {
                                let bits =
                                    crate::builtins::types::molt_generic_alias_new_attached_body(
                                        _py, obj_bits, key_bits,
                                    );
                                if obj_from_bits(bits).is_none() {
                                    Err(())
                                } else {
                                    Ok(bits)
                                }
                            };
                        }
                    }
                }
            }
            let msg = if unsafe { object_type_id(ptr) } == TYPE_ID_TYPE {
                let class_name =
                    unsafe { string_obj_to_owned(obj_from_bits(class_name_bits(ptr))) }
                        .unwrap_or_else(|| "object".to_string());
                if debug_subscript_enabled() {
                    eprintln!(
                        "[MOLT-DEBUG] subscript fail (TYPE_ID_TYPE, no __class_getitem__): class_name={}, obj_bits=0x{:016x}, key_bits=0x{:016x}",
                        class_name, obj_bits, key_bits
                    );
                }
                format!("type '{}' is not subscriptable", class_name)
            } else {
                let tn = type_name(_py, obj);
                let tid = unsafe { object_type_id(ptr) };
                if debug_subscript_enabled() {
                    eprintln!(
                        "[MOLT-DEBUG] subscript fail (ptr path): type_name={}, type_id={}, obj_bits=0x{:016x}, key_bits=0x{:016x}",
                        tn, tid, obj_bits, key_bits
                    );
                }
                format!("'{}' object is not subscriptable", tn)
            };
            raise_exception::<()>(_py, BuiltinExc::TypeError, &msg);
            return Err(());
        }
        let obj_dbg = obj_from_bits(obj_bits);
        if debug_subscript_enabled() {
            eprintln!(
                "[MOLT-DEBUG] subscript fail (no-ptr path): type_name={}, obj_bits=0x{:016x}, key_bits=0x{:016x}, is_int={}, is_float={}, is_bool={}, is_none={}, is_pending={}",
                type_name(_py, obj_dbg),
                obj_bits,
                key_bits,
                obj_dbg.is_int(),
                obj_dbg.is_float(),
                obj_dbg.is_bool(),
                obj_dbg.is_none(),
                obj_dbg.is_pending()
            );
        }
        let msg = format!("'{}' object is not subscriptable", type_name(_py, obj));
        raise_exception::<()>(_py, BuiltinExc::TypeError, &msg);
        Err(())
    }
}

pub(crate) fn molt_ord_at_attached_body(
    _py: &crate::PyToken<'_>,
    obj_bits: u64,
    key_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let obj = obj_from_bits(obj_bits);
        let key = obj_from_bits(key_bits);
        if let Some(ptr) = obj.as_ptr() {
            unsafe {
                if object_type_id(ptr) == TYPE_ID_STRING
                    && crate::object::iterable::builtin_receiver(_py, ptr)
                {
                    if key
                        .as_ptr()
                        .is_some_and(|key_ptr| object_type_id(key_ptr) == TYPE_ID_SLICE)
                    {
                        let indexed = molt_index_attached_body(_py, obj_bits, key_bits);
                        if exception_pending(_py) {
                            return MoltObject::none().bits();
                        }
                        let out = crate::object::ops_sys::molt_ord_attached_body(_py, indexed);
                        if obj_from_bits(indexed).as_ptr().is_some() {
                            dec_ref_bits(_py, indexed);
                        }
                        return out;
                    }
                    let Some(idx) = crate::builtins::numbers::string_index_i64(_py, key_bits)
                    else {
                        return MoltObject::none().bits();
                    };
                    let bytes = std::slice::from_raw_parts(string_bytes(ptr), string_len(ptr));
                    let len = utf8_codepoint_count_cached(_py, bytes, Some(ptr as usize));
                    let mut i = idx;
                    if i < 0 {
                        i += len;
                    }
                    if i < 0 || i >= len {
                        return raise_exception::<_>(
                            _py,
                            BuiltinExc::IndexError,
                            "string index out of range",
                        );
                    }
                    let start = utf8_char_to_byte_index_cached(_py, bytes, i, Some(ptr as usize));
                    let Some((_, code)) = wtf8_step(bytes, start, false) else {
                        return raise_exception::<_>(
                            _py,
                            BuiltinExc::IndexError,
                            "string index out of range",
                        );
                    };
                    return MoltObject::from_int(code as i64).bits();
                }
            }
        }
        let indexed = molt_index_attached_body(_py, obj_bits, key_bits);
        if exception_pending(_py) {
            return MoltObject::none().bits();
        }
        let out = crate::object::ops_sys::molt_ord_attached_body(_py, indexed);
        if obj_from_bits(indexed).as_ptr().is_some() {
            dec_ref_bits(_py, indexed);
        }
        out
    })
}

/// Statement operation: successful builtin mutations return the borrowed
/// container without retaining it. Callers must inspect exception state, not
/// treat the ABI return as a newly owned value (StoreIndex has zero IR results).
pub(crate) fn molt_store_index_attached_body(
    _py: &crate::PyToken<'_>,
    obj_bits: u64,
    key_bits: u64,
    val_bits: u64,
) -> u64 {
    store_index_impl(obj_bits, key_bits, val_bits, false)
}

pub(crate) fn molt_setitem_builtin_attached_body(
    _py: &crate::PyToken<'_>,
    obj_bits: u64,
    key_bits: u64,
    val_bits: u64,
) -> u64 {
    store_index_impl(obj_bits, key_bits, val_bits, true)
}

pub(crate) fn molt_setitem_builtin_method_attached_body(
    _py: &crate::PyToken<'_>,
    obj_bits: u64,
    key_bits: u64,
    val_bits: u64,
) -> u64 {
    let _ = molt_setitem_builtin_attached_body(_py, obj_bits, key_bits, val_bits);
    MoltObject::none().bits()
}

fn store_index_impl(obj_bits: u64, key_bits: u64, val_bits: u64, builtin_only: bool) -> u64 {
    crate::with_gil_entry_nopanic!(_py, {
        // The exact builtin containers first, on one header load: an exact
        // list store at an inline int in range replaces one item; an exact
        // dict stores into its table. Any other receiver, key or index takes
        // the protocol.
        if let Some(ptr) = obj_from_bits(obj_bits).as_ptr() {
            match unsafe { object_type_id(ptr) } {
                TYPE_ID_LIST => {
                    if let Some(index) = obj_from_bits(key_bits).as_int()
                        && let Some(stored) =
                            unsafe { store_exact_list_item(_py, ptr, index, val_bits) }
                    {
                        return if stored {
                            obj_bits
                        } else {
                            MoltObject::none().bits()
                        };
                    }
                }
                TYPE_ID_DICT if unsafe { object_is_exact_builtin_dict(_py, ptr) } => {
                    if !unsafe { dict_set_in_place(_py, ptr, key_bits, val_bits) } {
                        return MoltObject::none().bits();
                    }
                    return obj_bits;
                }
                _ => {}
            }
        }
        let obj = obj_from_bits(obj_bits);
        // Fast path: dict[key] = val — skips type dispatch chain.
        if let Some(ptr) = obj.as_ptr() {
            unsafe {
                if !builtin_only
                    && (object_type_id(ptr) == crate::TYPE_ID_FOREIGN
                        || !crate::object::iterable::builtin_receiver(_py, ptr))
                {
                    if let Some(method) = match crate::builtins::attr::lookup_special_method(
                        _py,
                        obj_bits,
                        crate::NameId::DunderSetitem,
                    )
                    .into_result()
                    {
                        Ok(value) => value,
                        Err(()) => return MoltObject::none().bits(),
                    } {
                        let result = call_callable2(_py, method, key_bits, val_bits);
                        dec_ref_bits(_py, method);
                        dec_ref_bits(_py, result);
                        return if exception_pending(_py) {
                            MoltObject::none().bits()
                        } else {
                            obj_bits
                        };
                    }
                    return unsupported_item_mutation(_py, obj_bits, false);
                }
                if object_type_id(ptr) == TYPE_ID_DICT {
                    if !dict_set_in_place(_py, ptr, key_bits, val_bits) {
                        return MoltObject::none().bits();
                    }
                    return obj_bits;
                }
                // list_int: flat i64 storage — delegate to specialized setitem
                let tid = object_type_id(ptr);
                if tid == TYPE_ID_LIST_INT {
                    return molt_list_int_setitem_attached_body(_py, obj_bits, key_bits, val_bits);
                }
                // list_bool: flat u8 storage — delegate to specialized setitem
                if tid == TYPE_ID_LIST_BOOL {
                    return molt_list_bool_setitem_attached_body(_py, obj_bits, key_bits, val_bits);
                }
            }
        }
        let key = obj_from_bits(key_bits);
        if let Some(ptr) = obj.as_ptr() {
            unsafe {
                if object_type_id(ptr) == TYPE_ID_LIST_BOOL
                    || object_type_id(ptr) == TYPE_ID_LIST_INT
                {
                    crate::object::ops_list::promote_specialized_list_to_list(_py, ptr);
                }
                let type_id = object_type_id(ptr);
                if type_id == TYPE_ID_LIST {
                    if let Some(slice_ptr) = key.as_ptr()
                        && object_type_id(slice_ptr) == TYPE_ID_SLICE
                    {
                        let slice = match crate::object::ops_sys::DecodedSlice::decode(
                            _py,
                            obj_from_bits(slice_start_bits(slice_ptr)),
                            obj_from_bits(slice_stop_bits(slice_ptr)),
                            obj_from_bits(slice_step_bits(slice_ptr)),
                        ) {
                            Ok(slice) => slice,
                            Err(err) => return slice_error(_py, err),
                        };
                        let new_items = match collect_iterable_values(
                            _py,
                            val_bits,
                            "must assign iterable to extended slice",
                        ) {
                            Some(items) => items,
                            None => return MoltObject::none().bits(),
                        };
                        // Replacement iteration may resize the receiver. Slice
                        // bounds use the resulting size, as list_ass_subscript.
                        let (start, stop, step) = slice.adjust(list_len(ptr) as isize);
                        if step == 1 {
                            let s = start as usize;
                            let mut e = stop as usize;
                            if s > e {
                                e = s;
                            }
                            let changed = crate::object::list_mutation::replace_range(
                                _py, ptr, s, e, &new_items,
                            );
                            for item in new_items {
                                dec_ref_bits(_py, item);
                            }
                            if !changed {
                                return MoltObject::none().bits();
                            }
                            return obj_bits;
                        }
                        let indices = slice_positions(start, stop, step).collect::<Vec<_>>();
                        if indices.len() != new_items.len() {
                            let new_len = new_items.len();
                            let result = raise_exception::<_>(
                                _py,
                                BuiltinExc::ValueError,
                                &format!(
                                    "attempt to assign sequence of size {} to extended slice of size {}",
                                    new_len,
                                    indices.len()
                                ),
                            );
                            for item in new_items {
                                dec_ref_bits(_py, item);
                            }
                            return result;
                        }
                        let changed = crate::object::list_mutation::replace_indices(
                            _py, ptr, &indices, &new_items,
                        );
                        for item in new_items {
                            dec_ref_bits(_py, item);
                        }
                        if !changed {
                            return MoltObject::none().bits();
                        }
                        return obj_bits;
                    }
                    // `__index__`-only key coercion (see `molt_index`): assigning
                    // through a float key (`L[2.0] = x`) raises TypeError.
                    let Some(idx) = sequence_index_i64(_py, key_bits, "list") else {
                        return MoltObject::none().bits();
                    };
                    if debug_store_index_enabled() {
                        let val_obj = obj_from_bits(val_bits);
                        eprintln!(
                            "molt_store_index list obj=0x{:x} idx={} val_type={} val_bits=0x{:x}",
                            obj_bits,
                            idx,
                            type_name(_py, val_obj),
                            val_bits
                        );
                    }
                    let len = list_len(ptr) as i64;
                    let mut i = idx;
                    if i < 0 {
                        i += len;
                    }
                    if i < 0 || i >= len {
                        return raise_exception::<_>(
                            _py,
                            BuiltinExc::IndexError,
                            "list assignment index out of range",
                        );
                    }
                    let index = i as usize;
                    if !crate::object::list_mutation::replace_indices(
                        _py,
                        ptr,
                        std::slice::from_ref(&index),
                        std::slice::from_ref(&val_bits),
                    ) {
                        return MoltObject::none().bits();
                    }
                    return obj_bits;
                }
                if type_id == TYPE_ID_TUPLE {
                    // CPython: `t[i] = x` / `t[i:j] = ...` raise TypeError via the
                    // missing sq_ass_item slot. Previously a silent no-op (data
                    // unmodified, no error) — a divergence. Version-stable
                    // message across 3.12/3.13/3.14 for both index and slice.
                    return raise_exception::<_>(
                        _py,
                        BuiltinExc::TypeError,
                        "'tuple' object does not support item assignment",
                    );
                }
                if type_id == TYPE_ID_RANGE {
                    return raise_exception::<_>(
                        _py,
                        BuiltinExc::TypeError,
                        "'range' object does not support item assignment",
                    );
                }
                // Immutable / non-subscript-assignable builtins: `s[i] = x`,
                // `s[i:j] = ...`. CPython raises TypeError via the missing
                // sq_ass_item / mp_ass_subscript slot. Previously these fell all
                // the way through to the silent `none` no-op below (data
                // unmodified, no error) — a P0 silent-miscompile (e.g. #52:
                // `s = "hello"; s[0] = "H"` succeeded). The message is
                // `'<type>' object does not support item assignment` for every
                // such type and is version-stable across 3.12/3.13/3.14 for both
                // the index and slice forms.
                let immutable_assign_type_name = match type_id {
                    TYPE_ID_STRING => Some("str"),
                    TYPE_ID_BYTES => Some("bytes"),
                    TYPE_ID_SET => Some("set"),
                    TYPE_ID_FROZENSET => Some("frozenset"),
                    _ => None,
                };
                if let Some(name) = immutable_assign_type_name {
                    return raise_exception::<_>(
                        _py,
                        BuiltinExc::TypeError,
                        &format!("'{}' object does not support item assignment", name),
                    );
                }
                if type_id == TYPE_ID_BYTEARRAY {
                    if let Some(slice_ptr) = key.as_ptr()
                        && object_type_id(slice_ptr) == TYPE_ID_SLICE
                    {
                        let start_obj = obj_from_bits(slice_start_bits(slice_ptr));
                        let stop_obj = obj_from_bits(slice_stop_bits(slice_ptr));
                        let step_obj = obj_from_bits(slice_step_bits(slice_ptr));
                        let slice = match crate::object::ops_sys::DecodedSlice::decode(
                            _py, start_obj, stop_obj, step_obj,
                        ) {
                            Ok(vals) => vals,
                            Err(err) => return slice_error(_py, err),
                        };
                        let src_bytes = match collect_bytearray_assign_bytes(_py, val_bits) {
                            Some(bytes) => bytes,
                            None => return MoltObject::none().bits(),
                        };
                        // CPython recurses after materializing non-bytearray
                        // inputs (and self-assignment); slice coercions run a
                        // second time in that case, after RHS callbacks.
                        let source_is_distinct_bytearray =
                            obj_from_bits(val_bits).as_ptr().is_some_and(|source| {
                                source != ptr && object_type_id(source) == TYPE_ID_BYTEARRAY
                            });
                        let slice = if source_is_distinct_bytearray {
                            slice
                        } else {
                            match crate::object::ops_sys::DecodedSlice::decode(
                                _py, start_obj, stop_obj, step_obj,
                            ) {
                                Ok(slice) => slice,
                                Err(err) => return slice_error(_py, err),
                            }
                        };
                        let len = bytearray_len(ptr);
                        let (start, stop, step) = slice.adjust(len as isize);
                        if step == 1 {
                            let s = start as usize;
                            let mut e = stop as usize;
                            if s > e {
                                e = s;
                            }
                            let Some(new_len) = (len - (e - s)).checked_add(src_bytes.len()) else {
                                return raise_exception::<_>(
                                    _py,
                                    BuiltinExc::MemoryError,
                                    "bytearray allocation failed",
                                );
                            };
                            if crate::object::buffer_exports::bytearray_mutate(
                                _py,
                                ptr,
                                new_len,
                                |elems| {
                                    elems.replace_range(s..e, &src_bytes);
                                },
                            )
                            .is_none()
                            {
                                return MoltObject::none().bits();
                            }
                            return obj_bits;
                        }
                        let indices = slice_positions(start, stop, step).collect::<Vec<_>>();
                        if src_bytes.is_empty() {
                            if !crate::object::buffer_exports::bytearray_remove_indices(
                                _py, ptr, &indices,
                            ) {
                                return MoltObject::none().bits();
                            }
                            return obj_bits;
                        }
                        if indices.len() != src_bytes.len() {
                            return raise_exception::<_>(
                                _py,
                                BuiltinExc::ValueError,
                                &format!(
                                    "attempt to assign bytes of size {} to extended slice of size {}",
                                    src_bytes.len(),
                                    indices.len()
                                ),
                            );
                        }
                        crate::object::buffer_exports::bytearray_mutate(_py, ptr, len, |elems| {
                            for (idx, byte) in indices.iter().zip(src_bytes.iter()) {
                                elems[*idx] = *byte;
                            }
                        });
                        return obj_bits;
                    }
                    // `__index__`-only key coercion (see `molt_index`): a float
                    // key raises TypeError, it is not truncated.
                    let Some(idx) = sequence_index_i64(_py, key_bits, "bytearray") else {
                        return MoltObject::none().bits();
                    };
                    let Some(byte) = bytes_item_to_u8(_py, val_bits, BytesCtorKind::Bytearray)
                    else {
                        return MoltObject::none().bits();
                    };
                    let len = bytes_len(ptr) as i64;
                    let mut i = idx;
                    if i < 0 {
                        i += len;
                    }
                    if i < 0 || i >= len {
                        return raise_exception::<_>(
                            _py,
                            BuiltinExc::IndexError,
                            "bytearray index out of range",
                        );
                    }
                    let elems = bytearray_bytes_mut(ptr);
                    elems[i as usize] = byte;
                    return obj_bits;
                }
                if type_id == TYPE_ID_MEMORYVIEW {
                    if memoryview_released(ptr) {
                        return raise_released_memoryview(_py);
                    }
                    let Some(format) = memoryview_adjust_format(_py, ptr) else {
                        return MoltObject::none().bits();
                    };
                    if memoryview_readonly(ptr) {
                        return raise_exception::<_>(
                            _py,
                            BuiltinExc::TypeError,
                            "cannot modify read-only memory",
                        );
                    }
                    if memoryview_data(ptr).is_null() {
                        return raise_exception::<_>(
                            _py,
                            BuiltinExc::BufferError,
                            "invalid memoryview storage",
                        );
                    }
                    let shape = memoryview_shape(ptr).unwrap_or(&[]);
                    let strides = memoryview_strides(ptr).unwrap_or(&[]);
                    let ndim = shape.len();
                    if ndim == 0 {
                        if key
                            .as_ptr()
                            .is_some_and(|key| object_type_id(key) == TYPE_ID_ELLIPSIS)
                        {
                            if memoryview_write_item_at(_py, ptr, 0, &format, val_bits).is_none() {
                                return MoltObject::none().bits();
                            }
                            return obj_bits;
                        }
                        if let Some(tup_ptr) = key.as_ptr()
                            && object_type_id(tup_ptr) == TYPE_ID_TUPLE
                            && crate::object::seq_access::with_immutable_tuple_slice(
                                tup_ptr,
                                |elems| elems.is_empty(),
                            )
                            .unwrap_or(false)
                        {
                            let ok = memoryview_write_item_at(_py, ptr, 0, &format, val_bits);
                            if ok.is_none() {
                                return MoltObject::none().bits();
                            }
                            return obj_bits;
                        }
                        return raise_exception::<_>(
                            _py,
                            BuiltinExc::TypeError,
                            "invalid indexing of 0-dim memory",
                        );
                    }
                    if let Some(tup_ptr) = key.as_ptr()
                        && object_type_id(tup_ptr) == TYPE_ID_TUPLE
                    {
                        let Some(elems) = crate::object::seq_access::snapshot(
                            _py,
                            tup_ptr,
                            "memoryview assignment index tuple snapshot allocation failed",
                        ) else {
                            return MoltObject::none().bits();
                        };
                        let mut has_slice = false;
                        let mut all_slice = true;
                        for &elem_bits in elems.iter() {
                            let elem_obj = obj_from_bits(elem_bits);
                            if let Some(elem_ptr) = elem_obj.as_ptr() {
                                if object_type_id(elem_ptr) == TYPE_ID_SLICE {
                                    has_slice = true;
                                } else {
                                    all_slice = false;
                                }
                            } else {
                                all_slice = false;
                            }
                        }
                        if has_slice {
                            if all_slice {
                                return CompatibilityError::MemoryviewSlice {
                                    rank: ndim,
                                    slices: elems.len(),
                                    tuple: true,
                                    assignment: true,
                                }
                                .raise(_py);
                            }
                            return raise_exception::<_>(
                                _py,
                                BuiltinExc::TypeError,
                                "memoryview: invalid slice key",
                            );
                        }
                        if !match elems.iter().try_fold(true, |valid, &key| {
                            if valid {
                                memoryview_is_index_key(_py, key)
                            } else {
                                Ok(false)
                            }
                        }) {
                            Ok(valid) => valid,
                            Err(()) => return MoltObject::none().bits(),
                        } {
                            return raise_exception::<_>(
                                _py,
                                BuiltinExc::TypeError,
                                "memoryview: invalid slice key",
                            );
                        }
                        if elems.len() < ndim {
                            return CompatibilityError::MemoryviewSubView {
                                rank: ndim,
                                indices: elems.len(),
                                tuple: true,
                                assignment: true,
                            }
                            .raise(_py);
                        }
                        if elems.len() > ndim {
                            let msg = format!(
                                "cannot index {}-dimension view with {}-element tuple",
                                ndim,
                                elems.len()
                            );
                            return raise_exception::<_>(_py, BuiltinExc::TypeError, &msg);
                        }
                        if shape.len() != strides.len() {
                            return raise_exception::<_>(
                                _py,
                                BuiltinExc::BufferError,
                                "invalid memoryview strides",
                            );
                        }
                        let mut indices = Vec::with_capacity(elems.len());
                        for (dim, &elem_bits) in elems.iter().enumerate() {
                            let Some(idx) = sequence_index_i64_with_type_error(
                                _py,
                                elem_bits,
                                "memoryview: invalid slice key",
                            ) else {
                                return MoltObject::none().bits();
                            };
                            let mut i = idx;
                            let dim_len = shape[dim];
                            let dim_len_i64 = dim_len as i64;
                            if i < 0 {
                                i += dim_len_i64;
                            }
                            if i < 0 || i >= dim_len_i64 {
                                let msg = format!("index out of bounds on dimension {}", dim + 1);
                                return raise_exception::<_>(_py, BuiltinExc::IndexError, &msg);
                            }
                            indices.push(i as isize);
                        }
                        let Some(pos) = memoryview_strided_offset(&indices, strides) else {
                            return raise_exception::<_>(
                                _py,
                                BuiltinExc::BufferError,
                                "invalid memoryview index offset",
                            );
                        };
                        let ok = memoryview_write_item_at(_py, ptr, pos, &format, val_bits);
                        if ok.is_none() {
                            return MoltObject::none().bits();
                        }
                        return obj_bits;
                    }
                    if let Some(slice_ptr) = key.as_ptr()
                        && object_type_id(slice_ptr) == TYPE_ID_SLICE
                    {
                        if ndim != 1 {
                            return CompatibilityError::MemoryviewSlice {
                                rank: ndim,
                                slices: 1,
                                tuple: false,
                                assignment: true,
                            }
                            .raise(_py);
                        }
                        if memoryview_assign_slice(
                            _py,
                            ptr,
                            slice_start_bits(slice_ptr),
                            slice_stop_bits(slice_ptr),
                            slice_step_bits(slice_ptr),
                            val_bits,
                            &format,
                        )
                        .is_none()
                        {
                            return MoltObject::none().bits();
                        }
                        return obj_bits;
                    }
                    if !match memoryview_is_index_key(_py, key_bits) {
                        Ok(valid) => valid,
                        Err(()) => return MoltObject::none().bits(),
                    } {
                        return raise_exception::<_>(
                            _py,
                            BuiltinExc::TypeError,
                            "memoryview: invalid slice key",
                        );
                    }
                    if ndim != 1 {
                        return CompatibilityError::MemoryviewSubView {
                            rank: ndim,
                            indices: 1,
                            tuple: false,
                            assignment: true,
                        }
                        .raise(_py);
                    }
                    let Some(idx) = sequence_index_i64_with_type_error(
                        _py,
                        key_bits,
                        "memoryview: invalid slice key",
                    ) else {
                        return MoltObject::none().bits();
                    };
                    let len = shape[0] as i64;
                    let mut i = idx;
                    if i < 0 {
                        i += len;
                    }
                    if i < 0 || i >= len {
                        return raise_exception::<_>(
                            _py,
                            BuiltinExc::IndexError,
                            "index out of bounds on dimension 1",
                        );
                    }
                    let Some(pos) = memoryview_linear_offset(i as usize, strides[0]) else {
                        return raise_exception::<_>(
                            _py,
                            BuiltinExc::BufferError,
                            "invalid memoryview index offset",
                        );
                    };
                    let ok = memoryview_write_item_at(_py, ptr, pos, &format, val_bits);
                    if ok.is_none() {
                        return MoltObject::none().bits();
                    }
                    return obj_bits;
                }
                if let Some(dict_bits) = match dict_backing_bits(_py, obj_bits) {
                    Ok(storage) => storage,
                    Err(()) => return MoltObject::none().bits(),
                } {
                    let Some(dict_ptr) = obj_from_bits(dict_bits).as_ptr() else {
                        return MoltObject::none().bits();
                    };
                    if !dict_set_in_place(_py, dict_ptr, key_bits, val_bits) {
                        return MoltObject::none().bits();
                    }
                    return obj_bits;
                }
            }
        }
        unsupported_item_mutation(_py, obj_bits, false)
    })
}

pub(crate) fn molt_del_index_attached_body(
    _py: &crate::PyToken<'_>,
    obj_bits: u64,
    key_bits: u64,
) -> u64 {
    del_index_impl(obj_bits, key_bits, false)
}

pub(crate) fn molt_delitem_builtin_attached_body(
    _py: &crate::PyToken<'_>,
    obj_bits: u64,
    key_bits: u64,
) -> u64 {
    del_index_impl(obj_bits, key_bits, true)
}

pub(crate) fn molt_delitem_builtin_method_attached_body(
    _py: &crate::PyToken<'_>,
    obj_bits: u64,
    key_bits: u64,
) -> u64 {
    let _ = molt_delitem_builtin_attached_body(_py, obj_bits, key_bits);
    MoltObject::none().bits()
}

fn del_index_impl(obj_bits: u64, key_bits: u64, builtin_only: bool) -> u64 {
    crate::with_gil_entry_nopanic!(_py, {
        let obj = obj_from_bits(obj_bits);
        let key = obj_from_bits(key_bits);
        if let Some(ptr) = obj.as_ptr() {
            unsafe {
                if !builtin_only
                    && (object_type_id(ptr) == crate::TYPE_ID_FOREIGN
                        || !crate::object::iterable::builtin_receiver(_py, ptr))
                {
                    if let Some(method) = match crate::builtins::attr::lookup_special_method(
                        _py,
                        obj_bits,
                        crate::NameId::DunderDelitem,
                    )
                    .into_result()
                    {
                        Ok(value) => value,
                        Err(()) => return MoltObject::none().bits(),
                    } {
                        let result = call_callable1(_py, method, key_bits);
                        dec_ref_bits(_py, method);
                        dec_ref_bits(_py, result);
                        return if exception_pending(_py) {
                            MoltObject::none().bits()
                        } else {
                            obj_bits
                        };
                    }
                    return unsupported_item_mutation(_py, obj_bits, true);
                }
                if object_type_id(ptr) == TYPE_ID_LIST_BOOL
                    || object_type_id(ptr) == TYPE_ID_LIST_INT
                {
                    crate::object::ops_list::promote_specialized_list_to_list(_py, ptr);
                }
                let type_id = object_type_id(ptr);
                // CPython: `del t[i]` / `del t[i:j]` raise TypeError for every
                // immutable / non-subscript-deletable builtin. Previously these
                // fell through to the silent `none` no-op below (no error) — the
                // deletion twin of the #52 store-index silent-miscompile. Wording
                // asymmetry CPython applies uniformly, version-stable on
                // 3.12/3.13/3.14: index deletion (sq_ass_item slot) says
                // "doesn't support item deletion"; slice deletion (the
                // subscript-del path) says "does not support item deletion".
                let immutable_del_type_name = match type_id {
                    TYPE_ID_TUPLE => Some("tuple"),
                    TYPE_ID_RANGE => Some("range"),
                    TYPE_ID_STRING => Some("str"),
                    TYPE_ID_BYTES => Some("bytes"),
                    TYPE_ID_SET => Some("set"),
                    TYPE_ID_FROZENSET => Some("frozenset"),
                    _ => None,
                };
                if let Some(type_name) = immutable_del_type_name {
                    let is_slice = key
                        .as_ptr()
                        .is_some_and(|p| object_type_id(p) == TYPE_ID_SLICE);
                    let msg = if is_slice {
                        format!("'{type_name}' object does not support item deletion")
                    } else {
                        format!("'{type_name}' object doesn't support item deletion")
                    };
                    return raise_exception::<_>(_py, BuiltinExc::TypeError, &msg);
                }
                if type_id == TYPE_ID_LIST {
                    if let Some(slice_ptr) = key.as_ptr()
                        && object_type_id(slice_ptr) == TYPE_ID_SLICE
                    {
                        let slice = match crate::object::ops_sys::DecodedSlice::decode(
                            _py,
                            obj_from_bits(slice_start_bits(slice_ptr)),
                            obj_from_bits(slice_stop_bits(slice_ptr)),
                            obj_from_bits(slice_step_bits(slice_ptr)),
                        ) {
                            Ok(slice) => slice,
                            Err(err) => return slice_error(_py, err),
                        };
                        let (start, stop, step) = slice.adjust(list_len(ptr) as isize);
                        if step == 1 {
                            let s = start as usize;
                            let mut e = stop as usize;
                            if s > e {
                                e = s;
                            }
                            if !crate::object::list_mutation::replace_range(_py, ptr, s, e, &[]) {
                                return MoltObject::none().bits();
                            }
                            return obj_bits;
                        }
                        let mut indices = slice_positions(start, stop, step).collect::<Vec<_>>();
                        if step < 0 {
                            indices.reverse();
                        }
                        if !crate::object::list_mutation::remove_indices(_py, ptr, &indices) {
                            return MoltObject::none().bits();
                        }
                        return obj_bits;
                    }
                    // `__index__`-only key coercion (see `molt_index`): deleting
                    // through a float key (`del L[2.0]`) raises TypeError.
                    let Some(idx) = sequence_index_i64(_py, key_bits, "list") else {
                        return MoltObject::none().bits();
                    };
                    let len = list_len(ptr) as i64;
                    let mut i = idx;
                    if i < 0 {
                        i += len;
                    }
                    if i < 0 || i >= len {
                        return raise_exception::<_>(
                            _py,
                            BuiltinExc::IndexError,
                            "list assignment index out of range",
                        );
                    }
                    let index = i as usize;
                    if !crate::object::list_mutation::replace_range(_py, ptr, index, index + 1, &[])
                    {
                        return MoltObject::none().bits();
                    }
                    return obj_bits;
                }
                if type_id == TYPE_ID_BYTEARRAY {
                    if let Some(slice_ptr) = key.as_ptr()
                        && object_type_id(slice_ptr) == TYPE_ID_SLICE
                    {
                        let start_obj = obj_from_bits(slice_start_bits(slice_ptr));
                        let stop_obj = obj_from_bits(slice_stop_bits(slice_ptr));
                        let step_obj = obj_from_bits(slice_step_bits(slice_ptr));
                        let slice = match crate::object::ops_sys::DecodedSlice::decode(
                            _py, start_obj, stop_obj, step_obj,
                        ) {
                            Ok(vals) => vals,
                            Err(err) => return slice_error(_py, err),
                        };
                        let len = bytearray_len(ptr);
                        let (start, stop, step) = slice.adjust(len as isize);
                        if step == 1 {
                            let s = start as usize;
                            let mut e = stop as usize;
                            if s > e {
                                e = s;
                            }
                            if crate::object::buffer_exports::bytearray_mutate(
                                _py,
                                ptr,
                                len - (e - s),
                                |elems| {
                                    elems.replace_range(s..e, &[]);
                                },
                            )
                            .is_none()
                            {
                                return MoltObject::none().bits();
                            }
                            return obj_bits;
                        }
                        let indices = slice_positions(start, stop, step).collect::<Vec<_>>();
                        if !crate::object::buffer_exports::bytearray_remove_indices(
                            _py, ptr, &indices,
                        ) {
                            return MoltObject::none().bits();
                        }
                        return obj_bits;
                    }
                    // `__index__`-only key coercion (see `molt_index`): a float
                    // key raises TypeError, it is not truncated.
                    let Some(idx) = sequence_index_i64(_py, key_bits, "bytearray") else {
                        return MoltObject::none().bits();
                    };
                    let len = bytes_len(ptr) as i64;
                    let mut i = idx;
                    if i < 0 {
                        i += len;
                    }
                    if i < 0 || i >= len {
                        return raise_exception::<_>(
                            _py,
                            BuiltinExc::IndexError,
                            "bytearray index out of range",
                        );
                    }
                    if crate::object::buffer_exports::bytearray_mutate(
                        _py,
                        ptr,
                        len as usize - 1,
                        |elems| elems.remove(i as usize),
                    )
                    .is_none()
                    {
                        return MoltObject::none().bits();
                    }
                    return obj_bits;
                }
                if type_id == TYPE_ID_MEMORYVIEW {
                    if memoryview_released(ptr) {
                        return raise_released_memoryview(_py);
                    }
                    if memoryview_readonly(ptr) {
                        return raise_exception::<_>(
                            _py,
                            BuiltinExc::TypeError,
                            "cannot modify read-only memory",
                        );
                    }
                    return raise_exception::<_>(
                        _py,
                        BuiltinExc::TypeError,
                        "cannot delete memory",
                    );
                }
                if let Some(dict_bits) = match dict_backing_bits(_py, obj_bits) {
                    Ok(storage) => storage,
                    Err(()) => return MoltObject::none().bits(),
                } {
                    let Some(dict_ptr) = obj_from_bits(dict_bits).as_ptr() else {
                        return MoltObject::none().bits();
                    };
                    let removed = match dict_del_in_place(_py, dict_ptr, key_bits) {
                        Ok(value) => value,
                        Err(()) => return MoltObject::none().bits(),
                    };
                    if removed {
                        return obj_bits;
                    }
                    return raise_key_error_with_key(_py, key_bits);
                }
            }
        }
        unsupported_item_mutation(_py, obj_bits, true)
    })
}

fn unsupported_item_mutation(py: &PyToken<'_>, object: u64, delete: bool) -> u64 {
    if exception_pending(py) {
        return MoltObject::none().bits();
    }
    let operation = if delete { "deletion" } else { "assignment" };
    raise_exception::<_>(
        py,
        BuiltinExc::TypeError,
        &format!(
            "'{}' object does not support item {operation}",
            type_name(py, obj_from_bits(object))
        ),
    )
}

pub(crate) fn molt_getitem_method_attached_body(
    _py: &crate::PyToken<'_>,
    obj_bits: u64,
    key_bits: u64,
) -> u64 {
    molt_index_attached_body(_py, obj_bits, key_bits)
}

/// Same as `molt_getitem_method` but the caller guarantees the index is
/// non-negative and within bounds (proven by the BCE pass).  Currently
/// delegates to `molt_index` which already has type-dispatch fast paths;
/// a future refinement can skip the bounds-check branch entirely for
/// list types once the hot-path is profiled.
pub(crate) fn molt_getitem_unchecked_attached_body(
    _py: &crate::PyToken<'_>,
    obj_bits: u64,
    key_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        molt_index_attached_body(_py, obj_bits, key_bits)
    })
}

pub(crate) fn molt_setitem_method_attached_body(
    _py: &crate::PyToken<'_>,
    obj_bits: u64,
    key_bits: u64,
    val_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let _ = molt_store_index_attached_body(_py, obj_bits, key_bits, val_bits);
        MoltObject::none().bits()
    })
}

pub(crate) fn molt_delitem_method_attached_body(
    _py: &crate::PyToken<'_>,
    obj_bits: u64,
    key_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let _ = molt_del_index_attached_body(_py, obj_bits, key_bits);
        MoltObject::none().bits()
    })
}

pub(crate) fn molt_contains_attached_body(
    _py: &crate::PyToken<'_>,
    container_bits: u64,
    item_bits: u64,
) -> u64 {
    contains_impl(container_bits, item_bits, false)
}

pub(crate) fn molt_contains_builtin_attached_body(
    _py: &crate::PyToken<'_>,
    container_bits: u64,
    item_bits: u64,
) -> u64 {
    contains_impl(container_bits, item_bits, true)
}

/// Builtin sequence membership reads one owned item at a time. A callback can
/// resize or promote a compact list, so reload its representation on each step.
unsafe fn sequence_contains_builtin(py: &PyToken<'_>, ptr: *mut u8, needle: u64) -> u64 {
    let item = obj_from_bits(needle);
    let inline_integer = item.as_int().or_else(|| item.as_bool().map(i64::from));
    if let Some(needle) = inline_integer {
        match unsafe { object_type_id(ptr) } {
            TYPE_ID_LIST_INT => {
                let found =
                    unsafe { crate::object::layout::list_int_vec_ref(ptr) }.contains(&needle);
                return MoltObject::from_bool(found).bits();
            }
            TYPE_ID_LIST_BOOL => {
                let found = unsafe { crate::object::layout::list_bool_vec_ref(ptr) }
                    .iter()
                    .any(|&value| i64::from(value != 0) == needle);
                return MoltObject::from_bool(found).bits();
            }
            _ => {}
        }
    }
    let mut index = 0;
    loop {
        let value = match unsafe { object_type_id(ptr) } {
            TYPE_ID_LIST | TYPE_ID_TUPLE => {
                let Some(item) = (unsafe { crate::object::seq_access::pin_item(py, ptr, index) })
                else {
                    return MoltObject::from_bool(false).bits();
                };
                item.into_bits()
            }
            TYPE_ID_LIST_INT => {
                let raw = unsafe { crate::object::layout::list_int_vec_ref(ptr) }
                    .as_slice()
                    .get(index)
                    .copied();
                let Some(raw) = raw else {
                    return MoltObject::from_bool(false).bits();
                };
                int_bits_from_i64(py, raw)
            }
            TYPE_ID_LIST_BOOL => {
                let raw = unsafe { crate::object::layout::list_bool_vec_ref(ptr) }
                    .as_slice()
                    .get(index)
                    .copied();
                let Some(raw) = raw else {
                    return MoltObject::from_bool(false).bits();
                };
                MoltObject::from_bool(raw != 0).bits()
            }
            _ => {
                return raise_exception::<_>(
                    py,
                    BuiltinExc::SystemError,
                    "invalid sequence membership storage",
                );
            }
        };
        if exception_pending(py) {
            dec_ref_bits(py, value);
            return MoltObject::none().bits();
        }
        let outcome =
            crate::object::ops_compare::compare_object_eq_bool(py, obj_from_bits(value), item);
        dec_ref_bits(py, value);
        match outcome {
            crate::object::ops_compare::CompareBoolOutcome::True => {
                return MoltObject::from_bool(true).bits();
            }
            crate::object::ops_compare::CompareBoolOutcome::Error => {
                return MoltObject::none().bits();
            }
            crate::object::ops_compare::CompareBoolOutcome::False
            | crate::object::ops_compare::CompareBoolOutcome::NotComparable => {}
        }
        index += 1;
    }
}
fn iterable_contains(_py: &PyToken<'_>, container_bits: u64, item_bits: u64) -> u64 {
    let item = obj_from_bits(item_bits);
    // OwnedIterator already owns __iter__/__getitem__ fallback,
    // item custody, exhaustion and errors. Membership adds only
    // identity-or-rich-equality and releases each owned item.
    let Some(mut iter) = crate::object::iterable::OwnedIterator::new(_py, container_bits) else {
        return MoltObject::none().bits();
    };
    loop {
        let value = match iter.next() {
            Ok(Some(value)) => value,
            Ok(None) => return MoltObject::from_bool(false).bits(),
            Err(molt_runtime_core::ErrorIndicatorSet) => return MoltObject::none().bits(),
        };
        let outcome =
            crate::object::ops_compare::compare_object_eq_bool(_py, obj_from_bits(value), item);
        dec_ref_bits(_py, value);
        match outcome {
            crate::object::ops_compare::CompareBoolOutcome::True => {
                return MoltObject::from_bool(true).bits();
            }
            crate::object::ops_compare::CompareBoolOutcome::Error => {
                return MoltObject::none().bits();
            }
            crate::object::ops_compare::CompareBoolOutcome::False
            | crate::object::ops_compare::CompareBoolOutcome::NotComparable => {}
        }
    }
}

fn contains_impl(container_bits: u64, item_bits: u64, builtin_only: bool) -> u64 {
    crate::with_gil_entry_nopanic!(_py, {
        let container = obj_from_bits(container_bits);
        let item = obj_from_bits(item_bits);
        if let Some(ptr) = container.as_ptr() {
            unsafe {
                if builtin_only
                    && crate::object::tuple_storage::native_tuple(container_bits).is_some()
                {
                    let tuple =
                        crate::object::tuple_storage::TupleStorage::from_bits(_py, container_bits)
                            .unwrap();
                    return tuple.contains(item_bits);
                }
                if !builtin_only
                    && (object_type_id(ptr) == crate::TYPE_ID_FOREIGN
                        || !crate::object::iterable::builtin_receiver(_py, ptr))
                    && let Some(method) = match crate::builtins::attr::lookup_special_method(
                        _py,
                        container_bits,
                        crate::NameId::DunderContains,
                    )
                    .into_result()
                    {
                        Ok(value) => value,
                        Err(()) => return MoltObject::none().bits(),
                    }
                {
                    let result = call_callable1(_py, method, item_bits);
                    dec_ref_bits(_py, method);
                    if exception_pending(_py) {
                        dec_ref_bits(_py, result);
                        return MoltObject::none().bits();
                    }
                    let truth = is_truthy(_py, obj_from_bits(result));
                    dec_ref_bits(_py, result);
                    return if exception_pending(_py) {
                        MoltObject::none().bits()
                    } else {
                        MoltObject::from_bool(truth).bits()
                    };
                }
                let type_id = object_type_id(ptr);
                if let Some(dict_bits) = match dict_backing_bits(_py, container_bits) {
                    Ok(storage) => storage,
                    Err(()) => return MoltObject::none().bits(),
                } {
                    let Some(dict_ptr) = obj_from_bits(dict_bits).as_ptr() else {
                        return MoltObject::none().bits();
                    };
                    let found = match dict_find_entry(_py, dict_ptr, item_bits) {
                        Ok(value) => value,
                        Err(()) => return MoltObject::none().bits(),
                    };
                    return MoltObject::from_bool(found.is_some()).bits();
                }
                match type_id {
                    TYPE_ID_LIST | TYPE_ID_LIST_INT | TYPE_ID_LIST_BOOL | TYPE_ID_TUPLE => {
                        return sequence_contains_builtin(_py, ptr, item_bits);
                    }
                    TYPE_ID_DICT_KEYS_VIEW | TYPE_ID_DICT_ITEMS_VIEW => {
                        use crate::object::ops_compare::builtin_families::BuiltinComparison;
                        let family = if type_id == TYPE_ID_DICT_KEYS_VIEW {
                            BuiltinComparison::DictKeys
                        } else {
                            BuiltinComparison::DictItems
                        };
                        return family.invoke_contains(_py, container_bits, item_bits);
                    }
                    TYPE_ID_SET | TYPE_ID_FROZENSET => {
                        return crate::object::ops_set::set_contains(
                            _py,
                            container_bits,
                            item_bits,
                            crate::object::ops_set::SetContainsPolicy::Python,
                        )
                        .map(|found| MoltObject::from_bool(found).bits())
                        .unwrap_or_else(|()| MoltObject::none().bits());
                    }
                    TYPE_ID_STRING => {
                        let Some(item_ptr) = item.as_ptr() else {
                            return raise_exception::<_>(
                                _py,
                                BuiltinExc::TypeError,
                                &format!(
                                    "'in <string>' requires string as left operand, not {}",
                                    type_name(_py, item)
                                ),
                            );
                        };
                        if object_type_id(item_ptr) != TYPE_ID_STRING {
                            return raise_exception::<_>(
                                _py,
                                BuiltinExc::TypeError,
                                &format!(
                                    "'in <string>' requires string as left operand, not {}",
                                    type_name(_py, item)
                                ),
                            );
                        }
                        let hay_len = string_len(ptr);
                        let needle_len = string_len(item_ptr);
                        let hay_bytes = std::slice::from_raw_parts(string_bytes(ptr), hay_len);
                        let needle_bytes =
                            std::slice::from_raw_parts(string_bytes(item_ptr), needle_len);
                        if needle_bytes.is_empty() {
                            return MoltObject::from_bool(true).bits();
                        }
                        let idx = bytes_find_impl(hay_bytes, needle_bytes);
                        return MoltObject::from_bool(idx >= 0).bits();
                    }
                    TYPE_ID_BYTES | TYPE_ID_BYTEARRAY => {
                        return crate::object::ops_bytes::bytes_contains_builtin(
                            _py,
                            container_bits,
                            item_bits,
                        );
                    }
                    TYPE_ID_RANGE => {
                        if let Some(candidate) = range_lookup_candidate(_py, item_bits) {
                            let Some((start, stop, step)) = range_components_bigint(ptr) else {
                                return MoltObject::none().bits();
                            };
                            return MoltObject::from_bool(
                                range_index_for_candidate(&start, &stop, &step, &candidate)
                                    .is_some(),
                            )
                            .bits();
                        }
                        return iterable_contains(_py, container_bits, item_bits);
                    }
                    _ => {}
                }
                if let Some(call_bits) = match crate::builtins::attr::lookup_special_method(
                    _py,
                    container_bits,
                    crate::NameId::DunderContains,
                )
                .into_result()
                {
                    Ok(value) => value,
                    Err(()) => return MoltObject::none().bits(),
                } {
                    let result = call_callable1(_py, call_bits, item_bits);
                    dec_ref_bits(_py, call_bits);
                    if exception_pending(_py) {
                        dec_ref_bits(_py, result);
                        return MoltObject::none().bits();
                    }
                    let truth = is_truthy(_py, obj_from_bits(result));
                    dec_ref_bits(_py, result);
                    return if exception_pending(_py) {
                        MoltObject::none().bits()
                    } else {
                        MoltObject::from_bool(truth).bits()
                    };
                }
                return iterable_contains(_py, container_bits, item_bits);
            }
        }
        raise_exception::<_>(
            _py,
            BuiltinExc::TypeError,
            &format!(
                "argument of type '{}' is not iterable",
                type_name(_py, container)
            ),
        )
    })
}

/// Specialized `in` for list containers (linear scan, no type dispatch).
pub(crate) fn molt_list_contains_attached_body(
    _py: &crate::PyToken<'_>,
    container_bits: u64,
    item_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let container = obj_from_bits(container_bits);
        if let Some(ptr) = container.as_ptr() {
            unsafe {
                if object_type_id(ptr) != TYPE_ID_LIST
                    || !crate::object::iterable::builtin_receiver(_py, ptr)
                {
                    return molt_contains_attached_body(_py, container_bits, item_bits);
                }
                return sequence_contains_builtin(_py, ptr, item_bits);
            }
        }
        molt_contains_attached_body(_py, container_bits, item_bits)
    })
}

/// Specialized `in` for str containers (substring search, no type dispatch).
pub(crate) fn molt_str_contains_attached_body(
    _py: &crate::PyToken<'_>,
    container_bits: u64,
    item_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let container = obj_from_bits(container_bits);
        let item = obj_from_bits(item_bits);
        if let Some(ptr) = container.as_ptr() {
            unsafe {
                let Some(item_ptr) = item.as_ptr() else {
                    return raise_exception::<_>(
                        _py,
                        BuiltinExc::TypeError,
                        &format!(
                            "'in <string>' requires string as left operand, not {}",
                            type_name(_py, item)
                        ),
                    );
                };
                if object_type_id(item_ptr) != TYPE_ID_STRING {
                    return raise_exception::<_>(
                        _py,
                        BuiltinExc::TypeError,
                        &format!(
                            "'in <string>' requires string as left operand, not {}",
                            type_name(_py, item)
                        ),
                    );
                }
                let hay_len = string_len(ptr);
                let needle_len = string_len(item_ptr);
                let hay_bytes = std::slice::from_raw_parts(string_bytes(ptr), hay_len);
                let needle_bytes = std::slice::from_raw_parts(string_bytes(item_ptr), needle_len);
                if needle_bytes.is_empty() {
                    return MoltObject::from_bool(true).bits();
                }
                let idx = bytes_find_impl(hay_bytes, needle_bytes);
                return MoltObject::from_bool(idx >= 0).bits();
            }
        }
        molt_contains_attached_body(_py, container_bits, item_bits)
    })
}

include!("../../attached_exports_generated/object/ops/subscript.rs");
