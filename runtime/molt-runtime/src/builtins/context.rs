//! The `with` statement's runtime surface. Compiled code calls `__enter__`
//! and `__exit__` through special method sites (`LoadSpecialMethod`), so no
//! runtime state records active managers; the compiled exits are the one
//! authority. This module keeps only the protocol's lookup failure.

use crate::TypeNameForm;
use crate::builtins::type_names::{full_name_from, object_type_name};
use crate::{BuiltinExc, raise_exception};

/// The `with` statement's error when type-only lookup finds no `__enter__`
/// or `__exit__`. The text names the missed method, except a missing
/// `__enter__` before 3.14, whose lookup came first (CPython 3.12.16 and
/// 3.13.18 against 3.14.10 and 3.15.2, measured).
pub(crate) fn raise_missing_context_method(
    py: &crate::PyToken<'_>,
    recv_bits: u64,
    method: molt_codegen_abi::method_site::SpecialMethod,
) {
    use molt_codegen_abi::method_site::SpecialMethod;
    let protocol = match method {
        SpecialMethod::Enter | SpecialMethod::Exit => "context manager",
        SpecialMethod::AEnter | SpecialMethod::AExit => "asynchronous context manager",
    };
    let suffix = if matches!(method, SpecialMethod::Enter | SpecialMethod::AEnter)
        && crate::object::ops_sys::runtime_target_minor(py) < 14
    {
        String::new()
    } else {
        format!(" (missed {} method)", method.name())
    };
    let type_name = object_type_name(
        py,
        full_name_from(py, 14, TypeNameForm::TpName200),
        recv_bits,
    );
    let message = format!("'{type_name}' object does not support the {protocol} protocol{suffix}");
    raise_exception::<u64>(py, BuiltinExc::TypeError, &message);
}
