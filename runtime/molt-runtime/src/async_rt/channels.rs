use crate::BuiltinExc;
mod capabilities;
mod channel;
mod db;
mod stream;
mod websocket;

/// Public channel-family constructors take a Python integer, never raw ABI
/// bits. Keep integer-protocol admission and target-width checks shared.
fn capacity_from_object(py: &crate::PyToken<'_>, bits: u64) -> Option<usize> {
    let capacity = crate::index_i64_from_obj(py, bits, "channel capacity must be an integer");
    if crate::exception_pending(py) {
        return None;
    }
    if capacity < 0 {
        return crate::raise_exception::<Option<usize>>(
            py,
            BuiltinExc::ValueError,
            "channel capacity must be non-negative",
        );
    }
    usize::try_from(capacity).ok().or_else(|| {
        crate::raise_exception::<Option<usize>>(
            py,
            BuiltinExc::OverflowError,
            "channel capacity is too large for this target",
        )
    })
}

/// Raw byte-send ABIs and their hooks use zero for both ready success and the
/// `i64` exception sentinel. Python-facing wrappers must consult the pending
/// exception state before turning an unambiguous success into an integer.
#[inline]
fn send_result_into_object(py: &crate::PyToken<'_>, result: i64) -> u64 {
    if crate::exception_pending(py) {
        crate::MoltObject::none().bits()
    } else if result == 0 {
        crate::MoltObject::from_int(0).bits()
    } else {
        result as u64
    }
}

#[cfg(test)]
static SEND_HOOK_CALLS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
#[cfg(test)]
static SEND_HOOK_LAST_CTX: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(usize::MAX);

#[cfg(test)]
extern "C" fn send_hook_result_fixture(ctx: *mut u8, _data: *const u8, _len: usize) -> i64 {
    use std::sync::atomic::Ordering;

    SEND_HOOK_CALLS.fetch_add(1, Ordering::SeqCst);
    SEND_HOOK_LAST_CTX.store(ctx as usize, Ordering::SeqCst);
    if ctx.is_null() {
        crate::MoltObject::none().bits() as i64
    } else {
        crate::with_gil_entry_nopanic!(py, {
            crate::raise_exception::<i64>(py, BuiltinExc::OSError, "send failed")
        })
    }
}

#[cfg(test)]
fn assert_send_hook_result_paths(
    py: &crate::PyToken<'_>,
    ctx: *mut u8,
    raw_send: impl FnOnce() -> i64,
    boxed_send: impl FnOnce() -> u64,
) {
    use std::sync::atomic::Ordering;

    let expected_raw = if ctx.is_null() {
        crate::MoltObject::none().bits() as i64
    } else {
        0
    };

    fn reset_observation() {
        SEND_HOOK_CALLS.store(0, Ordering::SeqCst);
        SEND_HOOK_LAST_CTX.store(usize::MAX, Ordering::SeqCst);
    }

    fn assert_observation(ctx: *mut u8) {
        assert_eq!(SEND_HOOK_CALLS.load(Ordering::SeqCst), 1);
        assert_eq!(SEND_HOOK_LAST_CTX.load(Ordering::SeqCst), ctx as usize);
    }

    fn assert_exception_state(py: &crate::PyToken<'_>, ctx: *mut u8) {
        assert_eq!(crate::exception_pending(py), !ctx.is_null());
        crate::clear_exception(py);
    }

    reset_observation();
    assert_eq!(
        send_hook_result_fixture(ctx, b"direct".as_ptr(), 6),
        expected_raw
    );
    assert_observation(ctx);
    assert_exception_state(py, ctx);

    reset_observation();
    assert_eq!(raw_send(), expected_raw);
    assert_observation(ctx);
    assert_exception_state(py, ctx);

    reset_observation();
    assert_eq!(boxed_send(), crate::MoltObject::none().bits());
    assert_observation(ctx);
    assert_exception_state(py, ctx);
}

pub(crate) use capabilities::{
    CapabilityGrants, CapabilityName, ConfiguredExecutionTarget, capability_fix_hint,
    freeze_capabilities, has_capability, has_named_capability, is_trusted, operation_allowed,
    operation_supported_here, raise_capability_denied, require_named_operation, require_operation,
    require_operation_with_capabilities,
};
pub use channel::molt_chan_recv_blocking;
pub(crate) use molt_runtime_core::host_capabilities_generated::{CapabilityId, OperationId};
pub use stream::*;
pub(crate) use stream::{
    capture_stream_max_queued_bytes, stream_close_local, stream_enqueue_bytes_blocking,
    stream_new_with_byte_budget, stream_release_queued_bytes,
};
#[cfg(molt_net)]
pub(crate) use websocket::ws_wait_release_detached_resource;
pub use websocket::*;
pub use {
    channel::MoltChannel, channel::molt_chan_drop, channel::molt_chan_new, channel::molt_chan_recv,
    channel::molt_chan_send, channel::molt_chan_send_blocking, channel::molt_chan_try_recv,
    channel::molt_chan_try_send,
};
pub use {db::molt_db_exec, db::molt_db_exec_obj, db::molt_db_query, db::molt_db_query_obj};
#[cfg(not(target_arch = "wasm32"))]
pub use {db::molt_db_set_exec_hook, db::molt_db_set_query_hook};

#[cfg(test)]
mod send_result_tests {
    #[test]
    fn signed_send_status_conversion_preserves_all_object_boundary_outcomes() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            let ready = super::send_result_into_object(py, 0);
            assert_eq!(crate::obj_from_bits(ready).as_int(), Some(0));

            let pending = crate::pending_bits_i64();
            assert_eq!(super::send_result_into_object(py, pending), pending as u64);

            let closed = crate::MoltObject::none().bits();
            assert_eq!(super::send_result_into_object(py, closed as i64), closed);

            crate::raise_exception::<()>(
                py,
                crate::BuiltinExc::ValueError,
                "preserve caller failure",
            );
            let preserved =
                crate::builtins::exceptions::molt_exception_last_pending_attached_body(py);
            assert_eq!(super::send_result_into_object(py, 0), closed);
            let after = crate::builtins::exceptions::molt_exception_last_pending_attached_body(py);
            assert_eq!(after, preserved);
            assert!(crate::builtins::exceptions::exception_matches_kind(
                py,
                after,
                crate::BuiltinExc::ValueError
            ));
            crate::clear_exception(py);
            crate::dec_ref_bits(py, preserved);
            crate::dec_ref_bits(py, after);
        });
    }
}

#[cfg(test)]
mod capacity_tests {
    #[test]
    fn public_channel_constructors_share_boxed_capacity_admission() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            for value in [0, 1, 7] {
                assert_eq!(
                    super::capacity_from_object(py, crate::MoltObject::from_int(value).bits()),
                    Some(value as usize)
                );
            }
            let too_wide =
                crate::int_bits_from_bigint(py, num_bigint::BigInt::from(1u8) << usize::BITS);
            let constructors: [unsafe extern "C" fn(u64, u64) -> u64; 3] = [
                super::molt_chan_new,
                super::molt_stream_new,
                super::molt_ws_pair_obj,
            ];
            for constructor in constructors {
                for (bits, exception) in [
                    (0, crate::BuiltinExc::TypeError),
                    (
                        crate::MoltObject::from_float(1.0).bits(),
                        crate::BuiltinExc::TypeError,
                    ),
                    (
                        crate::MoltObject::none().bits(),
                        crate::BuiltinExc::TypeError,
                    ),
                    (
                        crate::MoltObject::from_int(-1).bits(),
                        crate::BuiltinExc::ValueError,
                    ),
                    (too_wide, crate::BuiltinExc::OverflowError),
                ] {
                    assert_eq!(
                        unsafe { constructor(py.attached_context(), bits) },
                        crate::MoltObject::none().bits()
                    );
                    let error =
                        crate::builtins::exceptions::molt_exception_last_pending_attached_body(py);
                    assert!(crate::builtins::exceptions::exception_matches_kind(
                        py, error, exception
                    ));
                    crate::clear_exception(py);
                    crate::dec_ref_bits(py, error);
                }
            }
            crate::dec_ref_bits(py, too_wide);

            for capacity in [0, 1] {
                let bits = super::channel::molt_chan_new_attached_body(
                    py,
                    crate::MoltObject::from_int(capacity).bits(),
                );
                let ptr = crate::ptr_from_bits(bits);
                assert!(!ptr.is_null());
                let channel = unsafe { &*(ptr as *mut super::MoltChannel) };
                assert_eq!(
                    channel.sender.capacity(),
                    (capacity != 0).then_some(capacity as usize)
                );
                unsafe { super::channel::molt_chan_drop_attached_body(py, bits) };
            }
        });
    }
}
