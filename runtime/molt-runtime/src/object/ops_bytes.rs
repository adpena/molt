//! Bytes and bytearray operations — extracted from ops.rs for tree-shaking.
//!
//! Each `pub extern "C" fn molt_bytes_*` / `molt_bytearray_*` is a separate
//! linker symbol so that `wasm-ld --gc-sections` can drop unused entries.

use crate::BuiltinExc;
use crate::TypeNameForm;
use crate::builtins::type_names::object_type_name;
use crate::object::buffer_exports::bytearray_mutate;
use crate::*;
use molt_obj_model::MoltObject;
use num_traits::{Signed, ToPrimitive};

mod sequence_methods;

pub use sequence_methods::*;

#[path = "ops_bytes_ascii.rs"]
mod ops_bytes_ascii;
pub(crate) use ops_bytes_ascii::bytes_ascii_space;
pub use {
    ops_bytes_ascii::molt_bytearray_capitalize, ops_bytes_ascii::molt_bytearray_center,
    ops_bytes_ascii::molt_bytearray_expandtabs, ops_bytes_ascii::molt_bytearray_isalnum,
    ops_bytes_ascii::molt_bytearray_isalpha, ops_bytes_ascii::molt_bytearray_isascii,
    ops_bytes_ascii::molt_bytearray_isdigit, ops_bytes_ascii::molt_bytearray_islower,
    ops_bytes_ascii::molt_bytearray_isspace, ops_bytes_ascii::molt_bytearray_istitle,
    ops_bytes_ascii::molt_bytearray_isupper, ops_bytes_ascii::molt_bytearray_ljust,
    ops_bytes_ascii::molt_bytearray_lower, ops_bytes_ascii::molt_bytearray_removeprefix,
    ops_bytes_ascii::molt_bytearray_removesuffix, ops_bytes_ascii::molt_bytearray_rjust,
    ops_bytes_ascii::molt_bytearray_swapcase, ops_bytes_ascii::molt_bytearray_title,
    ops_bytes_ascii::molt_bytearray_upper, ops_bytes_ascii::molt_bytearray_zfill,
    ops_bytes_ascii::molt_bytes_capitalize, ops_bytes_ascii::molt_bytes_center,
    ops_bytes_ascii::molt_bytes_expandtabs, ops_bytes_ascii::molt_bytes_isalnum,
    ops_bytes_ascii::molt_bytes_isalpha, ops_bytes_ascii::molt_bytes_isascii,
    ops_bytes_ascii::molt_bytes_isdigit, ops_bytes_ascii::molt_bytes_islower,
    ops_bytes_ascii::molt_bytes_isspace, ops_bytes_ascii::molt_bytes_istitle,
    ops_bytes_ascii::molt_bytes_isupper, ops_bytes_ascii::molt_bytes_ljust,
    ops_bytes_ascii::molt_bytes_lower, ops_bytes_ascii::molt_bytes_removeprefix,
    ops_bytes_ascii::molt_bytes_removesuffix, ops_bytes_ascii::molt_bytes_rjust,
    ops_bytes_ascii::molt_bytes_swapcase, ops_bytes_ascii::molt_bytes_title,
    ops_bytes_ascii::molt_bytes_upper, ops_bytes_ascii::molt_bytes_zfill,
};

use super::buffer_exports::ScopedBuffer;
use super::ops::codec_arguments;

/// Both byte-storage families use the same index-or-simple-buffer protocol.
/// Coercion and exporter callbacks finish before observing the haystack address.
pub(crate) fn bytes_contains_builtin(py: &PyToken<'_>, container: u64, needle: u64) -> u64 {
    use molt_cpython_abi::abi_types::PyBUF_SIMPLE;
    let has_index = crate::builtins::numbers::index_integral_payload_bits(needle).is_some()
        || match unsafe {
            crate::builtins::attr::has_special_method(py, needle, crate::NameId::DunderIndex)
        } {
            Ok(present) => present,
            Err(()) => return MoltObject::none().bits(),
        };
    let number = if has_index {
        crate::builtins::numbers::index_ssize_clamped_from_obj(
            py,
            needle,
            crate::builtins::numbers::not_an_integer(py, needle),
        )
    } else {
        None
    };
    if let Some(number) = number {
        if !(0..=255).contains(&number) {
            return raise_exception(py, BuiltinExc::ValueError, "byte must be in range(0, 256)");
        }
        let ptr = obj_from_bits(container).as_ptr().unwrap();
        let hay = unsafe { std::slice::from_raw_parts(bytes_data(ptr), bytes_len(ptr)) };
        return MoltObject::from_bool(memchr::memchr(number as u8, hay).is_some()).bits();
    }
    // CPython _Py_bytes_contains clears ANY failed index conversion before
    // requesting PyBUF_SIMPLE, including a raising user __index__ callback.
    if exception_pending(py) {
        clear_exception(py);
    }
    let supported = match crate::object::buffer_exports::supports_buffer(py, needle) {
        Ok(supported) => supported,
        Err(_) => return MoltObject::none().bits(),
    };
    if !supported {
        return raise_exception(
            py,
            BuiltinExc::TypeError,
            &format!(
                "a bytes-like object is required, not '{}'",
                object_type_name(py, TypeNameForm::TpName100, needle),
            ),
        );
    }
    unsafe {
        // Ordinary byte payloads need no lease: there are no remaining callbacks
        // before the search. Observe both addresses only after index coercion.
        if let Some(ptr) = obj_from_bits(needle).as_ptr()
            && crate::object::buffer_exports::is_exact_builtin_storage(py, needle)
            && matches!(object_type_id(ptr), TYPE_ID_BYTES | TYPE_ID_BYTEARRAY)
        {
            let needle = std::slice::from_raw_parts(bytes_data(ptr), bytes_len(ptr));
            let hay_ptr = obj_from_bits(container).as_ptr().unwrap();
            let hay = std::slice::from_raw_parts(bytes_data(hay_ptr), bytes_len(hay_ptr));
            return MoltObject::from_bool(bytes_find_impl(hay, needle) >= 0).bits();
        }
        let lease = match molt_runtime_capi::acquire_buffer(needle, PyBUF_SIMPLE) {
            Ok(lease) => lease,
            Err(_) => return MoltObject::none().bits(),
        };
        let view = &*lease.descriptor();
        let needle = if view.len == 0 {
            &[][..]
        } else {
            std::slice::from_raw_parts(view.buf.cast::<u8>(), view.len as usize)
        };
        let ptr = obj_from_bits(container).as_ptr().unwrap();
        let hay = std::slice::from_raw_parts(bytes_data(ptr), bytes_len(ptr));
        MoltObject::from_bool(bytes_find_impl(hay, needle) >= 0).bits()
    }
}

fn bytes_like_arg_or_type_error<'a, 'py, F>(
    py: &'a PyToken<'py>,
    ptr: *mut u8,
    make_type_error: F,
) -> Result<crate::object::buffer_exports::ScopedBuffer<'a, 'py>, u64>
where
    F: FnOnce() -> String,
{
    let source = MoltObject::from_ptr(ptr).bits();
    if !crate::object::buffer_exports::supports_buffer(py, source)
        .map_err(|error| error.raise(py, "invalid buffer preparation"))?
    {
        return Err(raise_exception(
            py,
            BuiltinExc::TypeError,
            &make_type_error(),
        ));
    }
    crate::object::buffer_exports::ScopedBuffer::simple(py, source)
        .map_err(|error| error.raise(py, "invalid contiguous buffer"))
}

pub(super) fn collect_bytearray_assign_bytes(_py: &PyToken<'_>, bits: u64) -> Option<Vec<u8>> {
    let obj = obj_from_bits(bits);
    if let Some(ptr) = obj.as_ptr() {
        unsafe {
            let type_id = object_type_id(ptr);
            if type_id == TYPE_ID_BYTEARRAY
                || (type_id == TYPE_ID_BYTES
                    && crate::object::buffer_exports::is_exact_builtin_storage(_py, bits))
            {
                return Some(bytes_like_slice_raw(ptr).unwrap_or(&[]).to_vec());
            }
            if type_id == TYPE_ID_MEMORYVIEW {
                if memoryview_released(ptr) {
                    let _ = raise_released_memoryview::<u64>(_py);
                    return None;
                }
                if let Some(slice) = memoryview_bytes_slice(ptr) {
                    return Some(slice.to_vec());
                }
                return memoryview_collect_bytes(ptr);
            }
        }
    }
    let text = obj
        .as_ptr()
        .is_some_and(|ptr| unsafe { object_type_id(ptr) == TYPE_ID_STRING });
    if text || crate::builtins::numbers::is_number(_py, bits)? {
        return raise_exception::<_>(
            _py,
            BuiltinExc::TypeError,
            "can assign only bytes, buffers, or iterables of ints in range(0, 256)",
        );
    }
    if crate::object::buffer_exports::supports_buffer(_py, bits).ok()? {
        return byte_buffer(_py, bits).map(|(bytes, _owner)| bytes);
    }
    let mut iter = bytes_constructor_iter(_py, bits, BytesCtorKind::Bytearray)?;
    bytes_collect_from_iter(_py, &mut iter, BytesCtorKind::Bytearray, 0)
}

/// The items of an `extend` source that exports no buffer.
fn collect_bytearray_extend_items(py: &PyToken<'_>, bits: u64) -> Option<Vec<u8>> {
    let mut iter = byte_iterator(py, bits, || {
        let name = object_type_name(py, TypeNameForm::TpName100, bits);
        format!("can't extend bytearray with {name}")
    })?;
    let items = bytes_collect_from_iter(py, &mut iter, BytesCtorKind::Bytearray, 0);
    let text = obj_from_bits(bits)
        .as_ptr()
        .is_some_and(|ptr| unsafe { object_type_id(ptr) == TYPE_ID_STRING });
    if items.is_none() && text && crate::object::ops_sys::runtime_target_at_least(py, 3, 13) {
        replace_type_error(py, || {
            "expected iterable of integers; got: 'str'".to_owned()
        });
    }
    items
}

pub(crate) fn molt_bytearray_extend_attached_body(
    _py: &crate::PyToken<'_>,
    bytearray_bits: u64,
    other_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let bytearray_obj = obj_from_bits(bytearray_bits);
        let Some(bytearray_ptr) = bytearray_obj.as_ptr() else {
            return raise_exception::<_>(
                _py,
                BuiltinExc::TypeError,
                "bytearray.extend expects bytearray",
            );
        };
        unsafe {
            if object_type_id(bytearray_ptr) != TYPE_ID_BYTEARRAY {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::TypeError,
                    "bytearray.extend expects bytearray",
                );
            }
        }
        // CPython's setslice keeps the source export until after destination
        // mutation. Self-extension first snapshots itself and takes no export.
        let supported = if other_bits == bytearray_bits {
            false
        } else {
            match crate::object::buffer_exports::supports_buffer(_py, other_bits) {
                Ok(supported) => supported,
                Err(_) => return MoltObject::none().bits(),
            }
        };
        let source = if supported {
            match crate::object::buffer_exports::ScopedBuffer::simple(_py, other_bits) {
                Ok(source) => Some(source),
                Err(crate::object::buffer_exports::BufferAccessError::Preparation) => {
                    return MoltObject::none().bits();
                }
                Err(_) => {
                    clear_exception(_py);
                    return raise_exception::<_>(
                        _py,
                        BuiltinExc::TypeError,
                        &format!(
                            "can't set bytearray slice from {}",
                            object_type_name(_py, TypeNameForm::TpName100, other_bits)
                        ),
                    );
                }
            }
        } else {
            None
        };
        let payload = if let Some(source) = source.as_ref() {
            source.as_slice().to_vec()
        } else if other_bits == bytearray_bits {
            unsafe { bytes_like_slice_raw(bytearray_ptr) }
                .unwrap_or(&[])
                .to_vec()
        } else {
            let Some(payload) = collect_bytearray_extend_items(_py, other_bits) else {
                return MoltObject::none().bits();
            };
            payload
        };
        unsafe {
            let Some(required_len) = bytearray_len(bytearray_ptr).checked_add(payload.len()) else {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::MemoryError,
                    "bytearray allocation failed",
                );
            };
            if bytearray_mutate(_py, bytearray_ptr, required_len, |vec| {
                vec.extend_from_slice(&payload)
            })
            .is_none()
            {
                return MoltObject::none().bits();
            }
        }
        MoltObject::none().bits()
    })
}

pub(crate) fn molt_bytearray_append_attached_body(
    _py: &crate::PyToken<'_>,
    bytearray_bits: u64,
    val_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let bytearray_obj = obj_from_bits(bytearray_bits);
        let Some(bytearray_ptr) = bytearray_obj.as_ptr() else {
            return raise_exception::<_>(
                _py,
                BuiltinExc::TypeError,
                "bytearray.append expects bytearray",
            );
        };
        unsafe {
            if object_type_id(bytearray_ptr) != TYPE_ID_BYTEARRAY {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::TypeError,
                    "bytearray.append expects bytearray",
                );
            }
        }
        let Some(byte) = bytes_item_to_u8(_py, val_bits, BytesCtorKind::Bytearray) else {
            return MoltObject::none().bits();
        };
        unsafe {
            let Some(required_len) = bytearray_len(bytearray_ptr).checked_add(1) else {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::MemoryError,
                    "bytearray allocation failed",
                );
            };
            if bytearray_mutate(_py, bytearray_ptr, required_len, |vec| vec.push(byte)).is_none() {
                return MoltObject::none().bits();
            }
        }
        MoltObject::none().bits()
    })
}

pub(crate) fn molt_bytearray_fill_range_attached_body(
    _py: &crate::PyToken<'_>,
    bytearray_bits: u64,
    start_bits: u64,
    stop_bits: u64,
    val_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let bytearray_obj = obj_from_bits(bytearray_bits);
        let Some(bytearray_ptr) = bytearray_obj.as_ptr() else {
            return raise_exception::<_>(
                _py,
                BuiltinExc::TypeError,
                "bytearray_fill_range expects bytearray",
            );
        };
        unsafe {
            if object_type_id(bytearray_ptr) != TYPE_ID_BYTEARRAY {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::TypeError,
                    "bytearray_fill_range expects bytearray",
                );
            }
        }
        let start = index_i64_from_obj(
            _py,
            start_bits,
            "bytearray fill range indices must be integers",
        );
        if exception_pending(_py) {
            return MoltObject::none().bits();
        }
        let stop = index_i64_from_obj(
            _py,
            stop_bits,
            "bytearray fill range indices must be integers",
        );
        if exception_pending(_py) {
            return MoltObject::none().bits();
        }
        let Some(byte) = bytes_item_to_u8(_py, val_bits, BytesCtorKind::Bytearray) else {
            return MoltObject::none().bits();
        };
        unsafe {
            let elems = bytearray_bytes_mut(bytearray_ptr);
            let len = elems.len() as i64;
            if start < 0 || stop < start || stop > len {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::IndexError,
                    "bytearray fill range out of range",
                );
            }
            elems[start as usize..stop as usize].fill(byte);
        }
        MoltObject::none().bits()
    })
}

pub(crate) fn molt_bytearray_clear_attached_body(
    _py: &crate::PyToken<'_>,
    bytearray_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let bytearray_obj = obj_from_bits(bytearray_bits);
        let Some(bytearray_ptr) = bytearray_obj.as_ptr() else {
            return raise_exception::<_>(
                _py,
                BuiltinExc::TypeError,
                "bytearray.clear expects bytearray",
            );
        };
        unsafe {
            if object_type_id(bytearray_ptr) != TYPE_ID_BYTEARRAY {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::TypeError,
                    "bytearray.clear expects bytearray",
                );
            }
            let _ = bytearray_mutate(_py, bytearray_ptr, 0, |bytes| bytes.clear());
        }
        MoltObject::none().bits()
    })
}

pub(crate) fn molt_bytearray_copy_attached_body(
    _py: &crate::PyToken<'_>,
    bytearray_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let bytearray_obj = obj_from_bits(bytearray_bits);
        let Some(bytearray_ptr) = bytearray_obj.as_ptr() else {
            return raise_exception::<_>(
                _py,
                BuiltinExc::TypeError,
                "bytearray.copy expects bytearray",
            );
        };
        unsafe {
            if object_type_id(bytearray_ptr) != TYPE_ID_BYTEARRAY {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::TypeError,
                    "bytearray.copy expects bytearray",
                );
            }
            let data = bytes_like_slice(bytearray_ptr).unwrap_or(&[]);
            let ptr = alloc_bytearray(_py, data);
            if ptr.is_null() {
                return MoltObject::none().bits();
            }
            MoltObject::from_ptr(ptr).bits()
        }
    })
}

pub(crate) fn molt_bytearray_insert_attached_body(
    _py: &crate::PyToken<'_>,
    bytearray_bits: u64,
    index_bits: u64,
    val_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let bytearray_obj = obj_from_bits(bytearray_bits);
        let Some(bytearray_ptr) = bytearray_obj.as_ptr() else {
            return raise_exception::<_>(
                _py,
                BuiltinExc::TypeError,
                "bytearray.insert expects bytearray",
            );
        };
        unsafe {
            if object_type_id(bytearray_ptr) != TYPE_ID_BYTEARRAY {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::TypeError,
                    "bytearray.insert expects bytearray",
                );
            }
            let mut idx = crate::builtins::numbers::index_ssize_from_obj(_py, index_bits);
            if exception_pending(_py) {
                return MoltObject::none().bits();
            }
            let Some(byte) = bytes_item_to_u8(_py, val_bits, BytesCtorKind::Bytearray) else {
                return MoltObject::none().bits();
            };
            let len = bytearray_len(bytearray_ptr) as i64;
            if idx < 0 {
                idx += len;
            }
            if idx < 0 {
                idx = 0;
            }
            if idx > len {
                idx = len;
            }
            let Some(required_len) = bytearray_len(bytearray_ptr).checked_add(1) else {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::MemoryError,
                    "bytearray allocation failed",
                );
            };
            if bytearray_mutate(_py, bytearray_ptr, required_len, |vec| {
                vec.insert(idx as usize, byte)
            })
            .is_none()
            {
                return MoltObject::none().bits();
            }
            MoltObject::none().bits()
        }
    })
}

pub(crate) fn molt_bytearray_pop_attached_body(
    _py: &crate::PyToken<'_>,
    bytearray_bits: u64,
    index_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let bytearray_obj = obj_from_bits(bytearray_bits);
        let Some(bytearray_ptr) = bytearray_obj.as_ptr() else {
            return raise_exception::<_>(
                _py,
                BuiltinExc::TypeError,
                "bytearray.pop expects bytearray",
            );
        };
        unsafe {
            if object_type_id(bytearray_ptr) != TYPE_ID_BYTEARRAY {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::TypeError,
                    "bytearray.pop expects bytearray",
                );
            }
            let mut idx = crate::builtins::numbers::index_ssize_from_obj(_py, index_bits);
            if exception_pending(_py) {
                return MoltObject::none().bits();
            }
            let len = bytearray_len(bytearray_ptr) as i64;
            if len == 0 {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::IndexError,
                    "pop from empty bytearray",
                );
            }
            if idx < 0 {
                idx += len;
            }
            if idx < 0 || idx >= len {
                return raise_exception::<_>(_py, BuiltinExc::IndexError, "pop index out of range");
            }
            let Some(out) = bytearray_mutate(_py, bytearray_ptr, len as usize - 1, |elems| {
                elems.remove(idx as usize)
            }) else {
                return MoltObject::none().bits();
            };
            MoltObject::from_int(i64::from(out)).bits()
        }
    })
}

pub(crate) fn molt_bytearray_remove_attached_body(
    _py: &crate::PyToken<'_>,
    bytearray_bits: u64,
    val_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let bytearray_obj = obj_from_bits(bytearray_bits);
        let Some(bytearray_ptr) = bytearray_obj.as_ptr() else {
            return raise_exception::<_>(
                _py,
                BuiltinExc::TypeError,
                "bytearray.remove expects bytearray",
            );
        };
        unsafe {
            if object_type_id(bytearray_ptr) != TYPE_ID_BYTEARRAY {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::TypeError,
                    "bytearray.remove expects bytearray",
                );
            }
            let Some(byte) = bytes_item_to_u8(_py, val_bits, BytesCtorKind::Bytearray) else {
                return MoltObject::none().bits();
            };
            let elems = bytearray_bytes(bytearray_ptr);
            if let Some(pos) = elems.iter().position(|item| *item == byte) {
                let len = elems.len();
                let _ = bytearray_mutate(_py, bytearray_ptr, len - 1, |elems| elems.remove(pos));
                return MoltObject::none().bits();
            }
            raise_exception::<_>(_py, BuiltinExc::ValueError, "value not found in bytearray")
        }
    })
}

pub(crate) fn molt_bytearray_reverse_attached_body(
    _py: &crate::PyToken<'_>,
    bytearray_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let bytearray_obj = obj_from_bits(bytearray_bits);
        let Some(bytearray_ptr) = bytearray_obj.as_ptr() else {
            return raise_exception::<_>(
                _py,
                BuiltinExc::TypeError,
                "bytearray.reverse expects bytearray",
            );
        };
        unsafe {
            if object_type_id(bytearray_ptr) != TYPE_ID_BYTEARRAY {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::TypeError,
                    "bytearray.reverse expects bytearray",
                );
            }
            bytearray_bytes_mut(bytearray_ptr).reverse();
            MoltObject::none().bits()
        }
    })
}

pub(crate) fn molt_bytearray_resize_attached_body(
    _py: &crate::PyToken<'_>,
    bytearray_bits: u64,
    size_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let size = crate::builtins::numbers::index_ssize_from_obj(_py, size_bits);
        if exception_pending(_py) {
            return MoltObject::none().bits();
        }
        if size < 0 {
            let msg = format!("Can only resize to positive sizes, got {size}");
            return raise_exception::<_>(_py, BuiltinExc::ValueError, &msg);
        }
        let Ok(size) = usize::try_from(size) else {
            return raise_exception::<_>(
                _py,
                BuiltinExc::OverflowError,
                "cannot fit 'int' into an index-sized integer",
            );
        };
        crate::object::buffer_exports::bytearray_resize(_py, bytearray_bits, size);
        MoltObject::none().bits()
    })
}

pub(crate) fn molt_bytearray_take_bytes_attached_body(
    _py: &crate::PyToken<'_>,
    bytearray_bits: u64,
    count_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let none = MoltObject::none().bits();
        let bytearray_ptr = match obj_from_bits(bytearray_bits).as_ptr() {
            Some(ptr) if unsafe { object_type_id(ptr) } == TYPE_ID_BYTEARRAY => ptr,
            _ => {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::TypeError,
                    "bytearray.take_bytes expects bytearray",
                );
            }
        };
        let requested = if obj_from_bits(count_bits).is_none() {
            None
        } else {
            let error = "n must be an integer or None";
            match crate::builtins::numbers::index_i64_with_overflow(_py, count_bits, error, None) {
                Some(count) => Some(count),
                None => return none,
            }
        };
        // `__index__` can resize the bytearray, so its length is read after it.
        let size = unsafe { bytearray_len(bytearray_ptr) };
        let count = match requested {
            None => size as i64,
            Some(count) if count < 0 => count + size as i64,
            Some(count) => count,
        };
        if count < 0 || count > size as i64 {
            let msg = format!("can't take {count} bytes outside size {size}");
            return raise_exception::<_>(_py, BuiltinExc::IndexError, &msg);
        }
        let count = count as usize;
        unsafe {
            if let Err(error) =
                crate::object::buffer_exports::bytearray_require_unexported(_py, bytearray_ptr)
            {
                return error;
            }
            let taken = alloc_bytes(_py, &bytearray_bytes(bytearray_ptr)[..count]);
            if taken.is_null() {
                return none;
            }
            let taken = MoltObject::from_ptr(taken).bits();
            if bytearray_mutate(_py, bytearray_ptr, size - count, |elems| {
                elems.replace_range(0..count, &[]);
            })
            .is_none()
            {
                dec_ref_bits(_py, taken);
                return none;
            }
            taken
        }
    })
}

fn bytes_decode_impl(
    _py: &PyToken<'_>,
    hay_bits: u64,
    encoding_bits: u64,
    errors_bits: u64,
    type_id: u32,
) -> u64 {
    let hay = obj_from_bits(hay_bits);
    let Some(hay_ptr) = hay.as_ptr() else {
        return MoltObject::none().bits();
    };
    unsafe {
        if object_type_id(hay_ptr) != type_id {
            return MoltObject::none().bits();
        }
        // The method reads the object's own storage, whatever a subclass exports.
        match ScopedBuffer::physical_byte_storage(_py, hay_ptr) {
            Ok(input) => decode_held(_py, hay_bits, &input, encoding_bits, errors_bits),
            Err(_) => MoltObject::none().bits(),
        }
    }
}

/// `PyUnicode_FromEncodedObject` for the buffer `input` of `object`. The caller
/// holds its export, error handlers included.
pub(crate) fn decode_held(
    py: &PyToken<'_>,
    object: u64,
    input: &ScopedBuffer<'_, '_>,
    encoding_bits: u64,
    errors_bits: u64,
) -> u64 {
    use crate::builtins::codec_registry::{self, Direction};
    let none = MoltObject::none().bits();
    let Some((encoding, errors)) = codec_arguments(py, NameId::Decode, encoding_bits, errors_bits)
    else {
        return none;
    };
    let text = if input.as_slice().is_empty() {
        // CPython returns before it looks for the codec.
        Ok(std::borrow::Cow::Borrowed(&[] as &[u8]))
    } else if let Some(kind) = crate::object::ops_encoding::normalize_encoding(&encoding) {
        crate::builtins::codecs::decode_bytes(py, kind, &errors, input)
            .inspect_err(|_| codec_registry::note_native_failure(py, Direction::Decode, &encoding))
    } else {
        let given = (errors_bits != missing_bits(py)).then_some(errors_bits);
        return codec_registry::decode_text(py, object, &encoding, given).unwrap_or(none);
    };
    let Ok(text) = text else {
        return none;
    };
    let ptr = alloc_string(py, &text);
    if ptr.is_null() {
        return none;
    }
    MoltObject::from_ptr(ptr).bits()
}

pub(crate) fn molt_bytes_decode_attached_body(
    _py: &crate::PyToken<'_>,
    hay_bits: u64,
    encoding_bits: u64,
    errors_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        bytes_decode_impl(_py, hay_bits, encoding_bits, errors_bits, TYPE_ID_BYTES)
    })
}

pub(crate) fn molt_bytearray_decode_attached_body(
    _py: &crate::PyToken<'_>,
    hay_bits: u64,
    encoding_bits: u64,
    errors_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        bytes_decode_impl(_py, hay_bits, encoding_bits, errors_bits, TYPE_ID_BYTEARRAY)
    })
}

fn bytes_replace_protocol(
    py: &PyToken<'_>,
    hay_bits: u64,
    needle_bits: u64,
    replacement_bits: u64,
    count_bits: u64,
    kind: u32,
) -> u64 {
    let Some(hay) = obj_from_bits(hay_bits).as_ptr() else {
        return MoltObject::none().bits();
    };
    if unsafe { object_type_id(hay) } != kind {
        return MoltObject::none().bits();
    }
    // Array fields retire in acquisition order, including every early return.
    // Both argument leases survive count conversion and result allocation.
    let mut arguments = [None, None];
    for (index, bits) in [needle_bits, replacement_bits].into_iter().enumerate() {
        let value = obj_from_bits(bits);
        let message = || {
            format!(
                "a bytes-like object is required, not '{}'",
                object_type_name(py, TypeNameForm::TpName100, value.bits())
            )
        };
        let Some(pointer) = value.as_ptr() else {
            return raise_exception(py, BuiltinExc::TypeError, &message());
        };
        arguments[index] = match bytes_like_arg_or_type_error(py, pointer, message) {
            Ok(buffer) => Some(buffer),
            Err(error) => return error,
        };
    }
    let count = index_ssize_from_obj(py, count_bits);
    if exception_pending(py) {
        return MoltObject::none().bits();
    }
    // No receiver borrow exists across either exporter or __index__ callback.
    let hay = unsafe { std::slice::from_raw_parts(bytes_data(hay), bytes_len(hay)) };
    let old = arguments[0].as_ref().unwrap().as_slice();
    let new = arguments[1].as_ref().unwrap().as_slice();
    let output = if count < 0 {
        molt_obj_model::byte_replace::replace_bytes(hay, old, new)
    } else {
        replace_bytes_impl_limit(hay, old, new, count as usize)
    };
    let pointer = if kind == TYPE_ID_BYTES {
        alloc_bytes(py, &output)
    } else {
        alloc_bytearray(py, &output)
    };
    if pointer.is_null() {
        MoltObject::none().bits()
    } else {
        MoltObject::from_ptr(pointer).bits()
    }
}

pub(crate) fn molt_bytes_replace_attached_body(
    _py: &crate::PyToken<'_>,
    hay_bits: u64,
    needle_bits: u64,
    replacement_bits: u64,
    count_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        bytes_replace_protocol(
            py,
            hay_bits,
            needle_bits,
            replacement_bits,
            count_bits,
            TYPE_ID_BYTES,
        )
    })
}

fn bytes_hex_sep_from_bits(_py: &PyToken<'_>, sep_bits: u64) -> Result<Option<String>, u64> {
    if sep_bits == 0 || obj_from_bits(sep_bits).is_none() {
        return Ok(None);
    }
    let sep_obj = obj_from_bits(sep_bits);
    let Some(sep_ptr) = sep_obj.as_ptr() else {
        return Err(raise_exception::<_>(
            _py,
            BuiltinExc::TypeError,
            "sep must be str or bytes",
        ));
    };
    unsafe {
        let type_id = object_type_id(sep_ptr);
        if type_id == TYPE_ID_STRING {
            let bytes = std::slice::from_raw_parts(string_bytes(sep_ptr), string_len(sep_ptr));
            let Ok(sep_str) = std::str::from_utf8(bytes) else {
                return Err(raise_exception::<_>(
                    _py,
                    BuiltinExc::TypeError,
                    "sep must be str or bytes",
                ));
            };
            if sep_str.chars().count() != 1 {
                return Err(raise_exception::<_>(
                    _py,
                    BuiltinExc::ValueError,
                    "sep must be length 1",
                ));
            }
            return Ok(Some(sep_str.to_string()));
        }
        if type_id == TYPE_ID_BYTES || type_id == TYPE_ID_BYTEARRAY {
            let bytes = bytes_like_slice(sep_ptr).unwrap_or(&[]);
            if bytes.len() != 1 {
                return Err(raise_exception::<_>(
                    _py,
                    BuiltinExc::ValueError,
                    "sep must be length 1",
                ));
            }
            let ch = char::from(bytes[0]);
            return Ok(Some(ch.to_string()));
        }
    }
    Err(raise_exception::<_>(
        _py,
        BuiltinExc::TypeError,
        "sep must be str or bytes",
    ))
}

/// The two hexadecimal digits of a byte.
fn hex_digits(byte: u8) -> [u8; 2] {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    [HEX[(byte >> 4) as usize], HEX[(byte & 0xF) as usize]]
}

/// Where a hex kernel writes the 32 digits of 16 bytes.
type HexDigits = [std::mem::MaybeUninit<u8>; 32];

/// Write the hexadecimal digits of whole blocks. Each kernel names its processor
/// feature, and rustc then refuses an intrinsic above it.
fn hex_blocks(blocks: &[[u8; 16]], out: &mut [HexDigits]) {
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("ssse3") {
        // SAFETY: the processor has SSSE3.
        return unsafe { hex_blocks_ssse3(blocks, out) };
    }
    for (block, digits) in blocks.iter().zip(out) {
        hex_block(block, digits);
    }
}

/// [`hex_blocks`] with a table lookup, which the x86-64 baseline does not have.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "ssse3")]
fn hex_blocks_ssse3(blocks: &[[u8; 16]], out: &mut [HexDigits]) {
    use std::arch::x86_64::*;
    // SAFETY: the load reads the 16 bytes of its array.
    let table = unsafe { _mm_loadu_si128(b"0123456789abcdef".as_ptr().cast()) };
    for (block, digits) in blocks.iter().zip(out) {
        hex_block_x86(block, digits, |nibble| _mm_shuffle_epi8(table, nibble));
    }
}

/// Write the hexadecimal digits of 16 bytes with the baseline of the processor.
fn hex_block(block: &[u8; 16], out: &mut HexDigits) {
    #[cfg(target_arch = "aarch64")]
    // SAFETY: the aarch64 baseline has NEON.
    return unsafe { hex_block_neon(block, out) };
    #[cfg(target_arch = "x86_64")]
    // SAFETY: the x86-64 baseline has SSE2.
    return unsafe { hex_block_sse2(block, out) };
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    return hex_block_simd128(block, out);
    #[cfg(not(any(
        target_arch = "x86_64",
        target_arch = "aarch64",
        all(target_arch = "wasm32", target_feature = "simd128")
    )))]
    hex_block_scalar(block, out)
}

#[cfg(any(
    test,
    not(any(
        target_arch = "x86_64",
        target_arch = "aarch64",
        all(target_arch = "wasm32", target_feature = "simd128")
    ))
))]
fn hex_block_scalar(block: &[u8; 16], out: &mut HexDigits) {
    let digits = block.map(hex_digits);
    *out = std::array::from_fn(|index| std::mem::MaybeUninit::new(digits[index / 2][index % 2]));
}

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
fn hex_block_neon(block: &[u8; 16], out: &mut HexDigits) {
    use std::arch::aarch64::*;
    // SAFETY: each load reads 16 bytes of its array.
    let (bytes, digits) = unsafe {
        (
            vld1q_u8(block.as_ptr()),
            vld1q_u8(b"0123456789abcdef".as_ptr()),
        )
    };
    let high = vqtbl1q_u8(digits, vshrq_n_u8::<4>(bytes));
    let low = vqtbl1q_u8(digits, vandq_u8(bytes, vdupq_n_u8(0x0F)));
    // SAFETY: the two stores write the 32 bytes of `out`.
    unsafe {
        vst1q_u8(out.as_mut_ptr().cast(), vzip1q_u8(high, low));
        vst1q_u8(out.as_mut_ptr().add(16).cast(), vzip2q_u8(high, low));
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "sse2")]
fn hex_block_sse2(block: &[u8; 16], out: &mut HexDigits) {
    use std::arch::x86_64::*;
    // `a` stands 39 above the character after `9`.
    hex_block_x86(block, out, |nibble| {
        let letter = _mm_cmpgt_epi8(nibble, _mm_set1_epi8(9));
        let base = _mm_add_epi8(nibble, _mm_set1_epi8(b'0' as i8));
        _mm_add_epi8(base, _mm_and_si128(letter, _mm_set1_epi8(39)))
    });
}

/// The digits of 16 bytes, where `digit` gives those of 16 nibbles.
#[cfg(target_arch = "x86_64")]
#[inline]
#[target_feature(enable = "sse2")]
fn hex_block_x86(
    block: &[u8; 16],
    out: &mut HexDigits,
    digit: impl Fn(std::arch::x86_64::__m128i) -> std::arch::x86_64::__m128i,
) {
    use std::arch::x86_64::*;
    // SAFETY: `block` is 16 bytes.
    let bytes = unsafe { _mm_loadu_si128(block.as_ptr().cast()) };
    let mask = _mm_set1_epi8(0x0F);
    let high = digit(_mm_and_si128(_mm_srli_epi16::<4>(bytes), mask));
    let low = digit(_mm_and_si128(bytes, mask));
    // SAFETY: the two stores write the 32 bytes of `out`.
    unsafe {
        _mm_storeu_si128(out.as_mut_ptr().cast(), _mm_unpacklo_epi8(high, low));
        _mm_storeu_si128(
            out.as_mut_ptr().add(16).cast(),
            _mm_unpackhi_epi8(high, low),
        );
    }
}

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
fn hex_block_simd128(block: &[u8; 16], out: &mut HexDigits) {
    use std::arch::wasm32::*;
    // SAFETY: each load reads 16 bytes of its array.
    let (bytes, digits) = unsafe {
        (
            v128_load(block.as_ptr().cast()),
            v128_load(b"0123456789abcdef".as_ptr().cast()),
        )
    };
    let high = i8x16_swizzle(digits, u8x16_shr(bytes, 4));
    let low = i8x16_swizzle(digits, v128_and(bytes, u8x16_splat(0x0F)));
    let first = i8x16_shuffle::<0, 16, 1, 17, 2, 18, 3, 19, 4, 20, 5, 21, 6, 22, 7, 23>(high, low);
    let second =
        i8x16_shuffle::<8, 24, 9, 25, 10, 26, 11, 27, 12, 28, 13, 29, 14, 30, 15, 31>(high, low);
    // SAFETY: the two stores write the 32 bytes of `out`.
    unsafe {
        v128_store(out.as_mut_ptr().cast(), first);
        v128_store(out.as_mut_ptr().add(16).cast(), second);
    }
}

fn bytes_hex_string(bytes: &[u8], sep: Option<&str>, bytes_per_sep: i64) -> String {
    if bytes.is_empty() {
        return String::new();
    }
    let hex_len = bytes.len() * 2;
    let Some(sep_str) = sep else {
        let mut raw: Vec<u8> = Vec::with_capacity(hex_len);
        let (blocks, tail) = bytes.as_chunks::<16>();
        let (digits, _) = raw.spare_capacity_mut().as_chunks_mut::<32>();
        hex_blocks(blocks, digits);
        // SAFETY: the capacity holds two digits for each byte, and the loop wrote
        // those of each whole block.
        unsafe { raw.set_len(blocks.len() * 32) };
        for &b in tail {
            raw.extend_from_slice(&hex_digits(b));
        }
        // SAFETY: all bytes are valid ASCII hex characters
        return unsafe { String::from_utf8_unchecked(raw) };
    };
    let group = bytes_per_sep.unsigned_abs() as usize;
    let separators = bytes
        .len()
        .saturating_sub(1)
        .checked_div(group)
        .unwrap_or(0);
    let mut out = String::with_capacity(hex_len + separators * sep_str.len());
    if bytes_per_sep > 0 {
        for (idx, &b) in bytes.iter().enumerate() {
            if idx > 0 && idx % group == 0 {
                out.push_str(sep_str);
            }
            let [high, low] = hex_digits(b);
            out.push(char::from(high));
            out.push(char::from(low));
        }
    } else {
        let mut first_group = bytes.len() % group;
        if first_group == 0 {
            first_group = group;
        }
        for (idx, &b) in bytes.iter().enumerate() {
            if idx == first_group
                || (idx > first_group && (idx - first_group).is_multiple_of(group))
            {
                out.push_str(sep_str);
            }
            let [high, low] = hex_digits(b);
            out.push(char::from(high));
            out.push(char::from(low));
        }
    }
    out
}

pub(crate) fn bytes_hex_from_bits(
    _py: &PyToken<'_>,
    bytes: &[u8],
    sep_bits: u64,
    bytes_per_sep_bits: u64,
) -> u64 {
    // CPython converts bytes_per_sep (the second positional arg) during argument
    // parsing, BEFORE the separator is validated, so a non-int bytes_per_sep
    // raises "'X' object cannot be interpreted as an integer" first — e.g.
    // b'abcd'.hex(123, 'x') reports the 'x' bytes_per_sep error, not the 123 sep
    // error. (Verified against CPython 3.12/3.13/3.14.)
    let bytes_per_sep = if bytes_per_sep_bits == missing_bits(_py) {
        1
    } else {
        index_i64_from_obj(
            _py,
            bytes_per_sep_bits,
            crate::builtins::numbers::not_an_integer(_py, bytes_per_sep_bits),
        )
    };
    if exception_pending(_py) {
        return MoltObject::none().bits();
    }
    let sep_opt = if sep_bits == missing_bits(_py) {
        None
    } else {
        match bytes_hex_sep_from_bits(_py, sep_bits) {
            Ok(sep) => sep,
            Err(err_bits) => return err_bits,
        }
    };
    // bytes_per_sep == 0 means "no grouping" in CPython: the (already validated)
    // separator is unused and the plain ungrouped hex string is returned. Forcing
    // sep to None routes bytes_hex_string through its no-separator fast path, which
    // never consults bytes_per_sep, so a zero group can never divide by zero.
    let sep_for_grouping = if bytes_per_sep == 0 { None } else { sep_opt };
    let text = bytes_hex_string(bytes, sep_for_grouping.as_deref(), bytes_per_sep);
    let ptr = alloc_string(_py, text.as_bytes());
    if ptr.is_null() {
        return MoltObject::none().bits();
    }
    MoltObject::from_ptr(ptr).bits()
}

fn bytes_translate_protocol(
    py: &PyToken<'_>,
    hay_bits: u64,
    table_bits: u64,
    delete_bits: u64,
    kind: u32,
) -> u64 {
    let Some(hay_ptr) = obj_from_bits(hay_bits).as_ptr() else {
        return MoltObject::none().bits();
    };
    if unsafe { object_type_id(hay_ptr) } != kind {
        return MoltObject::none().bits();
    }
    let mut arguments = [None, None];
    for (index, source) in [table_bits, delete_bits].into_iter().enumerate() {
        if (index == 0 && obj_from_bits(source).is_none())
            || (index == 1 && is_missing_bits(py, source))
        {
            continue;
        }
        let value = obj_from_bits(source);
        let message = || {
            format!(
                "a bytes-like object is required, not '{}'",
                object_type_name(py, TypeNameForm::TpName100, value.bits())
            )
        };
        let Some(pointer) = value.as_ptr() else {
            return raise_exception(py, BuiltinExc::TypeError, &message());
        };
        arguments[index] =
            if kind == TYPE_ID_BYTES && unsafe { object_type_id(pointer) } == TYPE_ID_BYTES {
                Some(unsafe {
                    crate::object::buffer_exports::ScopedBuffer::physical_bytes(py, pointer)
                })
            } else {
                match bytes_like_arg_or_type_error(py, pointer, message) {
                    Ok(buffer) => Some(buffer),
                    Err(error) => return error,
                }
            };
        if index == 0 && arguments[0].as_ref().unwrap().as_slice().len() != 256 {
            return raise_exception(
                py,
                BuiltinExc::ValueError,
                "translation table must be 256 characters long",
            );
        }
    }
    let mut translation = [0i16; 256];
    for (index, entry) in translation.iter_mut().enumerate() {
        *entry = arguments[0]
            .as_ref()
            .map_or(index as i16, |table| table.as_slice()[index] as i16);
    }
    let no_delete = arguments[1]
        .as_ref()
        .is_none_or(|buffer| buffer.as_slice().is_empty());
    let fast = no_delete && arguments[0].is_some();
    // CPython bytes copies the table then releases it before consuming delete
    // bytes on its deletion path. Bytearray retains both exports to the end.
    if kind == TYPE_ID_BYTES && !fast {
        drop(arguments[0].take());
    }
    if let Some(delete) = arguments[1].as_ref() {
        for &byte in delete.as_slice() {
            translation[byte as usize] = -1;
        }
    }
    if kind == TYPE_ID_BYTES && !fast {
        drop(arguments[1].take());
    }
    // Exporter/release callbacks may resize bytearray self. Capture its live
    // storage only after the argument transitions above, never pin it eagerly.
    let hay = unsafe { std::slice::from_raw_parts(bytes_data(hay_ptr), bytes_len(hay_ptr)) };
    let output: Vec<u8> = hay
        .iter()
        .filter_map(|&byte| {
            let translated = translation[byte as usize];
            (translated >= 0).then_some(translated as u8)
        })
        .collect();
    let result = if kind == TYPE_ID_BYTES {
        alloc_bytes(py, &output)
    } else {
        alloc_bytearray(py, &output)
    };
    if kind == TYPE_ID_BYTES && fast {
        drop(arguments[1].take());
        drop(arguments[0].take());
    }
    if result.is_null() {
        MoltObject::none().bits()
    } else {
        MoltObject::from_ptr(result).bits()
    }
}

pub(crate) fn molt_bytes_translate_attached_body(
    _py: &crate::PyToken<'_>,
    hay_bits: u64,
    table_bits: u64,
    delete_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        bytes_translate_protocol(py, hay_bits, table_bits, delete_bits, TYPE_ID_BYTES)
    })
}

pub(crate) fn molt_bytearray_translate_attached_body(
    _py: &crate::PyToken<'_>,
    hay_bits: u64,
    table_bits: u64,
    delete_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        bytes_translate_protocol(py, hay_bits, table_bits, delete_bits, TYPE_ID_BYTEARRAY)
    })
}

pub(crate) fn molt_bytes_maketrans_attached_body(
    _py: &crate::PyToken<'_>,
    from_bits: u64,
    to_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        let mut arguments = [None, None];
        for (index, bits) in [from_bits, to_bits].into_iter().enumerate() {
            let value = obj_from_bits(bits);
            let message = || {
                format!(
                    "a bytes-like object is required, not '{}'",
                    object_type_name(py, TypeNameForm::TpName100, value.bits())
                )
            };
            let Some(pointer) = value.as_ptr() else {
                return raise_exception(py, BuiltinExc::TypeError, &message());
            };
            arguments[index] = match bytes_like_arg_or_type_error(py, pointer, message) {
                Ok(buffer) => Some(buffer),
                Err(error) => return error,
            };
        }
        let from = arguments[0].as_ref().unwrap().as_slice();
        let to = arguments[1].as_ref().unwrap().as_slice();
        if from.len() != to.len() {
            return raise_exception(
                py,
                BuiltinExc::ValueError,
                "maketrans arguments must have same length",
            );
        }
        let mut table = [0u8; 256];
        for (index, slot) in table.iter_mut().enumerate() {
            *slot = index as u8;
        }
        for (&from, &to) in from.iter().zip(to) {
            table[from as usize] = to;
        }
        let result = alloc_bytes(py, &table);
        if result.is_null() {
            MoltObject::none().bits()
        } else {
            MoltObject::from_ptr(result).bits()
        }
    })
}

fn fromhex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn bytes_fromhex_parse(_py: &PyToken<'_>, text: &[u8]) -> Result<Vec<u8>, u64> {
    // CPython permits ASCII whitespace only *between* byte pairs, never between the
    // two nibbles of a single byte. The accepted set is Py_ISSPACE on ASCII:
    // space, \t, \n, \r, \v (0x0b), \f (0x0c). Rust's is_ascii_whitespace() omits
    // 0x0b, so match the byte explicitly for full parity.
    fn is_fromhex_space(b: u8) -> bool {
        matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c)
    }
    let mut out: Vec<u8> = Vec::new();
    let mut idx = 0usize;
    while idx < text.len() {
        // Skip whitespace between byte pairs.
        while idx < text.len() && is_fromhex_space(text[idx]) {
            idx += 1;
        }
        if idx >= text.len() {
            break;
        }
        let Some(hi) = fromhex_nibble(text[idx]) else {
            let msg = format!("non-hexadecimal number found in fromhex() arg at position {idx}");
            return Err(raise_exception::<_>(_py, BuiltinExc::ValueError, &msg));
        };
        idx += 1;
        // The low nibble must immediately follow the high nibble; whitespace is
        // not permitted inside a byte pair.
        if idx >= text.len() {
            // The high nibble was the final character (no trailing whitespace).
            // CPython 3.14 reports an even-length error here; 3.12/3.13 report the
            // position immediately after the high nibble.
            let msg = if crate::object::ops_sys::runtime_target_at_least(_py, 3, 14) {
                "fromhex() arg must contain an even number of hexadecimal digits".to_string()
            } else {
                format!("non-hexadecimal number found in fromhex() arg at position {idx}")
            };
            return Err(raise_exception::<_>(_py, BuiltinExc::ValueError, &msg));
        }
        let Some(lo) = fromhex_nibble(text[idx]) else {
            let msg = format!("non-hexadecimal number found in fromhex() arg at position {idx}");
            return Err(raise_exception::<_>(_py, BuiltinExc::ValueError, &msg));
        };
        idx += 1;
        out.push((hi << 4) | lo);
    }
    Ok(out)
}

/// The bytes that the argument of `fromhex` spells. From 3.14 it can be any
/// contiguous buffer of ASCII text.
fn fromhex_argument(py: &PyToken<'_>, text: u64) -> Result<Vec<u8>, u64> {
    use crate::object::buffer_exports::{ScopedBuffer, supports_buffer};
    if let Some(ptr) = obj_from_bits(text)
        .as_ptr()
        .filter(|&ptr| unsafe { object_type_id(ptr) } == TYPE_ID_STRING)
    {
        let text = unsafe { std::slice::from_raw_parts(string_bytes(ptr), string_len(ptr)) };
        return bytes_fromhex_parse(py, text);
    }
    let modern = crate::object::ops_sys::runtime_target_at_least(py, 3, 14);
    let expected = if modern { "str or bytes-like" } else { "str" };
    let supported = match modern.then(|| supports_buffer(py, text)) {
        Some(Err(error)) => return Err(error.raise(py, "invalid buffer")),
        Some(Ok(supported)) => supported,
        None => false,
    };
    if !supported {
        let form = TypeNameForm::BadArgument.or_full_name(modern);
        let given = object_type_name(py, form, text);
        let message = format!("fromhex() argument must be {expected}, not {given}");
        return Err(raise_exception::<_>(py, BuiltinExc::TypeError, &message));
    }
    let buffer =
        ScopedBuffer::simple(py, text).map_err(|error| error.raise(py, "invalid buffer"))?;
    bytes_fromhex_parse(py, buffer.as_slice())
}

pub(crate) fn molt_bytes_fromhex_attached_body(
    _py: &crate::PyToken<'_>,
    cls_bits: u64,
    text_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let out = match fromhex_argument(_py, text_bits) {
            Ok(out) => out,
            Err(err_bits) => return err_bits,
        };
        unsafe {
            let bytes_ptr = alloc_bytes(_py, &out);
            if bytes_ptr.is_null() {
                return MoltObject::none().bits();
            }
            let bytes_bits = MoltObject::from_ptr(bytes_ptr).bits();
            let builtins = builtin_classes(_py);
            if cls_bits == builtins.bytes {
                return bytes_bits;
            }
            if !issubclass_bits(cls_bits, builtins.bytes) {
                dec_ref_bits(_py, bytes_bits);
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::TypeError,
                    "fromhex() requires a bytes subclass",
                );
            }
            let res_bits = call_callable1(_py, cls_bits, bytes_bits);
            dec_ref_bits(_py, bytes_bits);
            if exception_pending(_py) {
                return MoltObject::none().bits();
            }
            res_bits
        }
    })
}

pub(crate) fn molt_bytearray_fromhex_attached_body(
    _py: &crate::PyToken<'_>,
    cls_bits: u64,
    text_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let out = match fromhex_argument(_py, text_bits) {
            Ok(out) => out,
            Err(err_bits) => return err_bits,
        };
        unsafe {
            let ba_ptr = alloc_bytearray(_py, &out);
            if ba_ptr.is_null() {
                return MoltObject::none().bits();
            }
            let ba_bits = MoltObject::from_ptr(ba_ptr).bits();
            let builtins = builtin_classes(_py);
            if cls_bits == builtins.bytearray {
                return ba_bits;
            }
            if !issubclass_bits(cls_bits, builtins.bytearray) {
                dec_ref_bits(_py, ba_bits);
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::TypeError,
                    "fromhex() requires a bytearray subclass",
                );
            }
            let res_bits = call_callable1(_py, cls_bits, ba_bits);
            dec_ref_bits(_py, ba_bits);
            if exception_pending(_py) {
                return MoltObject::none().bits();
            }
            res_bits
        }
    })
}

pub(crate) fn molt_bytes_hex_attached_body(
    _py: &crate::PyToken<'_>,
    hay_bits: u64,
    sep_bits: u64,
    bytes_per_sep_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let hay = obj_from_bits(hay_bits);
        let Some(hay_ptr) = hay.as_ptr() else {
            return MoltObject::none().bits();
        };
        unsafe {
            if object_type_id(hay_ptr) != TYPE_ID_BYTES {
                return MoltObject::none().bits();
            }
            let hay_bytes = bytes_like_slice(hay_ptr).unwrap_or(&[]);
            bytes_hex_from_bits(_py, hay_bytes, sep_bits, bytes_per_sep_bits)
        }
    })
}

pub(crate) fn molt_bytearray_hex_attached_body(
    _py: &crate::PyToken<'_>,
    hay_bits: u64,
    sep_bits: u64,
    bytes_per_sep_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let hay = obj_from_bits(hay_bits);
        let Some(hay_ptr) = hay.as_ptr() else {
            return MoltObject::none().bits();
        };
        unsafe {
            if object_type_id(hay_ptr) != TYPE_ID_BYTEARRAY {
                return MoltObject::none().bits();
            }
            let hay_bytes = bytes_like_slice(hay_ptr).unwrap_or(&[]);
            bytes_hex_from_bits(_py, hay_bytes, sep_bits, bytes_per_sep_bits)
        }
    })
}

pub(crate) fn molt_bytearray_replace_attached_body(
    _py: &crate::PyToken<'_>,
    hay_bits: u64,
    needle_bits: u64,
    replacement_bits: u64,
    count_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        bytes_replace_protocol(
            py,
            hay_bits,
            needle_bits,
            replacement_bits,
            count_bits,
            TYPE_ID_BYTEARRAY,
        )
    })
}

#[derive(Clone, Copy)]
pub(super) enum BytesCtorKind {
    Bytes,
    Bytearray,
}

impl BytesCtorKind {
    pub(crate) fn name(self) -> &'static str {
        match self {
            BytesCtorKind::Bytes => "bytes",
            BytesCtorKind::Bytearray => "bytearray",
        }
    }

    fn ctor_label(self) -> &'static str {
        match self {
            BytesCtorKind::Bytes => "bytes()",
            BytesCtorKind::Bytearray => "bytearray()",
        }
    }

    fn range_error(self) -> &'static str {
        match self {
            BytesCtorKind::Bytes => "bytes must be in range(0, 256)",
            BytesCtorKind::Bytearray => "byte must be in range(0, 256)",
        }
    }

    fn non_iterable_message(self, type_name: &str) -> String {
        format!("cannot convert '{}' object to {}", type_name, self.name())
    }

    fn argument_label(self, argument: &str) -> String {
        format!("{} argument '{argument}'", self.ctor_label())
    }
}

fn bytes_from_count(_py: &PyToken<'_>, len: usize, kind: BytesCtorKind) -> u64 {
    if matches!(kind, BytesCtorKind::Bytearray) {
        let ptr = alloc_bytearray_with_len(_py, len);
        if ptr.is_null() {
            return MoltObject::none().bits();
        }
        return MoltObject::from_ptr(ptr).bits();
    }
    let ptr = alloc_inline_bytes_with_len(_py, len, InlineBytesKind::Bytes);
    if ptr.is_null() {
        return MoltObject::none().bits();
    }
    unsafe {
        let data_ptr = super::layout::InlineBytesStorage::data(ptr);
        std::ptr::write_bytes(data_ptr, 0, len);
    }
    MoltObject::from_ptr(ptr).bits()
}

pub(super) fn bytes_item_to_u8(_py: &PyToken<'_>, bits: u64, kind: BytesCtorKind) -> Option<u8> {
    // An inline int or a bool is the item itself: no `__index__` call, and
    // no error message built on the success path.
    let obj = obj_from_bits(bits);
    let inline = obj.as_int().or_else(|| obj.as_bool().map(i64::from));
    if let Some(value) = inline {
        return u8::try_from(value)
            .ok()
            .or_else(|| raise_exception::<_>(_py, BuiltinExc::ValueError, kind.range_error()));
    }
    let val = crate::builtins::numbers::index_bigint_from_obj(
        _py,
        bits,
        crate::builtins::numbers::not_an_integer(_py, bits),
    )?;
    val.to_u8()
        .or_else(|| raise_exception::<_>(_py, BuiltinExc::ValueError, kind.range_error()))
}

fn bytes_collect_from_iter(
    _py: &PyToken<'_>,
    iter: &mut crate::object::iterable::OwnedIterator<'_, '_>,
    kind: BytesCtorKind,
    capacity: usize,
) -> Option<Vec<u8>> {
    collect_byte_items(_py, kind, capacity, || {
        let item = iter.next().ok()?;
        let Some(item) = item else {
            return Some(None);
        };
        let byte = bytes_item_to_u8(_py, item, kind);
        dec_ref_bits(_py, item);
        byte.map(Some)
    })
}

fn collect_byte_items(
    _py: &PyToken<'_>,
    _kind: BytesCtorKind,
    capacity: usize,
    mut next: impl FnMut() -> Option<Option<u8>>,
) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    if out.try_reserve(capacity).is_err() {
        return raise_exception::<_>(_py, BuiltinExc::MemoryError, "bytes allocation failed");
    }
    while let Some(byte) = next()? {
        if out.try_reserve(1).is_err() {
            return raise_exception::<_>(_py, BuiltinExc::MemoryError, "bytes allocation failed");
        }
        out.push(byte);
    }
    Some(out)
}

/// Native iterator custody adapts the existing linked slot protocol to the
/// same byte collector as managed iteration. No copied sequence algorithm.
fn native_bytes_iterable(py: &PyToken<'_>, bits: u64, kind: BytesCtorKind) -> Option<Vec<u8>> {
    use crate::object::foreign::NativeObjectOwner;
    use molt_cpython_abi::api::{abstract_number, errors, object};
    let native =
        unsafe { crate::object::foreign::foreign_ptr_from_obj(obj_from_bits(bits).as_ptr()?) };
    let source = std::ptr::with_exposed_provenance_mut(native);
    let iterator = unsafe { object::PyObject_GetIter(source) };
    if iterator.is_null() {
        if unsafe {
            errors::PyErr_ExceptionMatches(
                (&raw mut molt_cpython_abi::abi_types::PyExc_TypeError).cast(),
            )
        } != 0
        {
            unsafe { errors::PyErr_Clear() };
            let name = unsafe {
                molt_cpython_abi::api::typeobj::object_type_name(source, TypeNameForm::TpName200)
            };
            return raise_exception(py, BuiltinExc::TypeError, &kind.non_iterable_message(&name));
        }
        crate::cpython_abi_hooks::propagate_native_failure(py, "bytes native iterator acquisition");
        return None;
    }
    let iterator = unsafe { NativeObjectOwner::from_owned(iterator) };
    let capacity = if matches!(kind, BytesCtorKind::Bytes) {
        let hint = unsafe { object::PyObject_LengthHint(source, 64) };
        if hint < 0 {
            crate::cpython_abi_hooks::propagate_native_failure(py, "bytes native length hint");
            return None;
        }
        hint as usize
    } else {
        0
    };
    collect_byte_items(py, kind, capacity, || {
        let item = unsafe { object::PyIter_Next(iterator.as_ptr()) };
        if item.is_null() {
            if unsafe { errors::PyErr_Occurred() }.is_null() {
                return Some(None);
            }
            crate::cpython_abi_hooks::propagate_native_failure(py, "bytes native iteration");
            return None;
        }
        let item = unsafe { NativeObjectOwner::from_owned(item) };
        let value =
            unsafe { abstract_number::PyNumber_AsSsize_t(item.as_ptr(), std::ptr::null_mut()) };
        if value == -1 && !unsafe { errors::PyErr_Occurred() }.is_null() {
            crate::cpython_abi_hooks::propagate_native_failure(
                py,
                "bytes native integer conversion",
            );
            return None;
        }
        match u8::try_from(value) {
            Ok(byte) => Some(Some(byte)),
            Err(_) => raise_exception(py, BuiltinExc::ValueError, kind.range_error()),
        }
    })
}

fn bytes_constructor_iter<'a, 'py>(
    py: &'a PyToken<'py>,
    source: u64,
    kind: BytesCtorKind,
) -> Option<crate::object::iterable::OwnedIterator<'a, 'py>> {
    byte_iterator(py, source, || {
        kind.non_iterable_message(&object_type_name(py, TypeNameForm::TpName200, source))
    })
}

/// The iterator of a byte source. CPython prints its own sentence in place of
/// each TypeError of the `iter` call.
fn byte_iterator<'a, 'py>(
    py: &'a PyToken<'py>,
    source: u64,
    message: impl FnOnce() -> String,
) -> Option<crate::object::iterable::OwnedIterator<'a, 'py>> {
    let iter = crate::object::iterable::OwnedIterator::new(py, source);
    if iter.is_none() {
        replace_type_error(py, message);
    }
    iter
}

/// Raise a TypeError with `message` in place of a pending TypeError.
fn replace_type_error(py: &PyToken<'_>, message: impl FnOnce() -> String) {
    if !exception_pending(py) {
        return;
    }
    let error = molt_exception_last_pending_attached_body(py);
    let replace = crate::builtins::exceptions::exception_matches_kind(
        py,
        error,
        crate::BuiltinExc::TypeError,
    );
    if replace {
        clear_exception(py);
    }
    dec_ref_bits(py, error);
    if replace {
        raise_exception::<()>(py, BuiltinExc::TypeError, &message());
    }
}

/// __bytes__ is a physical descriptor, distinct from the converting builtin.
/// Inherited calls on a subtype return a fresh exact value; an override may
/// legally return any bytes subtype, and bytes(obj) preserves that result.
pub(crate) extern "C" fn bytes_bytes(__context: u64, bits: u64) -> u64 {
    let __attached_py = unsafe { crate::PyToken::from_attached_context(__context) };

    crate::with_attached_entry_nopanic!(__attached_py, py, {
        let Some(ptr) = obj_from_bits(bits)
            .as_ptr()
            .filter(|&ptr| unsafe { object_type_id(ptr) == TYPE_ID_BYTES })
        else {
            return raise_exception::<_>(
                py,
                BuiltinExc::TypeError,
                "descriptor '__bytes__' requires a 'bytes' object",
            );
        };
        if type_of_bits(py, bits) == builtin_classes(py).bytes {
            inc_ref_bits(py, bits);
            return bits;
        }
        let out = unsafe { alloc_bytes(py, bytes_like_slice_raw(ptr).unwrap()) };
        if out.is_null() {
            MoltObject::none().bits()
        } else {
            MoltObject::from_ptr(out).bits()
        }
    })
}

/// Byte constructors share the integral protocol, including the documented
/// TypeError fallback from an index provider to the buffer/iterable path.
fn byte_count(py: &PyToken<'_>, bits: u64) -> Result<Option<usize>, ()> {
    let integral = crate::builtins::numbers::index_bigint_integral_bits(bits).is_some();
    let index = integral
        || unsafe {
            crate::builtins::attr::has_special_method(py, bits, crate::NameId::DunderIndex)
        }?;
    if !index {
        return Ok(None);
    }
    let value = crate::builtins::numbers::index_bigint_from_obj(
        py,
        bits,
        crate::builtins::numbers::not_an_integer(py, bits),
    );
    let Some(value) = value else {
        let error = molt_exception_last_pending_attached_body(py);
        let fallback = crate::builtins::exceptions::exception_matches_kind(
            py,
            error,
            crate::BuiltinExc::TypeError,
        );
        if fallback {
            clear_exception(py);
        }
        dec_ref_bits(py, error);
        return if fallback { Ok(None) } else { Err(()) };
    };
    if value.is_negative() {
        raise_exception::<()>(py, BuiltinExc::ValueError, "negative count");
        return Err(());
    }
    let Some(count) = value
        .to_usize()
        .filter(|&count| count <= isize::MAX as usize)
    else {
        raise_exception::<()>(
            py,
            BuiltinExc::OverflowError,
            "cannot fit 'int' into an index-sized integer",
        );
        return Err(());
    };
    Ok(Some(count))
}

/// Reuse the admitted typed/strided projection. Native exports stay owned
/// through the copy; managed memoryviews retain their existing caller lease.
pub(in crate::object) fn byte_buffer<'guard>(
    py: &'guard PyToken<'guard>,
    source: u64,
) -> Option<(Vec<u8>, Option<PtrDropGuard<'guard>>)> {
    if let Some(ptr) = obj_from_bits(source).as_ptr()
        && unsafe { object_type_id(ptr) == crate::TYPE_ID_FOREIGN }
    {
        let object = std::ptr::with_exposed_provenance_mut(unsafe {
            crate::object::foreign::foreign_ptr_from_obj(ptr)
        });
        return match unsafe {
            molt_cpython_abi::api::buffer::with_buffer_descriptor(object, |view| {
                crate::object::memoryview::collect_bytes_from_descriptor(py, view)
            })
        } {
            Ok(Some(bytes)) => Some((bytes, None)),
            Ok(None) => None, // The runtime collector set its own error.
            Err(molt_cpython_abi::ErrorIndicatorSet) => {
                crate::cpython_abi_hooks::propagate_native_failure(
                    py,
                    "native byte buffer acquisition",
                );
                None
            }
        };
    }
    let view = molt_memoryview_new_attached_body(py, source);
    if exception_pending(py) {
        dec_ref_bits(py, view);
        return None;
    }
    let ptr = obj_from_bits(view).as_ptr()?;
    let owner = PtrDropGuard::new(py, ptr);
    let bytes = unsafe { memoryview_collect_bytes(ptr) };
    let Some(bytes) = bytes else {
        if !exception_pending(py) {
            raise_exception::<()>(
                py,
                BuiltinExc::BufferError,
                "invalid constructor buffer geometry",
            );
        }
        return None;
    };
    Some((bytes, Some(owner)))
}

/// C object conversion shares the constructor's special/buffer/iterable owner,
/// but PyObject_Bytes never interprets an index-only value as a byte count.
pub(crate) fn bytes_from_object(py: &PyToken<'_>, bits: u64, special: bool) -> u64 {
    bytes_from_obj_impl(py, bits, BytesCtorKind::Bytes, false, special)
}

fn bytes_from_obj_impl(
    py: &PyToken<'_>,
    bits: u64,
    kind: BytesCtorKind,
    allow_count: bool,
    special: bool,
) -> u64 {
    if special && matches!(kind, BytesCtorKind::Bytes) {
        let method = match unsafe {
            crate::builtins::attr::lookup_special_method(py, bits, crate::NameId::DunderBytes)
                .into_result()
        } {
            Ok(method) => method,
            Err(()) => return MoltObject::none().bits(),
        };
        if let Some(method) = method {
            let result = unsafe { call_callable0(py, method) };
            dec_ref_bits(py, method);
            if exception_pending(py) {
                dec_ref_bits(py, result);
                return MoltObject::none().bits();
            }
            let valid = obj_from_bits(result).as_ptr().is_some_and(|ptr| unsafe {
                object_type_id(ptr) == TYPE_ID_BYTES
                    || (object_type_id(ptr) == crate::TYPE_ID_FOREIGN
                        && molt_cpython_abi::api::strings::PyBytes_Check(
                            std::ptr::with_exposed_provenance_mut(
                                crate::object::foreign::foreign_ptr_from_obj(ptr),
                            ),
                        ) != 0)
            });
            if valid {
                return result;
            }
            let message = crate::builtins::classes::slot_result_type_error(
                py,
                molt_cpython_abi::slot_result::SlotResult::Bytes,
                bits,
                result,
            );
            let failure = crate::builtins::exceptions::raise_exception_bytes::<u64>(
                py,
                BuiltinExc::TypeError,
                &message,
            );
            dec_ref_bits(py, result);
            return failure;
        }
    }
    if obj_from_bits(bits)
        .as_ptr()
        .is_some_and(|ptr| unsafe { object_type_id(ptr) == TYPE_ID_STRING })
    {
        if allow_count {
            return raise_exception::<_>(
                py,
                BuiltinExc::TypeError,
                "string argument without an encoding",
            );
        }
        let name = object_type_name(py, TypeNameForm::TpName200, bits);
        return raise_exception::<_>(
            py,
            BuiltinExc::TypeError,
            &format!("cannot convert '{name}' object to bytes"),
        );
    }
    if allow_count {
        match byte_count(py, bits) {
            Ok(Some(count)) => return bytes_from_count(py, count, kind),
            Ok(None) => {}
            Err(()) => return MoltObject::none().bits(),
        }
    }
    let supported = match crate::object::buffer_exports::supports_buffer(py, bits) {
        Ok(supported) => supported,
        Err(_) => return MoltObject::none().bits(),
    };
    let bytes = if supported {
        let Some((bytes, _export)) = byte_buffer(py, bits) else {
            return MoltObject::none().bits();
        };
        bytes
    } else if obj_from_bits(bits)
        .as_ptr()
        .is_some_and(|ptr| unsafe { object_type_id(ptr) == crate::TYPE_ID_FOREIGN })
    {
        let Some(bytes) = native_bytes_iterable(py, bits, kind) else {
            return MoltObject::none().bits();
        };
        bytes
    } else {
        let Some(mut iter) = bytes_constructor_iter(py, bits, kind) else {
            return MoltObject::none().bits();
        };
        let capacity = if matches!(kind, BytesCtorKind::Bytes) {
            let Some(hint) = crate::object::iterable::length_hint(py, bits) else {
                return MoltObject::none().bits();
            };
            hint
        } else {
            0
        };
        let Some(bytes) = bytes_collect_from_iter(py, &mut iter, kind, capacity) else {
            return MoltObject::none().bits();
        };
        bytes
    };
    let ptr = match kind {
        BytesCtorKind::Bytes => alloc_bytes(py, &bytes),
        BytesCtorKind::Bytearray => alloc_bytearray(py, &bytes),
    };
    if ptr.is_null() {
        MoltObject::none().bits()
    } else {
        MoltObject::from_ptr(ptr).bits()
    }
}

/// bytearray.__init__ is an in-place transaction with CPython's partial mutation
/// semantics: argument parsing precedes clearing; conversion/iteration follows
/// clearing; each callback ends before reloading current length and storage.
pub(crate) fn bytearray_init_from_arguments(
    py: &PyToken<'_>,
    receiver: u64,
    bound: [Option<u64>; 3],
) -> u64 {
    let Some(ptr) = obj_from_bits(receiver)
        .as_ptr()
        .filter(|&ptr| unsafe { object_type_id(ptr) == TYPE_ID_BYTEARRAY })
    else {
        return raise_exception::<_>(
            py,
            BuiltinExc::TypeError,
            "descriptor '__init__' requires a 'bytearray' object",
        );
    };
    if unsafe { bytearray_mutate(py, ptr, 0, |bytes| bytes.clear()) }.is_none() {
        return MoltObject::none().bits();
    }
    let Some(source) = bound[0] else {
        if bound[1].is_some() || bound[2].is_some() {
            return raise_exception::<_>(
                py,
                BuiltinExc::TypeError,
                if bound[1].is_some() {
                    "encoding without a string argument"
                } else {
                    "errors without a string argument"
                },
            );
        }
        return MoltObject::none().bits();
    };
    let string = obj_from_bits(source)
        .as_ptr()
        .is_some_and(|ptr| unsafe { object_type_id(ptr) == TYPE_ID_STRING });
    if string {
        let Some(encoding) = bound[1] else {
            return raise_exception::<_>(
                py,
                BuiltinExc::TypeError,
                "string argument without an encoding",
            );
        };
        let encoded = molt_bytes_from_str_attached_body(
            py,
            source,
            encoding,
            bound[2].unwrap_or_else(|| missing_bits(py)),
        );
        if exception_pending(py) {
            dec_ref_bits(py, encoded);
            return MoltObject::none().bits();
        }
        let _result = molt_bytearray_extend_attached_body(py, receiver, encoded);
        dec_ref_bits(py, encoded);
        return MoltObject::none().bits();
    }
    if bound[1].is_some() || bound[2].is_some() {
        return raise_exception::<_>(
            py,
            BuiltinExc::TypeError,
            if bound[1].is_some() {
                "encoding without a string argument"
            } else {
                "errors without a string argument"
            },
        );
    }
    match byte_count(py, source) {
        Ok(Some(count)) => {
            if count != 0 {
                unsafe {
                    bytearray_mutate(py, ptr, count, |bytes| {
                        bytes.resize(count, 0);
                        bytes.fill(0);
                    });
                }
            }
            return MoltObject::none().bits();
        }
        Ok(None) => {}
        Err(()) => return MoltObject::none().bits(),
    }
    let supported = match crate::object::buffer_exports::supports_buffer(py, source) {
        Ok(supported) => supported,
        Err(_) => return MoltObject::none().bits(),
    };
    if supported {
        let Some((bytes, _export)) = byte_buffer(py, source) else {
            return MoltObject::none().bits();
        };
        unsafe {
            bytearray_mutate(py, ptr, bytes.len(), |target| {
                target.clear();
                target.extend_from_slice(&bytes);
            });
        }
        return MoltObject::none().bits();
    }
    if let Some(sequence) = obj_from_bits(source).as_ptr()
        && unsafe {
            matches!(object_type_id(sequence), TYPE_ID_LIST | TYPE_ID_TUPLE)
                && crate::object::iterable::builtin_receiver(py, sequence)
        }
    {
        let Some(items) = (unsafe {
            crate::object::seq_access::snapshot(
                py,
                sequence,
                "bytearray constructor snapshot failed",
            )
        }) else {
            return MoltObject::none().bits();
        };
        if unsafe { bytearray_mutate(py, ptr, items.len(), |bytes| bytes.resize(items.len(), 0)) }
            .is_none()
        {
            return MoltObject::none().bits();
        }
        let mut complete = true;
        for (index, &item) in items.iter().enumerate() {
            if type_of_bits(py, item) != builtin_classes(py).int {
                complete = false;
                break;
            }
            let Some(value) = bytes_item_to_u8(py, item, BytesCtorKind::Bytearray) else {
                // 3.14+ empties the presized storage when an exact int is out
                // of range; 3.12 and 3.13 keep the presized length.
                if crate::object::ops_sys::runtime_target_at_least(py, 3, 14) {
                    unsafe {
                        bytearray_mutate(py, ptr, 0, |bytes| bytes.clear());
                    }
                }
                return MoltObject::none().bits();
            };
            unsafe {
                bytearray_mutate(py, ptr, items.len(), |bytes| bytes[index] = value);
            }
        }
        if complete {
            return MoltObject::none().bits();
        }
        // The optimization owns no source snapshot across Python callbacks.
        drop(items);
        if unsafe { bytearray_mutate(py, ptr, 0, |bytes| bytes.clear()) }.is_none() {
            return MoltObject::none().bits();
        }
    }
    let Some(mut iter) = bytes_constructor_iter(py, source, BytesCtorKind::Bytearray) else {
        return MoltObject::none().bits();
    };
    while let Ok(Some(item)) = iter.next() {
        let value = bytes_item_to_u8(py, item, BytesCtorKind::Bytearray);
        dec_ref_bits(py, item);
        let Some(value) = value else {
            break;
        };
        let Some(len) = (unsafe { bytearray_len(ptr) }).checked_add(1) else {
            raise_exception::<()>(py, BuiltinExc::MemoryError, "bytearray allocation failed");
            break;
        };
        if unsafe { bytearray_mutate(py, ptr, len, |bytes| bytes.push(value)) }.is_none() {
            break;
        }
    }
    MoltObject::none().bits()
}

fn bytes_from_str_impl(
    _py: &PyToken<'_>,
    src_bits: u64,
    encoding_bits: u64,
    errors_bits: u64,
    kind: BytesCtorKind,
) -> u64 {
    // An omitted argument arrives as `missing`; an explicit None is a value
    // of the wrong type, named by value as Argument Clinic names it.
    let missing = missing_bits(_py);
    let codec_arg = |bits: u64, arg: &str| -> Result<Option<String>, u64> {
        if bits == missing {
            return Ok(None);
        }
        let label = kind.argument_label(arg);
        crate::object::ops_string::utf8_argument(_py, bits, &label, "str")
            .map(Some)
            .ok_or(MoltObject::none().bits())
    };
    let encoding = match codec_arg(encoding_bits, "encoding") {
        Ok(encoding) => encoding,
        Err(raised) => return raised,
    };
    let errors = match codec_arg(errors_bits, "errors") {
        Ok(errors) => errors,
        Err(raised) => return raised,
    };
    let src_obj = obj_from_bits(src_bits);
    let Some(src_ptr) = src_obj.as_ptr() else {
        if encoding.is_some() {
            return raise_exception::<_>(
                _py,
                BuiltinExc::TypeError,
                "encoding without a string argument",
            );
        }
        if errors.is_some() {
            return raise_exception::<_>(
                _py,
                BuiltinExc::TypeError,
                "errors without a string argument",
            );
        }
        return MoltObject::none().bits();
    };
    unsafe {
        if object_type_id(src_ptr) != TYPE_ID_STRING {
            if encoding.is_some() {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::TypeError,
                    "encoding without a string argument",
                );
            }
            if errors.is_some() {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::TypeError,
                    "errors without a string argument",
                );
            }
            return MoltObject::none().bits();
        }
    }
    let Some(encoding) = encoding else {
        return raise_exception::<_>(
            _py,
            BuiltinExc::TypeError,
            "string argument without an encoding",
        );
    };
    let bytes = unsafe { std::slice::from_raw_parts(string_bytes(src_ptr), string_len(src_ptr)) };
    use crate::builtins::codec_registry::{self, Direction};
    let encoded;
    let out = match crate::object::ops_encoding::normalize_encoding(&encoding) {
        Some(codec) => {
            let errors = errors.as_deref().unwrap_or("strict");
            match crate::builtins::codecs::encode_text(_py, src_bits, codec, errors, bytes) {
                Ok(bytes) => bytes,
                Err(error) => {
                    error.raise::<()>(_py, src_bits);
                    codec_registry::note_native_failure(_py, Direction::Encode, &encoding);
                    return MoltObject::none().bits();
                }
            }
        }
        None => {
            let given = errors.is_some().then_some(errors_bits);
            match codec_registry::encode_text(_py, src_bits, &encoding, given) {
                Ok(bits) => encoded = crate::builtins::exceptions::ExceptionValue::adopt(_py, bits),
                Err(_) => return MoltObject::none().bits(),
            }
            let bytes = unsafe { bytes_like_slice(crate::ptr_from_bits(encoded.bits())) };
            std::borrow::Cow::Borrowed(bytes.unwrap_or_default())
        }
    };
    let out_ptr = match kind {
        BytesCtorKind::Bytes => alloc_bytes(_py, &out),
        BytesCtorKind::Bytearray => alloc_bytearray(_py, &out),
    };
    if out_ptr.is_null() {
        return MoltObject::none().bits();
    }
    MoltObject::from_ptr(out_ptr).bits()
}

pub(crate) fn molt_bytes_from_obj_attached_body(_py: &crate::PyToken<'_>, bits: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        bytes_from_obj_impl(_py, bits, BytesCtorKind::Bytes, true, true)
    })
}

pub(crate) fn molt_bytearray_from_obj_attached_body(_py: &crate::PyToken<'_>, bits: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        bytes_from_obj_impl(_py, bits, BytesCtorKind::Bytearray, true, true)
    })
}

pub(crate) fn molt_bytes_from_str_attached_body(
    _py: &crate::PyToken<'_>,
    src_bits: u64,
    encoding_bits: u64,
    errors_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        bytes_from_str_impl(
            _py,
            src_bits,
            encoding_bits,
            errors_bits,
            BytesCtorKind::Bytes,
        )
    })
}

pub(crate) fn molt_bytearray_from_str_attached_body(
    _py: &crate::PyToken<'_>,
    src_bits: u64,
    encoding_bits: u64,
    errors_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        bytes_from_str_impl(
            _py,
            src_bits,
            encoding_bits,
            errors_bits,
            BytesCtorKind::Bytearray,
        )
    })
}

include!("../attached_exports_generated/object/ops_bytes.rs");

#[cfg(test)]
mod kernel_tests {
    use super::*;

    #[test]
    fn the_hex_kernel_matches_its_scalar_twin() {
        // Each digit class, in the high and in the low half.
        crate::kernel_cases::for_each_case(&[0x00, 0x9a, 0xa9, 0xff], |_, bytes| {
            let digits = bytes_hex_string(bytes, None, 1);
            assert!(
                digits
                    .bytes()
                    .eq(bytes.iter().copied().flat_map(hex_digits)),
                "{bytes:x?} {digits}"
            );
        });
        for byte in 0..=u8::MAX {
            let block = std::array::from_fn(|index| byte.wrapping_add(index as u8 * 17));
            let digits = |kernel: fn(&[u8; 16], &mut HexDigits)| {
                let mut digits = [std::mem::MaybeUninit::new(0); 32];
                kernel(&block, &mut digits);
                // SAFETY: the array started as zeros.
                digits.map(|digit| unsafe { digit.assume_init() })
            };
            assert_eq!(digits(hex_block), digits(hex_block_scalar));
        }
    }
}
