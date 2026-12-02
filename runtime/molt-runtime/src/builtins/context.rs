//! The `with` statement's runtime surface. Compiled code calls `__enter__`
//! and `__exit__` through special method sites (`LoadSpecialMethod`), so no
//! runtime state records active managers; the compiled exits are the one
//! authority. This module keeps only the protocol's lookup failure.

use crate::{BuiltinExc, obj_from_bits, raise_exception};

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
    let suffix = match method {
        SpecialMethod::Exit => " (missed __exit__ method)",
        SpecialMethod::Enter if crate::object::ops_sys::runtime_target_minor(py) >= 14 => {
            " (missed __enter__ method)"
        }
        SpecialMethod::Enter => "",
    };
    let type_name = crate::object::ops::type_name(py, obj_from_bits(recv_bits));
    let message =
        format!("'{type_name}' object does not support the context manager protocol{suffix}");
    raise_exception::<u64>(py, BuiltinExc::TypeError, &message);
}
