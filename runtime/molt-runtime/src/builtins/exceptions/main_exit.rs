//! The outer program-exit boundary, shared by the native main stub, the JIT
//! runner and every WASM host.
//!
//! CPython reports an exception that escapes the main module with
//! `PyErr_Print`: `_Py_HandleSystemExit` turns a `SystemExit` into the exit
//! status, and any other exception sets `sys.last_exc` (and the legacy
//! `last_*` names), raises the `sys.excepthook` audit event and calls
//! `sys.excepthook`. A failing hook is reported as "Error in sys.excepthook"
//! followed by the original exception. Hosts call `molt_main_exit_status` once
//! the entry returns and then leave through the runtime's exit, so the report
//! runs before teardown and its atexit phase, as in `Py_RunMain`.

use super::unraisable::{sys_attr, sys_attr_bits};
use super::*;
use crate::BuiltinExc;
use crate::RuntimeName;
use crate::TypeNameForm;
use crate::builtins::type_names::{class_type_name, object_type_name};
use crate::object::ops_sys::PrintedSources;
use crate::runtime_flags::{self, RuntimeFlag};
use crate::{call_callable0, call_callable1, call_callable3, molt_set_attr_name_attached_body};

/// The exit status of a program whose main body has returned: 0 when nothing
/// is pending; otherwise the pending exception is taken, reported as CPython's
/// `PyErr_Print` reports it, and its status returned.
#[unsafe(no_mangle)]
pub extern "C" fn molt_main_exit_status() -> u64 {
    crate::with_gil_entry_nopanic!(_py, {
        let pending = exception_pending(_py);
        if runtime_flags::enabled(RuntimeFlag::MOLT_DEBUG_MAIN_EXCEPTION) {
            eprintln!("molt main finish pending={}", i32::from(pending));
        }
        if !pending {
            return 0;
        }
        let exc_bits = super::exception_state_abi::exception_last_pending_bits(_py);
        clear_exception(_py);
        let status = report_uncaught(_py, exc_bits);
        dec_ref_bits(_py, exc_bits);
        status as u32 as u64
    })
}

fn report_uncaught(py: &PyToken<'_>, exc_bits: u64) -> i32 {
    let Some(exc_ptr) = obj_from_bits(exc_bits).as_ptr() else {
        eprintln!("RuntimeError: invalid uncaught exception payload");
        return 1;
    };
    if !exception_is_instance(py, exc_bits) {
        eprintln!("RuntimeError: uncaught payload is not an exception");
        return 1;
    }
    if exception_matches_kind(py, exc_bits, crate::BuiltinExc::SystemExit) {
        return super::system_exit_code(py, exc_ptr);
    }
    // Which escaping exception makes the process exit by SIGINT once
    // finalization completes depends on the target version: CPython 3.12 and
    // 3.13 (`run_eval_code_obj`) require exactly KeyboardInterrupt; 3.14 and
    // later (`_Py_HandleSystemExitAndKeyboardInterrupt`) accept any instance,
    // through `PyErr_ExceptionMatches`.
    let keyboard_interrupt = exception_class_bits(py, BuiltinExc::KeyboardInterrupt);
    let unhandled_interrupt = keyboard_interrupt != 0
        && if crate::object::ops_sys::runtime_target_at_least(py, 3, 14) {
            exception_matches_kind(py, exc_bits, BuiltinExc::KeyboardInterrupt)
        } else {
            exception_class(py, exc_bits).is_some_and(|class| class.bits() == keyboard_interrupt)
        };
    if unhandled_interrupt {
        crate::builtins::signal_ext::signal_note_unhandled_keyboard_interrupt(py);
    }
    if let Some(path) = crate::runtime_state(py)
        .policy()
        .exception_log_path
        .as_ref()
    {
        let _ = std::fs::write(
            path,
            format_exception_with_traceback(py, exc_ptr, &mut PrintedSources::default()).as_bytes(),
        );
    }

    let type_bits = crate::type_of_bits(py, exc_bits);
    let trace_bits = unsafe { exception_trace_bits(exc_ptr) };
    let tb_bits = if exception_field_is_missing(trace_bits) {
        MoltObject::none().bits()
    } else {
        trace_bits
    };
    set_sys_attr(py, crate::NameId::LastExc, exc_bits);
    set_sys_attr(py, crate::NameId::LastType, type_bits);
    set_sys_attr(py, crate::NameId::LastValue, exc_bits);
    set_sys_attr(py, crate::NameId::LastTraceback, tb_bits);

    let hook = sys_attr(py, crate::NameId::Excepthook);
    let hook_bits = hook.unwrap_or_else(|| MoltObject::none().bits());
    let audited = crate::builtins::sys_ext::audit_event(
        py,
        "sys.excepthook",
        &[hook_bits, type_bits, exc_bits, tb_bits],
    );
    if !audited {
        let runtime_error = exception_class_bits(py, BuiltinExc::RuntimeError);
        if runtime_error != 0 && pending_exception_matches_type(py, runtime_error) {
            clear_exception(py);
            release(py, hook_bits);
            return 1;
        }
        let audit_exc = super::exception_state_abi::exception_last_pending_bits(py);
        clear_exception(py);
        report_captured_unraisable(
            py,
            MoltObject::none().bits(),
            audit_exc,
            Some("Exception ignored in audit hook"),
        );
        release(py, audit_exc);
    }
    if hook.is_none() {
        write_sys_stderr(py, "sys.excepthook is missing\n");
        display_exception(py, exc_bits);
        return 1;
    }
    let result = unsafe { call_callable3(py, hook_bits, type_bits, exc_bits, tb_bits) };
    release(py, hook_bits);
    release(py, result);
    if exception_pending(py) {
        let hook_exc = super::exception_state_abi::exception_last_pending_bits(py);
        clear_exception(py);
        if exception_matches_kind(py, hook_exc, crate::BuiltinExc::SystemExit) {
            let status = obj_from_bits(hook_exc)
                .as_ptr()
                .map_or(1, |ptr| super::system_exit_code(py, ptr));
            release(py, hook_exc);
            return status;
        }
        write_sys_stderr(py, "Error in sys.excepthook:\n");
        display_exception(py, hook_exc);
        write_sys_stderr(py, "\nOriginal exception was:\n");
        display_exception(py, exc_bits);
        release(py, hook_exc);
    }
    1
}

fn release(py: &PyToken<'_>, bits: u64) {
    if !obj_from_bits(bits).is_none() {
        dec_ref_bits(py, bits);
    }
}

/// Set one `sys` attribute; a failure is cleared, as `_PySys_SetAttr` failures
/// are in `PyErr_Print`.
fn set_sys_attr(py: &PyToken<'_>, name: crate::NameId, value_bits: u64) {
    let Some(sys_bits) = crate::builtins::modules::interpreter_sys_module(py) else {
        return;
    };
    let Some(name_bits) = name.owned_bits(py) else {
        return;
    };
    let result = molt_set_attr_name_attached_body(py, sys_bits, name_bits, value_bits);
    dec_ref_bits(py, name_bits);
    release(py, result);
    if exception_pending(py) {
        clear_exception(py);
    }
}

/// `PySys_WriteStderr`: write through `sys.stderr`, or to the process stderr
/// when it is missing, None, or its `write` fails.
pub(super) fn write_sys_stderr(py: &PyToken<'_>, text: &str) {
    let stream_bits = sys_attr_bits(py, crate::NameId::Stderr);
    if !obj_from_bits(stream_bits).is_none() {
        let written = write_stream(py, stream_bits, text.as_bytes());
        dec_ref_bits(py, stream_bits);
        if written {
            return;
        }
    }
    eprint!("{text}");
}

fn write_stream(py: &PyToken<'_>, stream_bits: u64, text: &[u8]) -> bool {
    let text_ptr = alloc_string(py, text);
    if text_ptr.is_null() {
        clear_exception(py);
        return false;
    }
    let text_bits = MoltObject::from_ptr(text_ptr).bits();
    let written = call_stream(py, stream_bits, crate::NameId::Write, Some(text_bits));
    dec_ref_bits(py, text_bits);
    written
}

/// Call one method of a stream. Any failure is cleared and reported as false.
fn call_stream(
    py: &PyToken<'_>,
    stream_bits: u64,
    method: crate::NameId,
    argument: Option<u64>,
) -> bool {
    let Some(name_bits) = method.owned_bits(py) else {
        return false;
    };
    let result = crate::lookup_attribute(py, stream_bits, name_bits);
    dec_ref_bits(py, name_bits);
    let method_bits = match result {
        crate::AttributeLookup::Found(bits) => bits,
        crate::AttributeLookup::Missing => return false,
        crate::AttributeLookup::Error => {
            clear_exception(py);
            return false;
        }
    };
    let result = unsafe {
        match argument {
            Some(argument) => call_callable1(py, method_bits, argument),
            None => call_callable0(py, method_bits),
        }
    };
    release(py, method_bits);
    release(py, result);
    let done = !exception_pending(py);
    if !done {
        clear_exception(py);
    }
    done
}

/// `PyErr_DisplayException`. It reads no `sys` hook, so a program that rebinds
/// or deletes `sys.__excepthook__` does not change it.
fn display_exception(py: &PyToken<'_>, exc_bits: u64) {
    display(py, exc_bits, MoltObject::none().bits());
}

/// `PyErr_Display`: write the traceback to the current `sys.stderr`. None
/// silences it. An absent stream, or one that refuses the text, leaves a dump on
/// descriptor 2. CPython 3.13 and later have two printers, so they try twice.
fn display(py: &PyToken<'_>, value_bits: u64, tb_bits: u64) {
    let Some(stream_bits) = sys_attr(py, crate::NameId::Stderr) else {
        dump_lost_stderr(py, value_bits);
        return;
    };
    if obj_from_bits(stream_bits).is_none() {
        return;
    }
    display_on(py, stream_bits, value_bits, tb_bits);
    call_stream(py, stream_bits, crate::NameId::Flush, None);
    dec_ref_bits(py, stream_bits);
}

/// `_PyErr_Display`: the report on one stream, without the flush.
fn display_on(py: &PyToken<'_>, stream_bits: u64, value_bits: u64, tb_bits: u64) {
    let mut sources = PrintedSources::default();
    // From 3.13 the first printer is Python code, which also accepts None.
    let two_printers = crate::object::ops_sys::runtime_target_at_least(py, 3, 13);
    let text = if exception_is_instance(py, value_bits)
        || (two_printers && obj_from_bits(value_bits).is_none())
    {
        let lines = crate::object::ops_sys::traceback_exception_lines(
            py,
            value_bits,
            tb_bits,
            None,
            true,
            &mut sources,
        );
        clear_exception(py);
        // Only the stream decides whether stderr is lost. A report that the
        // runtime cannot make, as when memory ends, still names the type.
        lines.map_or_else(
            || {
                let class = object_type_name(py, TypeNameForm::FullName, value_bits);
                format!("{class}: <exception str() failed>\n").into_bytes()
            },
            |lines| lines.concat(),
        )
    } else {
        let class = class_type_name(py, TypeNameForm::TpName, type_of_bits(py, value_bits));
        format!("TypeError: print_exception(): Exception expected for value, {class} found\n")
            .into_bytes()
    };
    let written = sources.write_behind_notice(py, &text, |text| {
        write_stream(py, stream_bits, text) || (two_printers && write_stream(py, stream_bits, text))
    });
    if !written {
        dump_lost_stderr(py, value_bits);
    }
}

/// `sys.excepthook` and `sys.__excepthook__`.
pub(crate) fn molt_exception_display_attached_body(
    _py: &crate::PyToken<'_>,
    _exc_type: u64,
    value: u64,
    traceback: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        display(_py, value, traceback);
        MoltObject::none().bits()
    })
}

/// `_thread._excepthook`, for the four fields of its argument. Unlike the
/// program's own report, a stream that fails raises to the caller.
pub(crate) fn molt_thread_excepthook_attached_body(
    _py: &crate::PyToken<'_>,
    exc_type: u64,
    value: u64,
    traceback: u64,
    thread: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        if exc_type != exception_class_bits(_py, BuiltinExc::SystemExit) {
            // `None` means that the exception to raise is pending.
            let _ = report_thread(_py, value, traceback, thread);
        }
        MoltObject::none().bits()
    })
}

fn report_thread(py: &PyToken<'_>, value: u64, traceback: u64, thread: u64) -> Option<()> {
    let none = MoltObject::none().bits();
    let present = |bits: u64| !obj_from_bits(bits).is_none();
    let raised_or = |bits: u64| {
        let result = ExceptionValue::adopt(py, bits);
        (!exception_pending(py)).then_some(result)
    };
    let attribute = |object: u64, name: crate::NameId| {
        let name = ExceptionValue::adopt(py, name.owned_bits(py)?);
        raised_or(crate::molt_get_attr_name_attached_body(
            py,
            object,
            name.bits(),
        ))
    };
    let write = |stream: &ExceptionValue<'_, '_>, text: &ExceptionValue<'_, '_>| {
        let method = attribute(stream.bits(), crate::NameId::Write)?;
        raised_or(unsafe { call_callable1(py, method.bits(), text.bits()) }).map(drop)
    };
    let text = |text: &str| {
        let ptr = alloc_string(py, text.as_bytes());
        (!ptr.is_null()).then(|| ExceptionValue::adopt(py, MoltObject::from_ptr(ptr).bits()))
    };

    let stderr = sys_attr(py, crate::NameId::Stderr)
        .filter(|&bits| present(bits))
        .map(|bits| ExceptionValue::adopt(py, bits));
    let has_stderr = stderr.is_some();
    let stream = match stderr {
        Some(stream) => stream,
        // The thread keeps the stream of its creation, for the program's end.
        None if present(thread) => attribute(thread, crate::NameId::PrivateStderr)?,
        None => return Some(()),
    };
    if !present(stream.bits()) {
        return Some(());
    }

    write(&stream, &text("Exception in thread ")?)?;
    let mut name = None;
    if present(thread) {
        let key = ExceptionValue::adopt(py, crate::NameId::Name.owned_bits(py)?);
        match crate::lookup_attribute(py, thread, key.bits()) {
            crate::AttributeLookup::Found(bits) => name = Some(ExceptionValue::adopt(py, bits)),
            crate::AttributeLookup::Missing => {}
            crate::AttributeLookup::Error => return None,
        }
    }
    let name = match name {
        Some(name) => raised_or(crate::molt_str_from_obj_attached_body(py, name.bits()))?,
        None => text(&crate::concurrency::current_thread_id().to_string())?,
    };
    write(&stream, &name)?;
    write(&stream, &text(":\n")?)?;

    // From CPython 3.13 the traceback takes its own stream: `sys.stderr`, or
    // `sys.__stderr__` when that is None.
    if has_stderr || !crate::object::ops_sys::runtime_target_at_least(py, 3, 13) {
        display_on(py, stream.bits(), value, traceback);
    } else {
        let original = ExceptionValue::adopt(py, sys_attr_bits(py, crate::NameId::DunderStderr));
        if original.bits() != none {
            display_on(py, original.bits(), value, traceback);
        }
    }
    let flush = attribute(stream.bits(), crate::NameId::Flush)?;
    raised_or(unsafe { call_callable0(py, flush.bits()) }).map(drop)
}

/// `_PyObject_Dump` and its last line: the report that needs no Python stream.
fn dump_lost_stderr(py: &PyToken<'_>, value: u64) {
    use std::io::Write;
    let obj = obj_from_bits(value);
    let class = type_of_bits(py, value);
    let address = obj.as_ptr().map_or(value, |ptr| ptr as u64);
    let class_address = obj_from_bits(class)
        .as_ptr()
        .map_or(class, |ptr| ptr as u64);
    let count = obj.as_ptr().map_or(1, |ptr| {
        // SAFETY: the caller holds a live reference throughout this call.
        unsafe { (*header_from_obj_ptr(ptr)).ref_count_snapshot() }
    });
    let name = class_type_name(py, TypeNameForm::TpName, class);
    // CPython prints an empty repr when the repr fails, and `None` for None.
    let repr = super::unraisable::repr_or(py, value, "");
    let _ = writeln!(
        std::io::stderr().lock(),
        "object address  : {address:#x}\nobject refcount : {count}\nobject type     : {class_address:#x}\nobject type name: {name}\nobject repr     : {repr}\nlost sys.stderr"
    );
}

include!("../../attached_exports_generated/builtins/exceptions/main_exit.rs");
