use crate::BuiltinExc;
/// One native method declaration drives attribute lookup and namespace
/// materialization. Only the requested owner is materialized for __dict__.
macro_rules! native_method_table {
    // Lexicographic native families declare the same six ordinary slots. The
    // generated arms also drive namespace publication; there is no second
    // list of methods for inherited lookup or class dictionaries.
    // The family names its six module-scope entries once, so every entry is a
    // nameable item with one identity.
    ($lookup:ident, $publish:ident, $py:ident, $name:ident, [$($extra:ident),*],
     comparison: $family:expr => [$eq:ident, $ne:ident, $lt:ident, $le:ident, $gt:ident, $ge:ident],
     {$($setup:tt)*}, {$($members:tt)*}) => {
        crate::builtins::methods::native_comparison_entry!($family, Eq, $eq);
        crate::builtins::methods::native_comparison_entry!($family, Ne, $ne);
        crate::builtins::methods::native_comparison_entry!($family, Lt, $lt);
        crate::builtins::methods::native_comparison_entry!($family, Le, $le);
        crate::builtins::methods::native_comparison_entry!($family, Gt, $gt);
        crate::builtins::methods::native_comparison_entry!($family, Ge, $ge);
        crate::builtins::methods::native_method_table!(
            $lookup, $publish, $py, $name, [$($extra),*], {$($setup)*}, {
                crate::NameId::DunderEq => crate::builtins::methods::native_comparison_descriptor!($py, $family, Eq, $eq),
                crate::NameId::DunderNe => crate::builtins::methods::native_comparison_descriptor!($py, $family, Ne, $ne),
                crate::NameId::DunderLt => crate::builtins::methods::native_comparison_descriptor!($py, $family, Lt, $lt),
                crate::NameId::DunderLe => crate::builtins::methods::native_comparison_descriptor!($py, $family, Le, $le),
                crate::NameId::DunderGt => crate::builtins::methods::native_comparison_descriptor!($py, $family, Gt, $gt),
                crate::NameId::DunderGe => crate::builtins::methods::native_comparison_descriptor!($py, $family, Ge, $ge),
                $($members)*
            }
        );
    };

    ($lookup:ident, $publish:ident, $py:ident, $name:ident, [$($extra:ident),*],
     {$($setup:tt)*}, {$($member:path $([if $guard:expr])? => $body:expr,)*}) => {
        pub(crate) fn $lookup($py: &crate::PyToken<'_>, $($extra: u64,)* $name: crate::NameId) -> Result<Option<u64>, ()> {
            crate::builtins::methods::method_dispatch($py, || {
                $($setup)*
                Ok(match $name { $($member $(if $guard)? => $body,)* _ => None })
            })
        }
        pub(crate) fn $publish($py: &crate::PyToken<'_>, $($extra: u64,)*) -> bool {
            for name in [$($member),*] {
                if $lookup($py, $($extra,)* name).is_err() { return false; }
            }
            true
        }
    };
}
pub(crate) use native_method_table;

// Each family and operator has its own module-scope typed ABI entry, retaining
// the declaring family when a base descriptor is called explicitly on a
// subclass receiver.
macro_rules! native_comparison_entry {
    ($family:expr, $op:ident, $entry:ident) => {
        pub(crate) extern "C" fn $entry(__context: u64, left: u64, right: u64) -> u64 {
            let __attached_py = unsafe { crate::PyToken::from_attached_context(__context) };

            crate::with_attached_entry_nopanic!(__attached_py, py, {
                $family.invoke(py, left, right, molt_scalar::comparison::RichCompareOp::$op)
            })
        }
    };
}
pub(crate) use native_comparison_entry;

macro_rules! native_comparison_descriptor {
    ($py:ident, $family:expr, $op:ident, $entry:ident) => {{
        use molt_scalar::comparison::RichCompareOp;
        Some(crate::builtins::methods::builtin_func_bits(
            $py,
            crate::builtins::functions::native_callable::NativeCallableSpec::declared(
                crate::builtins::functions::native_callable::NativeCallableKind::WrapperDescriptor,
                $family.owner($py),
                crate::object::ops_compare::rich_compare_name_id(RichCompareOp::$op),
            )
            .with_text_signature("($self, value, /)"),
            fn_ref!($entry),
            2,
        ))
    }};
}
pub(crate) use native_comparison_descriptor;

mod common;
pub(crate) mod core_types;
mod dispatch;
pub(crate) mod io;
pub(crate) mod numeric;
pub(crate) mod sequence;
mod singletons;
pub(crate) mod specialized;

/// Bridge cached builtin allocation into optional method lookup. A missing name
/// is Ok(None); a failed allocation is Err with its original exception. Zero is never a callable value, even though it is a scalar bit
/// pattern. Cached methods are borrowed, so rejecting a result releases nothing.
pub(crate) fn method_dispatch(
    py: &crate::PyToken<'_>,
    lookup: impl FnOnce() -> Result<Option<u64>, ()>,
) -> Result<Option<u64>, ()> {
    match lookup()? {
        Some(0) => {
            if !crate::exception_pending(py) {
                crate::raise_exception::<u64>(
                    py,
                    BuiltinExc::SystemError,
                    "builtin method lookup returned a null callable without an exception",
                );
            }
            Err(())
        }
        // A deleted declaration remains absent after namespace publication.
        Some(bits) if bits == crate::MoltObject::none().bits() => Ok(None),
        result => Ok(result),
    }
}

#[cfg(test)]
pub(crate) use common::set_function_defaults;
pub(crate) use common::{
    alloc_builtin_function, alloc_builtin_function_with_defaults,
    alloc_builtin_function_with_signature, alloc_python_function, alloc_variadic_function,
    builtin_func_bits, builtin_func_bits_with_bind_kind, builtin_func_bits_with_defaults_tuple,
    builtin_func_bits_with_signature, builtin_owner_context_func_bits, builtin_variadic_func_bits,
    configure_builtin_signature, init_native_callable,
};
#[cfg(test)]
pub(crate) use core_types::type_method_bits;
pub(crate) use core_types::{
    memoryview_method_bits, object_method_bits, range_method_bits, type_delattr, type_setattr,
};
pub(crate) use dispatch::{builtin_class_method_bits, io_new_bits, publish_builtin_class_methods};
pub(crate) use io::file_method_bits;
pub(crate) use numeric::{complex_method_bits, float_method_bits, int_method_bits};
pub(crate) use sequence::{
    bytearray_method_bits, bytes_method_bits, slice_method_bits, string_method_bits,
};
pub(crate) use singletons::{
    ellipsis_bits, is_missing_bits, is_not_implemented_bits, missing_bits, not_implemented_bits,
};
pub(crate) use specialized::{asyncgen_method_bits, generator_method_bits};

#[cfg(test)]
mod tests {
    use super::*;

    use crate::*;

    #[test]
    fn suspended_execution_classes_publish_only_their_protocol_methods() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            let classes = builtin_classes(py);
            assert_ne!(classes.coroutine, classes.coroutine_wrapper);
            assert_ne!(
                classes.async_generator_asend,
                classes.async_generator_athrow
            );
            // Poll adapters are internal, never constructed or subclassed.
            for adapter in [
                classes.coroutine_wrapper,
                classes.async_generator_asend,
                classes.async_generator_athrow,
            ] {
                assert!(classes.is_poll_adapter_class(adapter));
                assert!(classes.anchors().contains(&adapter));
                assert!(
                    !crate::builtins::classes::public_builtin_classes(py)
                        .any(|(_, class)| class == adapter)
                );
                for explicit_object_new in [false, true] {
                    let constructed = if explicit_object_new {
                        molt_object_new_bound_attached_body(py, adapter)
                    } else {
                        unsafe { call_callable0(py, adapter) }
                    };
                    dec_ref_bits(py, constructed);
                    assert!(exception_pending(py));
                    let exception = molt_exception_last_attached_body(py);
                    assert!(crate::builtins::exceptions::exception_matches_kind(
                        py,
                        exception,
                        crate::BuiltinExc::TypeError,
                    ));
                    crate::clear_exception(py);
                    dec_ref_bits(py, exception);
                }
                let child_name = dynamic_attr_name_bits(py, b"ForgedAdapter").unwrap();
                let child = molt_class_new_attached_body(py, child_name);
                dec_ref_bits(py, child_name);
                let inherited = molt_class_set_base_attached_body(py, child, adapter);
                dec_ref_bits(py, inherited);
                assert!(exception_pending(py));
                let exception = molt_exception_last_attached_body(py);
                assert!(crate::builtins::exceptions::exception_matches_kind(
                    py,
                    exception,
                    crate::BuiltinExc::TypeError,
                ));
                crate::clear_exception(py);
                dec_ref_bits(py, exception);
                dec_ref_bits(py, child);
            }
            for (class, required, absent) in [
                (
                    classes.coroutine,
                    &[
                        crate::NameId::DunderAwait,
                        crate::NameId::Send,
                        crate::NameId::Throw,
                        crate::NameId::Close,
                    ][..],
                    &[crate::NameId::DunderIter, crate::NameId::DunderNext][..],
                ),
                (
                    classes.coroutine_wrapper,
                    &[
                        crate::NameId::DunderIter,
                        crate::NameId::DunderNext,
                        crate::NameId::Send,
                        crate::NameId::Throw,
                        crate::NameId::Close,
                    ][..],
                    &[crate::NameId::DunderAwait][..],
                ),
                (
                    classes.generator,
                    &[
                        crate::NameId::DunderIter,
                        crate::NameId::DunderNext,
                        crate::NameId::Send,
                        crate::NameId::Throw,
                        crate::NameId::Close,
                    ][..],
                    &[crate::NameId::DunderAwait][..],
                ),
                (
                    classes.async_generator_asend,
                    &[
                        crate::NameId::DunderAwait,
                        crate::NameId::DunderIter,
                        crate::NameId::DunderNext,
                        crate::NameId::Send,
                        crate::NameId::Throw,
                        crate::NameId::Close,
                    ][..],
                    &[crate::NameId::Asend, crate::NameId::DunderAnext][..],
                ),
                (
                    classes.async_generator_athrow,
                    &[
                        crate::NameId::DunderAwait,
                        crate::NameId::DunderIter,
                        crate::NameId::DunderNext,
                        crate::NameId::Send,
                        crate::NameId::Throw,
                        crate::NameId::Close,
                    ][..],
                    &[crate::NameId::Athrow, crate::NameId::Aclose][..],
                ),
            ] {
                let directory = molt_dir_builtin_attached_body(py, class);
                assert!(!exception_pending(py));
                for &name in required {
                    let first = builtin_class_method_bits(py, class, name)
                        .expect("method lookup succeeds")
                        .expect("required method");
                    assert_eq!(builtin_class_method_bits(py, class, name), Ok(Some(first)));
                    let name_bits = dynamic_attr_name_bits(py, name.as_str().as_bytes()).unwrap();
                    let contains = molt_contains_attached_body(py, directory, name_bits);
                    assert!(is_truthy(py, obj_from_bits(contains)));
                    dec_ref_bits(py, contains);
                    dec_ref_bits(py, name_bits);
                }
                for &name in absent {
                    assert_eq!(builtin_class_method_bits(py, class, name), Ok(None));
                    let name_bits = dynamic_attr_name_bits(py, name.as_str().as_bytes()).unwrap();
                    let contains = molt_contains_attached_body(py, directory, name_bits);
                    assert!(!is_truthy(py, obj_from_bits(contains)));
                    dec_ref_bits(py, contains);
                    dec_ref_bits(py, name_bits);
                }
                dec_ref_bits(py, directory);
                assert!(!exception_pending(py));
            }
        });
    }

    #[test]
    fn native_iterator_descriptors_keep_owner_after_exhaustion() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            // The tuple source retires at exhaustion. A cached descriptor must
            // still admit this iterator on every later call, while rejecting a
            // list iterator even though both use TYPE_ID_ITER physically.
            unsafe {
                let tuple = alloc_tuple(py, &[MoltObject::from_int(7).bits()]);
                assert!(!tuple.is_null());
                let source = MoltObject::from_ptr(tuple).bits();
                let iterator = molt_iter_attached_body(py, source);
                dec_ref_bits(py, source);
                let class = builtin_classes(py).tuple_iterator;
                let next = builtin_class_method_bits(py, class, crate::NameId::DunderNext)
                    .unwrap()
                    .unwrap();
                let iter = builtin_class_method_bits(py, class, crate::NameId::DunderIter)
                    .unwrap()
                    .unwrap();
                assert_eq!(crate::builtins::type_ops::type_of_bits(py, iterator), class);
                let same = call_callable1(py, iter, iterator);
                assert_eq!(same, iterator);
                dec_ref_bits(py, same);
                let value = call_callable1(py, next, iterator);
                assert_eq!(value, MoltObject::from_int(7).bits());
                dec_ref_bits(py, value);
                for _ in 0..2 {
                    let result = call_callable1(py, next, iterator);
                    dec_ref_bits(py, result);
                    assert!(exception_pending(py));
                    let exception = molt_exception_last_attached_body(py);
                    assert!(crate::builtins::exceptions::exception_matches_kind(
                        py,
                        exception,
                        crate::BuiltinExc::StopIteration
                    ));
                    crate::clear_exception(py);
                    dec_ref_bits(py, exception);
                    assert_eq!(crate::builtins::type_ops::type_of_bits(py, iterator), class);
                }
                let list = alloc_list(py, &[]);
                assert!(!list.is_null());
                let source = MoltObject::from_ptr(list).bits();
                let wrong = molt_iter_attached_body(py, source);
                dec_ref_bits(py, source);
                let result = call_callable1(py, next, wrong);
                dec_ref_bits(py, result);
                assert!(exception_pending(py));
                let exception = molt_exception_last_attached_body(py);
                assert!(crate::builtins::exceptions::exception_matches_kind(
                    py,
                    exception,
                    crate::BuiltinExc::TypeError
                ));
                crate::clear_exception(py);
                dec_ref_bits(py, exception);
                dec_ref_bits(py, wrong);
                dec_ref_bits(py, iterator);
            }
        });
    }

    #[test]
    fn method_dispatch_distinguishes_status_from_an_admitted_error() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            assert_eq!(method_dispatch(py, || Ok(None)), Ok(None));
            assert_eq!(method_dispatch(py, || Ok(Some(0))), Err(()));
            assert!(exception_pending(py));
            let _ = molt_exception_clear_attached_body(py);
            let cached = object_method_bits(py, crate::NameId::DunderGetattribute)
                .unwrap()
                .unwrap();
            assert_ne!(cached, 0);
            assert_eq!(method_dispatch(py, || Ok(Some(cached))), Ok(Some(cached)));

            let failure = std::cell::Cell::new(0);
            assert_eq!(
                method_dispatch(py, || {
                    raise_exception::<()>(
                        py,
                        BuiltinExc::MemoryError,
                        "method allocation test failure",
                    );
                    failure.set(molt_exception_last_pending_attached_body(py));
                    Ok(Some(0))
                }),
                Err(())
            );
            assert!(exception_pending(py));
            assert_eq!(
                object_method_bits(py, crate::NameId::DunderGetattribute),
                Ok(Some(cached))
            );
            assert_eq!(object_method_bits(py, crate::NameId::Append), Ok(None));
            // IO signatures include defaults that may initialize a singleton.
            // Cold publication and warm lookup both preserve the admitted error.
            let file_io = builtin_classes(py).file_io;
            for name in [crate::NameId::DunderNew, crate::NameId::DunderInit] {
                let method = builtin_class_method_bits(py, file_io, name)
                    .expect("publication succeeds with an admitted error")
                    .expect("FileIO publishes both constructor phases");
                assert_ne!(method, 0);
                assert_eq!(
                    builtin_class_method_bits(py, file_io, name),
                    Ok(Some(method))
                );
                let pending = molt_exception_last_pending_attached_body(py);
                assert_eq!(pending, failure.get());
                dec_ref_bits(py, pending);
            }
            let observed = molt_exception_last_pending_attached_body(py);
            assert_eq!(observed, failure.get());
            molt_exception_clear_attached_body(py);
            dec_ref_bits(py, observed);
            dec_ref_bits(py, failure.get());
        });
    }
}
