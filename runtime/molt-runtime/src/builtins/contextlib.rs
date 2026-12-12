use crate::BuiltinExc;
use crate::RuntimeName;
use crate::audit::AuditArgs;
use crate::builtins::exceptions::{
    ExceptionFieldSlot, ExceptionValue, exception_class, exception_is_instance,
    exception_replace_field_bits, exception_traceback, molt_exception_last_pending_attached_body,
};
use crate::object::payload_refs;
use crate::{
    MoltObject, PyToken, TYPE_ID_DICT, TYPE_ID_TYPE, call_callable0, call_callable1,
    call_callable3, class_dict_bits, class_mro_pinned, clear_exception,
    contextlib_async_exitstack_enter_context_poll_fn_addr,
    contextlib_async_exitstack_exit_poll_fn_addr, contextlib_asyncgen_enter_poll_fn_addr,
    contextlib_asyncgen_exit_poll_fn_addr, dec_ref_bits, dict_get_in_place, dynamic_attr_name_bits,
    exception_pending, exception_stack_pop, exception_stack_push, inc_ref_bits, is_registered_ptr,
    is_truthy, missing_bits, molt_call_bind_attached_body,
    molt_callargs_expand_kwstar_attached_body, molt_callargs_expand_star_attached_body,
    molt_callargs_new_attached_body, molt_future_new_attached_body, molt_future_poll_attached_body,
    molt_getattr_builtin_attached_body, molt_inspect_getasyncgenstate_attached_body,
    molt_is_callable_attached_body, molt_issubclass_attached_body, molt_raise_attached_body,
    molt_set_attr_name_attached_body, obj_from_bits, object_type_id, opaque_handle_bits,
    path_from_bits, pending_bits_i64, ptr_from_bits, raise_exception, release_ptr,
    string_obj_to_owned,
};

use molt_codegen_abi::{
    ActivationPayloadField, ContextlibAsyncExitStackEnterPayload,
    ContextlibAsyncExitStackExitPayload, ContextlibAsyncGenEnterPayload,
    ContextlibAsyncGenExitMode, ContextlibAsyncGenExitPayload, ContextlibExitStackAwait,
    ContextlibPollPhase,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ExitStackCallbackKind {
    Exit,
    SyncCallback,
    AsyncCallback,
}

#[derive(Clone, Copy, Debug)]
struct ExitStackCallback {
    kind: ExitStackCallbackKind,
    callback_bits: u64,
    args_bits: u64,
    kwargs_bits: u64,
}

impl ExitStackCallback {
    fn exit(callback_bits: u64) -> Self {
        Self {
            kind: ExitStackCallbackKind::Exit,
            callback_bits,
            args_bits: MoltObject::none().bits(),
            kwargs_bits: MoltObject::none().bits(),
        }
    }

    fn async_callback(callback_bits: u64, args_bits: u64, kwargs_bits: u64) -> Self {
        Self {
            kind: ExitStackCallbackKind::AsyncCallback,
            callback_bits,
            args_bits,
            kwargs_bits,
        }
    }

    fn sync_callback(callback_bits: u64, args_bits: u64, kwargs_bits: u64) -> Self {
        Self {
            kind: ExitStackCallbackKind::SyncCallback,
            callback_bits,
            args_bits,
            kwargs_bits,
        }
    }

    fn release_refs(&mut self, _py: &PyToken<'_>) {
        if !obj_from_bits(self.callback_bits).is_none() {
            dec_ref_bits(_py, self.callback_bits);
        }
        if self.kind != ExitStackCallbackKind::Exit {
            if !obj_from_bits(self.args_bits).is_none() {
                dec_ref_bits(_py, self.args_bits);
            }
            if !obj_from_bits(self.kwargs_bits).is_none() {
                dec_ref_bits(_py, self.kwargs_bits);
            }
        }
        self.callback_bits = MoltObject::none().bits();
        self.args_bits = MoltObject::none().bits();
        self.kwargs_bits = MoltObject::none().bits();
    }
}

struct ExitStackHandle {
    callbacks: Vec<ExitStackCallback>,
}

fn ptr_live(ptr: *mut u8) -> bool {
    if ptr.is_null() {
        return false;
    }
    is_registered_ptr(ptr)
}

fn alloc_str_bits(_py: &PyToken<'_>, value: &str) -> Result<u64, u64> {
    let ptr = crate::alloc_string(_py, value.as_bytes());
    if ptr.is_null() {
        return Err(MoltObject::none().bits());
    }
    Ok(MoltObject::from_ptr(ptr).bits())
}

fn contextlib_check_methods(
    _py: &PyToken<'_>,
    candidate_bits: u64,
    methods: &[crate::NameId],
) -> Result<bool, u64> {
    let candidate = obj_from_bits(candidate_bits);
    let Some(candidate_ptr) = candidate.as_ptr() else {
        return Err(raise_exception::<u64>(
            _py,
            BuiltinExc::AttributeError,
            "object has no attribute '__mro__'",
        ));
    };
    if unsafe { object_type_id(candidate_ptr) } != TYPE_ID_TYPE {
        return Err(raise_exception::<u64>(
            _py,
            BuiltinExc::AttributeError,
            "object has no attribute '__mro__'",
        ));
    }
    let Some(mro) = (unsafe { class_mro_pinned(_py, candidate_ptr) }) else {
        return Err(raise_exception::<u64>(
            _py,
            BuiltinExc::AttributeError,
            "object has no attribute '__mro__'",
        ));
    };

    for method in methods {
        let Some(method_name_bits) = method.owned_bits(_py) else {
            return Err(MoltObject::none().bits());
        };
        let mut found = false;
        let mut non_none = false;
        for class_bits in mro.iter() {
            let class_obj = obj_from_bits(*class_bits);
            let Some(class_ptr) = class_obj.as_ptr() else {
                continue;
            };
            let dict_bits = unsafe { class_dict_bits(class_ptr) };
            let dict_obj = obj_from_bits(dict_bits);
            let Some(dict_ptr) = dict_obj.as_ptr() else {
                continue;
            };
            if unsafe { object_type_id(dict_ptr) } != TYPE_ID_DICT {
                continue;
            }
            let value = match unsafe { dict_get_in_place(_py, dict_ptr, method_name_bits) } {
                Ok(value) => value,
                Err(()) => {
                    dec_ref_bits(_py, method_name_bits);
                    return Err(MoltObject::none().bits());
                }
            };
            if let Some(value_bits) = value {
                found = true;
                non_none = !obj_from_bits(value_bits).is_none();
                break;
            }
        }
        dec_ref_bits(_py, method_name_bits);
        if !found || !non_none {
            return Ok(false);
        }
    }

    Ok(true)
}

#[allow(clippy::mut_from_ref)]
fn exitstack_from_bits_mut<'a>(
    _py: &'a PyToken<'_>,
    handle_bits: u64,
) -> Result<&'a mut ExitStackHandle, u64> {
    let ptr = ptr_from_bits(handle_bits);
    if !ptr_live(ptr) {
        return Err(raise_exception::<u64>(
            _py,
            BuiltinExc::TypeError,
            "invalid ExitStack handle",
        ));
    }
    Ok(unsafe { &mut *(ptr as *mut ExitStackHandle) })
}

fn take_pending_exception(_py: &PyToken<'_>) -> u64 {
    let exc_bits = molt_exception_last_pending_attached_body(_py);
    clear_exception(_py);
    exc_bits
}

fn rethrow_with_owned_exception(_py: &PyToken<'_>, exc_bits: u64) -> u64 {
    let raised = molt_raise_attached_body(_py, exc_bits);
    dec_ref_bits(_py, exc_bits);
    raised
}

fn exit_exception_triple<'a, 'py>(
    py: &'a PyToken<'py>,
    value: ExceptionValue<'a, 'py>,
) -> Option<[ExceptionValue<'a, 'py>; 3]> {
    if !exception_is_instance(py, value.bits()) {
        return raise_exception(
            py,
            BuiltinExc::TypeError,
            "value must be an exception instance",
        );
    }
    let class = exception_class(py, value.bits())?;
    let traceback = exception_traceback(py, value.bits())?;
    if exception_pending(py) {
        return None;
    }
    Some([class, value, traceback])
}

fn normalize_exit_exception(
    _py: &PyToken<'_>,
    exc_type_bits: u64,
    exc_bits: u64,
    tb_bits: u64,
) -> Result<u64, u64> {
    let value = if !obj_from_bits(exc_bits).is_none() {
        ExceptionValue::pin(_py, exc_bits)
    } else {
        let out = unsafe { call_callable0(_py, exc_type_bits) };
        let value = ExceptionValue::adopt(_py, out);
        if exception_pending(_py) {
            return Err(take_pending_exception(_py));
        }
        value
    };
    if !exception_is_instance(_py, value.bits()) {
        raise_exception::<()>(
            _py,
            BuiltinExc::TypeError,
            "calling exception class did not return an exception instance",
        );
        return Err(take_pending_exception(_py));
    }
    if !obj_from_bits(tb_bits).is_none()
        && let Err(message) =
            exception_replace_field_bits(_py, value.bits(), ExceptionFieldSlot::Traceback, tb_bits)
    {
        if !exception_pending(_py) {
            raise_exception::<()>(_py, BuiltinExc::TypeError, message);
        }
        return Err(take_pending_exception(_py));
    }
    Ok(value.into_bits())
}

fn call_next_method(_py: &PyToken<'_>, gen_bits: u64) -> u64 {
    let Some(next_name_bits) = crate::NameId::DunderNext.owned_bits(_py) else {
        return MoltObject::none().bits();
    };
    let missing = missing_bits(_py);
    let next_bits = molt_getattr_builtin_attached_body(_py, gen_bits, next_name_bits, missing);
    dec_ref_bits(_py, next_name_bits);
    if exception_pending(_py) {
        return MoltObject::none().bits();
    }
    let out = unsafe { call_callable0(_py, next_bits) };
    dec_ref_bits(_py, next_bits);
    out
}

fn call_method0(_py: &PyToken<'_>, obj_bits: u64, method: crate::NameId) -> u64 {
    let Some(name_bits) = method.owned_bits(_py) else {
        return MoltObject::none().bits();
    };
    let missing = missing_bits(_py);
    let method_bits = molt_getattr_builtin_attached_body(_py, obj_bits, name_bits, missing);
    dec_ref_bits(_py, name_bits);
    if exception_pending(_py) {
        return MoltObject::none().bits();
    }
    let out = unsafe { call_callable0(_py, method_bits) };
    dec_ref_bits(_py, method_bits);
    out
}

fn call_method1(_py: &PyToken<'_>, obj_bits: u64, method: crate::NameId, arg_bits: u64) -> u64 {
    let Some(name_bits) = method.owned_bits(_py) else {
        return MoltObject::none().bits();
    };
    let missing = missing_bits(_py);
    let method_bits = molt_getattr_builtin_attached_body(_py, obj_bits, name_bits, missing);
    dec_ref_bits(_py, name_bits);
    if exception_pending(_py) {
        return MoltObject::none().bits();
    }
    let out = unsafe { call_callable1(_py, method_bits, arg_bits) };
    dec_ref_bits(_py, method_bits);
    out
}

fn call_method3(
    _py: &PyToken<'_>,
    obj_bits: u64,
    method: crate::NameId,
    arg1_bits: u64,
    arg2_bits: u64,
    arg3_bits: u64,
) -> u64 {
    let Some(name_bits) = method.owned_bits(_py) else {
        return MoltObject::none().bits();
    };
    let missing = missing_bits(_py);
    let method_bits = molt_getattr_builtin_attached_body(_py, obj_bits, name_bits, missing);
    dec_ref_bits(_py, name_bits);
    if exception_pending(_py) {
        return MoltObject::none().bits();
    }
    let out = unsafe { call_callable3(_py, method_bits, arg1_bits, arg2_bits, arg3_bits) };
    dec_ref_bits(_py, method_bits);
    out
}

fn call_with_star_kwargs(
    _py: &PyToken<'_>,
    callback_bits: u64,
    args_bits: u64,
    kwargs_bits: u64,
) -> u64 {
    let builder_bits = molt_callargs_new_attached_body(_py, 0, 0);
    if builder_bits == 0 {
        return MoltObject::none().bits();
    }
    if !obj_from_bits(args_bits).is_none() {
        let _ = unsafe { molt_callargs_expand_star_attached_body(_py, builder_bits, args_bits) };
        if exception_pending(_py) {
            return MoltObject::none().bits();
        }
    }
    if !obj_from_bits(kwargs_bits).is_none() {
        let _ =
            unsafe { molt_callargs_expand_kwstar_attached_body(_py, builder_bits, kwargs_bits) };
        if exception_pending(_py) {
            return MoltObject::none().bits();
        }
    }
    molt_call_bind_attached_body(_py, callback_bits, builder_bits)
}

fn contextlib_clear_pending_exception_state(_py: &PyToken<'_>) {
    if exception_pending(_py) {
        clear_exception(_py);
    }
    debug_assert!(!exception_pending(_py));
}

unsafe fn payload_slot<P>(payload: *mut P, field: ActivationPayloadField<P>) -> u64 {
    unsafe { field.address(payload).read() }
}

unsafe fn payload_replace_borrowed<P>(
    py: &PyToken<'_>,
    payload: *mut P,
    field: ActivationPayloadField<P>,
    bits: u64,
) {
    unsafe { payload_refs::store_borrowed(py, payload.cast(), field.byte_offset(), bits) }
}

unsafe fn payload_replace_owned<P>(
    py: &PyToken<'_>,
    payload: *mut P,
    field: ActivationPayloadField<P>,
    bits: u64,
) {
    unsafe { payload_refs::store_owned(py, payload.cast(), field.byte_offset(), bits) }
}

unsafe fn payload_clear<P>(py: &PyToken<'_>, payload: *mut P, field: ActivationPayloadField<P>) {
    unsafe { payload_replace_owned(py, payload, field, MoltObject::none().bits()) }
}

unsafe fn payload_set_bool<P>(payload: *mut P, field: ActivationPayloadField<P>, value: bool) {
    unsafe {
        field
            .address(payload)
            .write(MoltObject::from_bool(value).bits())
    }
}

unsafe fn payload_bool<P>(payload: *mut P, field: ActivationPayloadField<P>) -> bool {
    unsafe {
        obj_from_bits(payload_slot(payload, field))
            .as_bool()
            .unwrap_or(false)
    }
}

unsafe fn payload_set_i64<P>(payload: *mut P, field: ActivationPayloadField<P>, value: i64) {
    unsafe {
        field
            .address(payload)
            .write(MoltObject::from_int(value).bits())
    }
}

unsafe fn payload_i64<P>(payload: *mut P, field: ActivationPayloadField<P>) -> i64 {
    unsafe {
        obj_from_bits(payload_slot(payload, field))
            .as_int()
            .unwrap_or(0)
    }
}

fn push_exit_callback(_py: &PyToken<'_>, handle: &mut ExitStackHandle, callback_bits: u64) -> u64 {
    let callable_bits = molt_is_callable_attached_body(_py, callback_bits);
    if !is_truthy(_py, obj_from_bits(callable_bits)) {
        return raise_exception::<u64>(_py, BuiltinExc::TypeError, "callback must be callable");
    }
    inc_ref_bits(_py, callback_bits);
    handle
        .callbacks
        .push(ExitStackCallback::exit(callback_bits));
    MoltObject::none().bits()
}

fn push_async_callback(
    _py: &PyToken<'_>,
    handle: &mut ExitStackHandle,
    callback_bits: u64,
    args_bits: u64,
    kwargs_bits: u64,
) -> u64 {
    let callable_bits = molt_is_callable_attached_body(_py, callback_bits);
    if !is_truthy(_py, obj_from_bits(callable_bits)) {
        return raise_exception::<u64>(_py, BuiltinExc::TypeError, "callback must be callable");
    }
    inc_ref_bits(_py, callback_bits);
    inc_ref_bits(_py, args_bits);
    inc_ref_bits(_py, kwargs_bits);
    handle.callbacks.push(ExitStackCallback::async_callback(
        callback_bits,
        args_bits,
        kwargs_bits,
    ));
    MoltObject::none().bits()
}

fn push_sync_callback(
    _py: &PyToken<'_>,
    handle: &mut ExitStackHandle,
    callback_bits: u64,
    args_bits: u64,
    kwargs_bits: u64,
) -> u64 {
    let callable_bits = molt_is_callable_attached_body(_py, callback_bits);
    if !is_truthy(_py, obj_from_bits(callable_bits)) {
        return raise_exception::<u64>(_py, BuiltinExc::TypeError, "callback must be callable");
    }
    inc_ref_bits(_py, callback_bits);
    inc_ref_bits(_py, args_bits);
    inc_ref_bits(_py, kwargs_bits);
    handle.callbacks.push(ExitStackCallback::sync_callback(
        callback_bits,
        args_bits,
        kwargs_bits,
    ));
    MoltObject::none().bits()
}

/// The generator protocol a `@contextmanager` or `@asynccontextmanager`
/// object drives.
#[derive(Clone, Copy)]
enum GeneratorProtocol {
    /// `next` and `throw`, finished by `StopIteration`.
    Sync,
    /// `anext` and `athrow`, finished by `StopAsyncIteration`.
    Async,
}

impl GeneratorProtocol {
    const fn stop_kind(self) -> crate::BuiltinExc {
        match self {
            Self::Sync => crate::BuiltinExc::StopIteration,
            Self::Async => crate::BuiltinExc::StopAsyncIteration,
        }
    }

    /// Whether the body turns `value` into a `RuntimeError` when it escapes
    /// the frame (PEP 479).
    fn converts_to_runtime_error(self, py: &PyToken<'_>, value: u64) -> bool {
        use crate::builtins::exceptions::exception_matches_kind;
        exception_matches_kind(py, value, crate::BuiltinExc::StopIteration)
            || (matches!(self, Self::Async)
                && exception_matches_kind(py, value, crate::BuiltinExc::StopAsyncIteration))
    }
}

/// What `__exit__` or `__aexit__` does after `throw(value)` raised `raised`
/// (owned), as CPython's `_GeneratorContextManager.__exit__` decides. A stop
/// exception suppresses unless it is `value` itself. `value` coming back, or
/// a `RuntimeError` whose cause is the stop exception `value`, means the body
/// did not handle it: `value` gets back the traceback `__exit__` received and
/// the result is False, so the `with` statement re-raises it. Any other
/// exception replaced `value` and propagates.
fn generator_exit_after_throw(
    py: &PyToken<'_>,
    protocol: GeneratorProtocol,
    raised: u64,
    value: u64,
    traceback: u64,
) -> u64 {
    use crate::builtins::exceptions::exception_matches_kind;
    if exception_matches_kind(py, raised, protocol.stop_kind()) {
        let suppress = raised != value;
        dec_ref_bits(py, raised);
        return MoltObject::from_bool(suppress).bits();
    }
    let unhandled = raised == value
        || (exception_matches_kind(py, raised, crate::BuiltinExc::RuntimeError)
            && protocol.converts_to_runtime_error(py, value)
            && obj_from_bits(raised)
                .as_ptr()
                .is_some_and(|raised_ptr| unsafe {
                    crate::builtins::exceptions::exception_cause_bits(raised_ptr) == value
                }));
    if !unhandled {
        return rethrow_with_owned_exception(py, raised);
    }
    dec_ref_bits(py, raised);
    if let Err(message) =
        exception_replace_field_bits(py, value, ExceptionFieldSlot::Traceback, traceback)
    {
        return raise_exception::<u64>(py, BuiltinExc::TypeError, message);
    }
    MoltObject::from_bool(false).bits()
}

/// Raise `RuntimeError(message)` and close the generator, as CPython's
/// `try: raise RuntimeError(message) finally: gen.close()`: `close()` runs
/// while the `RuntimeError` is the handled exception, so an exception it
/// raises replaces the `RuntimeError` and chains to it.
fn generator_did_not_stop(py: &PyToken<'_>, gen_bits: u64, message: &str) -> u64 {
    raise_exception::<()>(py, BuiltinExc::RuntimeError, message);
    let stop_error = ExceptionValue::adopt(py, take_pending_exception(py));
    exception_stack_push();
    crate::builtins::exceptions::exception_context_set(py, stop_error.bits());
    let closed = ExceptionValue::adopt(py, call_method0(py, gen_bits, crate::NameId::Close));
    let close_error = exception_pending(py).then(|| take_pending_exception(py));
    exception_stack_pop(py);
    drop(closed);
    match close_error {
        Some(close_error) => rethrow_with_owned_exception(py, close_error),
        None => rethrow_with_owned_exception(py, stop_error.into_bits()),
    }
}

/// `raise RuntimeError("generator didn't yield") from None` while the stop
/// exception (owned) is the handled exception, as CPython's `__enter__` and
/// `__aenter__` do: the new exception keeps it as a suppressed context.
fn generator_did_not_yield(py: &PyToken<'_>, stop: u64) -> u64 {
    let stop = ExceptionValue::adopt(py, stop);
    exception_stack_push();
    crate::builtins::exceptions::exception_context_set(py, stop.bits());
    raise_exception::<()>(py, BuiltinExc::RuntimeError, "generator didn't yield");
    let error = take_pending_exception(py);
    exception_stack_pop(py);
    if let Err(message) =
        crate::builtins::exceptions::exception_replace_suppress_context(py, error, true)
    {
        dec_ref_bits(py, error);
        return raise_exception::<u64>(py, BuiltinExc::TypeError, message);
    }
    rethrow_with_owned_exception(py, error)
}

fn asyncgen_exit_handle_exception(
    _py: &PyToken<'_>,
    mode: Option<ContextlibAsyncGenExitMode>,
    raised_bits: u64,
    normalized_exc_bits: u64,
    tb_bits: u64,
) -> i64 {
    if mode == Some(ContextlibAsyncGenExitMode::Next) {
        if crate::builtins::exceptions::exception_matches_kind(
            _py,
            raised_bits,
            crate::BuiltinExc::StopAsyncIteration,
        ) {
            dec_ref_bits(_py, raised_bits);
            return MoltObject::from_bool(false).bits() as i64;
        }
        return rethrow_with_owned_exception(_py, raised_bits) as i64;
    }
    if mode == Some(ContextlibAsyncGenExitMode::Throw) {
        return generator_exit_after_throw(
            _py,
            GeneratorProtocol::Async,
            raised_bits,
            normalized_exc_bits,
            tb_bits,
        ) as i64;
    }
    rethrow_with_owned_exception(_py, raised_bits) as i64
}

// Publish the complete exception state before releasing any displaced owner.
// All three incoming references are owned; callbacks may install a later state.
unsafe fn async_exitstack_publish_current_owned(
    py: &PyToken<'_>,
    payload_ptr: *mut ContextlibAsyncExitStackExitPayload,
    current: [u64; 3],
    suppressed: bool,
    exception_owned: bool,
) {
    unsafe {
        let slots = [
            ContextlibAsyncExitStackExitPayload::CUR_TYPE,
            ContextlibAsyncExitStackExitPayload::CUR_EXC,
            ContextlibAsyncExitStackExitPayload::CUR_TB,
        ];
        let previous: [u64; 3] = std::array::from_fn(|index| {
            payload_refs::exchange_owned(
                py,
                payload_ptr.cast(),
                slots[index].byte_offset(),
                current[index],
            )
        });
        payload_set_bool(
            payload_ptr,
            ContextlibAsyncExitStackExitPayload::SUPPRESSED,
            suppressed,
        );
        payload_set_bool(
            payload_ptr,
            ContextlibAsyncExitStackExitPayload::CUR_EXC_OWNED,
            exception_owned,
        );
        for bits in previous {
            dec_ref_bits(py, bits);
        }
    }
}

unsafe fn async_exitstack_set_current_exception_owned(
    py: &PyToken<'_>,
    payload_ptr: *mut ContextlibAsyncExitStackExitPayload,
    new_exc_bits: u64,
) -> bool {
    let value = ExceptionValue::adopt(py, new_exc_bits);
    let Some(current) = exit_exception_triple(py, value) else {
        return false;
    };
    unsafe {
        async_exitstack_publish_current_owned(
            py,
            payload_ptr,
            current.map(ExceptionValue::into_bits),
            false,
            true,
        );
    }
    true
}

unsafe fn async_exitstack_suppress_current(
    py: &PyToken<'_>,
    payload_ptr: *mut ContextlibAsyncExitStackExitPayload,
) {
    unsafe {
        async_exitstack_publish_current_owned(
            py,
            payload_ptr,
            [MoltObject::none().bits(); 3],
            true,
            false,
        );
    }
}

unsafe fn async_exitstack_clear_current(
    py: &PyToken<'_>,
    payload_ptr: *mut ContextlibAsyncExitStackExitPayload,
) {
    unsafe {
        let suppressed = payload_bool(payload_ptr, ContextlibAsyncExitStackExitPayload::SUPPRESSED);
        async_exitstack_publish_current_owned(
            py,
            payload_ptr,
            [MoltObject::none().bits(); 3],
            suppressed,
            false,
        );
    }
}

unsafe fn async_exitstack_replace_active_owned(
    py: &PyToken<'_>,
    payload_ptr: *mut ContextlibAsyncExitStackExitPayload,
    awaitable: u64,
    kind: ContextlibExitStackAwait,
) {
    unsafe {
        let previous = payload_refs::exchange_owned(
            py,
            payload_ptr.cast(),
            ContextlibAsyncExitStackExitPayload::ACTIVE_AWAIT.byte_offset(),
            awaitable,
        );
        payload_set_i64(
            payload_ptr,
            ContextlibAsyncExitStackExitPayload::ACTIVE_KIND,
            kind.word(),
        );
        dec_ref_bits(py, previous);
    }
}

unsafe fn async_exitstack_result(payload_ptr: *mut ContextlibAsyncExitStackExitPayload) -> bool {
    unsafe {
        let received_exc = payload_bool(
            payload_ptr,
            ContextlibAsyncExitStackExitPayload::RECEIVED_EXC,
        );
        let suppressed = payload_bool(payload_ptr, ContextlibAsyncExitStackExitPayload::SUPPRESSED);
        let current_type = payload_slot(payload_ptr, ContextlibAsyncExitStackExitPayload::CUR_TYPE);
        if received_exc && obj_from_bits(current_type).is_none() {
            return true;
        }
        if obj_from_bits(current_type).is_none() {
            return suppressed;
        }
        false
    }
}

fn async_result_poll_owned(py: &PyToken<'_>, result: u64) -> u64 {
    let result = ExceptionValue::adopt(py, result);
    crate::molt_get_awaitable_attached_body(py, result.bits())
}

fn asyncgen_state_closed(_py: &PyToken<'_>, agen_bits: u64) -> Result<bool, u64> {
    let state_bits = molt_inspect_getasyncgenstate_attached_body(_py, agen_bits);
    if exception_pending(_py) {
        return Err(MoltObject::none().bits());
    }
    let state = string_obj_to_owned(obj_from_bits(state_bits)).unwrap_or_default();
    if !obj_from_bits(state_bits).is_none() {
        dec_ref_bits(_py, state_bits);
    }
    Ok(state == "AGEN_CLOSED")
}

pub(crate) fn molt_contextlib_aclosing_enter_attached_body(
    _py: &crate::PyToken<'_>,
    payload_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        inc_ref_bits(_py, payload_bits);
        payload_bits
    })
}

pub(crate) fn molt_contextlib_aclosing_exit_attached_body(
    _py: &crate::PyToken<'_>,
    payload_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        call_method0(_py, payload_bits, crate::NameId::Aclose)
    })
}

pub(crate) fn molt_contextlib_abstract_enter_attached_body(
    _py: &crate::PyToken<'_>,
    self_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        inc_ref_bits(_py, self_bits);
        self_bits
    })
}

pub(crate) fn molt_contextlib_abstract_aenter_attached_body(
    _py: &crate::PyToken<'_>,
    self_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        inc_ref_bits(_py, self_bits);
        self_bits
    })
}

pub(crate) fn molt_contextlib_abstract_subclasshook_attached_body(
    _py: &crate::PyToken<'_>,
    candidate_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        match contextlib_check_methods(
            _py,
            candidate_bits,
            &[crate::NameId::DunderEnter, crate::NameId::DunderExit],
        ) {
            Ok(true) => MoltObject::from_bool(true).bits(),
            Ok(false) => crate::molt_not_implemented_attached_body(_py),
            Err(bits) => bits,
        }
    })
}

pub(crate) fn molt_contextlib_abstract_async_subclasshook_attached_body(
    _py: &crate::PyToken<'_>,
    candidate_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        match contextlib_check_methods(
            _py,
            candidate_bits,
            &[crate::NameId::DunderAenter, crate::NameId::DunderAexit],
        ) {
            Ok(true) => MoltObject::from_bool(true).bits(),
            Ok(false) => crate::molt_not_implemented_attached_body(_py),
            Err(bits) => bits,
        }
    })
}

pub(crate) fn molt_contextlib_contextdecorator_call_attached_body(
    _py: &crate::PyToken<'_>,
    cm_bits: u64,
    func_bits: u64,
    args_bits: u64,
    kwargs_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        contextlib_clear_pending_exception_state(_py);
        let none_bits = MoltObject::none().bits();
        let entered =
            ExceptionValue::adopt(_py, call_method0(_py, cm_bits, crate::NameId::DunderEnter));
        if exception_pending(_py) {
            return MoltObject::none().bits();
        }
        drop(entered);

        // ContextDecorator must catch wrapped-body exceptions so __exit__ can decide suppression.
        exception_stack_push();
        let out = ExceptionValue::adopt(
            _py,
            call_with_star_kwargs(_py, func_bits, args_bits, kwargs_bits),
        );
        let body_pending = exception_pending(_py);
        exception_stack_pop(_py);
        if !body_pending {
            let exit_out = ExceptionValue::adopt(
                _py,
                call_method3(
                    _py,
                    cm_bits,
                    crate::NameId::DunderExit,
                    none_bits,
                    none_bits,
                    none_bits,
                ),
            );
            if exception_pending(_py) {
                return MoltObject::none().bits();
            }
            drop(exit_out);
            return out.into_bits();
        }

        let raised = ExceptionValue::adopt(_py, take_pending_exception(_py));
        contextlib_clear_pending_exception_state(_py);
        let Some([raised_type, raised, raised_tb]) = exit_exception_triple(_py, raised) else {
            return MoltObject::none().bits();
        };
        let exit_out = ExceptionValue::adopt(
            _py,
            call_method3(
                _py,
                cm_bits,
                crate::NameId::DunderExit,
                raised_type.bits(),
                raised.bits(),
                raised_tb.bits(),
            ),
        );
        if exception_pending(_py) {
            return MoltObject::none().bits();
        }
        let suppress = is_truthy(_py, obj_from_bits(exit_out.bits()));
        if exception_pending(_py) {
            return MoltObject::none().bits();
        }
        if suppress {
            return MoltObject::none().bits();
        }
        rethrow_with_owned_exception(_py, raised.into_bits())
    })
}

pub(crate) fn molt_contextlib_chdir_enter_attached_body(
    _py: &crate::PyToken<'_>,
    path_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        if let Err(error) = crate::require_operation(
            _py,
            crate::OperationId::ContextlibChdirEnter,
            AuditArgs::None,
        ) {
            return error;
        }
        let path = match path_from_bits(_py, path_bits) {
            Ok(value) => value,
            Err(error) => return error,
        };
        let old_cwd = match std::env::current_dir() {
            Ok(value) => value,
            Err(err) => return raise_exception::<u64>(_py, BuiltinExc::OSError, &err.to_string()),
        };
        if let Err(err) = std::env::set_current_dir(&path) {
            return raise_exception::<u64>(_py, BuiltinExc::OSError, &err.to_string());
        }
        let old_text = old_cwd.to_string_lossy().into_owned();
        match alloc_str_bits(_py, &old_text) {
            Ok(bits) => bits,
            Err(bits) => bits,
        }
    })
}

pub(crate) fn molt_contextlib_chdir_exit_attached_body(
    _py: &crate::PyToken<'_>,
    path_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        if let Err(error) = crate::require_operation(
            _py,
            crate::OperationId::ContextlibChdirExit,
            AuditArgs::None,
        ) {
            return error;
        }
        let path = match path_from_bits(_py, path_bits) {
            Ok(value) => value,
            Err(error) => return error,
        };
        if let Err(err) = std::env::set_current_dir(&path) {
            return raise_exception::<u64>(_py, BuiltinExc::OSError, &err.to_string());
        }
        MoltObject::none().bits()
    })
}

pub(crate) fn molt_contextlib_generator_enter_attached_body(
    _py: &crate::PyToken<'_>,
    gen_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let out = call_next_method(_py, gen_bits);
        if !exception_pending(_py) {
            return out;
        }
        let exc_bits = take_pending_exception(_py);
        if crate::builtins::exceptions::exception_matches_kind(
            _py,
            exc_bits,
            crate::BuiltinExc::StopIteration,
        ) {
            return generator_did_not_yield(_py, exc_bits);
        }
        rethrow_with_owned_exception(_py, exc_bits)
    })
}

pub(crate) fn molt_contextlib_generator_exit_attached_body(
    _py: &crate::PyToken<'_>,
    gen_bits: u64,
    exc_type_bits: u64,
    exc_bits: u64,
    tb_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        if obj_from_bits(exc_type_bits).is_none() {
            let out = call_next_method(_py, gen_bits);
            if !exception_pending(_py) {
                if !obj_from_bits(out).is_none() {
                    dec_ref_bits(_py, out);
                }
                return generator_did_not_stop(_py, gen_bits, "generator didn't stop");
            }
            let raised = take_pending_exception(_py);
            if crate::builtins::exceptions::exception_matches_kind(
                _py,
                raised,
                crate::BuiltinExc::StopIteration,
            ) {
                dec_ref_bits(_py, raised);
                return MoltObject::from_bool(false).bits();
            }
            return rethrow_with_owned_exception(_py, raised);
        }

        let normalized_exc = match normalize_exit_exception(_py, exc_type_bits, exc_bits, tb_bits) {
            Ok(bits) => bits,
            Err(bits) => return rethrow_with_owned_exception(_py, bits),
        };
        let Some(throw_name_bits) = crate::NameId::Throw.owned_bits(_py) else {
            dec_ref_bits(_py, normalized_exc);
            return MoltObject::none().bits();
        };
        let missing = missing_bits(_py);
        let throw_bits =
            molt_getattr_builtin_attached_body(_py, gen_bits, throw_name_bits, missing);
        dec_ref_bits(_py, throw_name_bits);
        if exception_pending(_py) {
            dec_ref_bits(_py, normalized_exc);
            return MoltObject::none().bits();
        }
        let value = ExceptionValue::adopt(_py, normalized_exc);
        let out = unsafe { call_callable1(_py, throw_bits, value.bits()) };
        dec_ref_bits(_py, throw_bits);
        if !exception_pending(_py) {
            if !obj_from_bits(out).is_none() {
                dec_ref_bits(_py, out);
            }
            return generator_did_not_stop(_py, gen_bits, "generator didn't stop after throw()");
        }
        let raised = take_pending_exception(_py);
        generator_exit_after_throw(_py, GeneratorProtocol::Sync, raised, value.bits(), tb_bits)
    })
}

fn contextlib_asyncgen_enter_impl(_py: &PyToken<'_>, agen_bits: u64) -> u64 {
    let payload = ContextlibAsyncGenEnterPayload::BYTES as u64;
    let future_bits =
        molt_future_new_attached_body(_py, contextlib_asyncgen_enter_poll_fn_addr(), payload);
    if obj_from_bits(future_bits).is_none() {
        return future_bits;
    }
    let future_ptr = ptr_from_bits(future_bits);
    if future_ptr.is_null() {
        return MoltObject::none().bits();
    }
    unsafe {
        let payload_ptr = future_ptr.cast::<ContextlibAsyncGenEnterPayload>();
        payload_ptr.write(ContextlibAsyncGenEnterPayload::initialized(
            MoltObject::none().bits(),
        ));
        payload_replace_borrowed(
            _py,
            payload_ptr,
            ContextlibAsyncGenEnterPayload::GENERATOR,
            agen_bits,
        );
    }
    future_bits
}

pub(crate) fn molt_contextlib_asyncgen_enter_attached_body(
    _py: &crate::PyToken<'_>,
    agen_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        contextlib_asyncgen_enter_impl(_py, agen_bits)
    })
}

fn contextlib_asyncgen_exit_impl(
    _py: &PyToken<'_>,
    agen_bits: u64,
    exc_type_bits: u64,
    exc_bits: u64,
    tb_bits: u64,
) -> u64 {
    let payload = ContextlibAsyncGenExitPayload::BYTES as u64;
    let future_bits =
        molt_future_new_attached_body(_py, contextlib_asyncgen_exit_poll_fn_addr(), payload);
    if obj_from_bits(future_bits).is_none() {
        return future_bits;
    }
    let future_ptr = ptr_from_bits(future_bits);
    if future_ptr.is_null() {
        return MoltObject::none().bits();
    }
    unsafe {
        let payload_ptr = future_ptr.cast::<ContextlibAsyncGenExitPayload>();
        payload_ptr.write(ContextlibAsyncGenExitPayload::initialized(
            MoltObject::none().bits(),
        ));
        payload_replace_borrowed(
            _py,
            payload_ptr,
            ContextlibAsyncGenExitPayload::GENERATOR,
            agen_bits,
        );
        payload_replace_borrowed(
            _py,
            payload_ptr,
            ContextlibAsyncGenExitPayload::EXC_TYPE,
            exc_type_bits,
        );
        payload_replace_borrowed(
            _py,
            payload_ptr,
            ContextlibAsyncGenExitPayload::EXCEPTION,
            exc_bits,
        );
        payload_replace_borrowed(
            _py,
            payload_ptr,
            ContextlibAsyncGenExitPayload::TRACEBACK,
            tb_bits,
        );
        payload_set_i64(
            payload_ptr,
            ContextlibAsyncGenExitPayload::MODE,
            ContextlibAsyncGenExitMode::Initial.word(),
        );
    }
    future_bits
}

pub(crate) fn molt_contextlib_asyncgen_exit_attached_body(
    _py: &crate::PyToken<'_>,
    agen_bits: u64,
    exc_type_bits: u64,
    exc_bits: u64,
    tb_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        contextlib_asyncgen_exit_impl(_py, agen_bits, exc_type_bits, exc_bits, tb_bits)
    })
}

pub(crate) fn molt_contextlib_suppress_match_attached_body(
    _py: &crate::PyToken<'_>,
    exc_type_bits: u64,
    exceptions_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        if obj_from_bits(exc_type_bits).is_none() {
            return MoltObject::from_bool(false).bits();
        }
        molt_issubclass_attached_body(_py, exc_type_bits, exceptions_bits)
    })
}

pub(crate) fn molt_contextlib_redirect_enter_attached_body(
    _py: &crate::PyToken<'_>,
    sys_bits: u64,
    stream_name_bits: u64,
    new_target_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let Some(stream_name) = string_obj_to_owned(obj_from_bits(stream_name_bits)) else {
            return raise_exception::<u64>(_py, BuiltinExc::TypeError, "stream name must be str");
        };
        let Some(name_bits) = dynamic_attr_name_bits(_py, stream_name.as_bytes()) else {
            return MoltObject::none().bits();
        };
        let missing = missing_bits(_py);
        let old_bits = molt_getattr_builtin_attached_body(_py, sys_bits, name_bits, missing);
        if exception_pending(_py) {
            dec_ref_bits(_py, name_bits);
            return MoltObject::none().bits();
        }
        let _ = molt_set_attr_name_attached_body(_py, sys_bits, name_bits, new_target_bits);
        dec_ref_bits(_py, name_bits);
        if exception_pending(_py) {
            if !obj_from_bits(old_bits).is_none() {
                dec_ref_bits(_py, old_bits);
            }
            return MoltObject::none().bits();
        }
        old_bits
    })
}

pub(crate) fn molt_contextlib_redirect_exit_attached_body(
    _py: &crate::PyToken<'_>,
    sys_bits: u64,
    stream_name_bits: u64,
    old_target_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let Some(stream_name) = string_obj_to_owned(obj_from_bits(stream_name_bits)) else {
            return raise_exception::<u64>(_py, BuiltinExc::TypeError, "stream name must be str");
        };
        let Some(name_bits) = dynamic_attr_name_bits(_py, stream_name.as_bytes()) else {
            return MoltObject::none().bits();
        };
        let _ = molt_set_attr_name_attached_body(_py, sys_bits, name_bits, old_target_bits);
        dec_ref_bits(_py, name_bits);
        if exception_pending(_py) {
            return MoltObject::none().bits();
        }
        MoltObject::from_bool(false).bits()
    })
}

pub(crate) fn molt_contextlib_exitstack_new_attached_body(_py: &crate::PyToken<'_>) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let ptr = Box::into_raw(Box::new(ExitStackHandle {
            callbacks: Vec::new(),
        })) as *mut u8;
        opaque_handle_bits(ptr)
    })
}

pub(crate) fn molt_contextlib_exitstack_drop_attached_body(
    _py: &crate::PyToken<'_>,
    handle_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let ptr = ptr_from_bits(handle_bits);
        if !ptr_live(ptr) {
            return MoltObject::none().bits();
        }
        release_ptr(ptr);
        let mut handle = unsafe { Box::from_raw(ptr as *mut ExitStackHandle) };
        for mut callback in handle.callbacks.drain(..) {
            callback.release_refs(_py);
        }
        MoltObject::none().bits()
    })
}

pub(crate) fn molt_contextlib_exitstack_push_attached_body(
    _py: &crate::PyToken<'_>,
    handle_bits: u64,
    callback_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let handle = match exitstack_from_bits_mut(_py, handle_bits) {
            Ok(handle) => handle,
            Err(bits) => return bits,
        };
        push_exit_callback(_py, handle, callback_bits)
    })
}

pub(crate) fn molt_contextlib_exitstack_push_callback_attached_body(
    _py: &crate::PyToken<'_>,
    handle_bits: u64,
    callback_bits: u64,
    args_bits: u64,
    kwargs_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let handle = match exitstack_from_bits_mut(_py, handle_bits) {
            Ok(handle) => handle,
            Err(bits) => return bits,
        };
        push_sync_callback(_py, handle, callback_bits, args_bits, kwargs_bits)
    })
}

pub(crate) fn molt_contextlib_async_exitstack_push_callback_attached_body(
    _py: &crate::PyToken<'_>,
    handle_bits: u64,
    callback_bits: u64,
    args_bits: u64,
    kwargs_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let handle = match exitstack_from_bits_mut(_py, handle_bits) {
            Ok(handle) => handle,
            Err(bits) => return bits,
        };
        push_async_callback(_py, handle, callback_bits, args_bits, kwargs_bits)
    })
}

pub(crate) fn molt_contextlib_async_exitstack_push_exit_attached_body(
    _py: &crate::PyToken<'_>,
    handle_bits: u64,
    exit_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let handle = match exitstack_from_bits_mut(_py, handle_bits) {
            Ok(handle) => handle,
            Err(bits) => return bits,
        };
        let Some(aexit_name_bits) = crate::NameId::DunderAexit.owned_bits(_py) else {
            return MoltObject::none().bits();
        };
        let lookup = crate::lookup_attribute(_py, exit_bits, aexit_name_bits);
        dec_ref_bits(_py, aexit_name_bits);
        let callback_bits = match lookup {
            crate::AttributeLookup::Found(bits) => bits,
            crate::AttributeLookup::Missing => exit_bits,
            crate::AttributeLookup::Error => return MoltObject::none().bits(),
        };

        let push_res = push_exit_callback(_py, handle, callback_bits);
        if callback_bits != exit_bits && !obj_from_bits(callback_bits).is_none() {
            dec_ref_bits(_py, callback_bits);
        }
        if exception_pending(_py) {
            return MoltObject::none().bits();
        }
        if !obj_from_bits(push_res).is_none() {
            dec_ref_bits(_py, push_res);
        }
        inc_ref_bits(_py, exit_bits);
        exit_bits
    })
}

pub(crate) fn molt_contextlib_exitstack_enter_context_attached_body(
    _py: &crate::PyToken<'_>,
    handle_bits: u64,
    cm_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let entered_bits = call_method0(_py, cm_bits, crate::NameId::DunderEnter);
        if exception_pending(_py) {
            let raised_bits = take_pending_exception(_py);
            if crate::builtins::exceptions::exception_matches_kind(
                _py,
                raised_bits,
                crate::BuiltinExc::AttributeError,
            ) {
                dec_ref_bits(_py, raised_bits);
                return raise_exception::<u64>(
                    _py,
                    BuiltinExc::TypeError,
                    "object does not support the context manager protocol",
                );
            }
            return rethrow_with_owned_exception(_py, raised_bits);
        }

        let Some(exit_name_bits) = crate::NameId::DunderExit.owned_bits(_py) else {
            if !obj_from_bits(entered_bits).is_none() {
                dec_ref_bits(_py, entered_bits);
            }
            return MoltObject::none().bits();
        };
        let lookup = crate::lookup_attribute(_py, cm_bits, exit_name_bits);
        dec_ref_bits(_py, exit_name_bits);
        let exit_bits = match lookup {
            crate::AttributeLookup::Found(bits) => bits,
            crate::AttributeLookup::Missing => {
                dec_ref_bits(_py, entered_bits);
                return raise_exception::<u64>(
                    _py,
                    BuiltinExc::TypeError,
                    "object does not support the context manager protocol",
                );
            }
            crate::AttributeLookup::Error => {
                dec_ref_bits(_py, entered_bits);
                return MoltObject::none().bits();
            }
        };

        let push_res = {
            let handle = match exitstack_from_bits_mut(_py, handle_bits) {
                Ok(handle) => handle,
                Err(bits) => {
                    dec_ref_bits(_py, exit_bits);
                    if !obj_from_bits(entered_bits).is_none() {
                        dec_ref_bits(_py, entered_bits);
                    }
                    return bits;
                }
            };
            push_exit_callback(_py, handle, exit_bits)
        };
        dec_ref_bits(_py, exit_bits);
        if exception_pending(_py) {
            if !obj_from_bits(entered_bits).is_none() {
                dec_ref_bits(_py, entered_bits);
            }
            return MoltObject::none().bits();
        }
        if !obj_from_bits(push_res).is_none() {
            dec_ref_bits(_py, push_res);
        }
        entered_bits
    })
}

pub(crate) fn molt_contextlib_exitstack_pop_all_attached_body(
    _py: &crate::PyToken<'_>,
    handle_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let handle = match exitstack_from_bits_mut(_py, handle_bits) {
            Ok(handle) => handle,
            Err(bits) => return bits,
        };
        let mut new_handle = ExitStackHandle {
            callbacks: Vec::new(),
        };
        std::mem::swap(&mut handle.callbacks, &mut new_handle.callbacks);
        let ptr = Box::into_raw(Box::new(new_handle)) as *mut u8;
        opaque_handle_bits(ptr)
    })
}

pub(crate) fn molt_contextlib_exitstack_exit_attached_body(
    _py: &crate::PyToken<'_>,
    handle_bits: u64,
    exc_type_bits: u64,
    exc_bits: u64,
    tb_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let none_bits = MoltObject::none().bits();
        let received_exc = !obj_from_bits(exc_type_bits).is_none();
        let mut current =
            [exc_type_bits, exc_bits, tb_bits].map(|bits| ExceptionValue::pin(_py, bits));
        let mut current_exc_owned = false;
        let mut suppressed = false;

        loop {
            let callback = {
                let handle = match exitstack_from_bits_mut(_py, handle_bits) {
                    Ok(handle) => handle,
                    Err(bits) => return bits,
                };
                handle.callbacks.pop()
            };
            let Some(mut callback) = callback else {
                break;
            };

            let out = match callback.kind {
                ExitStackCallbackKind::Exit => unsafe {
                    call_callable3(
                        _py,
                        callback.callback_bits,
                        current[0].bits(),
                        current[1].bits(),
                        current[2].bits(),
                    )
                },
                ExitStackCallbackKind::SyncCallback => call_with_star_kwargs(
                    _py,
                    callback.callback_bits,
                    callback.args_bits,
                    callback.kwargs_bits,
                ),
                ExitStackCallbackKind::AsyncCallback => {
                    callback.release_refs(_py);
                    return raise_exception::<u64>(
                        _py,
                        BuiltinExc::TypeError,
                        "async callback cannot run in ExitStack",
                    );
                }
            };
            callback.release_refs(_py);
            let out = ExceptionValue::adopt(_py, out);
            let callback_suppressed = !exception_pending(_py)
                && callback.kind == ExitStackCallbackKind::Exit
                && is_truthy(_py, obj_from_bits(out.bits()));
            if exception_pending(_py) {
                let new_exc = ExceptionValue::adopt(_py, take_pending_exception(_py));
                let Some(new_current) = exit_exception_triple(_py, new_exc) else {
                    return MoltObject::none().bits();
                };
                current = new_current;
                current_exc_owned = true;
                suppressed = false;
                continue;
            }
            if callback_suppressed {
                current = std::array::from_fn(|_| ExceptionValue::pin(_py, none_bits));
                current_exc_owned = false;
                suppressed = true;
            }
        }

        if current_exc_owned && !obj_from_bits(current[1].bits()).is_none() {
            let [_, value, _] = current;
            return rethrow_with_owned_exception(_py, value.into_bits());
        }

        let result = if received_exc && obj_from_bits(current[0].bits()).is_none() {
            true
        } else if obj_from_bits(current[0].bits()).is_none() {
            suppressed
        } else {
            false
        };
        MoltObject::from_bool(result).bits()
    })
}

pub(crate) fn molt_contextlib_async_exitstack_enter_context_attached_body(
    _py: &crate::PyToken<'_>,
    handle_bits: u64,
    cm_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let payload = ContextlibAsyncExitStackEnterPayload::BYTES as u64;
        let future_bits = molt_future_new_attached_body(
            _py,
            contextlib_async_exitstack_enter_context_poll_fn_addr(),
            payload,
        );
        if obj_from_bits(future_bits).is_none() {
            return future_bits;
        }
        let future_ptr = ptr_from_bits(future_bits);
        if future_ptr.is_null() {
            return MoltObject::none().bits();
        }
        unsafe {
            let payload_ptr = future_ptr.cast::<ContextlibAsyncExitStackEnterPayload>();
            payload_ptr.write(ContextlibAsyncExitStackEnterPayload::initialized(
                MoltObject::none().bits(),
            ));
            ContextlibAsyncExitStackEnterPayload::HANDLE
                .address(payload_ptr)
                .write(handle_bits);
            payload_replace_borrowed(
                _py,
                payload_ptr,
                ContextlibAsyncExitStackEnterPayload::MANAGER,
                cm_bits,
            );
        }
        future_bits
    })
}

pub(crate) fn molt_contextlib_async_exitstack_exit_attached_body(
    _py: &crate::PyToken<'_>,
    handle_bits: u64,
    exc_type_bits: u64,
    exc_bits: u64,
    tb_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let payload = ContextlibAsyncExitStackExitPayload::BYTES as u64;
        let future_bits = molt_future_new_attached_body(
            _py,
            contextlib_async_exitstack_exit_poll_fn_addr(),
            payload,
        );
        if obj_from_bits(future_bits).is_none() {
            return future_bits;
        }
        let future_ptr = ptr_from_bits(future_bits);
        if future_ptr.is_null() {
            return MoltObject::none().bits();
        }
        unsafe {
            let payload_ptr = future_ptr.cast::<ContextlibAsyncExitStackExitPayload>();
            payload_ptr.write(ContextlibAsyncExitStackExitPayload::initialized(
                MoltObject::none().bits(),
            ));
            ContextlibAsyncExitStackExitPayload::HANDLE
                .address(payload_ptr)
                .write(handle_bits);
            inc_ref_bits(_py, exc_type_bits);
            inc_ref_bits(_py, exc_bits);
            inc_ref_bits(_py, tb_bits);
            async_exitstack_publish_current_owned(
                _py,
                payload_ptr,
                [exc_type_bits, exc_bits, tb_bits],
                false,
                false,
            );
            payload_set_bool(
                payload_ptr,
                ContextlibAsyncExitStackExitPayload::RECEIVED_EXC,
                !obj_from_bits(exc_type_bits).is_none(),
            );
            payload_set_i64(
                payload_ptr,
                ContextlibAsyncExitStackExitPayload::ACTIVE_KIND,
                ContextlibExitStackAwait::Inactive.word(),
            );
        }
        future_bits
    })
}

/// # Safety
/// - `obj_bits` must reference a valid contextlib asyncgen-enter future object.
pub(crate) unsafe fn molt_contextlib_asyncgen_enter_poll_attached_body(
    _py: &crate::PyToken<'_>,
    obj_bits: u64,
) -> i64 {
    unsafe {
        crate::with_attached_entry_nopanic!(_py, _py, {
            let obj_ptr = ptr_from_bits(obj_bits);
            if obj_ptr.is_null() {
                return MoltObject::none().bits() as i64;
            }
            let payload_bytes = crate::object::object_payload_size(obj_ptr);
            if payload_bytes < ContextlibAsyncGenEnterPayload::BYTES {
                return raise_exception::<i64>(
                    _py,
                    BuiltinExc::RuntimeError,
                    "invalid contextlib async payload",
                );
            }
            let payload_ptr = obj_ptr.cast::<ContextlibAsyncGenEnterPayload>();

            if crate::object::object_state(obj_ptr) == ContextlibPollPhase::Initial.word() {
                let agen_bits =
                    payload_slot(payload_ptr, ContextlibAsyncGenEnterPayload::GENERATOR);
                let await_bits = call_method0(_py, agen_bits, crate::NameId::DunderAnext);
                if exception_pending(_py) {
                    let raised_bits = take_pending_exception(_py);
                    if crate::builtins::exceptions::exception_matches_kind(
                        _py,
                        raised_bits,
                        crate::BuiltinExc::StopAsyncIteration,
                    ) {
                        return generator_did_not_yield(_py, raised_bits) as i64;
                    }
                    return rethrow_with_owned_exception(_py, raised_bits) as i64;
                }
                let await_bits = async_result_poll_owned(_py, await_bits);
                if exception_pending(_py) {
                    return MoltObject::none().bits() as i64;
                }
                payload_replace_owned(
                    _py,
                    payload_ptr,
                    ContextlibAsyncGenEnterPayload::AWAITABLE,
                    await_bits,
                );
                crate::object::object_set_state(obj_ptr, ContextlibPollPhase::Awaiting.word());
            }

            let await_bits = payload_slot(payload_ptr, ContextlibAsyncGenEnterPayload::AWAITABLE);
            if obj_from_bits(await_bits).is_none() {
                return raise_exception::<i64>(
                    _py,
                    BuiltinExc::RuntimeError,
                    "invalid contextlib async state",
                );
            }
            let res = molt_future_poll_attached_body(_py, await_bits);
            if res == pending_bits_i64() {
                return res;
            }
            payload_clear(_py, payload_ptr, ContextlibAsyncGenEnterPayload::AWAITABLE);
            if exception_pending(_py) {
                let raised_bits = take_pending_exception(_py);
                if crate::builtins::exceptions::exception_matches_kind(
                    _py,
                    raised_bits,
                    crate::BuiltinExc::StopAsyncIteration,
                ) {
                    return generator_did_not_yield(_py, raised_bits) as i64;
                }
                return rethrow_with_owned_exception(_py, raised_bits) as i64;
            }
            res
        })
    }
}

/// # Safety
/// - `obj_bits` must reference a valid contextlib asyncgen-exit future object.
pub(crate) unsafe fn molt_contextlib_asyncgen_exit_poll_attached_body(
    _py: &crate::PyToken<'_>,
    obj_bits: u64,
) -> i64 {
    unsafe {
        crate::with_attached_entry_nopanic!(_py, _py, {
            let obj_ptr = ptr_from_bits(obj_bits);
            if obj_ptr.is_null() {
                return MoltObject::none().bits() as i64;
            }
            let payload_bytes = crate::object::object_payload_size(obj_ptr);
            if payload_bytes < ContextlibAsyncGenExitPayload::BYTES {
                return raise_exception::<i64>(
                    _py,
                    BuiltinExc::RuntimeError,
                    "invalid contextlib async payload",
                );
            }
            let payload_ptr = obj_ptr.cast::<ContextlibAsyncGenExitPayload>();

            if crate::object::object_state(obj_ptr) == ContextlibPollPhase::Initial.word() {
                let agen_bits = payload_slot(payload_ptr, ContextlibAsyncGenExitPayload::GENERATOR);
                let exc_type_bits =
                    payload_slot(payload_ptr, ContextlibAsyncGenExitPayload::EXC_TYPE);
                let exc_bits = payload_slot(payload_ptr, ContextlibAsyncGenExitPayload::EXCEPTION);
                let tb_bits = payload_slot(payload_ptr, ContextlibAsyncGenExitPayload::TRACEBACK);

                if obj_from_bits(exc_type_bits).is_none() {
                    let await_bits = call_method0(_py, agen_bits, crate::NameId::DunderAnext);
                    if exception_pending(_py) {
                        let raised_bits = take_pending_exception(_py);
                        return asyncgen_exit_handle_exception(
                            _py,
                            Some(ContextlibAsyncGenExitMode::Next),
                            raised_bits,
                            MoltObject::none().bits(),
                            MoltObject::none().bits(),
                        );
                    }
                    let await_bits = async_result_poll_owned(_py, await_bits);
                    if exception_pending(_py) {
                        return MoltObject::none().bits() as i64;
                    }
                    payload_replace_owned(
                        _py,
                        payload_ptr,
                        ContextlibAsyncGenExitPayload::AWAITABLE,
                        await_bits,
                    );
                    payload_set_i64(
                        payload_ptr,
                        ContextlibAsyncGenExitPayload::MODE,
                        ContextlibAsyncGenExitMode::Next.word(),
                    );
                    crate::object::object_set_state(obj_ptr, ContextlibPollPhase::Awaiting.word());
                    return pending_bits_i64();
                }

                let normalized_exc =
                    match normalize_exit_exception(_py, exc_type_bits, exc_bits, tb_bits) {
                        Ok(bits) => bits,
                        Err(bits) => return rethrow_with_owned_exception(_py, bits) as i64,
                    };
                payload_replace_owned(
                    _py,
                    payload_ptr,
                    ContextlibAsyncGenExitPayload::NORMALIZED_EXC,
                    normalized_exc,
                );
                let await_bits =
                    call_method1(_py, agen_bits, crate::NameId::Athrow, normalized_exc);
                if exception_pending(_py) {
                    let raised_bits = take_pending_exception(_py);
                    return asyncgen_exit_handle_exception(
                        _py,
                        Some(ContextlibAsyncGenExitMode::Throw),
                        raised_bits,
                        payload_slot(payload_ptr, ContextlibAsyncGenExitPayload::NORMALIZED_EXC),
                        tb_bits,
                    );
                }
                let await_bits = async_result_poll_owned(_py, await_bits);
                if exception_pending(_py) {
                    return MoltObject::none().bits() as i64;
                }
                payload_replace_owned(
                    _py,
                    payload_ptr,
                    ContextlibAsyncGenExitPayload::AWAITABLE,
                    await_bits,
                );
                payload_set_i64(
                    payload_ptr,
                    ContextlibAsyncGenExitPayload::MODE,
                    ContextlibAsyncGenExitMode::Throw.word(),
                );
                crate::object::object_set_state(obj_ptr, ContextlibPollPhase::Awaiting.word());
                return pending_bits_i64();
            }

            let await_bits = payload_slot(payload_ptr, ContextlibAsyncGenExitPayload::AWAITABLE);
            if obj_from_bits(await_bits).is_none() {
                return raise_exception::<i64>(
                    _py,
                    BuiltinExc::RuntimeError,
                    "invalid contextlib async state",
                );
            }
            let res = molt_future_poll_attached_body(_py, await_bits);
            if res == pending_bits_i64() {
                return res;
            }
            payload_clear(_py, payload_ptr, ContextlibAsyncGenExitPayload::AWAITABLE);

            let mode = ContextlibAsyncGenExitMode::decode(payload_i64(
                payload_ptr,
                ContextlibAsyncGenExitPayload::MODE,
            ));
            let normalized_exc_bits =
                payload_slot(payload_ptr, ContextlibAsyncGenExitPayload::NORMALIZED_EXC);
            if exception_pending(_py) {
                let raised_bits = take_pending_exception(_py);
                let tb_bits = payload_slot(payload_ptr, ContextlibAsyncGenExitPayload::TRACEBACK);
                return asyncgen_exit_handle_exception(
                    _py,
                    mode,
                    raised_bits,
                    normalized_exc_bits,
                    tb_bits,
                );
            }

            if !obj_from_bits(res as u64).is_none() {
                dec_ref_bits(_py, res as u64);
            }
            if mode == Some(ContextlibAsyncGenExitMode::Next) {
                return raise_exception::<i64>(
                    _py,
                    BuiltinExc::RuntimeError,
                    "generator didn't stop",
                );
            }
            if mode == Some(ContextlibAsyncGenExitMode::Throw) {
                let agen_bits = payload_slot(payload_ptr, ContextlibAsyncGenExitPayload::GENERATOR);
                match asyncgen_state_closed(_py, agen_bits) {
                    Ok(true) => return MoltObject::from_bool(true).bits() as i64,
                    Ok(false) => {}
                    Err(bits) => return bits as i64,
                }
                return raise_exception::<i64>(
                    _py,
                    BuiltinExc::RuntimeError,
                    "generator didn't stop after athrow()",
                );
            }
            raise_exception::<i64>(
                _py,
                BuiltinExc::RuntimeError,
                "invalid contextlib async state",
            )
        })
    }
}

/// # Safety
/// - `obj_bits` must reference a valid contextlib async enter-context future object.
pub(crate) unsafe fn molt_contextlib_async_exitstack_enter_context_poll_attached_body(
    _py: &crate::PyToken<'_>,
    obj_bits: u64,
) -> i64 {
    unsafe {
        crate::with_attached_entry_nopanic!(_py, _py, {
            let obj_ptr = ptr_from_bits(obj_bits);
            if obj_ptr.is_null() {
                return MoltObject::none().bits() as i64;
            }
            let payload_bytes = crate::object::object_payload_size(obj_ptr);
            if payload_bytes < ContextlibAsyncExitStackEnterPayload::BYTES {
                return raise_exception::<i64>(
                    _py,
                    BuiltinExc::RuntimeError,
                    "invalid contextlib async payload",
                );
            }
            let payload_ptr = obj_ptr.cast::<ContextlibAsyncExitStackEnterPayload>();

            if crate::object::object_state(obj_ptr) == ContextlibPollPhase::Initial.word() {
                let cm_bits =
                    payload_slot(payload_ptr, ContextlibAsyncExitStackEnterPayload::MANAGER);
                let await_bits = call_method0(_py, cm_bits, crate::NameId::DunderAenter);
                if exception_pending(_py) {
                    let raised_bits = take_pending_exception(_py);
                    if crate::builtins::exceptions::exception_matches_kind(
                        _py,
                        raised_bits,
                        crate::BuiltinExc::AttributeError,
                    ) {
                        dec_ref_bits(_py, raised_bits);
                        return raise_exception::<i64>(
                            _py,
                            BuiltinExc::TypeError,
                            "object does not support the asynchronous context manager protocol",
                        );
                    }
                    return rethrow_with_owned_exception(_py, raised_bits) as i64;
                }
                let await_bits = async_result_poll_owned(_py, await_bits);
                if exception_pending(_py) {
                    return MoltObject::none().bits() as i64;
                }
                payload_replace_owned(
                    _py,
                    payload_ptr,
                    ContextlibAsyncExitStackEnterPayload::AWAITABLE,
                    await_bits,
                );
                crate::object::object_set_state(obj_ptr, ContextlibPollPhase::Awaiting.word());
                return pending_bits_i64();
            }

            let await_bits =
                payload_slot(payload_ptr, ContextlibAsyncExitStackEnterPayload::AWAITABLE);
            if obj_from_bits(await_bits).is_none() {
                return raise_exception::<i64>(
                    _py,
                    BuiltinExc::RuntimeError,
                    "invalid contextlib async state",
                );
            }
            let res = molt_future_poll_attached_body(_py, await_bits);
            if res == pending_bits_i64() {
                return res;
            }
            payload_clear(
                _py,
                payload_ptr,
                ContextlibAsyncExitStackEnterPayload::AWAITABLE,
            );
            if exception_pending(_py) {
                return res;
            }

            let cm_bits = payload_slot(payload_ptr, ContextlibAsyncExitStackEnterPayload::MANAGER);
            let Some(exit_name_bits) = crate::NameId::DunderAexit.owned_bits(_py) else {
                return MoltObject::none().bits() as i64;
            };
            let lookup = crate::lookup_attribute(_py, cm_bits, exit_name_bits);
            dec_ref_bits(_py, exit_name_bits);
            let exit_bits = match lookup {
                crate::AttributeLookup::Found(bits) => bits,
                crate::AttributeLookup::Missing => {
                    return raise_exception::<i64>(
                        _py,
                        BuiltinExc::TypeError,
                        "object does not support the asynchronous context manager protocol",
                    );
                }
                crate::AttributeLookup::Error => return MoltObject::none().bits() as i64,
            };

            let handle_bits =
                payload_slot(payload_ptr, ContextlibAsyncExitStackEnterPayload::HANDLE);
            let push_res = {
                let handle = match exitstack_from_bits_mut(_py, handle_bits) {
                    Ok(handle) => handle,
                    Err(bits) => {
                        dec_ref_bits(_py, exit_bits);
                        return bits as i64;
                    }
                };
                push_exit_callback(_py, handle, exit_bits)
            };
            dec_ref_bits(_py, exit_bits);
            if exception_pending(_py) {
                return MoltObject::none().bits() as i64;
            }
            if !obj_from_bits(push_res).is_none() {
                dec_ref_bits(_py, push_res);
            }
            res
        })
    }
}

/// # Safety
/// - `obj_bits` must reference a valid contextlib async exitstack-exit future object.
pub(crate) unsafe fn molt_contextlib_async_exitstack_exit_poll_attached_body(
    _py: &crate::PyToken<'_>,
    obj_bits: u64,
) -> i64 {
    unsafe {
        crate::with_attached_entry_nopanic!(_py, _py, {
            let obj_ptr = ptr_from_bits(obj_bits);
            if obj_ptr.is_null() {
                return MoltObject::none().bits() as i64;
            }
            let payload_bytes = crate::object::object_payload_size(obj_ptr);
            if payload_bytes < ContextlibAsyncExitStackExitPayload::BYTES {
                return raise_exception::<i64>(
                    _py,
                    BuiltinExc::RuntimeError,
                    "invalid contextlib async payload",
                );
            }
            let payload_ptr = obj_ptr.cast::<ContextlibAsyncExitStackExitPayload>();

            loop {
                let active_await_bits = payload_slot(
                    payload_ptr,
                    ContextlibAsyncExitStackExitPayload::ACTIVE_AWAIT,
                );
                if !obj_from_bits(active_await_bits).is_none() {
                    let active_kind = ContextlibExitStackAwait::decode(payload_i64(
                        payload_ptr,
                        ContextlibAsyncExitStackExitPayload::ACTIVE_KIND,
                    ));
                    let res = molt_future_poll_attached_body(_py, active_await_bits);
                    if res == pending_bits_i64() {
                        return res;
                    }
                    let res = ExceptionValue::adopt(_py, res as u64);
                    async_exitstack_replace_active_owned(
                        _py,
                        payload_ptr,
                        MoltObject::none().bits(),
                        ContextlibExitStackAwait::Inactive,
                    );

                    if exception_pending(_py) {
                        let new_exc_bits = take_pending_exception(_py);
                        if !async_exitstack_set_current_exception_owned(
                            _py,
                            payload_ptr,
                            new_exc_bits,
                        ) {
                            return MoltObject::none().bits() as i64;
                        }
                        continue;
                    }

                    if active_kind == Some(ContextlibExitStackAwait::Exit) {
                        let callback_suppressed = is_truthy(_py, obj_from_bits(res.bits()));
                        if exception_pending(_py) {
                            let new_exc_bits = take_pending_exception(_py);
                            if !async_exitstack_set_current_exception_owned(
                                _py,
                                payload_ptr,
                                new_exc_bits,
                            ) {
                                return MoltObject::none().bits() as i64;
                            }
                            continue;
                        }
                        if callback_suppressed {
                            async_exitstack_suppress_current(_py, payload_ptr);
                        }
                    }
                    continue;
                }

                let handle_bits =
                    payload_slot(payload_ptr, ContextlibAsyncExitStackExitPayload::HANDLE);
                let callback = {
                    let handle = match exitstack_from_bits_mut(_py, handle_bits) {
                        Ok(handle) => handle,
                        Err(bits) => return bits as i64,
                    };
                    handle.callbacks.pop()
                };
                let Some(mut callback) = callback else {
                    let current_exc_bits =
                        payload_slot(payload_ptr, ContextlibAsyncExitStackExitPayload::CUR_EXC);
                    let current_exc_owned = payload_bool(
                        payload_ptr,
                        ContextlibAsyncExitStackExitPayload::CUR_EXC_OWNED,
                    );
                    if current_exc_owned && !obj_from_bits(current_exc_bits).is_none() {
                        inc_ref_bits(_py, current_exc_bits);
                        async_exitstack_clear_current(_py, payload_ptr);
                        return rethrow_with_owned_exception(_py, current_exc_bits) as i64;
                    }
                    let result = async_exitstack_result(payload_ptr);
                    async_exitstack_clear_current(_py, payload_ptr);
                    return MoltObject::from_bool(result).bits() as i64;
                };

                let callback_kind = callback.kind;
                let current_type_bits =
                    payload_slot(payload_ptr, ContextlibAsyncExitStackExitPayload::CUR_TYPE);
                let current_exc_bits =
                    payload_slot(payload_ptr, ContextlibAsyncExitStackExitPayload::CUR_EXC);
                let current_tb_bits =
                    payload_slot(payload_ptr, ContextlibAsyncExitStackExitPayload::CUR_TB);

                let out = match callback_kind {
                    ExitStackCallbackKind::Exit => call_callable3(
                        _py,
                        callback.callback_bits,
                        current_type_bits,
                        current_exc_bits,
                        current_tb_bits,
                    ),
                    ExitStackCallbackKind::SyncCallback => {
                        callback.release_refs(_py);
                        return raise_exception::<i64>(
                            _py,
                            BuiltinExc::TypeError,
                            "synchronous callback cannot run in AsyncExitStack",
                        );
                    }
                    ExitStackCallbackKind::AsyncCallback => call_with_star_kwargs(
                        _py,
                        callback.callback_bits,
                        callback.args_bits,
                        callback.kwargs_bits,
                    ),
                };
                let out = ExceptionValue::adopt(_py, out);
                callback.release_refs(_py);

                if exception_pending(_py) {
                    let new_exc_bits = take_pending_exception(_py);
                    if !async_exitstack_set_current_exception_owned(_py, payload_ptr, new_exc_bits)
                    {
                        return MoltObject::none().bits() as i64;
                    }
                    continue;
                }

                let awaitable = async_result_poll_owned(_py, out.into_bits());
                if exception_pending(_py) {
                    let new_exc_bits = take_pending_exception(_py);
                    if !async_exitstack_set_current_exception_owned(_py, payload_ptr, new_exc_bits)
                    {
                        return MoltObject::none().bits() as i64;
                    }
                    continue;
                }
                let active_kind = if callback_kind == ExitStackCallbackKind::Exit {
                    ContextlibExitStackAwait::Exit
                } else {
                    ContextlibExitStackAwait::Callback
                };
                async_exitstack_replace_active_owned(_py, payload_ptr, awaitable, active_kind);
            }
        })
    }
}

include!("../attached_exports_generated/builtins/contextlib.rs");

#[cfg(test)]
mod payload_publication_tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, AtomicUsize, Ordering};

    static CALLBACK_OWNER: AtomicU64 = AtomicU64::new(0);
    static CALLBACK_CALLS: AtomicUsize = AtomicUsize::new(0);
    static EXPECT_SUPPRESSED: AtomicBool = AtomicBool::new(false);
    static EXPECT_AWAIT: AtomicU64 = AtomicU64::new(0);
    static EXPECT_KIND: AtomicI64 = AtomicI64::new(0);

    extern "C" fn value(__context: u64, _argument: u64) -> u64 {
        assert_eq!(
            __context,
            crate::state::molt_attached_context(),
            "Python callback context identity"
        );
        let __py = unsafe { crate::PyToken::from_attached_context(__context) };

        MoltObject::none().bits()
    }

    extern "C" fn exception_released(__context: u64, _weak: u64) -> u64 {
        assert_eq!(
            __context,
            crate::state::molt_attached_context(),
            "Python callback context identity"
        );
        let __py = unsafe { crate::PyToken::from_attached_context(__context) };

        {
            let py = __py;
            let payload = ptr_from_bits(CALLBACK_OWNER.load(Ordering::Relaxed))
                .cast::<ContextlibAsyncExitStackExitPayload>();
            let suppressed = EXPECT_SUPPRESSED.load(Ordering::Relaxed);
            unsafe {
                for index in 0..3 {
                    let expected = if suppressed {
                        MoltObject::none().bits()
                    } else {
                        MoltObject::from_int(11 + index as i64).bits()
                    };
                    assert_eq!(
                        payload.cast::<u64>().add(1 + index).read(),
                        expected,
                        "callback observed a partially published exception triple"
                    );
                }
                assert_eq!(
                    payload_bool(payload, ContextlibAsyncExitStackExitPayload::SUPPRESSED),
                    suppressed
                );
                assert_eq!(
                    payload_bool(payload, ContextlibAsyncExitStackExitPayload::CUR_EXC_OWNED),
                    !suppressed
                );
                async_exitstack_publish_current_owned(
                    py,
                    payload,
                    [MoltObject::from_int(77).bits(); 3],
                    false,
                    true,
                );
            }
            CALLBACK_CALLS.fetch_add(1, Ordering::Relaxed);
            MoltObject::none().bits()
        }
    }

    extern "C" fn await_released(__context: u64, _weak: u64) -> u64 {
        assert_eq!(
            __context,
            crate::state::molt_attached_context(),
            "Python callback context identity"
        );
        let __py = unsafe { crate::PyToken::from_attached_context(__context) };

        {
            let py = __py;
            let payload = ptr_from_bits(CALLBACK_OWNER.load(Ordering::Relaxed))
                .cast::<ContextlibAsyncExitStackExitPayload>();
            unsafe {
                assert_eq!(
                    payload_slot(payload, ContextlibAsyncExitStackExitPayload::ACTIVE_AWAIT),
                    EXPECT_AWAIT.load(Ordering::Relaxed)
                );
                assert_eq!(
                    payload_i64(payload, ContextlibAsyncExitStackExitPayload::ACTIVE_KIND),
                    EXPECT_KIND.load(Ordering::Relaxed)
                );
                async_exitstack_replace_active_owned(
                    py,
                    payload,
                    MoltObject::from_int(77).bits(),
                    ContextlibExitStackAwait::Exit,
                );
            }
            CALLBACK_CALLS.fetch_add(1, Ordering::Relaxed);
            MoltObject::none().bits()
        }
    }

    fn function(py: &PyToken<'_>, address: *const ()) -> u64 {
        let ptr = crate::object::builders::alloc_test_function_obj(
            py,
            crate::provenance::abi::expose_function_address(address),
            1,
        );
        assert!(!ptr.is_null());
        unsafe { crate::object::layout::function_set_call_target_ptr(ptr, address) };
        MoltObject::from_ptr(ptr).bits()
    }

    fn watched(py: &PyToken<'_>, value: u64, callback: u64) -> u64 {
        let class = crate::builtins::weakref_type::molt_weakref_reference_type_attached_body(py);
        let weak = crate::builtins::weakref_type::molt_weakref_new_attached_body(
            py, class, value, callback,
        );
        dec_ref_bits(py, class);
        assert!(!exception_pending(py));
        weak
    }

    fn owner(py: &crate::PyToken<'_>) -> u64 {
        let owner =
            crate::molt_alloc_attached_body(py, ContextlibAsyncExitStackExitPayload::BYTES as u64);
        let ptr = ptr_from_bits(owner).cast::<ContextlibAsyncExitStackExitPayload>();
        assert!(!ptr.is_null());
        unsafe {
            ptr.write(ContextlibAsyncExitStackExitPayload::initialized(
                MoltObject::none().bits(),
            ))
        };
        crate::molt_object_publish_initialized_attached_body(py, owner);
        owner
    }

    #[test]
    fn payload_reference_exception_publication_retires_the_complete_triple_and_keeps_callback_state()
     {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            let none = MoltObject::none().bits();
            // Function objects are weakref-capable ownership probes for the three
            // reference slots; no exception dispatch is performed in this test.
            for suppressed in [false, true] {
                let owner = owner(py);
                let payload = ptr_from_bits(owner).cast::<ContextlibAsyncExitStackExitPayload>();
                let hook = function(py, exception_released as *const ());
                let values: [u64; 3] = std::array::from_fn(|_| function(py, value as *const ()));
                let weak: [u64; 3] = std::array::from_fn(|index| {
                    watched(py, values[index], if index == 0 { hook } else { none })
                });
                unsafe {
                    async_exitstack_publish_current_owned(py, payload, values, false, true);
                    payload_replace_borrowed(
                        py,
                        payload,
                        ContextlibAsyncExitStackExitPayload::CUR_TYPE,
                        values[0],
                    );
                    let retained =
                        crate::builtins::weakref_type::molt_weakref_call_attached_body(py, weak[0]);
                    assert_eq!(
                        retained, values[0],
                        "borrowed self-assignment lost the sole owner"
                    );
                    payload_replace_owned(
                        py,
                        payload,
                        ContextlibAsyncExitStackExitPayload::CUR_TYPE,
                        retained,
                    );
                }
                CALLBACK_OWNER.store(owner, Ordering::Relaxed);
                CALLBACK_CALLS.store(0, Ordering::Relaxed);
                EXPECT_SUPPRESSED.store(suppressed, Ordering::Relaxed);
                unsafe {
                    if suppressed {
                        async_exitstack_suppress_current(py, payload);
                    } else {
                        async_exitstack_publish_current_owned(
                            py,
                            payload,
                            std::array::from_fn(|index| {
                                MoltObject::from_int(11 + index as i64).bits()
                            }),
                            false,
                            true,
                        );
                    }
                    assert_eq!(CALLBACK_CALLS.load(Ordering::Relaxed), 1);
                    for (index, owner) in weak.iter().enumerate() {
                        assert_eq!(
                            payload.cast::<u64>().add(1 + index).read(),
                            MoltObject::from_int(77).bits()
                        );
                        assert!(
                            obj_from_bits(
                                crate::builtins::weakref_type::molt_weakref_call_attached_body(
                                    py, *owner
                                )
                            )
                            .is_none(),
                            "displaced owner leaked"
                        );
                    }
                    assert!(!payload_bool(
                        payload,
                        ContextlibAsyncExitStackExitPayload::SUPPRESSED
                    ));
                    assert!(payload_bool(
                        payload,
                        ContextlibAsyncExitStackExitPayload::CUR_EXC_OWNED
                    ));
                    async_exitstack_clear_current(py, payload);
                }
                CALLBACK_OWNER.store(0, Ordering::Relaxed);
                for bits in weak {
                    dec_ref_bits(py, bits);
                }
                dec_ref_bits(py, hook);
                dec_ref_bits(py, owner);
                assert!(!exception_pending(py));
            }
        });
    }

    #[test]
    fn payload_reference_active_await_publication_keeps_kind_coherent_through_callback_reentry() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            for kind in [
                ContextlibExitStackAwait::Inactive,
                ContextlibExitStackAwait::Callback,
            ] {
                let owner = owner(py);
                let payload = ptr_from_bits(owner).cast::<ContextlibAsyncExitStackExitPayload>();
                let old = function(py, value as *const ());
                let hook = function(py, await_released as *const ());
                let weak = watched(py, old, hook);
                unsafe {
                    async_exitstack_replace_active_owned(
                        py,
                        payload,
                        old,
                        ContextlibExitStackAwait::Exit,
                    )
                };
                let next = if kind == ContextlibExitStackAwait::Inactive {
                    MoltObject::none().bits()
                } else {
                    MoltObject::from_int(11).bits()
                };
                CALLBACK_OWNER.store(owner, Ordering::Relaxed);
                CALLBACK_CALLS.store(0, Ordering::Relaxed);
                EXPECT_AWAIT.store(next, Ordering::Relaxed);
                EXPECT_KIND.store(kind.word(), Ordering::Relaxed);
                unsafe {
                    async_exitstack_replace_active_owned(py, payload, next, kind);
                    assert_eq!(CALLBACK_CALLS.load(Ordering::Relaxed), 1);
                    assert_eq!(
                        payload_slot(payload, ContextlibAsyncExitStackExitPayload::ACTIVE_AWAIT),
                        MoltObject::from_int(77).bits()
                    );
                    assert_eq!(
                        payload_i64(payload, ContextlibAsyncExitStackExitPayload::ACTIVE_KIND),
                        ContextlibExitStackAwait::Exit.word()
                    );
                }
                assert!(
                    obj_from_bits(
                        crate::builtins::weakref_type::molt_weakref_call_attached_body(py, weak)
                    )
                    .is_none()
                );
                CALLBACK_OWNER.store(0, Ordering::Relaxed);
                dec_ref_bits(py, weak);
                dec_ref_bits(py, hook);
                dec_ref_bits(py, owner);
                assert!(!exception_pending(py));
            }
        });
    }
}
