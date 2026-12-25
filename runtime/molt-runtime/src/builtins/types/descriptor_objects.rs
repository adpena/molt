use super::*;
use crate::BuiltinExc;
use crate::RuntimeName;
use crate::object::{ClassEdgeOwnership, object_init_class_edge_unpublished};

#[derive(Clone, Copy)]
enum SuperConstructionMode {
    Explicit,
    Implicit,
}

fn super_receiver_class(_py: &PyToken<'_>, type_bits: u64, obj_bits: u64) -> Option<u64> {
    let obj_is_type = obj_from_bits(obj_bits)
        .as_ptr()
        .is_some_and(|ptr| unsafe { object_type_id(ptr) == TYPE_ID_TYPE });
    let actual_class = type_of_bits(_py, obj_bits);
    if obj_is_type && issubclass_bits(obj_bits, type_bits) {
        inc_ref_bits(_py, obj_bits);
        return Some(obj_bits);
    }
    if issubclass_bits(actual_class, type_bits) {
        inc_ref_bits(_py, actual_class);
        return Some(actual_class);
    }
    // CPython's supercheck uses the real subtype relationship first, then the
    // receiver's __class__ attribute. Metaclass __instancecheck__ is not involved.
    let name_bits = crate::NameId::DunderClass.owned_bits(_py)?;
    let claimed_class =
        molt_getattr_builtin_attached_body(_py, obj_bits, name_bits, MoltObject::none().bits());
    dec_ref_bits(_py, name_bits);
    if exception_pending(_py) {
        dec_ref_bits(_py, claimed_class);
        return None;
    }
    let claimed_is_type = obj_from_bits(claimed_class)
        .as_ptr()
        .is_some_and(|ptr| unsafe { object_type_id(ptr) == TYPE_ID_TYPE });
    // The getter can replace the receiver's class and mutate the old class's
    // bases. Compare against the current type, not the pre-callback identity.
    let current_class = type_of_bits(_py, obj_bits);
    if claimed_is_type
        && claimed_class != current_class
        && issubclass_bits(claimed_class, type_bits)
    {
        return Some(claimed_class);
    }
    // Releasing a rejected claim can itself run a finalizer and replace the
    // receiver's class again; diagnostics below observe that later boundary.
    dec_ref_bits(_py, claimed_class);
    let message = if crate::object::ops_sys::runtime_target_at_least(_py, 3, 13) {
        let owner = crate::builtins::classes::class_tp_name_text(_py, type_bits);
        let received = crate::builtins::classes::class_tp_name_text(
            _py,
            if obj_is_type {
                obj_bits
            } else {
                // The user __class__ getter may have changed the actual type.
                type_of_bits(_py, obj_bits)
            },
        );
        let kind = if obj_is_type { "type" } else { "instance of" };
        format!(
            "super(type, obj): obj ({kind} {received}) is not an instance or subtype of type ({owner})."
        )
    } else {
        "super(type, obj): obj must be an instance or subtype of type".to_owned()
    };
    let _ = raise_exception::<u64>(_py, BuiltinExc::TypeError, &message);
    None
}

/// The fields of a super object, each word owned until `store` or `allocate`
/// hands it over. An object that `super.__new__` made has three `None` words.
struct SuperFields<'a, 'py> {
    py: &'a PyToken<'py>,
    type_bits: u64,
    receiver: u64,
    receiver_class: u64,
}

impl Drop for SuperFields<'_, '_> {
    fn drop(&mut self) {
        for bits in [self.type_bits, self.receiver, self.receiver_class] {
            dec_ref_bits(self.py, bits);
        }
    }
}

impl<'a, 'py> SuperFields<'a, 'py> {
    /// `super_init_impl`: check the class and the receiver.
    fn resolve(
        py: &'a PyToken<'py>,
        type_bits: u64,
        obj_bits: u64,
        mode: SuperConstructionMode,
    ) -> Option<Self> {
        let type_obj = obj_from_bits(type_bits);
        if !type_obj
            .as_ptr()
            .is_some_and(|ptr| unsafe { object_type_id(ptr) == TYPE_ID_TYPE })
        {
            let got = type_name(py, type_obj);
            let (exception, message) = match mode {
                SuperConstructionMode::Explicit => (
                    BuiltinExc::TypeError,
                    format!("super() argument 1 must be a type, not {got}"),
                ),
                SuperConstructionMode::Implicit => (
                    BuiltinExc::RuntimeError,
                    format!("super(): __class__ is not a type ({got})"),
                ),
            };
            return raise_exception(py, exception, &message);
        }
        // None is the unbound form for explicit and implicit construction alike.
        let none = MoltObject::none().bits();
        let receiver = if obj_bits == 0 { none } else { obj_bits };
        let receiver_class = if obj_from_bits(receiver).is_none() {
            none
        } else {
            super_receiver_class(py, type_bits, receiver)?
        };
        inc_ref_bits(py, type_bits);
        inc_ref_bits(py, receiver);
        Some(Self {
            py,
            type_bits,
            receiver,
            receiver_class,
        })
    }

    /// `super_init_without_args`: read the running frame.
    fn from_current_frame(py: &'a PyToken<'py>) -> Option<Self> {
        use crate::builtins::frames::{
            PythonArgumentZero, frame_argument_zero, frame_python_context_snapshot,
        };
        use crate::builtins::methods::is_missing_bits;
        let frame = frame_python_context_snapshot(py);
        let argument_item = match frame.context.argument_zero {
            PythonArgumentZero::NoArgument => {
                return raise_exception(py, BuiltinExc::RuntimeError, "super(): no arguments");
            }
            PythonArgumentZero::Value(_) | PythonArgumentZero::Home => None,
            PythonArgumentZero::Cell(bits) => Some(unsafe {
                crate::object::cells::pin_cell_value(
                    py,
                    obj_from_bits(bits)
                        .as_ptr()
                        .expect("validated frame argument cell"),
                )
            }),
        };
        // A synchronous frame's home is the only owner of its argument zero: read
        // it now, as CPython reads `localsplus[0]`, and own it until the super
        // object holds its own reference.
        let home_argument = match frame.context.argument_zero {
            PythonArgumentZero::Home => match frame_argument_zero(py) {
                Ok(argument) => argument,
                Err(()) => return None,
            },
            _ => None,
        };
        let release_home = |py: &PyToken<'_>| {
            if let Some(bits) = home_argument {
                dec_ref_bits(py, bits);
            }
        };
        let argument_bits = match frame.context.argument_zero {
            PythonArgumentZero::Value(bits) => Some(bits),
            PythonArgumentZero::Cell(_) => argument_item.as_ref().map(|item| item.bits()),
            PythonArgumentZero::Home => home_argument,
            PythonArgumentZero::NoArgument => unreachable!(),
        };
        let Some(argument_bits) = argument_bits.filter(|bits| !is_missing_bits(py, *bits)) else {
            release_home(py);
            return raise_exception(py, BuiltinExc::RuntimeError, "super(): arg[0] deleted");
        };
        let Some(cell_bits) = frame.context.class_cell_bits else {
            release_home(py);
            return raise_exception(
                py,
                BuiltinExc::RuntimeError,
                "super(): __class__ cell not found",
            );
        };
        let class_item = unsafe {
            crate::object::cells::pin_cell_value(
                py,
                obj_from_bits(cell_bits)
                    .as_ptr()
                    .expect("validated frame class cell"),
            )
        };
        if is_missing_bits(py, class_item.bits()) {
            release_home(py);
            return raise_exception(
                py,
                BuiltinExc::RuntimeError,
                "super(): empty __class__ cell",
            );
        }
        let result = Self::resolve(
            py,
            class_item.bits(),
            argument_bits,
            SuperConstructionMode::Implicit,
        );
        release_home(py);
        result
    }

    /// The arguments of `super(...)` and of `super.__init__`.
    fn from_call(py: &'a PyToken<'py>, args: &[u64], has_keywords: bool) -> Option<Self> {
        if has_keywords {
            return raise_exception(
                py,
                BuiltinExc::TypeError,
                "super() takes no keyword arguments",
            );
        }
        let none = MoltObject::none().bits();
        match *args {
            [] => Self::from_current_frame(py),
            [class] => Self::resolve(py, class, none, SuperConstructionMode::Explicit),
            [class, object] => Self::resolve(py, class, object, SuperConstructionMode::Explicit),
            _ => raise_exception(
                py,
                BuiltinExc::TypeError,
                &format!("super() expected at most 2 arguments, got {}", args.len()),
            ),
        }
    }

    fn allocate(self) -> u64 {
        let none = MoltObject::none().bits();
        let ptr = alloc_super_obj(self.py, none, none, none);
        if ptr.is_null() {
            return none;
        }
        unsafe { self.store(ptr) };
        MoltObject::from_ptr(ptr).bits()
    }

    /// Give the words to `object` and take its old ones, which drop here.
    unsafe fn store(mut self, object: *mut u8) {
        // SAFETY: the caller admitted a live super object; no Python code runs
        // between the reads and the writes.
        let payload = unsafe { &mut *object.cast::<molt_codegen_abi::SuperPayload>() };
        std::mem::swap(&mut payload.type_bits, &mut self.type_bits);
        std::mem::swap(&mut payload.receiver, &mut self.receiver);
        std::mem::swap(&mut payload.receiver_class, &mut self.receiver_class);
    }
}

fn super_object(fields: Option<SuperFields<'_, '_>>) -> u64 {
    fields.map_or_else(|| MoltObject::none().bits(), SuperFields::allocate)
}

/// `super.__new__`: an unbound object. It reads no argument but the class.
pub(crate) extern "C" fn super_new(__context: u64, args: u64, kwargs: u64) -> u64 {
    let __attached_py = unsafe { crate::PyToken::from_attached_context(__context) };

    crate::with_attached_entry_nopanic!(__attached_py, py, {
        let none = MoltObject::none().bits();
        let Some(call) =
            crate::builtins::native_arguments::NativeArguments::read(py, "super", args, kwargs)
        else {
            return none;
        };
        let declaring = builtin_classes(py).super_type;
        if super::native_constructors::exact_receiver(py, &call, declaring).is_none() {
            return none;
        }
        let ptr = alloc_super_obj(py, none, none, none);
        if ptr.is_null() {
            none
        } else {
            MoltObject::from_ptr(ptr).bits()
        }
    })
}

pub(crate) extern "C" fn super_init(__context: u64, args: u64, kwargs: u64) -> u64 {
    let __attached_py = unsafe { crate::PyToken::from_attached_context(__context) };

    crate::with_attached_entry_nopanic!(__attached_py, py, {
        let none = MoltObject::none().bits();
        let Some(call) =
            crate::builtins::native_arguments::NativeArguments::read(py, "super", args, kwargs)
        else {
            return none;
        };
        let Some(receiver) = call.receiver(py) else {
            return none;
        };
        let Some(object) = obj_from_bits(receiver)
            .as_ptr()
            .filter(|&ptr| unsafe { object_type_id(ptr) == crate::TYPE_ID_SUPER })
        else {
            return raise_exception(
                py,
                BuiltinExc::TypeError,
                &format!(
                    "descriptor '__init__' requires a 'super' object but received a '{}'",
                    type_name(py, obj_from_bits(receiver))
                ),
            );
        };
        if let Some(fields) =
            SuperFields::from_call(py, call.values(), !call.keyword_view().is_empty())
        {
            unsafe { fields.store(object) };
        }
        none
    })
}

pub(crate) fn molt_super_new_attached_body(
    _py: &crate::PyToken<'_>,
    type_bits: u64,
    obj_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        super_object(SuperFields::resolve(
            _py,
            type_bits,
            obj_bits,
            SuperConstructionMode::Explicit,
        ))
    })
}

pub(crate) fn molt_super_from_frame_attached_body(_py: &crate::PyToken<'_>) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        super_object(SuperFields::from_current_frame(_py))
    })
}

/// One arity/keyword and frame-observation authority for all builtin call transports.
pub(crate) fn super_call(_py: &PyToken<'_>, args: &[u64], has_keywords: bool) -> u64 {
    super_object(SuperFields::from_call(_py, args, has_keywords))
}

pub(crate) fn molt_generic_alias_new_attached_body(
    _py: &crate::PyToken<'_>,
    origin_bits: u64,
    args_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        // CPython's Py_GenericAlias keeps a tuple argument (a tuple subclass
        // too) as the same object and packs any other value in a 1-tuple.
        let args_is_tuple = obj_from_bits(args_bits)
            .as_ptr()
            .is_some_and(|ptr| unsafe { object_type_id(ptr) } == TYPE_ID_TUPLE);
        let args_tuple_bits = if args_is_tuple {
            inc_ref_bits(_py, args_bits);
            args_bits
        } else {
            let tuple_ptr = alloc_tuple(_py, &[args_bits]);
            if tuple_ptr.is_null() {
                return MoltObject::none().bits();
            }
            MoltObject::from_ptr(tuple_ptr).bits()
        };
        let ptr = alloc_generic_alias(_py, origin_bits, args_tuple_bits);
        // alloc_generic_alias takes its own reference.
        dec_ref_bits(_py, args_tuple_bits);
        if ptr.is_null() {
            MoltObject::none().bits()
        } else {
            MoltObject::from_ptr(ptr).bits()
        }
    })
}

pub(crate) fn molt_generic_alias_mro_entries_attached_body(
    _py: &crate::PyToken<'_>,
    alias_bits: u64,
    _bases_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let Some(alias_ptr) = obj_from_bits(alias_bits).as_ptr() else {
            return raise_exception::<_>(
                _py,
                BuiltinExc::TypeError,
                "GenericAlias.__mro_entries__ expected GenericAlias",
            );
        };
        unsafe {
            if object_type_id(alias_ptr) != TYPE_ID_GENERIC_ALIAS {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::TypeError,
                    "GenericAlias.__mro_entries__ expected GenericAlias",
                );
            }
            let origin_bits = generic_alias_origin_bits(alias_ptr);
            let tuple_ptr = alloc_tuple(_py, &[origin_bits]);
            if tuple_ptr.is_null() {
                MoltObject::none().bits()
            } else {
                MoltObject::from_ptr(tuple_ptr).bits()
            }
        }
    })
}

/// `GenericAlias.__instancecheck__` and `__subclasscheck__`: a parameterized
/// generic is never class information, as CPython's `ga_instancecheck` and
/// `ga_subclasscheck` refuse it. Tuple and union traversal reach these in
/// member order, so an earlier match still succeeds.
pub(crate) extern "C" fn generic_alias_instancecheck(
    __context: u64,
    _alias_bits: u64,
    _value_bits: u64,
) -> u64 {
    let __attached_py = unsafe { crate::PyToken::from_attached_context(__context) };

    crate::with_attached_entry_nopanic!(__attached_py, py, {
        raise_exception::<_>(
            py,
            BuiltinExc::TypeError,
            "isinstance() argument 2 cannot be a parameterized generic",
        )
    })
}

pub(crate) extern "C" fn generic_alias_subclasscheck(
    __context: u64,
    _alias_bits: u64,
    _value_bits: u64,
) -> u64 {
    let __attached_py = unsafe { crate::PyToken::from_attached_context(__context) };

    crate::with_attached_entry_nopanic!(__attached_py, py, {
        raise_exception::<_>(
            py,
            BuiltinExc::TypeError,
            "issubclass() argument 2 cannot be a parameterized generic",
        )
    })
}

pub(crate) fn molt_generic_alias_type_new_attached_body(
    _py: &crate::PyToken<'_>,
    cls_bits: u64,
    origin_bits: u64,
    args_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let cls_obj = obj_from_bits(cls_bits);
        let Some(cls_ptr) = cls_obj.as_ptr() else {
            return raise_exception::<_>(
                _py,
                BuiltinExc::TypeError,
                "GenericAlias.__new__ expects type",
            );
        };
        unsafe {
            if object_type_id(cls_ptr) != TYPE_ID_TYPE {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::TypeError,
                    "GenericAlias.__new__ expects type",
                );
            }
        }
        let builtins = builtin_classes(_py);
        let is_generic_alias_subtype =
            cls_bits == builtins.generic_alias || issubclass_bits(cls_bits, builtins.generic_alias);
        if !is_generic_alias_subtype {
            return raise_exception::<_>(
                _py,
                BuiltinExc::TypeError,
                "GenericAlias.__new__ expected GenericAlias subtype",
            );
        }

        let out_bits = molt_generic_alias_new_attached_body(_py, origin_bits, args_bits);
        if exception_pending(_py) {
            return MoltObject::none().bits();
        }
        let Some(out_ptr) = obj_from_bits(out_bits).as_ptr() else {
            return out_bits;
        };
        unsafe {
            if !object_init_class_edge_unpublished(
                _py,
                out_ptr,
                cls_bits,
                ClassEdgeOwnership::Owned,
            ) {
                dec_ref_bits(_py, out_bits);
                return MoltObject::none().bits();
            }
        }
        out_bits
    })
}

pub(crate) fn molt_typing_type_param_attached_body(
    _py: &crate::PyToken<'_>,
    typevar_ctor_bits: u64,
    name_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let name_obj = obj_from_bits(name_bits);
        let Some(name_ptr) = name_obj.as_ptr() else {
            return raise_exception::<_>(
                _py,
                BuiltinExc::TypeError,
                "type parameter name must be str",
            );
        };
        unsafe {
            if object_type_id(name_ptr) != TYPE_ID_STRING {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::TypeError,
                    "type parameter name must be str",
                );
            }
        }
        let builder_bits = molt_callargs_new_attached_body(_py, 1, 0);
        if builder_bits == 0 {
            return MoltObject::none().bits();
        }
        unsafe {
            let _ = molt_callargs_push_pos_attached_body(_py, builder_bits, name_bits);
        }
        let typevar_bits = molt_call_bind_attached_body(_py, typevar_ctor_bits, builder_bits);
        if exception_pending(_py) {
            return MoltObject::none().bits();
        }
        let Some(flag_name_bits) = crate::NameId::PrivatePep695.owned_bits(_py) else {
            return MoltObject::none().bits();
        };
        let _ = molt_set_attr_name_attached_body(
            _py,
            typevar_bits,
            flag_name_bits,
            MoltObject::from_bool(true).bits(),
        );
        dec_ref_bits(_py, flag_name_bits);
        if exception_pending(_py) {
            return MoltObject::none().bits();
        }
        typevar_bits
    })
}

include!("../../attached_exports_generated/builtins/types/descriptor_objects.rs");

#[cfg(test)]
mod super_frame_tests {
    use super::*;
    use crate::builtins::frames::{
        PythonArgumentZero, PythonFrameContext, frame_stack_pop, frame_stack_push,
        frame_stack_set_python_context,
    };

    fn cell(py: &PyToken<'_>, bits: u64) -> u64 {
        let ptr = crate::object::cells::alloc_cell(py, bits);
        assert!(!ptr.is_null());
        MoltObject::from_ptr(ptr).bits()
    }

    fn assert_error(py: &PyToken<'_>, result: u64, kind: crate::BuiltinExc, expected: &str) {
        assert!(obj_from_bits(result).is_none());
        let error = crate::builtins::exceptions::molt_exception_last_pending_attached_body(py);
        assert!(crate::builtins::exceptions::exception_matches_kind(
            py, error, kind
        ));
        let message = crate::format_exception_message(py, obj_from_bits(error).as_ptr().unwrap());
        assert!(message.contains(expected), "{message}");
        crate::molt_exception_clear_attached_body(py);
        dec_ref_bits(py, error);
        dec_ref_bits(py, result);
    }

    #[test]
    fn executing_frame_super_uses_cpython_error_precedence() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            frame_stack_push(py, 0);
            let missing = missing_bits(py);
            let empty_class_cell = cell(py, missing);
            let invalid_class_cell = cell(py, MoltObject::from_int(42).bits());
            let missing_argument_cell = cell(py, missing);
            let value = MoltObject::none().bits();
            let cases = [
                (
                    PythonArgumentZero::NoArgument,
                    Some(invalid_class_cell),
                    "super(): no arguments",
                ),
                (
                    PythonArgumentZero::Value(missing),
                    None,
                    "super(): arg[0] deleted",
                ),
                (
                    PythonArgumentZero::Cell(missing_argument_cell),
                    Some(invalid_class_cell),
                    "super(): arg[0] deleted",
                ),
                (
                    PythonArgumentZero::Value(value),
                    None,
                    "super(): __class__ cell not found",
                ),
                (
                    PythonArgumentZero::Value(value),
                    Some(empty_class_cell),
                    "super(): empty __class__ cell",
                ),
                (
                    PythonArgumentZero::Value(value),
                    Some(invalid_class_cell),
                    "super(): __class__ is not a type (int)",
                ),
            ];
            for (argument_zero, class_cell_bits, message) in cases {
                assert!(frame_stack_set_python_context(
                    py,
                    PythonFrameContext {
                        argument_zero,
                        class_cell_bits
                    }
                ));
                assert_error(
                    py,
                    molt_super_from_frame_attached_body(py),
                    crate::BuiltinExc::RuntimeError,
                    message,
                );
            }
            frame_stack_pop(py);
            for bits in [empty_class_cell, invalid_class_cell, missing_argument_cell] {
                dec_ref_bits(py, bits);
            }
        });
    }

    #[test]
    fn indirect_and_bound_super_calls_share_live_cell_context() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            let classes = builtin_classes(py);
            let argument_cell = cell(py, MoltObject::from_int(1).bits());
            let class_cell = cell(py, classes.object);
            frame_stack_push(py, 0);
            assert!(frame_stack_set_python_context(
                py,
                PythonFrameContext {
                    argument_zero: PythonArgumentZero::Cell(argument_cell),
                    class_cell_bits: Some(class_cell),
                }
            ));
            unsafe {
                let direct = call_callable0(py, classes.super_type);
                assert!(!exception_pending(py));
                let direct_ptr = obj_from_bits(direct).as_ptr().unwrap();
                assert_eq!(
                    crate::object::layout::super_receiver_class_bits(direct_ptr),
                    classes.int
                );
                dec_ref_bits(py, direct);
                // Mutate the existing argument cell; no snapshot republishing is needed.
                let changed = crate::object::cells::molt_cell_set_attached_body(
                    py,
                    argument_cell,
                    MoltObject::none().bits(),
                );
                assert!(!exception_pending(py));
                assert!(obj_from_bits(changed).is_none());
                let args = molt_callargs_new_attached_body(py, 0, 0);
                let bound = molt_call_bind_attached_body(py, classes.super_type, args);
                assert!(!exception_pending(py));
                let bound_ptr = obj_from_bits(bound).as_ptr().unwrap();
                assert!(
                    obj_from_bits(crate::object::layout::super_receiver_class_bits(bound_ptr))
                        .is_none()
                );
                dec_ref_bits(py, bound);
                let changed = crate::object::cells::molt_cell_set_attached_body(
                    py,
                    class_cell,
                    MoltObject::from_int(42).bits(),
                );
                assert!(!exception_pending(py));
                assert!(obj_from_bits(changed).is_none());
                assert_error(
                    py,
                    call_callable0(py, classes.super_type),
                    crate::BuiltinExc::RuntimeError,
                    "super(): __class__ is not a type (int)",
                );
                for bits in [argument_cell, class_cell] {
                    let ptr = obj_from_bits(bits).as_ptr().unwrap();
                    assert_eq!(
                        (*crate::object::header_from_obj_ptr(ptr)).ref_count_snapshot(),
                        2
                    );
                }
            }
            frame_stack_pop(py);
            for bits in [argument_cell, class_cell] {
                let ptr = obj_from_bits(bits).as_ptr().unwrap();
                assert_eq!(
                    unsafe { (*crate::object::header_from_obj_ptr(ptr)).ref_count_snapshot() },
                    1,
                );
                dec_ref_bits(py, bits);
            }
        });
    }

    #[test]
    fn super_receiver_class_is_retained_and_exposed() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            let classes = builtin_classes(py);
            let receiver = MoltObject::from_int(3).bits();
            let result = molt_super_new_attached_body(py, classes.object, receiver);
            assert!(!exception_pending(py));
            let repr = crate::molt_repr_from_obj_attached_body(py, result);
            assert_eq!(
                string_obj_to_owned(obj_from_bits(repr)).as_deref(),
                Some("<super: <class 'object'>, <int object>>"),
            );
            dec_ref_bits(py, repr);
            for (name, expected) in [
                (b"__thisclass__".as_slice(), classes.object),
                (b"__self__".as_slice(), receiver),
                (b"__self_class__".as_slice(), classes.int),
            ] {
                let name_bits = dynamic_attr_name_bits(py, name).unwrap();
                let actual = crate::molt_get_attr_name_attached_body(py, result, name_bits);
                assert!(!exception_pending(py));
                assert_eq!(actual, expected);
                dec_ref_bits(py, actual);
                dec_ref_bits(py, name_bits);
            }
            dec_ref_bits(py, result);
            assert_error(
                py,
                molt_super_new_attached_body(py, MoltObject::from_int(42).bits(), receiver),
                crate::BuiltinExc::TypeError,
                "super() argument 1 must be a type, not int",
            );
        });
    }
}
