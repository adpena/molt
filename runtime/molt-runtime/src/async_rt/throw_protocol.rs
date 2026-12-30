//! Shared throw argument transport and exception normalization.
//!
//! Public variadic calls own a tuple of one to three arguments. Internal
//! cancellation/close paths already own a canonical exception instance. The
//! tuple is kept intact during delegation and normalized only at its receiver.

use crate::BuiltinExc;
use crate::builtins::exceptions::{
    ExceptionFieldSlot, ExceptionValue, exception_class, exception_class_is_subtype,
    exception_field, exception_is_class, exception_is_instance, exception_matches_type,
};
use crate::*;

struct ThrowArguments {
    values: [u64; 3],
    len: usize,
}

impl ThrowArguments {
    fn as_slice(&self) -> &[u64] {
        &self.values[..self.len]
    }
}

impl std::ops::Deref for ThrowArguments {
    type Target = [u64];
    fn deref(&self) -> &[u64] {
        self.as_slice()
    }
}

fn arguments(py: &PyToken<'_>, carrier: u64) -> Option<ThrowArguments> {
    if let Some(ptr) = maybe_ptr_from_bits(carrier)
        && unsafe { object_type_id(ptr) == TYPE_ID_TUPLE }
    {
        let copied = unsafe {
            crate::object::seq_access::with_immutable_tuple_slice(ptr, |args| {
                if !(1..=3).contains(&args.len()) {
                    return None;
                }
                let mut values = [MoltObject::none().bits(); 3];
                values[..args.len()].copy_from_slice(args);
                Some(ThrowArguments {
                    values,
                    len: args.len(),
                })
            })
        }
        .flatten();
        if copied.is_none() {
            return raise_exception::<_>(
                py,
                BuiltinExc::SystemError,
                "invalid throw argument carrier",
            );
        }
        copied
    } else {
        Some(ThrowArguments {
            values: [
                carrier,
                MoltObject::none().bits(),
                MoltObject::none().bits(),
            ],
            len: 1,
        })
    }
}

/// The borrowed receiver and arguments of the throw method `name`, which takes
/// no keyword.
fn throw_operands(py: &PyToken<'_>, name: &str, args: u64, kwargs: u64) -> Option<(u64, Vec<u64>)> {
    let mut args = crate::builtins::types::call_vararg_args(py, name, args)?;
    let keywords = crate::builtins::types::call_vararg_kwargs(py, name, kwargs)?;
    if args.is_empty() {
        return raise_exception::<_>(
            py,
            BuiltinExc::TypeError,
            &format!("descriptor '{name}' needs an argument"),
        );
    }
    let receiver = args.remove(0);
    if !keywords.is_empty() {
        return raise_exception::<_>(
            py,
            BuiltinExc::TypeError,
            &format!(
                "{}.{name}() takes no keyword arguments",
                crate::builtins::type_names::object_type_name(
                    py,
                    crate::TypeNameForm::TpName100,
                    receiver
                )
            ),
        );
    }
    Some((receiver, args))
}

fn throw_count_accepted(py: &PyToken<'_>, name: &str, given: usize) -> bool {
    let accepted = (1..=3).contains(&given);
    if !accepted {
        raise_exception::<()>(
            py,
            BuiltinExc::TypeError,
            &molt_obj_model::argument_diagnostics::ArgumentDiagnostics::named(name)
                .positional_range(1, 3, given),
        );
    }
    accepted
}

/// The owned carrier of `args`, after the warning for the old signature.
fn throw_carrier(py: &PyToken<'_>, name: &str, args: &[u64]) -> Option<u64> {
    if args.len() > 1
        && !crate::builtins::warnings_ext::emit_deprecation_warning(
            py,
            &format!(
                "the (type, exc, tb) signature of {name}() is deprecated, use the single-arg signature instead."
            ),
        )
    {
        return None;
    }
    let ptr = crate::alloc_tuple(py, args);
    (!ptr.is_null()).then(|| MoltObject::from_ptr(ptr).bits())
}

/// Return a borrowed receiver and owned argument carrier; binder inputs remain
/// alive until the entry returns, including through a warnings callback.
pub(crate) fn parse_throw_call(py: &PyToken<'_>, args: u64, kwargs: u64) -> Option<(u64, u64)> {
    let (receiver, args) = throw_operands(py, "throw", args, kwargs)?;
    if !throw_count_accepted(py, "throw", args.len()) {
        return None;
    }
    Some((receiver, throw_carrier(py, "throw", &args)?))
}

/// `parse_throw_call` for `athrow()`, which leaves the count of its carrier to
/// `athrow_count_accepted`.
pub(crate) fn parse_athrow_call(py: &PyToken<'_>, args: u64, kwargs: u64) -> Option<(u64, u64)> {
    let (receiver, args) = throw_operands(py, "athrow", args, kwargs)?;
    Some((receiver, throw_carrier(py, "athrow", &args)?))
}

/// Refuse a carrier that does not hold one to three arguments. CPython 3.15
/// counts when `athrow()` is called, and earlier releases at the first step.
pub(crate) fn athrow_count_accepted(py: &PyToken<'_>, carrier: u64) -> bool {
    let given = maybe_ptr_from_bits(carrier)
        .filter(|&ptr| unsafe { object_type_id(ptr) == TYPE_ID_TUPLE })
        .map_or(1, |ptr| unsafe { crate::tuple_len(ptr) });
    throw_count_accepted(py, "athrow", given)
}

/// Shape the value exactly as _PyErr_CreateException does and invoke the
/// ordinary class-call authority, including metaclass hooks. Result is owned.
fn construct_throw_exception(py: &PyToken<'_>, class: u64, value: u64) -> Option<u64> {
    let instance = if obj_from_bits(value).is_none() {
        unsafe { crate::call_callable0(py, class) }
    } else if maybe_ptr_from_bits(value)
        .is_some_and(|ptr| unsafe { object_type_id(ptr) == TYPE_ID_TUPLE })
    {
        let parameters = unsafe {
            crate::object::seq_access::snapshot(
                py,
                ptr_from_bits(value),
                "throw value allocation failed",
            )
        }?;
        crate::builtins::types::call_with_kwargs(py, class, &parameters, MoltObject::none().bits())
    } else {
        unsafe { crate::call_callable1(py, class, value) }
    };
    let instance = ExceptionValue::adopt(py, instance);
    if exception_pending(py) {
        return None;
    }
    if !exception_is_instance(py, instance.bits()) {
        return raise_exception::<_>(
            py,
            BuiltinExc::TypeError,
            "calling exception class did not return an exception instance",
        );
    }
    Some(instance.into_bits())
}

/// A valid exception-class argument admits the throw. Constructor or subclass
/// hook failure becomes its injected exception, rather than rejecting the
/// throw before resumption. Normalization retains the old traceback only when
/// the new failure has none; restore-stage failure has no fallback traceback.
fn take_throw_normalization_failure(
    py: &PyToken<'_>,
    fallback_traceback: Option<u64>,
) -> Option<u64> {
    if !exception_pending(py) {
        return None;
    }
    let exception = ExceptionValue::adopt(py, molt_exception_last_pending_attached_body(py));
    clear_exception(py);
    if let Some(traceback) = fallback_traceback {
        let current = exception_field(py, exception.bits(), ExceptionFieldSlot::Traceback)?;
        if obj_from_bits(current.bits()).is_none()
            && let Err(message) = crate::builtins::exceptions::exception_replace_field_bits(
                py,
                exception.bits(),
                ExceptionFieldSlot::Traceback,
                traceback,
            )
        {
            return if exception_pending(py) {
                None
            } else {
                raise_exception::<_>(py, BuiltinExc::TypeError, message)
            };
        }
    }
    Some(exception.into_bits())
}

pub(crate) fn normalize_throw_argument(py: &PyToken<'_>, carrier: u64) -> Option<u64> {
    let _carrier = ExceptionValue::pin(py, carrier);
    let args = arguments(py, carrier)?;
    let exception = args[0];
    let value = args.get(1).copied().unwrap_or(MoltObject::none().bits());
    let traceback = args
        .get(2)
        .copied()
        .filter(|&bits| !obj_from_bits(bits).is_none());
    if let Some(traceback) = traceback {
        let ty = crate::builtin_classes(py).traceback;
        if !unsafe { crate::object::class_layout::is_real_instance(py, traceback, ty) } {
            return raise_exception::<_>(
                py,
                BuiltinExc::TypeError,
                "throw() third argument must be a traceback object",
            );
        }
    }
    let is_class = exception_is_class(py, exception);
    let normalized = if exception_is_instance(py, exception) {
        if !obj_from_bits(value).is_none() {
            return raise_exception::<_>(
                py,
                BuiltinExc::TypeError,
                "instance exception may not have a separate value",
            );
        }
        inc_ref_bits(py, exception);
        exception
    } else if is_class {
        let matching_instance = if exception_is_instance(py, value) {
            let Some(actual_class) = exception_class(py, value) else {
                return take_throw_normalization_failure(py, traceback);
            };
            let matched = ExceptionValue::adopt(
                py,
                crate::molt_issubclass_attached_body(py, actual_class.bits(), exception),
            );
            if exception_pending(py) {
                return take_throw_normalization_failure(py, traceback);
            }
            let matches = is_truthy(py, obj_from_bits(matched.bits()));
            if exception_pending(py) {
                return take_throw_normalization_failure(py, traceback);
            }
            matches
        } else {
            false
        };
        if matching_instance {
            // NormalizeException trusts an existing matching subclass and
            // updates the exception type to that instance's actual class.
            inc_ref_bits(py, value);
            value
        } else {
            let Some(instance) = construct_throw_exception(py, exception, value) else {
                return take_throw_normalization_failure(py, traceback);
            };
            // A freshly constructed result does not replace the requested
            // type in NormalizeException. The following PyErr_Restore step
            // accepts an exact class only, constructing once more otherwise.
            // This includes a constructed subclass, but not a supplied one.
            let instance = ExceptionValue::adopt(py, instance);
            let Some(actual_class) = exception_class(py, instance.bits()) else {
                return take_throw_normalization_failure(py, traceback);
            };
            if actual_class.bits() != exception {
                let restored = construct_throw_exception(py, exception, instance.bits());
                match restored {
                    Some(restored) => restored,
                    None => return take_throw_normalization_failure(py, None),
                }
            } else {
                instance.into_bits()
            }
        }
    } else {
        return raise_exception::<_>(
            py,
            BuiltinExc::TypeError,
            &format!(
                "exceptions must be classes or instances deriving from BaseException, not {}",
                crate::builtins::type_names::object_type_name(
                    py,
                    crate::TypeNameForm::TpName,
                    exception
                )
            ),
        );
    };
    // Class/value restoration replaces the traceback even when it is absent;
    // the single-instance form preserves its existing traceback when omitted.
    let normalized = ExceptionValue::adopt(py, normalized);
    let restored_traceback = traceback.or_else(|| is_class.then(|| MoltObject::none().bits()));
    if let Some(traceback) = restored_traceback
        && let Err(message) = crate::builtins::exceptions::exception_replace_field_bits(
            py,
            normalized.bits(),
            crate::builtins::exceptions::ExceptionFieldSlot::Traceback,
            traceback,
        )
    {
        return if exception_pending(py) {
            None
        } else {
            raise_exception::<_>(py, BuiltinExc::TypeError, message)
        };
    }
    Some(normalized.into_bits())
}

pub(crate) fn raise_throw_argument(py: &PyToken<'_>, carrier: u64) -> u64 {
    let Some(exception) = normalize_throw_argument(py, carrier) else {
        return MoltObject::none().bits();
    };
    // The receiving compiled continuation owns the Origin event.
    let result = crate::molt_raise_attached_body(py, exception);
    dec_ref_bits(py, exception);
    result
}

pub(crate) fn throw_is_generator_exit(py: &PyToken<'_>, carrier: u64) -> bool {
    let Some(args) = arguments(py, carrier) else {
        return false;
    };
    let target = crate::exception_class_bits(py, BuiltinExc::GeneratorExit);
    if exception_is_class(py, args[0]) {
        exception_class_is_subtype(py, args[0], target)
    } else {
        exception_matches_type(py, args[0], target)
    }
}

pub(crate) unsafe fn call_throw_method(py: &PyToken<'_>, method: u64, carrier: u64) -> u64 {
    let Some(args) = arguments(py, carrier) else {
        return MoltObject::none().bits();
    };
    unsafe {
        match args.as_slice() {
            [ty] => crate::call_callable1(py, method, *ty),
            [ty, value] => crate::call_callable2(py, method, *ty, *value),
            [ty, value, traceback] => crate::call_callable3(py, method, *ty, *value, *traceback),
            _ => unreachable!(),
        }
    }
}

/// Convert only exceptions escaping a resumed Python body. Delegated iterator
/// exhaustion and exceptions thrown before first execution never enter here.
/// The incoming exception is owned and consumed on every path.
pub(crate) unsafe fn raise_body_exception(
    py: &PyToken<'_>,
    task_ptr: *mut u8,
    exception: u64,
) -> u64 {
    use crate::builtins::exceptions::{
        ExceptionFieldSlot, exception_matches_kind, exception_replace_field_bits,
    };
    use crate::object::layout::{CodeExecutionKind, code_execution_kind};

    let kind = unsafe {
        let code = crate::object::aux_header::object_frame_code_bits(task_ptr);
        if let Some(code) = maybe_ptr_from_bits(code)
            && object_type_id(code) == TYPE_ID_CODE
        {
            code_execution_kind(code)
        } else if object_type_id(task_ptr) == TYPE_ID_GENERATOR {
            CodeExecutionKind::Generator
        } else if crate::async_rt::generators::is_native_coroutine_bits(
            MoltObject::from_ptr(task_ptr).bits(),
        ) {
            CodeExecutionKind::Coroutine
        } else {
            CodeExecutionKind::Direct
        }
    };
    let message = if kind != CodeExecutionKind::Direct
        && exception_matches_kind(py, exception, crate::BuiltinExc::StopIteration)
    {
        Some(match kind {
            CodeExecutionKind::AsyncGenerator => "async generator raised StopIteration",
            CodeExecutionKind::Coroutine => "coroutine raised StopIteration",
            CodeExecutionKind::Generator => "generator raised StopIteration",
            CodeExecutionKind::Direct => unreachable!(),
        })
    } else if kind == CodeExecutionKind::AsyncGenerator
        && exception_matches_kind(py, exception, crate::BuiltinExc::StopAsyncIteration)
    {
        Some("async generator raised StopAsyncIteration")
    } else {
        None
    };
    let Some(message) = message else {
        let result = molt_raise_attached_body(py, exception);
        dec_ref_bits(py, exception);
        return result;
    };
    let converted = alloc_exception(py, BuiltinExc::RuntimeError, message);
    if converted.is_null() {
        dec_ref_bits(py, exception);
        return MoltObject::none().bits();
    }
    let converted = MoltObject::from_ptr(converted).bits();
    for field in [ExceptionFieldSlot::Cause, ExceptionFieldSlot::Context] {
        if let Err(message) = exception_replace_field_bits(py, converted, field, exception) {
            dec_ref_bits(py, converted);
            dec_ref_bits(py, exception);
            if !exception_pending(py) {
                return raise_exception::<_>(py, BuiltinExc::SystemError, message);
            }
            return MoltObject::none().bits();
        }
    }
    dec_ref_bits(py, exception);
    let result = molt_raise_attached_body(py, converted);
    dec_ref_bits(py, converted);
    result
}
