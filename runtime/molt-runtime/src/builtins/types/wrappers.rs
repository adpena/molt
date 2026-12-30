//! Construction and descriptor protocol for native-prefix wrapper objects.
//!
//! Compiler intrinsics, ordinary type calls, explicit dunder calls and accessor
//! cloning share this authority. Physical storage comes from `WrapperKind`;
//! subclasses keep ordinary Python method lookup and construction semantics.

use super::*;
use crate::TypeNameForm;
use crate::builtins::attr::clear_attribute_error_if_pending;
use crate::builtins::native_arguments::{NamedBinding, NativeArguments, NativeKeywords};
use crate::builtins::type_names::object_type_name;
use crate::object::layout::{
    WrapperKind, classmethod_func_bits, classmethod_replace_func_bits, property_doc_bits,
    property_getter_doc, property_name_bits, property_replace_del_bits, property_replace_doc_bits,
    property_replace_get_bits, property_replace_name_bits, property_replace_set_bits,
    property_set_getter_doc, staticmethod_func_bits, staticmethod_replace_func_bits,
};
use crate::{BuiltinExc, NameId, RuntimeName};

impl WrapperKind {
    fn name(self) -> &'static str {
        match self {
            Self::Classmethod => "classmethod",
            Self::Staticmethod => "staticmethod",
            Self::Property => "property",
        }
    }

    fn class(self, py: &PyToken<'_>) -> u64 {
        let classes = builtin_classes(py);
        match self {
            Self::Classmethod => classes.classmethod,
            Self::Staticmethod => classes.staticmethod,
            Self::Property => classes.property,
        }
    }

    pub(crate) fn exact_class(py: &PyToken<'_>, class: u64) -> Option<Self> {
        let classes = builtin_classes(py);
        if class == classes.classmethod {
            Some(Self::Classmethod)
        } else if class == classes.staticmethod {
            Some(Self::Staticmethod)
        } else if class == classes.property {
            Some(Self::Property)
        } else {
            None
        }
    }
}

/// Reinitialization and metadata callbacks may release the original owner of
/// any operand. Pin the fixed-size input set without allocating a scratch Vec.
struct WrapperInputs<'a, 'py, const N: usize> {
    py: &'a PyToken<'py>,
    bits: [u64; N],
}

impl<'a, 'py, const N: usize> WrapperInputs<'a, 'py, N> {
    fn new(py: &'a PyToken<'py>, bits: [u64; N]) -> Self {
        for value in bits {
            inc_ref_bits(py, value);
        }
        Self { py, bits }
    }
}

impl<const N: usize> Drop for WrapperInputs<'_, '_, N> {
    fn drop(&mut self) {
        for value in self.bits {
            dec_ref_bits(self.py, value);
        }
    }
}

/// The count error of a slot wrapper (Objects/typeobject.c). A slot of no or
/// one argument checks it with `check_num_args`, which names nothing. The
/// others use `PyArg_UnpackTuple`, which names the method from 3.14 on.
pub(crate) fn slot_wrapper_count_error(
    py: &PyToken<'_>,
    method: &str,
    minimum: usize,
    maximum: usize,
    given: usize,
) -> String {
    if maximum <= 1 {
        let plural = if maximum == 1 { "" } else { "s" };
        return format!("expected {maximum} argument{plural}, got {given}");
    }
    let named = crate::object::ops_sys::runtime_target_at_least(py, 3, 14);
    molt_obj_model::argument_diagnostics::ArgumentDiagnostics {
        function: Some(if named { method } else { "" }),
    }
    .positional_range(minimum, maximum, given)
}

fn wrapper_receiver(
    py: &PyToken<'_>,
    kind: WrapperKind,
    bits: u64,
    method: &str,
) -> Option<*mut u8> {
    let ptr = obj_from_bits(bits).as_ptr();
    if let Some(ptr) = ptr
        && unsafe { object_type_id(ptr) } == kind.type_id()
    {
        return Some(ptr);
    }
    let message = format!(
        "descriptor '{}' requires a '{}' object but received a '{}'",
        method,
        kind.name(),
        object_type_name(py, TypeNameForm::TpName100, bits),
    );
    raise_exception::<Option<*mut u8>>(py, BuiltinExc::TypeError, &message)
}

fn property_arguments<'guard>(
    py: &'guard PyToken<'guard>,
    args: &[u64],
    keywords: NativeKeywords<'_>,
) -> Option<NamedBinding<'guard, [Option<u64>; 4]>> {
    crate::builtins::native_arguments::bind_named(
        py,
        "property",
        args,
        keywords,
        ["fget", "fset", "fdel", "doc"],
        0,
    )
}

fn property_initialize(py: &PyToken<'_>, self_bits: u64, values: [u64; 4]) -> u64 {
    let [get, set, delete, doc] = values;
    let _inputs = WrapperInputs::new(py, [self_bits, get, set, delete, doc]);
    let ptr = obj_from_bits(self_bits)
        .as_ptr()
        .expect("validated property receiver");
    unsafe {
        // Publish in CPython order: displaced edges can finalize and re-enter.
        // Later assignments observe, rather than roll back, those callbacks.
        if !property_replace_get_bits(py, ptr, get)
            || !property_replace_set_bits(py, ptr, set)
            || !property_replace_del_bits(py, ptr, delete)
            || !property_replace_doc_bits(py, ptr, MoltObject::none().bits())
            || !property_replace_name_bits(py, ptr, missing_bits(py))
        {
            return wrapper_storage_failure(py);
        }
        property_set_getter_doc(ptr, false);
        let effective_doc = if !obj_from_bits(doc).is_none() {
            inc_ref_bits(py, doc);
            doc
        } else if !obj_from_bits(get).is_none() {
            let Some(name) = crate::NameId::DunderDoc.owned_bits(py) else {
                return MoltObject::none().bits();
            };
            let value =
                molt_getattr_builtin_attached_body(py, get, name, MoltObject::none().bits());
            dec_ref_bits(py, name);
            if exception_pending(py) {
                dec_ref_bits(py, value);
                return MoltObject::none().bits();
            }
            if !obj_from_bits(value).is_none() {
                property_set_getter_doc(ptr, true);
            }
            value
        } else {
            MoltObject::none().bits()
        };
        let exact = type_of_bits(py, self_bits) == builtin_classes(py).property;
        if exact {
            let replaced = property_replace_doc_bits(py, ptr, effective_doc);
            dec_ref_bits(py, effective_doc);
            if !replaced {
                return wrapper_storage_failure(py);
            }
        } else {
            let Some(name) = crate::NameId::DunderDoc.owned_bits(py) else {
                dec_ref_bits(py, effective_doc);
                return MoltObject::none().bits();
            };
            let result =
                crate::molt_set_attr_name_attached_body(py, self_bits, name, effective_doc);
            dec_ref_bits(py, name);
            dec_ref_bits(py, effective_doc);
            dec_ref_bits(py, result);
            // Consult live getter_doc after __setattr__, which may reinitialize.
            if exception_pending(py) && !property_getter_doc(ptr) {
                clear_attribute_error_if_pending(py);
            }
        }
    }
    MoltObject::none().bits()
}

fn wrapper_initialize(
    py: &PyToken<'_>,
    kind: WrapperKind,
    self_bits: u64,
    args: &[u64],
    keywords: NativeKeywords<'_>,
) -> u64 {
    let Some(ptr) = wrapper_receiver(py, kind, self_bits, NameId::DunderInit.as_str()) else {
        return MoltObject::none().bits();
    };
    if kind == WrapperKind::Property {
        let Some(values) = property_arguments(py, args, keywords) else {
            return MoltObject::none().bits();
        };
        return property_initialize(
            py,
            self_bits,
            (*values).map(|value| value.unwrap_or_else(|| MoltObject::none().bits())),
        );
    }
    if !keywords.is_empty() {
        return raise_exception::<_>(
            py,
            BuiltinExc::TypeError,
            &format!("{}() takes no keyword arguments", kind.name()),
        );
    }
    if args.len() != 1 {
        return raise_exception::<_>(
            py,
            BuiltinExc::TypeError,
            &molt_obj_model::argument_diagnostics::ArgumentDiagnostics {
                function: Some(kind.name()),
            }
            .positional_range(1, 1, args.len()),
        );
    }
    let target = args[0];
    let _inputs = WrapperInputs::new(py, [self_bits, target]);
    let replaced = unsafe {
        match kind {
            WrapperKind::Staticmethod => staticmethod_replace_func_bits(py, ptr, target),
            WrapperKind::Classmethod => classmethod_replace_func_bits(py, ptr, target),
            WrapperKind::Property => unreachable!(),
        }
    };
    if !replaced {
        return wrapper_storage_failure(py);
    }
    if !unsafe { crate::builtins::attributes::wrapper_copy_metadata(py, self_bits, target) } {
        return MoltObject::none().bits();
    }
    MoltObject::none().bits()
}

fn wrapper_storage_failure(py: &PyToken<'_>) -> u64 {
    if !exception_pending(py) {
        return raise_exception::<_>(
            py,
            BuiltinExc::SystemError,
            "invalid native wrapper storage or raw-zero reference",
        );
    }
    MoltObject::none().bits()
}

/// Fast exact-type construction is only a transport optimization. The exposed
/// initializer and compiler intrinsic use exactly the same semantic operation.
pub(crate) fn wrapper_construct(
    py: &PyToken<'_>,
    kind: WrapperKind,
    args: &[u64],
    keywords: NativeKeywords<'_>,
) -> u64 {
    let class = obj_from_bits(kind.class(py))
        .as_ptr()
        .expect("wrapper class");
    let instance = unsafe { alloc_instance_for_class(py, class) };
    if exception_pending(py) || obj_from_bits(instance).as_ptr().is_none() {
        return instance;
    }
    let result = wrapper_initialize(py, kind, instance, args, keywords);
    dec_ref_bits(py, result);
    if exception_pending(py) {
        dec_ref_bits(py, instance);
        MoltObject::none().bits()
    } else {
        instance
    }
}

pub(crate) fn try_construct_exact_wrapper(
    py: &PyToken<'_>,
    class: u64,
    args: &[u64],
    names: &[u64],
    mapping: u64,
) -> Option<u64> {
    let kind = WrapperKind::exact_class(py, class)?;
    // type.__call__ lends its original mapping to tp_init. The caller owns
    // both the mapping and any inspected names through callback completion.
    Some(wrapper_construct(
        py,
        kind,
        args,
        NativeKeywords::mapping(mapping, names),
    ))
}

/// Special-method fast paths are admitted by the resolved method, not merely
/// the physical heap kind. A subclass override always returns to normal dispatch.
pub(crate) unsafe fn wrapper_uses_default_method(
    py: &PyToken<'_>,
    ptr: *mut u8,
    name: NameId,
    symbol: u64,
) -> Result<bool, ()> {
    unsafe {
        let Some(kind) = WrapperKind::from_type_id(object_type_id(ptr)) else {
            return Ok(false);
        };
        let class = type_of_bits(py, MoltObject::from_ptr(ptr).bits());
        if class == kind.class(py) {
            return Ok(true);
        }
        let Some(class_ptr) = obj_from_bits(class).as_ptr() else {
            return Ok(false);
        };
        let name = name.bits(py);
        if name == 0 {
            return Err(());
        }
        let raw = crate::builtins::attr::class_attr_lookup_raw_mro(py, class_ptr, name);
        Ok(crate::call::type_policy::callable_matches_runtime_symbol(
            raw?, symbol,
        ))
    }
}

/// Builtin __get__ only. Callers must resolve subclass overrides before using
/// this physical-prefix implementation. An absent instance differs from tagged
/// None for general descriptors, but property itself treats either as class access.
pub(crate) unsafe fn wrapper_get(
    py: &PyToken<'_>,
    wrapper: u64,
    instance: Option<u64>,
    owner: Option<u64>,
) -> Result<u64, ()> {
    unsafe {
        let ptr = obj_from_bits(wrapper)
            .as_ptr()
            .expect("validated wrapper receiver");
        let kind = WrapperKind::from_type_id(object_type_id(ptr)).expect("wrapper prefix");
        let owner = owner.unwrap_or_else(|| {
            type_of_bits(py, instance.unwrap_or_else(|| MoltObject::none().bits()))
        });
        let _inputs = WrapperInputs::new(
            py,
            [
                wrapper,
                instance.unwrap_or_else(|| MoltObject::none().bits()),
                owner,
            ],
        );
        match kind {
            WrapperKind::Property => {
                if instance.is_none_or(|value| obj_from_bits(value).is_none()) {
                    inc_ref_bits(py, wrapper);
                    return Ok(wrapper);
                }
                let getter = property_get_bits(ptr);
                if obj_from_bits(getter).is_none() {
                    property_missing_accessor(py, ptr, instance.unwrap(), "getter");
                    return Err(());
                }
                let _getter = WrapperInputs::new(py, [getter]);
                let value = call_callable1(py, getter, instance.unwrap());
                if exception_pending(py) {
                    dec_ref_bits(py, value);
                    Err(())
                } else {
                    Ok(value)
                }
            }
            WrapperKind::Classmethod | WrapperKind::Staticmethod => {
                let target = match kind {
                    WrapperKind::Classmethod => classmethod_func_bits(ptr),
                    _ => staticmethod_func_bits(ptr),
                };
                if crate::builtins::methods::is_missing_bits(py, target) {
                    raise_exception::<()>(
                        py,
                        BuiltinExc::RuntimeError,
                        &format!("uninitialized {} object", kind.name()),
                    );
                    return Err(());
                }
                if kind == WrapperKind::Staticmethod {
                    inc_ref_bits(py, target);
                    return Ok(target);
                }
                let _target = WrapperInputs::new(py, [target]);
                if !crate::object::ops_sys::runtime_target_at_least(py, 3, 13)
                    && crate::builtins::attr::has_special_method(
                        py,
                        target,
                        crate::NameId::DunderGet,
                    )?
                {
                    return crate::builtins::attr::descriptor_bind(
                        py,
                        target,
                        Some(owner),
                        Some(owner),
                    )?
                    .ok_or(());
                }
                let bound =
                    crate::builtins::functions::explicit_bound_method_new(py, target, owner);
                if obj_from_bits(bound).is_none() {
                    Err(())
                } else {
                    Ok(bound)
                }
            }
        }
    }
}

unsafe fn property_missing_accessor(
    py: &PyToken<'_>,
    ptr: *mut u8,
    instance: u64,
    accessor: &str,
) -> u64 {
    unsafe {
        let name = match crate::builtins::attributes::property_name_value(py, ptr) {
            Ok(name) => name,
            Err(()) => return MoltObject::none().bits(),
        };
        if exception_pending(py) {
            if let Some(name) = name {
                dec_ref_bits(py, name);
            }
            return MoltObject::none().bits();
        }
        let class = type_of_bits(py, instance);
        let class_ptr = obj_from_bits(class).as_ptr().expect("instance type");
        let _class = WrapperInputs::new(py, [class]);
        let Ok(qualname) = crate::object::native_base::qualname(py, class_ptr) else {
            if let Some(name) = name {
                dec_ref_bits(py, name);
            }
            return MoltObject::none().bits();
        };
        let qualname_repr = molt_repr_from_obj_attached_body(py, qualname);
        dec_ref_bits(py, qualname);
        let qualname_text = string_obj_to_owned(obj_from_bits(qualname_repr));
        dec_ref_bits(py, qualname_repr);
        if exception_pending(py) {
            if let Some(name) = name {
                dec_ref_bits(py, name);
            }
            return MoltObject::none().bits();
        }
        let name_text = if let Some(name) = name {
            let repr = molt_repr_from_obj_attached_body(py, name);
            dec_ref_bits(py, name);
            let text = string_obj_to_owned(obj_from_bits(repr));
            dec_ref_bits(py, repr);
            text
        } else {
            None
        };
        if exception_pending(py) {
            return MoltObject::none().bits();
        }
        let message = match (name_text, qualname_text) {
            (Some(name), Some(class)) => {
                format!("property {name} of {class} object has no {accessor}")
            }
            (_, Some(class)) => format!("property of {class} object has no {accessor}"),
            _ => format!("property has no {accessor}"),
        };
        raise_exception::<_>(py, BuiltinExc::AttributeError, &message)
    }
}

pub(crate) unsafe fn property_mutate(
    py: &PyToken<'_>,
    wrapper: u64,
    instance: u64,
    value: Option<u64>,
) -> Result<(), ()> {
    unsafe {
        let ptr = obj_from_bits(wrapper)
            .as_ptr()
            .expect("validated property receiver");
        let _inputs = WrapperInputs::new(
            py,
            [
                wrapper,
                instance,
                value.unwrap_or_else(|| MoltObject::none().bits()),
            ],
        );
        let accessor = if value.is_some() {
            property_set_bits(ptr)
        } else {
            property_del_bits(ptr)
        };
        if obj_from_bits(accessor).is_none() {
            property_missing_accessor(
                py,
                ptr,
                instance,
                if value.is_some() { "setter" } else { "deleter" },
            );
            return Err(());
        }
        let _accessor = WrapperInputs::new(py, [accessor]);
        let result = match value {
            Some(value) => call_callable2(py, accessor, instance, value),
            None => call_callable1(py, accessor, instance),
        };
        let failed = exception_pending(py);
        dec_ref_bits(py, result);
        if failed { Err(()) } else { Ok(()) }
    }
}

#[derive(Clone, Copy)]
enum PropertyAccessor {
    Getter,
    Setter,
    Deleter,
}

fn property_copy(
    py: &PyToken<'_>,
    wrapper: u64,
    replacement: u64,
    accessor: PropertyAccessor,
) -> u64 {
    let name = match accessor {
        PropertyAccessor::Getter => NameId::Getter,
        PropertyAccessor::Setter => NameId::Setter,
        PropertyAccessor::Deleter => NameId::Deleter,
    };
    let Some(ptr) = wrapper_receiver(py, WrapperKind::Property, wrapper, name.as_str()) else {
        return MoltObject::none().bits();
    };
    unsafe {
        let mut getter = property_get_bits(ptr);
        let mut setter = property_set_bits(ptr);
        let mut deleter = property_del_bits(ptr);
        if !obj_from_bits(replacement).is_none() {
            match accessor {
                PropertyAccessor::Getter => getter = replacement,
                PropertyAccessor::Setter => setter = replacement,
                PropertyAccessor::Deleter => deleter = replacement,
            }
        }
        let doc = if property_getter_doc(ptr) && !obj_from_bits(getter).is_none() {
            MoltObject::none().bits()
        } else {
            property_doc_bits(ptr)
        };
        let class = type_of_bits(py, wrapper);
        let _inputs = WrapperInputs::new(py, [wrapper, class, getter, setter, deleter, doc]);
        let result = call_with_kwargs(
            py,
            class,
            &[getter, setter, deleter, doc],
            MoltObject::none().bits(),
        );
        if !exception_pending(py)
            && let Some(new_ptr) = obj_from_bits(result).as_ptr()
            && object_type_id(new_ptr) == WrapperKind::Property.type_id()
        {
            // The constructor may reinitialize the source. Copy its current
            // name only after that callback, just as CPython property_copy does.
            if !property_replace_name_bits(py, new_ptr, property_name_bits(ptr)) {
                dec_ref_bits(py, result);
                return wrapper_storage_failure(py);
            }
        }
        result
    }
}

#[derive(Clone, Copy)]
enum WrapperOperation {
    New,
    Init,
    Get,
    Call,
    Set,
    Delete,
    SetName,
}

fn wrapper_method(
    py: &PyToken<'_>,
    kind: WrapperKind,
    operation: WrapperOperation,
    args_bits: u64,
    kwargs_bits: u64,
) -> u64 {
    let method = match operation {
        WrapperOperation::New => NameId::DunderNew,
        WrapperOperation::Init => NameId::DunderInit,
        WrapperOperation::Get => NameId::DunderGet,
        WrapperOperation::Call => NameId::DunderCall,
        WrapperOperation::Set => NameId::DunderSet,
        WrapperOperation::Delete => NameId::DunderDelete,
        WrapperOperation::SetName => NameId::DunderSetName,
    }
    .as_str();
    let Some(call) = NativeArguments::read(py, method, args_bits, kwargs_bits) else {
        return MoltObject::none().bits();
    };
    let args = &call.positional;
    let keywords = call.keyword_view();
    if matches!(operation, WrapperOperation::New) {
        let Some((_, class)) =
            crate::builtins::type_ops::native_subtype(py, kind.class(py), args.first().copied())
        else {
            return MoltObject::none().bits();
        };
        let instance = unsafe { alloc_instance_for_class(py, class) };
        if exception_pending(py)
            || kind == WrapperKind::Property
            || !crate::object::ops_sys::runtime_target_at_least(py, 3, 15)
        {
            return instance;
        }
        // CPython 3.15 sm_new and cm_new: after tp_new admits the type, the
        // constructor rejects keywords, unpacks exactly one callable and
        // initializes the wrapper as __init__ does, so a subclass that
        // overrides __init__ still wraps its callable.
        let initialized = wrapper_initialize(py, kind, instance, &args[1..], keywords);
        dec_ref_bits(py, initialized);
        if exception_pending(py) {
            dec_ref_bits(py, instance);
            return MoltObject::none().bits();
        }
        return instance;
    }
    let Some((&receiver, args)) = args.split_first() else {
        return raise_exception::<_>(
            py,
            BuiltinExc::TypeError,
            &format!(
                "descriptor '{method}' of '{}' object needs an argument",
                kind.name()
            ),
        );
    };
    let Some(ptr) = wrapper_receiver(py, kind, receiver, method) else {
        return MoltObject::none().bits();
    };
    if matches!(operation, WrapperOperation::Init) {
        return wrapper_initialize(py, kind, receiver, args, keywords);
    }
    if matches!(operation, WrapperOperation::Call) {
        let _receiver = WrapperInputs::new(py, [receiver]);
        let target = unsafe { staticmethod_func_bits(ptr) };
        if crate::builtins::methods::is_missing_bits(py, target) {
            // CPython 3.12 dereferences NULL here. Molt's verified domain
            // excludes that crash; never call the missing sentinel as code.
            return raise_exception::<_>(
                py,
                BuiltinExc::RuntimeError,
                "uninitialized staticmethod object",
            );
        }
        let _target = WrapperInputs::new(py, [target]);
        return call_with_kwargs(py, target, args, kwargs_bits);
    }
    if !keywords.is_empty() {
        let prefix = if matches!(operation, WrapperOperation::SetName) {
            ""
        } else {
            "wrapper "
        };
        return raise_exception::<_>(
            py,
            BuiltinExc::TypeError,
            &format!("{prefix}{method}() takes no keyword arguments"),
        );
    }
    let (min, max) = match operation {
        WrapperOperation::Get => (1, 2),
        WrapperOperation::Set | WrapperOperation::SetName => (2, 2),
        WrapperOperation::Delete => (1, 1),
        _ => unreachable!(),
    };
    if args.len() < min || args.len() > max {
        let message = if matches!(operation, WrapperOperation::SetName) {
            format!(
                "__set_name__() takes 2 positional arguments but {} were given",
                args.len()
            )
        } else {
            slot_wrapper_count_error(py, method, min, max, args.len())
        };
        return raise_exception::<_>(py, BuiltinExc::TypeError, &message);
    }
    unsafe {
        match operation {
            WrapperOperation::Get => {
                let instance = (!obj_from_bits(args[0]).is_none()).then_some(args[0]);
                let owner = args
                    .get(1)
                    .copied()
                    .filter(|value| !obj_from_bits(*value).is_none());
                if instance.is_none() && owner.is_none() {
                    return raise_exception::<_>(
                        py,
                        BuiltinExc::TypeError,
                        "__get__(None, None) is invalid",
                    );
                }
                wrapper_get(py, receiver, instance, owner)
                    .unwrap_or_else(|()| MoltObject::none().bits())
            }
            WrapperOperation::Set => {
                let _ = property_mutate(py, receiver, args[0], Some(args[1]));
                MoltObject::none().bits()
            }
            WrapperOperation::Delete => {
                let _ = property_mutate(py, receiver, args[0], None);
                MoltObject::none().bits()
            }
            WrapperOperation::SetName => {
                let _inputs = WrapperInputs::new(py, [receiver, args[1]]);
                if !property_replace_name_bits(py, ptr, args[1]) {
                    return wrapper_storage_failure(py);
                }
                MoltObject::none().bits()
            }
            _ => unreachable!(),
        }
    }
}

pub(crate) fn molt_staticmethod_new_attached_body(_py: &crate::PyToken<'_>, target: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        wrapper_construct(
            py,
            WrapperKind::Staticmethod,
            &[target],
            NativeKeywords::empty(),
        )
    })
}

pub(crate) fn molt_classmethod_new_attached_body(_py: &crate::PyToken<'_>, target: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        wrapper_construct(
            py,
            WrapperKind::Classmethod,
            &[target],
            NativeKeywords::empty(),
        )
    })
}

pub(crate) fn molt_property_new_attached_body(
    _py: &crate::PyToken<'_>,
    get: u64,
    set: u64,
    delete: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        wrapper_construct(
            py,
            WrapperKind::Property,
            &[get, set, delete],
            NativeKeywords::empty(),
        )
    })
}

pub(crate) fn molt_property_getter_attached_body(
    _py: &crate::PyToken<'_>,
    wrapper: u64,
    get: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        property_copy(py, wrapper, get, PropertyAccessor::Getter)
    })
}

pub(crate) fn molt_property_setter_attached_body(
    _py: &crate::PyToken<'_>,
    wrapper: u64,
    set: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        property_copy(py, wrapper, set, PropertyAccessor::Setter)
    })
}

pub(crate) fn molt_property_deleter_attached_body(
    _py: &crate::PyToken<'_>,
    wrapper: u64,
    delete: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        property_copy(py, wrapper, delete, PropertyAccessor::Deleter)
    })
}

pub(crate) fn molt_staticmethod_type_new_attached_body(
    _py: &crate::PyToken<'_>,
    args: u64,
    kwargs: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        wrapper_method(
            py,
            WrapperKind::Staticmethod,
            WrapperOperation::New,
            args,
            kwargs,
        )
    })
}

pub(crate) fn molt_staticmethod_init_attached_body(
    _py: &crate::PyToken<'_>,
    args: u64,
    kwargs: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        wrapper_method(
            py,
            WrapperKind::Staticmethod,
            WrapperOperation::Init,
            args,
            kwargs,
        )
    })
}

pub(crate) fn molt_staticmethod_get_attached_body(
    _py: &crate::PyToken<'_>,
    args: u64,
    kwargs: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        wrapper_method(
            py,
            WrapperKind::Staticmethod,
            WrapperOperation::Get,
            args,
            kwargs,
        )
    })
}

pub(crate) fn molt_staticmethod_call_attached_body(
    _py: &crate::PyToken<'_>,
    args: u64,
    kwargs: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        wrapper_method(
            py,
            WrapperKind::Staticmethod,
            WrapperOperation::Call,
            args,
            kwargs,
        )
    })
}

pub(crate) fn molt_classmethod_type_new_attached_body(
    _py: &crate::PyToken<'_>,
    args: u64,
    kwargs: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        wrapper_method(
            py,
            WrapperKind::Classmethod,
            WrapperOperation::New,
            args,
            kwargs,
        )
    })
}

pub(crate) fn molt_classmethod_init_attached_body(
    _py: &crate::PyToken<'_>,
    args: u64,
    kwargs: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        wrapper_method(
            py,
            WrapperKind::Classmethod,
            WrapperOperation::Init,
            args,
            kwargs,
        )
    })
}

pub(crate) fn molt_classmethod_get_attached_body(
    _py: &crate::PyToken<'_>,
    args: u64,
    kwargs: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        wrapper_method(
            py,
            WrapperKind::Classmethod,
            WrapperOperation::Get,
            args,
            kwargs,
        )
    })
}

pub(crate) fn molt_property_type_new_attached_body(
    _py: &crate::PyToken<'_>,
    args: u64,
    kwargs: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        wrapper_method(
            py,
            WrapperKind::Property,
            WrapperOperation::New,
            args,
            kwargs,
        )
    })
}

pub(crate) fn molt_property_init_attached_body(
    _py: &crate::PyToken<'_>,
    args: u64,
    kwargs: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        wrapper_method(
            py,
            WrapperKind::Property,
            WrapperOperation::Init,
            args,
            kwargs,
        )
    })
}

pub(crate) fn molt_property_get_attached_body(
    _py: &crate::PyToken<'_>,
    args: u64,
    kwargs: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        wrapper_method(
            py,
            WrapperKind::Property,
            WrapperOperation::Get,
            args,
            kwargs,
        )
    })
}

pub(crate) fn molt_property_set_attached_body(
    _py: &crate::PyToken<'_>,
    args: u64,
    kwargs: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        wrapper_method(
            py,
            WrapperKind::Property,
            WrapperOperation::Set,
            args,
            kwargs,
        )
    })
}

pub(crate) fn molt_property_delete_attached_body(
    _py: &crate::PyToken<'_>,
    args: u64,
    kwargs: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        wrapper_method(
            py,
            WrapperKind::Property,
            WrapperOperation::Delete,
            args,
            kwargs,
        )
    })
}

pub(crate) fn molt_property_set_name_attached_body(
    _py: &crate::PyToken<'_>,
    args: u64,
    kwargs: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        wrapper_method(
            py,
            WrapperKind::Property,
            WrapperOperation::SetName,
            args,
            kwargs,
        )
    })
}

include!("../../attached_exports_generated/builtins/types/wrappers.rs");
