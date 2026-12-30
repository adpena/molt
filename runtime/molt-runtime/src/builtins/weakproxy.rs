//! Both proxy classes use the weakref registry directly. Only the descriptor
//! invocation pins a referent, including across reentrant Python calls.

use crate::TypeNameForm;
use crate::builtins::attributes::{get_attr_name, molt_get_attr_name_attached_body};
use crate::builtins::classes::builtin_classes;
use crate::builtins::functions::native_callable::{NativeCallableKind, NativeCallableSpec};
use crate::builtins::methods::{
    builtin_func_bits, builtin_func_bits_with_defaults_tuple, builtin_variadic_func_bits,
    missing_bits,
};
use crate::builtins::native_arguments::NativeArguments;
use crate::builtins::operator::*;
use crate::builtins::type_names::object_type_name;
use crate::builtins::type_ops::type_of_bits;
use crate::object::ops_builtins::{
    molt_delattr_builtin_attached_body, molt_divmod_builtin_attached_body,
    molt_float_builtin_attached_body, molt_int_builtin_attached_body,
    molt_setattr_builtin_attached_body, molt_str_builtin_attached_body,
};
use crate::object::ops_format::{
    FormatError, FormatOutput, FormatWriter, format_class_name_bytes,
    format_diagnostic_type_name_bytes,
};
use crate::object::ops_sys::runtime_target_minor;
use crate::object::weakref::weakref_peek_owned;
use crate::{
    BuiltinExc, MoltObject, NameId, PyToken, RuntimeName, TYPE_ID_WEAKREF, call_callable0,
    dec_ref_bits, obj_from_bits, object_class_bits, object_type_id, raise_exception,
};

fn with_target(py: &PyToken<'_>, proxy: u64, f: impl FnOnce(u64) -> u64) -> u64 {
    let target = match weakref_peek_owned(py, proxy) {
        Ok(Some(target)) => target,
        Ok(None) => {
            return raise_exception::<_>(
                py,
                BuiltinExc::ReferenceError,
                "weakly-referenced object no longer exists",
            );
        }
        Err(error) => return error,
    };
    let result = f(target);
    dec_ref_bits(py, target);
    result
}

// Binary number slots unwrap both operands. Assignment, membership and call
// arguments instead pass through as supplied by the caller.
fn with_operand(py: &PyToken<'_>, bits: u64, f: impl FnOnce(u64) -> u64) -> u64 {
    if let Some(ptr) = obj_from_bits(bits).as_ptr()
        && unsafe { object_type_id(ptr) } == TYPE_ID_WEAKREF
        && builtin_classes(py).is_weak_proxy_class(unsafe { object_class_bits(ptr) })
    {
        return with_target(py, bits, f);
    }
    f(bits)
}

pub(crate) extern "C" fn weakproxy_call(context: u64, args: u64, kwargs: u64) -> u64 {
    let attached = unsafe { PyToken::from_attached_context(context) };
    crate::with_attached_entry_nopanic!(attached, py, {
        let Some(call) = NativeArguments::read(py, NameId::DunderCall.as_str(), args, kwargs)
        else {
            return MoltObject::none().bits();
        };
        let Some(proxy) = call.receiver(py) else {
            return MoltObject::none().bits();
        };
        with_target(
            py,
            proxy,
            |target| match crate::call::bind::CallArguments::capi(py, None, call.values(), kwargs) {
                Ok(arguments) => unsafe {
                    crate::call::bind::call_bind_with_arguments(py, target, arguments)
                },
                Err(error) => error,
            },
        )
    })
}

pub(crate) extern "C" fn weakproxy_repr(context: u64, proxy: u64) -> u64 {
    let attached = unsafe { PyToken::from_attached_context(context) };
    crate::with_attached_entry_nopanic!(attached, py, {
        let ptr = obj_from_bits(proxy).as_ptr().expect("validated proxy");
        // 3.12 displays the cleared target as None. 3.13 switched to a
        // death marker and the qualified diagnostic type of a live target.
        let qualified = runtime_target_minor(py) >= 13;
        let referent = match weakref_peek_owned(py, proxy) {
            Ok(referent) => referent,
            Err(error) => return error,
        };
        let Some(bits) = referent else {
            let text = if qualified {
                format!("<weakproxy at {ptr:p}; dead>")
            } else {
                format!(
                    "<weakproxy at {ptr:p} to NoneType at {:#x}>",
                    MoltObject::none().bits()
                )
            };
            return FormatOutput::from(text).into_bits(py);
        };
        let rendered = (|| {
            let target = obj_from_bits(bits);
            let address = target.as_ptr().expect("retained target");
            let (separator, quote, name) = if qualified {
                (";", "'", format_diagnostic_type_name_bytes(py, target))
            } else {
                ("", "", format_class_name_bytes(type_of_bits(py, bits)))
            };
            if crate::exception_pending(py) {
                return Err(FormatError::Pending);
            }
            let mut writer = FormatWriter::new(py);
            writer
                .append_bytes(format!("<weakproxy at {ptr:p}{separator} to {quote}").as_bytes())?;
            writer.append_bytes(&name)?;
            writer.append_bytes(format!("{quote} at {address:p}>").as_bytes())?;
            Ok(writer.finish())
        })();
        dec_ref_bits(py, bits);
        match rendered {
            Ok(value) => value.into_bits(py),
            Err(error) => error.raise(py),
        }
    })
}

fn next(py: &PyToken<'_>, target: u64) -> u64 {
    match unsafe { crate::builtins::attr::is_iterator_bits(py, target) } {
        Ok(true) => {
            crate::object::ops_iter::molt_next_builtin_attached_body(py, target, missing_bits(py))
        }
        Ok(false) => raise_exception::<_>(
            py,
            BuiltinExc::TypeError,
            &format!(
                "Weakref proxy referenced a non-iterator '{}' object",
                object_type_name(py, TypeNameForm::TpName200, target)
            ),
        ),
        Err(()) => MoltObject::none().bits(),
    }
}

fn call_method(py: &PyToken<'_>, target: u64, name: NameId) -> u64 {
    let Some(key) = name.owned_bits(py) else {
        return MoltObject::none().bits();
    };
    let method = get_attr_name(py, target, key);
    dec_ref_bits(py, key);
    let Ok(method) = method else {
        return MoltObject::none().bits();
    };
    let result = unsafe { call_callable0(py, method) };
    dec_ref_bits(py, method);
    result
}

// Each entry owns a typed ABI address. The same declaration supplies lookup
// and namespace materialization on either class.
macro_rules! proxy_slots {
    ($($name:ident $entry:ident $kind:ident $sig:literal ($py:ident, $target:ident $(, $arg:ident)*) => $body:expr;)*) => {
        $(
            pub(crate) extern "C" fn $entry(context: u64, proxy: u64, $($arg: u64),*) -> u64 {
                let attached = unsafe { PyToken::from_attached_context(context) };
                crate::with_attached_entry_nopanic!(attached, $py, {
                    with_target($py, proxy, |$target| $body)
                })
            }
        )*

        crate::builtins::methods::native_method_table!(method_bits, publish_methods, py, name, [class], {}, {
            NameId::DunderCall [if class == builtin_classes(py).callable_proxy_type] =>
                Some(builtin_variadic_func_bits(py,
                    NativeCallableSpec::declared(NativeCallableKind::WrapperDescriptor, class, NameId::DunderCall)
                        .with_text_signature("($self, /, *args, **kwargs)"),
                    fn_ref!(weakproxy_call))),
            NameId::DunderRepr => Some(builtin_func_bits(py,
                NativeCallableSpec::declared(NativeCallableKind::WrapperDescriptor, class, NameId::DunderRepr)
                    .with_text_signature("($self, /)"),
                fn_ref!(weakproxy_repr), 1)),
            $(NameId::$name => Some(proxy_slots!(@descriptor $kind, py, class, $name, $sig, $entry, $($arg)*)),)*
        });
    };
    (@descriptor Power, $py:ident, $class:ident, $name:ident, $sig:literal, $entry:ident, $($arg:ident)*) => {
        builtin_func_bits_with_defaults_tuple($py,
            NativeCallableSpec::declared(NativeCallableKind::WrapperDescriptor, $class, NameId::$name)
                .with_text_signature($sig),
            fn_ref!($entry), 3, &[MoltObject::none().bits()])
    };
    (@descriptor $kind:ident, $py:ident, $class:ident, $name:ident, $sig:literal, $entry:ident, $($arg:ident)*) => {
        builtin_func_bits($py,
            NativeCallableSpec::declared(NativeCallableKind::$kind, $class, NameId::$name)
                .with_text_signature($sig),
            fn_ref!($entry), proxy_slots!(@arity $($arg)*))
    };
    (@arity) => { 1 };
    (@arity $a:ident) => { 2 };
    (@arity $a:ident $b:ident) => { 3 };
}

proxy_slots! {
    DunderBool weakproxy_bool WrapperDescriptor "($self, /)" (py, target) =>
        molt_operator_truth_attached_body(py, target);
    DunderStr weakproxy_str WrapperDescriptor "($self, /)" (py, target) =>
        molt_str_builtin_attached_body(py, target);
    DunderIter weakproxy_iter WrapperDescriptor "($self, /)" (py, target) =>
        crate::object::ops_iter::molt_iter_attached_body(py, target);
    DunderNext weakproxy_next WrapperDescriptor "($self, /)" (py, target) =>
        next(py, target);
    DunderLen weakproxy_len WrapperDescriptor "($self, /)" (py, target) =>
        crate::object::ops_sys::molt_len_attached_body(py, target);
    DunderInt weakproxy_int WrapperDescriptor "($self, /)" (py, target) =>
        molt_int_builtin_attached_body(py, target, missing_bits(py));
    DunderFloat weakproxy_float WrapperDescriptor "($self, /)" (py, target) =>
        molt_float_builtin_attached_body(py, target);
    DunderIndex weakproxy_index WrapperDescriptor "($self, /)" (py, target) =>
        molt_operator_index_attached_body(py, target);
    DunderAbs weakproxy_abs WrapperDescriptor "($self, /)" (py, target) =>
        molt_operator_abs_attached_body(py, target);
    DunderNeg weakproxy_neg WrapperDescriptor "($self, /)" (py, target) =>
        molt_operator_neg_attached_body(py, target);
    DunderPos weakproxy_pos WrapperDescriptor "($self, /)" (py, target) =>
        molt_operator_pos_attached_body(py, target);
    DunderInvert weakproxy_invert WrapperDescriptor "($self, /)" (py, target) =>
        molt_operator_invert_attached_body(py, target);
    DunderBytes weakproxy_bytes MethodDescriptor "($self, /)" (py, target) =>
        call_method(py, target, NameId::DunderBytes);
    DunderReversed weakproxy_reversed MethodDescriptor "($self, /)" (py, target) =>
        call_method(py, target, NameId::DunderReversed);
    DunderGetattribute weakproxy_getattribute WrapperDescriptor "($self, name, /)" (py, target, name) =>
        with_operand(py, name, |name| molt_get_attr_name_attached_body(py, target, name));
    DunderSetattr weakproxy_setattr WrapperDescriptor "($self, name, value, /)" (py, target, name, value) =>
        molt_setattr_builtin_attached_body(py, target, name, value);
    DunderDelattr weakproxy_delattr WrapperDescriptor "($self, name, /)" (py, target, name) =>
        molt_delattr_builtin_attached_body(py, target, name);
    DunderContains weakproxy_contains WrapperDescriptor "($self, value, /)" (py, target, key) =>
        molt_operator_contains_attached_body(py, target, key);
    DunderGetitem weakproxy_getitem WrapperDescriptor "($self, key, /)" (py, target, key) =>
        with_operand(py, key, |key| molt_operator_getitem_attached_body(py, target, key));
    DunderSetitem weakproxy_setitem WrapperDescriptor "($self, key, value, /)" (py, target, key, value) =>
        molt_operator_setitem_attached_body(py, target, key, value);
    DunderDelitem weakproxy_delitem WrapperDescriptor "($self, key, /)" (py, target, key) =>
        molt_operator_delitem_attached_body(py, target, key);
    DunderEq weakproxy_eq WrapperDescriptor "($self, value, /)" (py, target, value) =>
        with_operand(py, value, |value| molt_operator_eq_attached_body(py, target, value));
    DunderNe weakproxy_ne WrapperDescriptor "($self, value, /)" (py, target, value) =>
        with_operand(py, value, |value| molt_operator_ne_attached_body(py, target, value));
    DunderLt weakproxy_lt WrapperDescriptor "($self, value, /)" (py, target, value) =>
        with_operand(py, value, |value| molt_operator_lt_attached_body(py, target, value));
    DunderLe weakproxy_le WrapperDescriptor "($self, value, /)" (py, target, value) =>
        with_operand(py, value, |value| molt_operator_le_attached_body(py, target, value));
    DunderGt weakproxy_gt WrapperDescriptor "($self, value, /)" (py, target, value) =>
        with_operand(py, value, |value| molt_operator_gt_attached_body(py, target, value));
    DunderGe weakproxy_ge WrapperDescriptor "($self, value, /)" (py, target, value) =>
        with_operand(py, value, |value| molt_operator_ge_attached_body(py, target, value));
    DunderAdd weakproxy_add WrapperDescriptor "($self, value, /)" (py, target, value) =>
        with_operand(py, value, |value| molt_operator_add_attached_body(py, target, value));
    DunderRadd weakproxy_radd WrapperDescriptor "($self, value, /)" (py, target, value) =>
        with_operand(py, value, |value| molt_operator_add_attached_body(py, value, target));
    DunderIadd weakproxy_iadd WrapperDescriptor "($self, value, /)" (py, target, value) =>
        with_operand(py, value, |value| molt_operator_iadd_attached_body(py, target, value));
    DunderSub weakproxy_sub WrapperDescriptor "($self, value, /)" (py, target, value) =>
        with_operand(py, value, |value| molt_operator_sub_attached_body(py, target, value));
    DunderRsub weakproxy_rsub WrapperDescriptor "($self, value, /)" (py, target, value) =>
        with_operand(py, value, |value| molt_operator_sub_attached_body(py, value, target));
    DunderIsub weakproxy_isub WrapperDescriptor "($self, value, /)" (py, target, value) =>
        with_operand(py, value, |value| molt_operator_isub_attached_body(py, target, value));
    DunderMul weakproxy_mul WrapperDescriptor "($self, value, /)" (py, target, value) =>
        with_operand(py, value, |value| molt_operator_mul_attached_body(py, target, value));
    DunderRmul weakproxy_rmul WrapperDescriptor "($self, value, /)" (py, target, value) =>
        with_operand(py, value, |value| molt_operator_mul_attached_body(py, value, target));
    DunderImul weakproxy_imul WrapperDescriptor "($self, value, /)" (py, target, value) =>
        with_operand(py, value, |value| molt_operator_imul_attached_body(py, target, value));
    DunderMatmul weakproxy_matmul WrapperDescriptor "($self, value, /)" (py, target, value) =>
        with_operand(py, value, |value| molt_operator_matmul_attached_body(py, target, value));
    DunderRmatmul weakproxy_rmatmul WrapperDescriptor "($self, value, /)" (py, target, value) =>
        with_operand(py, value, |value| molt_operator_matmul_attached_body(py, value, target));
    DunderImatmul weakproxy_imatmul WrapperDescriptor "($self, value, /)" (py, target, value) =>
        with_operand(py, value, |value| molt_operator_imatmul_attached_body(py, target, value));
    DunderMod weakproxy_mod WrapperDescriptor "($self, value, /)" (py, target, value) =>
        with_operand(py, value, |value| molt_operator_mod_attached_body(py, target, value));
    DunderRmod weakproxy_rmod WrapperDescriptor "($self, value, /)" (py, target, value) =>
        with_operand(py, value, |value| molt_operator_mod_attached_body(py, value, target));
    DunderImod weakproxy_imod WrapperDescriptor "($self, value, /)" (py, target, value) =>
        with_operand(py, value, |value| molt_operator_imod_attached_body(py, target, value));
    DunderDivmod weakproxy_divmod WrapperDescriptor "($self, value, /)" (py, target, value) =>
        with_operand(py, value, |value| molt_divmod_builtin_attached_body(py, target, value));
    DunderRdivmod weakproxy_rdivmod WrapperDescriptor "($self, value, /)" (py, target, value) =>
        with_operand(py, value, |value| molt_divmod_builtin_attached_body(py, value, target));
    DunderLshift weakproxy_lshift WrapperDescriptor "($self, value, /)" (py, target, value) =>
        with_operand(py, value, |value| molt_operator_lshift_attached_body(py, target, value));
    DunderRlshift weakproxy_rlshift WrapperDescriptor "($self, value, /)" (py, target, value) =>
        with_operand(py, value, |value| molt_operator_lshift_attached_body(py, value, target));
    DunderIlshift weakproxy_ilshift WrapperDescriptor "($self, value, /)" (py, target, value) =>
        with_operand(py, value, |value| molt_operator_ilshift_attached_body(py, target, value));
    DunderRshift weakproxy_rshift WrapperDescriptor "($self, value, /)" (py, target, value) =>
        with_operand(py, value, |value| molt_operator_rshift_attached_body(py, target, value));
    DunderRrshift weakproxy_rrshift WrapperDescriptor "($self, value, /)" (py, target, value) =>
        with_operand(py, value, |value| molt_operator_rshift_attached_body(py, value, target));
    DunderIrshift weakproxy_irshift WrapperDescriptor "($self, value, /)" (py, target, value) =>
        with_operand(py, value, |value| molt_operator_irshift_attached_body(py, target, value));
    DunderAnd weakproxy_and WrapperDescriptor "($self, value, /)" (py, target, value) =>
        with_operand(py, value, |value| molt_operator_and_attached_body(py, target, value));
    DunderRand weakproxy_rand WrapperDescriptor "($self, value, /)" (py, target, value) =>
        with_operand(py, value, |value| molt_operator_and_attached_body(py, value, target));
    DunderIand weakproxy_iand WrapperDescriptor "($self, value, /)" (py, target, value) =>
        with_operand(py, value, |value| molt_operator_iand_attached_body(py, target, value));
    DunderXor weakproxy_xor WrapperDescriptor "($self, value, /)" (py, target, value) =>
        with_operand(py, value, |value| molt_operator_xor_attached_body(py, target, value));
    DunderRxor weakproxy_rxor WrapperDescriptor "($self, value, /)" (py, target, value) =>
        with_operand(py, value, |value| molt_operator_xor_attached_body(py, value, target));
    DunderIxor weakproxy_ixor WrapperDescriptor "($self, value, /)" (py, target, value) =>
        with_operand(py, value, |value| molt_operator_ixor_attached_body(py, target, value));
    DunderOr weakproxy_or WrapperDescriptor "($self, value, /)" (py, target, value) =>
        with_operand(py, value, |value| molt_operator_or_attached_body(py, target, value));
    DunderRor weakproxy_ror WrapperDescriptor "($self, value, /)" (py, target, value) =>
        with_operand(py, value, |value| molt_operator_or_attached_body(py, value, target));
    DunderIor weakproxy_ior WrapperDescriptor "($self, value, /)" (py, target, value) =>
        with_operand(py, value, |value| molt_operator_ior_attached_body(py, target, value));
    DunderFloordiv weakproxy_floordiv WrapperDescriptor "($self, value, /)" (py, target, value) =>
        with_operand(py, value, |value| molt_operator_floordiv_attached_body(py, target, value));
    DunderRfloordiv weakproxy_rfloordiv WrapperDescriptor "($self, value, /)" (py, target, value) =>
        with_operand(py, value, |value| molt_operator_floordiv_attached_body(py, value, target));
    DunderIfloordiv weakproxy_ifloordiv WrapperDescriptor "($self, value, /)" (py, target, value) =>
        with_operand(py, value, |value| molt_operator_ifloordiv_attached_body(py, target, value));
    DunderTruediv weakproxy_truediv WrapperDescriptor "($self, value, /)" (py, target, value) =>
        with_operand(py, value, |value| molt_operator_truediv_attached_body(py, target, value));
    DunderRtruediv weakproxy_rtruediv WrapperDescriptor "($self, value, /)" (py, target, value) =>
        with_operand(py, value, |value| molt_operator_truediv_attached_body(py, value, target));
    DunderItruediv weakproxy_itruediv WrapperDescriptor "($self, value, /)" (py, target, value) =>
        with_operand(py, value, |value| molt_operator_itruediv_attached_body(py, target, value));
    DunderPow weakproxy_pow Power "($self, value, mod=None, /)" (py, target, value, modulus) =>
        with_operand(py, value, |value| with_operand(py, modulus, |modulus| crate::object::ops_arith::number_power(target, value, modulus, false)));
    DunderRpow weakproxy_rpow Power "($self, value, mod=None, /)" (py, target, value, modulus) =>
        with_operand(py, value, |value| with_operand(py, modulus, |modulus| crate::object::ops_arith::number_power(value, target, modulus, false)));
    DunderIpow weakproxy_ipow Power "($self, value, mod=None, /)" (py, target, value, modulus) =>
        with_operand(py, value, |value| with_operand(py, modulus, |modulus| crate::object::ops_arith::number_power(target, value, modulus, true)));
}
