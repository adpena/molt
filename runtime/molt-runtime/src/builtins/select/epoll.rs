//! Linux owns the interest set. A descriptor number alone cannot identify
//! an open file description after close and reuse.
use super::*;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::Arc;

pub(super) type Handle = Arc<OwnedFd>;

fn failure(py: &crate::PyToken<'_>, err: std::io::Error) -> u64 {
    crate::builtins::exceptions::raise_errno_with_class(
        py,
        crate::exception_class_bits(py, BuiltinExc::OSError),
        err.raw_os_error().unwrap_or(libc::EIO),
    )
}

pub(super) fn create(py: &crate::PyToken<'_>) -> Result<Handle, u64> {
    let fd = unsafe { libc::epoll_create1(libc::EPOLL_CLOEXEC) };
    if fd < 0 {
        return Err(failure(py, std::io::Error::last_os_error()));
    }
    // epoll_create1 returned a fresh descriptor owned by this selector.
    Ok(Arc::new(unsafe { OwnedFd::from_raw_fd(fd) }))
}

pub(super) fn control(
    py: &crate::PyToken<'_>,
    handle: Handle,
    operation: i32,
    object: u64,
    mask: Option<u64>,
) -> u64 {
    let fd = match object_to_handle(py, object) {
        Ok(value) => match i32::try_from(value) {
            Ok(fd) => fd,
            Err(_) => {
                return raise_exception(
                    py,
                    BuiltinExc::OverflowError,
                    "file descriptor out of range",
                );
            }
        },
        Err(err) => return err,
    };
    let events = match mask {
        None => 0,
        Some(bits) => {
            let value = crate::builtins::numbers::index_i64_from_obj(
                py,
                bits,
                "eventmask must be an integer",
            );
            if exception_pending(py) {
                return MoltObject::none().bits();
            }
            value as u32
        }
    };
    let mut event = libc::epoll_event {
        events,
        u64: fd as u64,
    };
    if unsafe { libc::epoll_ctl(handle.as_raw_fd(), operation, fd, &mut event) } < 0 {
        return failure(py, std::io::Error::last_os_error());
    }
    MoltObject::none().bits()
}

pub(super) fn wait(
    py: &crate::PyToken<'_>,
    handle: Handle,
    timeout_bits: u64,
    maxevents_bits: u64,
) -> u64 {
    let timeout = if obj_from_bits(timeout_bits).is_none() {
        None
    } else {
        let Some(value) = to_f64(obj_from_bits(timeout_bits)) else {
            return raise_exception(py, BuiltinExc::TypeError, "timeout must be float or None");
        };
        if value.is_nan() {
            return raise_exception(
                py,
                BuiltinExc::ValueError,
                "Invalid value NaN (not a number)",
            );
        }
        if !value.is_finite() || (value * 1000.0).ceil() > i32::MAX as f64 {
            return raise_exception(py, BuiltinExc::OverflowError, "timeout is too large");
        }
        (value >= 0.0).then_some(value)
    };
    let Some(limit) = crate::builtins::numbers::index_c_int_from_obj(py, maxevents_bits) else {
        return MoltObject::none().bits();
    };
    let limit = match limit {
        -1 => libc::FD_SETSIZE as i32 - 1,
        1.. => limit,
        _ => {
            return raise_exception(
                py,
                BuiltinExc::ValueError,
                &format!("maxevents must be greater than 0, got {limit}"),
            );
        }
    };
    let mut events = Vec::<libc::epoll_event>::new();
    if events.try_reserve_exact(limit as usize).is_err() {
        return raise_exception(py, BuiltinExc::MemoryError, "cannot allocate epoll events");
    }
    let deadline = timeout.map(|t| monotonic_now_secs(py) + t);
    loop {
        let ms = poll_timeout_ms(py, timeout, deadline);
        // No registry borrow crosses suspension. The owned reference keeps
        // this file description alive while a different thread closes it.
        let result = {
            let _release = GilReleaseGuard::suspend();
            let n = unsafe { libc::epoll_wait(handle.as_raw_fd(), events.as_mut_ptr(), limit, ms) };
            if n < 0 {
                Err(std::io::Error::last_os_error())
            } else {
                Ok(n)
            }
        };
        match result {
            Ok(n) => {
                // epoll_wait initialised exactly n entries within limit.
                unsafe { events.set_len(n as usize) };
                break;
            }
            Err(err) if err.kind() == ErrorKind::Interrupted => {
                if crate::builtins::signal_ext::signal_check_signals(py) < 0 {
                    return MoltObject::none().bits();
                }
                if deadline.is_some_and(|end| monotonic_now_secs(py) >= end) {
                    break;
                }
            }
            Err(err) => return failure(py, err),
        }
    }
    ready_list(
        py,
        events
            .into_iter()
            .map(|ev| (ev.u64 as i64, i64::from(ev.events))),
    )
}
