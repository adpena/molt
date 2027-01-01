//! The storage of a Python class whose best base is a C type (HF-1457).
//!
//! The instance is one C object: the base's struct, then the declared slots.
//! `subtype_layout` is the only computation of that tail. The runtime seals its
//! rows from it, and the C view of the class publishes it in the fields that
//! `subtype_traverse`, `subtype_clear` and `subtype_dealloc` read.
//!
//! The `__dict__` word is before the head, as in CPython 3.12 and later
//! (`Py_TPFLAGS_MANAGED_DICT`). It adds nothing to `tp_basicsize`, so the struct
//! of a C subtype of the class starts where CPython starts it.
use crate::ErrorIndicatorSet;
use crate::abi_types::*;
use crate::api::refcount::OwnedPyObject;

const WORD: usize = std::mem::size_of::<*mut PyObject>();

/// CPython's `MANAGED_WEAKREF_OFFSET`. It is negative, so no code reads a list
/// there: the runtime registry owns the list.
const MANAGED_WEAKREF_OFFSET: Py_ssize_t = -4 * WORD as Py_ssize_t;

/// The bytes that the allocator puts before the head of each instance. Two
/// 64-bit words keep the alignment of `malloc`.
///
/// # Safety
/// `tp` is a live type.
pub(crate) unsafe fn preheader_size(tp: *mut PyTypeObject) -> usize {
    if unsafe { (*tp).tp_flags } & Py_TPFLAGS_MANAGED_DICT != 0 {
        16
    } else {
        0
    }
}

/// The `__dict__` word before the head of `object`. None for a type that keeps
/// its dictionary elsewhere.
///
/// # Safety
/// `object` is an allocated instance of `tp`.
pub(crate) unsafe fn managed_dictionary(
    object: *mut PyObject,
    tp: *mut PyTypeObject,
) -> Option<*mut *mut PyObject> {
    unsafe {
        ((*tp).tp_flags & Py_TPFLAGS_MANAGED_DICT != 0)
            .then(|| object.cast::<*mut PyObject>().sub(1))
    }
}

unsafe fn refuse_preheader(
    tp: *mut PyTypeObject,
    error: *mut PyTypeObject,
    flag: &str,
    fault: &str,
) -> std::os::raw::c_int {
    unsafe {
        let name = std::ffi::CStr::from_ptr((*tp).tp_name).to_string_lossy();
        let message = format!("type {name} has the {flag} flag but {fault}");
        let message = std::ffi::CString::new(message).expect("type name has no NUL");
        crate::api::errors::PyErr_SetString(error.cast(), message.as_ptr());
    }
    -1
}

/// CPython's `type_ready_preheader` and `type_ready_managed_dict`. The memory
/// before the head has one release function, `PyObject_GC_Del`, so a type
/// without `Py_TPFLAGS_HAVE_GC` cannot have it.
pub(super) unsafe fn prepare_preheader(tp: *mut PyTypeObject) -> std::os::raw::c_int {
    const DICT: &str = "Py_TPFLAGS_MANAGED_DICT";
    const WEAKREF: &str = "Py_TPFLAGS_MANAGED_WEAKREF";
    unsafe {
        let flags = (*tp).tp_flags;
        let type_error = (&raw mut PyExc_TypeError).cast();
        let system_error = (&raw mut PyExc_SystemError).cast();
        if flags & Py_TPFLAGS_MANAGED_DICT != 0 {
            if !matches!((*tp).tp_dictoffset, -1 | 0) {
                return refuse_preheader(tp, type_error, DICT, "tp_dictoffset is set");
            }
            if flags & Py_TPFLAGS_HEAPTYPE == 0 {
                return refuse_preheader(tp, system_error, DICT, "not Py_TPFLAGS_HEAPTYPE flag");
            }
            if flags & Py_TPFLAGS_HAVE_GC == 0 {
                return refuse_preheader(tp, system_error, DICT, "not Py_TPFLAGS_HAVE_GC flag");
            }
            (*tp).tp_dictoffset = -1;
        }
        if flags & Py_TPFLAGS_MANAGED_WEAKREF != 0 {
            if !matches!((*tp).tp_weaklistoffset, MANAGED_WEAKREF_OFFSET | 0) {
                return refuse_preheader(tp, type_error, WEAKREF, "tp_weaklistoffset is set");
            }
            (*tp).tp_weaklistoffset = MANAGED_WEAKREF_OFFSET;
        }
        0
    }
}

/// Whether an offset field of `tp` holds the marker that `prepare_preheader`
/// writes. A marker says who keeps the storage. It is no distance from the end
/// of the instance, so no layout check may read it as one.
///
/// # Safety
/// `tp` is a live type that passed `PyType_Ready`.
pub(super) unsafe fn is_managed_marker(
    tp: *mut PyTypeObject,
    member: CTypeSpecOffsetMember,
) -> bool {
    let flag = match member {
        CTypeSpecOffsetMember::Dictionary => Py_TPFLAGS_MANAGED_DICT,
        CTypeSpecOffsetMember::WeakList => Py_TPFLAGS_MANAGED_WEAKREF,
        CTypeSpecOffsetMember::Vectorcall => return false,
    };
    unsafe { (*tp).tp_flags & flag != 0 }
}

/// What the instances of a live C type already have.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct NativeStorage {
    pub dictionary: bool,
    pub weakrefs: bool,
    pub variable_sized: bool,
}

/// # Safety
/// `tp` is a live type that passed `PyType_Ready`.
pub unsafe fn native_storage(tp: *mut PyTypeObject) -> NativeStorage {
    unsafe {
        let flags = (*tp).tp_flags;
        NativeStorage {
            dictionary: (*tp).tp_dictoffset != 0 || flags & Py_TPFLAGS_MANAGED_DICT != 0,
            weakrefs: (*tp).tp_weaklistoffset > 0 || flags & Py_TPFLAGS_MANAGED_WEAKREF != 0,
            variable_sized: (*tp).tp_itemsize != 0,
        }
    }
}

/// Why a Python class over a C type cannot make C objects, when the C type
/// itself extends a class of the runtime.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StorageLimit {
    /// Each instance is a class, and compiled code reads a class from its
    /// runtime record.
    Metaclass,
    /// The exception state of an instance is in the runtime's own record.
    Exception,
    /// The C struct of the runtime class is a view, not the storage.
    RuntimeStorage,
    /// The C type has no `tp_new` of its own, and the inherited constructor
    /// makes a runtime object.
    RuntimeConstructor,
}

impl StorageLimit {
    /// The reason in the text of a refusal. `root` is the runtime class.
    pub fn reason(self, root: &str) -> String {
        match self {
            Self::Metaclass => format!("it is a metaclass over '{root}'"),
            Self::Exception => format!("it is an exception over '{root}'"),
            Self::RuntimeStorage => format!("Molt owns the storage of '{root}'"),
            Self::RuntimeConstructor => format!("'{root}' makes Molt objects"),
        }
    }
}

/// The text that refuses `root.__new__(tp)` for a C type `tp` over the runtime
/// class `root`, or for a Python class over that C type.
///
/// # Safety
/// Both are live types that passed `PyType_Ready`.
pub unsafe fn instance_refusal(tp: *mut PyTypeObject, root: *mut PyTypeObject) -> String {
    use molt_lang_obj_model::TypeNameForm;
    unsafe {
        let limit = storage_limit(tp, root).unwrap_or(StorageLimit::RuntimeConstructor);
        let root = super::type_name(root, TypeNameForm::TpName200);
        let name = super::type_name(tp, TypeNameForm::TpName200);
        format!("cannot create '{name}' instances: {}", limit.reason(&root))
    }
}

/// The limit of `tp`, whose nearest runtime ancestor is `root`. None for a C
/// type whose constructor makes C objects over a real C struct, as that of a C
/// scalar type over `float` does. The caller admitted `object` and the classes whose
/// instances are C objects.
///
/// # Safety
/// Both are live types that passed `PyType_Ready`.
pub unsafe fn storage_limit(
    tp: *mut PyTypeObject,
    root: *mut PyTypeObject,
) -> Option<StorageLimit> {
    unsafe {
        let flags = (*tp).tp_flags;
        if flags & Py_TPFLAGS_TYPE_SUBCLASS != 0 {
            Some(StorageLimit::Metaclass)
        } else if flags & Py_TPFLAGS_BASE_EXC_SUBCLASS != 0 {
            Some(StorageLimit::Exception)
        } else if crate::bridge::GLOBAL_BRIDGE.type_uses_runtime_slots(root)
            || super::gc_uses_managed_storage(tp)
        {
            Some(StorageLimit::RuntimeStorage)
        } else if matches!(instance_maker(tp), InstanceMaker::Runtime(_))
            && !super::makes_c_instances(tp)
        {
            Some(StorageLimit::RuntimeConstructor)
        } else {
            None
        }
    }
}

/// The tail that a class adds to the storage of its best base.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SubtypeLayout {
    /// `tp_basicsize` of the class.
    pub basicsize: usize,
    /// The offset of the first declared slot. The others follow, one word each.
    first_slot: usize,
    adds_dictionary: bool,
    adds_weakrefs: bool,
}

impl SubtypeLayout {
    /// The offset of a declared slot, in storage order.
    pub fn slot_offset(&self, index: usize) -> usize {
        self.first_slot + index * WORD
    }
}

/// `allows_*` are the capabilities of the class, inherited ones included. The
/// caller refused slots over a variable-size base, as CPython does. None means
/// that the size does not fit.
///
/// # Safety
/// `base` is a live type that passed `PyType_Ready`.
pub unsafe fn subtype_layout(
    base: *mut PyTypeObject,
    slots: usize,
    allows_dictionary: bool,
    allows_weakrefs: bool,
) -> Option<SubtypeLayout> {
    let has = unsafe { native_storage(base) };
    let inherited = usize::try_from(unsafe { (*base).tp_basicsize }).ok()?;
    let (first_slot, basicsize) = if slots == 0 {
        (inherited, inherited)
    } else {
        let first = inherited.checked_next_multiple_of(WORD)?;
        (first, first.checked_add(slots.checked_mul(WORD)?)?)
    };
    Py_ssize_t::try_from(basicsize).ok()?;
    Some(SubtypeLayout {
        basicsize,
        first_slot,
        adds_dictionary: allows_dictionary && !has.dictionary,
        adds_weakrefs: allows_weakrefs && !has.weakrefs,
    })
}

/// The C fields of one such class. The retained runtime record owns the UTF-8
/// text of the member names.
pub struct NativeSubtypeProjection {
    names: OwnedPyObject,
    members: Vec<PyMemberDef>,
    layout: SubtypeLayout,
}

impl NativeSubtypeProjection {
    /// None for a class whose instances are Molt objects.
    pub unsafe fn prepare(
        bits: u64,
        base: *mut PyTypeObject,
    ) -> Result<Option<Self>, ErrorIndicatorSet> {
        use crate::api::{errors, object, sequences, strings};
        use crate::hooks::{DecodedHandleResult, TypeMetadataField, hooks_or_stubs};
        unsafe {
            let record =
                match (hooks_or_stubs().type_metadata)(bits, TypeMetadataField::NativeSubtype)
                    .decode()
                {
                    DecodedHandleResult::Missing => return Ok(None),
                    DecodedHandleResult::Error => return Err(ErrorIndicatorSet),
                    DecodedHandleResult::Ok(bits) => bits,
                };
            let record = OwnedPyObject::from_owned(
                crate::bridge::GLOBAL_BRIDGE.owned_handle_to_pyobj(record),
            );
            if record.as_ptr().is_null() {
                return Err(ErrorIndicatorSet);
            }
            let item = |index| sequences::PyTuple_GetItem(record.as_ptr(), index);
            let names = OwnedPyObject::from_borrowed(item(0));
            let dictionary = object::PyObject_IsTrue(item(1));
            let weakrefs = object::PyObject_IsTrue(item(2));
            let count = sequences::PyTuple_Size(names.as_ptr());
            if count < 0 || dictionary < 0 || weakrefs < 0 {
                return Err(ErrorIndicatorSet);
            }
            let count = count as usize;
            let mut members = Vec::new();
            let layout = subtype_layout(base, count, dictionary != 0, weakrefs != 0);
            let (Some(layout), Ok(())) = (layout, members.try_reserve_exact(count + 1)) else {
                errors::PyErr_NoMemory();
                return Err(ErrorIndicatorSet);
            };
            for index in 0..count {
                let name = strings::PyUnicode_AsUTF8(sequences::PyTuple_GetItem(
                    names.as_ptr(),
                    index as Py_ssize_t,
                ));
                if name.is_null() {
                    return Err(ErrorIndicatorSet);
                }
                members.push(PyMemberDef {
                    name,
                    type_: MemberType::OBJECT_EX,
                    offset: layout.slot_offset(index) as Py_ssize_t,
                    flags: MemberFlags::NONE,
                    doc: std::ptr::null(),
                });
            }
            members.push(PyMemberDef {
                name: std::ptr::null(),
                type_: MemberType::SHORT,
                offset: 0,
                flags: MemberFlags::NONE,
                doc: std::ptr::null(),
            });
            Ok(Some(Self {
                names,
                members,
                layout,
            }))
        }
    }

    pub unsafe fn owned_spec(&mut self, detach: bool) -> *mut PyObject {
        if detach {
            let empty = unsafe { OwnedPyObject::from_owned(std::ptr::null_mut()) };
            std::mem::replace(&mut self.names, empty).into_ptr()
        } else {
            self.names.as_ptr()
        }
    }

    /// The traversal slots stay empty: `prepare_heap_defaults` then installs the
    /// `subtype_*` functions, which read these fields.
    pub unsafe fn attach(&mut self, ty: *mut PyTypeObject) {
        unsafe {
            (*ty).tp_members = self.members.as_mut_ptr();
            (*ty).ob_base.ob_size = (self.members.len() - 1) as Py_ssize_t;
            (*ty).tp_basicsize = self.layout.basicsize as Py_ssize_t;
            (*ty).tp_flags |= Py_TPFLAGS_HAVE_GC;
            if self.layout.adds_dictionary {
                (*ty).tp_flags |= Py_TPFLAGS_MANAGED_DICT;
            }
            if self.layout.adds_weakrefs {
                (*ty).tp_flags |= Py_TPFLAGS_MANAGED_WEAKREF;
            }
            (*ty).tp_traverse = None;
            (*ty).tp_clear = None;
        }
    }
}

/// What a class view publishes beside the ordinary heap type fields.
pub enum TypeStorageProjection {
    StructSequence(super::StructSequenceTypeProjection),
    NativeSubtype(NativeSubtypeProjection),
}

impl TypeStorageProjection {
    pub unsafe fn prepare(
        bits: u64,
        base: *mut PyTypeObject,
    ) -> Result<Option<Self>, ErrorIndicatorSet> {
        unsafe {
            if let Some(sequence) = super::StructSequenceTypeProjection::prepare(bits)? {
                return Ok(Some(Self::StructSequence(sequence)));
            }
            Ok(NativeSubtypeProjection::prepare(bits, base)?.map(Self::NativeSubtype))
        }
    }

    pub unsafe fn owned_spec(&mut self, detach: bool) -> *mut PyObject {
        unsafe {
            match self {
                Self::StructSequence(projection) => projection.owned_spec(detach),
                Self::NativeSubtype(projection) => projection.owned_spec(detach),
            }
        }
    }

    pub unsafe fn attach(&mut self, ty: *mut PyTypeObject) {
        unsafe {
            match self {
                Self::StructSequence(projection) => projection.attach(ty),
                Self::NativeSubtype(projection) => projection.attach(ty),
            }
        }
    }
}

/// The word of the slot that `class` declares at `offset`, a sealed row offset.
///
/// # Safety
/// `object` is a live instance of `class`, whose C view is complete.
pub unsafe fn subtype_slot(
    object: *mut PyObject,
    class: *mut PyTypeObject,
    offset: usize,
) -> Option<*mut *mut PyObject> {
    unsafe {
        let members = (*class).tp_members;
        if members.is_null() {
            return None;
        }
        (0..(*class).ob_base.ob_size)
            .map(|index| &*members.offset(index))
            .find(|member| {
                member.type_ == MemberType::OBJECT_EX
                    && usize::try_from(member.offset) == Ok(offset)
            })
            .and_then(|member| super::member_address(object, member))
            .map(|address| address.cast())
    }
}
