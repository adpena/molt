use super::*;
use crate::TypeNameForm;
use crate::builtins::attr::{
    DescriptorMutation, DescriptorMutationOutcome, class_inferred_field_offset, descriptor_call1,
    descriptor_call2, descriptor_mutate, release_dynamic_attr_name,
};
use crate::builtins::type_names::{class_type_name, object_type_name};
use crate::object::class_layout::is_real_subtype;
use crate::{BuiltinExc, NameId};
use molt_cpython_abi::hooks::AttributeMutation;

#[derive(Clone, Copy)]
pub(crate) struct MutationAttribute<'a> {
    bits: u64,
    known: Option<NameId>,
    text: &'a str,
}

impl<'a> MutationAttribute<'a> {
    pub(crate) fn new(bits: u64, text: &'a str) -> Self {
        Self {
            bits,
            known: NameId::from_bytes(text.as_bytes()),
            text,
        }
    }
}

unsafe fn readonly_descriptor_metadata(
    py: &PyToken<'_>,
    object: *mut u8,
    name: Option<NameId>,
) -> Option<u64> {
    if unsafe { object_type_id(object) } == crate::TYPE_ID_NATIVE_DESCRIPTOR
        && name.and_then(native_descriptor_metadata_field).is_some()
    {
        Some(raise_exception::<u64>(
            py,
            BuiltinExc::AttributeError,
            "readonly attribute",
        ))
    } else {
        None
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum CustomMutationDefaultPolicy {
    InvokeAnyHook,
    ContinueOnObjectDefault,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum CustomMutationDispatch {
    ContinueStorage,
    Handled,
}

/// Capture the action hook once. A counterpart probe may mutate its namespace.
unsafe fn selected_mutation_hook<'a, 'py>(
    py: &'a PyToken<'py>,
    class: *mut u8,
    mutation: DescriptorMutation,
) -> Result<Option<crate::builtins::exceptions::ExceptionValue<'a, 'py>>, ()> {
    unsafe {
        let name = match mutation {
            DescriptorMutation::Set(_) => crate::NameId::DunderSetattr.bits(py),
            DescriptorMutation::Delete => crate::NameId::DunderDelattr.bits(py),
        };
        Ok(class_attr_lookup_raw_mro(py, class, name)?
            .map(|bits| crate::builtins::exceptions::ExceptionValue::pin(py, bits)))
    }
}

unsafe fn invoke_selected_mutation(
    py: &PyToken<'_>,
    hook: crate::builtins::exceptions::ExceptionValue<'_, '_>,
    class: *mut u8,
    object: *mut u8,
    name: u64,
    mutation: DescriptorMutation,
) -> Result<CustomMutationDispatch, ()> {
    unsafe {
        let object_bits = MoltObject::from_ptr(object).bits();
        let result = match mutation {
            DescriptorMutation::Set(value) => {
                descriptor_call2(py, hook.bits(), class, Some(object_bits), name, value)
            }
            DescriptorMutation::Delete => {
                descriptor_call1(py, hook.bits(), class, Some(object_bits), name)
            }
        };
        drop(hook);
        if let Some(result) = result? {
            crate::call::discard_owned_call_result(py, result);
        }
        Ok(CustomMutationDispatch::Handled)
    }
}

unsafe fn dispatch_custom_mutation(
    py: &PyToken<'_>,
    class: *mut u8,
    object: *mut u8,
    name: u64,
    mutation: DescriptorMutation,
    default_policy: CustomMutationDefaultPolicy,
) -> Result<CustomMutationDispatch, ()> {
    unsafe {
        let Some(hook) = selected_mutation_hook(py, class, mutation)? else {
            return Ok(CustomMutationDispatch::ContinueStorage);
        };
        let default = match mutation {
            DescriptorMutation::Set(_) => fn_key!(molt_object_setattr),
            DescriptorMutation::Delete => fn_key!(molt_object_delattr),
        };
        if default_policy == CustomMutationDefaultPolicy::ContinueOnObjectDefault
            && crate::call::type_policy::callable_matches_runtime_symbol(Some(hook.bits()), default)
        {
            return Ok(CustomMutationDispatch::ContinueStorage);
        }
        invoke_selected_mutation(py, hook, class, object, name, mutation)
    }
}

/// A known exact namespace can classify paired defaults without callbacks.
pub(super) unsafe fn pure_mutation_default_access(
    py: &PyToken<'_>,
    class: *mut u8,
) -> Option<AttributeMutation> {
    unsafe {
        let setter = crate::builtins::attr::class_namespace_lookup_mro_pure(
            py,
            class,
            crate::NameId::DunderSetattr.bits(py),
            None,
            crate::builtins::attr::NamespacePreparation::Unresolved,
        )?;
        let deleter = crate::builtins::attr::class_namespace_lookup_mro_pure(
            py,
            class,
            crate::NameId::DunderDelattr.bits(py),
            None,
            crate::builtins::attr::NamespacePreparation::Unresolved,
        )?;
        for (set, delete, access) in [
            (
                fn_key!(molt_object_setattr),
                fn_key!(molt_object_delattr),
                AttributeMutation::Generic,
            ),
            (
                fn_key!(type_setattr),
                fn_key!(type_delattr),
                AttributeMutation::TypeDefault,
            ),
        ] {
            if crate::call::type_policy::callable_matches_runtime_symbol(setter, set)
                && crate::call::type_policy::callable_matches_runtime_symbol(deleter, delete)
            {
                return Some(access);
            }
        }
        None
    }
}

/// Only a selected default needs its counterpart to identify a shared slot.
/// Keep the selected owner pinned; custom hooks never probe the other action.
unsafe fn selected_mutation_default_access(
    py: &PyToken<'_>,
    class: *mut u8,
    mutation: DescriptorMutation,
    selected: u64,
) -> Result<Option<AttributeMutation>, ()> {
    unsafe {
        for (set, delete, access) in [
            (
                fn_key!(molt_object_setattr),
                fn_key!(molt_object_delattr),
                AttributeMutation::Generic,
            ),
            (
                fn_key!(type_setattr),
                fn_key!(type_delattr),
                AttributeMutation::TypeDefault,
            ),
        ] {
            let (action, counterpart, expected) = match mutation {
                DescriptorMutation::Set(_) => (set, DescriptorMutation::Delete, delete),
                DescriptorMutation::Delete => (
                    delete,
                    DescriptorMutation::Set(MoltObject::none().bits()),
                    set,
                ),
            };
            if crate::call::type_policy::callable_matches_runtime_symbol(Some(selected), action) {
                let other = selected_mutation_hook(py, class, counterpart)?;
                return Ok(crate::call::type_policy::callable_matches_runtime_symbol(
                    other.as_ref().map(|value| value.bits()),
                    expected,
                )
                .then_some(access));
            }
        }
        Ok(None)
    }
}

/// Two object defaults install the generic slot even on metaclasses; two type
/// defaults install the type slot. A mixed pair invokes the selected wrapper.
unsafe fn normal_class_mutation_access(
    py: &PyToken<'_>,
    class: *mut u8,
    metaclass: *mut u8,
    name: u64,
    mutation: DescriptorMutation,
) -> Result<Option<AttributeMutation>, ()> {
    unsafe {
        if let Some(access) = pure_mutation_default_access(py, metaclass) {
            return Ok(Some(access));
        }
        let Some(selected) = selected_mutation_hook(py, metaclass, mutation)? else {
            return Ok(Some(AttributeMutation::TypeDefault));
        };
        if let Some(access) =
            selected_mutation_default_access(py, metaclass, mutation, selected.bits())?
        {
            return Ok(Some(access));
        }
        invoke_selected_mutation(py, selected, metaclass, class, name, mutation)?;
        Ok(None)
    }
}

/// Shared runtime epoch and C publication operations. Namespace transactions
/// publish before retirement; metadata descriptors preserve their own CPython
/// callback/retirement order. The ABI transaction is the sole owner of views,
/// descendants and physical slots.
pub(crate) struct TypeMutation<'a, 'gil> {
    py: &'a PyToken<'gil>,
    class: *mut u8,
    native: Option<molt_cpython_abi::bridge::RuntimeTypeMutation>,
}

impl<'a, 'gil> TypeMutation<'a, 'gil> {
    /// Direct name/qualname setters update runtime identity without C cache
    /// invalidation. A surrounding TypeDefault operation publishes separately.
    pub(crate) fn runtime_only(py: &'a PyToken<'gil>, class: *mut u8) -> Self {
        Self {
            py,
            class,
            native: None,
        }
    }

    pub(crate) unsafe fn prepare(py: &'a PyToken<'gil>, class: *mut u8, name: u64) -> Option<Self> {
        match unsafe {
            molt_cpython_abi::bridge::RuntimeTypeMutation::prepare(
                MoltObject::from_ptr(class).bits(),
                name,
            )
        } {
            Ok(native) => Some(Self {
                py,
                class,
                native: Some(native),
            }),
            Err(molt_cpython_abi::ErrorIndicatorSet) => {
                crate::cpython_abi_hooks::propagate_native_failure(
                    py,
                    "class mutation preparation",
                );
                None
            }
        }
    }

    pub(crate) unsafe fn publish(&mut self) -> bool {
        unsafe {
            class_bump_layout_version(self.class);
            self.invalidate_native()
        }
    }

    /// Some CPython-owned descriptors invalidate before storage mutation. They
    /// retain that order while publishing the runtime epoch at their own commit.
    pub(crate) unsafe fn invalidate_native(&mut self) -> bool {
        unsafe {
            let Some(native) = self.native.as_mut() else {
                return true;
            };
            // Declared outside the saved-error scope: restoration runs before
            // this guard on both return and unwind, before caller displaced
            // owners. Prepared declaration/registry pins stay in the transaction.
            let mut retirement = std::mem::DropGuard::new(native, |native| {
                crate::object::foreign::retire_native_reference(|| native.retire_published());
            });
            let mut publish = || {
                if retirement.publish() == 0 {
                    Ok(())
                } else {
                    Err(molt_cpython_abi::ErrorIndicatorSet)
                }
            };
            let status = if molt_cpython_abi::api::errors::raised_error_pending() {
                molt_cpython_abi::api::errors::with_saved_error(publish)
            } else {
                publish()
            };
            drop(retirement);
            if status.is_ok() {
                true
            } else {
                crate::cpython_abi_hooks::propagate_native_failure(
                    self.py,
                    "class mutation publication",
                );
                false
            }
        }
    }
}

impl Drop for TypeMutation<'_, '_> {
    fn drop(&mut self) {
        crate::object::foreign::retire_native_reference(|| drop(self.native.take()));
    }
}

unsafe fn mutate_class_descriptor(
    py: &PyToken<'_>,
    class: *mut u8,
    descriptor: u64,
    name: u64,
    mutation: DescriptorMutation,
    access: AttributeMutation,
) -> Result<bool, ()> {
    unsafe {
        let mut publication = if access == AttributeMutation::TypeDefault {
            Some(TypeMutation::prepare(py, class, name).ok_or(())?)
        } else {
            None
        };
        let applied = apply_descriptor_mutation(
            py,
            descriptor,
            MoltObject::from_ptr(class).bits(),
            mutation,
        )?;
        if applied
            && let Some(publication) = publication.as_mut()
            && !publication.publish()
        {
            return Err(());
        }
        Ok(applied)
    }
}

/// Translate protocol-level mutation outcomes at the attribute boundary, where
/// the owner and attribute name needed by CPython-compatible diagnostics live.
/// `Ok(false)` means the class entry is not a data descriptor and ordinary storage
/// mutation should continue.
#[inline]
unsafe fn apply_descriptor_mutation(
    py: &PyToken<'_>,
    descriptor_bits: u64,
    instance_bits: u64,
    mutation: DescriptorMutation,
) -> Result<bool, ()> {
    match unsafe { descriptor_mutate(py, descriptor_bits, instance_bits, mutation) } {
        DescriptorMutationOutcome::Applied => Ok(true),
        DescriptorMutationOutcome::Error => Err(()),
        DescriptorMutationOutcome::NotDescriptor => Ok(false),
    }
}

/// The write to an object that has no dictionary and no field of its own. A
/// data descriptor of the class can still take it.
unsafe fn write_without_dictionary(
    py: &PyToken<'_>,
    object: u64,
    attribute: MutationAttribute<'_>,
    mutation: DescriptorMutation,
) -> Result<(), ()> {
    unsafe {
        let class = molt_runtime_core::ProtectedRuntimeValue::retain(
            py.core_token(),
            type_of_bits(py, object),
        );
        let class_attribute = match obj_from_bits(class.bits())
            .as_ptr()
            .filter(|class| object_type_id(*class) == TYPE_ID_TYPE)
        {
            Some(class) => class_attr_lookup_raw_mro(py, class, attribute.bits)?,
            None => None,
        };
        if let Some(descriptor) = class_attribute
            && apply_descriptor_mutation(py, descriptor, object, mutation)?
        {
            return Ok(());
        }
        refuse_without_dictionary(py, object, attribute.text, class_attribute.is_some())
    }
}

/// `PyObject_GenericSetAttr` names an attribute of the class read-only, and
/// says that any other name does not exist. A delete has the same two texts.
fn refuse_without_dictionary(
    py: &PyToken<'_>,
    object: u64,
    name: &str,
    class_has_name: bool,
) -> Result<(), ()> {
    let type_name = object_type_name(py, TypeNameForm::TpName100, object);
    if class_has_name {
        let message = format!("'{type_name}' object attribute '{name}' is read-only");
        raise_exception::<()>(py, BuiltinExc::AttributeError, &message);
    } else {
        setattr_no_attr_error_with_obj(py, type_name, name, object);
    }
    Err(())
}

/// Validate and replace a Python function's code through its native getset.
/// Direct descriptor calls and ordinary attribute writes share this transaction:
/// callable ABI, closure shape, and ownership are checked before publication.
pub(crate) unsafe fn replace_function_code(
    py: &PyToken<'_>,
    obj_ptr: *mut u8,
    value: Option<u64>,
) -> Result<(), ()> {
    unsafe {
        let Some(val_bits) = value else {
            raise_exception::<()>(
                py,
                BuiltinExc::TypeError,
                "function __code__ must be a code object",
            );
            return Err(());
        };
        if builtin_classes(py).is_builtin_callable_class(object_class_bits(obj_ptr)) {
            raise_exception::<()>(
                py,
                BuiltinExc::AttributeError,
                &format!(
                    "'{}' object has no attribute '__code__'",
                    object_type_name(
                        py,
                        TypeNameForm::TpName100,
                        MoltObject::from_ptr(obj_ptr).bits()
                    ),
                ),
            );
            return Err(());
        }
        // A function of a pinned module that has not run has no code to replace.
        crate::builtins::types::complete_pinned_function(py, obj_ptr)?;
        let val_obj = obj_from_bits(val_bits);
        let Some(val_ptr) = val_obj.as_ptr() else {
            raise_exception::<()>(
                py,
                BuiltinExc::TypeError,
                "function __code__ must be a code object",
            );
            return Err(());
        };
        if object_type_id(val_ptr) != TYPE_ID_CODE {
            raise_exception::<()>(
                py,
                BuiltinExc::TypeError,
                "function __code__ must be a code object",
            );
            return Err(());
        }
        let Some(code_identity) = crate::object::layout::code_callable_identity(val_ptr) else {
            raise_exception::<()>(
                py,
                BuiltinExc::ValueError,
                "function __code__ must have a published callable identity",
            );
            return Err(());
        };
        if !code_identity.call_abi.is_reconstructible() {
            raise_exception::<()>(
                py,
                BuiltinExc::TypeError,
                "cannot assign opaque runtime-context code to a Python function",
            );
            return Err(());
        }
        let function_abi = function_call_abi(obj_ptr);
        if !function_abi.is_reconstructible() {
            raise_exception::<()>(
                py,
                BuiltinExc::TypeError,
                "cannot replace code on an opaque runtime-context function",
            );
            return Err(());
        }
        if function_abi != code_identity.call_abi {
            raise_exception::<()>(
                py,
                BuiltinExc::ValueError,
                "function and code object use different callable context ABIs",
            );
            return Err(());
        }
        let closure_bits = function_closure_bits(obj_ptr);
        let closure_len = if closure_bits == 0 || obj_from_bits(closure_bits).is_none() {
            0
        } else {
            let Some(closure) = crate::object::cells::inspect_cell_tuple(closure_bits) else {
                raise_exception::<()>(
                    py,
                    BuiltinExc::SystemError,
                    "function closure is not a tuple",
                );
                return Err(());
            };
            if closure.first_non_cell.is_some() {
                raise_exception::<()>(
                    py,
                    BuiltinExc::SystemError,
                    "function closure contains a non-cell value",
                );
                return Err(());
            }
            closure.len
        };
        let freevars_bits = code_freevars_bits(val_ptr);
        let Some(freevars_ptr) = obj_from_bits(freevars_bits).as_ptr() else {
            raise_exception::<()>(
                py,
                BuiltinExc::SystemError,
                "code freevars metadata is not a tuple",
            );
            return Err(());
        };
        if object_type_id(freevars_ptr) != TYPE_ID_TUPLE {
            raise_exception::<()>(
                py,
                BuiltinExc::SystemError,
                "code freevars metadata is not a tuple",
            );
            return Err(());
        }
        let freevars_len = crate::object::seq_access::len(freevars_ptr);
        if closure_len != freevars_len {
            let name = string_obj_to_owned(obj_from_bits(function_name_bits(py, obj_ptr)))
                .unwrap_or_else(|| "<function>".to_string());
            let msg = format!(
                "{name}() requires a code object with {closure_len} free vars, not {freevars_len}"
            );
            raise_exception::<()>(py, BuiltinExc::ValueError, &msg);
            return Err(());
        }
        if !crate::builtins::functions::function_replace_code_bits(py, obj_ptr, val_bits) {
            return Err(());
        }
        Ok(())
    }
}

/// Callable class descriptors share one mutation dispatch. Managed execution
/// fields retain their typed setters; ordinary attributes, including __dict__,
/// reach this descriptor tier before dictionary insertion or deletion.
#[inline]
unsafe fn mutate_callable_descriptor(
    py: &PyToken<'_>,
    object: *mut u8,
    name: u64,
    mutation: DescriptorMutation,
) -> Result<bool, ()> {
    unsafe {
        let Some(class) =
            obj_from_bits(type_of_bits(py, MoltObject::from_ptr(object).bits())).as_ptr()
        else {
            return Ok(false);
        };
        let Some(descriptor) = class_attr_lookup_raw_mro(py, class, name)? else {
            return Ok(false);
        };
        apply_descriptor_mutation(
            py,
            descriptor,
            MoltObject::from_ptr(object).bits(),
            mutation,
        )
    }
}

#[inline]
unsafe fn mutate_cell_descriptor(
    py: &PyToken<'_>,
    cell_ptr: *mut u8,
    name_bits: u64,
    mutation: DescriptorMutation,
) -> Result<bool, ()> {
    let class_bits = crate::builtins::types::cell_class(py);
    let Some(class) = obj_from_bits(class_bits)
        .as_ptr()
        .filter(|class| unsafe { object_type_id(*class) } == TYPE_ID_TYPE)
    else {
        return Err(());
    };
    let Some(descriptor) = (unsafe { class_attr_lookup_raw_mro(py, class, name_bits) })? else {
        return Ok(false);
    };
    unsafe {
        apply_descriptor_mutation(
            py,
            descriptor,
            MoltObject::from_ptr(cell_ptr).bits(),
            mutation,
        )
    }
}

/// Canonical type defaults use one exact string while normal overrides and
/// raw generic storage keep their original name. Use the admitted string bytes;
/// the caller already owns the diagnostic text and need not convert it again.
unsafe fn canonical_type_mutation_name<'guard>(
    py: &'guard PyToken<'guard>,
    name: u64,
    access: AttributeMutation,
) -> Option<(u64, Option<crate::PtrDropGuard<'guard>>)> {
    unsafe {
        if access == AttributeMutation::Generic || type_of_bits(py, name) == builtin_classes(py).str
        {
            return Some((name, None));
        }
        let source = obj_from_bits(name).as_ptr()?;
        let pointer = alloc_string(
            py,
            std::slice::from_raw_parts(string_bytes(source), string_len(source)),
        );
        if pointer.is_null() {
            return None;
        }
        Some((
            MoltObject::from_ptr(pointer).bits(),
            Some(crate::PtrDropGuard::preserving(py, pointer)),
        ))
    }
}

/// One namespace transaction for ordinary class assignment and deletion.
/// Key lookup may call Python; after it commits, displaced values stay owned
/// until declaration metadata and the type-cache version are coherent.
unsafe fn mutate_class_namespace(
    py: &PyToken<'_>,
    class_ptr: *mut u8,
    name_bits: u64,
    name: Option<NameId>,
    value: Option<u64>,
) -> Result<bool, ()> {
    unsafe {
        let Some(dict_ptr) = obj_from_bits(class_dict_bits(class_ptr)).as_ptr() else {
            return Ok(false);
        };
        if object_type_id(dict_ptr) != TYPE_ID_DICT {
            return Ok(false);
        }
        let mut publication = TypeMutation::prepare(py, class_ptr, name_bits).ok_or(())?;
        let retired = match value {
            Some(bits) => {
                match crate::object::ops::dict_set_deferred(py, dict_ptr, name_bits, bits) {
                    Ok(retired) => retired,
                    Err(()) => return Err(()),
                }
            }
            None => match crate::object::ops::dict_del_deferred(py, dict_ptr, name_bits)? {
                Some(retired) => retired,
                None => return Ok(false),
            },
        };
        if name == Some(NameId::DunderDel) {
            crate::object::class_refresh_declared_finalizer_flag(py, class_ptr);
        }
        let constructors = if name == Some(NameId::DunderNew) {
            crate::object::class_storage::ClassConstructor::refresh(py, class_ptr)
        } else {
            Vec::new()
        };
        let published = publication.publish();
        drop(retired);
        for constructor in constructors {
            dec_ref_bits(py, constructor);
        }
        drop(publication);
        if published { Ok(true) } else { Err(()) }
    }
}

/// Raw generic class mutation shares the physical dictionary owner with the
/// generic getter. Heap classes alias their namespace; static classes have a
/// separate instance dictionary. Heap namespace commits invalidate borrowed
/// runtime observations before retirement, through the existing class version.
/// Raw generic mutation does not publish native slots or notify C type watchers.
unsafe fn mutate_class_physical_dictionary(
    py: &PyToken<'_>,
    class: *mut u8,
    name: u64,
    value: Option<u64>,
) -> Result<bool, ()> {
    unsafe {
        if let Some(value) = value {
            let retired = crate::object::field_storage::set_item_deferred(py, class, name, value)?;
            if instance_dict_bits(class) == class_dict_bits(class) {
                class_bump_layout_version(class);
            }
            drop(retired);
            return Ok(true);
        }
        let Some(dictionary) = crate::object::field_storage::current_dictionary(py, class)? else {
            return Ok(false);
        };
        inc_ref_bits(py, dictionary);
        let retired = crate::object::ops::dict_del_deferred(
            py,
            obj_from_bits(dictionary).as_ptr().unwrap(),
            name,
        );
        let applied = match &retired {
            Ok(retired) => Ok(retired.is_some()),
            Err(()) => Err(()),
        };
        if matches!(applied, Ok(true)) && instance_dict_bits(class) == class_dict_bits(class) {
            class_bump_layout_version(class);
        }
        drop(retired);
        dec_ref_bits(py, dictionary);
        applied
    }
}

/// # Safety
/// Dereferences raw pointers. Caller must ensure attr_name_ptr is valid UTF-8.
pub(crate) unsafe fn molt_set_attr_generic_attached_body(
    _py: &crate::PyToken<'_>,
    obj_ptr: *mut u8,
    attr_name_ptr: *const u8,
    attr_name_len_bits: u64,
    val_bits: u64,
) -> u64 {
    unsafe {
        crate::with_attached_entry_nopanic!(_py, py, {
            if obj_ptr.is_null() {
                return raise_exception::<u64>(
                    py,
                    BuiltinExc::AttributeError,
                    "object has no attribute",
                );
            }
            mutate_attr_bytes(
                py,
                MoltObject::from_ptr(obj_ptr).bits(),
                attr_name_ptr,
                attr_name_len_bits,
                DescriptorMutation::Set(val_bits),
            )
        })
    }
}

unsafe fn set_attr_ptr_with_name(
    _py: &PyToken<'_>,
    obj_ptr: *mut u8,
    attribute: MutationAttribute<'_>,
    val_bits: u64,
    access: AttributeMutation,
) -> Result<(), ()> {
    let MutationAttribute {
        bits: attr_bits,
        known,
        text: attr_name,
    } = attribute;
    unsafe {
        let type_id = object_type_id(obj_ptr);
        if readonly_descriptor_metadata(_py, obj_ptr, known).is_some() {
            return Err(());
        }
        // Foreign (C-extension) object: route through its own `tp_setattro`
        // via the ABI bridge. This is the shared setattr helper every entry
        // point funnels through, so foreign dispatch lives here.
        if type_id == crate::TYPE_ID_FOREIGN {
            let c_ptr = crate::object::foreign::foreign_ptr_from_obj(obj_ptr);
            let rc = molt_cpython_abi::bridge::molt_foreign_setattr(
                c_ptr,
                attr_bits,
                Some(val_bits),
                access,
            );
            if rc < 0 {
                crate::cpython_abi_hooks::propagate_native_failure(
                    _py,
                    "native attribute assignment",
                );
                return Err(());
            }
            return Ok(());
        }
        if type_id == TYPE_ID_GENERATOR
            && let Some(slot) = known.and_then(molt_codegen_abi::GeneratorNameSlot::from_name)
        {
            return crate::async_rt::generators::generator_set_name(
                _py,
                obj_ptr,
                slot,
                Some(val_bits),
            );
        }
        if type_id == TYPE_ID_MODULE {
            let result = if access == AttributeMutation::Normal
                && let Some(class_ptr) = obj_from_bits(object_class_bits(obj_ptr)).as_ptr()
                && dispatch_custom_mutation(
                    _py,
                    class_ptr,
                    obj_ptr,
                    attr_bits,
                    DescriptorMutation::Set(val_bits),
                    CustomMutationDefaultPolicy::InvokeAnyHook,
                )? == CustomMutationDispatch::Handled
            {
                Ok(())
            } else {
                object_setattr_raw(_py, obj_ptr, attribute, val_bits)
            };
            return result;
        }
        if type_id == TYPE_ID_TYPE {
            let class_bits = MoltObject::from_ptr(obj_ptr).bits();
            let metaclass_bits = type_of_bits(_py, class_bits);
            let access = if access == AttributeMutation::Normal {
                let metaclass = obj_from_bits(metaclass_bits).as_ptr().ok_or(())?;
                let Some(access) = normal_class_mutation_access(
                    _py,
                    obj_ptr,
                    metaclass,
                    attr_bits,
                    DescriptorMutation::Set(val_bits),
                )?
                else {
                    return Ok(());
                };
                access
            } else {
                access
            };
            if access != AttributeMutation::Generic
                && crate::object::class_is_immutable(_py, obj_ptr)
            {
                // CPython: setting an attribute on an immutable builtin type
                // raises `cannot set '<attr>' attribute of immutable type
                // '<type>'` (version-stable across 3.12/3.13/3.14).
                let class_label = class_type_name(_py, TypeNameForm::TpName, class_bits);
                let msg =
                    format!("cannot set '{attr_name}' attribute of immutable type '{class_label}'");
                raise_exception::<()>(_py, BuiltinExc::TypeError, &msg);
                return Err(());
            }
            if crate::object::class_definition_is_finished(obj_ptr)
                && matches!(
                    known,
                    Some(NameId::DunderMoltLayoutSize | NameId::DunderMoltFieldOffsets)
                )
            {
                raise_exception::<()>(
                    _py,
                    BuiltinExc::TypeError,
                    "class layout metadata is immutable",
                );
                return Err(());
            }
            // A class object is an instance of its metaclass. Its metaclass
            // data descriptors therefore own mutation before the class's
            // local metadata and namespace paths.
            let (attr_bits, _canonical_name) =
                canonical_type_mutation_name(_py, attr_bits, access).ok_or(())?;
            if let Some(metaclass) = obj_from_bits(metaclass_bits)
                .as_ptr()
                .filter(|ptr| object_type_id(*ptr) == TYPE_ID_TYPE)
                && let Some(descriptor) = class_attr_lookup_raw_mro(_py, metaclass, attr_bits)?
                && mutate_class_descriptor(
                    _py,
                    obj_ptr,
                    descriptor,
                    attr_bits,
                    DescriptorMutation::Set(val_bits),
                    access,
                )?
            {
                return Ok(());
            }
            let applied = if access == AttributeMutation::Generic {
                mutate_class_physical_dictionary(_py, obj_ptr, attr_bits, Some(val_bits))?
            } else {
                mutate_class_namespace(_py, obj_ptr, attr_bits, known, Some(val_bits))?
            };
            if applied {
                return Ok(());
            }
            attr_error(_py, "type", attr_name);
            return Err(());
        }
        if type_id == crate::TYPE_ID_CELL {
            let result =
                mutate_cell_descriptor(_py, obj_ptr, attr_bits, DescriptorMutation::Set(val_bits))?;
            if result {
                return Ok(());
            }
            attr_error(_py, "cell", attr_name);
            return Err(());
        }
        if NativeCallableKind::from_class(_py, object_class_bits(obj_ptr)).is_some() {
            let result = mutate_callable_descriptor(
                _py,
                obj_ptr,
                attr_bits,
                DescriptorMutation::Set(val_bits),
            )?;
            if result {
                return Ok(());
            }
            attr_error(
                _py,
                object_type_name(
                    _py,
                    TypeNameForm::TpName100,
                    MoltObject::from_ptr(obj_ptr).bits(),
                ),
                attr_name,
            );
            return Err(());
        }
        if type_id == TYPE_ID_FUNCTION {
            // Runtime metadata writers retain direct access. Public mutation
            // follows the sealed Python type, with its writable module member.
            if !crate::object::field_storage::class_allows_dictionary(_py, obj_ptr) {
                attr_error_with_obj(
                    _py,
                    object_type_name(
                        _py,
                        TypeNameForm::TpName100,
                        MoltObject::from_ptr(obj_ptr).bits(),
                    ),
                    attr_name,
                    MoltObject::from_ptr(obj_ptr).bits(),
                );
                return Err(());
            }
            if known == Some(NameId::DunderAnnotate) && pep649_enabled(_py) {
                let val_obj = obj_from_bits(val_bits);
                if !val_obj.is_none() {
                    let callable_ok = crate::builtins::callable::is_callable_impl(_py, val_bits);
                    if !callable_ok {
                        raise_exception::<()>(
                            _py,
                            BuiltinExc::TypeError,
                            "__annotate__ must be callable or None",
                        );
                        return Err(());
                    }
                    function_set_annotations_bits(_py, obj_ptr, 0);
                }
                function_set_annotate_bits(_py, obj_ptr, val_bits);
                return Ok(());
            }
            if known == Some(NameId::DunderAnnotations) {
                let val_obj = obj_from_bits(val_bits);
                let ann_bits = if val_obj.is_none() {
                    let dict_ptr = alloc_dict_with_pairs(_py, &[]);
                    if dict_ptr.is_null() {
                        return Err(());
                    }
                    MoltObject::from_ptr(dict_ptr).bits()
                } else {
                    let Some(val_ptr) = val_obj.as_ptr() else {
                        raise_exception::<()>(
                            _py,
                            BuiltinExc::TypeError,
                            "__annotations__ must be set to a dict object",
                        );
                        return Err(());
                    };
                    if object_type_id(val_ptr) != TYPE_ID_DICT {
                        raise_exception::<()>(
                            _py,
                            BuiltinExc::TypeError,
                            "__annotations__ must be set to a dict object",
                        );
                        return Err(());
                    }
                    val_bits
                };
                function_set_annotations_bits(_py, obj_ptr, ann_bits);
                if pep649_enabled(_py) {
                    function_set_annotate_bits(_py, obj_ptr, MoltObject::none().bits());
                }
                return Ok(());
            }
            let result = mutate_callable_descriptor(
                _py,
                obj_ptr,
                attr_bits,
                DescriptorMutation::Set(val_bits),
            )?;
            if result {
                return Ok(());
            }
            return crate::object::field_storage::set_item(_py, obj_ptr, attr_bits, val_bits);
        }
        if crate::object::heap_kind_has_class_shape(type_id)
            || crate::object::native_instance::has_fields(obj_ptr)
            || !crate::object::instance_dict_bits_ptr(obj_ptr).is_null()
        {
            let class_bits = type_of_bits(_py, MoltObject::from_ptr(obj_ptr).bits());
            if class_bits != 0
                && let Some(class_ptr) = obj_from_bits(class_bits).as_ptr()
                && object_type_id(class_ptr) == TYPE_ID_TYPE
                && access == AttributeMutation::Normal
                && dispatch_custom_mutation(
                    _py,
                    class_ptr,
                    obj_ptr,
                    attr_bits,
                    DescriptorMutation::Set(val_bits),
                    CustomMutationDefaultPolicy::ContinueOnObjectDefault,
                )? == CustomMutationDispatch::Handled
            {
                return Ok(());
            }
            let result = object_setattr_raw(_py, obj_ptr, attribute, val_bits);
            return result;
        }
        write_without_dictionary(
            _py,
            MoltObject::from_ptr(obj_ptr).bits(),
            attribute,
            DescriptorMutation::Set(val_bits),
        )
    }
}

unsafe fn module_delattr_namespace(
    _py: &PyToken<'_>,
    obj_ptr: *mut u8,
    attribute: MutationAttribute<'_>,
) -> Result<(), ()> {
    let MutationAttribute {
        bits: attr_bits,
        known,
        text: attr_name,
    } = attribute;
    unsafe {
        if known == Some(NameId::DunderDict) {
            raise_exception::<()>(_py, BuiltinExc::AttributeError, "readonly attribute");
            return Err(());
        }
        let dict_bits = module_dict_bits(obj_ptr);
        if let Some(dict_ptr) = obj_from_bits(dict_bits).as_ptr()
            && object_type_id(dict_ptr) == TYPE_ID_DICT
        {
            // An unbound cell misses like an absent key: the generic path
            // below raises the module's AttributeError.
            if let Some(true) =
                crate::builtins::namespace_slots::static_cell_delete(_py, dict_ptr, attr_bits)
            {
                return Ok(());
            }
            if known == Some(NameId::DunderAnnotations) {
                let annotations_bits = NameId::DunderAnnotations.bits(_py);
                if annotations_bits == 0 {
                    return Err(());
                }
                if dict_del_in_place(_py, dict_ptr, annotations_bits)? {
                    if pep649_enabled(_py) {
                        let annotate_bits = crate::NameId::DunderAnnotate.bits(_py);
                        if annotate_bits == 0 {
                            return Err(());
                        }
                        let none_bits = MoltObject::none().bits();
                        if !dict_set_in_place(_py, dict_ptr, annotate_bits, none_bits) {
                            return Err(());
                        }
                    }
                    return Ok(());
                }
                // CPython's module `__annotations__` setter names only the key.
                raise_exception::<()>(
                    _py,
                    BuiltinExc::AttributeError,
                    NameId::DunderAnnotations.as_str(),
                );
                return Err(());
            }
            if known == Some(NameId::DunderAnnotate) && pep649_enabled(_py) {
                raise_exception::<()>(
                    _py,
                    BuiltinExc::TypeError,
                    "cannot delete __annotate__ attribute",
                );
                return Err(());
            }
            if dict_del_in_place(_py, dict_ptr, attr_bits)? {
                return Ok(());
            }
        }
        // A delete has no module message family: CPython's generic setattr
        // reports the type, and records `name` and `obj` from 3.13.
        let module = MoltObject::from_ptr(obj_ptr);
        if crate::object::ops_sys::runtime_target_at_least(_py, 3, 13) {
            attr_error_with_obj(
                _py,
                object_type_name(_py, TypeNameForm::TpName100, module.bits()),
                attr_name,
                module.bits(),
            );
        } else {
            attr_error(
                _py,
                object_type_name(_py, TypeNameForm::TpName100, module.bits()),
                attr_name,
            );
        }
        Err(())
    }
}

unsafe fn del_attr_ptr_with_access(
    _py: &PyToken<'_>,
    obj_ptr: *mut u8,
    attribute: MutationAttribute<'_>,
    access: AttributeMutation,
) -> Result<(), ()> {
    let MutationAttribute {
        bits: attr_bits,
        known,
        text: attr_name,
    } = attribute;
    unsafe {
        let type_id = object_type_id(obj_ptr);
        if readonly_descriptor_metadata(_py, obj_ptr, known).is_some() {
            return Err(());
        }
        if type_id == crate::TYPE_ID_FOREIGN {
            let c_ptr = crate::object::foreign::foreign_ptr_from_obj(obj_ptr);
            let rc = molt_cpython_abi::bridge::molt_foreign_setattr(c_ptr, attr_bits, None, access);
            if rc < 0 {
                crate::cpython_abi_hooks::propagate_native_failure(
                    _py,
                    "native attribute deletion",
                );
                return Err(());
            }
            return Ok(());
        }
        if type_id == TYPE_ID_GENERATOR
            && let Some(slot) = known.and_then(molt_codegen_abi::GeneratorNameSlot::from_name)
        {
            return crate::async_rt::generators::generator_set_name(_py, obj_ptr, slot, None);
        }
        if type_id == TYPE_ID_MODULE {
            if access == AttributeMutation::Normal
                && let Some(class_ptr) = obj_from_bits(object_class_bits(obj_ptr)).as_ptr()
                && dispatch_custom_mutation(
                    _py,
                    class_ptr,
                    obj_ptr,
                    attr_bits,
                    DescriptorMutation::Delete,
                    CustomMutationDefaultPolicy::InvokeAnyHook,
                )? == CustomMutationDispatch::Handled
            {
                return Ok(());
            }
            return object_delattr_raw(_py, obj_ptr, attribute);
        }
        if type_id == TYPE_ID_TYPE {
            let class_bits = MoltObject::from_ptr(obj_ptr).bits();
            let metaclass_bits = type_of_bits(_py, class_bits);
            let access = if access == AttributeMutation::Normal {
                let metaclass = obj_from_bits(metaclass_bits).as_ptr().ok_or(())?;
                let Some(access) = normal_class_mutation_access(
                    _py,
                    obj_ptr,
                    metaclass,
                    attr_bits,
                    DescriptorMutation::Delete,
                )?
                else {
                    return Ok(());
                };
                access
            } else {
                access
            };
            if access != AttributeMutation::Generic
                && crate::object::class_is_immutable(_py, obj_ptr)
            {
                // CPython routes `del <builtin_type>.<attr>` through the same
                // immutable-type guard as set, yielding `cannot set '<attr>'
                // attribute of immutable type '<type>'` (version-stable).
                let class_label = class_type_name(_py, TypeNameForm::TpName, class_bits);
                let msg =
                    format!("cannot set '{attr_name}' attribute of immutable type '{class_label}'");
                raise_exception::<()>(_py, BuiltinExc::TypeError, &msg);
                return Err(());
            }
            if crate::object::class_definition_is_finished(obj_ptr)
                && matches!(
                    known,
                    Some(NameId::DunderMoltLayoutSize | NameId::DunderMoltFieldOffsets)
                )
            {
                raise_exception::<()>(
                    _py,
                    BuiltinExc::TypeError,
                    "class layout metadata is immutable",
                );
                return Err(());
            }
            let (attr_bits, _canonical_name) =
                canonical_type_mutation_name(_py, attr_bits, access).ok_or(())?;
            if let Some(metaclass) = obj_from_bits(metaclass_bits)
                .as_ptr()
                .filter(|ptr| object_type_id(*ptr) == TYPE_ID_TYPE)
                && let Some(descriptor) = class_attr_lookup_raw_mro(_py, metaclass, attr_bits)?
                && mutate_class_descriptor(
                    _py,
                    obj_ptr,
                    descriptor,
                    attr_bits,
                    DescriptorMutation::Delete,
                    access,
                )?
            {
                return Ok(());
            }
            let applied = if access == AttributeMutation::Generic {
                mutate_class_physical_dictionary(_py, obj_ptr, attr_bits, None)?
            } else {
                mutate_class_namespace(_py, obj_ptr, attr_bits, known, None)?
            };
            if applied {
                return Ok(());
            }
            if access == AttributeMutation::Generic {
                attr_error(
                    _py,
                    class_type_name(_py, TypeNameForm::TpName100, metaclass_bits),
                    attr_name,
                );
                return Err(());
            }
            let class_name = class_type_name(
                _py,
                TypeNameForm::TpName50,
                MoltObject::from_ptr(obj_ptr).bits(),
            );
            let msg = format!("type object '{class_name}' has no attribute '{attr_name}'");
            // CPython 3.13 started recording `name` and `obj` on this failure.
            if crate::object::ops_sys::runtime_target_at_least(_py, 3, 13) {
                crate::builtins::attr::attr_error_with_message_obj(
                    _py,
                    &msg,
                    attr_name,
                    MoltObject::from_ptr(obj_ptr).bits(),
                );
            } else {
                attr_error_with_message(_py, &msg);
            }
            return Err(());
        }
        if type_id == crate::TYPE_ID_CELL {
            let result =
                mutate_cell_descriptor(_py, obj_ptr, attr_bits, DescriptorMutation::Delete)?;
            if result {
                return Ok(());
            }
            attr_error(_py, "cell", attr_name);
            return Err(());
        }
        if NativeCallableKind::from_class(_py, object_class_bits(obj_ptr)).is_some() {
            let result =
                mutate_callable_descriptor(_py, obj_ptr, attr_bits, DescriptorMutation::Delete)?;
            if result {
                return Ok(());
            }
            attr_error(
                _py,
                object_type_name(
                    _py,
                    TypeNameForm::TpName100,
                    MoltObject::from_ptr(obj_ptr).bits(),
                ),
                attr_name,
            );
            return Err(());
        }
        if type_id == TYPE_ID_FUNCTION {
            // Runtime metadata writers retain direct access. Public mutation
            // follows the sealed Python type, with its writable module member.
            if !crate::object::field_storage::class_allows_dictionary(_py, obj_ptr) {
                attr_error_with_obj(
                    _py,
                    object_type_name(
                        _py,
                        TypeNameForm::TpName100,
                        MoltObject::from_ptr(obj_ptr).bits(),
                    ),
                    attr_name,
                    MoltObject::from_ptr(obj_ptr).bits(),
                );
                return Err(());
            }
            if known == Some(NameId::DunderAnnotate) && pep649_enabled(_py) {
                raise_exception::<()>(
                    _py,
                    BuiltinExc::TypeError,
                    "cannot delete __annotate__ attribute",
                );
                return Err(());
            }
            if known == Some(NameId::DunderAnnotations) {
                function_set_annotations_bits(_py, obj_ptr, 0);
                if pep649_enabled(_py) {
                    function_set_annotate_bits(_py, obj_ptr, MoltObject::none().bits());
                }
                return Ok(());
            }
            let result =
                mutate_callable_descriptor(_py, obj_ptr, attr_bits, DescriptorMutation::Delete)?;
            if result {
                return Ok(());
            }
            if crate::object::accessors::instance_attribute_delete(_py, obj_ptr, attr_bits)? {
                return Ok(());
            }
            attr_error(_py, "function", attr_name);
            return Err(());
        }

        if crate::object::heap_kind_has_class_shape(type_id)
            || crate::object::native_instance::has_fields(obj_ptr)
            || !crate::object::instance_dict_bits_ptr(obj_ptr).is_null()
        {
            let class_bits = type_of_bits(_py, MoltObject::from_ptr(obj_ptr).bits());
            if class_bits != 0
                && let Some(class_ptr) = obj_from_bits(class_bits).as_ptr()
                && object_type_id(class_ptr) == TYPE_ID_TYPE
                && access == AttributeMutation::Normal
                && dispatch_custom_mutation(
                    _py,
                    class_ptr,
                    obj_ptr,
                    attr_bits,
                    DescriptorMutation::Delete,
                    CustomMutationDefaultPolicy::ContinueOnObjectDefault,
                )? == CustomMutationDispatch::Handled
            {
                return Ok(());
            }
            return object_delattr_raw(_py, obj_ptr, attribute);
        }
        write_without_dictionary(
            _py,
            MoltObject::from_ptr(obj_ptr).bits(),
            attribute,
            DescriptorMutation::Delete,
        )
    }
}

pub(crate) unsafe fn object_setattr_raw(
    _py: &PyToken<'_>,
    obj_ptr: *mut u8,
    attribute: MutationAttribute<'_>,
    val_bits: u64,
) -> Result<(), ()> {
    let MutationAttribute {
        bits: attr_bits,
        known,
        text: attr_name,
    } = attribute;
    unsafe {
        if readonly_descriptor_metadata(_py, obj_ptr, known).is_some() {
            return Err(());
        }
        if object_class_bits(obj_ptr) == builtin_classes(_py).traceback
            && crate::object::ops_sys::traceback_mutate_field(_py, obj_ptr, known, Some(val_bits))?
        {
            return Ok(());
        }
        // Without room for one field there is no storage and no dictionary.
        if object_payload_size(obj_ptr) < std::mem::size_of::<u64>()
            || (object_type_id(obj_ptr) == TYPE_ID_OBJECT
                && crate::object::object_shape_is_task(crate::object::object_shape_id(obj_ptr)))
        {
            return write_without_dictionary(
                _py,
                MoltObject::from_ptr(obj_ptr).bits(),
                attribute,
                DescriptorMutation::Set(val_bits),
            );
        }
        let class_bits = type_of_bits(_py, MoltObject::from_ptr(obj_ptr).bits());
        // The hash of the name and the equality of a stored key are user code.
        // Either can drop the class while this still reads it.
        let _class = molt_runtime_core::ProtectedRuntimeValue::retain(_py.core_token(), class_bits);
        let class_ptr = obj_from_bits(class_bits)
            .as_ptr()
            .filter(|class| object_type_id(*class) == TYPE_ID_TYPE);
        let mut slots_info = None;
        let mut class_attribute = None;
        if let Some(class_ptr) = class_ptr {
            slots_info = class_slots_info(_py, class_ptr);
            class_attribute = class_attr_lookup_raw_mro(_py, class_ptr, attr_bits)?;
            if let Some(desc_bits) = class_attribute
                && apply_descriptor_mutation(
                    _py,
                    desc_bits,
                    instance_bits_for_call(obj_ptr),
                    DescriptorMutation::Set(val_bits),
                )?
            {
                return Ok(());
            }
        }
        if let Some(class_ptr) = class_ptr
            && let Some(offset) = class_inferred_field_offset(_py, class_ptr, attr_bits)?
        {
            return object_field_set_ptr_raw(_py, obj_ptr, offset, val_bits);
        }
        if object_type_id(obj_ptr) == TYPE_ID_MODULE {
            if known == Some(NameId::DunderDict) {
                raise_exception::<()>(_py, BuiltinExc::AttributeError, "readonly attribute");
                return Err(());
            }
            return crate::builtins::modules::module_set_attr(
                _py,
                MoltObject::from_ptr(obj_ptr).bits(),
                attr_bits,
                val_bits,
            );
        }
        if slots_info.is_none_or(|info| !info.allows_dict) {
            return refuse_without_dictionary(
                _py,
                MoltObject::from_ptr(obj_ptr).bits(),
                attr_name,
                class_attribute.is_some(),
            );
        }
        crate::object::field_storage::set_item(_py, obj_ptr, attr_bits, val_bits)
    }
}

unsafe fn object_delattr_raw(
    _py: &PyToken<'_>,
    obj_ptr: *mut u8,
    attribute: MutationAttribute<'_>,
) -> Result<(), ()> {
    let MutationAttribute {
        bits: attr_bits,
        known,
        text: attr_name,
    } = attribute;
    unsafe {
        if readonly_descriptor_metadata(_py, obj_ptr, known).is_some() {
            return Err(());
        }
        if object_class_bits(obj_ptr) == builtin_classes(_py).traceback
            && crate::object::ops_sys::traceback_mutate_field(_py, obj_ptr, known, None)?
        {
            return Ok(());
        }
        let obj_bits = MoltObject::from_ptr(obj_ptr).bits();
        // Without room for one field there is no storage and no dictionary.
        if object_payload_size(obj_ptr) < std::mem::size_of::<u64>()
            || (object_type_id(obj_ptr) == TYPE_ID_OBJECT
                && crate::object::object_shape_is_task(crate::object::object_shape_id(obj_ptr)))
        {
            return write_without_dictionary(
                _py,
                MoltObject::from_ptr(obj_ptr).bits(),
                attribute,
                DescriptorMutation::Delete,
            );
        }
        let class_bits = type_of_bits(_py, MoltObject::from_ptr(obj_ptr).bits());
        // The hash of the name and the equality of a stored key are user code.
        // Either can drop the class while this still reads it.
        let _class = molt_runtime_core::ProtectedRuntimeValue::retain(_py.core_token(), class_bits);
        let class_attribute = match obj_from_bits(class_bits)
            .as_ptr()
            .filter(|class| object_type_id(*class) == TYPE_ID_TYPE)
        {
            Some(class) => class_attr_lookup_raw_mro(_py, class, attr_bits)?,
            None => None,
        };
        if let Some(desc_bits) = class_attribute
            && apply_descriptor_mutation(
                _py,
                desc_bits,
                instance_bits_for_call(obj_ptr),
                DescriptorMutation::Delete,
            )?
        {
            return Ok(());
        }
        if object_type_id(obj_ptr) == TYPE_ID_MODULE && known == Some(NameId::DunderDict) {
            raise_exception::<()>(_py, BuiltinExc::AttributeError, "readonly attribute");
            return Err(());
        }
        if class_bits != 0
            && let Some(class_ptr) = obj_from_bits(class_bits).as_ptr()
            && object_type_id(class_ptr) == TYPE_ID_TYPE
            && let Some(offset) = class_inferred_field_offset(_py, class_ptr, attr_bits)?
        {
            if !crate::object::accessors::object_field_delete_ptr_raw(_py, obj_ptr, offset)? {
                attr_error(
                    _py,
                    class_type_name(_py, TypeNameForm::TpName100, class_bits),
                    attr_name,
                );
                return Err(());
            }
            return Ok(());
        }
        if object_type_id(obj_ptr) == TYPE_ID_MODULE {
            return module_delattr_namespace(_py, obj_ptr, attribute);
        }
        if crate::object::accessors::instance_attribute_delete(_py, obj_ptr, attr_bits)? {
            return Ok(());
        }
        // Deleting a non-existent attribute. CPython appends "and no __dict__ for
        // setting new attributes" (3.13+) ONLY when the instance has no `__dict__`
        // — i.e. a `__slots__`-only class. A class that allows a `__dict__` keeps
        // the bare `'X' object has no attribute 'Y'` message on every version.
        let slots_only = class_bits != 0
            && obj_from_bits(class_bits).as_ptr().is_some_and(|class_ptr| {
                object_type_id(class_ptr) == TYPE_ID_TYPE
                    && class_slots_info(_py, class_ptr).is_some_and(|info| !info.allows_dict)
            });
        if slots_only {
            return refuse_without_dictionary(_py, obj_bits, attr_name, class_attribute.is_some());
        }
        // A dict-backed instance's failed delete records `name` and `obj`
        // from CPython 3.15; through 3.14 both stay None.
        if crate::object::ops_sys::runtime_target_at_least(_py, 3, 15) {
            attr_error_with_obj(
                _py,
                class_type_name(_py, TypeNameForm::TpName100, class_bits),
                attr_name,
                obj_bits,
            );
        } else {
            attr_error(
                _py,
                class_type_name(_py, TypeNameForm::TpName100, class_bits),
                attr_name,
            );
        }
        Err(())
    }
}

/// # Safety
/// Dereferences raw pointers. Caller must ensure attr_name_ptr is valid UTF-8.
pub(crate) unsafe fn molt_set_attr_ptr_attached_body(
    _py: &crate::PyToken<'_>,
    obj_ptr: *mut u8,
    attr_name_ptr: *const u8,
    attr_name_len_bits: u64,
    val_bits: u64,
) -> u64 {
    unsafe {
        crate::with_attached_entry_nopanic!(_py, _py, {
            molt_set_attr_generic_attached_body(
                _py,
                obj_ptr,
                attr_name_ptr,
                attr_name_len_bits,
                val_bits,
            )
        })
    }
}

/// # Safety
/// Dereferences raw pointers. Caller must ensure attr_name_ptr is valid UTF-8.
pub(crate) unsafe fn molt_del_attr_generic_attached_body(
    _py: &crate::PyToken<'_>,
    obj_ptr: *mut u8,
    attr_name_ptr: *const u8,
    attr_name_len_bits: u64,
) -> u64 {
    unsafe {
        crate::with_attached_entry_nopanic!(_py, py, {
            if obj_ptr.is_null() {
                return raise_exception::<u64>(
                    py,
                    BuiltinExc::AttributeError,
                    "object has no attribute",
                );
            }
            mutate_attr_bytes(
                py,
                MoltObject::from_ptr(obj_ptr).bits(),
                attr_name_ptr,
                attr_name_len_bits,
                DescriptorMutation::Delete,
            )
        })
    }
}

/// # Safety
/// Dereferences raw pointers. Caller must ensure attr_name_ptr is valid UTF-8.
pub(crate) unsafe fn molt_del_attr_ptr_attached_body(
    _py: &crate::PyToken<'_>,
    obj_ptr: *mut u8,
    attr_name_ptr: *const u8,
    attr_name_len_bits: u64,
) -> u64 {
    unsafe {
        crate::with_attached_entry_nopanic!(_py, _py, {
            molt_del_attr_generic_attached_body(_py, obj_ptr, attr_name_ptr, attr_name_len_bits)
        })
    }
}

/// # Safety
/// Dereferences raw pointers. Caller must ensure attr_name_ptr is valid UTF-8.
pub(crate) unsafe fn molt_set_attr_object_attached_body(
    _py: &crate::PyToken<'_>,
    obj_bits: u64,
    attr_name_ptr: *const u8,
    attr_name_len_bits: u64,
    val_bits: u64,
) -> u64 {
    unsafe {
        crate::with_attached_entry_nopanic!(_py, py, {
            mutate_attr_bytes(
                py,
                obj_bits,
                attr_name_ptr,
                attr_name_len_bits,
                DescriptorMutation::Set(val_bits),
            )
        })
    }
}

/// The initializer already owns its attribute name through the code object.
/// A compiled byte literal resolves its name only when storage needs an object.
#[derive(Clone, Copy)]
pub(super) struct WriteSiteName<'a> {
    pub(super) bytes: &'a [u8],
    object: Option<u64>,
}

impl WriteSiteName<'_> {
    pub(super) fn with_object(self, py: &PyToken<'_>, use_name: impl FnOnce(u64)) {
        if let Some(name) = self.object {
            use_name(name);
        } else if let Some(name) = dynamic_attr_name_bits(py, self.bytes) {
            use_name(name);
            release_dynamic_attr_name(py, name);
        }
    }
}

fn set_attr_at_site(py: &PyToken<'_>, object: u64, name: WriteSiteName<'_>, value: u64, site: u64) {
    unsafe {
        if super::field_sites::write_cached_field(py, site, object, value, name) {
            return;
        }
        name.with_object(py, |name| {
            if super::field_sites::remember_field_site(
                py,
                super::field_sites::FieldAccess::Write,
                site,
                object,
                name,
            )
            .is_ok()
            {
                let _ = mutate_attr_name(
                    py,
                    object,
                    name,
                    DescriptorMutation::Set(value),
                    AttributeMutation::Normal,
                );
            }
        });
    }
}

/// A code-owned name can use the compiled write-site transaction. Other name
/// objects retain ordinary attribute validation and Python string semantics.
pub(crate) fn set_attr_name_at_site(
    py: &PyToken<'_>,
    object: u64,
    name: u64,
    value: u64,
    site: u64,
) -> u64 {
    if let Some(bytes) = unsafe { crate::object::ops::exact_string_bytes(py, name) } {
        set_attr_at_site(
            py,
            object,
            WriteSiteName {
                bytes,
                object: Some(name),
            },
            value,
            site,
        );
        MoltObject::none().bits()
    } else {
        molt_set_attr_name_attached_body(py, object, name, value)
    }
}

/// A compiled generic write site. A warm site whose receivers keep one plain
/// class stores the inferred field directly; any other receiver takes the
/// same transaction as `molt_set_attr_object`.
///
/// # Safety
/// Dereferences raw pointers. Caller must ensure attr_name_ptr is valid UTF-8.
pub(crate) unsafe fn molt_set_attr_object_ic_attached_body(
    _py: &crate::PyToken<'_>,
    obj_bits: u64,
    attr_name_ptr: *const u8,
    attr_name_len_bits: u64,
    val_bits: u64,
    site_bits: u64,
) -> u64 {
    unsafe {
        crate::with_attached_entry_nopanic!(_py, py, {
            let mutation = DescriptorMutation::Set(val_bits);
            let Some(site_id) = ic_site_from_bits(site_bits) else {
                return mutate_attr_bytes(
                    py,
                    obj_bits,
                    attr_name_ptr,
                    attr_name_len_bits,
                    mutation,
                );
            };
            let Some(length) = usize_from_bits(attr_name_len_bits) else {
                return raise_exception::<u64>(
                    py,
                    BuiltinExc::OverflowError,
                    "attribute name is too large",
                );
            };
            let bytes = std::slice::from_raw_parts(attr_name_ptr, length);
            set_attr_at_site(
                py,
                obj_bits,
                WriteSiteName {
                    bytes,
                    object: None,
                },
                val_bits,
                site_id,
            );
            MoltObject::none().bits()
        })
    }
}

/// # Safety
/// Dereferences raw pointers. Caller must ensure attr_name_ptr is valid UTF-8.
pub(crate) unsafe fn molt_del_attr_object_attached_body(
    _py: &crate::PyToken<'_>,
    obj_bits: u64,
    attr_name_ptr: *const u8,
    attr_name_len_bits: u64,
) -> u64 {
    unsafe {
        crate::with_attached_entry_nopanic!(_py, py, {
            mutate_attr_bytes(
                py,
                obj_bits,
                attr_name_ptr,
                attr_name_len_bits,
                DescriptorMutation::Delete,
            )
        })
    }
}

/// Byte ABI entries create one exact string owner, then join the named
/// transaction. Set/delete and pointer/tagged receiver entrypoints share this
/// conversion; the name's bytes are never reconstructed inside dispatch.
unsafe fn mutate_attr_bytes(
    py: &PyToken<'_>,
    object: u64,
    name_ptr: *const u8,
    name_len: u64,
    mutation: DescriptorMutation,
) -> u64 {
    unsafe {
        let Some(length) = usize_from_bits(name_len) else {
            return raise_exception::<u64>(
                py,
                BuiltinExc::OverflowError,
                "attribute name is too large",
            );
        };
        let bytes = std::slice::from_raw_parts(name_ptr, length);
        let Some(name) = dynamic_attr_name_bits(py, bytes) else {
            return MoltObject::none().bits();
        };
        let _ = mutate_attr_name(py, object, name, mutation, AttributeMutation::Normal);
        release_dynamic_attr_name(py, name);
        MoltObject::none().bits()
    }
}

/// Named mutation shares one validation/storage boundary. Generic never calls
/// __setattr__/__delattr__; explicit object methods admit before entering here.
pub(crate) fn mutate_attr_name(
    py: &PyToken<'_>,
    object: u64,
    name: u64,
    mutation: DescriptorMutation,
    access: AttributeMutation,
) -> Result<(), ()> {
    let Some(name_ptr) = obj_from_bits(name).as_ptr() else {
        raise_attr_name_type_error(py, name);
        return Err(());
    };
    unsafe {
        if object_type_id(name_ptr) != TYPE_ID_STRING {
            raise_attr_name_type_error(py, name);
            return Err(());
        }
        inc_ref_bits(py, name);
        let _name_owner = crate::PtrDropGuard::new(py, name_ptr);
        let attribute =
            string_obj_to_owned(obj_from_bits(name)).unwrap_or_else(|| "<attr>".to_string());
        let attribute = MutationAttribute::new(name, &attribute);
        let Some(object_ptr) = maybe_ptr_from_bits(object) else {
            return write_without_dictionary(py, object, attribute, mutation);
        };
        match mutation {
            DescriptorMutation::Set(value) => {
                set_attr_ptr_with_name(py, object_ptr, attribute, value, access)
            }
            DescriptorMutation::Delete => {
                del_attr_ptr_with_access(py, object_ptr, attribute, access)
            }
        }
    }
}

pub(crate) fn molt_set_attr_name_attached_body(
    _py: &crate::PyToken<'_>,
    object: u64,
    name: u64,
    value: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        let _ = mutate_attr_name(
            py,
            object,
            name,
            DescriptorMutation::Set(value),
            AttributeMutation::Normal,
        );
        MoltObject::none().bits()
    })
}

pub(crate) fn molt_del_attr_name_attached_body(
    _py: &crate::PyToken<'_>,
    object: u64,
    name: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        let _ = mutate_attr_name(
            py,
            object,
            name,
            DescriptorMutation::Delete,
            AttributeMutation::Normal,
        );
        MoltObject::none().bits()
    })
}

/// CPython's `_PyObject_GenericSetAttrWithDict` with an explicit dictionary: a
/// data descriptor of the class comes first, then the dictionary. `Ok(false)`
/// says that a deletion found nothing.
fn mutate_attr_with_dict(
    py: &PyToken<'_>,
    object: u64,
    name: u64,
    dictionary: u64,
    mutation: DescriptorMutation,
) -> Result<bool, ()> {
    unsafe {
        let class_bits = type_of_bits(py, object);
        // The hash of the name and the equality of a stored key are user code.
        // Either can drop the class while this still reads it.
        let _class = molt_runtime_core::ProtectedRuntimeValue::retain(py.core_token(), class_bits);
        if let Some(class) = obj_from_bits(class_bits).as_ptr()
            && let Some(descriptor) = class_attr_lookup_raw_mro(py, class, name)?
            && apply_descriptor_mutation(py, descriptor, object, mutation)?
        {
            return Ok(true);
        }
        let Some(dictionary) = obj_from_bits(dictionary)
            .as_ptr()
            .filter(|pointer| object_type_id(*pointer) == TYPE_ID_DICT)
        else {
            raise_exception::<u64>(
                py,
                BuiltinExc::SystemError,
                "bad argument to internal function",
            );
            return Err(());
        };
        match mutation {
            DescriptorMutation::Set(value) => {
                if dict_set_in_place(py, dictionary, name, value) {
                    Ok(true)
                } else {
                    Err(())
                }
            }
            DescriptorMutation::Delete => dict_del_in_place(py, dictionary, name),
        }
    }
}

/// The type name in an error of `_thread._local`: CPython's static type has its
/// module in the name, and a subclass has its own name only.
fn thread_local_label(py: &PyToken<'_>, local: u64, base: u64) -> String {
    if type_of_bits(py, local) == base {
        "_thread._local".to_owned()
    } else {
        object_type_name(py, TypeNameForm::TpName100, local)
    }
}

/// The name of an attribute as text, or an error when it is not a string.
fn thread_local_name(py: &PyToken<'_>, name: u64) -> Result<String, ()> {
    string_obj_to_owned(obj_from_bits(name)).ok_or_else(|| {
        raise_attr_name_type_error(py, name);
    })
}

pub(crate) fn molt_local_get_attr_attached_body(
    _py: &crate::PyToken<'_>,
    local: u64,
    name: u64,
    dictionary: u64,
    base: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        let Ok(text) = thread_local_name(py, name) else {
            return MoltObject::none().bits();
        };
        let found = unsafe {
            crate::builtins::attr::object_attr_lookup_with_dict(py, local, name, dictionary, false)
        };
        match found.into_result() {
            Ok(Some(bits)) => bits,
            Ok(None) => attr_error_with_obj(py, thread_local_label(py, local, base), &text, local),
            Err(()) => MoltObject::none().bits(),
        }
    })
}

fn thread_local_mutation(
    py: &PyToken<'_>,
    local: u64,
    name: u64,
    dictionary: u64,
    base: u64,
    mutation: DescriptorMutation,
) -> u64 {
    let Ok(text) = thread_local_name(py, name) else {
        return MoltObject::none().bits();
    };
    if text == "__dict__" {
        let label = thread_local_label(py, local, base);
        return raise_exception(
            py,
            BuiltinExc::AttributeError,
            &format!("'{label}' object attribute '__dict__' is read-only"),
        );
    }
    if let Ok(false) = mutate_attr_with_dict(py, local, name, dictionary, mutation) {
        return attr_error_with_obj(py, thread_local_label(py, local, base), &text, local);
    }
    MoltObject::none().bits()
}

pub(crate) fn molt_local_set_attr_attached_body(
    _py: &crate::PyToken<'_>,
    local: u64,
    name: u64,
    value: u64,
    dictionary: u64,
    base: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        let mutation = DescriptorMutation::Set(value);
        thread_local_mutation(py, local, name, dictionary, base, mutation)
    })
}

pub(crate) fn molt_local_del_attr_attached_body(
    _py: &crate::PyToken<'_>,
    local: u64,
    name: u64,
    dictionary: u64,
    base: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        thread_local_mutation(
            py,
            local,
            name,
            dictionary,
            base,
            DescriptorMutation::Delete,
        )
    })
}

/// Raw C PyObject_GenericSetAttr assignment: descriptor/storage only.
pub(crate) fn generic_set_attr_name(object: u64, name: u64, value: u64) -> Result<(), ()> {
    crate::with_gil_entry_nopanic!(py, {
        mutate_attr_name(
            py,
            object,
            name,
            DescriptorMutation::Set(value),
            AttributeMutation::Generic,
        )
    })
}

/// Raw C PyObject_GenericSetAttr deletion (NULL is carried separately).
pub(crate) fn generic_del_attr_name(object: u64, name: u64) -> Result<(), ()> {
    crate::with_gil_entry_nopanic!(py, {
        mutate_attr_name(
            py,
            object,
            name,
            DescriptorMutation::Delete,
            AttributeMutation::Generic,
        )
    })
}

/// Explicit defaults admit by real receiver type and the shared paired slot.
/// A foreign C type in the MRO delegates its slot check to the C authority.
fn explicit_mutation_admitted(
    py: &PyToken<'_>,
    object: u64,
    type_default: bool,
    delete: bool,
) -> bool {
    unsafe {
        let class = match crate::object::class_layout::real_type_bits(py, object) {
            Ok(class) => class,
            Err(()) => {
                crate::cpython_abi_hooks::propagate_native_failure(py, "explicit mutation type");
                return false;
            }
        };
        let Some(class_ptr) = obj_from_bits(class).as_ptr() else {
            dec_ref_bits(py, class);
            return false;
        };
        let _class_owner = crate::PtrDropGuard::new(py, class_ptr);
        let foreign = object_type_id(class_ptr) == TYPE_ID_FOREIGN
            || (object_type_id(class_ptr) == TYPE_ID_TYPE
                && class_mro_view(py, class_ptr).iter().any(|base| {
                    obj_from_bits(*base)
                        .as_ptr()
                        .is_some_and(|pointer| object_type_id(pointer) == TYPE_ID_FOREIGN)
                }));
        if foreign {
            let admitted =
                molt_cpython_abi::bridge::native_setter_type_admitted(class, type_default, delete);
            if !admitted {
                crate::cpython_abi_hooks::propagate_native_failure(
                    py,
                    "explicit mutation admission",
                );
            }
            return admitted;
        }
        let is_metaclass = is_real_subtype(py, class, builtin_classes(py).type_obj);
        if type_default == is_metaclass {
            return true;
        }
        if !type_default && is_metaclass {
            let access = if let Some(access) = pure_mutation_default_access(py, class_ptr) {
                Some(access)
            } else {
                let mutation = if delete {
                    DescriptorMutation::Delete
                } else {
                    DescriptorMutation::Set(MoltObject::none().bits())
                };
                let selected = match selected_mutation_hook(py, class_ptr, mutation) {
                    Ok(selected) => selected,
                    Err(()) => return false,
                };
                match selected {
                    Some(selected) => match selected_mutation_default_access(
                        py,
                        class_ptr,
                        mutation,
                        selected.bits(),
                    ) {
                        Ok(access) => access,
                        Err(()) => return false,
                    },
                    None => None,
                }
            };
            if access == Some(AttributeMutation::Generic) {
                return true;
            }
        }
        let operation = if delete {
            NameId::DunderDelattr
        } else {
            NameId::DunderSetattr
        };
        raise_exception::<u64>(
            py,
            BuiltinExc::TypeError,
            &format!(
                "can't apply this {operation} to {} object",
                class_type_name(py, TypeNameForm::TpName, class),
            ),
        );
        false
    }
}

pub(crate) fn explicit_object_mutation_admitted(
    py: &PyToken<'_>,
    object: u64,
    delete: bool,
) -> bool {
    if let Some(pointer) = obj_from_bits(object).as_ptr() {
        unsafe {
            if object_type_id(pointer) == TYPE_ID_FOREIGN {
                let admitted = molt_cpython_abi::bridge::foreign_object_setter_admitted(
                    crate::object::foreign::foreign_ptr_from_obj(pointer),
                    delete,
                );
                if !admitted {
                    crate::cpython_abi_hooks::propagate_native_failure(
                        py,
                        "object mutation admission",
                    );
                }
                return admitted;
            }
        }
    }
    explicit_mutation_admitted(py, object, false, delete)
}

pub(crate) fn explicit_type_mutate_attr_name(object: u64, name: u64, value: Option<u64>) -> u64 {
    crate::with_gil_entry_nopanic!(py, {
        if let Some(pointer) = obj_from_bits(object).as_ptr() {
            unsafe {
                if object_type_id(pointer) == TYPE_ID_FOREIGN {
                    if molt_cpython_abi::bridge::molt_foreign_type_setattr(
                        crate::object::foreign::foreign_ptr_from_obj(pointer),
                        name,
                        value,
                    ) < 0
                    {
                        crate::cpython_abi_hooks::propagate_native_failure(py, "type mutation");
                    }
                    return MoltObject::none().bits();
                }
                if object_type_id(pointer) == TYPE_ID_TYPE {
                    if !explicit_mutation_admitted(py, object, true, value.is_none()) {
                        return MoltObject::none().bits();
                    }
                    let _ = type_mutate_attr_name(object, name, value);
                    return MoltObject::none().bits();
                }
            }
        }
        let operation = if value.is_some() {
            NameId::DunderSetattr
        } else {
            NameId::DunderDelattr
        };
        raise_exception::<u64>(
            py,
            BuiltinExc::TypeError,
            &format!(
                "descriptor '{operation}' requires a 'type' object but received a '{}'",
                object_type_name(py, TypeNameForm::TpName100, object),
            ),
        )
    })
}

/// Default type mutation bypasses metaclass overrides but publishes the
/// canonical namespace/cache transaction. Explicit callers own admission.
pub(crate) fn type_mutate_attr_name(object: u64, name: u64, value: Option<u64>) -> Result<(), ()> {
    crate::with_gil_entry_nopanic!(py, {
        mutate_attr_name(
            py,
            object,
            name,
            value.map_or(DescriptorMutation::Delete, DescriptorMutation::Set),
            AttributeMutation::TypeDefault,
        )
    })
}

include!("../../attached_exports_generated/builtins/attributes/mutation.rs");

#[cfg(test)]
mod function_metadata_tests {
    use super::*;
    use crate::object::layout::function_call_target_ptr;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TARGET: AtomicU64 = AtomicU64::new(0);
    static CALLS: AtomicU64 = AtomicU64::new(0);
    static VERSION: AtomicU64 = AtomicU64::new(0);
    static BINDER: AtomicU64 = AtomicU64::new(0);
    static REENTRY: AtomicU64 = AtomicU64::new(0);

    extern "C" fn echo(__context: u64, value: u64) -> u64 {
        assert_eq!(
            __context,
            crate::state::molt_attached_context(),
            "Python callback context identity"
        );
        let __py = unsafe { crate::PyToken::from_attached_context(__context) };

        {
            let py = __py;
            inc_ref_bits(py, value);
            value
        }
    }

    extern "C" fn add_pair(__context: u64, first: u64, second: u64) -> u64 {
        assert_eq!(
            __context,
            crate::state::molt_attached_context(),
            "Python callback context identity"
        );
        let __py = unsafe { crate::PyToken::from_attached_context(__context) };

        let first = obj_from_bits(first).as_int().unwrap();
        let second = obj_from_bits(second).as_int().unwrap();
        MoltObject::from_int(first + second).bits()
    }

    extern "C" fn observe_metadata_release(__context: u64, _self: u64) -> u64 {
        assert_eq!(
            __context,
            crate::state::molt_attached_context(),
            "Python callback context identity"
        );
        let __py = unsafe { crate::PyToken::from_attached_context(__context) };

        {
            let py = __py;
            unsafe {
                let target = TARGET.load(Ordering::SeqCst);
                let ptr = obj_from_bits(target).as_ptr().unwrap();
                CALLS.fetch_add(1, Ordering::SeqCst);
                VERSION.store(
                    crate::object::layout::function_mutation_version(ptr),
                    Ordering::SeqCst,
                );
                BINDER.store(
                    u64::from(crate::call::bind::function_requires_binder_flag(ptr)),
                    Ordering::SeqCst,
                );
                let result = call_callable1(py, target, MoltObject::from_int(91).bits());
                REENTRY.store(result, Ordering::SeqCst);
                dec_ref_bits(py, result);
                MoltObject::none().bits()
            }
        }
    }

    unsafe fn runtime_function(py: &PyToken<'_>, name: &str, target: *const (), arity: u64) -> u64 {
        let ptr = crate::builtins::functions::alloc_runtime_function_obj(
            py,
            crate::test_named_callable_ref(name, target),
            arity,
        );
        assert!(!ptr.is_null());
        MoltObject::from_ptr(ptr).bits()
    }

    #[test]
    fn function_code_assignment_rejects_opaque_context_identity() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            unsafe {
                let opaque = runtime_function(py, "opaque_code_source", echo as *const (), 0);
                let opaque_ptr = obj_from_bits(opaque).as_ptr().unwrap();
                let context = alloc_tuple(py, &[MoltObject::from_int(7).bits()]);
                assert!(!context.is_null());
                let context_bits = MoltObject::from_ptr(context).bits();
                function_set_closure_bits(
                    py,
                    opaque_ptr,
                    context_bits,
                    FunctionCallAbi::OpaqueContextFirst,
                );
                dec_ref_bits(py, context_bits);
                let opaque_code = ensure_function_code_bits(py, opaque_ptr);

                let target = runtime_function(py, "opaque_code_target", echo as *const (), 1);
                let target_ptr = obj_from_bits(target).as_ptr().unwrap();
                let original_code = ensure_function_code_bits(py, target_ptr);
                let original_fn = function_fn_ptr(target_ptr);
                let original_trampoline = function_trampoline_ptr(target_ptr);
                let original_arity = function_arity(target_ptr);
                let original_call_target = function_call_target_ptr(target_ptr);
                let result = molt_set_attr_generic_attached_body(
                    py,
                    target_ptr,
                    b"__code__".as_ptr(),
                    b"__code__".len() as u64,
                    opaque_code,
                );
                assert!(obj_from_bits(result).is_none());
                assert!(exception_pending(py));
                assert_eq!(function_code_bits(target_ptr), original_code);
                assert_eq!(function_fn_ptr(target_ptr), original_fn);
                assert_eq!(function_trampoline_ptr(target_ptr), original_trampoline);
                assert_eq!(function_arity(target_ptr), original_arity);
                assert_eq!(function_call_target_ptr(target_ptr), original_call_target);
                clear_exception(py);

                dec_ref_bits(py, target);
                dec_ref_bits(py, opaque);
            }
        });
    }

    #[test]
    fn function_code_assignment_retargets_callable_and_projects_code_signature() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            unsafe {
                let replacement =
                    runtime_function(py, "replacement_pair", add_pair as *const (), 2);
                let replacement_ptr = obj_from_bits(replacement).as_ptr().unwrap();
                let first_name = alloc_string(py, b"first");
                let second_name = alloc_string(py, b"second");
                let empty = alloc_tuple(py, &[]);
                assert!(!first_name.is_null() && !second_name.is_null() && !empty.is_null());
                let first_name_bits = MoltObject::from_ptr(first_name).bits();
                let second_name_bits = MoltObject::from_ptr(second_name).bits();
                let empty_bits = MoltObject::from_ptr(empty).bits();
                let replacement_names = alloc_tuple(py, &[first_name_bits, second_name_bits]);
                assert!(!replacement_names.is_null());
                let replacement_names_bits = MoltObject::from_ptr(replacement_names).bits();
                assert!(crate::call::class_init::function_set_attr_name(
                    py,
                    replacement_ptr,
                    crate::NameId::DunderMoltArgNames,
                    replacement_names_bits
                ));
                assert!(crate::call::class_init::function_set_attr_name(
                    py,
                    replacement_ptr,
                    crate::NameId::DunderMoltKwonlyNames,
                    empty_bits
                ));
                let replacement_code = ensure_function_code_bits(py, replacement_ptr);

                let target = runtime_function(py, "replacement_owner", echo as *const (), 1);
                let target_ptr = obj_from_bits(target).as_ptr().unwrap();
                let original_name = alloc_string(py, b"value");
                assert!(!original_name.is_null());
                let original_name_bits = MoltObject::from_ptr(original_name).bits();
                let original_names = alloc_tuple(py, &[original_name_bits]);
                let defaults = alloc_tuple(py, &[MoltObject::from_int(97).bits()]);
                assert!(!original_names.is_null() && !defaults.is_null());
                let original_names_bits = MoltObject::from_ptr(original_names).bits();
                let defaults_bits = MoltObject::from_ptr(defaults).bits();
                assert!(crate::call::class_init::function_set_attr_name(
                    py,
                    target_ptr,
                    crate::NameId::DunderMoltArgNames,
                    original_names_bits
                ));
                assert!(crate::call::class_init::function_set_attr_name(
                    py,
                    target_ptr,
                    crate::NameId::DunderMoltKwonlyNames,
                    empty_bits
                ));
                assert!(crate::call::class_init::function_set_attr_name(
                    py,
                    target_ptr,
                    crate::NameId::DunderDefaults,
                    defaults_bits
                ));

                let result = molt_set_attr_generic_attached_body(
                    py,
                    target_ptr,
                    b"__code__".as_ptr(),
                    b"__code__".len() as u64,
                    replacement_code,
                );
                assert!(obj_from_bits(result).is_none());
                assert!(!exception_pending(py));
                assert_eq!(function_code_bits(target_ptr), replacement_code);
                assert_eq!(
                    function_fn_ptr(target_ptr),
                    function_fn_ptr(replacement_ptr)
                );
                assert_eq!(function_arity(target_ptr), 2);
                assert_eq!(
                    crate::call::function::function_metadata_bits(
                        py,
                        target_ptr,
                        crate::object::function_metadata::FunctionMetadataField::ArgumentNames
                    ),
                    replacement_names_bits
                );
                assert_eq!(
                    crate::call::function::function_metadata_bits(
                        py,
                        target_ptr,
                        crate::object::function_metadata::FunctionMetadataField::Defaults
                    ),
                    defaults_bits
                );

                let called = call_callable1(py, target, MoltObject::from_int(101).bits());
                assert_eq!(obj_from_bits(called).as_int(), Some(198));
                dec_ref_bits(py, called);

                dec_ref_bits(py, target);
                dec_ref_bits(py, replacement);
                for bits in [
                    defaults_bits,
                    original_names_bits,
                    original_name_bits,
                    replacement_names_bits,
                    empty_bits,
                    second_name_bits,
                    first_name_bits,
                ] {
                    dec_ref_bits(py, bits);
                }
            }
        });
    }

    #[test]
    fn function_metadata_set_and_delete_commit_before_finalizer_reentry() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            unsafe {
                let target = runtime_function(py, "metadata_reentry_echo", echo as *const (), 1);
                let target_ptr = obj_from_bits(target).as_ptr().unwrap();
                TARGET.store(target, Ordering::SeqCst);
                let name = dynamic_attr_name_bits(py, b"MetadataFinalizerProbe").unwrap();
                let class = crate::molt_class_new_attached_body(py, name);
                crate::molt_class_set_base_attached_body(py, class, builtin_classes(py).object);
                let class_ptr = obj_from_bits(class).as_ptr().unwrap();
                crate::object::class_finish_definition(py, class_ptr).unwrap();
                let finalizer = runtime_function(
                    py,
                    "metadata_release_observer",
                    observe_metadata_release as *const (),
                    1,
                );
                let del_name = dynamic_attr_name_bits(py, b"__del__").unwrap();
                molt_set_attr_name_attached_body(py, class, del_name, finalizer);
                assert!(!exception_pending(py));

                let mut version = 0;
                let mut calls = 0;
                CALLS.store(0, Ordering::SeqCst);
                for key in [
                    b"__defaults__".as_slice(),
                    b"__kwdefaults__",
                    b"__molt_is_generator__",
                ] {
                    let key_bits = dynamic_attr_name_bits(py, key).unwrap();
                    for delete in [false, true] {
                        let victim = crate::alloc_instance_for_class(py, class_ptr);
                        let value = if key == b"__defaults__" {
                            let tuple = alloc_tuple(py, &[victim]);
                            assert!(!tuple.is_null());
                            dec_ref_bits(py, victim);
                            MoltObject::from_ptr(tuple).bits()
                        } else if key == b"__kwdefaults__" {
                            let dict = alloc_dict_with_pairs(py, &[name, victim]);
                            assert!(!dict.is_null());
                            dec_ref_bits(py, victim);
                            MoltObject::from_ptr(dict).bits()
                        } else {
                            victim
                        };
                        assert!(crate::call::class_init::function_set_attr_bits(
                            py, target_ptr, key_bits, value
                        ));
                        dec_ref_bits(py, value);
                        assert_eq!(CALLS.load(Ordering::SeqCst), calls);
                        if delete {
                            molt_del_attr_name_attached_body(py, target, key_bits);
                        } else {
                            molt_set_attr_name_attached_body(
                                py,
                                target,
                                key_bits,
                                MoltObject::none().bits(),
                            );
                        }
                        assert!(!exception_pending(py));
                        calls += 1;
                        if matches!(key, b"__defaults__" | b"__kwdefaults__") {
                            version += 1;
                        }
                        assert_eq!(CALLS.load(Ordering::SeqCst), calls);
                        assert_eq!(VERSION.load(Ordering::SeqCst), version);
                        assert_eq!(BINDER.load(Ordering::SeqCst), 0);
                        assert_eq!(
                            REENTRY.load(Ordering::SeqCst),
                            MoltObject::from_int(91).bits()
                        );
                    }
                    dec_ref_bits(py, key_bits);
                }
                TARGET.store(0, Ordering::SeqCst);
                for bits in [del_name, finalizer, class, name, target] {
                    dec_ref_bits(py, bits);
                }
            }
        });
    }
}
