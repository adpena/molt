//! Native callable identity is declared before publication, independently of its
//! portable function payload and private argument-binding metadata.
use crate::BuiltinExc;
use crate::object::function_metadata::CallableMetadata;
use crate::object::object_replace_class_edge;
use crate::*;
use molt_cpython_abi::api::cfunction::CFunctionConvention;
use molt_obj_model::argument_diagnostics::ArgumentDiagnostics;
use std::sync::atomic::AtomicU64;

use crate::object::function_metadata::FunctionMetadataField as Field;

/// CPython methodobject.c meth_reduce: module builtins reduce by public name;
/// bound builtins reduce through getattr on their actual retained receiver.
pub(crate) fn molt_native_callable_reduce_attached_body(
    _py: &crate::PyToken<'_>,
    function: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        let Some(pointer) = obj_from_bits(function).as_ptr() else {
            return raise_exception::<u64>(
                py,
                BuiltinExc::TypeError,
                "expected a builtin function",
            );
        };
        if unsafe { object_type_id(pointer) } != TYPE_ID_FUNCTION
            || !matches!(
                NativeCallableKind::from_class(py, unsafe { object_class_bits(pointer) }),
                Some(NativeCallableKind::Function | NativeCallableKind::CMethod)
            )
        {
            return raise_exception::<u64>(
                py,
                BuiltinExc::TypeError,
                "expected a builtin function",
            );
        }
        let Some(name) = (unsafe { Field::Name.load(pointer) }) else {
            return raise_exception::<u64>(
                py,
                BuiltinExc::TypeError,
                "builtin function has no public name",
            );
        };
        inc_ref_bits(py, name);
        let name_owner = unsafe {
            molt_runtime_core::ProtectedRuntimeValue::from_owned_bits(py.core_token(), name)
        };
        let receiver =
            unsafe { Field::SelfValue.load(pointer) }.unwrap_or(MoltObject::none().bits());
        if obj_from_bits(receiver).is_none()
            || obj_from_bits(receiver)
                .as_ptr()
                .is_some_and(|ptr| unsafe { object_type_id(ptr) } == TYPE_ID_MODULE)
        {
            return name_owner.into_bits();
        }
        inc_ref_bits(py, receiver);
        let receiver = unsafe {
            molt_runtime_core::ProtectedRuntimeValue::from_owned_bits(py.core_token(), receiver)
        };
        builtin_call_reduction(
            py,
            crate::NameId::Getattr,
            &[receiver.bits(), name_owner.bits()],
        )
    })
}

/// The `__reduce__` result that calls the builtin function `name`.
pub(crate) fn builtin_call_reduction(
    py: &PyToken<'_>,
    name: crate::NameId,
    arguments: &[u64],
) -> u64 {
    let function = match super::lookup_builtin_name(py, name.as_str()) {
        Ok(Some(bits)) => bits,
        Ok(None) => return raise_exception::<u64>(py, BuiltinExc::AttributeError, name.as_str()),
        Err(()) => return MoltObject::none().bits(),
    };
    let function = unsafe {
        molt_runtime_core::ProtectedRuntimeValue::from_owned_bits(py.core_token(), function)
    };
    call_reduction(py, function.bits(), arguments)
}

/// The `__reduce__` result `(function, arguments)`.
pub(crate) fn call_reduction(py: &PyToken<'_>, function: u64, arguments: &[u64]) -> u64 {
    let arguments = alloc_tuple(py, arguments);
    if arguments.is_null() {
        return MoltObject::none().bits();
    }
    let arguments = unsafe {
        molt_runtime_core::ProtectedRuntimeValue::from_owned_bits(
            py.core_token(),
            MoltObject::from_ptr(arguments).bits(),
        )
    };
    let result = alloc_tuple(py, &[function, arguments.bits()]);
    if result.is_null() {
        MoltObject::none().bits()
    } else {
        MoltObject::from_ptr(result).bits()
    }
}

impl CallableMetadata {
    pub(crate) const PUBLIC_FUNCTION: [Self;
        Field::PUBLIC_FUNCTION.len() + Self::PROJECTIONS.len()] = {
        let mut fields = [Self::Builtins; Field::PUBLIC_FUNCTION.len() + Self::PROJECTIONS.len()];
        let mut index = 0;
        while index < Field::PUBLIC_FUNCTION.len() {
            fields[index] = Self::Stored(Field::PUBLIC_FUNCTION[index]);
            index += 1;
        }
        let mut projection = 0;
        while projection < Self::PROJECTIONS.len() {
            fields[index + projection] = Self::PROJECTIONS[projection];
            projection += 1;
        }
        fields
    };

    pub(crate) fn from_id(name: crate::NameId) -> Option<Self> {
        Self::PROJECTIONS
            .into_iter()
            .find(|field| field.name_id() == name)
            .or_else(|| Field::from_id(name).map(Self::Stored))
    }

    pub(crate) fn all() -> impl Iterator<Item = Self> {
        Field::ALL
            .into_iter()
            .map(Self::Stored)
            .chain(Self::PROJECTIONS)
    }

    pub(crate) const fn name_id(self) -> crate::NameId {
        match self {
            Self::Stored(field) => field.name_id(),
            Self::Builtins => crate::NameId::DunderBuiltins,
            Self::Code => crate::NameId::DunderCode,
            Self::Globals => crate::NameId::DunderGlobals,
            Self::Closure => crate::NameId::DunderClosure,
        }
    }

    pub(crate) const fn name(self) -> &'static str {
        self.name_id().as_str()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NativeCallableKind {
    Constructor,
    Function,
    CMethod,
    MethodDescriptor,
    WrapperDescriptor,
    ClassMethodDescriptor,
    MethodWrapper,
}

impl NativeCallableKind {
    pub(crate) fn class(self, py: &PyToken<'_>) -> u64 {
        let classes = builtin_classes(py);
        match self {
            Self::Constructor | Self::Function => classes.builtin_function_or_method,
            Self::CMethod => classes.builtin_method,
            Self::MethodDescriptor => classes.method_descriptor,
            Self::WrapperDescriptor => classes.wrapper_descriptor,
            Self::ClassMethodDescriptor => classes.classmethod_descriptor,
            Self::MethodWrapper => classes.method_wrapper,
        }
    }

    pub(crate) fn from_class(py: &PyToken<'_>, class: u64) -> Option<Self> {
        let classes = builtin_classes(py);
        [
            Self::Function,
            Self::CMethod,
            Self::MethodDescriptor,
            Self::WrapperDescriptor,
            Self::ClassMethodDescriptor,
            Self::MethodWrapper,
        ]
        .into_iter()
        .find(|kind| match kind {
            Self::Constructor => false,
            Self::Function => class == classes.builtin_function_or_method,
            Self::CMethod => class == classes.builtin_method,
            Self::MethodDescriptor => class == classes.method_descriptor,
            Self::WrapperDescriptor => class == classes.wrapper_descriptor,
            Self::ClassMethodDescriptor => class == classes.classmethod_descriptor,
            Self::MethodWrapper => class == classes.method_wrapper,
        })
    }

    /// CPython's `Py_TPFLAGS_METHOD_DESCRIPTOR`: a call through the type passes
    /// the receiver as the first argument and does not bind.
    pub(crate) fn is_method_descriptor(self) -> bool {
        matches!(self, Self::MethodDescriptor | Self::WrapperDescriptor)
    }

    pub(crate) fn is_descriptor(self) -> bool {
        matches!(
            self,
            Self::MethodDescriptor | Self::WrapperDescriptor | Self::ClassMethodDescriptor
        )
    }

    pub(crate) fn bound_class(self, py: &PyToken<'_>) -> u64 {
        match self {
            Self::WrapperDescriptor | Self::MethodWrapper => Self::MethodWrapper.class(py),
            Self::CMethod => Self::CMethod.class(py),
            _ => Self::Function.class(py),
        }
    }

    /// Physical metadata declarations for each native callable class.
    pub(crate) fn metadata_fields(self) -> &'static [CallableMetadata] {
        match self {
            Self::Constructor | Self::Function | Self::CMethod => &[
                CallableMetadata::Stored(Field::Name),
                CallableMetadata::Stored(Field::QualName),
                CallableMetadata::Stored(Field::Doc),
                CallableMetadata::Stored(Field::TextSignature),
                CallableMetadata::Stored(Field::Module),
                CallableMetadata::Stored(Field::SelfValue),
            ],
            Self::MethodDescriptor | Self::WrapperDescriptor | Self::ClassMethodDescriptor => &[
                CallableMetadata::Stored(Field::Name),
                CallableMetadata::Stored(Field::QualName),
                CallableMetadata::Stored(Field::Doc),
                CallableMetadata::Stored(Field::TextSignature),
                CallableMetadata::Stored(Field::Owner),
            ],
            Self::MethodWrapper => &[
                CallableMetadata::Stored(Field::Name),
                CallableMetadata::Stored(Field::QualName),
                CallableMetadata::Stored(Field::Doc),
                CallableMetadata::Stored(Field::TextSignature),
                CallableMetadata::Stored(Field::Owner),
                CallableMetadata::Stored(Field::SelfValue),
            ],
        }
    }

    pub(crate) fn has_module(self) -> bool {
        matches!(self, Self::Function | Self::CMethod)
    }
}

/// The two facts that CPython's `meth_richcompare` and `wrapper_richcompare`
/// compare, and that `meth_hash` and `wrapper_hash` hash: the receiver, by
/// identity, and the native function.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct NativeCallableIdentity {
    pub(crate) receiver: Option<u64>,
    /// The address of the one function object of a runtime declaration, or the
    /// `ml_meth` of a C function: an extension makes a new object per lookup.
    pub(crate) function: u64,
}

impl NativeCallableIdentity {
    /// `None` for every value that is not a builtin function, a builtin method
    /// or a method wrapper. Native descriptors compare as plain objects.
    pub(crate) fn of(py: &PyToken<'_>, value: u64) -> Option<(NativeCallableKind, Self)> {
        let pointer = obj_from_bits(value).as_ptr()?;
        unsafe {
            let bound = match object_type_id(pointer) {
                TYPE_ID_BOUND_METHOD => true,
                TYPE_ID_FUNCTION => false,
                _ => return None,
            };
            let kind = NativeCallableKind::from_class(py, object_class_bits(pointer))?;
            if kind.is_descriptor() {
                return None;
            }
            let identity = if bound {
                Self {
                    receiver: Some(bound_method_self_bits(pointer)),
                    function: obj_from_bits(bound_method_func_bits(pointer)).as_ptr()? as u64,
                }
            } else if let Some(identity) = crate::cpython_abi_hooks::cext_identity(pointer) {
                identity
            } else {
                Self {
                    receiver: Field::SelfValue.load(pointer),
                    function: pointer as u64,
                }
            };
            Some((kind, identity))
        }
    }
}

/// Passed by the owning method declaration; never inferred from names or native
/// code addresses. The cached callable retains its owner and metadata once.
#[derive(Clone, Copy)]
pub(crate) enum NativeCallableName<'a> {
    Known(crate::NameId),
    External(&'a str),
}
impl<'a> NativeCallableName<'a> {
    fn bytes(self) -> &'a [u8] {
        match self {
            Self::Known(name) => name.as_str().as_bytes(),
            Self::External(name) => name.as_bytes(),
        }
    }
    pub(crate) fn owned_bits(self, py: &PyToken<'_>) -> Option<u64> {
        match self {
            Self::Known(name) => name.owned_bits(py),
            Self::External(name) => dynamic_attr_name_bits(py, name.as_bytes()),
        }
    }
}
#[derive(Clone, Copy)]
pub(crate) struct NativeCallableSpec<'a> {
    pub(crate) kind: NativeCallableKind,
    pub(crate) owner: Option<u64>,
    pub(crate) name: Option<NativeCallableName<'a>>,
    pub(crate) self_bits: Option<u64>,
    pub(crate) cache: Option<&'a AtomicU64>,
    pub(crate) doc: Option<&'a str>,
    pub(crate) text_signature: Option<&'a str>,
    pub(crate) fixed_convention: Option<molt_cpython_abi::api::cfunction::CFunctionConvention>,
    pub(crate) identity: Option<crate::intrinsics::public_objects_generated::PublicObjectIdentity>,
}

impl<'a> NativeCallableSpec<'a> {
    pub(crate) const fn function(cache: &'a AtomicU64) -> Self {
        Self {
            cache: Some(cache),
            ..Self::uncached_function()
        }
    }

    pub(crate) const fn uncached_function() -> Self {
        Self {
            kind: NativeCallableKind::Function,
            owner: None,
            name: None,
            self_bits: None,
            cache: None,
            doc: None,
            text_signature: None,
            fixed_convention: None,
            identity: None,
        }
    }

    pub(crate) const fn declared(
        kind: NativeCallableKind,
        owner: u64,
        name: crate::NameId,
    ) -> Self {
        Self {
            kind,
            owner: Some(owner),
            name: Some(NativeCallableName::Known(name)),
            self_bits: None,
            cache: None,
            doc: None,
            text_signature: None,
            fixed_convention: None,
            identity: None,
        }
    }

    pub(crate) const fn constructor(owner: u64) -> Self {
        Self {
            kind: NativeCallableKind::Function,
            owner: Some(owner),
            name: Some(NativeCallableName::Known(crate::NameId::DunderNew)),
            self_bits: Some(owner),
            cache: None,
            doc: None,
            text_signature: None,
            fixed_convention: None,
            identity: None,
        }
    }

    pub(crate) const fn with_text_signature(self, signature: &'a str) -> Self {
        Self {
            text_signature: Some(signature),
            ..self
        }
    }
}

/// Read canonical class metadata without treating a foreign wrapper as the
/// managed class payload. Preserve Python string bytes, including surrogates.
pub(crate) unsafe fn owner_qualname_bytes(py: &PyToken<'_>, owner: u64) -> Result<Vec<u8>, ()> {
    unsafe {
        let pointer = obj_from_bits(owner).as_ptr().ok_or(())?;
        if object_type_id(pointer) == TYPE_ID_TYPE {
            let qualified = class_qualname_bits(pointer);
            let name = if qualified == 0 {
                class_name_bits(pointer)
            } else {
                qualified
            };
            return crate::object::ops_format::string_obj_bytes(obj_from_bits(name)).ok_or_else(
                || {
                    raise_exception::<()>(
                        py,
                        BuiltinExc::SystemError,
                        "native callable owner has no qualified name",
                    );
                },
            );
        }
        let view = match crate::object::class_layout::real_class_view(owner) {
            Ok(Some(view)) => view,
            Ok(None) => {
                raise_exception::<()>(
                    py,
                    BuiltinExc::SystemError,
                    "native callable owner is not a type",
                );
                return Err(());
            }
            Err(()) => {
                crate::cpython_abi_hooks::propagate_native_failure(py, "native callable owner");
                return Err(());
            }
        };
        let name = molt_cpython_abi::api::typeobj::PyType_GetQualName(view);
        if name.is_null() {
            crate::cpython_abi_hooks::propagate_native_failure(
                py,
                "native callable owner qualified name",
            );
            return Err(());
        }
        let bits = molt_cpython_abi::bridge::GLOBAL_BRIDGE.molt_value_for_pyobj(name);
        crate::object::foreign::retire_native_reference(|| {
            molt_cpython_abi::api::refcount::Py_DECREF(name);
        });
        let Some(bits) = bits else {
            crate::cpython_abi_hooks::propagate_native_failure(
                py,
                "native callable owner qualified name",
            );
            return Err(());
        };
        let bytes = crate::object::ops_format::string_obj_bytes(obj_from_bits(bits));
        dec_ref_bits(py, bits);
        bytes.ok_or_else(|| {
            raise_exception::<()>(
                py,
                BuiltinExc::SystemError,
                "native callable owner qualified name is not a string",
            );
        })
    }
}

/// Prepare every fallible projection before publishing role or metadata. All
/// callers, including promotion of an already reachable Python function, share
/// this boundary; displaced owners retire only after the complete publication.
pub(crate) unsafe fn configure_native_callable(
    py: &PyToken<'_>,
    pointer: *mut u8,
    spec: NativeCallableSpec<'_>,
) -> bool {
    unsafe {
        if exception_pending(py) {
            return false;
        }
        let class = spec.kind.class(py);
        if exception_pending(py) {
            return false;
        }
        // These declaration inputs are borrowed by the caller. Pin them across
        // foreign owner-name inquiry and dictionary equality callbacks.
        let _declaration_owners = [spec.owner, spec.self_bits].map(|value| {
            value.and_then(|bits| {
                obj_from_bits(bits).as_ptr().map(|ptr| {
                    inc_ref_bits(py, bits);
                    crate::PtrDropGuard::preserving(py, ptr)
                })
            })
        });
        let name = if let Some(name) = spec
            .identity
            .map(|identity| NativeCallableName::Known(identity.name))
            .or(spec.name)
        {
            let Some(bits) = name.owned_bits(py) else {
                return false;
            };
            Some((
                bits,
                crate::PtrDropGuard::preserving(py, ptr_from_bits(bits)),
            ))
        } else {
            None
        };
        let qualified = if let Some(identity) = spec.identity {
            let Some(bits) = identity.qualname.owned_bits(py) else {
                return false;
            };
            Some((
                bits,
                crate::PtrDropGuard::preserving(py, ptr_from_bits(bits)),
            ))
        } else if let Some(name) = spec.name {
            let mut bytes = if let Some(owner) = spec.owner {
                let Ok(mut bytes) = owner_qualname_bytes(py, owner) else {
                    return false;
                };
                bytes.push(b'.');
                bytes
            } else {
                Vec::new()
            };
            bytes.extend_from_slice(name.bytes());
            let Some(bits) = dynamic_attr_name_bits(py, &bytes) else {
                return false;
            };
            Some((
                bits,
                crate::PtrDropGuard::preserving(py, ptr_from_bits(bits)),
            ))
        } else {
            None
        };
        let module = if let Some(identity) = spec.identity {
            let Some(bits) = identity.module.owned_bits(py) else {
                return false;
            };
            Some((
                bits,
                crate::PtrDropGuard::preserving(py, ptr_from_bits(bits)),
            ))
        } else {
            None
        };
        let mut texts = [None, None];
        for (text, value) in texts.iter_mut().zip([spec.text_signature, spec.doc]) {
            if let Some(value) = value {
                let Some(bits) = dynamic_attr_name_bits(py, value.as_bytes()) else {
                    return false;
                };
                *text = Some((
                    bits,
                    crate::PtrDropGuard::preserving(py, ptr_from_bits(bits)),
                ));
            }
        }
        let [signature, doc] = texts;

        // Python functions store __text_signature__ in their ordinary dict.
        // Native roles own it in the typed tail. Probe before mutation, retaining
        // the selected dict; a key callback may replace that public dictionary
        // or recursively promote the function, so recheck its live owner.
        let mut signature_source = None;
        loop {
            if NativeCallableKind::from_class(py, object_class_bits(pointer)).is_some() {
                break;
            }
            let dictionary = match crate::object::field_storage::current_dictionary(py, pointer) {
                Ok(Some(bits)) => bits,
                Ok(None) => break,
                Err(()) => return false,
            };
            inc_ref_bits(py, dictionary);
            let dictionary_ptr = ptr_from_bits(dictionary);
            let dictionary_owner = crate::PtrDropGuard::preserving(py, dictionary_ptr);
            if !crate::object::ops::dict_require_writable(py, dictionary_ptr) {
                return false;
            }
            let Some(key) = crate::NameId::DunderTextSignature.owned_bits(py) else {
                return false;
            };
            let _key_owner = crate::PtrDropGuard::preserving(py, ptr_from_bits(key));
            let Some(hash) = crate::object::ops::dict_key_hash(py, key) else {
                return false;
            };
            let entry = match crate::object::ops::dict_find_entry_kv_with_hash(
                py,
                dictionary_ptr,
                key,
                hash,
            ) {
                Ok(entry) => entry,
                Err(()) => return false,
            };
            if instance_dict_bits(pointer) != dictionary {
                continue;
            }
            if NativeCallableKind::from_class(py, object_class_bits(pointer)).is_some() {
                break;
            }
            if !crate::object::ops::dict_require_writable(py, dictionary_ptr) {
                return false;
            }
            signature_source = Some((dictionary_ptr, hash, entry, dictionary_owner));
            break;
        }
        if exception_pending(py) {
            return false;
        }

        // Dictionary callbacks above may have changed the executable. Validate
        // the declaration immediately before the callback-free publication.
        let fixed_kind = if let Some(convention) = spec.fixed_convention {
            let Some(kind) = fixed_bind_kind(convention) else {
                raise_exception::<()>(
                    py,
                    BuiltinExc::ValueError,
                    "expected a fixed calling convention",
                );
                return false;
            };
            let meta =
                |field: Field| crate::call::function::function_metadata_bits(py, pointer, field);
            let empty_tuple_or_none = |bits| {
                obj_from_bits(bits).is_none()
                    || obj_from_bits(bits).as_ptr().is_some_and(|ptr| {
                        object_type_id(ptr) == TYPE_ID_TUPLE
                            && crate::object::seq_access::len(ptr) == 0
                    })
            };
            let published_qualified = qualified
                .as_ref()
                .map(|(bits, _)| *bits)
                .or_else(|| Field::QualName.load(pointer));
            if published_qualified
                .and_then(|bits| crate::object::ops_format::string_obj_bytes(obj_from_bits(bits)))
                .is_none()
            {
                raise_exception::<()>(
                    py,
                    BuiltinExc::ValueError,
                    "fixed builtin requires a published string __qualname__",
                );
                return false;
            }
            if spec.kind != NativeCallableKind::Function
                || function_arity(pointer) != convention.arity()
                || !obj_from_bits(meta(Field::Varargs)).is_none()
                || !obj_from_bits(meta(Field::VarKeywords)).is_none()
                || !empty_tuple_or_none(meta(Field::KeywordOnlyNames))
                || !empty_tuple_or_none(meta(Field::Defaults))
                || !obj_from_bits(meta(Field::KeywordDefaults)).is_none()
            {
                raise_exception::<()>(
                    py,
                    BuiltinExc::ValueError,
                    "fixed builtin declaration does not match executable signature",
                );
                return false;
            }
            Some(MoltObject::from_int(kind).bits())
        } else {
            None
        };

        // Retaining the displaced class makes its existing edge replacement
        // callback-free. A rejected class edge changes neither dict nor fields.
        let old_class = object_class_bits(pointer);
        let _old_class_owner = obj_from_bits(old_class).as_ptr().map(|ptr| {
            inc_ref_bits(py, old_class);
            crate::PtrDropGuard::preserving(py, ptr)
        });
        if old_class != class
            && !object_replace_class_edge(py, pointer, class, ClassEdgeOwnership::Owned)
        {
            raise_exception::<u64>(
                py,
                BuiltinExc::SystemError,
                "native callable identity is already published",
            );
            return false;
        }

        // No allocation, lookup callback, or owner release below this point
        // until class, typed metadata, and binder facts have all been committed.
        let removed = signature_source
            .as_ref()
            .and_then(|(dict, hash, entry, _)| {
                entry.map(|(key, _)| {
                    crate::object::ops::dict_remove_identity_with_hash_deferred(
                        py, *dict, key, *hash,
                    )
                    .expect("prepared live signature entry")
                })
            });
        let text_signature = signature.as_ref().map(|(bits, _)| *bits).or_else(|| {
            signature_source
                .as_ref()
                .and_then(|(_, _, entry, _)| entry.map(|(_, value)| value))
        });
        let updates = [
            (
                Field::Owner,
                // A static method is a plain builtin function. Its declaring
                // class still selects its pinned argument count.
                spec.owner.filter(|_| {
                    spec.kind.is_descriptor() || spec.kind == NativeCallableKind::Function
                }),
            ),
            (Field::Name, name.as_ref().map(|(bits, _)| *bits)),
            (Field::QualName, qualified.as_ref().map(|(bits, _)| *bits)),
            (Field::Module, module.as_ref().map(|(bits, _)| *bits)),
            (Field::Doc, doc.as_ref().map(|(bits, _)| *bits)),
            (Field::TextSignature, text_signature),
            (Field::SelfValue, spec.self_bits),
            (Field::BindKind, fixed_kind),
        ];
        let retired =
            updates.map(|(field, bits)| bits.map(|bits| field.replace_deferred(py, pointer, bits)));
        // Fixed convention publication changes binding inputs. Invalidate
        // cached call shapes before any displaced owner can re-enter Python.
        if fixed_kind.is_some() {
            crate::call::function::commit_function_metadata_change(
                py,
                pointer,
                Field::BindKind.name().as_bytes(),
                true,
            );
        } else {
            crate::call::bind::refresh_function_requires_binder_flag(py, pointer);
        }
        molt_cpython_abi::api::errors::with_preserved_error(|| {
            drop(retired);
            drop(removed);
        });
        true
    }
}

/// A native classmethod may create a foreign wrapper for the live native type.
/// Hold that owner until the bound method or immediate call acquires custody.
pub(crate) struct NativeDescriptorReceiver<'guard> {
    bits: u64,
    owner: Option<crate::PtrDropGuard<'guard>>,
}

impl<'guard> NativeDescriptorReceiver<'guard> {
    pub(crate) fn borrowed(bits: u64) -> Self {
        Self { bits, owner: None }
    }

    unsafe fn owned_type(py: &'guard PyToken<'guard>, bits: u64) -> Self {
        Self {
            bits,
            owner: Some(crate::PtrDropGuard::new(
                py,
                obj_from_bits(bits).as_ptr().expect("owned real type"),
            )),
        }
    }

    pub(crate) fn bits(&self) -> u64 {
        self.bits
    }
}

impl Drop for NativeDescriptorReceiver<'_> {
    fn drop(&mut self) {
        if self.owner.is_some() {
            drop(self.owner.take());
        }
    }
}

/// CPython distinguishes invoking a slot wrapper from binding its descriptor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NativeDescriptorContext {
    Binding,
    Call,
}

/// Public native identity is a typed field, not the qualified binder label.
unsafe fn native_callable_name(pointer: *mut u8) -> Option<Vec<u8>> {
    unsafe {
        Field::Name
            .load(pointer)
            .and_then(|bits| crate::object::ops_format::string_obj_bytes(obj_from_bits(bits)))
    }
}

/// The stored tag of a fixed convention, which [`fixed_builtin_convention`]
/// reads back.
pub(crate) fn fixed_bind_kind(
    convention: molt_cpython_abi::api::cfunction::CFunctionConvention,
) -> Option<i64> {
    use molt_cpython_abi::api::cfunction::CFunctionConvention;
    match convention {
        CFunctionConvention::NoArgs => Some(BIND_KIND_FIXED_NOARGS),
        CFunctionConvention::OneObject => Some(BIND_KIND_FIXED_ONE_OBJECT),
        _ => None,
    }
}

/// The explicit convention is stored with the callable, never recovered from
/// its name, arity, or code address. Existing promotions leave this field alone.
pub(crate) unsafe fn fixed_builtin_convention(pointer: *mut u8) -> Option<CFunctionConvention> {
    match unsafe { Field::BindKind.load(pointer) }.and_then(|bits| obj_from_bits(bits).as_int()) {
        Some(BIND_KIND_FIXED_NOARGS) => Some(CFunctionConvention::NoArgs),
        Some(BIND_KIND_FIXED_ONE_OBJECT) => Some(CFunctionConvention::OneObject),
        _ => None,
    }
}

/// The name in the refusals of the argument parser of a native `__new__` or
/// `__init__`: the name of its class. `None` for any other callable.
///
/// # Safety
/// `pointer` is a live function under the GIL.
pub(crate) unsafe fn constructor_parser_name(py: &PyToken<'_>, pointer: *mut u8) -> Option<String> {
    unsafe {
        NativeCallableKind::from_class(py, object_class_bits(pointer))?;
        let name = crate::NameId::from_bits(py, Field::Name.load(pointer)?)?;
        if !matches!(name, crate::NameId::DunderNew | crate::NameId::DunderInit) {
            return None;
        }
        let owner = obj_from_bits(Field::Owner.load(pointer)?)
            .as_ptr()
            .filter(|&owner| object_type_id(owner) == TYPE_ID_TYPE)?;
        string_obj_to_owned(obj_from_bits(crate::class_name_bits(owner)))
    }
}

/// CPython's _PyObject_FunctionStr module prefix belongs to diagnostic display,
/// independently of __qualname__ and the executable convention. Read the native
/// metadata owner and preserve Python string bytes through the exception writer.
pub(crate) unsafe fn native_function_error_name(
    py: &PyToken<'_>,
    pointer: *mut u8,
) -> Result<Vec<u8>, ()> {
    unsafe {
        let Some(qualified) = Field::QualName
            .load(pointer)
            .filter(|bits| !obj_from_bits(*bits).is_none())
        else {
            raise_exception::<()>(py, BuiltinExc::AttributeError, "__qualname__");
            return Err(());
        };
        let module = Field::Module
            .load(pointer)
            .filter(|bits| !obj_from_bits(*bits).is_none());
        // CPython retires qualname, then module, after both %S conversions.
        // Array elements drop in that same order, including error returns.
        let _owners = [Some(qualified), module].map(|value| {
            value.and_then(|bits| {
                obj_from_bits(bits).as_ptr().map(|pointer| {
                    inc_ref_bits(py, bits);
                    crate::PtrDropGuard::preserving(py, pointer)
                })
            })
        });
        let mut prefix = None;
        if let Some(module) = module {
            let Some(builtins) = crate::NameId::Builtins.owned_bits(py) else {
                return Err(());
            };
            let _builtins = crate::PtrDropGuard::preserving(py, ptr_from_bits(builtins));
            let different = crate::molt_ne_attached_body(py, module, builtins);
            if exception_pending(py) {
                return Err(());
            }
            let include_module = is_truthy(py, obj_from_bits(different));
            dec_ref_bits(py, different);
            if exception_pending(py) {
                return Err(());
            }
            if include_module {
                let string = crate::molt_str_from_obj_attached_body(py, module);
                if exception_pending(py) {
                    return Err(());
                }
                prefix = crate::object::ops_format::string_obj_bytes(obj_from_bits(string));
                dec_ref_bits(py, string);
                if prefix.is_none() {
                    return Err(());
                }
            }
        }
        // Public Python __qualname__ accepts Unicode subclasses before
        // promotion. Honor their string protocol, as CPython's %S does.
        let string = crate::molt_str_from_obj_attached_body(py, qualified);
        if exception_pending(py) {
            return Err(());
        }
        let name = crate::object::ops_format::string_obj_bytes(obj_from_bits(string));
        dec_ref_bits(py, string);
        let Some(name) = name else {
            return Err(());
        };
        Ok(match prefix {
            Some(prefix) => [prefix.as_slice(), b".", &name].concat(),
            None => name,
        })
    }
}

/// Error labels read actual class storage, never __name__/__class__ hooks.
/// A failed foreign class inquiry remains the original native failure.
unsafe fn descriptor_class_name(py: &PyToken<'_>, class: u64) -> Result<Vec<u8>, ()> {
    unsafe {
        let bytes = if let Some(pointer) = obj_from_bits(class).as_ptr()
            && object_type_id(pointer) == TYPE_ID_TYPE
        {
            let name = crate::object::class_storage::class_c_name_bits(py, pointer)?;
            let bytes = crate::object::ops_format::string_obj_bytes(obj_from_bits(name));
            dec_ref_bits(py, name);
            bytes
        } else {
            let view = crate::object::class_layout::real_class_view(class).map_err(|()| {
                crate::cpython_abi_hooks::propagate_native_failure(
                    py,
                    "native descriptor class name",
                );
            })?;
            view.and_then(|view| {
                let name = (*view).tp_name;
                (!name.is_null()).then(|| std::ffi::CStr::from_ptr(name).to_bytes().to_vec())
            })
        };
        let Some(bytes) = bytes else {
            raise_exception::<()>(
                py,
                BuiltinExc::SystemError,
                "native descriptor class has no name",
            );
            return Err(());
        };
        let form = crate::TypeNameForm::TpName100;
        Ok(molt_cpython_abi::api::typeobj::c_type_name(&bytes, form).into_bytes())
    }
}

unsafe fn descriptor_received_type_name(py: &PyToken<'_>, value: u64) -> Result<Vec<u8>, ()> {
    unsafe {
        let class = crate::object::class_layout::real_type_bits(py, value).map_err(|()| {
            crate::cpython_abi_hooks::propagate_native_failure(py, "native receiver type");
        })?;
        let owner = NativeDescriptorReceiver::owned_type(py, class);
        descriptor_class_name(py, owner.bits())
    }
}

unsafe fn raise_descriptor_receiver_error(
    py: &PyToken<'_>,
    pointer: *mut u8,
    kind: NativeCallableKind,
    context: NativeDescriptorContext,
    declaring: u64,
    receiver: Option<u64>,
) -> Result<(), ()> {
    unsafe {
        let name = native_callable_name(pointer).unwrap_or_else(|| b"?".to_vec());
        let expected = descriptor_class_name(py, declaring)?;
        let message = if let Some(receiver) = receiver {
            if kind == NativeCallableKind::ClassMethodDescriptor {
                let is_type = if obj_from_bits(receiver)
                    .as_ptr()
                    .is_some_and(|pointer| object_type_id(pointer) == TYPE_ID_TYPE)
                {
                    true
                } else {
                    crate::object::class_layout::real_class_view(receiver)
                        .map_err(|()| {
                            crate::cpython_abi_hooks::propagate_native_failure(
                                py,
                                "native receiver type",
                            );
                        })?
                        .is_some()
                };
                if is_type {
                    let actual = descriptor_class_name(py, receiver)?;
                    [
                        b"descriptor '".as_slice(),
                        &name,
                        b"' requires a subtype of '",
                        &expected,
                        b"' but received '",
                        &actual,
                        b"'",
                    ]
                    .concat()
                } else {
                    let actual = descriptor_received_type_name(py, receiver)?;
                    [
                        b"descriptor '".as_slice(),
                        &name,
                        b"' for type '",
                        &expected,
                        b"' needs a type, not a '",
                        &actual,
                        b"' as arg 2",
                    ]
                    .concat()
                }
            } else {
                let actual = descriptor_received_type_name(py, receiver)?;
                if kind == NativeCallableKind::WrapperDescriptor
                    && context == NativeDescriptorContext::Call
                {
                    [
                        b"descriptor '".as_slice(),
                        &name,
                        b"' requires a '",
                        &expected,
                        b"' object but received a '",
                        &actual,
                        b"'",
                    ]
                    .concat()
                } else {
                    [
                        b"descriptor '".as_slice(),
                        &name,
                        b"' for '",
                        &expected,
                        b"' objects doesn't apply to a '",
                        &actual,
                        b"' object",
                    ]
                    .concat()
                }
            }
        } else if context == NativeDescriptorContext::Binding {
            [
                b"descriptor '".as_slice(),
                &name,
                b"' for type '",
                &expected,
                b"' needs either an object or a type",
            ]
            .concat()
        } else if kind == NativeCallableKind::MethodDescriptor {
            let qualified = Field::QualName
                .load(pointer)
                .and_then(|bits| crate::object::ops_format::string_obj_bytes(obj_from_bits(bits)))
                .unwrap_or(name);
            [
                b"unbound method ".as_slice(),
                &qualified,
                b"() needs an argument",
            ]
            .concat()
        } else {
            [
                b"descriptor '".as_slice(),
                &name,
                b"' of '",
                &expected,
                b"' object needs an argument",
            ]
            .concat()
        };
        crate::builtins::exceptions::raise_exception_bytes::<()>(
            py,
            BuiltinExc::TypeError,
            &message,
        );
        Ok(())
    }
}

/// Binding and direct calls share receiver admission and public metadata.
pub(crate) unsafe fn native_descriptor_receiver<'guard>(
    py: &'guard PyToken<'guard>,
    pointer: *mut u8,
    kind: NativeCallableKind,
    context: NativeDescriptorContext,
    owner: Option<u64>,
    instance: Option<u64>,
) -> Result<Option<NativeDescriptorReceiver<'guard>>, ()> {
    unsafe {
        if !kind.is_descriptor() {
            return Ok(None);
        }
        let receiver = if kind == NativeCallableKind::ClassMethodDescriptor {
            if let Some(owner) = owner {
                Some(NativeDescriptorReceiver::borrowed(owner))
            } else if let Some(instance) = instance {
                let class =
                    crate::object::class_layout::real_type_bits(py, instance).map_err(|()| {
                        crate::cpython_abi_hooks::propagate_native_failure(
                            py,
                            "native receiver type",
                        );
                    })?;
                Some(NativeDescriptorReceiver::owned_type(py, class))
            } else {
                None
            }
        } else {
            instance.map(NativeDescriptorReceiver::borrowed)
        };
        let declaring = Field::Owner
            .load(pointer)
            .unwrap_or(MoltObject::none().bits());
        let Some(receiver) = receiver else {
            if context == NativeDescriptorContext::Call
                || kind == NativeCallableKind::ClassMethodDescriptor
            {
                raise_descriptor_receiver_error(py, pointer, kind, context, declaring, None)?;
                return Err(());
            }
            return Ok(None);
        };
        let valid = if !obj_from_bits(declaring).is_none() {
            if kind == NativeCallableKind::ClassMethodDescriptor {
                crate::object::class_layout::try_is_real_subtype(py, receiver.bits(), declaring)
            } else {
                crate::object::class_layout::try_is_real_instance(py, receiver.bits(), declaring)
            }
            .map_err(|()| {
                crate::cpython_abi_hooks::propagate_native_failure(py, "native receiver admission");
            })?
        } else {
            false
        };
        if !valid {
            raise_descriptor_receiver_error(
                py,
                pointer,
                kind,
                context,
                declaring,
                Some(receiver.bits()),
            )?;
            return Err(());
        }
        Ok(Some(receiver))
    }
}

/// Repr reads public identity without exposing private binder storage.
pub(crate) unsafe fn native_callable_repr(py: &PyToken<'_>, public: *mut u8) -> Option<Vec<u8>> {
    unsafe {
        let kind = NativeCallableKind::from_class(py, object_class_bits(public))?;
        let bound = object_type_id(public) == TYPE_ID_BOUND_METHOD;
        let function = if bound {
            obj_from_bits(bound_method_func_bits(public)).as_ptr()?
        } else {
            public
        };
        let name = native_callable_name(function).unwrap_or_default();
        if kind.is_descriptor() {
            let declaring = Field::Owner
                .load(function)
                .unwrap_or(MoltObject::none().bits());
            let owner = if obj_from_bits(declaring).is_none() {
                Vec::new()
            } else {
                crate::builtins::classes::class_tp_name(py, declaring)
            };
            let label = if kind == NativeCallableKind::WrapperDescriptor {
                b"<slot wrapper '".as_slice()
            } else {
                b"<method '".as_slice()
            };
            let mut out = label.to_vec();
            out.extend_from_slice(&name);
            if crate::builtins::types::descriptor_repr_names_owner(py, declaring) {
                out.extend_from_slice(b"' of '");
                out.extend_from_slice(&owner);
                out.extend_from_slice(b"' objects>");
            } else {
                out.extend_from_slice(b"'>");
            }
            return Some(out);
        }
        if bound {
            let receiver = bound_method_self_bits(public);
            let class = match crate::object::class_layout::real_type_bits(py, receiver) {
                Ok(class) => class,
                Err(()) => {
                    crate::cpython_abi_hooks::propagate_native_failure(py, "native receiver type");
                    return None;
                }
            };
            let receiver_type = crate::builtins::classes::class_tp_name(py, class);
            dec_ref_bits(py, class);
            let address = obj_from_bits(receiver)
                .as_ptr()
                .map_or(receiver as usize, |ptr| ptr as usize);
            let mut out = if kind == NativeCallableKind::MethodWrapper {
                let mut out = b"<method-wrapper '".to_vec();
                out.extend_from_slice(&name);
                out.extend_from_slice(b"' of ");
                out
            } else {
                let mut out = b"<built-in method ".to_vec();
                out.extend_from_slice(&name);
                out.extend_from_slice(b" of ");
                out
            };
            out.extend_from_slice(&receiver_type);
            out.extend_from_slice(format!(" object at 0x{address:x}>").as_bytes());
            return Some(out);
        }
        Some(if name.is_empty() {
            b"<built-in function>".to_vec()
        } else {
            let mut out = b"<built-in function ".to_vec();
            out.extend_from_slice(&name);
            out.push(b'>');
            out
        })
    }
}
/// The class whose native constructor `function` publishes, when the admission of
/// a call must ask `tp_new_wrapper`'s question. A C type's own wrapper asks it,
/// and so does the body of `object.__new__`, which compiled code also enters.
pub(crate) unsafe fn admitted_constructor(py: &PyToken<'_>, function: *mut u8) -> Option<u64> {
    unsafe {
        if Field::Name.load(function) != Some(crate::NameId::DunderNew.bits(py))
            || crate::cpython_abi_hooks::is_cext_callable(function)
        {
            return None;
        }
        let new = MoltObject::from_ptr(function).bits();
        crate::object::class_storage::native_new_declarer(py, new)
            .filter(|&declaring| declaring != builtin_classes(py).object)
    }
}

/// Receiver validation for direct Python calls, before variadic ABI packing.
/// CPython asks the question of `tp_new_wrapper` here for every native `__new__`,
/// so no constructor body asks it. `type.__call__` runs `tp_new` itself.
pub(crate) unsafe fn admit_native_call(
    py: &PyToken<'_>,
    function: *mut u8,
    receiver: Option<u64>,
    origin: crate::call::bind::ReceiverOrigin,
) -> bool {
    unsafe {
        let Some(kind) = NativeCallableKind::from_class(py, object_class_bits(function)) else {
            return true;
        };
        if !kind.is_descriptor() {
            // A foreign class is no managed receiver; the body refuses it.
            return origin == crate::call::bind::ReceiverOrigin::TypeCall
                || admitted_constructor(py, function).is_none_or(|declaring| {
                    use crate::builtins::type_ops::native_constructor_receiver;
                    receiver
                        .and_then(|class| obj_from_bits(class).as_ptr())
                        .is_some_and(|class| object_type_id(class) == crate::TYPE_ID_FOREIGN)
                        || native_constructor_receiver(py, declaring, receiver).is_some()
                });
        }
        let (owner, instance) = if kind == NativeCallableKind::ClassMethodDescriptor {
            (receiver, None)
        } else {
            (None, receiver)
        };
        // Option marks an absent C operand. Python None is a real receiver;
        // only the Python-visible __get__ wrapper normalizes its sentinel.
        match native_descriptor_receiver(
            py,
            function,
            kind,
            NativeDescriptorContext::Call,
            owner,
            instance,
        ) {
            Ok(Some(_)) => true,
            Err(()) => false,
            Ok(None) => {
                raise_exception::<u64>(
                    py,
                    BuiltinExc::SystemError,
                    "native descriptor call admitted no receiver",
                );
                false
            }
        }
    }
}

/// `owner.name` as the C parser spells it: a bound call reports its receiver
/// when that is a class and the type of its receiver otherwise
/// (`meth_get__qualname__`), an explicit descriptor its declaring class. A class
/// method descriptor binds before it calls, so it always reports its receiver.
unsafe fn native_method_error_name(
    py: &PyToken<'_>,
    function: *mut u8,
    receiver_origin: crate::call::bind::ReceiverOrigin,
    receiver: Option<u64>,
) -> Result<Vec<u8>, ()> {
    unsafe {
        let bound = receiver_origin == crate::call::bind::ReceiverOrigin::Bound
            || NativeCallableKind::from_class(py, object_class_bits(function))
                == Some(NativeCallableKind::ClassMethodDescriptor);
        let owner = match bound {
            false => NativeDescriptorReceiver::borrowed(
                Field::Owner
                    .load(function)
                    .unwrap_or(MoltObject::none().bits()),
            ),
            true => {
                let Some(receiver) = receiver else {
                    raise_exception::<()>(
                        py,
                        BuiltinExc::SystemError,
                        "bound native call has no receiver",
                    );
                    return Err(());
                };
                if obj_from_bits(receiver)
                    .as_ptr()
                    .is_some_and(|pointer| object_type_id(pointer) == TYPE_ID_TYPE)
                {
                    NativeDescriptorReceiver::borrowed(receiver)
                } else {
                    let class = match crate::object::class_layout::real_type_bits(py, receiver) {
                        Ok(class) => class,
                        Err(()) => {
                            crate::cpython_abi_hooks::propagate_native_failure(
                                py,
                                "native receiver type",
                            );
                            return Err(());
                        }
                    };
                    NativeDescriptorReceiver::owned_type(py, class)
                }
            }
        };
        let mut message = match owner_qualname_bytes(py, owner.bits()) {
            Ok(name) => name,
            Err(()) => return Err(()),
        };
        let Some(name) = native_callable_name(function) else {
            raise_exception::<()>(py, BuiltinExc::SystemError, "native descriptor has no name");
            return Err(());
        };
        message.push(b'.');
        message.extend_from_slice(&name);
        Ok(message)
    }
}

/// Whether the C parser of `function` names it through its receiver.
fn names_receiver(kind: Option<NativeCallableKind>) -> bool {
    matches!(
        kind,
        Some(NativeCallableKind::MethodDescriptor | NativeCallableKind::ClassMethodDescriptor)
    )
}

/// CPython's refusal of every keyword of a native callable that takes none.
/// `receiver` is the first positional argument. False: the callable is not
/// native.
#[cold]
pub(crate) unsafe fn raise_native_keywords(
    py: &PyToken<'_>,
    function: *mut u8,
    receiver_origin: crate::call::bind::ReceiverOrigin,
    receiver: Option<u64>,
) -> bool {
    use crate::builtins::functions::BuiltinBindingPolicy;
    unsafe {
        let kind = NativeCallableKind::from_class(py, object_class_bits(function));
        if kind.is_none() {
            return false;
        }
        // `cfunction_call` (METH_VARARGS) names the bare function; the
        // vectorcall entries name the qualified one.
        let bare = Field::BindKind
            .load(function)
            .and_then(|bits| obj_from_bits(bits).as_int())
            .and_then(BuiltinBindingPolicy::from_abi)
            == Some(BuiltinBindingPolicy::UnpackTuple);
        let name = if let Some(class) = constructor_parser_name(py, function) {
            Ok(class.into_bytes())
        } else if kind == Some(NativeCallableKind::WrapperDescriptor) {
            Ok([
                b"wrapper ".to_vec(),
                native_callable_name(function).unwrap_or_default(),
            ]
            .concat())
        } else if names_receiver(kind) {
            native_method_error_name(py, function, receiver_origin, receiver)
        } else if bare && let Some(name) = native_callable_name(function) {
            Ok(name)
        } else {
            native_function_error_name(py, function)
        };
        if let Ok(name) = name {
            crate::builtins::exceptions::raise_exception_bytes::<()>(
                py,
                BuiltinExc::TypeError,
                &ArgumentDiagnostics::no_keywords(&name),
            );
        }
        true
    }
}

/// Raise the pinned C parser's error for a number of arguments that the binder
/// has refused, so a successful call never reads the captured parser.
/// `positional` starts with the receiver, except for a static method, which has
/// none. False: no captured parser refuses this count, and the caller raises
/// its own error.
#[cold]
pub(crate) unsafe fn raise_native_argument_count(
    py: &PyToken<'_>,
    function: *mut u8,
    receiver_origin: crate::call::bind::ReceiverOrigin,
    positional: &[u64],
) -> bool {
    use crate::intrinsics::public_objects_generated::{MethodArguments, method_arguments};
    unsafe {
        let kind = NativeCallableKind::from_class(py, object_class_bits(function));
        // A default fills an absent slot, so the shape alone gives no count.
        let fixed_slots = function_arity_usize(function)
            .filter(|_| crate::call::bind::positional_default_count(py, function) == Some(0));
        if kind == Some(NativeCallableKind::WrapperDescriptor) {
            let (Some(slots), Some(name)) = (
                fixed_slots.and_then(|slots| slots.checked_sub(1)),
                native_callable_name(function),
            ) else {
                return false;
            };
            raise_exception::<()>(
                py,
                BuiltinExc::TypeError,
                &crate::builtins::types::wrappers::slot_wrapper_count_error(
                    py,
                    &String::from_utf8_lossy(&name),
                    slots,
                    slots,
                    positional.len().saturating_sub(1),
                ),
            );
            return true;
        }
        let (receiver, supplied) = if names_receiver(kind) {
            match positional.split_first() {
                Some((&receiver, supplied)) => (Some(receiver), supplied),
                None => return false,
            }
        } else if kind == Some(NativeCallableKind::Function) {
            (None, positional)
        } else {
            return false;
        };
        let given = supplied.len();
        let name = Field::Name
            .load(function)
            .and_then(|bits| crate::NameId::from_bits(py, bits));
        let accepted = Field::Owner
            .load(function)
            .zip(name)
            .and_then(|(owner, name)| {
                method_arguments(
                    builtin_classes(py),
                    owner,
                    name,
                    crate::object::ops_sys::runtime_target_minor(py),
                )
            });
        let refused = match (accepted, name) {
            (Some(MethodArguments::Range(minimum, maximum)), Some(name)) => {
                if (minimum..=maximum).contains(&given) {
                    return false;
                }
                let message = ArgumentDiagnostics {
                    function: Some(name.as_str()),
                }
                .positional_range(minimum, maximum, given);
                raise_exception::<()>(py, BuiltinExc::TypeError, &message);
                return true;
            }
            (Some(MethodArguments::OneObject), _) => CFunctionConvention::OneObject,
            (Some(MethodArguments::NoArguments), _) => CFunctionConvention::NoArgs,
            (Some(MethodArguments::Other), _) => return false,
            // Without a captured parser, a method whose only native slot is the
            // receiver has CPython's METH_NOARGS contract, and one with a
            // second required slot has METH_O.
            _ => {
                let Some(convention) = receiver
                    .and(fixed_slots)
                    .and_then(|slots| slots.checked_sub(1))
                    .and_then(|slots| {
                        CFunctionConvention::from_fixed_positional_count(slots as u64)
                    })
                else {
                    return false;
                };
                convention
            }
        };
        let Some(error) = refused.argument_error(given, 0) else {
            return false;
        };
        if let Ok(name) = native_method_error_name(py, function, receiver_origin, receiver) {
            crate::builtins::exceptions::raise_exception_bytes::<()>(
                py,
                BuiltinExc::TypeError,
                &error.message(&name),
            );
        }
        true
    }
}

pub(crate) unsafe fn admit_native_callable(
    py: &PyToken<'_>,
    callable: u64,
    positional: &[u64],
) -> bool {
    use crate::call::bind::ReceiverOrigin as Origin;
    unsafe {
        let Some(pointer) = obj_from_bits(callable).as_ptr() else {
            return true;
        };
        match object_type_id(pointer) {
            TYPE_ID_FUNCTION => {
                admit_native_call(py, pointer, positional.first().copied(), Origin::Explicit)
            }
            TYPE_ID_BOUND_METHOD => {
                let Some(function) = obj_from_bits(bound_method_func_bits(pointer)).as_ptr() else {
                    return true;
                };
                object_type_id(function) != TYPE_ID_FUNCTION
                    || admit_native_call(
                        py,
                        function,
                        Some(bound_method_self_bits(pointer)),
                        Origin::Bound,
                    )
            }
            _ => true,
        }
    }
}

include!("../../attached_exports_generated/builtins/functions/native_callable.rs");
