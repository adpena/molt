//! Asyncio socket wrapper futures.
//!
//! Owns socket reader/sock_* future payload layouts, polling state machines,
//! and drop hooks. Shared IO wait/error helpers stay in generators_async_io.rs.

use super::*;
use crate::BuiltinExc;
use molt_codegen_abi::IoEvents;
use molt_codegen_abi::{
    AsyncSocketAcceptPayload, AsyncSocketConnectPayload, AsyncSocketReaderReadPayload,
    AsyncSocketReaderReadlinePayload, AsyncSocketReceiveIntoPayload, AsyncSocketReceivePayload,
    AsyncSocketSendAllPayload, AsyncSocketSendToPayload,
};

/// # Safety
/// - `reader_bits` must be a valid socket-reader handle.
pub(crate) fn molt_asyncio_socket_reader_read_new_attached_body(
    _py: &crate::PyToken<'_>,
    reader_bits: u64,
    n_bits: u64,
    fd_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let obj_bits = molt_future_new_attached_body(
            _py,
            asyncio_socket_reader_read_poll_fn_addr(),
            (AsyncSocketReaderReadPayload::BYTES) as u64,
        );
        if obj_from_bits(obj_bits).is_none() {
            return obj_bits;
        }
        let Some(obj_ptr) = resolve_obj_ptr(obj_bits) else {
            return MoltObject::none().bits();
        };
        let payload_ptr = obj_ptr.cast::<AsyncSocketReaderReadPayload>();
        unsafe {
            payload_ptr.write(AsyncSocketReaderReadPayload {
                reader: reader_bits,
                n: n_bits,
                fd: fd_bits,
                wait: MoltObject::none().bits(),
            });
        }
        inc_ref_bits(_py, reader_bits);
        inc_ref_bits(_py, n_bits);
        inc_ref_bits(_py, fd_bits);
        obj_bits
    })
}

/// # Safety
/// - `obj_bits` must be a valid pointer to a socket-reader read wrapper future.
pub(crate) unsafe fn molt_asyncio_socket_reader_read_poll_attached_body(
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
            if payload_bytes < AsyncSocketReaderReadPayload::BYTES {
                return raise_exception::<i64>(
                    _py,
                    BuiltinExc::RuntimeError,
                    "invalid socket_reader_read payload",
                );
            }
            let payload_ptr = obj_ptr.cast::<AsyncSocketReaderReadPayload>();
            let reader_bits = (*payload_ptr).reader;
            let n_bits = (*payload_ptr).n;
            let out_bits = molt_socket_reader_read_attached_body(_py, reader_bits, n_bits);
            if out_bits as i64 != pending_bits_i64() {
                asyncio_release_payload(
                    _py,
                    (&mut *payload_ptr).take_owned(MoltObject::none().bits()),
                );
                return out_bits as i64;
            }
            let fd_bits = (*payload_ptr).fd;
            asyncio_pending_with_wait(
                _py,
                obj_ptr,
                AsyncSocketReaderReadPayload::WAIT,
                fd_bits,
                boxed_io_events(IoEvents::READ),
            )
        })
    }
}

/// # Safety
/// - `reader_bits` must be a valid socket-reader handle.
pub(crate) fn molt_asyncio_socket_reader_readline_new_attached_body(
    _py: &crate::PyToken<'_>,
    reader_bits: u64,
    fd_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let obj_bits = molt_future_new_attached_body(
            _py,
            asyncio_socket_reader_readline_poll_fn_addr(),
            (AsyncSocketReaderReadlinePayload::BYTES) as u64,
        );
        if obj_from_bits(obj_bits).is_none() {
            return obj_bits;
        }
        let Some(obj_ptr) = resolve_obj_ptr(obj_bits) else {
            return MoltObject::none().bits();
        };
        let payload_ptr = obj_ptr.cast::<AsyncSocketReaderReadlinePayload>();
        unsafe {
            payload_ptr.write(AsyncSocketReaderReadlinePayload {
                reader: reader_bits,
                fd: fd_bits,
                wait: MoltObject::none().bits(),
            });
        }
        inc_ref_bits(_py, reader_bits);
        inc_ref_bits(_py, fd_bits);
        obj_bits
    })
}

/// # Safety
/// - `obj_bits` must be a valid pointer to a socket-reader readline wrapper future.
pub(crate) unsafe fn molt_asyncio_socket_reader_readline_poll_attached_body(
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
            if payload_bytes < AsyncSocketReaderReadlinePayload::BYTES {
                return raise_exception::<i64>(
                    _py,
                    BuiltinExc::RuntimeError,
                    "invalid socket_reader_readline payload",
                );
            }
            let payload_ptr = obj_ptr.cast::<AsyncSocketReaderReadlinePayload>();
            let reader_bits = (*payload_ptr).reader;
            let out_bits = molt_socket_reader_readline_attached_body(_py, reader_bits);
            if out_bits as i64 != pending_bits_i64() {
                asyncio_release_payload(
                    _py,
                    (&mut *payload_ptr).take_owned(MoltObject::none().bits()),
                );
                return out_bits as i64;
            }
            let fd_bits = (*payload_ptr).fd;
            asyncio_pending_with_wait(
                _py,
                obj_ptr,
                AsyncSocketReaderReadlinePayload::WAIT,
                fd_bits,
                boxed_io_events(IoEvents::READ),
            )
        })
    }
}

/// # Safety
/// - `sock_bits` must be a valid socket object.
pub(crate) fn molt_asyncio_sock_recv_new_attached_body(
    _py: &crate::PyToken<'_>,
    sock_bits: u64,
    size_bits: u64,
    fd_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let obj_bits = molt_future_new_attached_body(
            _py,
            asyncio_sock_recv_poll_fn_addr(),
            (AsyncSocketReceivePayload::BYTES) as u64,
        );
        if obj_from_bits(obj_bits).is_none() {
            return obj_bits;
        }
        let Some(obj_ptr) = resolve_obj_ptr(obj_bits) else {
            return MoltObject::none().bits();
        };
        let payload_ptr = obj_ptr.cast::<AsyncSocketReceivePayload>();
        unsafe {
            payload_ptr.write(AsyncSocketReceivePayload {
                sock: sock_bits,
                size: size_bits,
                fd: fd_bits,
                wait: MoltObject::none().bits(),
            });
        }
        inc_ref_bits(_py, sock_bits);
        inc_ref_bits(_py, size_bits);
        inc_ref_bits(_py, fd_bits);
        obj_bits
    })
}

/// # Safety
/// - `obj_bits` must be a valid pointer to a socket recv wrapper future.
pub(crate) unsafe fn molt_asyncio_sock_recv_poll_attached_body(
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
            if payload_bytes < AsyncSocketReceivePayload::BYTES {
                return raise_exception::<i64>(
                    _py,
                    BuiltinExc::RuntimeError,
                    "invalid asyncio sock_recv payload",
                );
            }
            let payload_ptr = obj_ptr.cast::<AsyncSocketReceivePayload>();
            let sock_bits = (*payload_ptr).sock;
            let size_bits = (*payload_ptr).size;
            let flags_bits = MoltObject::from_int(asyncio_msg_dontwait()).bits();
            let out_bits =
                asyncio_call_method2(_py, sock_bits, crate::NameId::Recv, size_bits, flags_bits);
            if exception_pending(_py) {
                let exc_bits = asyncio_take_pending_exception_bits(_py);
                let errno = asyncio_oserror_errno_from_exception(_py, exc_bits).unwrap_or(i64::MIN);
                if errno != i64::MIN && asyncio_retryable_socket_errno(errno) {
                    dec_ref_bits(_py, exc_bits);
                    let fd_bits = (*payload_ptr).fd;
                    return asyncio_pending_with_wait(
                        _py,
                        obj_ptr,
                        AsyncSocketReceivePayload::WAIT,
                        fd_bits,
                        boxed_io_events(IoEvents::READ),
                    );
                }
                let raised = molt_raise_attached_body(_py, exc_bits);
                dec_ref_bits(_py, exc_bits);
                return raised as i64;
            }
            asyncio_release_payload(
                _py,
                (&mut *payload_ptr).take_owned(MoltObject::none().bits()),
            );
            out_bits as i64
        })
    }
}

/// # Safety
/// - `sock_bits` must be a valid socket object.
pub(crate) fn molt_asyncio_sock_recv_into_new_attached_body(
    _py: &crate::PyToken<'_>,
    sock_bits: u64,
    buf_bits: u64,
    nbytes_bits: u64,
    fd_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let obj_bits = molt_future_new_attached_body(
            _py,
            asyncio_sock_recv_into_poll_fn_addr(),
            (AsyncSocketReceiveIntoPayload::BYTES) as u64,
        );
        if obj_from_bits(obj_bits).is_none() {
            return obj_bits;
        }
        let Some(obj_ptr) = resolve_obj_ptr(obj_bits) else {
            return MoltObject::none().bits();
        };
        let payload_ptr = obj_ptr.cast::<AsyncSocketReceiveIntoPayload>();
        unsafe {
            payload_ptr.write(AsyncSocketReceiveIntoPayload {
                sock: sock_bits,
                buf: buf_bits,
                nbytes: nbytes_bits,
                fd: fd_bits,
                wait: MoltObject::none().bits(),
            });
        }
        inc_ref_bits(_py, sock_bits);
        inc_ref_bits(_py, buf_bits);
        inc_ref_bits(_py, nbytes_bits);
        inc_ref_bits(_py, fd_bits);
        obj_bits
    })
}

/// # Safety
/// - `obj_bits` must be a valid pointer to a socket recv_into wrapper future.
pub(crate) unsafe fn molt_asyncio_sock_recv_into_poll_attached_body(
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
            if payload_bytes < AsyncSocketReceiveIntoPayload::BYTES {
                return raise_exception::<i64>(
                    _py,
                    BuiltinExc::RuntimeError,
                    "invalid asyncio sock_recv_into payload",
                );
            }
            let payload_ptr = obj_ptr.cast::<AsyncSocketReceiveIntoPayload>();
            let sock_bits = (*payload_ptr).sock;
            let buf_bits = (*payload_ptr).buf;
            let nbytes_bits = (*payload_ptr).nbytes;
            let flags_bits = MoltObject::from_int(asyncio_msg_dontwait()).bits();
            let out_bits = asyncio_call_method3(
                _py,
                sock_bits,
                crate::NameId::RecvInto,
                buf_bits,
                nbytes_bits,
                flags_bits,
            );
            if exception_pending(_py) {
                let exc_bits = asyncio_take_pending_exception_bits(_py);
                let errno = asyncio_oserror_errno_from_exception(_py, exc_bits).unwrap_or(i64::MIN);
                if errno != i64::MIN && asyncio_retryable_socket_errno(errno) {
                    dec_ref_bits(_py, exc_bits);
                    let fd_bits = (*payload_ptr).fd;
                    return asyncio_pending_with_wait(
                        _py,
                        obj_ptr,
                        AsyncSocketReceiveIntoPayload::WAIT,
                        fd_bits,
                        boxed_io_events(IoEvents::READ),
                    );
                }
                let raised = molt_raise_attached_body(_py, exc_bits);
                dec_ref_bits(_py, exc_bits);
                return raised as i64;
            }
            asyncio_release_payload(
                _py,
                (&mut *payload_ptr).take_owned(MoltObject::none().bits()),
            );
            out_bits as i64
        })
    }
}

/// # Safety
/// - `sock_bits` must be a valid socket object.
pub(crate) fn molt_asyncio_sock_sendall_new_attached_body(
    _py: &crate::PyToken<'_>,
    sock_bits: u64,
    data_bits: u64,
    fd_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let data_len_bits = molt_len_attached_body(_py, data_bits);
        if exception_pending(_py) {
            return data_len_bits;
        }
        let data_len = to_i64(obj_from_bits(data_len_bits)).unwrap_or(-1);
        if data_len < 0 {
            if !obj_from_bits(data_len_bits).is_none() {
                dec_ref_bits(_py, data_len_bits);
            }
            return raise_exception::<u64>(_py, BuiltinExc::TypeError, "invalid sendall payload");
        }
        let obj_bits = molt_future_new_attached_body(
            _py,
            asyncio_sock_sendall_poll_fn_addr(),
            (AsyncSocketSendAllPayload::BYTES) as u64,
        );
        if obj_from_bits(obj_bits).is_none() {
            if !obj_from_bits(data_len_bits).is_none() {
                dec_ref_bits(_py, data_len_bits);
            }
            return obj_bits;
        }
        let Some(obj_ptr) = resolve_obj_ptr(obj_bits) else {
            if !obj_from_bits(data_len_bits).is_none() {
                dec_ref_bits(_py, data_len_bits);
            }
            return MoltObject::none().bits();
        };
        let total_bits = MoltObject::from_int(0).bits();
        let payload_ptr = obj_ptr.cast::<AsyncSocketSendAllPayload>();
        unsafe {
            payload_ptr.write(AsyncSocketSendAllPayload {
                sock: sock_bits,
                data: data_bits,
                total: total_bits,
                dlen: data_len_bits,
                fd: fd_bits,
                wait: MoltObject::none().bits(),
            });
        }
        inc_ref_bits(_py, sock_bits);
        inc_ref_bits(_py, data_bits);
        inc_ref_bits(_py, total_bits);
        inc_ref_bits(_py, data_len_bits);
        inc_ref_bits(_py, fd_bits);
        dec_ref_bits(_py, data_len_bits);
        obj_bits
    })
}

/// # Safety
/// - `obj_bits` must be a valid pointer to a socket sendall wrapper future.
pub(crate) unsafe fn molt_asyncio_sock_sendall_poll_attached_body(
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
            if payload_bytes < AsyncSocketSendAllPayload::BYTES {
                return raise_exception::<i64>(
                    _py,
                    BuiltinExc::RuntimeError,
                    "invalid asyncio sock_sendall payload",
                );
            }
            let payload_ptr = obj_ptr.cast::<AsyncSocketSendAllPayload>();
            let sock_bits = (*payload_ptr).sock;
            let data_bits = (*payload_ptr).data;
            let data_len = to_i64(obj_from_bits((*payload_ptr).dlen)).unwrap_or(0);

            for _ in 0..8 {
                let total_bits = (*payload_ptr).total;
                let total = to_i64(obj_from_bits(total_bits)).unwrap_or(0);
                if total >= data_len {
                    asyncio_release_payload(
                        _py,
                        (&mut *payload_ptr).take_owned(MoltObject::none().bits()),
                    );
                    return MoltObject::none().bits() as i64;
                }

                let slice_bits = molt_slice_new_attached_body(
                    _py,
                    total_bits,
                    MoltObject::none().bits(),
                    MoltObject::none().bits(),
                );
                if obj_from_bits(slice_bits).is_none() {
                    return slice_bits as i64;
                }
                let tail_bits = molt_getitem_method_attached_body(_py, data_bits, slice_bits);
                dec_ref_bits(_py, slice_bits);
                if exception_pending(_py) {
                    if !obj_from_bits(tail_bits).is_none() {
                        dec_ref_bits(_py, tail_bits);
                    }
                    return tail_bits as i64;
                }

                let flags_bits = MoltObject::from_int(asyncio_msg_dontwait()).bits();
                let out_bits = asyncio_call_method2(
                    _py,
                    sock_bits,
                    crate::NameId::Send,
                    tail_bits,
                    flags_bits,
                );
                dec_ref_bits(_py, tail_bits);
                if exception_pending(_py) {
                    let exc_bits = asyncio_take_pending_exception_bits(_py);
                    let errno =
                        asyncio_oserror_errno_from_exception(_py, exc_bits).unwrap_or(i64::MIN);
                    if errno != i64::MIN && asyncio_retryable_socket_errno(errno) {
                        dec_ref_bits(_py, exc_bits);
                        let fd_bits = (*payload_ptr).fd;
                        return asyncio_pending_with_wait(
                            _py,
                            obj_ptr,
                            AsyncSocketSendAllPayload::WAIT,
                            fd_bits,
                            boxed_io_events(IoEvents::WRITE),
                        );
                    }
                    let raised = molt_raise_attached_body(_py, exc_bits);
                    dec_ref_bits(_py, exc_bits);
                    return raised as i64;
                }

                let sent = to_i64(obj_from_bits(out_bits)).unwrap_or(-1);
                dec_ref_bits(_py, out_bits);
                if sent <= 0 {
                    let fd_bits = (*payload_ptr).fd;
                    return asyncio_pending_with_wait(
                        _py,
                        obj_ptr,
                        AsyncSocketSendAllPayload::WAIT,
                        fd_bits,
                        boxed_io_events(IoEvents::WRITE),
                    );
                }

                let new_total = total.saturating_add(sent);
                crate::object::payload_refs::store_owned(
                    _py,
                    obj_ptr,
                    AsyncSocketSendAllPayload::TOTAL_OFFSET,
                    MoltObject::from_int(new_total).bits(),
                );
                if new_total >= data_len {
                    asyncio_release_payload(
                        _py,
                        (&mut *payload_ptr).take_owned(MoltObject::none().bits()),
                    );
                    return MoltObject::none().bits() as i64;
                }
            }

            let fd_bits = (*payload_ptr).fd;
            asyncio_pending_with_wait(
                _py,
                obj_ptr,
                AsyncSocketSendAllPayload::WAIT,
                fd_bits,
                boxed_io_events(IoEvents::WRITE),
            )
        })
    }
}

/// # Safety
/// - `sock_bits` must be a valid socket object.
pub(crate) fn molt_asyncio_sock_recvfrom_new_attached_body(
    _py: &crate::PyToken<'_>,
    sock_bits: u64,
    size_bits: u64,
    fd_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let obj_bits = molt_future_new_attached_body(
            _py,
            asyncio_sock_recvfrom_poll_fn_addr(),
            (AsyncSocketReceivePayload::BYTES) as u64,
        );
        if obj_from_bits(obj_bits).is_none() {
            return obj_bits;
        }
        let Some(obj_ptr) = resolve_obj_ptr(obj_bits) else {
            return MoltObject::none().bits();
        };
        let payload_ptr = obj_ptr.cast::<AsyncSocketReceivePayload>();
        unsafe {
            payload_ptr.write(AsyncSocketReceivePayload {
                sock: sock_bits,
                size: size_bits,
                fd: fd_bits,
                wait: MoltObject::none().bits(),
            });
        }
        inc_ref_bits(_py, sock_bits);
        inc_ref_bits(_py, size_bits);
        inc_ref_bits(_py, fd_bits);
        obj_bits
    })
}

/// # Safety
/// - `obj_bits` must be a valid pointer to a socket recvfrom wrapper future.
pub(crate) unsafe fn molt_asyncio_sock_recvfrom_poll_attached_body(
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
            if payload_bytes < AsyncSocketReceivePayload::BYTES {
                return raise_exception::<i64>(
                    _py,
                    BuiltinExc::RuntimeError,
                    "invalid asyncio sock_recvfrom payload",
                );
            }
            let payload_ptr = obj_ptr.cast::<AsyncSocketReceivePayload>();
            let sock_bits = (*payload_ptr).sock;
            let size_bits = (*payload_ptr).size;
            let flags_bits = MoltObject::from_int(asyncio_msg_dontwait()).bits();
            let out_bits = asyncio_call_method2(
                _py,
                sock_bits,
                crate::NameId::Recvfrom,
                size_bits,
                flags_bits,
            );
            if exception_pending(_py) {
                let exc_bits = asyncio_take_pending_exception_bits(_py);
                let errno = asyncio_oserror_errno_from_exception(_py, exc_bits).unwrap_or(i64::MIN);
                if errno != i64::MIN && asyncio_retryable_socket_errno(errno) {
                    dec_ref_bits(_py, exc_bits);
                    let fd_bits = (*payload_ptr).fd;
                    return asyncio_pending_with_wait(
                        _py,
                        obj_ptr,
                        AsyncSocketReceivePayload::WAIT,
                        fd_bits,
                        boxed_io_events(IoEvents::READ),
                    );
                }
                let raised = molt_raise_attached_body(_py, exc_bits);
                dec_ref_bits(_py, exc_bits);
                return raised as i64;
            }
            asyncio_release_payload(
                _py,
                (&mut *payload_ptr).take_owned(MoltObject::none().bits()),
            );
            out_bits as i64
        })
    }
}

/// # Safety
/// - `sock_bits` must be a valid socket object.
pub(crate) fn molt_asyncio_sock_recvfrom_into_new_attached_body(
    _py: &crate::PyToken<'_>,
    sock_bits: u64,
    buf_bits: u64,
    nbytes_bits: u64,
    fd_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let obj_bits = molt_future_new_attached_body(
            _py,
            asyncio_sock_recvfrom_into_poll_fn_addr(),
            (AsyncSocketReceiveIntoPayload::BYTES) as u64,
        );
        if obj_from_bits(obj_bits).is_none() {
            return obj_bits;
        }
        let Some(obj_ptr) = resolve_obj_ptr(obj_bits) else {
            return MoltObject::none().bits();
        };
        let payload_ptr = obj_ptr.cast::<AsyncSocketReceiveIntoPayload>();
        unsafe {
            payload_ptr.write(AsyncSocketReceiveIntoPayload {
                sock: sock_bits,
                buf: buf_bits,
                nbytes: nbytes_bits,
                fd: fd_bits,
                wait: MoltObject::none().bits(),
            });
        }
        inc_ref_bits(_py, sock_bits);
        inc_ref_bits(_py, buf_bits);
        inc_ref_bits(_py, nbytes_bits);
        inc_ref_bits(_py, fd_bits);
        obj_bits
    })
}

/// # Safety
/// - `obj_bits` must be a valid pointer to a socket recvfrom_into wrapper future.
pub(crate) unsafe fn molt_asyncio_sock_recvfrom_into_poll_attached_body(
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
            if payload_bytes < AsyncSocketReceiveIntoPayload::BYTES {
                return raise_exception::<i64>(
                    _py,
                    BuiltinExc::RuntimeError,
                    "invalid asyncio sock_recvfrom_into payload",
                );
            }
            let payload_ptr = obj_ptr.cast::<AsyncSocketReceiveIntoPayload>();
            let sock_bits = (*payload_ptr).sock;
            let buf_bits = (*payload_ptr).buf;
            let nbytes_bits = (*payload_ptr).nbytes;
            let flags_bits = MoltObject::from_int(asyncio_msg_dontwait()).bits();
            let out_bits = asyncio_call_method3(
                _py,
                sock_bits,
                crate::NameId::RecvfromInto,
                buf_bits,
                nbytes_bits,
                flags_bits,
            );
            if exception_pending(_py) {
                let exc_bits = asyncio_take_pending_exception_bits(_py);
                let errno = asyncio_oserror_errno_from_exception(_py, exc_bits).unwrap_or(i64::MIN);
                if errno != i64::MIN && asyncio_retryable_socket_errno(errno) {
                    dec_ref_bits(_py, exc_bits);
                    let fd_bits = (*payload_ptr).fd;
                    return asyncio_pending_with_wait(
                        _py,
                        obj_ptr,
                        AsyncSocketReceiveIntoPayload::WAIT,
                        fd_bits,
                        boxed_io_events(IoEvents::READ),
                    );
                }
                let raised = molt_raise_attached_body(_py, exc_bits);
                dec_ref_bits(_py, exc_bits);
                return raised as i64;
            }
            asyncio_release_payload(
                _py,
                (&mut *payload_ptr).take_owned(MoltObject::none().bits()),
            );
            out_bits as i64
        })
    }
}

/// # Safety
/// - `sock_bits` must be a valid socket object.
pub(crate) fn molt_asyncio_sock_sendto_new_attached_body(
    _py: &crate::PyToken<'_>,
    sock_bits: u64,
    data_bits: u64,
    addr_bits: u64,
    fd_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let obj_bits = molt_future_new_attached_body(
            _py,
            asyncio_sock_sendto_poll_fn_addr(),
            (AsyncSocketSendToPayload::BYTES) as u64,
        );
        if obj_from_bits(obj_bits).is_none() {
            return obj_bits;
        }
        let Some(obj_ptr) = resolve_obj_ptr(obj_bits) else {
            return MoltObject::none().bits();
        };
        let payload_ptr = obj_ptr.cast::<AsyncSocketSendToPayload>();
        unsafe {
            payload_ptr.write(AsyncSocketSendToPayload {
                sock: sock_bits,
                data: data_bits,
                addr: addr_bits,
                fd: fd_bits,
                wait: MoltObject::none().bits(),
            });
        }
        inc_ref_bits(_py, sock_bits);
        inc_ref_bits(_py, data_bits);
        inc_ref_bits(_py, addr_bits);
        inc_ref_bits(_py, fd_bits);
        obj_bits
    })
}

/// # Safety
/// - `obj_bits` must be a valid pointer to a socket sendto wrapper future.
pub(crate) unsafe fn molt_asyncio_sock_sendto_poll_attached_body(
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
            if payload_bytes < AsyncSocketSendToPayload::BYTES {
                return raise_exception::<i64>(
                    _py,
                    BuiltinExc::RuntimeError,
                    "invalid asyncio sock_sendto payload",
                );
            }
            let payload_ptr = obj_ptr.cast::<AsyncSocketSendToPayload>();
            let sock_bits = (*payload_ptr).sock;
            let data_bits = (*payload_ptr).data;
            let addr_bits = (*payload_ptr).addr;
            let flags_bits = MoltObject::from_int(asyncio_msg_dontwait()).bits();
            let out_bits = asyncio_call_method3(
                _py,
                sock_bits,
                crate::NameId::Sendto,
                data_bits,
                flags_bits,
                addr_bits,
            );
            if exception_pending(_py) {
                let exc_bits = asyncio_take_pending_exception_bits(_py);
                let errno = asyncio_oserror_errno_from_exception(_py, exc_bits).unwrap_or(i64::MIN);
                if errno != i64::MIN && asyncio_retryable_socket_errno(errno) {
                    dec_ref_bits(_py, exc_bits);
                    let fd_bits = (*payload_ptr).fd;
                    return asyncio_pending_with_wait(
                        _py,
                        obj_ptr,
                        AsyncSocketSendToPayload::WAIT,
                        fd_bits,
                        boxed_io_events(IoEvents::WRITE),
                    );
                }
                let raised = molt_raise_attached_body(_py, exc_bits);
                dec_ref_bits(_py, exc_bits);
                return raised as i64;
            }
            let sent = to_i64(obj_from_bits(out_bits)).unwrap_or(-1);
            if sent <= 0 {
                dec_ref_bits(_py, out_bits);
                let fd_bits = (*payload_ptr).fd;
                return asyncio_pending_with_wait(
                    _py,
                    obj_ptr,
                    AsyncSocketSendToPayload::WAIT,
                    fd_bits,
                    boxed_io_events(IoEvents::WRITE),
                );
            }
            asyncio_release_payload(
                _py,
                (&mut *payload_ptr).take_owned(MoltObject::none().bits()),
            );
            out_bits as i64
        })
    }
}

/// # Safety
/// - `sock_bits` must be a valid socket object.
pub(crate) fn molt_asyncio_sock_connect_new_attached_body(
    _py: &crate::PyToken<'_>,
    sock_bits: u64,
    addr_bits: u64,
    fd_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let obj_bits = molt_future_new_attached_body(
            _py,
            asyncio_sock_connect_poll_fn_addr(),
            (AsyncSocketConnectPayload::BYTES) as u64,
        );
        if obj_from_bits(obj_bits).is_none() {
            return obj_bits;
        }
        let Some(obj_ptr) = resolve_obj_ptr(obj_bits) else {
            return MoltObject::none().bits();
        };
        let payload_ptr = obj_ptr.cast::<AsyncSocketConnectPayload>();
        unsafe {
            payload_ptr.write(AsyncSocketConnectPayload {
                sock: sock_bits,
                addr: addr_bits,
                fd: fd_bits,
                wait: MoltObject::none().bits(),
            });
        }
        inc_ref_bits(_py, sock_bits);
        inc_ref_bits(_py, addr_bits);
        inc_ref_bits(_py, fd_bits);
        obj_bits
    })
}

/// # Safety
/// - `obj_bits` must be a valid pointer to a socket connect wrapper future.
pub(crate) unsafe fn molt_asyncio_sock_connect_poll_attached_body(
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
            if payload_bytes < AsyncSocketConnectPayload::BYTES {
                return raise_exception::<i64>(
                    _py,
                    BuiltinExc::RuntimeError,
                    "invalid asyncio sock_connect payload",
                );
            }
            let payload_ptr = obj_ptr.cast::<AsyncSocketConnectPayload>();
            let sock_bits = (*payload_ptr).sock;
            let addr_bits = (*payload_ptr).addr;
            let mut allow_immediate_retry = true;
            loop {
                let rc_bits =
                    asyncio_call_method1(_py, sock_bits, crate::NameId::ConnectEx, addr_bits);
                if exception_pending(_py) {
                    let exc_bits = asyncio_take_pending_exception_bits(_py);
                    let errno =
                        asyncio_oserror_errno_from_exception(_py, exc_bits).unwrap_or(i64::MIN);
                    if asyncio_connect_trace_enabled() {
                        eprintln!(
                            "molt async connect: exception errno={} sock=0x{:x}",
                            errno, sock_bits
                        );
                    }
                    if errno != i64::MIN && asyncio_retryable_socket_errno(errno) {
                        dec_ref_bits(_py, exc_bits);
                        if asyncio_socket_is_connected(_py, sock_bits) {
                            if asyncio_connect_trace_enabled() {
                                eprintln!(
                                    "molt async connect: connected-via-getpeername sock=0x{:x}",
                                    sock_bits
                                );
                            }
                            asyncio_release_payload(
                                _py,
                                (&mut *payload_ptr).take_owned(MoltObject::none().bits()),
                            );
                            return MoltObject::none().bits() as i64;
                        }
                        let pending = asyncio_pending_with_connect_retry(
                            _py,
                            obj_ptr,
                            AsyncSocketConnectPayload::WAIT,
                            (*payload_ptr).fd,
                        );
                        if pending == pending_bits_i64()
                            && allow_immediate_retry
                            && obj_from_bits((*payload_ptr).wait).is_none()
                        {
                            allow_immediate_retry = false;
                            continue;
                        }
                        if asyncio_connect_trace_enabled() {
                            eprintln!(
                                "molt async connect: waiting errno={} wait_slot_none={}",
                                errno,
                                obj_from_bits((*payload_ptr).wait).is_none()
                            );
                        }
                        return pending;
                    }
                    let raised = molt_raise_attached_body(_py, exc_bits);
                    dec_ref_bits(_py, exc_bits);
                    return raised as i64;
                }
                let rc = to_i64(obj_from_bits(rc_bits)).unwrap_or(libc::EINVAL as i64);
                dec_ref_bits(_py, rc_bits);
                if asyncio_connect_trace_enabled() {
                    eprintln!("molt async connect: rc={} sock=0x{:x}", rc, sock_bits);
                }
                if rc == 0 || rc == libc::EISCONN as i64 {
                    asyncio_release_payload(
                        _py,
                        (&mut *payload_ptr).take_owned(MoltObject::none().bits()),
                    );
                    return MoltObject::none().bits() as i64;
                }
                if asyncio_retryable_socket_errno(rc) {
                    if asyncio_socket_is_connected(_py, sock_bits) {
                        if asyncio_connect_trace_enabled() {
                            eprintln!(
                                "molt async connect: connected-after-retry sock=0x{:x}",
                                sock_bits
                            );
                        }
                        asyncio_release_payload(
                            _py,
                            (&mut *payload_ptr).take_owned(MoltObject::none().bits()),
                        );
                        return MoltObject::none().bits() as i64;
                    }
                    let pending = asyncio_pending_with_connect_retry(
                        _py,
                        obj_ptr,
                        AsyncSocketConnectPayload::WAIT,
                        (*payload_ptr).fd,
                    );
                    if pending == pending_bits_i64()
                        && allow_immediate_retry
                        && obj_from_bits((*payload_ptr).wait).is_none()
                    {
                        allow_immediate_retry = false;
                        continue;
                    }
                    if asyncio_connect_trace_enabled() {
                        eprintln!(
                            "molt async connect: pending rc={} wait_slot_none={}",
                            rc,
                            obj_from_bits((*payload_ptr).wait).is_none()
                        );
                    }
                    return pending;
                }
                asyncio_release_payload(
                    _py,
                    (&mut *payload_ptr).take_owned(MoltObject::none().bits()),
                );
                return raise_os_error_errno::<i64>(_py, rc, "connect");
            }
        })
    }
}

/// # Safety
/// - `sock_bits` must be a valid socket object.
pub(crate) fn molt_asyncio_sock_accept_new_attached_body(
    _py: &crate::PyToken<'_>,
    sock_bits: u64,
    fd_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let obj_bits = molt_future_new_attached_body(
            _py,
            asyncio_sock_accept_poll_fn_addr(),
            (AsyncSocketAcceptPayload::BYTES) as u64,
        );
        if obj_from_bits(obj_bits).is_none() {
            return obj_bits;
        }
        let Some(obj_ptr) = resolve_obj_ptr(obj_bits) else {
            return MoltObject::none().bits();
        };
        let payload_ptr = obj_ptr.cast::<AsyncSocketAcceptPayload>();
        unsafe {
            payload_ptr.write(AsyncSocketAcceptPayload {
                sock: sock_bits,
                fd: fd_bits,
                wait: MoltObject::none().bits(),
            });
        }
        inc_ref_bits(_py, sock_bits);
        inc_ref_bits(_py, fd_bits);
        obj_bits
    })
}

/// # Safety
/// - `obj_bits` must be a valid pointer to a socket accept wrapper future.
pub(crate) unsafe fn molt_asyncio_sock_accept_poll_attached_body(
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
            if payload_bytes < AsyncSocketAcceptPayload::BYTES {
                return raise_exception::<i64>(
                    _py,
                    BuiltinExc::RuntimeError,
                    "invalid asyncio sock_accept payload",
                );
            }
            let payload_ptr = obj_ptr.cast::<AsyncSocketAcceptPayload>();
            let sock_bits = (*payload_ptr).sock;
            let out_bits = asyncio_call_method0(_py, sock_bits, crate::NameId::Accept);
            if exception_pending(_py) {
                let exc_bits = asyncio_take_pending_exception_bits(_py);
                let errno = asyncio_oserror_errno_from_exception(_py, exc_bits).unwrap_or(i64::MIN);
                if errno != i64::MIN && asyncio_retryable_socket_errno(errno) {
                    dec_ref_bits(_py, exc_bits);
                    let fd_bits = (*payload_ptr).fd;
                    return asyncio_pending_with_wait(
                        _py,
                        obj_ptr,
                        AsyncSocketAcceptPayload::WAIT,
                        fd_bits,
                        boxed_io_events(IoEvents::READ),
                    );
                }
                let raised = molt_raise_attached_body(_py, exc_bits);
                dec_ref_bits(_py, exc_bits);
                return raised as i64;
            }
            asyncio_release_payload(
                _py,
                (&mut *payload_ptr).take_owned(MoltObject::none().bits()),
            );
            out_bits as i64
        })
    }
}

include!("../attached_exports_generated/async_rt/generators_async_socket.rs");
