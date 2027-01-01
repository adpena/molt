//! The C types in the hierarchy of a managed class (HF-1457).
//!
//! A class whose best base is a C type makes C objects. The live `PyTypeObject`
//! owns the storage facts of that base and `molt_cpython_abi` computes what the
//! class adds. This module reads those facts for the class model. It keeps none.

use super::class_storage::{ClassConstructor, ClassSlotPolicy};
use crate::builtins::type_names::{class_type_name, object_type_name};
use crate::object::ops_sys::runtime_target_at_least;
use crate::{
    BuiltinExc, MoltObject, PyToken, TYPE_ID_FOREIGN, TYPE_ID_TYPE, TypeNameForm, builtin_classes,
    dec_ref_bits, obj_from_bits, object_type_id, raise_exception,
};
use molt_cpython_abi::abi_types::{
    InstanceMaker, Py_TPFLAGS_BASETYPE, Py_TPFLAGS_MANAGED_DICT, Py_TPFLAGS_TYPE_SUBCLASS,
    PyBaseObject_Type, PyObject, PyTypeObject, instance_maker,
};
use molt_cpython_abi::api::refcount::ProtectedPyObject;
use molt_cpython_abi::api::typeobj::{self, StorageLimit};
use molt_cpython_abi::bridge::{GLOBAL_BRIDGE, owned_native_result_to_runtime};
use molt_cpython_abi::hooks::DecodedHandleResult;

/// Why a class cannot derive from its bases.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum BaseRefusal {
    /// The base is not a type.
    NotAType(u64),
    /// The type does not allow subclasses (`Py_TPFLAGS_BASETYPE`).
    NotAcceptable(u64),
    /// A C type over a class of the runtime that cannot make C objects.
    ManagedStorage {
        base: u64,
        root: u64,
        limit: StorageLimit,
    },
    /// The metaclass is a C type. Its instances are C structs, and the runtime
    /// keeps a Python class in its own record.
    NativeMetaclass(u64),
    /// Two bases have storages and neither extends the other.
    LayoutConflict,
    /// The C side failed and left its own error.
    Native(&'static str),
}

impl BaseRefusal {
    pub(crate) fn raise(self, py: &PyToken<'_>) {
        let message = match self {
            // CPython's `best_base`. From 3.15 it names the type of the base.
            Self::NotAType(base) if runtime_target_at_least(py, 3, 15) => {
                let name = object_type_name(py, TypeNameForm::FullName, base);
                format!("bases must be types; got '{name}'")
            }
            Self::NotAType(_) => "bases must be types".to_owned(),
            Self::NotAcceptable(base) => {
                let name = class_type_name(py, TypeNameForm::TpName100, base);
                format!("type '{name}' is not an acceptable base type")
            }
            Self::ManagedStorage { base, root, limit } => {
                let base = class_type_name(py, TypeNameForm::TpName100, base);
                let root = class_type_name(py, TypeNameForm::TpName100, root);
                let own = match limit {
                    StorageLimit::RuntimeConstructor => "it has no tp_new of its own, and ",
                    _ => "",
                };
                let why = limit.reason(&root);
                format!("C type '{base}' cannot be a base: {own}{why}")
            }
            Self::NativeMetaclass(metaclass) => {
                let name = class_type_name(py, TypeNameForm::TpName100, metaclass);
                format!(
                    "C type '{name}' cannot be the metaclass of a Python class: \
                     Molt owns the storage of a class"
                )
            }
            Self::LayoutConflict => "multiple bases have instance lay-out conflict".to_owned(),
            Self::Native(operation) => {
                crate::cpython_abi_hooks::propagate_native_failure(py, operation);
                return;
            }
        };
        raise_exception::<()>(py, BuiltinExc::TypeError, &message);
    }
}

/// A base that passed admission, by the owner of its storage facts.
#[derive(Clone, Copy)]
pub(crate) enum BaseStorage {
    Managed(*mut u8),
    Native(*mut PyTypeObject),
}

impl BaseStorage {
    /// # Safety
    /// The caller keeps `base` alive while it uses the result.
    pub(crate) unsafe fn admit(py: &PyToken<'_>, base: u64) -> Result<Self, BaseRefusal> {
        unsafe {
            let class = (obj_from_bits(base).as_ptr()).ok_or(BaseRefusal::NotAType(base))?;
            if object_type_id(class) == TYPE_ID_TYPE {
                return Ok(Self::Managed(class));
            }
            let view = super::class_layout::real_class_view(base)
                .map_err(|()| BaseRefusal::Native("base type"))?
                .ok_or(BaseRefusal::NotAType(base))?;
            if typeobj::PyType_Ready(view) < 0 {
                return Err(BaseRefusal::Native("base readiness"));
            }
            if (*view).tp_flags & Py_TPFLAGS_BASETYPE == 0 {
                return Err(BaseRefusal::NotAcceptable(base));
            }
            let metaclass = crate::type_of_bits(py, base);
            if is_native_metaclass(metaclass) {
                return Err(BaseRefusal::NativeMetaclass(metaclass));
            }
            let mut ancestor = (*view).tp_base;
            while !ancestor.is_null() {
                if let Some(root) = managed_handle(ancestor.cast()) {
                    let storage = obj_from_bits(root)
                        .as_ptr()
                        .map(|root| makes_c_objects(root));
                    if root != builtin_classes(py).object
                        && storage != Some(true)
                        && let Some(limit) = typeobj::storage_limit(view, ancestor)
                    {
                        return Err(BaseRefusal::ManagedStorage { base, root, limit });
                    }
                    break;
                }
                ancestor = (*ancestor).tp_base;
            }
            Ok(Self::Native(view))
        }
    }

    /// The capabilities that instances of the base have.
    pub(crate) unsafe fn slot_policy(self) -> Option<ClassSlotPolicy> {
        unsafe {
            match self {
                Self::Managed(class) => super::layout::class_slot_policy(class),
                Self::Native(view) => {
                    let storage = typeobj::native_storage(view);
                    Some(ClassSlotPolicy {
                        allows_dict: storage.dictionary,
                        allows_weakref: storage.weakrefs,
                        variable_sized: storage.variable_sized,
                    })
                }
            }
        }
    }

    /// Whether a Python class can derive from the base. `admit` refused a C type
    /// without `Py_TPFLAGS_BASETYPE`.
    pub(crate) unsafe fn accepts_subclasses(self, py: &PyToken<'_>) -> bool {
        match self {
            Self::Managed(class) => unsafe { !super::class_is_not_base(py, class) },
            Self::Native(_) => true,
        }
    }
}

/// Whether `value` is a C type whose instances are classes.
pub(crate) unsafe fn is_native_metaclass(value: u64) -> bool {
    unsafe {
        (obj_from_bits(value).as_ptr())
            .and_then(|class| view(class))
            .is_some_and(|view| (*view).tp_flags & Py_TPFLAGS_TYPE_SUBCLASS != 0)
    }
}

/// Whether the instances of a managed class are C objects.
pub(crate) unsafe fn makes_c_objects(class: *mut u8) -> bool {
    unsafe {
        object_type_id(class) == TYPE_ID_TYPE
            && super::class_instance_type_id(class) == TYPE_ID_FOREIGN
    }
}

/// The C type behind `class`. None for a managed class and for a C object that
/// is no type.
pub(crate) unsafe fn view(class: *mut u8) -> Option<*mut PyTypeObject> {
    unsafe {
        if object_type_id(class) != TYPE_ID_FOREIGN {
            return None;
        }
        let object: *mut PyObject =
            std::ptr::with_exposed_provenance_mut(super::foreign::foreign_ptr_from_obj(class));
        (typeobj::PyType_Check(object) != 0).then_some(object.cast())
    }
}

/// The handle of a C object that the runtime manages. The C owner keeps it.
unsafe fn managed_handle(object: *mut PyObject) -> Option<u64> {
    if object.is_null() {
        return None;
    }
    (GLOBAL_BRIDGE.observed_handle_for_pyobj(object)).map(|handle| handle.bits())
}

/// The namespace of a class of an MRO, borrowed: a managed class owns its
/// dictionary, and a C type owns `tp_dict`.
pub(crate) unsafe fn namespace(class: *mut u8) -> Option<*mut u8> {
    unsafe {
        let bits = match view(class) {
            Some(view) => managed_handle((*view).tp_dict)?,
            None if object_type_id(class) == TYPE_ID_TYPE => crate::class_dict_bits(class),
            None => return None,
        };
        obj_from_bits(bits).as_ptr()
    }
}

/// The classes of `tp_mro`, borrowed: the tuple of the C type owns each one.
pub(crate) unsafe fn mro(class: *mut u8) -> Option<Vec<u64>> {
    unsafe {
        let tuple = obj_from_bits(managed_handle((*view(class)?).tp_mro)?).as_ptr()?;
        super::seq_access::with_immutable_tuple_slice(tuple, |mro| mro.to_vec())
    }
}

/// The solid owner of an admitted C type, borrowed: it is in the MRO of `view`.
pub(crate) unsafe fn solid_owner(
    py: &PyToken<'_>,
    view: *mut PyTypeObject,
) -> Result<u64, BaseRefusal> {
    const FAILED: BaseRefusal = BaseRefusal::Native("base layout");
    unsafe {
        let owner = typeobj::native_solid_owner(view).ok_or(FAILED)?;
        let bits = GLOBAL_BRIDGE
            .molt_value_for_pyobj(owner.as_ptr())
            .ok_or(FAILED)?;
        dec_ref_bits(py, bits);
        Ok(bits)
    }
}

/// Whether a C type has no constructor that makes its C objects. Its subclasses
/// inherit the absence.
pub(crate) unsafe fn lacks_constructor(class: *mut u8) -> bool {
    unsafe { view(class).is_some_and(|view| !typeobj::makes_c_instances(view)) }
}

/// The constructor of a C type: `object`'s, its own `tp_new`, or that of the
/// runtime class whose adapter it inherits.
pub(crate) unsafe fn constructor(class: *mut u8) -> Option<ClassConstructor> {
    unsafe {
        let view = view(class).filter(|&view| typeobj::makes_c_instances(view))?;
        if let InstanceMaker::Runtime(maker) = instance_maker(view) {
            let declaring = obj_from_bits(managed_handle(maker.declaring().cast())?).as_ptr()?;
            return Some(ClassConstructor::of(declaring));
        }
        let own = (*view).tp_new?;
        let object = (&raw const PyBaseObject_Type.tp_new).read();
        Some(
            if object.is_some_and(|new| std::ptr::fn_addr_eq(new, own)) {
                ClassConstructor::Object
            } else {
                ClassConstructor::Native(MoltObject::from_ptr(class).bits())
            },
        )
    }
}

/// The C view of a managed class, borrowed from its handle.
unsafe fn class_view(py: &PyToken<'_>, class: *mut u8) -> Option<*mut PyTypeObject> {
    let bits = MoltObject::from_ptr(class).bits();
    let view = unsafe { GLOBAL_BRIDGE.handle_to_borrowed_pyobj(bits) };
    if view.is_null() {
        crate::cpython_abi_hooks::propagate_native_failure(py, "class view");
        return None;
    }
    Some(view.cast())
}

/// Take a new C reference as an owned runtime value.
unsafe fn owned_result(
    py: &PyToken<'_>,
    object: *mut PyObject,
    operation: &'static str,
) -> Result<u64, ()> {
    match unsafe { owned_native_result_to_runtime(object) }.decode() {
        DecodedHandleResult::Ok(bits) => Ok(bits),
        _ => {
            crate::cpython_abi_hooks::propagate_native_failure(py, operation);
            Err(())
        }
    }
}

/// CPython's `object_new` for a class that makes C objects.
pub(crate) unsafe fn allocate(py: &PyToken<'_>, class: *mut u8) -> u64 {
    unsafe {
        let Some(view) = class_view(py, class) else {
            return MoltObject::none().bits();
        };
        owned_result(
            py,
            typeobj::PyType_GenericAlloc(view, 0),
            "instance allocation",
        )
        .unwrap_or(MoltObject::none().bits())
    }
}

/// Whether `bits` is a class: a managed class or a C type.
pub(crate) fn is_class(bits: u64) -> bool {
    obj_from_bits(bits).as_ptr().is_some_and(|class| unsafe {
        object_type_id(class) == TYPE_ID_TYPE || view(class).is_some()
    })
}

/// Refuse to make an instance of the C type `class` by `root.__new__`: that is
/// a C struct, and the runtime class `root` makes Molt objects.
pub(crate) fn refuse_instance(py: &PyToken<'_>, class: u64, root: u64) {
    unsafe {
        let view = |class| super::class_layout::real_class_view(class);
        match (view(class), view(root)) {
            (Ok(Some(class)), Ok(Some(root))) => {
                let message = typeobj::instance_refusal(class, root);
                raise_exception::<()>(py, BuiltinExc::TypeError, &message);
            }
            _ => {
                crate::cpython_abi_hooks::propagate_native_failure(py, "base type");
            }
        }
    }
}

/// `__qualname__` of a class as one owned reference, read without attribute
/// lookup.
pub(crate) unsafe fn qualname(py: &PyToken<'_>, class: *mut u8) -> Result<u64, ()> {
    unsafe {
        match view(class) {
            Some(view) => owned_result(py, typeobj::PyType_GetQualName(view), "type name"),
            None => {
                let name = super::layout::class_qualname_bits(class);
                crate::inc_ref_bits(py, name);
                Ok(name)
            }
        }
    }
}

/// The C object behind a wrapper.
pub(crate) unsafe fn object(value: *mut u8) -> Option<*mut PyObject> {
    unsafe {
        (object_type_id(value) == TYPE_ID_FOREIGN).then(|| {
            std::ptr::with_exposed_provenance_mut(super::foreign::foreign_ptr_from_obj(value))
        })
    }
}

/// CPython's admission of a default state in `object_getstate_default`: every
/// byte of the instance must be the head, the dictionary, the weak reference
/// list or a declared slot.
pub(crate) unsafe fn require_complete_state(
    py: &PyToken<'_>,
    object: *mut PyObject,
    slots: usize,
) -> Result<(), ()> {
    unsafe {
        let class = (*object).ob_type;
        let value = GLOBAL_BRIDGE
            .molt_value_for_pyobj(object)
            .ok_or_else(|| crate::cpython_abi_hooks::propagate_native_failure(py, "state"))?;
        let name = object_type_name(py, TypeNameForm::TpName200, value);
        dec_ref_bits(py, value);
        let message = if (*class).tp_itemsize != 0 {
            format!("cannot pickle {name} objects")
        } else {
            let own_dictionary =
                (*class).tp_dictoffset != 0 && (*class).tp_flags & Py_TPFLAGS_MANAGED_DICT == 0;
            let words =
                slots + usize::from(own_dictionary) + usize::from((*class).tp_weaklistoffset > 0);
            let known = size_of::<PyObject>() + words * size_of::<*mut PyObject>();
            if usize::try_from((*class).tp_basicsize).is_ok_and(|size| size <= known) {
                return Ok(());
            }
            format!("cannot pickle '{name}' object")
        };
        raise_exception::<()>(py, BuiltinExc::TypeError, &message);
        Err(())
    }
}

/// Whether the type of a C object has a constructor that makes C objects.
pub(crate) unsafe fn has_constructor(object: *mut PyObject) -> bool {
    unsafe { typeobj::makes_c_instances((*object).ob_type) }
}

/// The word of the slot at `offset` that `owner` declares, in one C object.
unsafe fn slot(
    py: &PyToken<'_>,
    object: *mut PyObject,
    owner: *mut u8,
    offset: usize,
) -> Result<*mut *mut PyObject, ()> {
    unsafe {
        let view = class_view(py, owner).ok_or(())?;
        typeobj::subtype_slot(object, view, offset).ok_or_else(|| {
            raise_exception::<()>(
                py,
                BuiltinExc::SystemError,
                "managed slot is absent from its C layout",
            );
        })
    }
}

/// Read a slot: one new reference, or None for an empty slot.
pub(crate) unsafe fn slot_get(
    py: &PyToken<'_>,
    object: *mut PyObject,
    owner: *mut u8,
    offset: usize,
) -> Result<Option<u64>, ()> {
    unsafe {
        let value = *slot(py, object, owner, offset)?;
        if value.is_null() {
            return Ok(None);
        }
        let bits = GLOBAL_BRIDGE.molt_value_for_pyobj(value);
        if bits.is_none() {
            crate::cpython_abi_hooks::propagate_native_failure(py, "slot value");
        }
        bits.map(Some).ok_or(())
    }
}

/// Write or empty a slot. The result says whether it held a value.
pub(crate) unsafe fn slot_replace(
    py: &PyToken<'_>,
    object: *mut PyObject,
    owner: *mut u8,
    offset: usize,
    value: Option<u64>,
) -> Result<bool, ()> {
    unsafe {
        let slot = slot(py, object, owner, offset)?;
        let new = match value {
            Some(value) => {
                crate::inc_ref_bits(py, value);
                let new = GLOBAL_BRIDGE.owned_handle_to_pyobj(value);
                if new.is_null() {
                    crate::cpython_abi_hooks::propagate_native_failure(py, "slot value");
                    return Err(());
                }
                new
            }
            None => std::ptr::null_mut(),
        };
        // The store comes first: the old value can run a finalizer that reads
        // the slot.
        let old = slot.replace(new);
        let old = super::foreign::NativeObjectOwner::from_owned(old);
        Ok(!old.as_ptr().is_null())
    }
}

pub(crate) unsafe fn has_dictionary(object: *mut PyObject) -> bool {
    unsafe { typeobj::native_storage((*object).ob_type) }.dictionary
}

/// `__dict__` of a C object: the dictionary, which the first read makes.
pub(crate) unsafe fn dictionary(py: &PyToken<'_>, object: *mut PyObject) -> Result<u64, ()> {
    unsafe {
        let dictionary =
            molt_cpython_abi::api::object::PyObject_GenericGetDict(object, std::ptr::null_mut());
        owned_result(py, dictionary, "instance dictionary")
    }
}

/// Replace or empty `__dict__` of a C object.
pub(crate) unsafe fn replace_dictionary(
    py: &PyToken<'_>,
    object: *mut PyObject,
    value: Option<u64>,
) -> Result<(), ()> {
    unsafe {
        if let Some(value) = value
            && !obj_from_bits(value)
                .as_ptr()
                .is_some_and(|value| object_type_id(value) == crate::TYPE_ID_DICT)
        {
            let message = format!(
                "__dict__ must be set to a dictionary, not a '{}'",
                object_type_name(py, TypeNameForm::TpName200, value)
            );
            raise_exception::<()>(py, BuiltinExc::TypeError, &message);
            return Err(());
        }
        let new = value.map(|value| {
            crate::inc_ref_bits(py, value);
            ProtectedPyObject::from_owned(GLOBAL_BRIDGE.owned_handle_to_pyobj(value))
        });
        if new.as_ref().is_some_and(|new| new.as_ptr().is_null())
            || molt_cpython_abi::api::object::PyObject_GenericSetDict(
                object,
                new.as_ref()
                    .map_or(std::ptr::null_mut(), |new| new.as_ptr()),
                std::ptr::null_mut(),
            ) < 0
        {
            crate::cpython_abi_hooks::propagate_native_failure(py, "instance dictionary");
            return Err(());
        }
        Ok(())
    }
}
