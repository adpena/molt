//! Executable declarations for every published physical type slot.
//! CPython 3.12.13 Objects/typeobject.c and Objects/descrobject.c are the oracle.

use super::descriptors::{self, Pins, new_reference, system_error, type_error};
use super::{
    AsyncSlot, BufferSlot, DirectSlot, MappingSlot, NumberSlot, SequenceSlot, SlotWrapper,
};
use crate::abi_types::*;
use crate::api::callback::CallbackOperands;
use crate::api::{errors, mapping, memory, numbers, object, refcount, sequences, strings};
use molt_codegen_abi::NameId;
use molt_lang_obj_model::TypeNameForm;
use std::ffi::{c_int, c_void};
use std::ptr;

mod adapters;

/// Whether a wrapper descriptor stands for a slot of `PySequenceMethods`. The
/// binary operators try the number slots of both operands before these.
///
/// # Safety
/// `descriptor` is a live object.
pub(crate) unsafe fn is_sequence_wrapper(descriptor: *mut PyObject) -> bool {
    unsafe {
        if (*descriptor).ob_type != &raw mut PyWrapperDescr_Type {
            return false;
        }
        let base = (*descriptor.cast::<PyWrapperDescrObject>()).d_base;
        // One heap type offset belongs to one slot.
        !base.is_null()
            && SLOT_WRAPPER_DEFS.iter().any(|row| {
                row.base.offset == (*base).offset && matches!(row.slot, SlotWrapper::Sequence(_))
            })
    }
}

/// Recognize the physical default getter represented by a published wrapper.
/// CPython update_one_slot requires both the canonical adapter and an admitted
/// declaring owner before the wrapped implementation can select a direct slot.
/// Names alone cannot establish this: an unrelated type's wrapper must still
/// run its descriptor receiver check.
pub(crate) unsafe fn default_getattribute_wrapper(
    descriptor: *mut PyObject,
    receiver: *mut PyTypeObject,
    default: *mut PyTypeObject,
) -> bool {
    unsafe {
        if descriptor.is_null() || (*descriptor).ob_type != &raw mut PyWrapperDescr_Type {
            return false;
        }
        let wrapper = descriptor.cast::<PyWrapperDescrObject>();
        let base = (*wrapper).d_base;
        let definition = SLOT_WRAPPER_DEFS
            .iter()
            .find(|row| {
                row.slot == SlotWrapper::Direct(DirectSlot::GetAttr)
                    && row.base.invocation().is_some()
            })
            .expect("GetAttr has one canonical wrapper adapter");
        !base.is_null()
            && (*base).offset == definition.base.offset
            && (*base).has_same_adapter(&definition.base)
            && (*default)
                .tp_getattro
                .is_some_and(|getter| getter as *const () as *mut c_void == (*wrapper).d_wrapped)
            && super::PyType_IsSubtype(receiver, (*wrapper).d_common.d_type) != 0
    }
}

/// CPython's explicit __setattr__/__delattr__ receiver check (typeobject.c
/// hackcheck). This is shared by physical wrappers and Python's explicit
/// object/type defaults across the bridge. C PyObject_GenericSetAttr is unchecked.
///
/// Runtime-slot type views and declared process shells do not define a C
/// setter and are skipped like CPython's slot_tp_setattro. Native builtin and
/// foreign types retain their actual C tp_setattro (including NULL), even when
/// their namespace is bound to a runtime class.
pub(crate) unsafe fn setter_admitted(
    receiver: *mut PyObject,
    wrapped: *mut c_void,
    delete: bool,
) -> bool {
    unsafe {
        let ty = crate::bridge::semantic_type(receiver);
        if ty.is_null() {
            return false;
        }
        setter_type_admitted(ty, wrapped, delete)
    }
}

/// Admission depends only on the receiver's actual type and C MRO. Runtime
/// callers with a foreign lineage project this type, never the receiver value.
pub(crate) unsafe fn setter_type_admitted(
    ty: *mut PyTypeObject,
    wrapped: *mut c_void,
    delete: bool,
) -> bool {
    unsafe {
        if ty.is_null() {
            return false;
        }
        let _type_owner = refcount::OwnedPyObject::from_borrowed(ty.cast());
        let mro = (*ty).tp_mro;
        // CPython deliberately permits a call when no MRO is available. A
        // present MRO with a NULL setter is a different case and is checked.
        if mro.is_null() {
            return true;
        }
        let _mro_owner = crate::api::refcount::OwnedPyObject::from_borrowed(mro);
        let current = (*ty).tp_setattro.map(|f| f as *const () as *mut c_void);
        let is_python_dispatch = |class: *mut PyTypeObject| {
            crate::bridge::GLOBAL_BRIDGE.type_uses_runtime_slots(class)
                || (*class).tp_setattro.map(|f| f as *const () as *mut c_void)
                    == Some(super::native_slot_dispatch::dispatcher(
                        SlotWrapper::Direct(DirectSlot::SetAttr),
                    ))
        };
        let current_is_python = is_python_dispatch(ty);
        let mut defining = ty;
        let count = sequences::PyTuple_Size(mro);
        if count < 0 {
            return false;
        }
        for index in (0..count).rev() {
            let base = sequences::PyTuple_GetItem(mro, index).cast::<PyTypeObject>();
            if base.is_null() {
                return false;
            }
            if is_python_dispatch(base) {
                continue;
            }
            if !current_is_python
                && (*base).tp_setattro.map(|f| f as *const () as *mut c_void) == current
            {
                defining = base;
                break;
            }
        }
        while !defining.is_null() {
            if is_python_dispatch(defining) {
                defining = (*defining).tp_base;
                continue;
            }
            if (*defining)
                .tp_setattro
                .map(|f| f as *const () as *mut c_void)
                == Some(wrapped)
            {
                return true;
            }
            let operation = if delete {
                NameId::DunderDelattr
            } else {
                NameId::DunderSetattr
            };
            type_error(&format!(
                "can't apply this {operation} to {} object",
                super::type_name(ty, TypeNameForm::TpName),
            ));
            return false;
        }
        true
    }
}

pub(super) struct SlotWrapperDef {
    pub(super) name: NameId,
    pub(super) slot: SlotWrapper,
    pub(super) base: PyWrapperBase,
}

impl SlotWrapperDef {
    const fn named(name: NameId, slot: SlotWrapper, mut base: PyWrapperBase) -> Self {
        base.name = name.as_c_str().as_ptr();
        Self { name, slot, base }
    }
}

const fn wrapper_doc<const N: usize>(name: &[u8], suffix: &[u8]) -> [u8; N] {
    let mut doc = [0; N];
    let (head, tail) = doc.split_at_mut(name.len());
    head.copy_from_slice(name);
    tail.copy_from_slice(suffix);
    doc
}

macro_rules! definition {
    ($name:path, $slot:expr, $offset:expr, $invocation:expr, $signature:literal, $doc:literal) => {
        SlotWrapperDef::named(
            $name,
            $slot,
            PyWrapperBase {
                name: ptr::null(),
                offset: $offset as c_int,
                // Declaration and mutation publication share one typed slot.
                function: super::native_slot_dispatch::dispatcher($slot),
                wrapper: PyWrapperCallback { positional: None },
                doc: {
                    const NAME: &[u8] = $name.as_c_str().to_bytes();
                    const SUFFIX: &[u8] = concat!($signature, "\n--\n\n", $doc, "\0").as_bytes();
                    const DOC: [u8; NAME.len() + SUFFIX.len()] = wrapper_doc(NAME, SUFFIX);
                    match std::ffi::CStr::from_bytes_with_nul(&DOC) {
                        Ok(doc) => doc.as_ptr(),
                        Err(_) => panic!("slot documentation must have one trailing NUL"),
                    }
                },
                flags: 0,
                name_strobj: ptr::null_mut(),
            }
            .with_invocation($invocation),
        )
    };
}
macro_rules! direct {
    ($name:path, $slot:ident, $field:ident, $adapter:expr, $signature:literal, $doc:literal) => {
        definition!(
            $name,
            SlotWrapper::Direct(DirectSlot::$slot),
            std::mem::offset_of!(PyTypeObject, $field),
            WrapperInvocation::Positional($adapter),
            $signature,
            $doc
        )
    };
}
macro_rules! keyword {
    ($name:path, $slot:ident, $field:ident, $adapter:expr, $signature:literal, $doc:literal) => {
        definition!(
            $name,
            SlotWrapper::Direct(DirectSlot::$slot),
            std::mem::offset_of!(PyTypeObject, $field),
            WrapperInvocation::Keywords($adapter),
            $signature,
            $doc
        )
    };
}
macro_rules! table {
    ($name:path, $family:ident, $slot:expr, $table:ident, $type:ty, $field:ident, $adapter:expr, $signature:literal, $doc:literal) => {
        definition!(
            $name,
            SlotWrapper::$family($slot),
            std::mem::offset_of!(PyHeapTypeObject, $table) + std::mem::offset_of!($type, $field),
            WrapperInvocation::Positional($adapter),
            $signature,
            $doc
        )
    };
}
macro_rules! number {
    ($name:path, $slot:ident, $field:ident, $adapter:expr, $signature:literal, $doc:literal) => {
        table!(
            $name,
            Number,
            NumberSlot::$slot,
            as_number,
            PyNumberMethods,
            $field,
            $adapter,
            $signature,
            $doc
        )
    };
}
macro_rules! binary {
    ($name:path, $slot:ident, $field:ident, $reverse:literal) => {
        number!(
            $name,
            $slot,
            $field,
            adapters::binary::<$reverse>,
            "($self, value, /)",
            "Apply this numeric operation to self and value."
        )
    };
}
macro_rules! sequence {
    ($name:path, $slot:ident, $field:ident, $adapter:expr, $signature:literal) => {
        table!(
            $name,
            Sequence,
            SequenceSlot::$slot,
            as_sequence,
            PySequenceMethods,
            $field,
            $adapter,
            $signature,
            "Apply the declaring sequence operation."
        )
    };
}
macro_rules! mapping {
    ($name:path, $slot:ident, $field:ident, $adapter:expr, $signature:literal) => {
        table!(
            $name,
            Mapping,
            MappingSlot::$slot,
            as_mapping,
            PyMappingMethods,
            $field,
            $adapter,
            $signature,
            "Apply the declaring mapping operation."
        )
    };
}

pub(super) static SLOT_WRAPPER_DEFS: &[SlotWrapperDef] = &[
    direct!(
        NameId::DunderRepr,
        Repr,
        tp_repr,
        adapters::unary,
        "($self, /)",
        "Return repr(self)."
    ),
    direct!(
        NameId::DunderHash,
        Hash,
        tp_hash,
        adapters::size,
        "($self, /)",
        "Return hash(self)."
    ),
    keyword!(
        NameId::DunderCall,
        Call,
        tp_call,
        adapters::call,
        "($self, /, *args, **kwargs)",
        "Call self as a function."
    ),
    direct!(
        NameId::DunderStr,
        Str,
        tp_str,
        adapters::unary,
        "($self, /)",
        "Return str(self)."
    ),
    direct!(
        NameId::DunderGetattribute,
        GetAttr,
        tp_getattro,
        adapters::binary::<false>,
        "($self, name, /)",
        "Return getattr(self, name)."
    ),
    SlotWrapperDef::named(
        NameId::DunderGetattr,
        SlotWrapper::Direct(DirectSlot::GetAttr),
        PyWrapperBase {
            name: ptr::null(),
            offset: std::mem::offset_of!(PyTypeObject, tp_getattro) as c_int,
            function: super::native_slot_dispatch::dispatcher(SlotWrapper::Direct(
                DirectSlot::GetAttr,
            )),
            wrapper: PyWrapperCallback { positional: None },
            doc: ptr::null(),
            flags: 0,
            name_strobj: ptr::null_mut(),
        },
    ),
    SlotWrapperDef::named(
        NameId::DunderNew,
        SlotWrapper::Direct(DirectSlot::New),
        PyWrapperBase {
            name: ptr::null(),
            offset: std::mem::offset_of!(PyTypeObject, tp_new) as c_int,
            function: super::native_slot_dispatch::dispatcher(SlotWrapper::Direct(DirectSlot::New)),
            wrapper: PyWrapperCallback { positional: None },
            doc: ptr::null(),
            flags: 0,
            name_strobj: ptr::null_mut(),
        },
    ),
    direct!(
        NameId::DunderSetattr,
        SetAttr,
        tp_setattro,
        adapters::attribute_set::<false>,
        "($self, name, value, /)",
        "Implement setattr(self, name, value)."
    ),
    direct!(
        NameId::DunderDelattr,
        SetAttr,
        tp_setattro,
        adapters::attribute_set::<true>,
        "($self, name, /)",
        "Implement delattr(self, name)."
    ),
    direct!(
        NameId::DunderLt,
        RichCompare,
        tp_richcompare,
        adapters::compare::<0>,
        "($self, value, /)",
        "Return self<value."
    ),
    direct!(
        NameId::DunderLe,
        RichCompare,
        tp_richcompare,
        adapters::compare::<1>,
        "($self, value, /)",
        "Return self<=value."
    ),
    direct!(
        NameId::DunderEq,
        RichCompare,
        tp_richcompare,
        adapters::compare::<2>,
        "($self, value, /)",
        "Return self==value."
    ),
    direct!(
        NameId::DunderNe,
        RichCompare,
        tp_richcompare,
        adapters::compare::<3>,
        "($self, value, /)",
        "Return self!=value."
    ),
    direct!(
        NameId::DunderGt,
        RichCompare,
        tp_richcompare,
        adapters::compare::<4>,
        "($self, value, /)",
        "Return self>value."
    ),
    direct!(
        NameId::DunderGe,
        RichCompare,
        tp_richcompare,
        adapters::compare::<5>,
        "($self, value, /)",
        "Return self>=value."
    ),
    direct!(
        NameId::DunderIter,
        Iter,
        tp_iter,
        adapters::unary,
        "($self, /)",
        "Implement iter(self)."
    ),
    direct!(
        NameId::DunderNext,
        IterNext,
        tp_iternext,
        adapters::next,
        "($self, /)",
        "Implement next(self)."
    ),
    direct!(
        NameId::DunderGet,
        DescrGet,
        tp_descr_get,
        adapters::descr_get,
        "($self, instance, owner=None, /)",
        "Return an attribute of instance, which is of type owner."
    ),
    direct!(
        NameId::DunderSet,
        DescrSet,
        tp_descr_set,
        adapters::descr_set::<false>,
        "($self, instance, value, /)",
        "Set an attribute of instance to value."
    ),
    direct!(
        NameId::DunderDelete,
        DescrSet,
        tp_descr_set,
        adapters::descr_set::<true>,
        "($self, instance, /)",
        "Delete an attribute of instance."
    ),
    keyword!(
        NameId::DunderInit,
        Init,
        tp_init,
        adapters::init,
        "($self, /, *args, **kwargs)",
        "Initialize self. See help(type(self)) for accurate signature."
    ),
    direct!(
        NameId::DunderDel,
        Finalize,
        tp_finalize,
        adapters::finalize,
        "($self, /)",
        "Called when the instance is about to be destroyed."
    ),
    table!(
        NameId::DunderBuffer,
        Buffer,
        BufferSlot::Get,
        as_buffer,
        PyBufferProcs,
        bf_getbuffer,
        adapters::buffer,
        "($self, flags, /)",
        "Return a buffer object that exposes the underlying memory of the object."
    ),
    table!(
        NameId::DunderReleaseBuffer,
        Buffer,
        BufferSlot::Release,
        as_buffer,
        PyBufferProcs,
        bf_releasebuffer,
        adapters::release_buffer,
        "($self, buffer, /)",
        "Release the buffer object that exposes the underlying memory of the object."
    ),
    table!(
        NameId::DunderAwait,
        Async,
        AsyncSlot::Await,
        as_async,
        PyAsyncMethods,
        am_await,
        adapters::unary,
        "($self, /)",
        "Return an iterator to be used in await expression."
    ),
    table!(
        NameId::DunderAiter,
        Async,
        AsyncSlot::Iter,
        as_async,
        PyAsyncMethods,
        am_aiter,
        adapters::unary,
        "($self, /)",
        "Return an asynchronous iterator."
    ),
    table!(
        NameId::DunderAnext,
        Async,
        AsyncSlot::Next,
        as_async,
        PyAsyncMethods,
        am_anext,
        adapters::unary,
        "($self, /)",
        "Return a value or raise StopAsyncIteration."
    ),
    binary!(NameId::DunderAdd, Add, nb_add, false),
    binary!(NameId::DunderRadd, Add, nb_add, true),
    binary!(NameId::DunderSub, Subtract, nb_subtract, false),
    binary!(NameId::DunderRsub, Subtract, nb_subtract, true),
    binary!(NameId::DunderMul, Multiply, nb_multiply, false),
    binary!(NameId::DunderRmul, Multiply, nb_multiply, true),
    binary!(NameId::DunderMod, Remainder, nb_remainder, false),
    binary!(NameId::DunderRmod, Remainder, nb_remainder, true),
    binary!(NameId::DunderDivmod, Divmod, nb_divmod, false),
    binary!(NameId::DunderRdivmod, Divmod, nb_divmod, true),
    number!(
        NameId::DunderPow,
        Power,
        nb_power,
        adapters::ternary::<false>,
        "($self, value, mod=None, /)",
        "Return pow(self, value, mod)."
    ),
    number!(
        NameId::DunderRpow,
        Power,
        nb_power,
        adapters::ternary::<true>,
        "($self, value, mod=None, /)",
        "Return pow(value, self, mod)."
    ),
    number!(
        NameId::DunderNeg,
        Negative,
        nb_negative,
        adapters::unary,
        "($self, /)",
        "-self"
    ),
    number!(
        NameId::DunderPos,
        Positive,
        nb_positive,
        adapters::unary,
        "($self, /)",
        "+self"
    ),
    number!(
        NameId::DunderAbs,
        Absolute,
        nb_absolute,
        adapters::unary,
        "($self, /)",
        "abs(self)"
    ),
    number!(
        NameId::DunderBool,
        Bool,
        nb_bool,
        adapters::inquiry,
        "($self, /)",
        "True if self else False"
    ),
    number!(
        NameId::DunderInvert,
        Invert,
        nb_invert,
        adapters::unary,
        "($self, /)",
        "~self"
    ),
    binary!(NameId::DunderLshift, LShift, nb_lshift, false),
    binary!(NameId::DunderRlshift, LShift, nb_lshift, true),
    binary!(NameId::DunderRshift, RShift, nb_rshift, false),
    binary!(NameId::DunderRrshift, RShift, nb_rshift, true),
    binary!(NameId::DunderAnd, And, nb_and, false),
    binary!(NameId::DunderRand, And, nb_and, true),
    binary!(NameId::DunderXor, Xor, nb_xor, false),
    binary!(NameId::DunderRxor, Xor, nb_xor, true),
    binary!(NameId::DunderOr, Or, nb_or, false),
    binary!(NameId::DunderRor, Or, nb_or, true),
    number!(
        NameId::DunderInt,
        Int,
        nb_int,
        adapters::unary,
        "($self, /)",
        "int(self)"
    ),
    number!(
        NameId::DunderFloat,
        Float,
        nb_float,
        adapters::unary,
        "($self, /)",
        "float(self)"
    ),
    binary!(NameId::DunderIadd, InPlaceAdd, nb_inplace_add, false),
    binary!(
        NameId::DunderIsub,
        InPlaceSubtract,
        nb_inplace_subtract,
        false
    ),
    binary!(
        NameId::DunderImul,
        InPlaceMultiply,
        nb_inplace_multiply,
        false
    ),
    binary!(
        NameId::DunderImod,
        InPlaceRemainder,
        nb_inplace_remainder,
        false
    ),
    number!(
        NameId::DunderIpow,
        InPlacePower,
        nb_inplace_power,
        adapters::ternary::<false>,
        "($self, value, mod=None, /)",
        "Return self**value."
    ),
    binary!(
        NameId::DunderIlshift,
        InPlaceLShift,
        nb_inplace_lshift,
        false
    ),
    binary!(
        NameId::DunderIrshift,
        InPlaceRShift,
        nb_inplace_rshift,
        false
    ),
    binary!(NameId::DunderIand, InPlaceAnd, nb_inplace_and, false),
    binary!(NameId::DunderIxor, InPlaceXor, nb_inplace_xor, false),
    binary!(NameId::DunderIor, InPlaceOr, nb_inplace_or, false),
    binary!(NameId::DunderFloordiv, FloorDivide, nb_floor_divide, false),
    binary!(NameId::DunderRfloordiv, FloorDivide, nb_floor_divide, true),
    binary!(NameId::DunderTruediv, TrueDivide, nb_true_divide, false),
    binary!(NameId::DunderRtruediv, TrueDivide, nb_true_divide, true),
    binary!(
        NameId::DunderIfloordiv,
        InPlaceFloorDivide,
        nb_inplace_floor_divide,
        false
    ),
    binary!(
        NameId::DunderItruediv,
        InPlaceTrueDivide,
        nb_inplace_true_divide,
        false
    ),
    number!(
        NameId::DunderIndex,
        Index,
        nb_index,
        adapters::unary,
        "($self, /)",
        "Return self converted to an integer index."
    ),
    binary!(
        NameId::DunderMatmul,
        MatrixMultiply,
        nb_matrix_multiply,
        false
    ),
    binary!(
        NameId::DunderRmatmul,
        MatrixMultiply,
        nb_matrix_multiply,
        true
    ),
    binary!(
        NameId::DunderImatmul,
        InPlaceMatrixMultiply,
        nb_inplace_matrix_multiply,
        false
    ),
    mapping!(
        NameId::DunderLen,
        Length,
        mp_length,
        adapters::size,
        "($self, /)"
    ),
    mapping!(
        NameId::DunderGetitem,
        Subscript,
        mp_subscript,
        adapters::binary::<false>,
        "($self, key, /)"
    ),
    mapping!(
        NameId::DunderSetitem,
        AssSubscript,
        mp_ass_subscript,
        adapters::object_set::<false>,
        "($self, key, value, /)"
    ),
    mapping!(
        NameId::DunderDelitem,
        AssSubscript,
        mp_ass_subscript,
        adapters::object_set::<true>,
        "($self, key, /)"
    ),
    sequence!(
        NameId::DunderLen,
        Length,
        sq_length,
        adapters::size,
        "($self, /)"
    ),
    sequence!(
        NameId::DunderAdd,
        Concat,
        sq_concat,
        adapters::binary::<false>,
        "($self, value, /)"
    ),
    sequence!(
        NameId::DunderMul,
        Repeat,
        sq_repeat,
        adapters::index_arg::<false>,
        "($self, value, /)"
    ),
    sequence!(
        NameId::DunderRmul,
        Repeat,
        sq_repeat,
        adapters::index_arg::<false>,
        "($self, value, /)"
    ),
    sequence!(
        NameId::DunderGetitem,
        Item,
        sq_item,
        adapters::index_arg::<true>,
        "($self, key, /)"
    ),
    sequence!(
        NameId::DunderSetitem,
        AssItem,
        sq_ass_item,
        adapters::sequence_set::<false>,
        "($self, key, value, /)"
    ),
    sequence!(
        NameId::DunderDelitem,
        AssItem,
        sq_ass_item,
        adapters::sequence_set::<true>,
        "($self, key, /)"
    ),
    sequence!(
        NameId::DunderContains,
        Contains,
        sq_contains,
        adapters::contains,
        "($self, key, /)"
    ),
    sequence!(
        NameId::DunderIadd,
        InPlaceConcat,
        sq_inplace_concat,
        adapters::binary::<false>,
        "($self, value, /)"
    ),
    sequence!(
        NameId::DunderImul,
        InPlaceRepeat,
        sq_inplace_repeat,
        adapters::index_arg::<false>,
        "($self, value, /)"
    ),
];

struct WrapperNameIndex {
    offsets: [u16; NameId::ALL.len() + 1],
    declarations: [u16; SLOT_WRAPPER_DEFS.len()],
}

/// Preserve declaration order inside each name's range.
const WRAPPERS_BY_NAME: &WrapperNameIndex = &{
    assert!(SLOT_WRAPPER_DEFS.len() <= u16::MAX as usize);
    let mut offsets = [0; NameId::ALL.len() + 1];
    let mut row = 0;
    while row < SLOT_WRAPPER_DEFS.len() {
        offsets[SLOT_WRAPPER_DEFS[row].name as usize + 1] += 1;
        row += 1;
    }
    let mut name = 1;
    while name < offsets.len() {
        offsets[name] += offsets[name - 1];
        name += 1;
    }
    let mut next = offsets;
    let mut declarations = [0; SLOT_WRAPPER_DEFS.len()];
    row = 0;
    while row < SLOT_WRAPPER_DEFS.len() {
        let name = SLOT_WRAPPER_DEFS[row].name as usize;
        declarations[next[name] as usize] = row as u16;
        next[name] += 1;
        row += 1;
    }
    WrapperNameIndex {
        offsets,
        declarations,
    }
};

pub(super) fn declarations_for_name(
    name: NameId,
) -> impl ExactSizeIterator<Item = &'static SlotWrapperDef> {
    let name = name as usize;
    let start = usize::from(WRAPPERS_BY_NAME.offsets[name]);
    let end = usize::from(WRAPPERS_BY_NAME.offsets[name + 1]);
    WRAPPERS_BY_NAME.declarations[start..end]
        .iter()
        .map(|&row| &SLOT_WRAPPER_DEFS[usize::from(row)])
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyDescr_NewWrapper(
    owner: *mut PyTypeObject,
    base: *mut PyWrapperBase,
    wrapped: *mut c_void,
) -> *mut PyObject {
    if base.is_null() || wrapped.is_null() || unsafe { (*base).invocation().is_none() } {
        unsafe { errors::PyErr_BadInternalCall() };
        return ptr::null_mut();
    }
    let descr = unsafe { descriptors::allocate(&raw mut PyWrapperDescr_Type, owner, (*base).name) }
        .cast::<PyWrapperDescrObject>();
    if descr.is_null() {
        return ptr::null_mut();
    }
    unsafe {
        (*descr).d_base = base;
        (*descr).d_wrapped = wrapped;
        descriptors::publish(descr.cast())
    }
}

unsafe fn raw_call(
    descr: *mut PyWrapperDescrObject,
    self_: *mut PyObject,
    args: *mut PyObject,
    kwargs: *mut PyObject,
) -> *mut PyObject {
    if descr.is_null() || self_.is_null() || args.is_null() {
        unsafe { errors::PyErr_BadInternalCall() };
        return ptr::null_mut();
    }
    let base = unsafe { (*descr).d_base };
    let wrapped = unsafe { (*descr).d_wrapped };
    if base.is_null() || wrapped.is_null() {
        unsafe { system_error(c"slot wrapper has no invocation metadata") };
        return ptr::null_mut();
    }
    let Some(invocation) = (unsafe { (*base).invocation() }) else {
        unsafe { system_error(c"slot wrapper has no adapter") };
        return ptr::null_mut();
    };
    if matches!(invocation, WrapperInvocation::Positional(_)) && !kwargs.is_null() {
        let is_dictionary = unsafe { mapping::PyDict_Check(kwargs) };
        if descriptors::pending() {
            return ptr::null_mut();
        }
        if is_dictionary == 0 {
            return unsafe { type_error("slot wrapper keywords must be a dictionary") };
        }
        let count = unsafe { mapping::PyDict_Size(kwargs) };
        if count < 0 || descriptors::pending() {
            return ptr::null_mut();
        }
        if count != 0 {
            return unsafe { type_error("slot wrapper takes no keyword arguments") };
        }
    }
    let Some(operands) = (unsafe {
        CallbackOperands::from_tuple_dict([descr.cast(), self_, args, kwargs], args, kwargs)
    }) else {
        return ptr::null_mut();
    };
    let result = match invocation {
        WrapperInvocation::Keywords(adapter) => unsafe { adapter(self_, args, wrapped, kwargs) },
        WrapperInvocation::Positional(adapter) => unsafe { adapter(self_, args, wrapped) },
    };
    unsafe { operands.complete_callable_result(result, "native slot wrapper") }
}

/// These thunks complete at raw_call, where the hidden bound receiver is known.
/// Generic tp_call dispatch can defer to that exact boundary without scanning
/// the same argument projections again. Match callbacks, never mutable types.
pub(crate) fn completes_call_operands(
    call: unsafe extern "C" fn(*mut PyObject, *mut PyObject, *mut PyObject) -> *mut PyObject,
) -> bool {
    type Call = unsafe extern "C" fn(*mut PyObject, *mut PyObject, *mut PyObject) -> *mut PyObject;
    std::ptr::fn_addr_eq(call, descr_call as Call)
        || std::ptr::fn_addr_eq(call, method_call as Call)
}

unsafe extern "C" fn descr_call(
    object: *mut PyObject,
    args: *mut PyObject,
    kwargs: *mut PyObject,
) -> *mut PyObject {
    let _pins = unsafe { Pins::new([object, args, kwargs]) };
    let count = unsafe { sequences::PyTuple_Size(args) };
    if count < 0 {
        return ptr::null_mut();
    }
    if count == 0 {
        return unsafe { type_error("descriptor needs an argument") };
    }
    let self_ = unsafe { sequences::PyTuple_GetItem(args, 0) };
    if !unsafe { descriptors::receiver(object, self_, descriptors::ReceiverContext::Call) } {
        return ptr::null_mut();
    }
    let tail = unsafe { sequences::PyTuple_GetSlice(args, 1, count) };
    if tail.is_null() {
        return ptr::null_mut();
    }
    let result = unsafe { raw_call(object.cast(), self_, tail, kwargs) };
    unsafe { refcount::Py_DECREF(tail) };
    result
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyWrapper_New(
    descr: *mut PyObject,
    self_: *mut PyObject,
) -> *mut PyObject {
    if descr.is_null() || unsafe { (*descr).ob_type } != &raw mut PyWrapperDescr_Type {
        unsafe { errors::PyErr_BadInternalCall() };
        return ptr::null_mut();
    }
    let _pins = unsafe { Pins::new([descr, self_]) };
    if !unsafe { descriptors::receiver(descr, self_, descriptors::ReceiverContext::Binding) } {
        return ptr::null_mut();
    }
    let wrapper = unsafe { memory::_PyObject_GC_New(&raw mut _PyMethodWrapper_Type) }
        .cast::<PyMethodWrapperObject>();
    if wrapper.is_null() {
        unsafe { system_error(c"native method wrapper allocation failed without an exception") };
        return ptr::null_mut();
    }
    unsafe {
        refcount::Py_INCREF(descr);
        refcount::Py_INCREF(self_);
        (*wrapper).descr = descr.cast();
        (*wrapper).self_ = self_;
        descriptors::publish(wrapper.cast())
    }
}

unsafe extern "C" fn descr_get(
    descr: *mut PyObject,
    self_: *mut PyObject,
    _owner: *mut PyObject,
) -> *mut PyObject {
    if self_.is_null() {
        unsafe { new_reference(descr) }
    } else {
        unsafe { PyWrapper_New(descr, self_) }
    }
}

unsafe extern "C" fn method_call(
    object: *mut PyObject,
    args: *mut PyObject,
    kwargs: *mut PyObject,
) -> *mut PyObject {
    let _pin = unsafe { Pins::new([object]) };
    let wrapper = object.cast::<PyMethodWrapperObject>();
    unsafe { raw_call((*wrapper).descr, (*wrapper).self_, args, kwargs) }
}

unsafe extern "C" fn method_traverse(
    object: *mut PyObject,
    visit: Option<PyGcVisitProc>,
    context: *mut c_void,
) -> c_int {
    let Some(visit) = visit else {
        return 0;
    };
    let wrapper = object.cast::<PyMethodWrapperObject>();
    for edge in unsafe { [(*wrapper).descr.cast(), (*wrapper).self_] } {
        if !edge.is_null() {
            let status = unsafe { visit(edge, context) };
            if status != 0 {
                return status;
            }
        }
    }
    0
}

unsafe extern "C" fn method_clear(object: *mut PyObject) -> c_int {
    let wrapper = object.cast::<PyMethodWrapperObject>();
    let edges = unsafe {
        [
            std::mem::replace(&mut (*wrapper).descr, ptr::null_mut()).cast(),
            std::mem::replace(&mut (*wrapper).self_, ptr::null_mut()),
        ]
    };
    unsafe {
        for &object in &edges {
            crate::api::refcount::Py_XDECREF(object);
        }
    };
    0
}

unsafe extern "C" fn method_dealloc(object: *mut PyObject) {
    unsafe {
        memory::PyObject_GC_UnTrack(object.cast());
        method_clear(object);
        memory::PyObject_GC_Del(object.cast());
    }
}

unsafe extern "C" fn method_compare(
    left: *mut PyObject,
    right: *mut PyObject,
    operation: c_int,
) -> *mut PyObject {
    if !matches!(operation, 2 | 3)
        || right.is_null()
        || unsafe { (*right).ob_type } != &raw mut _PyMethodWrapper_Type
    {
        return unsafe { new_reference(&raw mut Py_NotImplementedSentinel) };
    }
    let left = left.cast::<PyMethodWrapperObject>();
    let right = right.cast::<PyMethodWrapperObject>();
    let equal = unsafe { (*left).descr == (*right).descr && (*left).self_ == (*right).self_ };
    unsafe { numbers::PyBool_FromLong((equal == (operation == 2)) as _) }
}

unsafe extern "C" fn method_hash(object: *mut PyObject) -> isize {
    let wrapper = object.cast::<PyMethodWrapperObject>();
    let first =
        molt_lang_obj_model::hash_policy::hash_pointer(unsafe { (*wrapper).self_ } as u64) as isize;
    let second =
        molt_lang_obj_model::hash_policy::hash_pointer(unsafe { (*wrapper).descr } as u64) as isize;
    let result = first ^ second;
    if result == -1 { -2 } else { result }
}

unsafe extern "C" fn method_repr(object: *mut PyObject) -> *mut PyObject {
    let wrapper = object.cast::<PyMethodWrapperObject>();
    let descr = unsafe { (*wrapper).descr };
    let self_ = unsafe { (*wrapper).self_ };
    if descr.is_null() || self_.is_null() {
        unsafe { system_error(c"method wrapper has been cleared") };
        return ptr::null_mut();
    }
    let _pins = unsafe { Pins::new([object, descr.cast(), self_]) };
    let name = unsafe { strings::unicode_bytes((*descr).d_common.d_name) }
        .unwrap_or(b"?")
        .to_vec();
    let ty = unsafe { crate::bridge::semantic_type(self_) };
    if ty.is_null() {
        return ptr::null_mut();
    }
    let type_name = unsafe { (*ty).tp_name };
    let type_name = if type_name.is_null() {
        &b"?"[..]
    } else {
        unsafe { std::ffi::CStr::from_ptr(type_name).to_bytes() }
    };
    unsafe {
        strings::unicode_from_python_bytes(
            &[
                b"<method-wrapper '".as_slice(),
                &name,
                b"' of ",
                type_name,
                format!(" object at {self_:p}>").as_bytes(),
            ]
            .concat(),
        )
    }
}

pub(super) unsafe fn init() {
    unsafe {
        PyWrapperDescr_Type.tp_descr_get = Some(descr_get);
        PyWrapperDescr_Type.tp_call = Some(descr_call);
        PyWrapperDescr_Type.tp_flags |= Py_TPFLAGS_METHOD_DESCRIPTOR;
        _PyMethodWrapper_Type.tp_basicsize =
            std::mem::size_of::<PyMethodWrapperObject>() as Py_ssize_t;
        _PyMethodWrapper_Type.tp_flags |= Py_TPFLAGS_HAVE_GC;
        _PyMethodWrapper_Type.tp_base = &raw mut PyBaseObject_Type;
        _PyMethodWrapper_Type.tp_getattro = Some(object::PyObject_GenericGetAttr);
        _PyMethodWrapper_Type.tp_call = Some(method_call);
        _PyMethodWrapper_Type.tp_repr = Some(method_repr);
        _PyMethodWrapper_Type.tp_hash = Some(method_hash);
        _PyMethodWrapper_Type.tp_richcompare = Some(method_compare);
        _PyMethodWrapper_Type.tp_traverse = Some(method_traverse);
        _PyMethodWrapper_Type.tp_clear = Some(method_clear);
        _PyMethodWrapper_Type.tp_dealloc = Some(method_dealloc);
        _PyMethodWrapper_Type.tp_free = Some(memory::PyObject_GC_Del);
    }
}

#[cfg(test)]
mod tests;
