//! Class construction and cooperative subclass initialization.
//!
//! State stays with its existing owner; calls preserve transaction and drop order.

use super::*;
use crate::BuiltinExc;
use crate::RuntimeName;
use crate::TypeNameForm;
use crate::builtins::native_arguments::{KeywordOnlyCall, NativeKeywords, bind_keyword_only};
use crate::builtins::type_names::class_type_name;
use crate::runtime_flags::{self, RuntimeFlag};

pub(crate) unsafe fn dispatch_init_subclass_hooks(
    _py: &PyToken<'_>,
    class_bits: u64,
    kw_names: &[u64],
    kw_values: &[u64],
) -> bool {
    unsafe {
        // Own keyword values before descriptor resolution can run user code.
        // The class keywords arrive as one validated mapping's entries.
        let arguments = match CallArguments::retained(_py, None, &[], kw_names, kw_values) {
            Ok(arguments) => arguments,
            Err(_) => return false,
        };
        let init_name_bits = crate::NameId::DunderInitSubclass.bits(_py);
        if exception_pending(_py) {
            return false;
        }
        // The constructor has proved both arguments are the same live type.
        // Use the existing super/descriptor authority, not a second MRO walk:
        // one inherited hook owns cooperative dispatch to the remaining bases.
        let super_ptr =
            crate::object::builders::alloc_super_obj(_py, class_bits, class_bits, class_bits);
        if super_ptr.is_null() {
            return false;
        }
        let _super_owner = PtrDropGuard::new(_py, super_ptr);
        let init_bits = crate::molt_get_attr_name_attached_body(
            _py,
            MoltObject::from_ptr(super_ptr).bits(),
            init_name_bits,
        );
        if exception_pending(_py) {
            dec_ref_bits(_py, init_bits);
            return false;
        }
        // Descriptor binding already supplied the new class receiver.
        let result = call_bind_with_arguments(_py, init_bits, arguments);
        crate::call::discard_owned_call_result(_py, result);
        dec_ref_bits(_py, init_bits);
        !exception_pending(_py)
    }
}

fn trace_call_type_builder_enabled() -> bool {
    runtime_flags::enabled(RuntimeFlag::MOLT_TRACE_CALL_TYPE_BUILDER)
}

pub(super) unsafe fn is_default_type_call(_py: &PyToken<'_>, call_bits: u64) -> bool {
    unsafe {
        let call_obj = obj_from_bits(call_bits);
        let Some(call_ptr) = call_obj.as_ptr() else {
            return false;
        };
        match object_type_id(call_ptr) {
            TYPE_ID_BOUND_METHOD => {
                let func_bits = bound_method_func_bits(call_ptr);
                is_default_type_call(_py, func_bits)
            }
            TYPE_ID_FUNCTION => crate::builtins::functions::CallableIdentity::of_function(call_ptr)
                .is(fn_key!(molt_type_call)),
            _ => false,
        }
    }
}

/// Class construction lends the call's argument vector to `__new__` and
/// `__init__`, as `type.__call__` does: phases borrow until synchronous return.
/// A class never inlines a frame, so the call instruction releases the
/// construction arguments once construction ends, in its own order.
pub(super) unsafe fn call_type_with_arguments(
    _py: &PyToken<'_>,
    call_ptr: *mut u8,
    mut arguments: CallArguments<'_, '_>,
    initializer_code: Option<u64>,
) -> u64 {
    unsafe {
        let class_bits = MoltObject::from_ptr(call_ptr).bits();
        let builtins = builtin_classes(_py);
        if let Err(error) = arguments.prepare_constructor_mapping() {
            return error;
        }
        let builtin_fast = is_builtin_class_bits(_py, class_bits)
            && crate::object::class_is_immutable(_py, call_ptr)
            && !crate::builtins::types::native_constructors::call_runs_phases(builtins, class_bits);
        let metaclass_call =
            arguments.positional().len() == 3 && issubclass_bits(class_bits, builtins.type_obj);
        // Ordinary class forwarding needs the original mapping, not a keyword
        // observation. Only builtin constructor inspection allocates one below.
        if class_bits != builtins.type_obj && !metaclass_call && !builtin_fast {
            return if issubclass_bits(class_bits, builtins.base_exception) {
                crate::call::class_init::construct_exception_from_args(
                    _py,
                    call_ptr,
                    &mut arguments,
                )
            } else {
                crate::call::class_init::construct_regular_class(
                    _py,
                    call_ptr,
                    &arguments,
                    initializer_code,
                )
            };
        }
        let pos_args = arguments.positional();
        if class_bits == builtins.type_obj && pos_args.len() == 3 {
            return build_class_from_args(
                _py,
                class_bits,
                pos_args[0],
                pos_args[1],
                pos_args[2],
                &arguments,
            );
        }
        // Custom metaclass (subclass of type) with 3 args:
        // Meta(name, bases, namespace).  CPython's `type.__call__` dispatches
        // to `Meta.__new__(Meta, name, bases, namespace, **kwds)` and then
        // `Meta.__init__(cls, name, bases, namespace, **kwds)`.  Honor user
        // overrides of either method.
        if pos_args.len() == 3 && issubclass_bits(class_bits, builtins.type_obj) {
            let kwargs_bits = match arguments.keyword_mapping() {
                Ok(mapping) => mapping,
                Err(error) => return error,
            };

            // Look up `__new__` on the metaclass.  If the user did not
            // override it, the lookup resolves to the inherited
            // `type.__new__` (intrinsic `molt_type_new`); use the fast
            // path that also runs `__init_subclass__` and class slot
            // setup inline.  Otherwise dispatch to the user's override.
            use crate::object::class_storage::ClassConstructor;
            let (constructor, new_lookup) = match ClassConstructor::sealed(_py, call_ptr)
                .and_then(|own| Ok((own, own.callable(_py, call_ptr)?)))
            {
                Ok(value) => value,
                Err(()) => {
                    dec_ref_bits(_py, kwargs_bits);
                    return MoltObject::none().bits();
                }
            };
            let new_is_default = new_lookup
                .map(|bits| {
                    let obj = obj_from_bits(bits);
                    let Some(p) = obj.as_ptr() else { return true };
                    if object_type_id(p) != TYPE_ID_FUNCTION {
                        return false;
                    }
                    function_fn_ptr(p) == fn_key!(molt_type_new)
                })
                .unwrap_or(true);

            // `class_attr_lookup_raw_mro` returns borrowed bits.  Match
            // the OLD code path's lifetime contract: never dec-ref the
            // looked-up function bits.
            let new_class_bits = if new_is_default {
                molt_type_new_attached_body(
                    _py,
                    class_bits,
                    pos_args[0],
                    pos_args[1],
                    pos_args[2],
                    kwargs_bits,
                )
            } else {
                let new_bits = new_lookup.expect("non-default __new__ must resolve");
                // `type.__call__` lends its arguments to each constructor
                // phase; only receiver insertion promotes its positional span.
                match arguments.constructor_phase(constructor, class_bits, pos_args) {
                    Ok(new_arguments) => call_bind_with_arguments(_py, new_bits, new_arguments),
                    Err(err) => {
                        dec_ref_bits(_py, kwargs_bits);
                        return err;
                    }
                }
            };

            if exception_pending(_py) {
                dec_ref_bits(_py, new_class_bits);
                dec_ref_bits(_py, kwargs_bits);
                return MoltObject::none().bits();
            }

            // CPython: only invoke `__init__` when `__new__` returned an
            // instance of `cls` (here, of the metaclass).  This matches
            // `type.__call__` semantics.
            let new_class_obj = obj_from_bits(new_class_bits);
            let returned_instance = if let Some(p) = new_class_obj.as_ptr() {
                let inst_class_bits = object_class_bits(p);
                inst_class_bits != 0 && issubclass_bits(inst_class_bits, class_bits)
            } else {
                false
            };

            if returned_instance {
                // The class of the result selects `__init__`, as `type_call` does.
                let init = match crate::builtins::attr::lookup_special_method(
                    _py,
                    new_class_bits,
                    crate::NameId::DunderInit,
                )
                .into_result()
                {
                    Ok(value) => value,
                    Err(()) => {
                        dec_ref_bits(_py, new_class_bits);
                        dec_ref_bits(_py, kwargs_bits);
                        return MoltObject::none().bits();
                    }
                };
                if let Some(init_bits) = init {
                    let init_result = match arguments.constructor_child(None, pos_args) {
                        Ok(init_arguments) => {
                            call_bind_with_arguments(_py, init_bits, init_arguments)
                        }
                        Err(err) => err,
                    };
                    dec_ref_bits(_py, init_bits);
                    // A failed allocation or `__init__` leaves the error pending;
                    // consuming the result reports both the same way.
                    if !crate::call::class_init::consume_init_result(_py, init_result) {
                        dec_ref_bits(_py, new_class_bits);
                        dec_ref_bits(_py, kwargs_bits);
                        return MoltObject::none().bits();
                    }
                }
            }

            dec_ref_bits(_py, kwargs_bits);
            return new_class_bits;
        }
        if class_bits == builtins.type_obj && pos_args.len() == 1 && arguments.keyword_count() == 0
        {
            return crate::builtins::types::class_model::type_of_owned(_py, pos_args[0]);
        }
        if builtin_fast {
            if crate::object::class_storage::refuse_instantiation(_py, call_ptr) {
                return MoltObject::none().bits();
            }
            if class_bits == builtins.super_type {
                return crate::builtins::types::descriptor_objects::super_call(
                    _py,
                    pos_args,
                    arguments.keyword_count() != 0,
                );
            }

            if class_bits == builtins.bool {
                if arguments.keyword_count() != 0 {
                    return raise_exception::<_>(
                        _py,
                        BuiltinExc::TypeError,
                        "bool() takes no keyword arguments",
                    );
                }
                if pos_args.len() > 1 {
                    let msg = format!("bool expected at most 1 argument, got {}", pos_args.len());
                    return raise_exception::<_>(_py, BuiltinExc::TypeError, &msg);
                }
                if pos_args.is_empty() {
                    return MoltObject::from_bool(false).bits();
                }
                let result = is_truthy(_py, obj_from_bits(pos_args[0]));
                if exception_pending(_py) {
                    return MoltObject::none().bits();
                }
                return MoltObject::from_bool(result).bits();
            }

            if class_bits == builtins.reversed {
                if arguments.keyword_count() != 0 {
                    return raise_exception::<_>(
                        _py,
                        BuiltinExc::TypeError,
                        "reversed() takes no keyword arguments",
                    );
                }
                if pos_args.len() != 1 {
                    let msg = format!("reversed expected 1 argument, got {}", pos_args.len());
                    return raise_exception::<_>(_py, BuiltinExc::TypeError, &msg);
                }
                return crate::object::ops::reversed_new_impl(_py, pos_args[0]);
            }

            if class_bits == builtins.filter {
                if arguments.keyword_count() != 0 {
                    return raise_exception::<_>(
                        _py,
                        BuiltinExc::TypeError,
                        "filter() takes no keyword arguments",
                    );
                }
                if pos_args.len() != 2 {
                    let msg = format!("filter expected 2 arguments, got {}", pos_args.len());
                    return raise_exception::<_>(_py, BuiltinExc::TypeError, &msg);
                }
                return crate::object::ops::filter_new_impl(_py, pos_args[0], pos_args[1]);
            }

            if let Err(error) = arguments.observe_constructor_keywords() {
                return error;
            }
            let args = arguments.constructor_view();
            let pos_args = args.pos;
            let kw_names = args.kw_names;
            let kw_values = args.kw_values;
            if let Some(result) = crate::builtins::types::wrappers::try_construct_exact_wrapper(
                _py,
                class_bits,
                pos_args,
                kw_names,
                arguments.constructor_mapping(),
            ) {
                return result;
            }

            if class_bits == builtins.enumerate {
                let Some((iterable_bits, start_opt)) =
                    super::builtin_args::enumerate_operands(_py, pos_args, kw_names, kw_values)
                else {
                    return MoltObject::none().bits();
                };
                return crate::object::ops::enumerate_new_impl(_py, iterable_bits, start_opt);
            }

            if class_bits == builtins.map {
                let strict = if crate::object::ops_sys::runtime_target_at_least(_py, 3, 14) {
                    match strict_keyword(_py, "map", kw_names, kw_values) {
                        Some(strict) => strict,
                        None => return MoltObject::none().bits(),
                    }
                } else if kw_names.is_empty() {
                    false
                } else {
                    return raise_exception::<_>(
                        _py,
                        BuiltinExc::TypeError,
                        "map() takes no keyword arguments",
                    );
                };
                let [function, iterables @ ..] = pos_args else {
                    return crate::object::ops::map_arity_error(_py);
                };
                return crate::object::ops::map_new_impl(_py, *function, iterables, strict);
            }

            if class_bits == builtins.zip {
                let Some(strict) = strict_keyword(_py, "zip", kw_names, kw_values) else {
                    return MoltObject::none().bits();
                };
                return crate::object::ops::zip_new_impl(_py, pos_args, strict);
            }

            if class_bits == builtins.function && !kw_names.is_empty() {
                return crate::builtins::functions::function_type_new_from_call(
                    _py,
                    pos_args,
                    crate::builtins::native_arguments::NativeKeywords::mapping(
                        arguments.constructor_mapping(),
                        kw_names,
                    ),
                );
            }

            if let Some(result) = crate::call::class_init::singleton_call(
                _py,
                class_bits,
                !pos_args.is_empty() || !kw_names.is_empty(),
            ) {
                return result;
            }

            if !kw_names.is_empty() {
                let class_name = class_type_name(_py, TypeNameForm::TpName200, class_bits);
                let msg = format!("{class_name}() takes no keyword arguments");
                return raise_exception::<_>(_py, BuiltinExc::TypeError, &msg);
            }
            return call_class_init_with_args(_py, call_ptr, pos_args);
        }
        let is_exc_subclass = issubclass_bits(class_bits, builtins.base_exception);
        if trace_call_type_builder_enabled() {
            let class_name = class_type_name(_py, TypeNameForm::TpName, class_bits);
            eprintln!(
                "[DEBUG] call_type_with_arguments: class={} bits={:#x} is_exc_subclass={}",
                class_name, class_bits, is_exc_subclass
            );
        }
        if is_exc_subclass {
            return crate::call::class_init::construct_exception_from_args(
                _py,
                call_ptr,
                &mut arguments,
            );
        }
        crate::call::class_init::construct_regular_class(
            _py,
            call_ptr,
            &arguments,
            initializer_code,
        )
    }
}

/// The one keyword of `zip()` and `map()`. CPython parses it before it looks at
/// the positional arguments. `None` when an error is pending.
fn strict_keyword(py: &PyToken<'_>, function: &str, names: &[u64], values: &[u64]) -> Option<bool> {
    let bound = bind_keyword_only::<1>(
        py,
        function,
        KeywordOnlyCall::NoPositional(0),
        NativeKeywords::vector(names, values),
        &["strict"],
    )?;
    let strict = bound[0].is_some_and(|bits| is_truthy(py, obj_from_bits(bits)));
    (!exception_pending(py)).then_some(strict)
}

/// Call a class whose construction `type.__call__` reads itself, for its
/// published `__new__`. `kwargs` is the call's own dictionary.
pub(crate) unsafe fn call_exact_builtin_class(
    py: &PyToken<'_>,
    class: *mut u8,
    values: &[u64],
    kwargs: u64,
) -> u64 {
    match CallArguments::capi(py, None, values, kwargs) {
        Ok(arguments) => unsafe { call_type_with_arguments(py, class, arguments, None) },
        Err(error) => error,
    }
}

unsafe fn build_class_from_args(
    _py: &PyToken<'_>,
    metaclass_bits: u64,
    name_bits: u64,
    bases_bits: u64,
    namespace_bits: u64,
    arguments: &CallArguments<'_, '_>,
) -> u64 {
    unsafe {
        let name_obj = obj_from_bits(name_bits);
        let Some(name_ptr) = name_obj.as_ptr() else {
            return raise_exception::<_>(_py, BuiltinExc::TypeError, "class name must be str");
        };
        if object_type_id(name_ptr) != TYPE_ID_STRING {
            return raise_exception::<_>(_py, BuiltinExc::TypeError, "class name must be str");
        }

        let mut bases_vec: Vec<u64> = Vec::new();
        let mut bases_tuple_bits = bases_bits;
        let mut bases_owned = false;
        if obj_from_bits(bases_bits).is_none() || bases_bits == 0 {
            let tuple_ptr = alloc_tuple(_py, &[]);
            if tuple_ptr.is_null() {
                return MoltObject::none().bits();
            }
            bases_tuple_bits = MoltObject::from_ptr(tuple_ptr).bits();
            bases_owned = true;
        } else if let Some(bases_ptr) = obj_from_bits(bases_bits).as_ptr() {
            match object_type_id(bases_ptr) {
                TYPE_ID_TUPLE => {
                    bases_vec =
                        crate::object::seq_access::with_borrowed(bases_ptr, |bases| bases.to_vec());
                }
                TYPE_ID_TYPE => {
                    let tuple_ptr = alloc_tuple(_py, &[bases_bits]);
                    if tuple_ptr.is_null() {
                        return MoltObject::none().bits();
                    }
                    bases_tuple_bits = MoltObject::from_ptr(tuple_ptr).bits();
                    bases_owned = true;
                    bases_vec.push(bases_bits);
                }
                _ => {
                    return raise_exception::<_>(
                        _py,
                        BuiltinExc::TypeError,
                        "bases must be a tuple of types",
                    );
                }
            }
        }

        if bases_vec.is_empty() {
            let builtins = builtin_classes(_py);
            let tuple_ptr = alloc_tuple(_py, &[builtins.object]);
            if tuple_ptr.is_null() {
                if bases_owned {
                    dec_ref_bits(_py, bases_tuple_bits);
                }
                return MoltObject::none().bits();
            }
            if bases_owned {
                dec_ref_bits(_py, bases_tuple_bits);
            }
            bases_tuple_bits = MoltObject::from_ptr(tuple_ptr).bits();
            bases_owned = true;
            bases_vec.push(builtins.object);
        }

        let mut winner_bits = metaclass_bits;
        for base_bits in bases_vec.iter().copied() {
            let base_meta_bits = type_of_bits(_py, base_bits);
            if issubclass_bits(winner_bits, base_meta_bits) {
                continue;
            }
            if issubclass_bits(base_meta_bits, winner_bits) {
                winner_bits = base_meta_bits;
                continue;
            }
            if bases_owned {
                dec_ref_bits(_py, bases_tuple_bits);
            }
            return raise_exception::<_>(
                _py,
                BuiltinExc::TypeError,
                "metaclass conflict: the metaclass of a derived class must be a (non-strict) subclass of the metaclasses of all its bases",
            );
        }

        if winner_bits != metaclass_bits {
            // The winning metaclass borrows the replacement positional span;
            // this adapter keeps its borrowed operands.
            let class_bits = match arguments
                .constructor_child(None, &[name_bits, bases_tuple_bits, namespace_bits])
            {
                Ok(arguments) => call_bind_with_arguments(_py, winner_bits, arguments),
                Err(err) => err,
            };
            if bases_owned {
                dec_ref_bits(_py, bases_tuple_bits);
            }
            return class_bits;
        }

        // Metaclass selection is the adapter's only construction policy.
        // The canonical type constructor owns namespace copying, metadata cells,
        // unpublished-class cleanup, slots, and the ordered callback phases.
        let kwargs_bits = match arguments.keyword_mapping() {
            Ok(mapping) => mapping,
            Err(error) => {
                if bases_owned {
                    dec_ref_bits(_py, bases_tuple_bits);
                }
                return error;
            }
        };
        let result = molt_type_new_attached_body(
            _py,
            metaclass_bits,
            name_bits,
            bases_tuple_bits,
            namespace_bits,
            kwargs_bits,
        );
        dec_ref_bits(_py, kwargs_bits);
        if bases_owned {
            dec_ref_bits(_py, bases_tuple_bits);
        }
        result
    }
}

#[cfg(test)]
#[path = "class_constructor_tests.rs"]
mod class_constructor_tests;

#[cfg(test)]
#[path = "constructors_binding_tests.rs"]
mod tests;
