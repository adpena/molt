//! Published builtin constructors own argument contracts and native allocation.
//! type.__call__ uses the same __new__/__init__ lifecycle for exact classes and
//! heap subtypes. Explicit descriptors run only their named constructor phase.

use crate::BuiltinExc;
use crate::TypeNameForm;
use crate::builtins::classes::BuiltinClasses;
use crate::builtins::functions::RuntimeCallableRef;
use crate::builtins::functions::native_callable::NativeCallableSpec;
use crate::builtins::native_arguments::NativeArguments as Arguments;
use crate::builtins::type_names::{class_type_name, object_type_name};
use crate::object::native_instance::NativePayload;
use crate::*;

/// How a class of the builtin family makes its `__new__`.
enum Constructor {
    /// The body reads its receiver and its arguments itself.
    Variadic(RuntimeCallableRef),
    /// The binder checks a fixed number of arguments.
    Fixed(RuntimeCallableRef, u64),
    Type,
    /// `__new__` makes the stream, and `__init__` reads the arguments.
    Io,
    /// The exception table states whether the class has one.
    Exception(BuiltinExc),
    /// `type.__call__` owns the one construction body of the exact class.
    Exact,
    /// The class has no `__new__` of its own, as a NULL `tp_new` in CPython.
    None,
}

/// Who reads the arguments of a call of the class itself.
#[derive(Clone, Copy, PartialEq, Eq)]
enum CallArguments {
    /// The published `__new__` and `__init__`, each its own phase.
    Phases,
    /// `type.__call__`, before it makes the instance.
    Inspect,
}

macro_rules! builtin_constructors {
    ($($field:ident => $constructor:expr, $arguments:ident;)*) => {
        /// The one declaration of `__new__` for the builtin family. The method
        /// tables publish it, and the class seal reads it. Every class has a
        /// row: the pattern below names each field, so a class without a row
        /// does not compile.
        fn constructor(classes: &BuiltinClasses, class: u64) -> Constructor {
            use Constructor::{Exact, Exception, Fixed, Io, None, Type, Variadic};
            let &BuiltinClasses { anchor_lifecycle: _, $($field,)* } = classes;
            $(if class == $field {
                return $constructor;
            })*
            None
        }

        /// Whether a call of `class` hands its arguments to the published
        /// `__new__` and `__init__`, with no second argument parser.
        pub(crate) fn call_runs_phases(classes: &BuiltinClasses, class: u64) -> bool {
            $((CallArguments::$arguments == CallArguments::Phases && class == classes.$field))||*
        }
    };
}

builtin_constructors! {
    object => Fixed(fn_ref!(molt_object_new_bound), 1), Phases;
    type_obj => Type, Inspect;
    none_type => Exact, Inspect;
    not_implemented_type => Exact, Inspect;
    ellipsis_type => Exact, Inspect;
    encoding_map => None, Inspect;
    base_exception => Exception(BuiltinExc::BaseException), Inspect;
    exception => Exception(BuiltinExc::Exception), Inspect;
    base_exception_group => Exception(BuiltinExc::BaseExceptionGroup), Inspect;
    exception_group => Exception(BuiltinExc::ExceptionGroup), Inspect;
    int => Variadic(fn_ref!(int_new)), Phases;
    float => Variadic(fn_ref!(float_new)), Phases;
    complex => Variadic(fn_ref!(complex_new)), Phases;
    bool => Exact, Inspect;
    str => Variadic(fn_ref!(str_new)), Phases;
    bytes => Variadic(fn_ref!(bytes_new)), Phases;
    bytearray => Variadic(fn_ref!(bytearray_new)), Phases;
    list => Variadic(fn_ref!(list_new)), Phases;
    tuple => Variadic(fn_ref!(tuple_new)), Phases;
    dict => Variadic(fn_ref!(dict_new)), Phases;
    dict_keys => None, Inspect;
    dict_items => None, Inspect;
    dict_values => None, Inspect;
    set => Variadic(fn_ref!(set_new)), Phases;
    frozenset => Variadic(fn_ref!(frozenset_new)), Phases;
    frozendict => Variadic(fn_ref!(frozendict_new)), Phases;
    range => Exact, Inspect;
    slice => Exact, Inspect;
    memoryview => Variadic(fn_ref!(memoryview_new)), Phases;
    io_base => None, Inspect;
    raw_io_base => None, Inspect;
    buffered_io_base => None, Inspect;
    text_io_base => None, Inspect;
    file => None, Inspect;
    file_io => Io, Phases;
    buffered_reader => None, Phases;
    buffered_writer => None, Phases;
    buffered_random => None, Phases;
    text_io_wrapper => None, Phases;
    bytes_io => Io, Phases;
    string_io => Io, Phases;
    function => Variadic(fn_ref!(function_new)), Inspect;
    coroutine => None, Inspect;
    coroutine_wrapper => None, Inspect;
    generator => None, Inspect;
    async_generator => None, Inspect;
    async_generator_asend => None, Inspect;
    async_generator_athrow => None, Inspect;
    iterator => None, Inspect;
    callable_iterator => None, Inspect;
    bytes_iterator => None, Inspect;
    bytearray_iterator => None, Inspect;
    dict_keyiterator => None, Inspect;
    dict_valueiterator => None, Inspect;
    dict_itemiterator => None, Inspect;
    dict_reversekeyiterator => None, Inspect;
    dict_reversevalueiterator => None, Inspect;
    dict_reverseitemiterator => None, Inspect;
    list_iterator => None, Inspect;
    list_reverseiterator => None, Inspect;
    generic_alias_iterator => None, Inspect;
    range_iterator => None, Inspect;
    longrange_iterator => None, Inspect;
    set_iterator => None, Inspect;
    str_iterator => None, Inspect;
    str_ascii_iterator => None, Inspect;
    tuple_iterator => None, Inspect;
    enumerate => Variadic(fn_ref!(enumerate_new)), Inspect;
    reversed => Exact, Inspect;
    zip => Exact, Inspect;
    map => Exact, Inspect;
    filter => Exact, Inspect;
    builtin_function_or_method => None, Inspect;
    builtin_method => None, Inspect;
    method_descriptor => None, Inspect;
    wrapper_descriptor => None, Inspect;
    classmethod_descriptor => None, Inspect;
    method_wrapper => None, Inspect;
    code => Variadic(fn_ref!(code_new)), Phases;
    frame => None, Inspect;
    traceback => Variadic(fn_ref!(traceback_new)), Phases;
    module => Variadic(fn_ref!(molt_module_type_new)), Phases;
    super_type => Variadic(fn_ref!(super_new)), Inspect;
    classmethod => Variadic(fn_ref!(molt_classmethod_type_new)), Inspect;
    staticmethod => Variadic(fn_ref!(molt_staticmethod_type_new)), Inspect;
    property => Variadic(fn_ref!(molt_property_type_new)), Inspect;
    lazy_import => None, Inspect;
    generic_alias => Fixed(fn_ref!(molt_generic_alias_type_new), 3), Inspect;
    union_type => None, Inspect;
    reference_type => Variadic(fn_ref!(weakref_new_method)), Inspect;
    proxy_type => None, Inspect;
    callable_proxy_type => None, Inspect;
}

/// Whether `class` of the builtin family has its own `__new__`.
pub(crate) fn declares_constructor(classes: &BuiltinClasses, class: u64) -> bool {
    match constructor(classes, class) {
        Constructor::None => false,
        Constructor::Exception(kind) => kind.spec().declared_new_slot().is_some(),
        _ => true,
    }
}

/// The published `__new__` of a class of the builtin family or of a builtin
/// exception. Borrowed.
pub(crate) fn constructor_bits(py: &PyToken<'_>, class: u64) -> Option<u64> {
    use crate::builtins::methods;
    let spec =
        NativeCallableSpec::constructor(class).with_text_signature("($type, *args, **kwargs)");
    let exception = obj_from_bits(class).as_ptr().and_then(|class| unsafe {
        crate::object::class_storage::class_builtin_exception_kind(class)
    });
    let constructor = match exception {
        Some(kind) => Constructor::Exception(kind),
        None => constructor(builtin_classes(py), class),
    };
    Some(match constructor {
        Constructor::None => return None,
        Constructor::Exception(kind) => {
            kind.spec().declared_new_slot()?;
            methods::builtin_owner_context_func_bits(py, spec, fn_ref!(exception_new))
        }
        Constructor::Variadic(body) => methods::builtin_variadic_func_bits(py, spec, body),
        Constructor::Fixed(body, arity) => methods::builtin_func_bits(py, spec, body, arity),
        Constructor::Type => methods::builtin_func_bits_with_bind_kind(
            py,
            spec,
            fn_ref!(molt_type_new),
            5,
            BIND_KIND_TYPE_NEW_INIT,
        ),
        Constructor::Io => {
            methods::builtin_owner_context_func_bits(py, spec, fn_ref!(io_stream_new))
        }
        Constructor::Exact => {
            methods::builtin_owner_context_func_bits(py, spec, fn_ref!(exact_new))
        }
    })
}

/// The receiver of `X.__new__` for a type whose payload has no room for the
/// fields of a subclass, so a subclass is refused.
pub(crate) fn exact_receiver(
    py: &PyToken<'_>,
    call: &Arguments<'_, '_>,
    declaring: u64,
) -> Option<*mut u8> {
    let (class, ptr) =
        crate::builtins::type_ops::native_subtype(py, declaring, call.positional.first().copied())?;
    if class != declaring {
        let base = class_type_name(py, TypeNameForm::TpName, declaring);
        let name = class_type_name(py, TypeNameForm::TpName, class);
        return raise_exception(
            py,
            BuiltinExc::TypeError,
            &format!("cannot create '{name}' instances: Molt cannot extend '{base}'"),
        );
    }
    Some(ptr)
}

/// `X.__new__` of a class whose arguments `type.__call__` reads itself. The
/// exact class takes that one body.
pub(crate) extern "C" fn exact_new(__context: u64, declaring: u64, args: u64, kwargs: u64) -> u64 {
    let __attached_py = unsafe { crate::PyToken::from_attached_context(__context) };

    crate::with_attached_entry_nopanic!(__attached_py, py, {
        let Some(call) = Arguments::read(py, "constructor", args, kwargs) else {
            return MoltObject::none().bits();
        };
        let Some(class) = exact_receiver(py, &call, declaring) else {
            return MoltObject::none().bits();
        };
        unsafe { crate::call::bind::call_exact_builtin_class(py, class, call.values(), kwargs) }
    })
}

/// `enum_new`: Argument Clinic reads the arguments. A call of the exact class
/// takes `enumerate_vectorcall` instead, which has its own texts.
pub(crate) extern "C" fn enumerate_new(__context: u64, args: u64, kwargs: u64) -> u64 {
    let __attached_py = unsafe { crate::PyToken::from_attached_context(__context) };

    crate::with_attached_entry_nopanic!(__attached_py, py, {
        let none = MoltObject::none().bits();
        let label = "enumerate";
        let Some(call) = Arguments::read(py, label, args, kwargs) else {
            return none;
        };
        if exact_receiver(py, &call, builtin_classes(py).enumerate).is_none() {
            return none;
        }
        let Some(bound) = call.named(py, label, ["iterable", "start"], 1) else {
            return none;
        };
        let ([iterable, start], _owners) = bound.into_parts();
        let iterable = iterable.expect("a required argument");
        unsafe { crate::object::ops::enumerate_new_impl(py, iterable, start) }
    })
}

/// `X.__new__` of a builtin exception. The class fixes the layout. The slot of
/// `X` decides, before the arguments are read, whether `X` may make it, and
/// then what it stores; `__init__` fills the rest. Only `OSError` refuses
/// keywords, unless a Python `__init__` reads them (CPython's
/// `oserror_use_init`).
pub(crate) extern "C" fn exception_new(
    __context: u64,
    declaring: u64,
    args: u64,
    kwargs: u64,
) -> u64 {
    let __attached_py = unsafe { crate::PyToken::from_attached_context(__context) };

    crate::with_attached_entry_nopanic!(__attached_py, py, {
        let none = MoltObject::none().bits();
        let Some(call) = Arguments::read(py, "exception", args, kwargs) else {
            return none;
        };
        let Some(class) = call.new_receiver(py, declaring) else {
            return none;
        };
        if call.keyword_pairs().next().is_some() {
            match crate::builtins::exceptions::init_reads_call(py, class) {
                Ok(true) => {}
                Ok(false) => {
                    let name = class_type_name(py, TypeNameForm::TpName200, class);
                    return raise_exception(
                        py,
                        BuiltinExc::TypeError,
                        &format!("{name}() takes no keyword arguments"),
                    );
                }
                Err(()) => return none,
            }
        }
        let slot = obj_from_bits(declaring)
            .as_ptr()
            .and_then(|class| unsafe {
                crate::object::class_storage::class_builtin_exception_kind(class)
            })
            .expect("a builtin exception declares this constructor")
            .spec()
            .effective_new_slot();
        let values = alloc_tuple(py, call.values());
        if values.is_null() {
            return none;
        }
        let values = MoltObject::from_ptr(values).bits();
        let instance = crate::builtins::exceptions::alloc_exception_by_new(py, slot, class, values);
        dec_ref_bits(py, values);
        if instance.is_null() {
            none
        } else {
            MoltObject::from_ptr(instance).bits()
        }
    })
}

/// Compiled code has no bytecode, so there is nothing to make a code object of.
pub(crate) extern "C" fn code_new(__context: u64, args: u64, kwargs: u64) -> u64 {
    let __attached_py = unsafe { crate::PyToken::from_attached_context(__context) };

    crate::with_attached_entry_nopanic!(__attached_py, py, {
        let Some(call) = Arguments::read(py, "code", args, kwargs) else {
            return MoltObject::none().bits();
        };
        if call.new_receiver(py, builtin_classes(py).code).is_none() {
            return MoltObject::none().bits();
        }
        raise_exception(
            py,
            BuiltinExc::TypeError,
            "code() cannot make a code object: compiled code has no CPython bytecode; dynamic execution is unsupported (spec 0216)",
        )
    })
}

pub(crate) extern "C" fn traceback_new(__context: u64, args: u64, kwargs: u64) -> u64 {
    let __attached_py = unsafe { crate::PyToken::from_attached_context(__context) };

    crate::with_attached_entry_nopanic!(__attached_py, py, {
        let none = MoltObject::none().bits();
        // The type's Argument Clinic name changed with 3.13.
        let label = if crate::object::ops_sys::runtime_target_at_least(py, 3, 13) {
            "traceback"
        } else {
            "TracebackType"
        };
        let Some(call) = Arguments::read(py, label, args, kwargs) else {
            return none;
        };
        let classes = builtin_classes(py);
        if call.new_receiver(py, classes.traceback).is_none() {
            return none;
        }
        let Some(bound) = call.named(
            py,
            label,
            ["tb_next", "tb_frame", "tb_lasti", "tb_lineno"],
            4,
        ) else {
            return none;
        };
        let [next, frame, lasti, line] = bound.map(|value| value.expect("required argument"));
        // Argument Clinic converts in declaration order; `tb_new_impl` then
        // checks `tb_next`.
        if type_of_bits(py, frame) != classes.frame {
            let given = object_type_name(py, TypeNameForm::BadArgument, frame);
            return raise_exception(
                py,
                BuiltinExc::TypeError,
                &format!("{label}() argument 'tb_frame' must be frame, not {given}"),
            );
        }
        let Some(lasti) = crate::builtins::numbers::index_c_int_from_obj(py, lasti) else {
            return none;
        };
        let Some(line) = crate::builtins::numbers::index_c_int_from_obj(py, line) else {
            return none;
        };
        if !obj_from_bits(next).is_none() && type_of_bits(py, next) != classes.traceback {
            let given = object_type_name(py, TypeNameForm::TpName, next);
            return raise_exception(
                py,
                BuiltinExc::TypeError,
                &format!("expected traceback object or None, got '{given}'"),
            );
        }
        unsafe {
            crate::builtins::frames::alloc_traceback_obj(
                py,
                frame,
                i64::from(line),
                next,
                i64::from(lasti),
            )
        }
        .unwrap_or(none)
    })
}

unsafe fn owner(py: &PyToken<'_>, call: &Arguments<'_, '_>, base: u64) -> Option<(u64, *mut u8)> {
    unsafe {
        let (class, ptr) =
            crate::builtins::type_ops::native_subtype(py, base, call.positional.first().copied())?;
        crate::object::class_finish_definition(py, ptr).ok()?;
        Some((class, ptr))
    }
}

/// tuple/float/frozenset tp_new tolerate keywords only when a subtype's custom
/// tp_init consumes them (CPython clinic wrappers and frozenset_new).
unsafe fn custom_init(py: &PyToken<'_>, class: u64, base: u64) -> Result<bool, ()> {
    unsafe {
        if class == base {
            return Ok(false);
        }
        let name = crate::NameId::DunderInit.bits(py);
        let class = obj_from_bits(class).as_ptr().unwrap();
        let base = obj_from_bits(base).as_ptr().unwrap();
        Ok(class_attr_lookup_raw_mro(py, class, name)?
            != class_attr_lookup_raw_mro(py, base, name)?)
    }
}

fn pointer_bits(ptr: *mut u8) -> u64 {
    if ptr.is_null() {
        MoltObject::none().bits()
    } else {
        MoltObject::from_ptr(ptr).bits()
    }
}

pub(crate) extern "C" fn function_new(__context: u64, args: u64, kwargs: u64) -> u64 {
    let __attached_py = unsafe { crate::PyToken::from_attached_context(__context) };

    crate::with_attached_entry_nopanic!(__attached_py, py, {
        let Some(call) = Arguments::read(py, "function.__new__", args, kwargs) else {
            return MoltObject::none().bits();
        };
        if call
            .new_receiver(py, builtin_classes(py).function)
            .is_none()
        {
            return MoltObject::none().bits();
        }
        unsafe {
            crate::builtins::functions::function_type_new_from_call(
                py,
                call.values(),
                call.keyword_view(),
            )
        }
    })
}

/// How a constructor's `encoding`/`errors` type error names the given value.
#[derive(Clone, Copy)]
enum CodecArgumentNaming {
    /// Argument Clinic: None by value, every other type by name.
    Clinic,
    /// CPython 3.13+ `unicode_vectorcall` (`arg_as_utf8`): `%T`, the type's
    /// fully qualified name, for `str(...)` called positionally on exact `str`.
    TypeName,
}

impl CodecArgumentNaming {
    /// The naming `str(...)` uses: `unicode_vectorcall` handles exact `str`
    /// with positional arguments from 3.13; keywords and subclasses go through
    /// `unicode_new`, whose Clinic converter names None by value.
    fn for_str(py: &PyToken<'_>, class: u64, call: &Arguments<'_, '_>) -> Self {
        if class == builtin_classes(py).str
            && call.keyword_view().is_empty()
            && crate::object::ops_sys::runtime_target_at_least(py, 3, 13)
        {
            Self::TypeName
        } else {
            Self::Clinic
        }
    }
}

fn codec_arguments(
    py: &PyToken<'_>,
    label: &str,
    bound: &[Option<u64>; 3],
    naming: CodecArgumentNaming,
) -> bool {
    for (index, name) in [(1, "encoding"), (2, "errors")] {
        let Some(bits) = bound[index] else { continue };
        let Some(ptr) = obj_from_bits(bits)
            .as_ptr()
            .filter(|&ptr| unsafe { object_type_id(ptr) == TYPE_ID_STRING })
        else {
            let label = format!("{label}() argument '{name}'");
            match naming {
                CodecArgumentNaming::Clinic => {
                    crate::object::ops_string::bad_argument(py, &label, "str", bits);
                }
                CodecArgumentNaming::TypeName => {
                    let class = type_of_bits(py, bits);
                    let given = crate::builtins::classes::class_fully_qualified_name(py, class);
                    let given = String::from_utf8_lossy(&given);
                    raise_exception::<()>(
                        py,
                        BuiltinExc::TypeError,
                        &format!("{label} must be str, not {given}"),
                    );
                }
            }
            return false;
        };
        let value = unsafe { std::slice::from_raw_parts(string_bytes(ptr), string_len(ptr)) };
        // Argument Clinic exports strict UTF-8 before checking embedded NUL.
        if !crate::object::ops_string::require_strict_utf8(py, bits) {
            return false;
        }
        if value.contains(&0) {
            raise_exception::<()>(py, BuiltinExc::ValueError, "embedded null character");
            return false;
        }
    }
    true
}

pub(crate) extern "C" fn list_new(__context: u64, args: u64, kwargs: u64) -> u64 {
    let __attached_py = unsafe { crate::PyToken::from_attached_context(__context) };

    crate::with_attached_entry_nopanic!(__attached_py, py, {
        let Some(call) = Arguments::read(py, "constructor", args, kwargs) else {
            return MoltObject::none().bits();
        };
        let Some((_, class)) = (unsafe { owner(py, &call, builtin_classes(py).list) }) else {
            return MoltObject::none().bits();
        };
        unsafe { crate::call::class_init::alloc_instance_for_class(py, class) }
    })
}

pub(crate) extern "C" fn dict_new(__context: u64, args: u64, kwargs: u64) -> u64 {
    let __attached_py = unsafe { crate::PyToken::from_attached_context(__context) };

    crate::with_attached_entry_nopanic!(__attached_py, py, {
        let Some(call) = Arguments::read(py, "constructor", args, kwargs) else {
            return MoltObject::none().bits();
        };
        let Some((bits, class)) = (unsafe { owner(py, &call, builtin_classes(py).dict) }) else {
            return MoltObject::none().bits();
        };
        if bits == builtin_classes(py).dict {
            molt_dict_new_attached_body(py, 0)
        } else {
            unsafe { crate::call::class_init::alloc_instance_for_class(py, class) }
        }
    })
}

pub(crate) extern "C" fn frozendict_new(__context: u64, args: u64, kwargs: u64) -> u64 {
    let __attached_py = unsafe { crate::PyToken::from_attached_context(__context) };
    crate::with_attached_entry_nopanic!(__attached_py, py, {
        let Some(call) = Arguments::read(py, "constructor", args, kwargs) else {
            return MoltObject::none().bits();
        };
        if !crate::object::ops_sys::runtime_target_at_least(py, 3, 15) {
            return raise_exception::<u64>(
                py,
                BuiltinExc::TypeError,
                "frozendict requires Python 3.15",
            );
        }
        let base = builtin_classes(py).frozendict;
        let Some(class) = call.new_receiver(py, base) else {
            return MoltObject::none().bits();
        };
        let Some(value) = call.positional_only(py, crate::builtins::classes::FROZENDICT_NAME, true)
        else {
            return MoltObject::none().bits();
        };
        let source = (value != missing_bits(py)).then_some(value);
        pointer_bits(crate::object::builders::alloc_frozendict(
            py,
            class,
            source,
            call.keyword_pairs(),
        ))
    })
}

pub(crate) extern "C" fn set_new(__context: u64, args: u64, kwargs: u64) -> u64 {
    let __attached_py = unsafe { crate::PyToken::from_attached_context(__context) };

    crate::with_attached_entry_nopanic!(__attached_py, py, {
        let Some(call) = Arguments::read(py, "constructor", args, kwargs) else {
            return MoltObject::none().bits();
        };
        let Some(class) = call.new_receiver(py, builtin_classes(py).set) else {
            return MoltObject::none().bits();
        };
        pointer_bits(unsafe {
            crate::object::builders::alloc_native_set(py, class, NativePayload::Set, None)
        })
    })
}

pub(crate) extern "C" fn bytearray_new(__context: u64, args: u64, kwargs: u64) -> u64 {
    let __attached_py = unsafe { crate::PyToken::from_attached_context(__context) };

    crate::with_attached_entry_nopanic!(__attached_py, py, {
        let Some(call) = Arguments::read(py, "constructor", args, kwargs) else {
            return MoltObject::none().bits();
        };
        let Some(class) = call.new_receiver(py, builtin_classes(py).bytearray) else {
            return MoltObject::none().bits();
        };
        pointer_bits(unsafe { crate::object::builders::alloc_native_bytearray(py, class) })
    })
}

pub(crate) extern "C" fn tuple_new(__context: u64, args: u64, kwargs: u64) -> u64 {
    let __attached_py = unsafe { crate::PyToken::from_attached_context(__context) };

    crate::with_attached_entry_nopanic!(__attached_py, py, {
        let Some(call) = Arguments::read(py, "constructor", args, kwargs) else {
            return MoltObject::none().bits();
        };
        let Some(class) = call.new_receiver(py, builtin_classes(py).tuple) else {
            return MoltObject::none().bits();
        };
        if unsafe { NativePayload::Tuple.admit(py, class) }.is_none() {
            return MoltObject::none().bits();
        }
        let allow_keywords = match unsafe { custom_init(py, class, builtin_classes(py).tuple) } {
            Ok(allowed) => allowed,
            Err(()) => return MoltObject::none().bits(),
        };
        let Some(value) = call.positional_only(py, "tuple", allow_keywords) else {
            return MoltObject::none().bits();
        };
        crate::molt_tuple_new_bound_attached_body(py, class, value)
    })
}

pub(crate) extern "C" fn frozenset_new(__context: u64, args: u64, kwargs: u64) -> u64 {
    let __attached_py = unsafe { crate::PyToken::from_attached_context(__context) };

    crate::with_attached_entry_nopanic!(__attached_py, py, {
        let Some(call) = Arguments::read(py, "constructor", args, kwargs) else {
            return MoltObject::none().bits();
        };
        let Some(class) = call.new_receiver(py, builtin_classes(py).frozenset) else {
            return MoltObject::none().bits();
        };
        if unsafe { NativePayload::Frozenset.admit(py, class) }.is_none() {
            return MoltObject::none().bits();
        }
        let allow_keywords = match unsafe { custom_init(py, class, builtin_classes(py).frozenset) }
        {
            Ok(allowed) => allowed,
            Err(()) => return MoltObject::none().bits(),
        };
        let Some(value) = call.positional_only(py, "frozenset", allow_keywords) else {
            return MoltObject::none().bits();
        };
        let result = if value == missing_bits(py) {
            molt_frozenset_new_attached_body(py, 0)
        } else {
            unsafe { frozenset_from_iter_bits(py, value) }
                .unwrap_or_else(|| MoltObject::none().bits())
        };
        if exception_pending(py) {
            dec_ref_bits(py, result);
            return MoltObject::none().bits();
        }
        if class == builtin_classes(py).frozenset {
            return result;
        }
        let Some(source) = obj_from_bits(result).as_ptr() else {
            return result;
        };
        let ptr = unsafe {
            crate::object::builders::alloc_native_set(
                py,
                class,
                NativePayload::Frozenset,
                Some(source),
            )
        };
        dec_ref_bits(py, result);
        pointer_bits(ptr)
    })
}

pub(crate) extern "C" fn int_new(__context: u64, args: u64, kwargs: u64) -> u64 {
    let __attached_py = unsafe { crate::PyToken::from_attached_context(__context) };

    crate::with_attached_entry_nopanic!(__attached_py, py, {
        let Some(call) = Arguments::read(py, "constructor", args, kwargs) else {
            return MoltObject::none().bits();
        };
        let Some((class, _)) = (unsafe { owner(py, &call, builtin_classes(py).int) }) else {
            return MoltObject::none().bits();
        };
        let Some(bound) = call.named(py, "int", ["", "base"], 0) else {
            return MoltObject::none().bits();
        };
        let [value, base] = *bound;
        if value.is_none() && base.is_some() {
            return raise_exception::<_>(
                py,
                BuiltinExc::TypeError,
                "int() missing string argument",
            );
        }
        molt_int_new_attached_body(
            py,
            class,
            value.unwrap_or_else(|| MoltObject::from_int(0).bits()),
            base.unwrap_or_else(|| missing_bits(py)),
        )
    })
}

pub(crate) extern "C" fn float_new(__context: u64, args: u64, kwargs: u64) -> u64 {
    let __attached_py = unsafe { crate::PyToken::from_attached_context(__context) };

    crate::with_attached_entry_nopanic!(__attached_py, py, {
        let Some(call) = Arguments::read(py, "constructor", args, kwargs) else {
            return MoltObject::none().bits();
        };
        let Some((class, _)) = (unsafe { owner(py, &call, builtin_classes(py).float) }) else {
            return MoltObject::none().bits();
        };
        let allow_keywords = match unsafe { custom_init(py, class, builtin_classes(py).float) } {
            Ok(allowed) => allowed,
            Err(()) => return MoltObject::none().bits(),
        };
        let Some(value) = call.positional_only(py, "float", allow_keywords) else {
            return MoltObject::none().bits();
        };
        molt_float_new_attached_body(
            py,
            class,
            if value == missing_bits(py) {
                MoltObject::from_float(0.0).bits()
            } else {
                value
            },
        )
    })
}

pub(crate) extern "C" fn memoryview_new(__context: u64, args: u64, kwargs: u64) -> u64 {
    let __attached_py = unsafe { crate::PyToken::from_attached_context(__context) };

    crate::with_attached_entry_nopanic!(__attached_py, py, {
        let Some(call) = Arguments::read(py, "constructor", args, kwargs) else {
            return MoltObject::none().bits();
        };
        if unsafe { owner(py, &call, builtin_classes(py).memoryview) }.is_none() {
            return MoltObject::none().bits();
        }
        let Some(bound) = call.named(py, "memoryview", ["object"], 1) else {
            return MoltObject::none().bits();
        };
        let [value] = *bound;
        crate::molt_memoryview_new_attached_body(py, value.expect("required constructor argument"))
    })
}

pub(crate) extern "C" fn complex_new(__context: u64, args: u64, kwargs: u64) -> u64 {
    let __attached_py = unsafe { crate::PyToken::from_attached_context(__context) };

    crate::with_attached_entry_nopanic!(__attached_py, py, {
        let Some(call) = Arguments::read(py, "constructor", args, kwargs) else {
            return MoltObject::none().bits();
        };
        let Some(class) = call.new_receiver(py, builtin_classes(py).complex) else {
            return MoltObject::none().bits();
        };
        if unsafe { NativePayload::Complex.admit(py, class) }.is_none() {
            return MoltObject::none().bits();
        }
        let Some(bound) = call.named(py, "complex", ["real", "imag"], 0) else {
            return MoltObject::none().bits();
        };
        let [real, imag] = *bound;
        let shape = if imag.is_some() {
            crate::object::ops_convert::ComplexArguments::RealImag
        } else if call.values().len() == 1 && call.keyword_pairs().next().is_none() {
            crate::object::ops_convert::ComplexArguments::LonePositional
        } else {
            crate::object::ops_convert::ComplexArguments::Real
        };
        let result = molt_complex_from_obj_attached_body(
            py,
            real.unwrap_or_else(|| MoltObject::from_int(0).bits()),
            imag.unwrap_or_else(|| MoltObject::from_int(0).bits()),
            shape.bits(),
        );
        if exception_pending(py) {
            dec_ref_bits(py, result);
            return MoltObject::none().bits();
        }
        if class == builtin_classes(py).complex {
            return result;
        }
        let Some(source) = complex_ptr_from_bits(result) else {
            dec_ref_bits(py, result);
            return MoltObject::none().bits();
        };
        let parts = unsafe { complex_parts(source) };
        let ptr = unsafe {
            crate::object::native_instance::alloc_unpublished(py, class, NativePayload::Complex, 0)
        };
        if !ptr.is_null() {
            unsafe {
                ptr.cast::<molt_codegen_abi::ComplexParts>().write(parts);
            }
        }
        let ptr = unsafe { crate::object::native_instance::publish(py, ptr, class) };
        dec_ref_bits(py, result);
        pointer_bits(ptr)
    })
}

pub(crate) extern "C" fn str_new(__context: u64, args: u64, kwargs: u64) -> u64 {
    let __attached_py = unsafe { crate::PyToken::from_attached_context(__context) };

    crate::with_attached_entry_nopanic!(__attached_py, py, {
        let Some(call) = Arguments::read(py, "constructor", args, kwargs) else {
            return MoltObject::none().bits();
        };
        let Some(class) = call.new_receiver(py, builtin_classes(py).str) else {
            return MoltObject::none().bits();
        };
        if unsafe { NativePayload::String.admit(py, class) }.is_none() {
            return MoltObject::none().bits();
        }
        let Some(bound) = call.named(py, "str", ["object", "encoding", "errors"], 0) else {
            return MoltObject::none().bits();
        };
        if !codec_arguments(
            py,
            "str",
            &bound,
            CodecArgumentNaming::for_str(py, class, &call),
        ) {
            return MoltObject::none().bits();
        }
        let result = match bound[0] {
            None => pointer_bits(alloc_string(py, b"")),
            Some(value) if bound[1].is_none() && bound[2].is_none() => {
                molt_str_from_obj_attached_body(py, value)
            }
            Some(value) => decode_string(py, value, bound[1], bound[2]),
        };
        native_text_result(py, class, NativePayload::String, result)
    })
}

pub(crate) extern "C" fn bytes_new(__context: u64, args: u64, kwargs: u64) -> u64 {
    let __attached_py = unsafe { crate::PyToken::from_attached_context(__context) };

    crate::with_attached_entry_nopanic!(__attached_py, py, {
        let Some(call) = Arguments::read(py, "constructor", args, kwargs) else {
            return MoltObject::none().bits();
        };
        let Some(class) = call.new_receiver(py, builtin_classes(py).bytes) else {
            return MoltObject::none().bits();
        };
        if unsafe { NativePayload::Bytes.admit(py, class) }.is_none() {
            return MoltObject::none().bits();
        }
        let Some(bound) = call.named(py, "bytes", ["source", "encoding", "errors"], 0) else {
            return MoltObject::none().bits();
        };
        if !codec_arguments(py, "bytes", &bound, CodecArgumentNaming::Clinic) {
            return MoltObject::none().bits();
        }
        let result = bytes_value(py, *bound);
        native_text_result(py, class, NativePayload::Bytes, result)
    })
}

fn bytes_value(py: &PyToken<'_>, bound: [Option<u64>; 3]) -> u64 {
    match bound {
        [None, None, None] => pointer_bits(alloc_bytes(py, &[])),
        [Some(value), None, None] => molt_bytes_from_obj_attached_body(py, value),
        [Some(value), Some(encoding), errors] => molt_bytes_from_str_attached_body(
            py,
            value,
            encoding,
            errors.unwrap_or_else(|| missing_bits(py)),
        ),
        [source, encoding, _] => {
            let message = if encoding.is_some() {
                "encoding without a string argument"
            } else if source.is_some_and(|source| {
                obj_from_bits(source)
                    .as_ptr()
                    .is_some_and(|ptr| unsafe { object_type_id(ptr) == TYPE_ID_STRING })
            }) {
                "string argument without an encoding"
            } else {
                "errors without a string argument"
            };
            raise_exception::<_>(py, BuiltinExc::TypeError, message)
        }
    }
}

fn native_text_result(py: &PyToken<'_>, class: u64, kind: NativePayload, result: u64) -> u64 {
    if exception_pending(py) {
        dec_ref_bits(py, result);
        return MoltObject::none().bits();
    }
    if Some(class) == kind.owner(py) {
        return result;
    }
    let Some(source) = obj_from_bits(result).as_ptr() else {
        return result;
    };
    let out = unsafe {
        let bytes = if kind == NativePayload::String {
            std::slice::from_raw_parts(string_bytes(source), string_len(source))
        } else {
            bytes_like_slice_raw(source).unwrap()
        };
        crate::object::builders::alloc_native_inline_bytes(py, class, kind, bytes)
    };
    dec_ref_bits(py, result);
    pointer_bits(out)
}

fn decode_string(py: &PyToken<'_>, value: u64, encoding: Option<u64>, errors: Option<u64>) -> u64 {
    use crate::object::buffer_exports::ScopedBuffer;
    // CPython's PyUnicode_FromEncodedObject refuses str before it requests a
    // buffer. Unlike other buffer consumers, it then replaces any failed
    // request, a pending exporter error included, with its own TypeError.
    if obj_from_bits(value)
        .as_ptr()
        .is_some_and(|ptr| unsafe { object_type_id(ptr) == TYPE_ID_STRING })
    {
        return raise_exception::<_>(py, BuiltinExc::TypeError, "decoding str is not supported");
    }
    let buffer = match ScopedBuffer::simple(py, value) {
        Ok(buffer) => buffer,
        Err(_) => {
            if exception_pending(py) {
                crate::builtins::exceptions::clear_exception(py);
            }
            let message = format!(
                "decoding to str: need a bytes-like object, {} found",
                object_type_name(py, TypeNameForm::TpName80, value)
            );
            return raise_exception::<_>(py, BuiltinExc::TypeError, &message);
        }
    };
    // The decoder applies its own defaults only to an absent argument.
    let missing = missing_bits(py);
    crate::object::ops_bytes::decode_held(
        py,
        value,
        &buffer,
        encoding.unwrap_or(missing),
        errors.unwrap_or(missing),
    )
}

pub(crate) extern "C" fn list_init(__context: u64, args: u64, kwargs: u64) -> u64 {
    let __attached_py = unsafe { crate::PyToken::from_attached_context(__context) };

    crate::with_attached_entry_nopanic!(__attached_py, py, {
        let Some(call) = Arguments::read(py, "constructor", args, kwargs) else {
            return MoltObject::none().bits();
        };
        let Some(receiver) = call.receiver(py) else {
            return MoltObject::none().bits();
        };
        if crate::object::list_storage::ListStorage::admit(py, receiver, crate::NameId::DunderInit)
            .is_none()
        {
            return MoltObject::none().bits();
        }
        let Some(value) = call.positional_only(py, "list", false) else {
            return MoltObject::none().bits();
        };
        molt_list_init_method_attached_body(py, receiver, value)
    })
}

pub(crate) extern "C" fn dict_init(__context: u64, args: u64, kwargs: u64) -> u64 {
    let __attached_py = unsafe { crate::PyToken::from_attached_context(__context) };

    crate::with_attached_entry_nopanic!(__attached_py, py, {
        let Some(call) = Arguments::read(py, "constructor", args, kwargs) else {
            return MoltObject::none().bits();
        };
        let Some(receiver) = call.receiver(py) else {
            return MoltObject::none().bits();
        };
        let storage = match crate::object::ops::dict_backing_bits(py, receiver) {
            Ok(storage) => storage,
            Err(()) => return MoltObject::none().bits(),
        };
        let Some(storage) = storage else {
            return raise_exception::<_>(
                py,
                BuiltinExc::TypeError,
                "descriptor '__init__' requires a 'dict' object",
            );
        };
        let Some(source) = call.positional_only(py, "dict", true) else {
            return MoltObject::none().bits();
        };
        inc_ref_bits(py, storage);
        let _storage = PtrDropGuard::new(py, obj_from_bits(storage).as_ptr().unwrap());
        if source != missing_bits(py)
            && !unsafe { dict_update_apply(py, crate::DictUpdateTarget::Storage(storage), source) }
        {
            return MoltObject::none().bits();
        }
        for (key, value) in call.keyword_pairs() {
            if !unsafe { dict_update_set_in_place(py, storage, key, value) } {
                return MoltObject::none().bits();
            }
        }
        MoltObject::none().bits()
    })
}

pub(crate) extern "C" fn set_init(__context: u64, args: u64, kwargs: u64) -> u64 {
    let __attached_py = unsafe { crate::PyToken::from_attached_context(__context) };

    crate::with_attached_entry_nopanic!(__attached_py, py, {
        let Some(call) = Arguments::read(py, "constructor", args, kwargs) else {
            return MoltObject::none().bits();
        };
        let Some(receiver) = call.receiver(py) else {
            return MoltObject::none().bits();
        };
        if !obj_from_bits(receiver)
            .as_ptr()
            .is_some_and(|ptr| unsafe { object_type_id(ptr) == TYPE_ID_SET })
        {
            return raise_exception::<_>(
                py,
                BuiltinExc::TypeError,
                "descriptor '__init__' requires a 'set' object",
            );
        }
        let Some(value) = call.positional_only(py, "set", false) else {
            return MoltObject::none().bits();
        };
        molt_set_clear_attached_body(py, receiver);
        if !exception_pending(py) && value != missing_bits(py) {
            molt_set_update_attached_body(py, receiver, value);
        }
        MoltObject::none().bits()
    })
}

pub(crate) extern "C" fn bytearray_init(__context: u64, args: u64, kwargs: u64) -> u64 {
    let __attached_py = unsafe { crate::PyToken::from_attached_context(__context) };

    crate::with_attached_entry_nopanic!(__attached_py, py, {
        let Some(call) = Arguments::read(py, "constructor", args, kwargs) else {
            return MoltObject::none().bits();
        };
        let Some(receiver) = call.receiver(py) else {
            return MoltObject::none().bits();
        };
        let Some(bound) = call.named(py, "bytearray", ["source", "encoding", "errors"], 0) else {
            return MoltObject::none().bits();
        };
        if !codec_arguments(py, "bytearray", &bound, CodecArgumentNaming::Clinic) {
            return MoltObject::none().bits();
        }
        crate::object::ops_bytes::bytearray_init_from_arguments(py, receiver, *bound)
    })
}
