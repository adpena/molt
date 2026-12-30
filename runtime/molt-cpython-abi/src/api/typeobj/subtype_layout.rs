//! The storage of a Python class whose best base is a C type (HF-1457).
//!
//! The instance is one C object: the base's struct, the declared slots, then the
//! dictionary word. `subtype_layout` is the only computation of that tail. The
//! runtime seals its rows from it, and the C view of the class publishes it in
//! the fields that `subtype_traverse`, `subtype_clear` and `subtype_dealloc` read.
use crate::ErrorIndicatorSet;
use crate::abi_types::*;
use crate::api::refcount::OwnedPyObject;

const WORD: usize = std::mem::size_of::<*mut PyObject>();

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

/// The tail that a class adds to the storage of its best base.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SubtypeLayout {
    /// `tp_basicsize` of the class.
    pub basicsize: usize,
    /// The offset of the first declared slot. The others follow, one word each.
    first_slot: usize,
    /// `tp_dictoffset`, or 0 when the class adds no dictionary.
    dictoffset: Py_ssize_t,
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
    let adds_dictionary = allows_dictionary && !has.dictionary;
    if slots == 0 && !adds_dictionary {
        return Some(SubtypeLayout {
            basicsize: inherited,
            first_slot: inherited,
            dictoffset: 0,
            adds_weakrefs: allows_weakrefs && !has.weakrefs,
        });
    }
    // `Py_TPFLAGS_ITEMS_AT_END` puts the items after the whole struct.
    let after_items =
        has.variable_sized && unsafe { (*base).tp_flags } & Py_TPFLAGS_ITEMS_AT_END == 0;
    let first_slot = inherited.checked_next_multiple_of(WORD)?;
    let end = first_slot.checked_add(slots.checked_mul(WORD)?)?;
    let basicsize = end.checked_add(if adds_dictionary { WORD } else { 0 })?;
    Py_ssize_t::try_from(basicsize).ok()?;
    Some(SubtypeLayout {
        basicsize,
        first_slot,
        dictoffset: match (adds_dictionary, after_items) {
            (false, _) => 0,
            // The last word of the object, wherever its items end.
            (true, true) => -(WORD as Py_ssize_t),
            (true, false) => end as Py_ssize_t,
        },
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
            (*ty).tp_dictoffset = self.layout.dictoffset;
            (*ty).tp_flags |= Py_TPFLAGS_HAVE_GC;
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
