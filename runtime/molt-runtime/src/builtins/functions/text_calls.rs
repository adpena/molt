//! `eval` and `exec`: a text runs only as code that the build compiled for
//! this call site. Any other text is a [`TextMiss`]
//! (docs/spec/areas/compat/contracts/dynamic_execution_policy_contract.md;
//! docs/design/rust_compiler_pipeline.md, "Text that a call evaluates").

use super::*;
use crate::TypeNameForm;
use crate::builtins::compatibility_error::CompatibilityError;
use crate::builtins::type_names::{full_name_from, object_type_name};
use crate::object::ops::dict_get_in_place;
use crate::{BuiltinExc, TYPE_ID_DICT, runtime_state};
use molt_codegen_abi::code_location::CodeLocation;
use std::sync::atomic::Ordering;

#[derive(Clone, Copy, PartialEq, Eq)]
enum TextBuiltin {
    Eval,
    Exec,
}

impl TextBuiltin {
    fn name(self) -> &'static str {
        match self {
            TextBuiltin::Eval => "eval",
            TextBuiltin::Exec => "exec",
        }
    }
}

/// Why `eval` or `exec` runs nothing.
enum TextMiss {
    /// The source is not an exact `str`: bytes, a subclass or a code object.
    NotText,
    /// The globals are a subclass of dict, which can answer a read itself.
    NotDict,
    /// The text would run in a namespace that a module owns.
    ModuleNamespace,
    /// The call gives locals that are not its globals.
    SeparateLocals,
    /// No Python frame, or a frame without a position, made the call.
    NoSite,
    /// The build compiled no such text for the call at this position.
    NoText(CodeLocation),
}

impl TextMiss {
    fn raise(self, py: &PyToken<'_>, builtin: TextBuiltin) -> u64 {
        let reason = match self {
            TextMiss::NotText => "The source is not an exact str.".to_owned(),
            TextMiss::NotDict => "The globals are not an exact dict.".to_owned(),
            TextMiss::ModuleNamespace => "The globals belong to a module.".to_owned(),
            TextMiss::SeparateLocals => "The call has locals of its own.".to_owned(),
            TextMiss::NoSite => "The call has no source position.".to_owned(),
            TextMiss::NoText(site) => format!(
                "The build compiled no such text for the call at line {}, columns {} to {}.",
                site.line, site.column, site.end_column
            ),
        };
        CompatibilityError::EvaluatedTextNotCompiled {
            builtin: builtin.name(),
            reason: &reason,
        }
        .raise(py)
    }
}

/// The namespace checks of `eval` and `exec`, in CPython's order: `eval`
/// looks at locals first, `exec` at globals first.
fn check_text_namespaces(
    py: &PyToken<'_>,
    builtin: TextBuiltin,
    globals_bits: u64,
    locals_bits: u64,
) -> Result<(), ()> {
    let is_none = |bits: u64| obj_from_bits(bits).is_none();
    let refuse = |message: &str| {
        raise_exception::<u64>(py, BuiltinExc::TypeError, message);
        Err(())
    };
    let globals = || {
        if is_none(globals_bits)
            || crate::builtins::frames::globals_namespace_storage_bits(py, globals_bits)?.is_some()
        {
            return Ok(());
        }
        let frozen = crate::object::ops_sys::runtime_target_at_least(py, 3, 15);
        if frozen
            && obj_from_bits(globals_bits)
                .as_ptr()
                .is_some_and(|ptr| unsafe { object_type_id(ptr) } == crate::TYPE_ID_FROZENDICT)
        {
            return refuse("cannot assign __builtins__ to frozendict globals");
        }
        let kinds = if frozen {
            "dict or a frozendict"
        } else {
            "dict"
        };
        match builtin {
            TextBuiltin::Exec => refuse(&format!(
                "exec() globals must be a {kinds}, not {}",
                object_type_name(
                    py,
                    full_name_from(py, 15, TypeNameForm::TpName100),
                    globals_bits
                ),
            )),
            TextBuiltin::Eval
                if crate::object::ops::value_supports_mp_subscript(py, globals_bits)? =>
            {
                refuse(&format!(
                    "globals must be a real {kinds}; try eval(expr, {{}}, mapping)"
                ))
            }
            TextBuiltin::Eval => refuse(&format!("globals must be a {kinds}")),
        }
    };
    let locals = || {
        if is_none(locals_bits) || crate::object::ops::value_supports_mp_subscript(py, locals_bits)?
        {
            return Ok(());
        }
        match builtin {
            TextBuiltin::Eval => refuse("locals must be a mapping"),
            TextBuiltin::Exec => refuse(&format!(
                "locals must be a mapping or None, not {}",
                object_type_name(py, TypeNameForm::TpName100, locals_bits),
            )),
        }
    };
    match builtin {
        TextBuiltin::Eval => locals().and_then(|()| globals()),
        TextBuiltin::Exec => globals().and_then(|()| locals()),
    }
}

/// The checks of `eval` and `exec` in CPython's order, then the compiled body
/// or the miss.
fn run_text(
    py: &PyToken<'_>,
    builtin: TextBuiltin,
    source_bits: u64,
    globals_bits: u64,
    locals_bits: u64,
) -> u64 {
    if check_text_namespaces(py, builtin, globals_bits, locals_bits).is_err() {
        return MoltObject::none().bits();
    }
    let source = obj_from_bits(source_bits).as_ptr();
    let admitted = source.is_some_and(|ptr| unsafe {
        matches!(object_type_id(ptr), TYPE_ID_STRING | TYPE_ID_CODE)
            || crate::object::memoryview::bytes_like_slice(ptr).is_some()
    });
    if !admitted {
        return raise_exception::<u64>(
            py,
            BuiltinExc::TypeError,
            &format!(
                "{}() arg 1 must be a string, bytes or code object",
                builtin.name()
            ),
        );
    }
    let globals = obj_from_bits(globals_bits);
    if !globals.is_none()
        && crate::builtins::frames::bind_missing_builtins(py, globals_bits).is_err()
    {
        return MoltObject::none().bits();
    }
    match find_text(py, builtin, source_bits, globals_bits, locals_bits) {
        Ok(code) => run_code(py, code, globals_bits),
        Err(Some(miss)) => miss.raise(py, builtin),
        Err(None) => MoltObject::none().bits(),
    }
}

/// Run the code of a text over the globals of its call.
fn run_code(py: &PyToken<'_>, code_bits: u64, globals_bits: u64) -> u64 {
    if !crate::builtins::sys_ext::audit_event(py, "exec", &[code_bits]) {
        return MoltObject::none().bits();
    }
    let function = unsafe { function_type_new_from_args(py, &[code_bits, globals_bits]) };
    if exception_pending(py) {
        return MoltObject::none().bits();
    }
    let result = unsafe { crate::call::dispatch::call_callable0(py, function) };
    dec_ref_bits(py, function);
    result
}

/// The code that the build compiled for exactly this text at exactly this
/// call. The table holds it. `Err(None)`: an exception is pending.
fn find_text(
    py: &PyToken<'_>,
    builtin: TextBuiltin,
    source_bits: u64,
    globals_bits: u64,
    locals_bits: u64,
) -> Result<u64, Option<TextMiss>> {
    if unsafe { crate::object::ops::exact_string_bytes(py, source_bits) }.is_none() {
        return Err(Some(TextMiss::NotText));
    }
    // Without globals the text runs in the namespace of its caller's module.
    let globals = obj_from_bits(globals_bits)
        .as_ptr()
        .filter(|&ptr| !unsafe { crate::builtins::binding_guards::is_module_namespace(ptr) })
        .ok_or(Some(TextMiss::ModuleNamespace))?;
    if !unsafe { crate::object::object_is_exact_builtin_dict(py, globals) } {
        return Err(Some(TextMiss::NotDict));
    }
    if !obj_from_bits(locals_bits).is_none() && locals_bits != globals_bits {
        return Err(Some(TextMiss::SeparateLocals));
    }
    let caller = crate::builtins::frames::frame_stack_source_entry();
    let Some((code, site)) = caller.and_then(|caller| {
        Some((
            obj_from_bits(caller.code_bits).as_ptr()?,
            caller.source_position()?,
        ))
    }) else {
        return Err(Some(TextMiss::NoSite));
    };
    let table = &runtime_state(py).special_cache.text_table;
    let Some(table) = obj_from_bits(table.load(Ordering::Acquire)).as_ptr() else {
        return Err(Some(TextMiss::NoText(site)));
    };
    let mode = alloc_string(py, builtin.name().as_bytes());
    if mode.is_null() {
        return Err(None);
    }
    let mode = MoltObject::from_ptr(mode).bits();
    let word = |value: i64| MoltObject::from_int(value).bits();
    let key = alloc_tuple(
        py,
        &[
            unsafe { crate::object::layout::code_filename_bits(code) },
            word(site.line),
            word(site.end_line),
            word(site.column),
            word(site.end_column),
            mode,
            source_bits,
        ],
    );
    dec_ref_bits(py, mode);
    if key.is_null() {
        return Err(None);
    }
    let key = MoltObject::from_ptr(key).bits();
    let found = unsafe { dict_get_in_place(py, table, key) };
    dec_ref_bits(py, key);
    match found {
        Ok(code) => code.ok_or(Some(TextMiss::NoText(site))),
        Err(()) => Err(None),
    }
}

/// Publish the texts of the program once per interpreter. A host that enters
/// the application again keeps the first table.
pub(crate) fn molt_text_table_install_attached_body(
    _py: &crate::PyToken<'_>,
    table_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        if !obj_from_bits(table_bits)
            .as_ptr()
            .is_some_and(|ptr| unsafe { object_type_id(ptr) } == TYPE_ID_DICT)
        {
            return raise_exception::<_>(_py, BuiltinExc::SystemError, "invalid text table");
        }
        inc_ref_bits(_py, table_bits);
        if runtime_state(_py)
            .special_cache
            .text_table
            .compare_exchange(0, table_bits, Ordering::Release, Ordering::Relaxed)
            .is_err()
        {
            dec_ref_bits(_py, table_bits);
        }
        MoltObject::none().bits()
    })
}

pub(crate) fn molt_eval_builtin_attached_body(
    _py: &crate::PyToken<'_>,
    source_bits: u64,
    globals_bits: u64,
    locals_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        run_text(
            _py,
            TextBuiltin::Eval,
            source_bits,
            globals_bits,
            locals_bits,
        )
    })
}

pub(crate) fn molt_exec_builtin_attached_body(
    _py: &crate::PyToken<'_>,
    source_bits: u64,
    globals_bits: u64,
    locals_bits: u64,
    closure_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        if !obj_from_bits(closure_bits).is_none()
            && obj_from_bits(source_bits)
                .as_ptr()
                .is_none_or(|ptr| unsafe { object_type_id(ptr) } != TYPE_ID_CODE)
        {
            return raise_exception::<_>(
                _py,
                BuiltinExc::TypeError,
                "closure can only be used when source is a code object",
            );
        }
        run_text(
            _py,
            TextBuiltin::Exec,
            source_bits,
            globals_bits,
            locals_bits,
        )
    })
}

include!("../../attached_exports_generated/builtins/functions/text_calls.rs");
