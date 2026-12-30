//! Shared builtin member/getset descriptor representation and protocol.
//!
//! Descriptor payloads retain ordinary runtime callable objects. The payload
//! therefore has one portable representation on native and WASM. Six owned
//! reference words retain the owner, metadata and runtime callables; the existing
//! scalar control word packs the flavor and a constructor-sealed operation tag.
//! Callbacks receive the descriptor itself as typed context and decode the tag
//! without allocating names, scanning publication tables or consulting a side
//! registry. No host function pointer is embedded in the object.

use super::*;
use crate::TypeNameForm;
use crate::builtins::functions::native_callable::{NativeCallableKind, NativeCallableSpec};
use crate::builtins::type_names::{class_type_name, full_name_from, object_type_name};
use crate::object::function_metadata::CallableMetadata;
pub(crate) use crate::object::layout::{
    NativeDescriptorFlavor, native_descriptor_deleter_bits, native_descriptor_doc_bits,
    native_descriptor_flavor, native_descriptor_getter_bits, native_descriptor_name_bits,
    native_descriptor_owner_bits, native_descriptor_setter_bits,
};
use crate::object::native_base;
use crate::{BuiltinExc, NameId};
use crate::{TYPE_ID_MODULE, call_callable3};
use molt_codegen_abi::{
    ContextProperty, IoOperation, NativeDescriptorFamily, NativeDescriptorSelectorWire,
    NumericMember, PartialMember, SentinelMember, WrapperMemberSelector,
};
use molt_cpython_abi::api::typeobj::TypeAttributeField;
use molt_obj_model::ExceptionAttributeField;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum NativeDescriptorSelector {
    NoSelector,
    StructSequence(u32),
    Callable(CallableMetadata),
    RootMetadata(TypeAttributeField),
    Exception(ExceptionAttributeField),
    Wrapper(WrapperMemberSelector),
    Numeric(NumericMember),
    Io(IoOperation),
    Partial(PartialMember),
    Sentinel(SentinelMember),
    Typing(molt_codegen_abi::TypingMember),
    Template(molt_codegen_abi::TemplateMember),
    Context(ContextProperty),
}

impl NativeDescriptorSelector {
    pub(crate) const fn wire(self) -> NativeDescriptorSelectorWire {
        use NativeDescriptorFamily as Family;
        let (family, code) = match self {
            Self::NoSelector => (Family::NoSelector, 0),
            Self::StructSequence(index) => (Family::StructSequence, index),
            Self::Callable(field) => (Family::Callable, field.operation()),
            Self::RootMetadata(field) => (Family::RootMetadata, field as u32),
            Self::Exception(field) => (Family::Exception, field.operation()),
            Self::Wrapper(field) => (Family::Wrapper, field as u32),
            Self::Numeric(field) => (Family::Numeric, field as u32),
            Self::Io(field) => (Family::Io, field as u32),
            Self::Partial(field) => (Family::Partial, field as u32),
            Self::Typing(field) => (Family::Typing, field as u32),
            Self::Template(field) => (Family::Template, field as u32),
            Self::Sentinel(field) => (Family::Sentinel, field as u32),
            Self::Context(field) => (Family::Context, field as u32),
        };
        NativeDescriptorSelectorWire { family, code }
    }

    pub(crate) fn from_wire(wire: NativeDescriptorSelectorWire) -> Option<Self> {
        use NativeDescriptorFamily as Family;
        let code = wire.code;
        Some(match wire.family {
            Family::NoSelector if code == 0 => Self::NoSelector,
            Family::NoSelector => return None,
            Family::StructSequence => Self::StructSequence(code),
            Family::Callable => Self::Callable(CallableMetadata::from_operation(code)?),
            Family::RootMetadata => Self::RootMetadata(TypeAttributeField::from_abi(code)?),
            Family::Exception => Self::Exception(ExceptionAttributeField::from_operation(code)?),
            Family::Wrapper => Self::Wrapper(WrapperMemberSelector::from_abi(code)?),
            Family::Numeric => Self::Numeric(NumericMember::from_abi(code)?),
            Family::Io => Self::Io(IoOperation::from_abi(code)?),
            Family::Partial => Self::Partial(PartialMember::from_abi(code)?),
            Family::Typing => Self::Typing(molt_codegen_abi::TypingMember::from_abi(code)?),
            Family::Template => Self::Template(molt_codegen_abi::TemplateMember::from_abi(code)?),
            Family::Sentinel => Self::Sentinel(SentinelMember::from_abi(code)?),
            Family::Context => Self::Context(ContextProperty::from_abi(code)?),
        })
    }
}

#[derive(Clone, Copy)]
pub(crate) struct NativeDescriptorSpec {
    pub(crate) flavor: NativeDescriptorFlavor,
    pub(crate) operation: NativeDescriptorSelector,
    pub(crate) owner: u64,
    pub(crate) name: u64,
    pub(crate) doc: u64,
    pub(crate) getter: u64,
    pub(crate) setter: u64,
    pub(crate) deleter: u64,
}

fn descriptor_type_name(flavor: NativeDescriptorFlavor) -> &'static str {
    match flavor {
        NativeDescriptorFlavor::Member
        | NativeDescriptorFlavor::ManagedSlot
        | NativeDescriptorFlavor::CallableMember => "member_descriptor",
        NativeDescriptorFlavor::GetSet
        | NativeDescriptorFlavor::InstanceDictionary
        | NativeDescriptorFlavor::InstanceWeakref
        | NativeDescriptorFlavor::CallableGetSet
        | NativeDescriptorFlavor::RootMetadata => "getset_descriptor",
    }
}

fn build_descriptor_class(py: &PyToken<'_>, flavor: NativeDescriptorFlavor, name: &str) -> u64 {
    let name_ptr = alloc_string(py, name.as_bytes());
    if name_ptr.is_null() {
        return 0;
    }
    let name_bits = MoltObject::from_ptr(name_ptr).bits();
    let class_ptr = alloc_class_obj(py, name_bits);
    dec_ref_bits(py, name_bits);
    if class_ptr.is_null() {
        return 0;
    }
    let class = MoltObject::from_ptr(class_ptr).bits();
    unsafe {
        crate::object::class_storage::class_declare_native_slots(
            class_ptr,
            crate::object::class_storage::ClassSlotPolicy::default(),
        );
        crate::object::class_storage::class_declare(
            class_ptr,
            crate::object::class_storage::ClassDeclaration::NativeState,
        );
    };
    let builtins = builtin_classes(py);
    if !unsafe {
        crate::object::object_init_class_edge_unpublished(
            py,
            class_ptr,
            builtins.type_obj,
            ClassEdgeOwnership::Owned,
        )
    } {
        return runtime_class_init_failed(py, class, descriptor_type_name(flavor));
    }
    let base_result = molt_class_set_base_attached_body(py, class, builtins.object);
    dec_ref_bits(py, base_result);
    if exception_pending(py) {
        return runtime_class_init_failed(py, class, descriptor_type_name(flavor));
    }

    let get = crate::builtins::methods::builtin_variadic_func_bits(
        py,
        NativeCallableSpec::declared(
            NativeCallableKind::WrapperDescriptor,
            class,
            crate::NameId::DunderGet,
        ),
        fn_ref!(molt_native_descriptor_get),
    );
    let set = crate::builtins::methods::builtin_variadic_func_bits(
        py,
        NativeCallableSpec::declared(
            NativeCallableKind::WrapperDescriptor,
            class,
            crate::NameId::DunderSet,
        ),
        fn_ref!(molt_native_descriptor_set),
    );
    let delete = crate::builtins::methods::builtin_variadic_func_bits(
        py,
        NativeCallableSpec::declared(
            NativeCallableKind::WrapperDescriptor,
            class,
            crate::NameId::DunderDelete,
        ),
        fn_ref!(molt_native_descriptor_delete),
    );
    let repr = crate::builtins::methods::builtin_func_bits(
        py,
        NativeCallableSpec::declared(
            NativeCallableKind::WrapperDescriptor,
            class,
            crate::NameId::DunderRepr,
        ),
        fn_ref!(molt_native_descriptor_repr),
        1,
    );
    let reduce = crate::builtins::methods::builtin_func_bits(
        py,
        NativeCallableSpec::declared(
            NativeCallableKind::MethodDescriptor,
            class,
            crate::NameId::DunderReduce,
        ),
        fn_ref!(molt_native_descriptor_reduce),
        1,
    );
    if [get, set, delete, repr, reduce]
        .into_iter()
        .any(|bits| bits == 0 || exception_pending(py))
    {
        return runtime_class_init_failed(py, class, descriptor_type_name(flavor));
    }
    let dict_bits = unsafe { class_dict_bits(class_ptr) };
    let Some(dict) = obj_from_bits(dict_bits).as_ptr() else {
        return runtime_class_init_failed(py, class, descriptor_type_name(flavor));
    };
    let module_ptr = alloc_string(py, b"builtins");
    if module_ptr.is_null() {
        return runtime_class_init_failed(py, class, descriptor_type_name(flavor));
    }
    let module = MoltObject::from_ptr(module_ptr).bits();
    let complete = set_class_method(py, dict, NameId::DunderModule, module)
        && set_class_method(py, dict, NameId::DunderGet, get)
        && set_class_method(py, dict, NameId::DunderSet, set)
        && set_class_method(py, dict, NameId::DunderDelete, delete)
        && set_class_method(py, dict, NameId::DunderRepr, repr)
        && set_class_method(py, dict, NameId::DunderReduce, reduce);
    dec_ref_bits(py, module);
    if !complete
        || unsafe { crate::object::class_finish_definition(py, class_ptr) }.is_err()
        || !unsafe {
            crate::object::class_storage::ClassSemanticPolicy::static_type(false)
                .apply(py, class_ptr)
        }
    {
        return runtime_class_init_failed(py, class, descriptor_type_name(flavor));
    }
    class
}

pub(crate) fn member_descriptor_class(py: &PyToken<'_>) -> u64 {
    init_atomic_bits(py, &types_state(py).member_descriptor_class, || {
        build_descriptor_class(py, NativeDescriptorFlavor::Member, "member_descriptor")
    })
}

pub(crate) fn getset_descriptor_class(py: &PyToken<'_>) -> u64 {
    init_atomic_bits(py, &types_state(py).getset_descriptor_class, || {
        build_descriptor_class(py, NativeDescriptorFlavor::GetSet, "getset_descriptor")
    })
}

pub(crate) fn native_descriptor_class(py: &PyToken<'_>, flavor: NativeDescriptorFlavor) -> u64 {
    match flavor {
        NativeDescriptorFlavor::Member
        | NativeDescriptorFlavor::ManagedSlot
        | NativeDescriptorFlavor::CallableMember => member_descriptor_class(py),
        NativeDescriptorFlavor::GetSet
        | NativeDescriptorFlavor::InstanceDictionary
        | NativeDescriptorFlavor::InstanceWeakref
        | NativeDescriptorFlavor::CallableGetSet
        | NativeDescriptorFlavor::RootMetadata => getset_descriptor_class(py),
    }
}

/// The runtime functions behind one attribute.
#[derive(Clone, Copy)]
pub(crate) struct AttributeCallbacks {
    pub(crate) getter: crate::builtins::functions::RuntimeCallableRef,
    /// The setter and the deleter. Absent for a read-only attribute.
    pub(crate) writers: Option<[crate::builtins::functions::RuntimeCallableRef; 2]>,
}

/// A `PyMemberDef` or a `PyGetSetDef`. Its getter reads `operation`.
#[derive(Clone, Copy)]
pub(crate) struct NativeAttribute {
    pub(crate) name: NameId,
    pub(crate) flavor: NativeDescriptorFlavor,
    pub(crate) operation: NativeDescriptorSelector,
    pub(crate) doc: Option<&'static str>,
    pub(crate) callbacks: AttributeCallbacks,
}

/// Publishes a read-only attribute that `getter` computes.
pub(crate) fn publish_getter(
    py: &PyToken<'_>,
    owner: u64,
    dict: *mut u8,
    name: NameId,
    getter: crate::builtins::functions::RuntimeCallableRef,
) -> bool {
    publish_attribute(
        py,
        owner,
        dict,
        NativeAttribute {
            name,
            flavor: NativeDescriptorFlavor::GetSet,
            operation: NativeDescriptorSelector::NoSelector,
            doc: None,
            callbacks: AttributeCallbacks {
                getter,
                writers: None,
            },
        },
    )
}

pub(crate) fn publish_attribute(
    py: &PyToken<'_>,
    owner: u64,
    dict: *mut u8,
    attribute: NativeAttribute,
) -> bool {
    use crate::state::names::RuntimeName;
    let NativeAttribute {
        name,
        flavor,
        operation,
        doc,
        callbacks,
    } = attribute;
    let own = |bits| unsafe {
        molt_runtime_core::OwnedRuntimeValue::from_owned_bits(py.core_token(), bits)
    };
    let absent = || own(MoltObject::none().bits());
    let doc = match doc.map(|doc| alloc_string(py, doc.as_bytes())) {
        Some(doc) if doc.is_null() => return false,
        Some(doc) => own(MoltObject::from_ptr(doc).bits()),
        None => absent(),
    };
    let function = |callable, arity| {
        let bits = crate::builtins::methods::alloc_builtin_function(py, callable, arity);
        (bits != 0 && !exception_pending(py)).then(|| own(bits))
    };
    let Some(getter) = function(callbacks.getter, 2) else {
        return false;
    };
    let (setter, deleter) = match callbacks.writers {
        None => (absent(), absent()),
        Some([setter, deleter]) => {
            let Some(setter) = function(setter, 3) else {
                return false;
            };
            let Some(deleter) = function(deleter, 2) else {
                return false;
            };
            (setter, deleter)
        }
    };
    let key = name.bits(py);
    if key == 0 {
        return false;
    }
    let descriptor = alloc_native_descriptor(
        py,
        NativeDescriptorSpec {
            flavor,
            operation,
            owner,
            name: key,
            doc: doc.bits(),
            getter: getter.bits(),
            setter: setter.bits(),
            deleter: deleter.bits(),
        },
    );
    if exception_pending(py) {
        return false;
    }
    let descriptor = own(descriptor);
    set_class_method(py, dict, name, descriptor.bits())
}

/// Construct an immutable descriptor from already-materialized runtime
/// callables. None is the only absent-callback sentinel; raw zero is rejected.
pub(crate) fn alloc_native_descriptor(py: &PyToken<'_>, spec: NativeDescriptorSpec) -> u64 {
    let Some(owner_ptr) = obj_from_bits(spec.owner).as_ptr() else {
        return raise_exception::<_>(
            py,
            BuiltinExc::SystemError,
            "native descriptor owner is not a type",
        );
    };
    if unsafe { object_type_id(owner_ptr) } != TYPE_ID_TYPE {
        return raise_exception::<_>(
            py,
            BuiltinExc::SystemError,
            "native descriptor owner is not a type",
        );
    }
    let Some(name_ptr) = obj_from_bits(spec.name).as_ptr() else {
        return raise_exception::<_>(
            py,
            BuiltinExc::SystemError,
            "native descriptor name is not a string",
        );
    };
    if unsafe { object_type_id(name_ptr) } != TYPE_ID_STRING {
        return raise_exception::<_>(
            py,
            BuiltinExc::SystemError,
            "native descriptor name is not a string",
        );
    }
    let doc = obj_from_bits(spec.doc);
    if !doc.is_none()
        && doc
            .as_ptr()
            .is_none_or(|ptr| unsafe { object_type_id(ptr) } != TYPE_ID_STRING)
    {
        return raise_exception::<_>(
            py,
            BuiltinExc::SystemError,
            "native descriptor documentation is not str or None",
        );
    }
    for (role, callback) in [
        ("getter", spec.getter),
        ("setter", spec.setter),
        ("deleter", spec.deleter),
    ] {
        if callback == 0 {
            return raise_exception::<_>(
                py,
                BuiltinExc::SystemError,
                &format!("native descriptor {role} is raw zero"),
            );
        }
        if !obj_from_bits(callback).is_none()
            && !crate::builtins::callable::is_callable_impl(py, callback)
        {
            return raise_exception::<_>(
                py,
                BuiltinExc::SystemError,
                &format!("native descriptor {role} is not callable or None"),
            );
        }
    }
    let class = native_descriptor_class(py, spec.flavor);
    if class == 0 || exception_pending(py) {
        return MoltObject::none().bits();
    }
    let ptr = crate::object::builders::alloc_native_descriptor_obj(
        py,
        class,
        crate::builtins::types::NativeDescriptorSpec {
            flavor: spec.flavor,
            operation: spec.operation,
            owner: spec.owner,
            name: spec.name,
            doc: spec.doc,
            getter: spec.getter,
            setter: spec.setter,
            deleter: spec.deleter,
        },
    );
    if ptr.is_null() {
        if !exception_pending(py) {
            return raise_exception::<_>(
                py,
                BuiltinExc::MemoryError,
                "native descriptor allocation failed",
            );
        }
        MoltObject::none().bits()
    } else {
        MoltObject::from_ptr(ptr).bits()
    }
}

struct DescriptorInputs<'a, 'py, const N: usize> {
    py: &'a PyToken<'py>,
    bits: [u64; N],
}

impl<'a, 'py, const N: usize> DescriptorInputs<'a, 'py, N> {
    fn new(py: &'a PyToken<'py>, bits: [u64; N]) -> Self {
        for value in bits {
            inc_ref_bits(py, value);
        }
        Self { py, bits }
    }
}

impl<const N: usize> Drop for DescriptorInputs<'_, '_, N> {
    fn drop(&mut self) {
        for value in self.bits {
            dec_ref_bits(self.py, value);
        }
    }
}

fn descriptor_ptr(
    py: &PyToken<'_>,
    descriptor: u64,
    method: &str,
) -> Option<(*mut u8, NativeDescriptorFlavor)> {
    let Some(ptr) = obj_from_bits(descriptor).as_ptr() else {
        return raise_exception::<_>(
            py,
            BuiltinExc::TypeError,
            &format!("descriptor '{method}' requires a native descriptor object"),
        );
    };
    let Some(flavor) = (unsafe { native_descriptor_flavor(ptr) }) else {
        return raise_exception::<_>(
            py,
            BuiltinExc::TypeError,
            &format!("descriptor '{method}' requires a native descriptor object"),
        );
    };
    let expected_class = native_descriptor_class(py, flavor);
    if expected_class == 0 {
        return None;
    }
    if unsafe { object_class_bits(ptr) } != expected_class {
        return raise_exception::<_>(
            py,
            BuiltinExc::SystemError,
            &format!(
                "{} object has an inconsistent native descriptor class edge",
                descriptor_type_name(flavor),
            ),
        );
    }
    Some((ptr, flavor))
}

unsafe fn descriptor_text(py: &PyToken<'_>, ptr: *mut u8) -> (String, String) {
    let name = string_obj_to_owned(obj_from_bits(unsafe { native_descriptor_name_bits(ptr) }))
        .unwrap_or_else(|| "?".to_owned());
    let owner = class_type_name(py, TypeNameForm::TpName, unsafe {
        native_descriptor_owner_bits(ptr)
    });
    (name, owner)
}

/// CPython 3.15 `subtype_dict` and `subtype_getweakref`: the common getset is
/// declared on `object`, which admits every receiver, so the accessor checks
/// the receiver type's own capability. A per-class descriptor's receiver check
/// already implies it.
unsafe fn shared_capability_admits(
    py: &PyToken<'_>,
    ptr: *mut u8,
    flavor: NativeDescriptorFlavor,
    instance: u64,
) -> bool {
    if unsafe { native_descriptor_owner_bits(ptr) } != builtin_classes(py).object {
        return true;
    }
    let (admitted, message) = match flavor {
        NativeDescriptorFlavor::InstanceDictionary => {
            let class = type_of_bits(py, instance);
            let object = obj_from_bits(instance).as_ptr();
            let admitted = match object.and_then(|object| unsafe { native_base::object(object) }) {
                Some(object) => unsafe { native_base::has_dictionary(object) },
                None => obj_from_bits(class).as_ptr().is_some_and(|class| unsafe {
                    object_type_id(class) == TYPE_ID_TYPE
                        && crate::builtins::attr::class_slots_info(py, class)
                            .is_some_and(|info| info.allows_dict)
                }),
            };
            (admitted, "This object has no __dict__")
        }
        NativeDescriptorFlavor::InstanceWeakref => (
            crate::object::weakref::object_supports_weakrefs(py, instance),
            "This object has no __weakref__",
        ),
        _ => return true,
    };
    if !admitted {
        raise_exception::<()>(py, BuiltinExc::AttributeError, message);
    }
    admitted
}

/// CPython 3.15 `descr_repr`: a descriptor declared on `object` names no owner.
pub(crate) fn descriptor_repr_names_owner(py: &PyToken<'_>, owner: u64) -> bool {
    owner != builtin_classes(py).object
        || !crate::object::ops_sys::runtime_target_at_least(py, 3, 15)
}

unsafe fn validate_receiver(py: &PyToken<'_>, ptr: *mut u8, instance: u64) -> bool {
    let owner = unsafe { native_descriptor_owner_bits(ptr) };
    match unsafe { crate::object::class_layout::try_is_real_instance(py, instance, owner) } {
        Ok(true) => return true,
        Err(()) => {
            crate::cpython_abi_hooks::propagate_native_failure(py, "native descriptor admission");
            return false;
        }
        Ok(false) => {}
    }
    let (name, owner_name) = unsafe { descriptor_text(py, ptr) };
    raise_exception::<bool>(
        py,
        BuiltinExc::TypeError,
        &format!(
            "descriptor '{name}' for '{owner_name}' objects doesn't apply to a '{}' object",
            object_type_name(py, TypeNameForm::TpName100, instance),
        ),
    )
}

/// A managed descriptor addresses the declaring class's immutable physical row.
/// Receiver admission uses the real class edge, never __class__ spoofing or
/// metaclass __instancecheck__ callbacks before reading object storage.
/// Resolve the declaring class's canonical row without using the receiver's
/// visible name map. Dataclass preparation and descriptor access share this
/// identity, so an ancestor and a same-name child slot cannot collapse.
pub(crate) unsafe fn managed_slot_field(
    py: &PyToken<'_>,
    descriptor: u64,
) -> Option<crate::object::class_layout::ClassField> {
    unsafe {
        let descriptor = obj_from_bits(descriptor).as_ptr()?;
        if object_type_id(descriptor) != crate::TYPE_ID_NATIVE_DESCRIPTOR
            || native_descriptor_flavor(descriptor) != Some(NativeDescriptorFlavor::ManagedSlot)
        {
            return None;
        }
        let owner = obj_from_bits(native_descriptor_owner_bits(descriptor)).as_ptr()?;
        let name = native_descriptor_name_bits(descriptor);
        let offset = crate::builtins::attr::class_own_slot_field_offset(py, owner, name)?;
        crate::object::class_layout::field_at_offset(owner, offset)
            .filter(|field| field.kind.is_declared_slot())
    }
}

unsafe fn managed_slot_location(
    py: &PyToken<'_>,
    descriptor: *mut u8,
    instance: u64,
) -> Option<(*mut u8, usize)> {
    unsafe {
        let owner = native_descriptor_owner_bits(descriptor);
        let instance_ptr = obj_from_bits(instance).as_ptr();
        let actual = instance_ptr.map_or(0, |ptr| object_class_bits(ptr));
        let admitted = if instance_ptr.is_some_and(|ptr| native_base::object(ptr).is_some()) {
            crate::object::class_layout::is_real_instance(py, instance, owner)
        } else {
            actual != 0 && crate::object::class_layout::is_real_subtype(py, actual, owner)
        };
        if !admitted {
            let (name, owner_name) = descriptor_text(py, descriptor);
            raise_exception::<()>(
                py,
                BuiltinExc::TypeError,
                &format!(
                    "descriptor '{name}' for '{owner_name}' objects doesn't apply to a '{}' object",
                    object_type_name(py, TypeNameForm::TpName100, instance),
                ),
            );
            return None;
        }
        let object = instance_ptr.unwrap();
        if let Some(field) = managed_slot_field(py, MoltObject::from_ptr(descriptor).bits()) {
            return Some((object, field.offset));
        }

        raise_exception::<()>(
            py,
            BuiltinExc::SystemError,
            "managed slot is absent from its physical layout",
        );
        None
    }
}

unsafe fn managed_slot_missing(py: &PyToken<'_>, descriptor: *mut u8, instance: u64) -> u64 {
    let (name, _) = unsafe { descriptor_text(py, descriptor) };
    crate::builtins::attr::attr_error_with_obj(
        py,
        object_type_name(
            py,
            full_name_from(py, 13, TypeNameForm::TpName200),
            instance,
        ),
        &name,
        instance,
    )
}

unsafe fn managed_slot_get(
    py: &PyToken<'_>,
    descriptor: *mut u8,
    instance: u64,
) -> Result<u64, ()> {
    unsafe {
        let (object, offset) = managed_slot_location(py, descriptor, instance).ok_or(())?;
        if let Some(object) = native_base::object(object) {
            let owner = crate::ptr_from_bits(native_descriptor_owner_bits(descriptor));
            return native_base::slot_get(py, object, owner, offset)?.ok_or_else(|| {
                managed_slot_missing(py, descriptor, instance);
            });
        }
        let value = crate::object_field_get_ptr_raw(py, object, offset)?;
        if crate::is_missing_bits(py, value) {
            dec_ref_bits(py, value);
            managed_slot_missing(py, descriptor, instance);
            Err(())
        } else {
            Ok(value)
        }
    }
}

unsafe fn managed_slot_mutate(
    py: &PyToken<'_>,
    descriptor: *mut u8,
    instance: u64,
    value: Option<u64>,
) -> Result<(), ()> {
    unsafe {
        let (object, offset) = managed_slot_location(py, descriptor, instance).ok_or(())?;
        if let Some(object) = native_base::object(object) {
            let owner = crate::ptr_from_bits(native_descriptor_owner_bits(descriptor));
            let held = native_base::slot_replace(py, object, owner, offset, value)?;
            if value.is_none() && !held {
                managed_slot_missing(py, descriptor, instance);
                return Err(());
            }
            return Ok(());
        }
        if let Some(value) = value {
            crate::object_field_set_ptr_raw(py, object, offset, value)
        } else if crate::object::accessors::object_field_delete_ptr_raw(py, object, offset)? {
            Ok(())
        } else {
            managed_slot_missing(py, descriptor, instance);
            Err(())
        }
    }
}

unsafe fn missing_accessor(
    py: &PyToken<'_>,
    ptr: *mut u8,
    flavor: NativeDescriptorFlavor,
    readable: bool,
) -> u64 {
    if flavor == NativeDescriptorFlavor::Member && !readable {
        return raise_exception::<_>(py, BuiltinExc::AttributeError, "readonly attribute");
    }
    let (name, owner) = unsafe { descriptor_text(py, ptr) };
    let operation = if readable { "readable" } else { "writable" };
    raise_exception::<_>(
        py,
        BuiltinExc::AttributeError,
        &format!("attribute '{name}' of '{owner}' objects is not {operation}"),
    )
}

pub(crate) unsafe fn native_descriptor_get(
    py: &PyToken<'_>,
    descriptor: u64,
    instance: Option<u64>,
    owner: Option<u64>,
) -> Result<u64, ()> {
    let (ptr, flavor) = descriptor_ptr(py, descriptor, NameId::DunderGet.as_str()).ok_or(())?;
    let Some(instance) = instance else {
        if owner.is_none() {
            raise_exception::<()>(py, BuiltinExc::TypeError, "__get__(None, None) is invalid");
            return Err(());
        }
        inc_ref_bits(py, descriptor);
        return Ok(descriptor);
    };
    if flavor == NativeDescriptorFlavor::ManagedSlot {
        let _inputs = DescriptorInputs::new(py, [descriptor, instance]);
        return unsafe { managed_slot_get(py, ptr, instance) };
    }
    if !unsafe { validate_receiver(py, ptr, instance) }
        || !unsafe { shared_capability_admits(py, ptr, flavor, instance) }
    {
        return Err(());
    }
    if flavor == NativeDescriptorFlavor::InstanceDictionary {
        let _inputs = DescriptorInputs::new(py, [descriptor, instance]);
        let Some(object) = obj_from_bits(instance).as_ptr() else {
            raise_exception::<()>(
                py,
                BuiltinExc::AttributeError,
                "object has no instance dictionary",
            );
            return Err(());
        };
        if let Some(object) = unsafe { native_base::object(object) } {
            return unsafe { native_base::dictionary(py, object) };
        }
        let value = unsafe { crate::object::field_storage::materialize(py, object) }.ok_or(())?;
        inc_ref_bits(py, value);
        return Ok(value);
    }
    if flavor == NativeDescriptorFlavor::InstanceWeakref {
        // CPython's subtype_getweakref: the first weak reference, or None.
        // The setter is absent, so writes and deletes are not writable.
        let _inputs = DescriptorInputs::new(py, [descriptor, instance]);
        return Ok(crate::object::weakref::weakref_head_for_target(
            py, instance,
        ));
    }
    if matches!(
        flavor,
        NativeDescriptorFlavor::CallableGetSet | NativeDescriptorFlavor::CallableMember
    ) {
        let _inputs = DescriptorInputs::new(py, [descriptor, instance]);
        let Some(NativeDescriptorSelector::Callable(field)) =
            (unsafe { crate::object::layout::native_descriptor_operation(ptr) })
        else {
            raise_exception::<()>(
                py,
                BuiltinExc::SystemError,
                "invalid callable metadata operation",
            );
            return Err(());
        };
        let Some(object) = obj_from_bits(instance).as_ptr() else {
            raise_exception::<()>(
                py,
                BuiltinExc::TypeError,
                "callable metadata requires a heap receiver",
            );
            return Err(());
        };
        return match unsafe {
            crate::builtins::attributes::callable_metadata::read(py, object, field)
        }? {
            Some(value) => Ok(value),
            None => {
                raise_exception::<()>(py, BuiltinExc::AttributeError, field.name());
                Err(())
            }
        };
    }
    if flavor == NativeDescriptorFlavor::RootMetadata {
        let _inputs = DescriptorInputs::new(py, [descriptor, instance]);
        let Some(NativeDescriptorSelector::RootMetadata(field)) =
            (unsafe { crate::object::layout::native_descriptor_operation(ptr) })
        else {
            raise_exception::<()>(
                py,
                BuiltinExc::SystemError,
                "invalid root metadata operation",
            );
            return Err(());
        };
        return unsafe { crate::builtins::attributes::type_metadata::read(py, instance, field) };
    }
    let getter = unsafe { native_descriptor_getter_bits(ptr) };
    if obj_from_bits(getter).is_none() {
        unsafe { missing_accessor(py, ptr, flavor, true) };
        return Err(());
    }
    let _inputs = DescriptorInputs::new(py, [descriptor, instance, getter]);
    let value = unsafe { call_callable2(py, getter, descriptor, instance) };
    if exception_pending(py) {
        dec_ref_bits(py, value);
        Err(())
    } else {
        Ok(value)
    }
}

pub(crate) unsafe fn native_descriptor_mutate(
    py: &PyToken<'_>,
    descriptor: u64,
    instance: u64,
    value: Option<u64>,
) -> Result<(), ()> {
    let method = if value.is_some() {
        NameId::DunderSet
    } else {
        NameId::DunderDelete
    };
    let (ptr, flavor) = descriptor_ptr(py, descriptor, method.as_str()).ok_or(())?;
    if flavor == NativeDescriptorFlavor::ManagedSlot {
        let _inputs = DescriptorInputs::new(
            py,
            [
                descriptor,
                instance,
                value.unwrap_or(MoltObject::none().bits()),
            ],
        );
        return unsafe { managed_slot_mutate(py, ptr, instance, value) };
    }
    if !unsafe { validate_receiver(py, ptr, instance) } {
        return Err(());
    }
    if flavor == NativeDescriptorFlavor::InstanceDictionary
        && !unsafe { shared_capability_admits(py, ptr, flavor, instance) }
    {
        return Err(());
    }
    if flavor == NativeDescriptorFlavor::InstanceDictionary {
        let _inputs = DescriptorInputs::new(
            py,
            [
                descriptor,
                instance,
                value.unwrap_or(MoltObject::none().bits()),
            ],
        );
        let Some(object) = obj_from_bits(instance).as_ptr() else {
            raise_exception::<()>(
                py,
                BuiltinExc::AttributeError,
                "object has no instance dictionary",
            );
            return Err(());
        };
        if unsafe { object_type_id(object) } == TYPE_ID_MODULE {
            raise_exception::<()>(py, BuiltinExc::AttributeError, "readonly attribute");
            return Err(());
        }
        if let Some(object) = unsafe { native_base::object(object) } {
            return unsafe { native_base::replace_dictionary(py, object, value) };
        }
        return unsafe { crate::object::field_storage::replace_dictionary(py, object, value) };
    }
    if matches!(
        flavor,
        NativeDescriptorFlavor::CallableGetSet | NativeDescriptorFlavor::CallableMember
    ) {
        let _inputs = DescriptorInputs::new(
            py,
            [
                descriptor,
                instance,
                value.unwrap_or(MoltObject::none().bits()),
            ],
        );
        let Some(NativeDescriptorSelector::Callable(field)) =
            (unsafe { crate::object::layout::native_descriptor_operation(ptr) })
        else {
            raise_exception::<()>(
                py,
                BuiltinExc::SystemError,
                "invalid callable metadata operation",
            );
            return Err(());
        };
        let Some(object) = obj_from_bits(instance).as_ptr() else {
            raise_exception::<()>(
                py,
                BuiltinExc::TypeError,
                "callable metadata requires a heap receiver",
            );
            return Err(());
        };
        return unsafe {
            crate::builtins::attributes::callable_metadata::write(py, object, field, value)
        };
    }
    if flavor == NativeDescriptorFlavor::RootMetadata {
        let _inputs = DescriptorInputs::new(
            py,
            [
                descriptor,
                instance,
                value.unwrap_or(MoltObject::none().bits()),
            ],
        );
        let Some(NativeDescriptorSelector::RootMetadata(field)) =
            (unsafe { crate::object::layout::native_descriptor_operation(ptr) })
        else {
            raise_exception::<()>(
                py,
                BuiltinExc::SystemError,
                "invalid root metadata operation",
            );
            return Err(());
        };
        return unsafe {
            crate::builtins::attributes::type_metadata::write(py, instance, field, value)
        };
    }
    let callback = if value.is_some() {
        unsafe { native_descriptor_setter_bits(ptr) }
    } else {
        unsafe { native_descriptor_deleter_bits(ptr) }
    };
    if obj_from_bits(callback).is_none() {
        unsafe { missing_accessor(py, ptr, flavor, false) };
        return Err(());
    }
    let _inputs = DescriptorInputs::new(
        py,
        [
            descriptor,
            instance,
            value.unwrap_or(MoltObject::none().bits()),
            callback,
        ],
    );
    let result = if let Some(value) = value {
        unsafe { call_callable3(py, callback, descriptor, instance, value) }
    } else {
        unsafe { call_callable2(py, callback, descriptor, instance) }
    };
    let failed = exception_pending(py);
    crate::call::discard_owned_call_result(py, result);
    if failed { Err(()) } else { Ok(()) }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NativeDescriptorMetadata {
    Name,
    Qualname,
    Owner,
    Doc,
}

unsafe fn native_descriptor_qualname_from_ptr(py: &PyToken<'_>, ptr: *mut u8) -> u64 {
    let owner = unsafe { native_descriptor_owner_bits(ptr) };
    let owner_qualname = obj_from_bits(owner)
        .as_ptr()
        .and_then(|owner_ptr| {
            string_obj_to_owned(obj_from_bits(unsafe {
                crate::object::layout::class_qualname_bits(owner_ptr)
            }))
        })
        .unwrap_or_else(|| class_type_name(py, TypeNameForm::ShortName, owner));
    let name = string_obj_to_owned(obj_from_bits(unsafe { native_descriptor_name_bits(ptr) }))
        .unwrap_or_else(|| "?".to_owned());
    let qualname = format!("{owner_qualname}.{name}");
    let value = alloc_string(py, qualname.as_bytes());
    if value.is_null() {
        MoltObject::none().bits()
    } else {
        MoltObject::from_ptr(value).bits()
    }
}

/// Return one immutable descriptor metadata field as an owned runtime value.
/// Attribute routing chooses the field; this representation layer never
/// classifies wrapper or numeric attribute names.
pub(crate) unsafe fn native_descriptor_metadata(
    py: &PyToken<'_>,
    descriptor: u64,
    field: NativeDescriptorMetadata,
) -> Result<u64, ()> {
    let Some((ptr, _)) = descriptor_ptr(py, descriptor, "metadata") else {
        return Err(());
    };
    let value = match field {
        NativeDescriptorMetadata::Name => unsafe { native_descriptor_name_bits(ptr) },
        NativeDescriptorMetadata::Qualname => {
            let value = unsafe { native_descriptor_qualname_from_ptr(py, ptr) };
            return if obj_from_bits(value).is_none() {
                Err(())
            } else {
                Ok(value)
            };
        }
        NativeDescriptorMetadata::Owner => unsafe { native_descriptor_owner_bits(ptr) },
        NativeDescriptorMetadata::Doc => unsafe { native_descriptor_doc_bits(ptr) },
    };
    inc_ref_bits(py, value);
    Ok(value)
}

/// CPython-style stable representation of member and getset descriptors.
pub(crate) unsafe fn native_descriptor_repr(py: &PyToken<'_>, descriptor: u64) -> u64 {
    let Some((ptr, flavor)) = descriptor_ptr(py, descriptor, NameId::DunderRepr.as_str()) else {
        return MoltObject::none().bits();
    };
    let (name, owner) = unsafe { descriptor_text(py, ptr) };
    let names_owner = descriptor_repr_names_owner(py, unsafe { native_descriptor_owner_bits(ptr) });
    let label = match flavor {
        NativeDescriptorFlavor::Member
        | NativeDescriptorFlavor::ManagedSlot
        | NativeDescriptorFlavor::CallableMember => "member",
        NativeDescriptorFlavor::GetSet
        | NativeDescriptorFlavor::InstanceDictionary
        | NativeDescriptorFlavor::InstanceWeakref
        | NativeDescriptorFlavor::CallableGetSet
        | NativeDescriptorFlavor::RootMetadata => "attribute",
    };
    let text = if names_owner {
        format!("<{label} '{name}' of '{owner}' objects>")
    } else {
        format!("<{label} '{name}'>")
    };
    let value = alloc_string(py, text.as_bytes());
    if value.is_null() {
        MoltObject::none().bits()
    } else {
        MoltObject::from_ptr(value).bits()
    }
}

/// CPython's descriptor reducer resolves getattr through the active builtins
/// namespace (_PyEval_GetBuiltin), preserving mapping failures and converting
/// only an absent key to AttributeError. The descriptor owns its original type.
pub(crate) unsafe fn native_descriptor_reduce(py: &PyToken<'_>, descriptor: u64) -> u64 {
    if exception_pending(py) {
        return MoltObject::none().bits();
    }
    let Some((ptr, _)) = descriptor_ptr(py, descriptor, NameId::DunderReduce.as_str()) else {
        return MoltObject::none().bits();
    };
    let owner = unsafe { native_descriptor_owner_bits(ptr) };
    let name = unsafe { native_descriptor_name_bits(ptr) };
    let _inputs = DescriptorInputs::new(py, [descriptor, owner, name]);
    let getattr = match crate::builtins::functions::lookup_builtin_name(py, "getattr") {
        Ok(Some(value)) => value,
        Ok(None) => return raise_exception::<_>(py, BuiltinExc::AttributeError, "getattr"),
        Err(()) => return MoltObject::none().bits(),
    };
    let args_ptr = alloc_tuple(py, &[owner, name]);
    if args_ptr.is_null() {
        dec_ref_bits(py, getattr);
        return MoltObject::none().bits();
    }
    let args = MoltObject::from_ptr(args_ptr).bits();
    let result_ptr = alloc_tuple(py, &[getattr, args]);
    dec_ref_bits(py, args);
    dec_ref_bits(py, getattr);
    if result_ptr.is_null() {
        MoltObject::none().bits()
    } else {
        MoltObject::from_ptr(result_ptr).bits()
    }
}

#[derive(Clone, Copy)]
enum NativeDescriptorOperation {
    Get,
    Set,
    Delete,
}

fn native_descriptor_method(
    py: &PyToken<'_>,
    operation: NativeDescriptorOperation,
    args_bits: u64,
    kwargs_bits: u64,
) -> u64 {
    let method = match operation {
        NativeDescriptorOperation::Get => NameId::DunderGet,
        NativeDescriptorOperation::Set => NameId::DunderSet,
        NativeDescriptorOperation::Delete => NameId::DunderDelete,
    }
    .as_str();
    let Some(args) = call_vararg_args(py, method, args_bits) else {
        return MoltObject::none().bits();
    };
    let Some(keywords) = call_vararg_kwargs(py, method, kwargs_bits) else {
        return MoltObject::none().bits();
    };
    let Some((&receiver, args)) = args.split_first() else {
        return raise_exception::<_>(
            py,
            BuiltinExc::TypeError,
            &format!("descriptor '{method}' needs an argument"),
        );
    };
    if !keywords.is_empty() {
        return raise_exception::<_>(
            py,
            BuiltinExc::TypeError,
            &format!("{method}() takes no keyword arguments"),
        );
    }
    let Some((_, flavor)) = descriptor_ptr(py, receiver, method) else {
        return MoltObject::none().bits();
    };
    let (min, max) = match operation {
        NativeDescriptorOperation::Get => (1, 2),
        NativeDescriptorOperation::Set => (2, 2),
        NativeDescriptorOperation::Delete => (1, 1),
    };
    if args.len() < min || args.len() > max {
        let expected = if min == max {
            min.to_string()
        } else {
            format!("{min} or {max}")
        };
        return raise_exception::<_>(
            py,
            BuiltinExc::TypeError,
            &format!(
                "descriptor '{method}' for '{}' objects expected {expected} arguments, got {}",
                descriptor_type_name(flavor),
                args.len(),
            ),
        );
    }
    unsafe {
        match operation {
            NativeDescriptorOperation::Get => {
                let instance = (!obj_from_bits(args[0]).is_none()).then_some(args[0]);
                let owner = args
                    .get(1)
                    .copied()
                    .filter(|value| !obj_from_bits(*value).is_none());
                native_descriptor_get(py, receiver, instance, owner)
                    .unwrap_or_else(|()| MoltObject::none().bits())
            }
            NativeDescriptorOperation::Set => {
                let _ = native_descriptor_mutate(py, receiver, args[0], Some(args[1]));
                MoltObject::none().bits()
            }
            NativeDescriptorOperation::Delete => {
                let _ = native_descriptor_mutate(py, receiver, args[0], None);
                MoltObject::none().bits()
            }
        }
    }
}

pub(crate) fn molt_native_descriptor_get_attached_body(
    _py: &crate::PyToken<'_>,
    args: u64,
    kwargs: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        native_descriptor_method(py, NativeDescriptorOperation::Get, args, kwargs)
    })
}

pub(crate) fn molt_native_descriptor_set_attached_body(
    _py: &crate::PyToken<'_>,
    args: u64,
    kwargs: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        native_descriptor_method(py, NativeDescriptorOperation::Set, args, kwargs)
    })
}

pub(crate) fn molt_native_descriptor_delete_attached_body(
    _py: &crate::PyToken<'_>,
    args: u64,
    kwargs: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        native_descriptor_method(py, NativeDescriptorOperation::Delete, args, kwargs)
    })
}

pub(crate) fn molt_native_descriptor_repr_attached_body(
    _py: &crate::PyToken<'_>,
    descriptor: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        unsafe { native_descriptor_repr(py, descriptor) }
    })
}

pub(crate) fn molt_native_descriptor_reduce_attached_body(
    _py: &crate::PyToken<'_>,
    descriptor: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        unsafe { native_descriptor_reduce(py, descriptor) }
    })
}

include!("../../attached_exports_generated/builtins/types/native_descriptors.rs");

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TYPE_ID_NATIVE_DESCRIPTOR;

    extern "C" fn return_instance(__context: u64, _descriptor: u64, instance: u64) -> u64 {
        assert_eq!(
            __context,
            crate::state::molt_attached_context(),
            "Python callback context identity"
        );
        let __py = unsafe { crate::PyToken::from_attached_context(__context) };

        {
            let py = __py;
            inc_ref_bits(py, instance);
            instance
        }
    }

    fn string_bits(py: &PyToken<'_>, value: &[u8]) -> u64 {
        let ptr = alloc_string(py, value);
        assert!(!ptr.is_null());
        MoltObject::from_ptr(ptr).bits()
    }

    fn callback_bits(py: &PyToken<'_>) -> u64 {
        let ptr = crate::builtins::functions::alloc_runtime_function_obj(
            py,
            test_fn_ref!(return_instance),
            2,
        );
        assert!(!ptr.is_null());
        MoltObject::from_ptr(ptr).bits()
    }

    fn refcount(bits: u64) -> u32 {
        let ptr = obj_from_bits(bits).as_ptr().expect("heap object");
        unsafe { (*crate::object::header_from_obj_ptr(ptr)).ref_count_snapshot() }
    }

    fn is_immortal(bits: u64) -> bool {
        let ptr = obj_from_bits(bits).as_ptr().expect("heap object");
        unsafe {
            (*crate::object::header_from_obj_ptr(ptr)).has_flag(crate::object::HEADER_FLAG_IMMORTAL)
        }
    }

    #[test]
    fn descriptor_control_roundtrips_operation_without_growing_payload_and_rejects_corruption() {
        use crate::object::layout::native_descriptor_operation;
        use molt_codegen_abi::{
            NativeDescriptorControl, NativeDescriptorPayload, NativeDescriptorReference,
        };
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            let owner = builtin_classes(py).int;
            let name = string_bits(py, b"control");
            let callback = callback_bits(py);
            let none = MoltObject::none().bits();
            let mut payload_size = None;
            assert_eq!(NativeDescriptorReference::ALL.len(), 6);
            assert_eq!(std::mem::size_of::<NativeDescriptorPayload>(), 56);
            assert_eq!(NativeDescriptorFlavor::from_raw(0x101), None);
            for flavor in [
                NativeDescriptorFlavor::Member,
                NativeDescriptorFlavor::GetSet,
                NativeDescriptorFlavor::ManagedSlot,
            ] {
                for operation in [
                    NativeDescriptorSelector::NoSelector,
                    NativeDescriptorSelector::StructSequence(1),
                    NativeDescriptorSelector::StructSequence(u32::MAX),
                ] {
                    let descriptor = alloc_native_descriptor(
                        py,
                        NativeDescriptorSpec {
                            flavor,
                            operation,
                            owner,
                            name,
                            doc: none,
                            getter: callback,
                            setter: none,
                            deleter: none,
                        },
                    );
                    assert!(!exception_pending(py));
                    let ptr = obj_from_bits(descriptor).as_ptr().unwrap();
                    unsafe {
                        let size = crate::object::object_payload_size(ptr);
                        assert_eq!(size, *payload_size.get_or_insert(size));
                        assert_eq!(native_descriptor_flavor(ptr), Some(flavor));
                        assert_eq!(native_descriptor_operation(ptr), Some(operation));
                        let payload = ptr.cast::<NativeDescriptorPayload>();
                        let control = &raw mut (*payload).control;
                        let tag = NativeDescriptorControl::new(flavor, operation.wire());
                        assert_eq!(*control, tag);
                        for corrupt in [
                            NativeDescriptorControl::from_raw(
                                tag.as_raw() | (1_u64 << (u64::BITS - 1)),
                            ),
                            NativeDescriptorControl::from_raw(0),
                            NativeDescriptorControl::from_raw(u64::MAX),
                            NativeDescriptorControl::new(
                                flavor,
                                NativeDescriptorSelectorWire {
                                    family: NativeDescriptorFamily::NoSelector,
                                    code: 1,
                                },
                            ),
                        ] {
                            *control = corrupt;
                            assert_eq!(native_descriptor_flavor(ptr), None);
                            assert_eq!(native_descriptor_operation(ptr), None);
                        }
                        *control = tag;
                    }
                    dec_ref_bits(py, descriptor);
                }
            }
            dec_ref_bits(py, callback);
            dec_ref_bits(py, name);
        });
    }

    #[test]
    fn receiver_admission_preserves_pending_channels_and_projection_failures() {
        use crate::builtins::exceptions::{alloc_exception, pending_exception_class};
        use crate::builtins::functions::native_callable::{
            NativeDescriptorContext, configure_native_callable, native_descriptor_receiver,
        };
        use crate::builtins::methods::object_method_bits;
        use crate::object::class_layout::{is_real_instance, is_real_subtype, try_is_real_subtype};
        use molt_cpython_abi::abi_types::*;
        use molt_cpython_abi::api::errors;
        use molt_cpython_abi::bridge::GLOBAL_BRIDGE;
        use molt_cpython_abi::hooks::PendingExceptionClass;
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        assert!(crate::cpython_abi_hooks::register_cpython_hooks());
        crate::with_gil_entry_nopanic!(py, {
            unsafe {
                let builtins = builtin_classes(py);
                let owner_name = string_bits(py, b"ReceiverProjectionOwner");
                let owner_ptr = alloc_class_obj(py, owner_name);
                assert!(!owner_ptr.is_null());
                let owner = MoltObject::from_ptr(owner_ptr).bits();
                let name = string_bits(py, b"append");
                let callback = callback_bits(py);
                let function = obj_from_bits(callback).as_ptr().unwrap();
                assert!(configure_native_callable(
                    py,
                    function,
                    NativeCallableSpec::declared(
                        NativeCallableKind::MethodDescriptor,
                        owner,
                        crate::NameId::Append
                    )
                ));
                let none = MoltObject::none().bits();
                let make_descriptor = |declaring| {
                    alloc_native_descriptor(
                        py,
                        NativeDescriptorSpec {
                            flavor: NativeDescriptorFlavor::GetSet,
                            operation: crate::builtins::types::NativeDescriptorSelector::NoSelector,
                            owner: declaring,
                            name,
                            doc: none,
                            getter: callback,
                            setter: none,
                            deleter: none,
                        },
                    )
                };
                let valid = make_descriptor(builtins.object);
                let invalid = make_descriptor(owner);
                let valid_ptr = obj_from_bits(valid).as_ptr().unwrap();
                let invalid_ptr = obj_from_bits(invalid).as_ptr().unwrap();
                let callable = object_method_bits(py, crate::NameId::DunderRepr)
                    .expect("method lookup succeeds")
                    .unwrap();
                inc_ref_bits(py, callable);

                let mut class: PyTypeObject = std::mem::zeroed();
                class.ob_base.ob_base.refcount.set(1);
                class.ob_base.ob_base.ob_type = &raw mut PyType_Type;
                class.tp_base = &raw mut PyBaseObject_Type;
                class.tp_name = c"NativeReceiverProjection".as_ptr();
                let mut value = PyObject::new(1, &raw mut class);
                let class_bits = GLOBAL_BRIDGE
                    .molt_value_for_pyobj((&raw mut class).cast())
                    .unwrap();
                let bits = GLOBAL_BRIDGE.molt_value_for_pyobj(&raw mut value).unwrap();

                // CPython's PyErr_Occurred and ExceptionMatches observe the
                // pending class without fetching the raised instance. Verify
                // that both public queries leave the runtime channel exact.
                let observe_class = |expected| {
                    let runtime_class = pending_exception_class(py);
                    let runtime_value = crate::exception_last_bits_noinc(py);
                    assert_eq!(errors::PyErr_Occurred(), expected);
                    assert_eq!(errors::PyErr_ExceptionMatches(expected), 1);
                    assert_eq!(errors::PyErr_Occurred(), expected);
                    assert_eq!(pending_exception_class(py), runtime_class);
                    assert_eq!(crate::exception_last_bits_noinc(py), runtime_value);
                };

                // Cold projection validates the class seal before its name.
                // A hook-origin failure is runtime-pending, with no C triple;
                // reading only take_current_error would mistake it for loss.
                assert_eq!(try_is_real_subtype(py, class_bits, owner), Err(()));
                let system_error =
                    crate::builtins::exceptions::exception_class_bits(py, BuiltinExc::SystemError);
                assert_eq!(
                    pending_exception_class(py),
                    PendingExceptionClass::Class(system_error)
                );
                assert!(crate::exception_last_bits_noinc(py).is_some());
                assert!(errors::take_current_error().is_none());
                observe_class((&raw mut PyExc_SystemError).cast());
                assert_eq!(
                    crate::builtins::exceptions::pending_exception_diagnostic(py),
                    Some((
                        "SystemError".into(),
                        "runtime type creation documentation is not sealed".into()
                    )),
                );
                errors::PyErr_Clear();
                assert!(!exception_pending(py));
                crate::molt_class_set_base_attached_body(py, owner, builtins.object);
                crate::object::class_finish_definition(py, owner_ptr).unwrap();
                assert!(!GLOBAL_BRIDGE.type_has_projection(owner));

                // A malformed cold type projection must remain distinguishable
                // from an ordinary unrelated receiver. Bypass the public name
                // setter on a sealed class to reach the intended name failure.
                crate::object::class_storage::ClassReferenceSlot::Name
                    .replace_borrowed(py, owner_ptr, none);
                assert!(!is_real_subtype(py, class_bits, owner));
                assert!(!is_real_instance(py, bits, owner));
                assert!(!exception_pending(py));
                assert!(errors::PyErr_Occurred().is_null());

                errors::PyErr_SetString(
                    (&raw mut PyExc_KeyError).cast(),
                    c"C admission outer".as_ptr(),
                );
                let c_error = errors::take_current_error().expect("C pending error");
                let c_identity = c_error.value;
                let runtime_error = MoltObject::from_ptr(alloc_exception(
                    py,
                    BuiltinExc::RuntimeError,
                    "runtime admission outer",
                ))
                .bits();
                // Deliberately restore two saved owners. A semantic runtime
                // raise would correctly replace the existing C indicator.
                crate::test_support::restore_pending_channels(py, c_error, runtime_error);
                assert_eq!(crate::exception_last_bits_noinc(py), Some(runtime_error));
                assert_eq!(errors::PyErr_Occurred(), (&raw mut PyExc_KeyError).cast());
                let runtime_class = pending_exception_class(py);
                assert!(is_real_subtype(py, class_bits, builtins.object));
                assert!(is_real_instance(py, bits, builtins.object));
                assert!(!is_real_subtype(py, class_bits, owner));
                assert!(!is_real_instance(py, bits, owner));
                assert!(validate_receiver(py, valid_ptr, bits));
                assert!(matches!(native_descriptor_receiver(
                    py, obj_from_bits(callable).as_ptr().unwrap(),
                    NativeCallableKind::WrapperDescriptor, NativeDescriptorContext::Binding, None, Some(bits),
                ), Ok(Some(receiver)) if receiver.bits() == bits));
                assert!(
                    matches!(native_descriptor_receiver(
                    py, obj_from_bits(callable).as_ptr().unwrap(),
                    NativeCallableKind::WrapperDescriptor, NativeDescriptorContext::Binding, None, Some(none),
                ), Ok(Some(receiver)) if receiver.bits() == none),
                    "an explicit Python None receiver is not absent"
                );
                assert_eq!(crate::exception_last_bits_noinc(py), Some(runtime_error));
                assert_eq!(pending_exception_class(py), runtime_class);
                observe_class((&raw mut PyExc_KeyError).cast());
                let c_error = errors::take_current_error().expect("C error survived admission");
                assert_eq!(c_error.value, c_identity);
                assert_eq!(c_error.exc_type, (&raw mut PyExc_KeyError).cast());
                drop(c_error);
                crate::clear_exception(py);
                dec_ref_bits(py, runtime_error);

                assert_eq!(try_is_real_subtype(py, class_bits, owner), Err(()));
                assert_eq!(pending_exception_class(py), PendingExceptionClass::None);
                observe_class((&raw mut PyExc_SystemError).cast());
                let projection = errors::take_current_error().expect("projection failure retained");
                assert_eq!(projection.exc_type, (&raw mut PyExc_SystemError).cast());
                assert!(!projection.value.is_null());
                drop(projection);
                for emergency in [false, true] {
                    for callable_admission in [true, false] {
                        if emergency {
                            // The allocation-free reserve publishes a real instance.
                            // Structural inquiries preserve that exact owner
                            // even if an unrelated projection fails.
                            crate::record_memory_error_without_allocation(py);
                            assert!(is_real_subtype(py, class_bits, builtins.object));
                            assert!(is_real_instance(py, bits, builtins.object));
                            assert!(!is_real_subtype(py, class_bits, owner));
                            assert!(!is_real_instance(py, bits, owner));
                            assert_eq!(
                                pending_exception_class(py),
                                PendingExceptionClass::Class(crate::exception_class_bits(
                                    py,
                                    BuiltinExc::MemoryError
                                ))
                            );
                            assert!(crate::exception_last_bits_noinc(py).is_some());
                            observe_class((&raw mut PyExc_MemoryError).cast());
                        }
                        // Admission is fallible preparation, not an inquiry.
                        // Its new projection error replaces an incoming error,
                        // including an allocation-free MemoryError. Preserve
                        // that failure instead of manufacturing a receiver
                        // TypeError or restoring the displaced prior error.
                        if callable_admission {
                            assert!(
                                native_descriptor_receiver(
                                    py,
                                    function,
                                    NativeCallableKind::MethodDescriptor,
                                    NativeDescriptorContext::Binding,
                                    None,
                                    Some(bits),
                                )
                                .is_err()
                            );
                        } else {
                            assert!(!validate_receiver(py, invalid_ptr, bits));
                        }
                        assert_eq!(
                            pending_exception_class(py),
                            PendingExceptionClass::NativeClass(&raw mut PyExc_SystemError),
                            "projection failure must retain its class, not become a receiver TypeError"
                        );
                        observe_class((&raw mut PyExc_SystemError).cast());
                        assert!(
                            errors::take_current_error().is_none(),
                            "admission leaves the failure in the runtime channel"
                        );
                        assert!(crate::exception_last_bits_noinc(py).is_some());
                        errors::PyErr_Clear();
                        assert!(!exception_pending(py));
                        assert_eq!(pending_exception_class(py), PendingExceptionClass::None);
                        assert!(errors::PyErr_Occurred().is_null());
                    }
                }
                crate::object::class_storage::ClassReferenceSlot::Name
                    .replace_borrowed(py, owner_ptr, owner_name);
                for owned in [
                    class_bits, bits, callable, invalid, valid, callback, name, owner, owner_name,
                ] {
                    dec_ref_bits(py, owned);
                }
                assert_eq!(value.refcount.get(), 1);
                assert_eq!(class.ob_base.ob_base.refcount.get(), 1);
            }
        });
    }

    #[test]
    fn callable_metadata_declaration_kinds_match_cpython() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            let classes = builtin_classes(py);
            // Independent declarations from CPython's methodobject.c,
            // descrobject.c and funcobject.c. funcobject.c moved `__doc__`
            // and `__module__` from its members to its getsets in 3.14.
            let documented = !crate::object::ops_sys::runtime_target_at_least(py, 3, 14);
            let native_function = [
                ("__name__", false),
                ("__qualname__", false),
                ("__doc__", false),
                ("__text_signature__", false),
                ("__module__", true),
                ("__self__", false),
            ];
            let descriptor = [
                ("__name__", true),
                ("__qualname__", false),
                ("__doc__", false),
                ("__text_signature__", false),
                ("__objclass__", true),
            ];
            let wrapper = [
                ("__name__", false),
                ("__qualname__", false),
                ("__doc__", false),
                ("__text_signature__", false),
                ("__objclass__", false),
                ("__self__", true),
            ];
            let function = [
                ("__name__", false),
                ("__qualname__", false),
                ("__doc__", documented),
                ("__module__", documented),
                ("__defaults__", false),
                ("__kwdefaults__", false),
                ("__closure__", true),
                ("__globals__", true),
                ("__builtins__", true),
                ("__code__", false),
            ];
            let declarations: &[(u64, &[(&str, bool)])] = &[
                (classes.builtin_function_or_method, &native_function),
                (classes.builtin_method, &native_function),
                (classes.method_descriptor, &descriptor),
                (classes.wrapper_descriptor, &descriptor),
                (classes.classmethod_descriptor, &descriptor),
                (classes.method_wrapper, &wrapper),
                (classes.function, &function),
            ];
            for &(owner, fields) in declarations {
                let owner_ptr = obj_from_bits(owner).as_ptr().unwrap();
                let dictionary = obj_from_bits(unsafe { class_dict_bits(owner_ptr) })
                    .as_ptr()
                    .unwrap();
                for &(name, member) in fields {
                    let key = dynamic_attr_name_bits(py, name.as_bytes()).unwrap();
                    let descriptor = unsafe { dict_get_in_place(py, dictionary, key) }
                        .unwrap()
                        .unwrap();
                    dec_ref_bits(py, key);
                    assert_eq!(
                        type_of_bits(py, descriptor),
                        if member {
                            member_descriptor_class(py)
                        } else {
                            getset_descriptor_class(py)
                        },
                        "{name} on {}",
                        class_type_name(py, TypeNameForm::TpName, owner),
                    );
                    let unbound =
                        unsafe { native_descriptor_get(py, descriptor, None, Some(owner)) }
                            .unwrap();
                    assert_eq!(unbound, descriptor);
                    dec_ref_bits(py, unbound);
                    let representation = unsafe { native_descriptor_repr(py, descriptor) };
                    assert!(
                        string_obj_to_owned(obj_from_bits(representation))
                            .unwrap()
                            .starts_with(if member { "<member '" } else { "<attribute '" }),
                        "{name}",
                    );
                    dec_ref_bits(py, representation);
                }
            }
            assert!(!exception_pending(py));
        });
    }

    #[test]
    fn fixed_descriptor_owns_class_metadata_and_callback_protocol() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            let _provider = crate::test_support::NativeProviderTestNamespace::new(py, "builtins");
            let owner = builtin_classes(py).int;
            let name = string_bits(py, b"sample");
            let callback = callback_bits(py);
            let none = MoltObject::none().bits();
            let descriptor = alloc_native_descriptor(
                py,
                NativeDescriptorSpec {
                    flavor: NativeDescriptorFlavor::GetSet,
                    operation: crate::builtins::types::NativeDescriptorSelector::NoSelector,
                    owner,
                    name,
                    doc: none,
                    getter: callback,
                    setter: none,
                    deleter: none,
                },
            );
            assert!(!exception_pending(py));
            assert_eq!(type_of_bits(py, descriptor), getset_descriptor_class(py));
            let ptr = obj_from_bits(descriptor).as_ptr().unwrap();
            assert_eq!(unsafe { object_type_id(ptr) }, TYPE_ID_NATIVE_DESCRIPTOR);
            assert_eq!(unsafe { native_descriptor_name_bits(ptr) }, name);
            let metadata_owner = unsafe {
                native_descriptor_metadata(py, descriptor, NativeDescriptorMetadata::Owner)
                    .expect("lookup succeeds")
            };
            assert_eq!(metadata_owner, owner);
            dec_ref_bits(py, metadata_owner);
            let qualname = unsafe {
                native_descriptor_metadata(py, descriptor, NativeDescriptorMetadata::Qualname)
                    .expect("lookup succeeds")
            };
            assert_eq!(
                string_obj_to_owned(obj_from_bits(qualname)).as_deref(),
                Some("int.sample"),
            );
            dec_ref_bits(py, qualname);
            let returned = unsafe {
                native_descriptor_get(py, descriptor, Some(MoltObject::from_int(17).bits()), None)
                    .expect("descriptor read succeeds")
            };
            assert_eq!(returned, MoltObject::from_int(17).bits());
            dec_ref_bits(py, returned);
            let class_value = unsafe {
                native_descriptor_get(py, descriptor, None, Some(owner))
                    .expect("class read succeeds")
            };
            assert_eq!(class_value, descriptor);
            dec_ref_bits(py, class_value);
            let repr = unsafe { native_descriptor_repr(py, descriptor) };
            assert_eq!(
                string_obj_to_owned(obj_from_bits(repr)).as_deref(),
                Some("<attribute 'sample' of 'int' objects>"),
            );
            dec_ref_bits(py, repr);
            let reduced = unsafe { native_descriptor_reduce(py, descriptor) };
            let reduced_ptr = obj_from_bits(reduced).as_ptr().expect("reduce tuple");
            let reduced_items = unsafe {
                crate::object::seq_access::with_immutable_tuple_slice(reduced_ptr, |items| {
                    items.to_vec()
                })
            }
            .expect("immutable reduce tuple");
            assert_eq!(reduced_items.len(), 2);
            let getattr = crate::builtins::functions::lookup_builtin_name(py, "getattr")
                .expect("operation succeeds")
                .expect("builtin getattr");
            assert_eq!(reduced_items[0], getattr);
            dec_ref_bits(py, getattr);
            let reduce_args_ptr = obj_from_bits(reduced_items[1])
                .as_ptr()
                .expect("reduce arguments tuple");
            let reduce_args = unsafe {
                crate::object::seq_access::with_immutable_tuple_slice(reduce_args_ptr, |items| {
                    items.to_vec()
                })
            }
            .expect("immutable reduce arguments tuple");
            assert_eq!(reduce_args, [owner, name]);
            dec_ref_bits(py, reduced);

            let globals = MoltObject::from_ptr(crate::alloc_dict_with_pairs(py, &[])).bits();
            let captured_ptr = crate::alloc_dict_with_pairs(py, &[]);
            let captured = MoltObject::from_ptr(captured_ptr).bits();
            let getattr_name = string_bits(py, b"getattr");
            unsafe {
                assert!(crate::dict_set_in_place(
                    py,
                    captured_ptr,
                    getattr_name,
                    MoltObject::from_int(37).bits(),
                ));
            }
            inc_ref_bits(py, globals);
            inc_ref_bits(py, captured);
            crate::builtins::frames::frame_stack_push_owned(py, 0, globals, captured);
            let reduced = unsafe { native_descriptor_reduce(py, descriptor) };
            assert!(!exception_pending(py));
            let items = unsafe {
                crate::object::seq_access::with_immutable_tuple_slice(
                    obj_from_bits(reduced).as_ptr().unwrap(),
                    |items| items.to_vec(),
                )
            }
            .unwrap();
            assert_eq!(
                items[0],
                MoltObject::from_int(37).bits(),
                "reduction captures the active binding without checking callability"
            );
            dec_ref_bits(py, reduced);
            let declared_owner = unsafe {
                native_descriptor_metadata(py, descriptor, NativeDescriptorMetadata::Owner)
                    .expect("lookup succeeds")
            };
            assert_eq!(
                declared_owner, owner,
                "__objclass__ remains the retained descriptor owner"
            );
            dec_ref_bits(py, declared_owner);
            unsafe {
                crate::dict_del_in_place(py, captured_ptr, getattr_name)
                    .expect("operation succeeds");
            }
            let missing = unsafe { native_descriptor_reduce(py, descriptor) };
            assert!(exception_pending(py));
            let error = crate::builtins::exceptions::exception_last_bits_noinc(py).unwrap();
            assert!(crate::builtins::exceptions::exception_matches_kind(
                py,
                error,
                crate::BuiltinExc::AttributeError
            ));
            clear_exception(py);
            dec_ref_bits(py, missing);
            crate::builtins::frames::frame_stack_pop(py);
            inc_ref_bits(py, globals);
            crate::builtins::frames::frame_stack_push_owned(py, 0, globals, none);
            let invalid = unsafe { native_descriptor_reduce(py, descriptor) };
            assert!(exception_pending(py));
            let error = crate::builtins::exceptions::exception_last_bits_noinc(py).unwrap();
            assert!(
                crate::builtins::exceptions::exception_matches_kind(
                    py,
                    error,
                    crate::BuiltinExc::TypeError
                ),
                "mapping error must not become a descriptor SystemError/AttributeError"
            );
            clear_exception(py);
            dec_ref_bits(py, invalid);
            crate::builtins::frames::frame_stack_pop(py);
            for bits in [globals, captured, getattr_name] {
                dec_ref_bits(py, bits);
            }

            let readonly = unsafe {
                native_descriptor_mutate(
                    py,
                    descriptor,
                    MoltObject::from_int(17).bits(),
                    Some(none),
                )
            };
            assert!(readonly.is_err());
            assert!(exception_pending(py));
            clear_exception(py);

            dec_ref_bits(py, descriptor);
            dec_ref_bits(py, callback);
            dec_ref_bits(py, name);
        });
    }

    #[test]
    fn descriptor_protocol_rejects_wrong_receivers_and_corrupt_class_edges() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            let owner = builtin_classes(py).int;
            let name = string_bits(py, b"sample");
            let callback = callback_bits(py);
            let none = MoltObject::none().bits();
            let descriptor = alloc_native_descriptor(
                py,
                NativeDescriptorSpec {
                    flavor: NativeDescriptorFlavor::GetSet,
                    operation: crate::builtins::types::NativeDescriptorSelector::NoSelector,
                    owner,
                    name,
                    doc: none,
                    getter: callback,
                    setter: none,
                    deleter: none,
                },
            );
            let wrong_receiver = string_bits(py, b"not-an-int");
            let result =
                unsafe { native_descriptor_get(py, descriptor, Some(wrong_receiver), None) };
            assert!(result.is_err());
            assert!(exception_pending(py));
            clear_exception(py);

            let corrupt_ptr = crate::object::builders::alloc_native_descriptor_obj(
                py,
                member_descriptor_class(py),
                crate::builtins::types::NativeDescriptorSpec {
                    flavor: NativeDescriptorFlavor::GetSet,
                    operation: crate::builtins::types::NativeDescriptorSelector::NoSelector,
                    owner,
                    name,
                    doc: none,
                    getter: callback,
                    setter: none,
                    deleter: none,
                },
            );
            assert!(!corrupt_ptr.is_null());
            let corrupt = MoltObject::from_ptr(corrupt_ptr).bits();
            let result = unsafe {
                native_descriptor_get(py, corrupt, Some(MoltObject::from_int(1).bits()), None)
            };
            assert!(result.is_err());
            assert!(exception_pending(py));
            clear_exception(py);

            dec_ref_bits(py, corrupt);
            dec_ref_bits(py, wrong_receiver);
            dec_ref_bits(py, descriptor);
            dec_ref_bits(py, callback);
            dec_ref_bits(py, name);
        });
    }

    #[test]
    fn descriptor_flavors_have_sealed_identity_classes_and_no_public_constructor() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            let member = member_descriptor_class(py);
            let getset = getset_descriptor_class(py);
            assert_ne!(member, getset);
            let name = string_bits(py, b"identity");
            let none = MoltObject::none().bits();
            for (flavor, expected_class) in [
                (NativeDescriptorFlavor::Member, member),
                (NativeDescriptorFlavor::GetSet, getset),
            ] {
                let descriptor = alloc_native_descriptor(
                    py,
                    NativeDescriptorSpec {
                        flavor,
                        operation: crate::builtins::types::NativeDescriptorSelector::NoSelector,
                        owner: builtin_classes(py).int,
                        name,
                        doc: none,
                        getter: none,
                        setter: none,
                        deleter: none,
                    },
                );
                assert_eq!(type_of_bits(py, descriptor), expected_class);
                dec_ref_bits(py, descriptor);
            }
            dec_ref_bits(py, name);
            for class in [member, getset] {
                let ptr = obj_from_bits(class).as_ptr().expect("descriptor class");
                assert!(unsafe { crate::object::class_is_not_base(py, ptr) });
                assert!(unsafe { crate::object::class_is_immutable(py, ptr) });

                let result = unsafe { crate::call_callable0(py, class) };
                assert!(obj_from_bits(result).is_none());
                assert!(exception_pending(py));
                clear_exception(py);
            }
        });
    }

    #[test]
    fn descriptor_gc_projection_retains_class_and_all_payload_edges() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            let class = getset_descriptor_class(py);
            let owner = builtin_classes(py).int;
            let name = string_bits(py, b"sample");
            let doc = string_bits(py, b"documentation");
            let getter = callback_bits(py);
            let setter = callback_bits(py);
            let deleter = callback_bits(py);
            let owned = [class, owner, name, doc, getter, setter, deleter];
            let before = owned.map(refcount);
            let immortal = owned.map(is_immortal);

            let descriptor = alloc_native_descriptor(
                py,
                NativeDescriptorSpec {
                    flavor: NativeDescriptorFlavor::GetSet,
                    operation: NativeDescriptorSelector::NoSelector,
                    owner,
                    name,
                    doc,
                    getter,
                    setter,
                    deleter,
                },
            );
            assert!(!exception_pending(py));
            for ((bits, count), immortal) in owned.into_iter().zip(before).zip(immortal) {
                if immortal {
                    assert_eq!(count, molt_codegen_abi::IMMORTAL_REFCOUNT);
                    assert_eq!(
                        refcount(bits),
                        count,
                        "immortal owned edges retain their sentinel refcount",
                    );
                } else {
                    assert_eq!(refcount(bits), count + 1);
                }
            }

            let ptr = obj_from_bits(descriptor)
                .as_ptr()
                .expect("native descriptor");
            let mut visited = Vec::new();
            unsafe {
                crate::object::heap_lifecycle::visit_owned_edges(py, ptr, &mut |child| {
                    visited.push(MoltObject::from_ptr(child).bits());
                });
            }
            assert_eq!(visited, owned);

            dec_ref_bits(py, descriptor);
            for (bits, count) in owned.into_iter().zip(before) {
                assert_eq!(refcount(bits), count);
            }
            for bits in [name, doc, getter, setter, deleter] {
                dec_ref_bits(py, bits);
            }
        });
    }

    #[test]
    fn descriptor_construction_rejects_non_callable_callbacks() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            let name = string_bits(py, b"sample");
            let none = MoltObject::none().bits();
            let descriptor = alloc_native_descriptor(
                py,
                NativeDescriptorSpec {
                    flavor: NativeDescriptorFlavor::Member,
                    operation: crate::builtins::types::NativeDescriptorSelector::NoSelector,
                    owner: builtin_classes(py).int,
                    name,
                    doc: none,
                    getter: MoltObject::from_int(7).bits(),
                    setter: none,
                    deleter: none,
                },
            );
            dec_ref_bits(py, descriptor);
            assert!(exception_pending(py));
            clear_exception(py);
            dec_ref_bits(py, name);
        });
    }
}
