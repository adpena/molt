use crate::BuiltinExc;
use crate::TypeNameForm;
use crate::builtins::exceptions::record_exception_owned;
use crate::builtins::type_names::object_type_name;
use crate::molt_print_builtin_attached_body;
use crate::{
    MoltObject, PyToken, alloc_exception_from_class_bits, alloc_string, alloc_tuple, dec_ref_bits,
    exception_class_bits, exception_pending, obj_from_bits,
};

const MOLT_CREDITS_TEXT: &str = concat!(
    "Molt is authored by Alejandro Peña and contributors.\n",
    "Molt is open source software.\n",
    "See the project repository for more information."
);

// Keep `license()` self-contained: compiled binaries should not depend on files
// being present at runtime.
const MOLT_LICENSE_TEXT: &str = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../LICENSE"));

fn print_str(_py: &PyToken<'_>, text: &[u8]) {
    let ptr = alloc_string(_py, text);
    if ptr.is_null() {
        return;
    }
    let text_bits = MoltObject::from_ptr(ptr).bits();
    let args_ptr = alloc_tuple(_py, &[text_bits]);
    if args_ptr.is_null() {
        dec_ref_bits(_py, text_bits);
        return;
    }
    let args_bits = MoltObject::from_ptr(args_ptr).bits();
    let none_bits = MoltObject::none().bits();
    let flush_bits = MoltObject::from_bool(false).bits();
    let _res_bits = molt_print_builtin_attached_body(
        _py, args_bits, none_bits, none_bits, none_bits, flush_bits,
    );
    dec_ref_bits(_py, args_bits);
    dec_ref_bits(_py, text_bits);
}

pub(crate) fn molt_site_help0_attached_body(_py: &crate::PyToken<'_>) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        print_str(_py, b"Molt help is not available in compiled binaries.");
        MoltObject::none().bits()
    })
}

pub(crate) fn molt_site_help1_attached_body(_py: &crate::PyToken<'_>, target_bits: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        print_str(_py, b"Molt help is not available in compiled binaries.");
        if exception_pending(_py) {
            return MoltObject::none().bits();
        }
        let target_obj = obj_from_bits(target_bits);
        let ty = object_type_name(_py, TypeNameForm::TpName, target_obj.bits());
        let mut buf = Vec::with_capacity(b"Target type: ".len() + ty.len());
        buf.extend_from_slice(b"Target type: ");
        buf.extend_from_slice(ty.as_bytes());
        print_str(_py, buf.as_slice());
        MoltObject::none().bits()
    })
}

pub(crate) fn molt_site_credits_attached_body(_py: &crate::PyToken<'_>) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        print_str(_py, MOLT_CREDITS_TEXT.as_bytes());
        MoltObject::none().bits()
    })
}

pub(crate) fn molt_site_license_attached_body(_py: &crate::PyToken<'_>) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        print_str(_py, MOLT_LICENSE_TEXT.as_bytes());
        MoltObject::none().bits()
    })
}

pub(crate) fn molt_site_copyright_attached_body(_py: &crate::PyToken<'_>) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        print_str(
            _py,
            "Copyright (c) 2026 Alejandro Peña.\nAll Rights Reserved.".as_bytes(),
        );
        MoltObject::none().bits()
    })
}

pub(crate) fn molt_site_quitter_call_attached_body(
    _py: &crate::PyToken<'_>,
    code_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let code_obj = obj_from_bits(code_bits);
        let args_ptr = if code_obj.is_none() {
            alloc_tuple(_py, &[])
        } else {
            alloc_tuple(_py, &[code_bits])
        };
        if args_ptr.is_null() {
            return MoltObject::none().bits();
        }
        let args_bits = MoltObject::from_ptr(args_ptr).bits();
        let class_bits = exception_class_bits(_py, BuiltinExc::SystemExit);
        if class_bits == 0 {
            dec_ref_bits(_py, args_bits);
            return MoltObject::none().bits();
        }
        let exc_ptr = alloc_exception_from_class_bits(_py, class_bits, args_bits);
        dec_ref_bits(_py, args_bits);
        if exc_ptr.is_null() {
            return MoltObject::none().bits();
        }
        record_exception_owned(_py, exc_ptr);
        // Raising is communicated via the exception state; `None` is the sentinel.
        MoltObject::none().bits()
    })
}

include!("../attached_exports_generated/builtins/sitebuiltins.rs");
