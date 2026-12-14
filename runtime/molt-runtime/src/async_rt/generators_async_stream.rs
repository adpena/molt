//! Asyncio stream reader/writer wrapper futures.
//!
//! Owns stream payload layouts, polling state machines, buffer helpers,
//! and drop hooks for stream-reader/readline/send-all futures.

use super::*;
use crate::BuiltinExc;
use molt_codegen_abi::IoEvents;
use molt_codegen_abi::{
    AsyncStreamReadPayload, AsyncStreamReadlinePayload, AsyncStreamSendAllPayload,
};

pub(crate) fn molt_asyncio_stream_reader_read_new_attached_body(
    _py: &crate::PyToken<'_>,
    reader_bits: u64,
    n_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let obj_bits = molt_future_new_attached_body(
            _py,
            asyncio_stream_reader_read_poll_fn_addr(),
            (AsyncStreamReadPayload::BYTES) as u64,
        );
        if obj_from_bits(obj_bits).is_none() {
            return obj_bits;
        }
        let Some(obj_ptr) = resolve_obj_ptr(obj_bits) else {
            return MoltObject::none().bits();
        };
        let payload_ptr = obj_ptr.cast::<AsyncStreamReadPayload>();
        unsafe {
            payload_ptr.write(AsyncStreamReadPayload {
                reader: reader_bits,
                n: n_bits,
                wait: MoltObject::none().bits(),
            });
        }
        inc_ref_bits(_py, reader_bits);
        inc_ref_bits(_py, n_bits);
        obj_bits
    })
}

/// # Safety
/// - `obj_bits` must be a valid pointer to a stream-reader read wrapper future.
pub(crate) unsafe fn molt_asyncio_stream_reader_read_poll_attached_body(
    _py: &crate::PyToken<'_>,
    obj_bits: u64,
) -> i64 {
    unsafe {
        crate::with_attached_entry_nopanic!(_py, _py, {
            let obj_ptr = ptr_from_bits(obj_bits);
            if obj_ptr.is_null() {
                return MoltObject::none().bits() as i64;
            }
            let _header = header_from_obj_ptr(obj_ptr);
            let payload_bytes = crate::object::object_payload_size(obj_ptr);
            if payload_bytes < AsyncStreamReadPayload::BYTES {
                return raise_exception::<i64>(
                    _py,
                    BuiltinExc::RuntimeError,
                    "invalid stream_reader_read payload",
                );
            }
            let payload_ptr = obj_ptr.cast::<AsyncStreamReadPayload>();
            let reader_bits = (*payload_ptr).reader;
            let n_bits = (*payload_ptr).n;
            let out_bits = molt_stream_reader_read_attached_body(_py, reader_bits, n_bits);
            if out_bits as i64 != pending_bits_i64() {
                asyncio_release_payload(
                    _py,
                    (&mut *payload_ptr).take_owned(MoltObject::none().bits()),
                );
                return out_bits as i64;
            }
            asyncio_pending_with_wait(
                _py,
                obj_ptr,
                AsyncStreamReadPayload::WAIT,
                MoltObject::none().bits(),
                boxed_io_events(IoEvents::READ),
            )
        })
    }
}

/// # Safety
/// - `reader_bits` must be a valid stream-reader handle.
pub(crate) fn molt_asyncio_stream_reader_readline_new_attached_body(
    _py: &crate::PyToken<'_>,
    reader_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let obj_bits = molt_future_new_attached_body(
            _py,
            asyncio_stream_reader_readline_poll_fn_addr(),
            (AsyncStreamReadlinePayload::BYTES) as u64,
        );
        if obj_from_bits(obj_bits).is_none() {
            return obj_bits;
        }
        let Some(obj_ptr) = resolve_obj_ptr(obj_bits) else {
            return MoltObject::none().bits();
        };
        let payload_ptr = obj_ptr.cast::<AsyncStreamReadlinePayload>();
        unsafe {
            payload_ptr.write(AsyncStreamReadlinePayload {
                reader: reader_bits,
                wait: MoltObject::none().bits(),
            });
        }
        inc_ref_bits(_py, reader_bits);
        obj_bits
    })
}

/// # Safety
/// - `obj_bits` must be a valid pointer to a stream-reader readline wrapper future.
pub(crate) unsafe fn molt_asyncio_stream_reader_readline_poll_attached_body(
    _py: &crate::PyToken<'_>,
    obj_bits: u64,
) -> i64 {
    unsafe {
        crate::with_attached_entry_nopanic!(_py, _py, {
            let obj_ptr = ptr_from_bits(obj_bits);
            if obj_ptr.is_null() {
                return MoltObject::none().bits() as i64;
            }
            let _header = header_from_obj_ptr(obj_ptr);
            let payload_bytes = crate::object::object_payload_size(obj_ptr);
            if payload_bytes < AsyncStreamReadlinePayload::BYTES {
                return raise_exception::<i64>(
                    _py,
                    BuiltinExc::RuntimeError,
                    "invalid stream_reader_readline payload",
                );
            }
            let payload_ptr = obj_ptr.cast::<AsyncStreamReadlinePayload>();
            let reader_bits = (*payload_ptr).reader;
            let out_bits = molt_stream_reader_readline_attached_body(_py, reader_bits);
            if out_bits as i64 != pending_bits_i64() {
                asyncio_release_payload(
                    _py,
                    (&mut *payload_ptr).take_owned(MoltObject::none().bits()),
                );
                return out_bits as i64;
            }
            asyncio_pending_with_wait(
                _py,
                obj_ptr,
                AsyncStreamReadlinePayload::WAIT,
                MoltObject::none().bits(),
                boxed_io_events(IoEvents::READ),
            )
        })
    }
}

/// # Safety
/// - `stream_bits` must be a valid stream handle.
pub(crate) fn molt_asyncio_stream_send_all_new_attached_body(
    _py: &crate::PyToken<'_>,
    stream_bits: u64,
    data_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let obj_bits = molt_future_new_attached_body(
            _py,
            asyncio_stream_send_all_poll_fn_addr(),
            (AsyncStreamSendAllPayload::BYTES) as u64,
        );
        if obj_from_bits(obj_bits).is_none() {
            return obj_bits;
        }
        let Some(obj_ptr) = resolve_obj_ptr(obj_bits) else {
            return MoltObject::none().bits();
        };
        let payload_ptr = obj_ptr.cast::<AsyncStreamSendAllPayload>();
        unsafe {
            payload_ptr.write(AsyncStreamSendAllPayload {
                stream: stream_bits,
                data: data_bits,
                wait: MoltObject::none().bits(),
            });
        }
        inc_ref_bits(_py, stream_bits);
        inc_ref_bits(_py, data_bits);
        obj_bits
    })
}

/// # Safety
/// - `obj_bits` must be a valid pointer to a stream-send wrapper future.
pub(crate) unsafe fn molt_asyncio_stream_send_all_poll_attached_body(
    _py: &crate::PyToken<'_>,
    obj_bits: u64,
) -> i64 {
    unsafe {
        crate::with_attached_entry_nopanic!(_py, _py, {
            let obj_ptr = ptr_from_bits(obj_bits);
            if obj_ptr.is_null() {
                return MoltObject::none().bits() as i64;
            }
            let _header = header_from_obj_ptr(obj_ptr);
            let payload_bytes = crate::object::object_payload_size(obj_ptr);
            if payload_bytes < AsyncStreamSendAllPayload::BYTES {
                return raise_exception::<i64>(
                    _py,
                    BuiltinExc::RuntimeError,
                    "invalid stream_send_all payload",
                );
            }
            let payload_ptr = obj_ptr.cast::<AsyncStreamSendAllPayload>();
            let stream_bits = (*payload_ptr).stream;
            let data_bits = (*payload_ptr).data;
            let out_bits = molt_stream_send_obj_attached_body(_py, stream_bits, data_bits);
            if out_bits as i64 == pending_bits_i64() {
                return asyncio_pending_with_wait(
                    _py,
                    obj_ptr,
                    AsyncStreamSendAllPayload::WAIT,
                    MoltObject::none().bits(),
                    boxed_io_events(IoEvents::READ),
                );
            }
            if exception_pending(_py) {
                asyncio_release_payload(
                    _py,
                    (&mut *payload_ptr).take_owned(MoltObject::none().bits()),
                );
                return out_bits as i64;
            }
            let sent = to_i64(obj_from_bits(out_bits)).unwrap_or(-1);
            if sent == 0 {
                asyncio_release_payload(
                    _py,
                    (&mut *payload_ptr).take_owned(MoltObject::none().bits()),
                );
                return MoltObject::none().bits() as i64;
            }
            asyncio_pending_with_wait(
                _py,
                obj_ptr,
                AsyncStreamSendAllPayload::WAIT,
                MoltObject::none().bits(),
                boxed_io_events(IoEvents::READ),
            )
        })
    }
}

include!("../attached_exports_generated/async_rt/generators_async_stream.rs");
