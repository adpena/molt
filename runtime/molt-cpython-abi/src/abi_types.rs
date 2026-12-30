//! CPython GIL ABI type definitions with `repr(C)` layouts
//! with real CPython extension `.so` files.
//!
//! These types deliberately mirror CPython's internal structs so that C code
//! compiled against admitted CPython headers can call our ABI functions and
//! receive correctly-structured pointers.
//!
//! Layout and coverage are checked independently for each admitted C view.

pub use molt_codegen_abi::{CLongDigit, CLongSign, CObjectRefcount, IMMORTAL_REFCNT};
use molt_codegen_abi::{CPYTHON_LONG_SMALL_BIT, CPYTHON_LONG_TAG_BITS};
use molt_lang_obj_model::python_version_generated::DEFAULT_TARGET_PYTHON_VERSION;
use molt_lang_obj_model::{BuiltinExc, ExceptionBaseSpec, TypeNameForm};
use std::ffi::c_void;
use std::os::raw::{c_char, c_double, c_int, c_uint, c_ulong};

pub type Py_ssize_t = isize;
pub type Py_hash_t = molt_lang_obj_model::hash_policy::HashWord;
pub type Py_uhash_t = molt_lang_obj_model::hash_policy::UnsignedHashWord;
include!("callable_layout_generated.rs");

include!("scalar_layout_generated.rs");

impl PyObject {
    /// Initialize a C-native object or managed view with a logical count.
    pub const fn new(count: Py_ssize_t, ob_type: *mut PyTypeObject) -> Self {
        Self {
            refcount: CObjectRefcount::new(count),
            ob_type,
        }
    }

    pub(crate) const fn static_immortal(ob_type: *mut PyTypeObject) -> Self {
        Self {
            refcount: CObjectRefcount::static_immortal(),
            ob_type,
        }
    }
}

const _: () = {
    assert!(core::mem::size_of::<CObjectRefcount>() == core::mem::size_of::<Py_ssize_t>());
    assert!(core::mem::align_of::<CObjectRefcount>() == core::mem::align_of::<Py_ssize_t>());
};

unsafe impl Send for PyObject {}
unsafe impl Sync for PyObject {}

impl PyMutex {
    pub const fn new() -> Self {
        Self {
            raw: <parking_lot::RawMutex as parking_lot::lock_api::RawMutex>::INIT,
        }
    }
}

impl Default for PyMutex {
    fn default() -> Self {
        Self::new()
    }
}

const _: () = {
    assert!(core::mem::size_of::<PyMutex>() == CPYTHON_MUTEX_BYTES);
    assert!(core::mem::align_of::<PyMutex>() == CPYTHON_MUTEX_BYTES);
};

include!("sequence_layout_generated.rs");

unsafe impl Send for PyTupleObject {}
unsafe impl Sync for PyTupleObject {}

/// CPython's pointer-width integer tag. Foreign C may supply any raw word.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CLongTag(usize);

impl CLongTag {
    pub const fn new(sign: CLongSign, digits: usize) -> Option<Self> {
        if matches!(sign, CLongSign::Zero) != (digits == 0)
            || digits > (usize::MAX >> CPYTHON_LONG_TAG_BITS)
        {
            return None;
        }
        Some(Self((digits << CPYTHON_LONG_TAG_BITS) | sign as usize))
    }

    pub const fn from_raw(raw: usize) -> Self {
        Self(raw)
    }

    pub const fn as_raw(self) -> usize {
        self.0
    }

    pub(crate) const fn small(self) -> Self {
        Self(self.0 | CPYTHON_LONG_SMALL_BIT)
    }

    pub const fn is_small_integer(self) -> bool {
        self.0 & CPYTHON_LONG_SMALL_BIT != 0
    }

    pub(crate) const fn shape(self) -> Option<CLongShape> {
        let Some(sign) = CLongSign::from_tag(self.0) else {
            return None;
        };
        let digits = self.0 >> CPYTHON_LONG_TAG_BITS;
        if matches!(sign, CLongSign::Zero) != (digits == 0) {
            return None;
        }
        Some(CLongShape { sign, digits })
    }
}

#[derive(Clone, Copy)]
pub(crate) struct CLongShape {
    pub sign: CLongSign,
    pub digits: usize,
}

impl PyLongObject {
    pub(crate) const TAG_OFFSET: usize = core::mem::offset_of!(Self, long_value.lv_tag);
    pub(crate) const DIGITS_OFFSET: usize = core::mem::offset_of!(Self, long_value.ob_digit);
}

unsafe impl Send for PyFloatObject {}
unsafe impl Sync for PyFloatObject {}

unsafe impl Send for PyLongObject {}
unsafe impl Sync for PyLongObject {}

unsafe impl Send for PyBytesObject {}
unsafe impl Sync for PyBytesObject {}

/// Checked extent for a C record ending in an inline one-element array.
/// The Rust prefix remains writable even when the logical tail is empty.
pub(crate) fn c_flexible_array_layout<Record, Element>(
    tail_offset: usize,
    elements: usize,
) -> Option<std::alloc::Layout> {
    let tail_end =
        tail_offset.checked_add(elements.checked_mul(std::mem::size_of::<Element>())?)?;
    std::alloc::Layout::from_size_align(
        tail_end.max(std::mem::size_of::<Record>()),
        std::mem::align_of::<Record>(),
    )
    .ok()
}

impl PyBytesObject {
    /// The C object, its byte tail and its trailing NUL share one allocation.
    pub fn allocation_layout(len: usize) -> Option<std::alloc::Layout> {
        c_flexible_array_layout::<Self, u8>(
            std::mem::offset_of!(Self, ob_sval),
            len.checked_add(1)?,
        )
        .map(|layout| layout.pad_to_align())
    }

    /// The generated CPython prefix ends at the first inline byte.
    pub unsafe fn data(object: *mut Self) -> *mut u8 {
        unsafe { std::ptr::addr_of_mut!((*object).ob_sval).cast() }
    }
}

include!("bytearray_layout_generated.rs");
include!("dict_layout_generated.rs");

unsafe impl Send for PyByteArrayObject {}
unsafe impl Sync for PyByteArrayObject {}

unsafe impl Send for PyComplexObject {}
unsafe impl Sync for PyComplexObject {}

include!("capsule_layout_generated.rs");

unsafe impl Send for PyCapsuleObject {}
unsafe impl Sync for PyCapsuleObject {}

unsafe impl Send for PySliceObject {}
unsafe impl Sync for PySliceObject {}

include!("inspection_layout_generated.rs");

unsafe impl Send for PyCodeObject {}
unsafe impl Sync for PyCodeObject {}
unsafe impl Send for PyFrameObject {}
unsafe impl Sync for PyFrameObject {}

unsafe impl Send for PyDateTime_Delta {}
unsafe impl Sync for PyDateTime_Delta {}
unsafe impl Send for PyDateTime_TZInfo {}
unsafe impl Sync for PyDateTime_TZInfo {}
unsafe impl Send for PyDateTime_Date {}
unsafe impl Sync for PyDateTime_Date {}
unsafe impl Send for PyDateTime_Time {}
unsafe impl Sync for PyDateTime_Time {}
unsafe impl Send for PyDateTime_DateTime {}
unsafe impl Sync for PyDateTime_DateTime {}

include!("type_layout_generated.rs");

unsafe impl Send for PyTypeObject {}
unsafe impl Sync for PyTypeObject {}

include!("descriptor_layout_generated.rs");

#[derive(Clone, Copy)]
pub(crate) enum WrapperInvocation {
    Positional(PyWrapperFunc),
    Keywords(PyWrapperFuncKeywords),
}

impl WrapperInvocation {
    pub(crate) fn same_adapter(self, other: Self) -> bool {
        match (self, other) {
            (Self::Positional(left), Self::Positional(right)) => std::ptr::fn_addr_eq(left, right),
            (Self::Keywords(left), Self::Keywords(right)) => std::ptr::fn_addr_eq(left, right),
            _ => false,
        }
    }
}

impl PyWrapperBase {
    /// The foreign declaration must pair the active union arm with its flags.
    pub(crate) unsafe fn invocation(&self) -> Option<WrapperInvocation> {
        if self.flags & PyWrapperFlag_KEYWORDS != 0 {
            unsafe { self.wrapper.keywords }.map(WrapperInvocation::Keywords)
        } else {
            unsafe { self.wrapper.positional }.map(WrapperInvocation::Positional)
        }
    }

    pub(crate) const fn with_invocation(mut self, invocation: WrapperInvocation) -> Self {
        match invocation {
            WrapperInvocation::Positional(adapter) => {
                self.wrapper = PyWrapperCallback {
                    positional: Some(adapter),
                };
                self.flags &= !PyWrapperFlag_KEYWORDS;
            }
            WrapperInvocation::Keywords(adapter) => {
                self.wrapper = PyWrapperCallback {
                    keywords: Some(adapter),
                };
                self.flags |= PyWrapperFlag_KEYWORDS;
            }
        }
        self
    }

    /// Both declarations follow the wrapper flags and callback C contract.
    pub(crate) unsafe fn has_same_adapter(&self, other: &Self) -> bool {
        match (unsafe { self.invocation() }, unsafe { other.invocation() }) {
            (Some(left), Some(right)) => left.same_adapter(right),
            (None, None) => true,
            _ => false,
        }
    }
}

unsafe impl Send for PyGetSetDef {}
unsafe impl Sync for PyGetSetDef {}
unsafe impl Send for PyMemberDef {}
unsafe impl Sync for PyMemberDef {}
unsafe impl Send for PyMethodDescrObject {}
unsafe impl Sync for PyMethodDescrObject {}
unsafe impl Send for PyGetSetDescrObject {}
unsafe impl Sync for PyGetSetDescrObject {}
unsafe impl Send for PyMemberDescrObject {}
unsafe impl Sync for PyMemberDescrObject {}
unsafe impl Send for PyWrapperBase {}
unsafe impl Sync for PyWrapperBase {}
unsafe impl Send for PyWrapperDescrObject {}
unsafe impl Sync for PyWrapperDescrObject {}

include!("module_layout_generated.rs");

include!("thread_state_layout_generated.rs");

impl PyThreadState {
    pub(crate) fn native_view(interp: *mut PyInterpreterState, id: u64) -> Self {
        // Every field is an integer, nullable pointer or nullable C function.
        // The runtime does not instantiate CPython's interpreter machinery.
        let mut state: Self = unsafe { core::mem::zeroed() };
        state.interp = interp;
        state.id = id;
        state._status = THREAD_STATUS_INITIALIZED | THREAD_STATUS_BOUND;
        state
    }

    pub(crate) fn publish_attachment(&mut self, attached: bool) {
        self.holds_gil = c_int::from(attached);
        let state = if attached {
            self._status |= THREAD_STATUS_ACTIVE;
            CThreadAttachmentKind::Attached
        } else {
            self._status &= !THREAD_STATUS_ACTIVE;
            CThreadAttachmentKind::Detached
        };
        self.state.publish(state);
    }

    pub(crate) fn is_attached(&self) -> bool {
        self.state.is_attached()
    }
}

unsafe impl Send for PyInterpreterState {}
unsafe impl Sync for PyInterpreterState {}
unsafe impl Send for _PyErr_StackItem {}
unsafe impl Sync for _PyErr_StackItem {}

include!("exception_layout_generated.rs");

macro_rules! exception_object_send_sync {
    ($($ty:ty),+ $(,)?) => {
        $(
            unsafe impl Send for $ty {}
            unsafe impl Sync for $ty {}
        )+
    };
}

exception_object_send_sync!(
    PyBaseExceptionObject,
    PyBaseExceptionGroupObject,
    PySyntaxErrorObject,
    PyImportErrorObject,
    PyUnicodeErrorObject,
    PySystemExitObject,
    PyOSErrorObject,
    PyStopIterationObject,
    PyNameErrorObject,
    PyAttributeErrorObject,
);

/// Resolve the inherited CPython exception root from exact static builtin type
/// identity.  A user or extension type may choose any ``tp_name``; names are
/// presentation, never physical-layout authority.  Heap/static subtypes inherit
/// the first canonical builtin root in their primary ``tp_base`` chain.
pub unsafe fn exception_layout_root_for_type(
    mut ty: *mut PyTypeObject,
) -> Option<molt_lang_obj_model::ExceptionLayoutRoot> {
    let mut depth = 0usize;
    while !ty.is_null() && depth < 128 {
        if let Some(root) = exc_singleton_layout_root(ty.cast::<PyObject>()) {
            return Some(root);
        }
        ty = unsafe { (*ty).tp_base };
        depth += 1;
    }
    None
}

/// Resolve only the physical byte shape for callers that do not need the
/// concrete Unicode parser/root identity.
pub unsafe fn exception_layout_for_type(
    ty: *mut PyTypeObject,
) -> Option<molt_lang_obj_model::ExceptionLayoutKind> {
    unsafe { exception_layout_root_for_type(ty) }
        .map(molt_lang_obj_model::ExceptionLayoutRoot::kind)
}

/// Address of one object-valued typed field. Scalar fields return `None`;
/// callers use the dedicated scalar members. Field identity, not table index,
/// is the ABI projection authority.
///
/// # Safety
/// `base` must point to an allocation of `layout`'s exact CPython shape.
pub unsafe fn exception_typed_object_slot(
    base: *mut PyBaseExceptionObject,
    layout: molt_lang_obj_model::ExceptionLayoutKind,
    field: molt_lang_obj_model::ExceptionTypedField,
) -> Option<*mut *mut PyObject> {
    use molt_lang_obj_model::ExceptionFieldStorage;
    let policy = layout.field_policy(field)?;
    if base.is_null() || policy.storage == ExceptionFieldStorage::PySsize {
        return None;
    }
    let offset = exception_typed_field_offset(field)? as usize;
    Some(unsafe { base.cast::<u8>().add(offset).cast::<*mut PyObject>() })
}

/// Initialize CPython's non-zero typed scalar sentinel after zero allocation.
///
/// # Safety
/// `base` must point to an allocation of `layout`'s exact shape.
pub unsafe fn initialize_exception_typed_scalars(
    base: *mut PyBaseExceptionObject,
    layout: molt_lang_obj_model::ExceptionLayoutKind,
) {
    if layout == molt_lang_obj_model::ExceptionLayoutKind::OSError {
        unsafe { (*base.cast::<PyOSErrorObject>()).written = -1 };
    }
}

include!("unicode_layout_generated.rs");

unsafe impl Send for PyCFunctionObject {}
unsafe impl Sync for PyCFunctionObject {}
unsafe impl Send for PyCMethodObject {}
unsafe impl Sync for PyCMethodObject {}
unsafe impl Send for PyMethodObject {}
unsafe impl Sync for PyMethodObject {}

pub use crate::type_slots::TypeSlotCode;
include!("type_spec_layout_generated.rs");

impl PyType_Spec {
    /// Narrow `Py_TPFLAGS_*` bits (C `unsigned long`, the `tp_flags` width)
    /// into the `flags` field (C `unsigned int`, as CPython declares it).
    ///
    /// C performs this narrowing implicitly when a spec is initialised from
    /// the flag macros. CPython's type flags occupy bits 0..=31, so every
    /// defined flag fits; a wider value is a caller defect and panics.
    /// `PyType_FromSpec` widens the field back into `tp_flags`.
    pub const fn flags_from_tp_flags(tp_flags: c_ulong) -> c_uint {
        crate::platform::c_ulong_to_c_uint(tp_flags)
    }
}

#[cfg(test)]
mod pytype_spec_flags_tests {
    use super::*;

    // Oracle: CPython v3.12.0 Include/object.h bit positions.
    #[test]
    fn spec_flags_keep_every_cpython_bit_position() {
        assert_eq!(
            PyType_Spec::flags_from_tp_flags(Py_TPFLAGS_DEFAULT | Py_TPFLAGS_BASETYPE),
            1 << 10
        );
        assert_eq!(
            PyType_Spec::flags_from_tp_flags(Py_TPFLAGS_BASETYPE | Py_TPFLAGS_HAVE_GC),
            (1 << 10) | (1 << 14)
        );
        assert_eq!(
            PyType_Spec::flags_from_tp_flags(Py_TPFLAGS_TYPE_SUBCLASS),
            1 << 31
        );
        assert_eq!(PyType_Spec::flags_from_tp_flags(Py_TPFLAGS_DEFAULT), 0);
    }
}

unsafe impl Send for PyType_Slot {}
unsafe impl Sync for PyType_Slot {}
unsafe impl Send for PyType_Spec {}
unsafe impl Sync for PyType_Spec {}
unsafe impl Send for PyModuleDef_Slot {}
unsafe impl Sync for PyModuleDef_Slot {}

unsafe impl Send for PyHeapTypeObject {}
unsafe impl Sync for PyHeapTypeObject {}

pub const PY_VERSION_HEX: c_ulong = DEFAULT_TARGET_PYTHON_VERSION.hex() as c_ulong;

#[allow(non_upper_case_globals)]
#[unsafe(no_mangle)]
pub static Py_Version: c_ulong = PY_VERSION_HEX;

#[allow(non_upper_case_globals)]
#[unsafe(no_mangle)]
pub static mut Py_OptimizeFlag: c_int = 0;

/// Interpret the logical count after target-width C-view conversion.
#[inline]
pub const fn is_immortal_refcnt(count: Py_ssize_t) -> bool {
    count >= molt_codegen_abi::MINIMUM_IMMORTAL_REFCNT
}

include!("bridge_kind_generated.rs");

/// Sentinel: a `*mut PyObject` value for `None` / error returns.
pub const PY_NULL: *mut PyObject = std::ptr::null_mut();

/// Py_RETURN_NONE equivalent (returns a borrowed ref to None object).
/// Callers must Py_INCREF before storing.
#[unsafe(no_mangle)]
pub static mut Py_None: PyObject = PyObject::static_immortal(std::ptr::null_mut());

/// `Py_True` — the live molt-header singleton (`include/Python.h`:
/// `#define Py_True (&Py_True)`), the symbol every witness extension compiled
/// against molt's own header resolves. It is a value-carrying `PyLongObject`
/// (CPython v3.12.0 `Objects/boolobject.c`:
/// `struct _longobject _Py_TrueStruct = { PyObject_HEAD_INIT(&PyBool_Type)
/// { .lv_tag = _PyLong_TRUE_TAG, { 1 } } }`), so an extension's inlined
/// `((PyLongObject*)Py_True)->long_value.ob_digit[0]` reads `1` IN BOUNDS instead
/// of reading OOB past a bare `PyObject` into adjacent static memory (matrix L1
/// #5 / binary-contract data-symbol #5, the `LAYOUT_MISMATCH` corruption vector).
/// `_PyLong_TRUE_TAG = TAG_FROM_SIGN_AND_SIZE(1,1) = (1-1)|(1<<3) = 8`
/// (Include/internal/pycore_long.h). `ob_type = &PyBool_Type` is set in the
/// const initialiser (was patched at runtime); immortal via the ONE
/// [`IMMORTAL_REFCNT`] authority. Reconciled to the same canonical `True` handle
/// as `_Py_TrueStruct` through `bridge::pyobj_to_handle_static`.
#[unsafe(no_mangle)]
pub static mut _Py_TrueStruct: PyLongObject = PyLongObject {
    ob_base: PyObject::static_immortal(&raw mut PyBool_Type),
    long_value: PyLongValue {
        lv_tag: CLongTag::new(CLongSign::Positive, 1).unwrap(),
        ob_digit: [1],
    },
};

/// `Py_False` — value-carrying `PyLongObject` twin of [`Py_True`] (CPython
/// v3.12.0 boolobject.c: `_PyLong_FALSE_TAG = TAG_FROM_SIGN_AND_SIZE(0,0) =
/// (1-0)|(0<<3) = 1`, `ob_digit[0] = 0`), so `((PyLongObject*)Py_False)->
/// long_value.ob_digit[0]` reads `0` IN BOUNDS.
#[unsafe(no_mangle)]
pub static mut _Py_FalseStruct: PyLongObject = PyLongObject {
    ob_base: PyObject::static_immortal(&raw mut PyBool_Type),
    long_value: PyLongValue {
        lv_tag: CLongTag::new(CLongSign::Zero, 0).unwrap(),
        ob_digit: [0],
    },
};

// Rust-only aliases preserve the internal import surface without exporting
// duplicate C data symbols or allocating duplicate singleton objects.
pub use _Py_FalseStruct as Py_False;
pub use _Py_TrueStruct as Py_True;

/// Sentinel returned by rich comparison when the operation is not supported.
/// Extensions compare against this pointer to decide whether to try the
/// reflected operation.  Must be distinct from Py_None.
#[allow(non_upper_case_globals)]
#[unsafe(no_mangle)]
pub static mut Py_NotImplementedSentinel: PyObject =
    PyObject::static_immortal(std::ptr::null_mut());

#[allow(non_upper_case_globals)]
#[unsafe(no_mangle)]
pub static mut Py_EllipsisObject: PyObject = PyObject::static_immortal(std::ptr::null_mut());

// We can't use the macro with const-init for tp_name (C strings aren't const).
// Instead the names are patched by the canonical process ABI bootstrap.
#[allow(non_upper_case_globals)]
#[unsafe(no_mangle)]
pub static mut PyLong_Type: PyTypeObject = unsafe { std::mem::zeroed() };
#[allow(non_upper_case_globals)]
#[unsafe(no_mangle)]
pub static mut PyFloat_Type: PyTypeObject = unsafe { std::mem::zeroed() };
#[allow(non_upper_case_globals)]
#[unsafe(no_mangle)]
pub static mut PyComplex_Type: PyTypeObject = unsafe { std::mem::zeroed() };
#[allow(non_upper_case_globals)]
#[unsafe(no_mangle)]
pub static mut PyUnicode_Type: PyTypeObject = unsafe { std::mem::zeroed() };
#[allow(non_upper_case_globals)]
#[unsafe(no_mangle)]
pub static mut PyBytes_Type: PyTypeObject = unsafe { std::mem::zeroed() };
#[allow(non_upper_case_globals)]
#[unsafe(no_mangle)]
pub static mut PyByteArray_Type: PyTypeObject = unsafe { std::mem::zeroed() };
#[unsafe(no_mangle)]
pub static mut MoltManaged_Type: PyTypeObject = unsafe { std::mem::zeroed() };
#[allow(non_upper_case_globals)]
#[unsafe(no_mangle)]
pub static mut PyList_Type: PyTypeObject = unsafe { std::mem::zeroed() };
#[unsafe(no_mangle)]
pub static mut PyRange_Type: PyTypeObject = unsafe { std::mem::zeroed() };
#[allow(non_upper_case_globals)]
#[unsafe(no_mangle)]
pub static mut PyTuple_Type: PyTypeObject = unsafe { std::mem::zeroed() };

// CPython's builtin tuple owns one immutable sequence table and one immutable
// mapping table.  Keep the storage static, like `PyTuple_Type` itself: source
// extensions cache these addresses and `PyType_Ready` copies/inherits their
// fields.  The function pointers are installed during single-threaded ABI init
// below so the tables never become a second numeric slot-id authority.
static mut MOLT_TUPLE_AS_SEQUENCE: PySequenceMethods = unsafe { std::mem::zeroed() };
static mut MOLT_TUPLE_AS_MAPPING: PyMappingMethods = unsafe { std::mem::zeroed() };
#[allow(non_upper_case_globals)]
#[unsafe(no_mangle)]
pub static mut PyDict_Type: PyTypeObject = unsafe { std::mem::zeroed() };
#[allow(non_upper_case_globals)]
#[unsafe(no_mangle)]
pub static mut PyFrozenDict_Type: PyTypeObject = unsafe { std::mem::zeroed() };
#[allow(non_upper_case_globals)]
#[unsafe(no_mangle)]
pub static mut PyDictProxy_Type: PyTypeObject = unsafe { std::mem::zeroed() };
#[allow(non_upper_case_globals)]
#[unsafe(no_mangle)]
pub static mut Py_GenericAliasType: PyTypeObject = unsafe { std::mem::zeroed() };
#[allow(non_upper_case_globals)]
#[unsafe(no_mangle)]
pub static mut PyContextVar_Type: PyTypeObject = unsafe { std::mem::zeroed() };
#[allow(non_upper_case_globals)]
#[unsafe(no_mangle)]
pub static mut PyContext_Type: PyTypeObject = unsafe { std::mem::zeroed() };
#[allow(non_upper_case_globals)]
#[unsafe(no_mangle)]
pub static mut PyContextToken_Type: PyTypeObject = unsafe { std::mem::zeroed() };
#[allow(non_upper_case_globals)]
#[unsafe(no_mangle)]
pub static mut PySet_Type: PyTypeObject = unsafe { std::mem::zeroed() };
#[allow(non_upper_case_globals)]
#[unsafe(no_mangle)]
pub static mut PyBool_Type: PyTypeObject = unsafe { std::mem::zeroed() };
#[allow(non_upper_case_globals)]
#[unsafe(no_mangle)]
pub static mut PyModule_Type: PyTypeObject = unsafe { std::mem::zeroed() };
#[allow(non_upper_case_globals)]
#[unsafe(no_mangle)]
pub static mut PyModuleDef_Type: PyTypeObject = unsafe { std::mem::zeroed() };
#[allow(non_upper_case_globals)]
#[unsafe(no_mangle)]
pub static mut PyCFunction_Type: PyTypeObject = unsafe { std::mem::zeroed() };
#[unsafe(no_mangle)]
pub static mut PyCMethod_Type: PyTypeObject = unsafe { std::mem::zeroed() };
#[allow(non_upper_case_globals)]
#[unsafe(no_mangle)]
pub static mut PyMethod_Type: PyTypeObject = unsafe { std::mem::zeroed() };
#[allow(non_upper_case_globals)]
#[unsafe(no_mangle)]
pub static mut PyMethodDescr_Type: PyTypeObject = unsafe { std::mem::zeroed() };
#[allow(non_upper_case_globals)]
#[unsafe(no_mangle)]
pub static mut PyClassMethodDescr_Type: PyTypeObject = unsafe { std::mem::zeroed() };
#[allow(non_upper_case_globals)]
#[unsafe(no_mangle)]
pub static mut PyStaticMethod_Type: PyTypeObject = unsafe { std::mem::zeroed() };
#[allow(non_upper_case_globals)]
#[unsafe(no_mangle)]
pub static mut PyClassMethod_Type: PyTypeObject = unsafe { std::mem::zeroed() };
#[allow(non_upper_case_globals)]
#[unsafe(no_mangle)]
pub static mut PyMemberDescr_Type: PyTypeObject = unsafe { std::mem::zeroed() };
#[allow(non_upper_case_globals)]
#[unsafe(no_mangle)]
pub static mut PyGetSetDescr_Type: PyTypeObject = unsafe { std::mem::zeroed() };
#[allow(non_upper_case_globals)]
#[unsafe(no_mangle)]
pub static mut PyWrapperDescr_Type: PyTypeObject = unsafe { std::mem::zeroed() };
#[allow(non_upper_case_globals)]
#[unsafe(no_mangle)]
pub static mut _PyMethodWrapper_Type: PyTypeObject = unsafe { std::mem::zeroed() };
#[allow(non_upper_case_globals)]
#[unsafe(no_mangle)]
pub static mut PyCapsule_Type: PyTypeObject = unsafe { std::mem::zeroed() };
#[allow(non_upper_case_globals)]
#[unsafe(no_mangle)]
pub static mut PySlice_Type: PyTypeObject = unsafe { std::mem::zeroed() };
#[allow(non_upper_case_globals)]
#[unsafe(no_mangle)]
pub static mut PyTraceBack_Type: PyTypeObject = unsafe { std::mem::zeroed() };
#[allow(non_upper_case_globals)]
#[unsafe(no_mangle)]
pub static mut PyMemoryView_Type: PyTypeObject = unsafe { std::mem::zeroed() };
#[allow(non_upper_case_globals)]
#[unsafe(no_mangle)]
pub static mut PyDateTime_DateType: PyTypeObject = unsafe { std::mem::zeroed() };
#[allow(non_upper_case_globals)]
#[unsafe(no_mangle)]
pub static mut PyDateTime_DateTimeType: PyTypeObject = unsafe { std::mem::zeroed() };
#[allow(non_upper_case_globals)]
#[unsafe(no_mangle)]
pub static mut PyDateTime_TimeType: PyTypeObject = unsafe { std::mem::zeroed() };
#[allow(non_upper_case_globals)]
#[unsafe(no_mangle)]
pub static mut PyDateTime_DeltaType: PyTypeObject = unsafe { std::mem::zeroed() };
#[allow(non_upper_case_globals)]
#[unsafe(no_mangle)]
pub static mut PyDateTime_TZInfoType: PyTypeObject = unsafe { std::mem::zeroed() };

#[allow(non_upper_case_globals)]
#[unsafe(no_mangle)]
pub static mut PyDateTime_TimeZone_UTC_Object: PyDateTime_TimeZone = PyDateTime_TimeZone {
    ob_base: PyObject::static_immortal(std::ptr::null_mut()),
    offset: std::ptr::null_mut(),
    name: std::ptr::null_mut(),
};

// ── CPython 3.12 builtin tuple slot adapters ────────────────────────────────
//
// These are deliberately thin adapters over the exported tuple/sequence C-API
// authority.  They exist because the protocol slots have different ownership
// signatures from the public borrowed-reference functions (`sq_item`, for
// example, must return a new reference), and because routing a physical tuple
// back through generic `PySequence_*` dispatch would recurse into this table.

#[inline]
unsafe fn tuple_slot_error(message: String) -> *mut PyObject {
    if let Ok(message) = std::ffi::CString::new(message) {
        unsafe {
            crate::api::errors::PyErr_SetString(
                (&raw mut PyExc_TypeError).cast::<PyObject>(),
                message.as_ptr(),
            )
        };
    }
    std::ptr::null_mut()
}

#[inline]
unsafe extern "C" fn tuple_slot_length(op: *mut PyObject) -> Py_ssize_t {
    unsafe { crate::api::sequences::PyTuple_Size(op) }
}

#[inline]
unsafe extern "C" fn tuple_slot_item(op: *mut PyObject, index: Py_ssize_t) -> *mut PyObject {
    let item = unsafe { crate::api::sequences::PyTuple_GetItem(op, index) };
    if item.is_null() {
        return std::ptr::null_mut();
    }
    unsafe { crate::api::object::Py_NewRef(item) }
}

/// Copy `count` borrowed tuple items into an uninitialized destination tuple.
/// `PyTuple_SetItem` steals the new reference on both success and failure.
unsafe fn tuple_slot_copy(
    destination: *mut PyObject,
    destination_start: Py_ssize_t,
    source: *mut PyObject,
    source_start: Py_ssize_t,
    source_step: Py_ssize_t,
    count: Py_ssize_t,
) -> bool {
    let mut source_index = source_start;
    for offset in 0..count {
        let borrowed = unsafe { crate::api::sequences::PyTuple_GetItem(source, source_index) };
        if borrowed.is_null() {
            if unsafe { crate::api::errors::PyErr_Occurred() }.is_null() {
                unsafe { crate::api::errors::PyErr_BadInternalCall() };
            }
            return false;
        }
        let owned = unsafe { crate::api::object::Py_NewRef(borrowed) };
        if owned.is_null()
            || unsafe {
                crate::api::sequences::PyTuple_SetItem(
                    destination,
                    destination_start + offset,
                    owned,
                )
            } != 0
        {
            return false;
        }
        if offset + 1 < count {
            let Some(next) = source_index.checked_add(source_step) else {
                unsafe { crate::api::errors::PyErr_BadInternalCall() };
                return false;
            };
            source_index = next;
        }
    }
    true
}

unsafe extern "C" fn tuple_slot_concat(left: *mut PyObject, right: *mut PyObject) -> *mut PyObject {
    if unsafe { crate::api::sequences::PyTuple_Check(right) } == 0 {
        let name = unsafe { crate::api::typeobj::object_type_name(right, TypeNameForm::TpName200) };
        return unsafe {
            tuple_slot_error(format!(
                "can only concatenate tuple (not \"{}\") to tuple",
                name
            ))
        };
    }
    let left_len = unsafe { crate::api::sequences::PyTuple_Size(left) };
    let right_len = unsafe { crate::api::sequences::PyTuple_Size(right) };
    if left_len < 0 || right_len < 0 {
        return std::ptr::null_mut();
    }
    if left_len == 0 && unsafe { crate::api::sequences::PyTuple_CheckExact(right) } != 0 {
        return unsafe { crate::api::object::Py_NewRef(right) };
    }
    if right_len == 0 && unsafe { crate::api::sequences::PyTuple_CheckExact(left) } != 0 {
        return unsafe { crate::api::object::Py_NewRef(left) };
    }
    let Some(total) = left_len.checked_add(right_len) else {
        return unsafe { crate::api::errors::PyErr_NoMemory() };
    };
    let result = unsafe { crate::api::sequences::PyTuple_New(total) };
    if result.is_null() {
        return std::ptr::null_mut();
    }
    if !unsafe { tuple_slot_copy(result, 0, left, 0, 1, left_len) }
        || !unsafe { tuple_slot_copy(result, left_len, right, 0, 1, right_len) }
    {
        unsafe { crate::api::refcount::Py_DECREF(result) };
        return std::ptr::null_mut();
    }
    result
}

unsafe extern "C" fn tuple_slot_repeat(
    tuple: *mut PyObject,
    repetitions: Py_ssize_t,
) -> *mut PyObject {
    let input_len = unsafe { crate::api::sequences::PyTuple_Size(tuple) };
    if input_len < 0 {
        return std::ptr::null_mut();
    }
    if (input_len == 0 || repetitions == 1)
        && unsafe { crate::api::sequences::PyTuple_CheckExact(tuple) } != 0
    {
        return unsafe { crate::api::object::Py_NewRef(tuple) };
    }
    if input_len == 0 || repetitions <= 0 {
        return unsafe { crate::api::sequences::PyTuple_New(0) };
    }
    let Some(output_len) = input_len.checked_mul(repetitions) else {
        return unsafe { crate::api::errors::PyErr_NoMemory() };
    };
    let result = unsafe { crate::api::sequences::PyTuple_New(output_len) };
    if result.is_null() {
        return std::ptr::null_mut();
    }
    for repetition in 0..repetitions {
        if !unsafe { tuple_slot_copy(result, repetition * input_len, tuple, 0, 1, input_len) } {
            unsafe { crate::api::refcount::Py_DECREF(result) };
            return std::ptr::null_mut();
        }
    }
    result
}

unsafe extern "C" fn tuple_slot_contains(tuple: *mut PyObject, needle: *mut PyObject) -> c_int {
    let len = unsafe { crate::api::sequences::PyTuple_Size(tuple) };
    if len < 0 {
        return -1;
    }
    for index in 0..len {
        let item = unsafe { crate::api::sequences::PyTuple_GetItem(tuple, index) };
        if item.is_null() {
            if unsafe { crate::api::errors::PyErr_Occurred() }.is_null() {
                unsafe { crate::api::errors::PyErr_BadInternalCall() };
            }
            return -1;
        }
        let equal = unsafe { crate::api::typeobj::PyObject_RichCompareBool(item, needle, 2) };
        if equal != 0 {
            return equal;
        }
    }
    0
}

unsafe extern "C" fn tuple_slot_subscript(
    tuple: *mut PyObject,
    key: *mut PyObject,
) -> *mut PyObject {
    if unsafe { crate::api::abstract_number::PyIndex_Check(key) } != 0 {
        let mut index = unsafe {
            crate::api::abstract_number::PyNumber_AsSsize_t(
                key,
                (&raw mut PyExc_IndexError).cast::<PyObject>(),
            )
        };
        if index == -1 && !unsafe { crate::api::errors::PyErr_Occurred() }.is_null() {
            return std::ptr::null_mut();
        }
        let len = unsafe { crate::api::sequences::PyTuple_Size(tuple) };
        if len < 0 {
            return std::ptr::null_mut();
        }
        if index < 0 {
            index = index.checked_add(len).unwrap_or(index);
        }
        return unsafe { tuple_slot_item(tuple, index) };
    }
    if unsafe { crate::api::slice::PySlice_Check(key) } != 0 {
        let mut start = 0;
        let mut stop = 0;
        let mut step = 0;
        if unsafe { crate::api::slice::PySlice_Unpack(key, &mut start, &mut stop, &mut step) } < 0 {
            return std::ptr::null_mut();
        }
        let tuple_len = unsafe { crate::api::sequences::PyTuple_Size(tuple) };
        if tuple_len < 0 {
            return std::ptr::null_mut();
        }
        let slice_len = unsafe {
            crate::api::slice::PySlice_AdjustIndices(tuple_len, &mut start, &mut stop, step)
        };
        if slice_len <= 0 {
            return unsafe { crate::api::sequences::PyTuple_New(0) };
        }
        if start == 0
            && step == 1
            && slice_len == tuple_len
            && unsafe { crate::api::sequences::PyTuple_CheckExact(tuple) } != 0
        {
            return unsafe { crate::api::object::Py_NewRef(tuple) };
        }
        let result = unsafe { crate::api::sequences::PyTuple_New(slice_len) };
        if result.is_null() {
            return std::ptr::null_mut();
        }
        if !unsafe { tuple_slot_copy(result, 0, tuple, start, step, slice_len) } {
            unsafe { crate::api::refcount::Py_DECREF(result) };
            return std::ptr::null_mut();
        }
        return result;
    }
    let name = unsafe { crate::api::typeobj::object_type_name(key, TypeNameForm::TpName200) };
    unsafe {
        tuple_slot_error(format!(
            "tuple indices must be integers or slices, not {}",
            name
        ))
    }
}

/// Hash a native C tuple through the same accumulator as the managed path.
unsafe extern "C" fn tuple_slot_hash(tuple: *mut PyObject) -> Py_hash_t {
    use std::sync::atomic::Ordering::Relaxed;

    if let Some(value) = crate::bridge::resolved_molt_handle(tuple) {
        return crate::bridge::molt_hash_from_bits(value.bits());
    }
    let len = unsafe { crate::api::sequences::PyTuple_Size(tuple) };
    if len < 0 {
        return C_SEQUENCE_HASH_UNSET;
    }
    let hash = unsafe { &(*tuple.cast::<PyTupleObject>()).ob_hash };
    let cached = hash.load(Relaxed);
    if cached != C_SEQUENCE_HASH_UNSET {
        return cached;
    }
    if unsafe { crate::api::memory::Py_EnterRecursiveCall(c" while hashing a tuple".as_ptr()) } != 0
    {
        return C_SEQUENCE_HASH_UNSET;
    }
    let _recursion = std::mem::DropGuard::new((), |()| unsafe {
        crate::api::memory::Py_LeaveRecursiveCall()
    });
    let mut accumulator = molt_lang_obj_model::hash_policy::TupleHashAccumulator::new();
    for index in 0..len {
        let item = unsafe { crate::api::sequences::PyTuple_GetItem(tuple, index) };
        if item.is_null() {
            if unsafe { crate::api::errors::PyErr_Occurred() }.is_null() {
                unsafe { crate::api::errors::PyErr_BadInternalCall() };
            }
            return -1;
        }
        let lane = unsafe { crate::api::typeobj::PyObject_Hash(item) };
        if lane == -1 {
            return -1;
        }
        accumulator.push(lane as i64);
    }
    let result = accumulator.finish_tuple(len as usize) as Py_hash_t;
    hash.store(result, Relaxed);
    result
}

#[cfg(test)]
mod tuple_hash_policy_tests {
    use super::*;

    #[test]
    fn c_tuple_hash_slot_matches_cpython_target_vectors() {
        let _thread_state = crate::api::object::AbiTestThreadStateTransaction::new();
        crate::bridge::molt_cpython_abi_init();
        for (len, expected32, expected64) in [
            (0, 750394483, 5740354900026072187),
            (1, 1214856301, -8753497827991233192),
            (2, -168982784, -8458139203682520985),
        ] {
            unsafe {
                let tuple = crate::api::sequences::PyTuple_New(len);
                assert!(!tuple.is_null());
                for index in 0..len {
                    let zero = crate::api::numbers::PyLong_FromLong(0);
                    assert!(!zero.is_null());
                    assert_eq!(
                        crate::api::sequences::PyTuple_SetItem(tuple, index, zero),
                        0
                    );
                }
                let hash = PyTuple_Type.tp_hash.unwrap()(tuple);
                let expected = if Py_hash_t::BITS == 32 {
                    expected32
                } else {
                    expected64
                };
                assert_eq!(hash as i64, expected);
                crate::api::refcount::Py_DECREF(tuple);
            }
        }
    }
}

unsafe extern "C" fn tuple_slot_traverse(
    tuple: *mut PyObject,
    visit: Option<PyGcVisitProc>,
    argument: *mut c_void,
) -> c_int {
    if crate::bridge::GLOBAL_BRIDGE
        .managed_handle_for_pyobj(tuple)
        .is_some()
    {
        return unsafe { crate::api::memory::molt_managed_gc_traverse(tuple, visit, argument) };
    }
    let Some(visit) = visit else {
        return 0;
    };
    let len = unsafe { crate::api::sequences::PyTuple_GET_SIZE(tuple) };
    for index in (0..len.max(0)).rev() {
        let item = unsafe { crate::api::sequences::PyTuple_GET_ITEM(tuple, index) };
        if !item.is_null() {
            let result = unsafe { visit(item, argument) };
            if result != 0 {
                return result;
            }
        }
    }
    0
}

unsafe extern "C" fn tuple_slot_new(
    ty: *mut PyTypeObject,
    args: *mut PyObject,
    kwargs: *mut PyObject,
) -> *mut PyObject {
    if ty.is_null() || args.is_null() {
        unsafe { crate::api::errors::PyErr_BadInternalCall() };
        return std::ptr::null_mut();
    }
    if !kwargs.is_null() {
        let keyword_count = unsafe { crate::api::mapping::PyDict_Size(kwargs) };
        if keyword_count < 0 {
            return std::ptr::null_mut();
        }
        if keyword_count != 0 {
            return unsafe { tuple_slot_error("tuple() takes no keyword arguments".to_owned()) };
        }
    }
    let argument_count = unsafe { crate::api::sequences::PyTuple_Size(args) };
    if argument_count < 0 {
        return std::ptr::null_mut();
    }
    if argument_count > 1 {
        return unsafe {
            tuple_slot_error(
                molt_lang_obj_model::argument_diagnostics::ArgumentDiagnostics::named("tuple")
                    .positional_range(0, 1, argument_count as usize),
            )
        };
    }
    let exact = if argument_count == 0 {
        unsafe { crate::api::sequences::PyTuple_New(0) }
    } else {
        let iterable = unsafe { crate::api::sequences::PyTuple_GetItem(args, 0) };
        if iterable.is_null() {
            return std::ptr::null_mut();
        }
        unsafe { crate::api::abstract_sequence::PySequence_Tuple(iterable) }
    };
    if exact.is_null() || std::ptr::eq(ty, &raw mut PyTuple_Type) {
        return exact;
    }

    // CPython's `tuple_subtype_new`: build the exact immutable value first,
    // then copy it into storage owned by the subtype's allocator.  Exact tuples
    // stay on the runtime-backed packed-projection path; only genuine subtypes
    // reach generic variable-size allocation and `molt_tuple_subtype_dealloc`.
    let len = unsafe { crate::api::sequences::PyTuple_Size(exact) };
    let allocate = unsafe { (*ty).tp_alloc }.unwrap_or(crate::api::typeobj::PyType_GenericAlloc);
    let subtype = unsafe { allocate(ty, len) };
    if subtype.is_null() || !unsafe { tuple_slot_copy(subtype, 0, exact, 0, 1, len) } {
        unsafe {
            crate::api::refcount::Py_XDECREF(subtype);
            crate::api::refcount::Py_DECREF(exact);
        }
        return std::ptr::null_mut();
    }
    unsafe { crate::api::refcount::Py_DECREF(exact) };
    subtype
}

static mut MOLT_LONG_AS_NUMBER: PyNumberMethods =
    crate::api::typeobj::builtin_number_table::<crate::api::typeobj::number_owner::Int>();
static mut MOLT_FLOAT_AS_NUMBER: PyNumberMethods =
    crate::api::typeobj::builtin_number_table::<crate::api::typeobj::number_owner::Float>();
static mut MOLT_COMPLEX_AS_NUMBER: PyNumberMethods =
    crate::api::typeobj::builtin_number_table::<crate::api::typeobj::number_owner::Complex>();
static mut MOLT_BOOL_AS_NUMBER: PyNumberMethods =
    crate::api::typeobj::builtin_number_table::<crate::api::typeobj::number_owner::Bool>();
static mut MOLT_SET_AS_NUMBER: PyNumberMethods =
    crate::api::typeobj::builtin_number_table::<crate::api::typeobj::number_owner::Set>();
static mut MOLT_FROZENSET_AS_NUMBER: PyNumberMethods =
    crate::api::typeobj::builtin_number_table::<crate::api::typeobj::number_owner::FrozenSet>();
static mut MOLT_DICT_AS_NUMBER: PyNumberMethods =
    crate::api::typeobj::builtin_number_table::<crate::api::typeobj::number_owner::Dict>();

/// Process-owned type storage, installed only by the canonical ABI bootstrap.
///
/// # Safety
/// Must run once, before slots or runtime bindings are published. Reinitializing
/// live shells would erase GC flags and invalidate descriptor/type ownership.
pub(crate) unsafe fn initialize_static_type_storage() {
    macro_rules! set_name {
        ($ty:expr, $s:literal) => {
            $ty.tp_name = $s.as_ptr().cast();
            $ty.tp_flags = Py_TPFLAGS_READY;
            // Builtin type statics are `std::mem::zeroed()` (ob_refcnt == 0 ==
            // MORTAL). Immortal-init them through the single authority so a net
            // over-DECREF cannot `tp_dealloc` a statically-allocated type.
            $ty.ob_base.ob_base.refcount = CObjectRefcount::static_immortal();
            // Every type object's metatype is `type` (CPython `Py_TYPE(&Py*_Type)
            // == &PyType_Type`). `zeroed()` left `ob_type` NULL, so hashing a
            // static type object (numpy hashes the `object` type during dtype
            // registration) found a NULL metatype -> NULL tp_hash -> "unhashable
            // type: 'object'". `&PyType_Type` is a stable static address here.
            $ty.ob_base.ob_base.ob_type = &raw mut PyType_Type;
        };
    }
    unsafe {
        set_name!(PyLong_Type, b"int\0");
        set_name!(PyFloat_Type, b"float\0");
        set_name!(PyComplex_Type, b"complex\0");
        set_name!(PyUnicode_Type, b"str\0");
        set_name!(PyBytes_Type, b"bytes\0");
        set_name!(PyByteArray_Type, b"bytearray\0");
        set_name!(MoltManaged_Type, b"molt.managed\0");
        set_name!(PyList_Type, b"list\0");
        set_name!(PyRange_Type, b"range\0");
        set_name!(PyTuple_Type, b"tuple\0");
        set_name!(PyDict_Type, b"dict\0");
        set_name!(PyFrozenDict_Type, b"frozendict\0");
        set_name!(PyDictProxy_Type, b"mappingproxy\0");
        set_name!(Py_GenericAliasType, b"types.GenericAlias\0");
        set_name!(PyContextVar_Type, b"_contextvars.ContextVar\0");
        set_name!(PyContext_Type, b"_contextvars.Context\0");
        set_name!(PyContextToken_Type, b"_contextvars.Token\0");
        set_name!(PySet_Type, b"set\0");
        set_name!(PyBool_Type, b"bool\0");
        set_name!(PyModule_Type, b"module\0");
        set_name!(PyModuleDef_Type, b"moduledef\0");
        set_name!(PyCFunction_Type, b"builtin_function_or_method\0");
        set_name!(PyCMethod_Type, b"builtin_method\0");
        set_name!(PyMethod_Type, b"method\0");
        set_name!(PyMethodDescr_Type, b"method_descriptor\0");
        set_name!(PyClassMethodDescr_Type, b"classmethod_descriptor\0");
        set_name!(PyStaticMethod_Type, b"staticmethod\0");
        set_name!(PyClassMethod_Type, b"classmethod\0");
        // Instances use the runtime's existing wrapper storage and descriptor
        // protocol; this bound class shell supplies canonical public identity.
        PyStaticMethod_Type.tp_base = &raw mut PyBaseObject_Type;
        PyClassMethod_Type.tp_base = &raw mut PyBaseObject_Type;
        set_name!(PyMemberDescr_Type, b"member_descriptor\0");
        set_name!(PyGetSetDescr_Type, b"getset_descriptor\0");
        set_name!(PyWrapperDescr_Type, b"wrapper_descriptor\0");
        set_name!(_PyMethodWrapper_Type, b"method-wrapper\0");
        set_name!(PyCapsule_Type, b"PyCapsule\0");
        set_name!(PySlice_Type, b"slice\0");
        set_name!(PyTraceBack_Type, b"traceback\0");
        set_name!(PyMemoryView_Type, b"memoryview\0");
        PyMemoryView_Type.tp_basicsize =
            std::mem::offset_of!(PyMemoryViewObject, ob_array) as Py_ssize_t;
        PyMemoryView_Type.tp_itemsize = std::mem::size_of::<Py_ssize_t>() as Py_ssize_t;
        set_name!(PyDateTime_DateType, b"datetime.date\0");
        set_name!(PyDateTime_DateTimeType, b"datetime.datetime\0");
        set_name!(PyDateTime_TimeType, b"datetime.time\0");
        set_name!(PyDateTime_DeltaType, b"datetime.timedelta\0");
        set_name!(PyDateTime_TZInfoType, b"datetime.tzinfo\0");

        // These process-owned tables are installed once with the static shells.
        // Runtime rebinding changes namespace custody, never their physical ABI.
        PyLong_Type.tp_as_number = &raw mut MOLT_LONG_AS_NUMBER;
        PyFloat_Type.tp_as_number = &raw mut MOLT_FLOAT_AS_NUMBER;
        PyComplex_Type.tp_as_number = &raw mut MOLT_COMPLEX_AS_NUMBER;
        PyBool_Type.tp_as_number = &raw mut MOLT_BOOL_AS_NUMBER;
        PySet_Type.tp_as_number = &raw mut MOLT_SET_AS_NUMBER;
        PyFrozenSet_Type.tp_as_number = &raw mut MOLT_FROZENSET_AS_NUMBER;
        PyDict_Type.tp_as_number = &raw mut MOLT_DICT_AS_NUMBER;
        crate::api::typeobj::install_frozendict_slots();

        // The builtin list owns physical sequence slots. Managed/native
        // descendants inherit these exact functions through declared owners.
        crate::api::sequences::list_slots::initialize();

        MOLT_TUPLE_AS_SEQUENCE.sq_length = Some(tuple_slot_length);
        MOLT_TUPLE_AS_SEQUENCE.sq_concat = Some(tuple_slot_concat);
        MOLT_TUPLE_AS_SEQUENCE.sq_repeat = Some(tuple_slot_repeat);
        MOLT_TUPLE_AS_SEQUENCE.sq_item = Some(tuple_slot_item);
        MOLT_TUPLE_AS_SEQUENCE.sq_contains = Some(tuple_slot_contains);
        MOLT_TUPLE_AS_MAPPING.mp_length = Some(tuple_slot_length);
        MOLT_TUPLE_AS_MAPPING.mp_subscript = Some(tuple_slot_subscript);
        PyTuple_Type.tp_as_sequence = &raw mut MOLT_TUPLE_AS_SEQUENCE;
        PyTuple_Type.tp_as_mapping = &raw mut MOLT_TUPLE_AS_MAPPING;
        PyTuple_Type.tp_dealloc = Some(crate::api::sequences::molt_tuple_subtype_dealloc);
        PyTuple_Type.tp_hash = Some(tuple_slot_hash);
        PyTuple_Type.tp_traverse = Some(tuple_slot_traverse);
        // Tuple immutability deliberately excludes tp_clear: clearing reachable
        // items would violate the publication invariant.
        PyTuple_Type.tp_clear = None;
        PyTuple_Type.tp_iter = Some(crate::api::object::PySeqIter_New);
        PyTuple_Type.tp_alloc = Some(crate::api::typeobj::PyType_GenericAlloc);
        PyTuple_Type.tp_new = Some(tuple_slot_new);
        PyTuple_Type.tp_free = Some(crate::api::memory::PyObject_GC_Del);
        // Structural (element-wise) comparison. Without this slot two distinct
        // tuple objects with equal contents compare unequal by object identity,
        // which breaks numpy ufunc dispatch (get_info_no_cast) — see
        // `molt_tuple_richcompare`.
        PyTuple_Type.tp_richcompare = Some(crate::api::sequences::molt_tuple_richcompare);
        // Sibling structural-comparison slots (close the same zeroed-shell class on
        // the container types numpy/scipy touch): list is element-wise like tuple;
        // dict is EQ/NE key-value equality. Without them two distinct-but-equal
        // list/dict objects compare unequal by object identity in do_richcompare.
        PyList_Type.tp_richcompare = Some(crate::api::sequences::molt_list_richcompare);
        PyList_Type.tp_dealloc = Some(crate::api::memory::molt_list_dealloc);
        PyList_Type.tp_traverse = Some(crate::api::memory::molt_list_gc_traverse);
        PyList_Type.tp_clear = Some(crate::api::memory::molt_list_gc_clear);
        PyList_Type.tp_alloc = Some(crate::api::typeobj::PyType_GenericAlloc);
        PyList_Type.tp_free = Some(crate::api::memory::PyObject_GC_Del);
        for ty in [
            &raw mut PyDict_Type,
            &raw mut PyFrozenDict_Type,
            &raw mut PySet_Type,
            &raw mut PyFrozenSet_Type,
            &raw mut PyModule_Type,
            &raw mut PyTraceBack_Type,
        ] {
            (*ty).tp_traverse = Some(crate::api::memory::molt_managed_gc_traverse);
        }
        for ty in [
            &raw mut PyDict_Type,
            &raw mut PySet_Type,
            &raw mut PyModule_Type,
        ] {
            (*ty).tp_clear = Some(crate::api::memory::molt_managed_gc_clear);
        }
        PyDict_Type.tp_richcompare = Some(crate::api::mapping::molt_dict_richcompare);
        PyFrozenDict_Type.tp_richcompare = Some(crate::api::mapping::molt_frozendict_richcompare);
        PySet_Type.tp_richcompare = Some(crate::api::sequences::molt_set_richcompare);
        PyFrozenSet_Type.tp_richcompare = Some(crate::api::sequences::molt_set_richcompare);

        // ── Builtin VALUE-type slots (CLASS1-SLOTS): `tp_hash` + `tp_richcompare`
        // on int/bool/float/complex/str/bytes. numpy 2.4.2 `DUAL_INHERIT`/
        // `DUAL_INHERIT2` (`multiarraymodule.c:4827-4835`) copies these straight
        // off molt's statics onto its Double/CDouble/String/Unicode scalar types
        // (and the `Long` scalar inherits `PyLong_Type`'s via the `tp_base` chain
        // at `PyType_Ready`); a NULL slot left those numpy scalars UNHASHABLE and
        // NON-COMPARABLE and broke `_multiarray_umath` init. Values verified
        // against CPython 3.12 `Objects/{long,float,complex,unicode,bytes}object.c`.
        //
        // `tp_hash`: one generic slot routing a molt-native value through the
        // runtime hash authority (`bridge::molt_hash_from_bits`, the same path
        // `PyObject_Hash` takes — `hash(2)==2`), a foreign complex/float through
        // its CPython-compatible layout. bool is a `PyLongObject` (lv_tag 8/1),
        // so it shares the int slots.
        PyLong_Type.tp_hash = Some(crate::api::typeobj::molt_generic_hash);
        PyBool_Type.tp_hash = Some(crate::api::typeobj::molt_generic_hash);
        PyFloat_Type.tp_hash = Some(crate::api::typeobj::molt_generic_hash);
        PyComplex_Type.tp_hash = Some(crate::api::typeobj::molt_generic_hash);
        PyUnicode_Type.tp_hash = Some(crate::api::typeobj::molt_generic_hash);
        PyBytes_Type.tp_hash = Some(crate::api::typeobj::molt_declaring_bytes_hash);
        PyBytes_Type.tp_dealloc = Some(crate::api::strings::molt_native_bytes_dealloc);
        // `tp_richcompare`: per-type value comparison mirroring the landed
        // container slots. int-vs-non-int / float-vs-other / str-vs-non-str /
        // bytes-vs-non-bytes / complex-ordering all defer with NotImplemented
        // exactly where CPython does. bool inherits int's `long_richcompare`.
        PyLong_Type.tp_richcompare = Some(crate::api::typeobj::molt_long_richcompare);
        PyBool_Type.tp_richcompare = Some(crate::api::typeobj::molt_long_richcompare);
        PyFloat_Type.tp_richcompare = Some(crate::api::typeobj::molt_float_richcompare);
        PyComplex_Type.tp_richcompare = Some(crate::api::typeobj::molt_complex_richcompare);
        PyUnicode_Type.tp_richcompare = Some(crate::api::typeobj::molt_str_richcompare);
        PyBytes_Type.tp_richcompare = Some(crate::api::typeobj::molt_bytes_richcompare);
        PyByteArray_Type.tp_richcompare = Some(crate::api::typeobj::molt_bytearray_richcompare);
        PyBytes_Type.tp_as_buffer = Box::into_raw(Box::new(PyBufferProcs {
            bf_getbuffer: Some(crate::api::typeobj::molt_bytes_getbuffer),
            bf_releasebuffer: None,
        }))
        .cast();
        PyByteArray_Type.tp_as_buffer = Box::into_raw(Box::new(PyBufferProcs {
            bf_getbuffer: Some(crate::api::strings::molt_bytearray_getbuffer),
            bf_releasebuffer: Some(crate::api::strings::molt_bytearray_releasebuffer),
        }))
        .cast();
        // Numeric base repr reads storage; inherited object.str consults the
        // actual repr slot, including a native subtype override.
        PyLong_Type.tp_repr = Some(crate::api::typeobj::molt_long_repr);
        PyLong_Type.tp_str = Some(crate::api::typeobj::object_str);
        PyBool_Type.tp_repr = Some(crate::api::typeobj::molt_native_repr);
        PyBool_Type.tp_str = Some(crate::api::typeobj::object_str);
        PyFloat_Type.tp_repr = Some(crate::api::typeobj::molt_float_repr);
        PyFloat_Type.tp_str = Some(crate::api::typeobj::object_str);
        PyComplex_Type.tp_repr = Some(crate::api::typeobj::molt_complex_repr);
        PyComplex_Type.tp_str = Some(crate::api::typeobj::object_str);
        PyUnicode_Type.tp_repr = Some(crate::api::typeobj::molt_native_repr);
        PyUnicode_Type.tp_str = Some(crate::api::typeobj::molt_native_str);
        PyNone_Type.tp_repr = Some(crate::api::typeobj::molt_native_repr);
        PyNone_Type.tp_str = Some(crate::api::typeobj::molt_native_str);

        PyByteArray_Type.tp_dealloc = Some(crate::api::strings::molt_bytearray_dealloc);
        PyLong_Type.tp_dealloc = Some(crate::api::numbers::molt_numeric_scalar_dealloc);
        PyFloat_Type.tp_dealloc = Some(crate::api::numbers::molt_numeric_scalar_dealloc);
        PyComplex_Type.tp_dealloc = Some(crate::api::numbers::molt_complex_dealloc);
        // PyDictProxy_Type is a static projection of the runtime mappingproxy.
        // GenericAlias is an opaque projection of its sole runtime owner.
        // Runtime traversal owns origin, arguments and the parameter cache.
        Py_GenericAliasType.tp_basicsize = std::mem::size_of::<PyObject>() as Py_ssize_t;
        Py_GenericAliasType.tp_flags |= Py_TPFLAGS_HAVE_GC;
        Py_GenericAliasType.tp_traverse = Some(crate::api::memory::molt_managed_gc_traverse);
        Py_GenericAliasType.tp_clear = None;
        PyContextVar_Type.tp_basicsize = std::mem::size_of::<PyObject>() as Py_ssize_t;
        PyContext_Type.tp_basicsize = std::mem::size_of::<PyObject>() as Py_ssize_t;
        PyContextToken_Type.tp_basicsize = std::mem::size_of::<PyObject>() as Py_ssize_t;
        PyCapsule_Type.tp_basicsize = std::mem::size_of::<PyCapsuleObject>() as Py_ssize_t;
        PyCapsule_Type.tp_flags |= Py_TPFLAGS_HAVE_GC;
        PyCapsule_Type.tp_traverse = Some(crate::api::capsule::molt_capsule_traverse);
        PyCapsule_Type.tp_clear = Some(crate::api::capsule::molt_capsule_clear);
        PyCapsule_Type.tp_dealloc = Some(crate::api::capsule::molt_capsule_dealloc);
        // Exact slices have one runtime owner and a concrete bridge projection.
        // The collector traverses runtime fields; C field mirrors add no graph edges.
        PySlice_Type.tp_basicsize = std::mem::size_of::<PySliceObject>() as Py_ssize_t;
        PySlice_Type.tp_flags |= Py_TPFLAGS_HAVE_GC;
        PySlice_Type.tp_traverse = Some(crate::api::memory::molt_managed_gc_traverse);
        PySlice_Type.tp_clear = None;
        // These slots project the same runtime semantic object. Bridge custody
        // retires its physical view; no independent native deallocator exists.
        PyMemoryView_Type.tp_flags |= Py_TPFLAGS_HAVE_GC | Py_TPFLAGS_SEQUENCE;
        PyMemoryView_Type.tp_traverse = Some(crate::api::memory::molt_managed_gc_traverse);
        PyMemoryView_Type.tp_as_buffer = Box::into_raw(Box::new(PyBufferProcs {
            bf_getbuffer: Some(crate::api::buffer::managed_storage_getbuffer),
            bf_releasebuffer: Some(crate::api::memory::memoryview_releasebuffer),
        }))
        .cast();
        PyMemoryView_Type.tp_as_mapping = Box::into_raw(Box::new(PyMappingMethods {
            mp_length: Some(crate::api::object::PyObject_Size),
            mp_subscript: Some(crate::api::object::PyObject_GetItem),
            mp_ass_subscript: Some(crate::api::object::molt_ass_subscript),
        }))
        .cast();
        PyMemoryView_Type.tp_iter = Some(crate::api::object::PyObject_GetIter);
        let mut sequence: PySequenceMethods = std::mem::zeroed();
        sequence.sq_length = Some(crate::api::object::PyObject_Size);
        sequence.sq_item = Some(crate::api::memory::memoryview_item);
        sequence.sq_ass_item = Some(crate::api::memory::memoryview_ass_item);
        PyMemoryView_Type.tp_as_sequence = Box::into_raw(Box::new(sequence));
        PyMemoryView_Type.tp_hash = Some(crate::api::typeobj::molt_generic_hash);
        PyMemoryView_Type.tp_richcompare = Some(crate::api::memory::memoryview_richcompare);
        PyMemoryView_Type.tp_repr = Some(crate::api::typeobj::molt_native_repr);

        PyDateTime_DateType.tp_basicsize = std::mem::size_of::<PyDateTime_Date>() as Py_ssize_t;
        PyDateTime_DateTimeType.tp_basicsize =
            std::mem::size_of::<PyDateTime_DateTime>() as Py_ssize_t;
        PyDateTime_TimeType.tp_basicsize = std::mem::size_of::<PyDateTime_Time>() as Py_ssize_t;
        PyDateTime_DeltaType.tp_basicsize = std::mem::size_of::<PyDateTime_Delta>() as Py_ssize_t;
        PyDateTime_TZInfoType.tp_basicsize = std::mem::size_of::<PyDateTime_TZInfo>() as Py_ssize_t;
        PyDateTime_DateType.tp_dealloc = Some(crate::api::datetime::molt_datetime_dealloc);
        PyDateTime_DateTimeType.tp_dealloc = Some(crate::api::datetime::molt_datetime_dealloc);
        PyDateTime_TimeType.tp_dealloc = Some(crate::api::datetime::molt_datetime_dealloc);
        PyDateTime_DeltaType.tp_dealloc = Some(crate::api::datetime::molt_datetime_dealloc);
        PyCFunction_Type.tp_call = Some(crate::api::object::molt_cfunction_call);
        PyCFunction_Type.tp_basicsize = std::mem::size_of::<PyCFunctionObject>() as Py_ssize_t;
        PyCFunction_Type.tp_flags |= Py_TPFLAGS_HAVE_VECTORCALL;
        PyCFunction_Type.tp_vectorcall_offset =
            std::mem::offset_of!(PyCFunctionObject, vectorcall) as Py_ssize_t;
        PyCFunction_Type.tp_dealloc = Some(crate::api::object::molt_cfunction_dealloc);
        PyCMethod_Type.tp_call = Some(crate::api::object::molt_cfunction_call);
        PyCMethod_Type.tp_basicsize = std::mem::size_of::<PyCMethodObject>() as Py_ssize_t;
        PyCMethod_Type.tp_base = &raw mut PyCFunction_Type;
        PyCMethod_Type.tp_flags |= Py_TPFLAGS_HAVE_VECTORCALL;
        PyCMethod_Type.tp_vectorcall_offset = (std::mem::offset_of!(PyCMethodObject, func)
            + std::mem::offset_of!(PyCFunctionObject, vectorcall))
            as Py_ssize_t;
        PyCMethod_Type.tp_dealloc = Some(crate::api::object::molt_cfunction_dealloc);
        PyMethod_Type.tp_call = Some(crate::api::object::PyVectorcall_Call);
        PyMethod_Type.tp_basicsize = std::mem::size_of::<PyMethodObject>() as Py_ssize_t;
        PyMethod_Type.tp_flags |= Py_TPFLAGS_HAVE_VECTORCALL;
        PyMethod_Type.tp_vectorcall_offset =
            std::mem::offset_of!(PyMethodObject, vectorcall) as Py_ssize_t;
        PyMethod_Type.tp_dealloc = Some(crate::api::object::molt_method_dealloc);
        // CPython's `PyType_Type.tp_call = type_call` — calling a type object
        // (class instantiation from C) drives `tp_new`/`tp_init`. A C-extension
        // metatype (numpy's `PyArrayDTypeMeta_Type` sets `tp_base = &PyType_Type`
        // at import) inherits this via PyType_Ready slot inheritance; without it
        // every `SomeDTypeClass()` call fails "'numpy._DTypeMeta' object is not
        // callable" during `_multiarray_umath` init.
        PyType_Type.tp_call = Some(crate::api::typeobj::molt_type_call);
        // Runtime-owned root types do not traverse native slot inheritance at
        // readiness. Their C allocation slots must be complete at bootstrap.
        PyType_Type.tp_alloc = Some(crate::api::typeobj::PyType_GenericAlloc);
        // The constructor of a C metatype chains to these two slots.
        PyType_Type.tp_new = Some(crate::api::typeobj::type_new);
        PyType_Type.tp_init = Some(crate::api::typeobj::type_init);
        // CPython `type` inherits `object.__hash__` (identity `_Py_HashPointer`):
        // a class is hashable by identity. Without this slot, hashing any class
        // object raises "unhashable type: 'type'" — numpy.dtypes registration
        // hashes its DType CLASSES during `_multiarray_umath` init and aborts.
        // numpy's `_DTypeMeta` (tp_base = &PyType_Type) inherits this via
        // PyType_Ready slot inheritance.
        PyType_Type.tp_hash = Some(crate::api::typeobj::molt_type_identity_hash);
        // Without this slot a C class shows the text of `object.__repr__`.
        PyType_Type.tp_repr = Some(crate::api::typeobj::type_repr);
        // CPython `type.tp_is_gc = type_is_gc`: only heap type objects are GC
        // candidates, even though the static `type` object itself carries
        // HAVE_GC. numpy's `dtypemeta_is_gc` calls this slot directly through
        // `PyType_Type`; a NULL slot becomes a wasm `call_indirect` through
        // table entry zero and traps before `_multiarray_umath` can initialize.
        // Metatypes that leave the slot empty inherit this same authority in
        // `PyType_Ready`.
        PyType_Type.tp_is_gc = Some(crate::api::typeobj::molt_type_is_gc);
        // The HAVE_GC contract is a sibling family: CPython's type object also
        // owns type_traverse/type_clear. Publishing only type_is_gc makes heap
        // metatypes collectible in name but leaves their dict/MRO/module cycles
        // invisible and uncleared.
        PyType_Type.tp_traverse = Some(crate::api::typeobj::molt_type_traverse);
        PyType_Type.tp_clear = Some(crate::api::typeobj::molt_type_clear);
        PyType_Type.tp_dealloc = Some(crate::api::typeobj::type_dealloc);
        PyType_Type.tp_weaklistoffset =
            std::mem::offset_of!(PyTypeObject, tp_weaklist) as Py_ssize_t;
        PyType_Type.tp_free = Some(crate::api::memory::PyObject_GC_Del);

        set_name!(PyNone_Type, b"NoneType\0");
        set_name!(PyNotImplemented_Type, b"NotImplementedType\0");
        set_name!(PyEllipsis_Type, b"ellipsis\0");
        set_name!(PyType_Type, b"type\0");
        set_name!(PyBaseObject_Type, b"object\0");
        set_name!(PyFrozenSet_Type, b"frozenset\0");

        // ── Builtin type-object shells: full CPython v3.12.0 `tp_flags` / `tp_base`
        // / `tp_basicsize`. The `set_name!` above left `tp_flags = READY` only, so
        // `PyType_FastSubclass(&PyLong_Type, LONG_SUBCLASS)`, `PyType_HasFeature(_,
        // BASETYPE)` and the `tp_base`-chain `PyType_IsSubtype` all answered wrong
        // (numpy's inlined feature/subclass tests miss). Per-type `tp_flags` verified
        // against each `Objects/*.c` static initialiser PLUS the `*_SUBCLASS` bits
        // `inherit_special` folds in at ready-time (e.g. bool inherits LONG_SUBCLASS
        // from int); `tp_base` set so the subtype chain terminates at `object`
        // (matrix PyTypeObject #1/#2/#5, L3). `tp_basicsize` is set for the numeric
        // /object leaves numpy subclasses (their layout is a real molt struct);
        // container/str/module basicsize is left to the bridge (molt does not store
        // them as fixed CPython structs) — flagged, not silently faked.
        macro_rules! shell {
            ($ty:expr, $flags:expr, $base:expr) => {
                $ty.tp_flags = ($flags) | Py_TPFLAGS_READY;
                $ty.tp_base = $base;
                // Metatype of every type object is `type` (see set_name!). Without
                // this, hashing / type(obj) on a static type finds a NULL ob_type.
                $ty.ob_base.ob_base.ob_type = &raw mut PyType_Type;
            };
        }
        let object: *mut PyTypeObject = &raw mut PyBaseObject_Type;
        shell!(PyNotImplemented_Type, Py_TPFLAGS_DEFAULT, object);
        shell!(PyEllipsis_Type, Py_TPFLAGS_DEFAULT, object);
        PyNotImplemented_Type.tp_basicsize = std::mem::size_of::<PyObject>() as Py_ssize_t;
        PyEllipsis_Type.tp_basicsize = std::mem::size_of::<PyObject>() as Py_ssize_t;
        shell!(
            PyRange_Type,
            Py_TPFLAGS_DEFAULT | Py_TPFLAGS_SEQUENCE,
            object
        );
        shell!(
            PyDictProxy_Type,
            Py_TPFLAGS_DEFAULT | Py_TPFLAGS_MAPPING,
            object
        );
        // Runtime-backed exported shells own compact protocol storage and need
        // real namespace/slot readiness after production hooks are installed.
        for object in type_static_ptrs() {
            let tp = object.cast::<PyTypeObject>();
            if let Some(protocols) = crate::bridge::GLOBAL_BRIDGE.runtime_protocols_for_type(tp) {
                protocols.attach(tp);
                (*tp).tp_flags &= !Py_TPFLAGS_READY;
            }
        }
        // object — root of the hierarchy; DEFAULT|BASETYPE, no base.
        PyBaseObject_Type.tp_flags = Py_TPFLAGS_DEFAULT | Py_TPFLAGS_BASETYPE | Py_TPFLAGS_READY;
        PyBaseObject_Type.tp_base = std::ptr::null_mut();
        PyBaseObject_Type.tp_basicsize = std::mem::size_of::<PyObject>() as Py_ssize_t;
        PyBaseObject_Type.tp_alloc = Some(crate::api::typeobj::PyType_GenericAlloc);
        PyBaseObject_Type.tp_init = Some(crate::api::typeobj::object_init);
        PyBaseObject_Type.tp_new = Some(crate::api::typeobj::object_new);
        PyBaseObject_Type.tp_repr = Some(crate::api::typeobj::object_repr);
        PyBaseObject_Type.tp_str = Some(crate::api::typeobj::object_str);
        PyBaseObject_Type.tp_richcompare = Some(crate::api::typeobj::object_richcompare);
        PyBaseObject_Type.tp_dealloc = Some(crate::api::typeobj::object_dealloc);
        PyBaseObject_Type.tp_free = Some(crate::api::memory::PyObject_Free);
        // Ordinary extension types inherit the generic descriptor/dictionary
        // protocol at readiness. Lookup consumes those published slots directly.
        PyBaseObject_Type.tp_getattro = Some(crate::api::object::PyObject_GenericGetAttr);
        PyBaseObject_Type.tp_setattro = Some(crate::api::object::PyObject_GenericSetAttr);
        // CPython `object.__hash__` is identity (`_Py_HashPointer`): a bare
        // `object()` and every subclass that does not override it are hashable by
        // identity. molt previously left this NULL, so a foreign `object()`
        // instance (numpy hashes one during dtype registration) raised
        // "unhashable type: 'object'". The genuinely-unhashable builtin CONTAINERS
        // (list/dict/set/bytearray) set `PyObject_HashNotImplemented` explicitly
        // just below, so they stay unhashable in the C-ABI path even though the
        // object root now carries a hash (CPython achieves the same end state via
        // the tp_richcompare-without-tp_hash reset rule). molt-native containers
        // are independently gated by `is_unhashable_type` and are unaffected.
        PyBaseObject_Type.tp_hash = Some(crate::api::typeobj::molt_type_identity_hash);
        PyList_Type.tp_hash = Some(crate::api::typeobj::PyObject_HashNotImplemented);
        PyDict_Type.tp_hash = Some(crate::api::typeobj::PyObject_HashNotImplemented);
        PyFrozenDict_Type.tp_hash = Some(crate::api::typeobj::molt_generic_hash);
        PySet_Type.tp_hash = Some(crate::api::typeobj::PyObject_HashNotImplemented);
        PyByteArray_Type.tp_hash = Some(crate::api::typeobj::PyObject_HashNotImplemented);
        // type — the metaclass. HAVE_GC|BASETYPE|TYPE_SUBCLASS|HAVE_VECTORCALL|
        // ITEMS_AT_END. (tp_basicsize = sizeof(PyHeapTypeObject) + tp_itemsize are
        // set with the heap-type work.) numpy's `_DTypeMeta` sets tp_base=&PyType_Type.
        shell!(
            PyType_Type,
            Py_TPFLAGS_DEFAULT
                | Py_TPFLAGS_HAVE_GC
                | Py_TPFLAGS_BASETYPE
                | Py_TPFLAGS_TYPE_SUBCLASS
                | Py_TPFLAGS_HAVE_VECTORCALL
                | Py_TPFLAGS_ITEMS_AT_END,
            object
        );
        // `type` instances ARE heap types: CPython `PyType_Type.tp_basicsize =
        // sizeof(PyHeapTypeObject)`, `tp_itemsize = sizeof(PyMemberDef)`. A metatype
        // that leaves its own basicsize 0 (numpy's `_DTypeMeta`, tp_base=&PyType_Type)
        // inherits this at ready-time, so its instances have room for the ht_* tail.
        PyType_Type.tp_basicsize = std::mem::size_of::<PyHeapTypeObject>() as Py_ssize_t;
        PyType_Type.tp_itemsize = std::mem::size_of::<PyMemberDef>() as Py_ssize_t;
        // CPython type's physical instance dictionary is PyTypeObject.tp_dict.
        // Generic attribute get/set/delete uses this layout without publishing
        // semantic type caches or slots; default type mutation owns publication.
        PyType_Type.tp_dictoffset = core::mem::offset_of!(PyTypeObject, tp_dict) as Py_ssize_t;
        // int — LONG_SUBCLASS|BASETYPE|MATCH_SELF; variable-length (ob_digit tail).
        shell!(
            PyLong_Type,
            Py_TPFLAGS_DEFAULT
                | Py_TPFLAGS_BASETYPE
                | Py_TPFLAGS_LONG_SUBCLASS
                | _Py_TPFLAGS_MATCH_SELF,
            object
        );
        PyLong_Type.tp_basicsize =
            core::mem::offset_of!(PyLongObject, long_value.ob_digit) as Py_ssize_t;
        PyLong_Type.tp_itemsize = std::mem::size_of::<u32>() as Py_ssize_t;
        // bool — subclass of int (inherits LONG_SUBCLASS); NOT BASETYPE (final).
        shell!(
            PyBool_Type,
            Py_TPFLAGS_DEFAULT | Py_TPFLAGS_LONG_SUBCLASS | _Py_TPFLAGS_MATCH_SELF,
            &raw mut PyLong_Type
        );
        PyBool_Type.tp_basicsize =
            core::mem::offset_of!(PyLongObject, long_value.ob_digit) as Py_ssize_t;
        PyBool_Type.tp_itemsize = std::mem::size_of::<u32>() as Py_ssize_t;
        // float — BASETYPE|MATCH_SELF. CPython PyFloatObject = {PyObject_HEAD; double}.
        shell!(
            PyFloat_Type,
            Py_TPFLAGS_DEFAULT | Py_TPFLAGS_BASETYPE | _Py_TPFLAGS_MATCH_SELF,
            object
        );
        PyFloat_Type.tp_basicsize = (std::mem::size_of::<PyObject>()
            + std::mem::size_of::<std::os::raw::c_double>())
            as Py_ssize_t;
        shell!(MoltManaged_Type, Py_TPFLAGS_DEFAULT, object);
        MoltManaged_Type.tp_basicsize = std::mem::size_of::<PyObject>() as Py_ssize_t;
        shell!(
            PyTraceBack_Type,
            Py_TPFLAGS_DEFAULT | Py_TPFLAGS_HAVE_GC,
            object
        );
        PyTraceBack_Type.tp_basicsize = std::mem::size_of::<PyTracebackObject>() as Py_ssize_t;
        // complex — BASETYPE.
        shell!(
            PyComplex_Type,
            Py_TPFLAGS_DEFAULT | Py_TPFLAGS_BASETYPE,
            object
        );
        PyComplex_Type.tp_basicsize = std::mem::size_of::<PyComplexObject>() as Py_ssize_t;
        // str — UNICODE_SUBCLASS|BASETYPE|MATCH_SELF.
        shell!(
            PyUnicode_Type,
            Py_TPFLAGS_DEFAULT
                | Py_TPFLAGS_BASETYPE
                | Py_TPFLAGS_UNICODE_SUBCLASS
                | _Py_TPFLAGS_MATCH_SELF,
            object
        );
        PyUnicode_Type.tp_basicsize = std::mem::size_of::<PyUnicodeObject>() as Py_ssize_t;
        // bytes — BYTES_SUBCLASS|BASETYPE|MATCH_SELF; variable-length (ob_sval tail).
        shell!(
            PyBytes_Type,
            Py_TPFLAGS_DEFAULT
                | Py_TPFLAGS_BASETYPE
                | Py_TPFLAGS_BYTES_SUBCLASS
                | _Py_TPFLAGS_MATCH_SELF,
            object
        );
        PyBytes_Type.tp_basicsize = core::mem::offset_of!(PyBytesObject, ob_sval) as Py_ssize_t;
        PyBytes_Type.tp_itemsize = std::mem::size_of::<std::os::raw::c_char>() as Py_ssize_t;
        // bytearray — BASETYPE|MATCH_SELF.
        shell!(
            PyByteArray_Type,
            Py_TPFLAGS_DEFAULT | Py_TPFLAGS_BASETYPE | _Py_TPFLAGS_MATCH_SELF,
            object
        );
        PyByteArray_Type.tp_basicsize = std::mem::size_of::<PyByteArrayObject>() as Py_ssize_t;
        // list — HAVE_GC|BASETYPE|LIST_SUBCLASS|MATCH_SELF|SEQUENCE.
        shell!(
            PyList_Type,
            Py_TPFLAGS_DEFAULT
                | Py_TPFLAGS_HAVE_GC
                | Py_TPFLAGS_BASETYPE
                | Py_TPFLAGS_LIST_SUBCLASS
                | _Py_TPFLAGS_MATCH_SELF
                | Py_TPFLAGS_SEQUENCE,
            object
        );
        PyList_Type.tp_basicsize = std::mem::size_of::<PyListObject>() as Py_ssize_t;
        // tuple — HAVE_GC|BASETYPE|TUPLE_SUBCLASS|MATCH_SELF|SEQUENCE.
        shell!(
            PyTuple_Type,
            Py_TPFLAGS_DEFAULT
                | Py_TPFLAGS_HAVE_GC
                | Py_TPFLAGS_BASETYPE
                | Py_TPFLAGS_TUPLE_SUBCLASS
                | _Py_TPFLAGS_MATCH_SELF
                | Py_TPFLAGS_SEQUENCE,
            object
        );
        PyTuple_Type.tp_basicsize = core::mem::offset_of!(PyTupleObject, ob_item) as Py_ssize_t;
        PyTuple_Type.tp_itemsize = std::mem::size_of::<*mut PyObject>() as Py_ssize_t;
        // dict — HAVE_GC|BASETYPE|DICT_SUBCLASS|MATCH_SELF|MAPPING.
        shell!(
            PyDict_Type,
            Py_TPFLAGS_DEFAULT
                | Py_TPFLAGS_HAVE_GC
                | Py_TPFLAGS_BASETYPE
                | Py_TPFLAGS_DICT_SUBCLASS
                | _Py_TPFLAGS_MATCH_SELF
                | Py_TPFLAGS_MAPPING,
            object
        );
        PyDict_Type.tp_basicsize = std::mem::size_of::<PyDictObject>() as Py_ssize_t;
        shell!(
            PyFrozenDict_Type,
            Py_TPFLAGS_DEFAULT
                | Py_TPFLAGS_HAVE_GC
                | Py_TPFLAGS_BASETYPE
                | _Py_TPFLAGS_MATCH_SELF
                | Py_TPFLAGS_MAPPING,
            object
        );
        // set / frozenset — HAVE_GC|BASETYPE|MATCH_SELF.
        shell!(
            PySet_Type,
            Py_TPFLAGS_DEFAULT | Py_TPFLAGS_HAVE_GC | Py_TPFLAGS_BASETYPE | _Py_TPFLAGS_MATCH_SELF,
            object
        );
        shell!(
            PyFrozenSet_Type,
            Py_TPFLAGS_DEFAULT | Py_TPFLAGS_HAVE_GC | Py_TPFLAGS_BASETYPE | _Py_TPFLAGS_MATCH_SELF,
            object
        );
        // module — HAVE_GC|BASETYPE.
        shell!(
            PyModule_Type,
            Py_TPFLAGS_DEFAULT | Py_TPFLAGS_HAVE_GC | Py_TPFLAGS_BASETYPE,
            object
        );
        init_exception_singleton_types();

        for (object, slots) in type_static_ptrs().zip(RUNTIME_SLOTS) {
            let tp = object.cast::<PyTypeObject>();
            if let Some((new, _)) = slots.new {
                (*tp).tp_new = Some(new);
            }
            record_instance_maker(tp);
            if slots.init.is_some() {
                (*tp).tp_init = slots.init;
            }
        }

        // Process-owned builtin shells may appear in a managed class's MRO
        // before their runtime dictionaries are projected. Publish the inherited
        // object setter now, as an actual C slot. The metatype installs its own
        // override in init_type_getattro; extension-owned NULL slots stay NULL.
        for object in type_static_ptrs().chain(exc_singletons().map(|(_, pointer)| pointer)) {
            let kind = object.cast::<PyTypeObject>();
            if (*kind).tp_setattro.is_none() && (*kind).tp_setattr.is_none() {
                (*kind).tp_setattro = Some(crate::api::object::PyObject_GenericSetAttr);
            }
        }

        Py_None.ob_type = &raw mut PyNone_Type;
        // `Py_True`/`Py_False` set `ob_base.ob_type = &PyBool_Type` in their const
        // initialiser (they are value-carrying `PyLongObject`s now), so no runtime
        // ob_type patch is needed here.
        Py_NotImplementedSentinel.ob_type = &raw mut PyNotImplemented_Type;
        Py_EllipsisObject.ob_type = &raw mut PyEllipsis_Type;
        PyDateTime_TimeZone_UTC_Object.ob_base.ob_type = crate::bridge::GLOBAL_BRIDGE
            .datetime_state()
            .timezone_type();
        PyDateTime_TimeZone_UTC_Object.offset =
            crate::bridge::GLOBAL_BRIDGE.datetime_state().zero_delta();
    }
}

/// Who makes the instances of a type, by its `tp_new`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InstanceMaker {
    /// `tp_new` is null.
    Nobody,
    /// The runtime class of a static type. `tp_new` is the adapter of that type,
    /// its own or an inherited one.
    Runtime(RuntimeMaker),
    /// A constructor in C.
    Native,
}

/// The static type whose adapter is a `tp_new`, with its row in `static_types!`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RuntimeMaker {
    pub(crate) declaring: *mut PyTypeObject,
    pub(crate) subtype: NativeSubtype,
}

impl RuntimeMaker {
    pub fn declaring(self) -> *mut PyTypeObject {
        self.declaring
    }
}

/// What `tp_new` of a static type does for a C type over it. Such an instance
/// is a C struct, and the runtime class makes Molt objects.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum NativeSubtype {
    /// A zeroed struct is an empty value, and the C API works on it.
    Allocates,
    Refuses,
}

type NewSlot =
    unsafe extern "C" fn(*mut PyTypeObject, *mut PyObject, *mut PyObject) -> *mut PyObject;
type InitSlot = unsafe extern "C" fn(*mut PyObject, *mut PyObject, *mut PyObject) -> c_int;

/// The constructor slots that run the runtime class of one static type.
struct RuntimeSlots {
    new: Option<(NewSlot, NativeSubtype)>,
    init: Option<InitSlot>,
}

macro_rules! runtime_new {
    ($name:ident Runtime $subtype:ident) => {{
        unsafe extern "C" fn new(
            tp: *mut PyTypeObject,
            args: *mut PyObject,
            kwds: *mut PyObject,
        ) -> *mut PyObject {
            let maker = RuntimeMaker {
                declaring: &raw mut $name,
                subtype: NativeSubtype::$subtype,
            };
            unsafe { crate::api::typeobj::runtime_new(maker, tp, args, kwds) }
        }
        Some((new as NewSlot, NativeSubtype::$subtype))
    }};
    ($name:ident $maker:ident) => {
        None
    };
}

macro_rules! runtime_init {
    ($name:ident own_init) => {{
        unsafe extern "C" fn init(
            receiver: *mut PyObject,
            args: *mut PyObject,
            kwds: *mut PyObject,
        ) -> c_int {
            unsafe { crate::api::typeobj::runtime_init(&raw mut $name, receiver, args, kwds) }
        }
        Some(init)
    }};
    ($name:ident) => {
        None
    };
}

macro_rules! static_types {
    ($($name:ident: $maker:ident $(($subtype:ident))? $(, $init:ident)?;)*) => {
        /// Addresses of every canonical static type object for binding and diagnostics.
        /// Runtime builtin classes are explicitly bound by `register_cpython_hooks`;
        /// other genuine C objects acquire foreign custody lazily on first crossing.
        /// Bootstrap never mints synthetic handles.
        pub fn type_static_ptrs() -> impl Iterator<Item = *mut PyObject> {
            [$(&raw mut $name as *mut PyObject),*].into_iter()
        }

        /// In the order of `type_static_ptrs`.
        static RUNTIME_SLOTS: &[RuntimeSlots] = &[$(RuntimeSlots {
            new: runtime_new!($name $maker $($subtype)?),
            init: runtime_init!($name $($init)?),
        }),*];
    };
}

// The one statement of who makes the instances of each static type. CPython
// leaves `tp_new` null exactly where `Nobody` stands. `own_init` marks a type
// that does not inherit the `tp_init` of `object`.
static_types! {
    MoltManaged_Type: Nobody;
    PyBaseObject_Type: Native;
    PyBool_Type: Runtime(Refuses);
    PyByteArray_Type: Runtime(Refuses), own_init;
    PyBytes_Type: Runtime(Refuses);
    PyCFunction_Type: Nobody;
    PyCMethod_Type: Nobody;
    PyClassMethodDescr_Type: Nobody;
    PyClassMethod_Type: Runtime(Refuses), own_init;
    PyCapsule_Type: Nobody;
    PyComplex_Type: Runtime(Refuses);
    PyContextVar_Type: Runtime(Refuses);
    PyContext_Type: Runtime(Refuses);
    PyContextToken_Type: Runtime(Refuses);
    PyDateTime_DateTimeType: Runtime(Refuses);
    PyDateTime_DateType: Runtime(Refuses);
    PyDateTime_DeltaType: Runtime(Refuses);
    PyDateTime_TZInfoType: Runtime(Refuses);
    PyDateTime_TimeType: Runtime(Refuses);
    PyDictProxy_Type: Runtime(Refuses);
    PyDict_Type: Runtime(Refuses), own_init;
    PyFloat_Type: Runtime(Refuses);
    PyFrozenDict_Type: Runtime(Refuses);
    PyFrozenSet_Type: Runtime(Refuses);
    PyGetSetDescr_Type: Nobody;
    PyList_Type: Runtime(Allocates), own_init;
    PyRange_Type: Runtime(Refuses);
    PyLong_Type: Runtime(Refuses);
    PyMemberDescr_Type: Nobody;
    PyMemoryView_Type: Runtime(Refuses);
    PyMethodDescr_Type: Nobody;
    PyMethod_Type: Runtime(Refuses);
    PyModuleDef_Type: Nobody;
    PyModule_Type: Runtime(Refuses), own_init;
    PyNone_Type: Runtime(Refuses);
    PyNotImplemented_Type: Runtime(Refuses);
    PyEllipsis_Type: Runtime(Refuses);
    PySet_Type: Runtime(Refuses), own_init;
    PyStaticMethod_Type: Runtime(Refuses), own_init;
    PySlice_Type: Runtime(Refuses);
    PyTraceBack_Type: Runtime(Refuses);
    PyTuple_Type: Native;
    PyType_Type: Native;
    PyUnicode_Type: Runtime(Refuses);
    PyWrapperDescr_Type: Nobody;
    _PyMethodWrapper_Type: Nobody;
    Py_GenericAliasType: Runtime(Refuses);
}

/// Who makes the instances of `tp`, from its live `tp_new`.
///
/// # Safety
/// `tp` is a live type.
pub unsafe fn instance_maker(tp: *mut PyTypeObject) -> InstanceMaker {
    let Some(new) = (unsafe { (*tp).tp_new }) else {
        return InstanceMaker::Nobody;
    };
    let row = RUNTIME_SLOTS.iter().enumerate().find_map(|(row, slots)| {
        let (adapter, subtype) = slots.new?;
        std::ptr::fn_addr_eq(adapter, new).then_some((row, subtype))
    });
    match row {
        Some((row, subtype)) => InstanceMaker::Runtime(RuntimeMaker {
            declaring: type_static_ptrs().nth(row).expect("a static type").cast(),
            subtype,
        }),
        None => InstanceMaker::Native,
    }
}

/// Record in the type whether its `tp_new` is an adapter, for `call_maker`.
/// The record is `tp_versions_used`. CPython counts version tags there. Molt
/// does not limit the tags of a type, so the word is free.
///
/// # Safety
/// `tp` is a live type that no other thread reads yet.
pub(crate) unsafe fn record_instance_maker(tp: *mut PyTypeObject) {
    unsafe {
        (*tp).tp_versions_used = u16::from(matches!(instance_maker(tp), InstanceMaker::Runtime(_)));
    }
}

/// `instance_maker` for a class call. A type with a constructor in C pays one
/// field read. C code can write `tp_new` after `PyType_Ready`, so the slot
/// confirms a set record. An adapter written that late has a clear record. The
/// call then runs the adapter, which itself reaches the runtime class.
///
/// # Safety
/// `tp` is a live type.
pub(crate) unsafe fn call_maker(tp: *mut PyTypeObject) -> InstanceMaker {
    unsafe {
        if (*tp).tp_new.is_some() && (*tp).tp_versions_used == 0 {
            InstanceMaker::Native
        } else {
            instance_maker(tp)
        }
    }
}

/// Retire runtime-backed state without destroying canonical builtin C shells.
///
/// Include the ordinary builtin parents, every exception singleton (including
/// the internal ExceptionGroup) and the ABI's private process shells
/// (`_buffer_wrapper` and the sequence iterator): each may acquire a dict, MRO,
/// bases tuple, or cache after process bootstrap. No extension-owned type,
/// capsule registry, foreign bridge entry, or process-owned hook is retired.
///
/// # Safety
/// Call under exclusive teardown custody while the retiring runtime and its
/// bridge bindings are still alive, before builtin class cycle breaking. No
/// concurrent caller may read or populate these fields. A subsequent runtime
/// must publish fresh static bindings, call
/// `prepare_builtin_static_type_runtime_state`, then call
/// `ready_exception_singleton_types`; this also rebuilds ordinary builtin shells
/// with retired roots. Readiness admission stays closed between those runtimes.
pub unsafe fn retire_static_type_runtime_state(additional: &[(*mut PyTypeObject, bool)]) {
    let types: Vec<_> = builtin_static_type_runtime_cohort()
        .map(|entry| (entry.type_ptr, entry.bootstrap_ready))
        .chain(additional.iter().copied())
        .collect();
    unsafe { crate::api::typeobj::retire_static_type_runtime_roots(&types) };
}

/// One process-shell inventory with distinct lifecycle and declaration policy.
/// `bootstrap_ready` retains the existing readiness rule for rootless shells; it does not mean
/// the shell is bound to a managed builtin class or uses CP static-builtin slots.
#[derive(Clone, Copy, Eq, PartialEq)]
pub enum StaticTypeNamespace {
    NativeDeclarations,
    StaticBuiltin,
    SchemaHeapBuiltin,
}

pub struct StaticTypeRuntimeEntry {
    pub type_ptr: *mut PyTypeObject,
    bootstrap_ready: bool,
    pub namespace: StaticTypeNamespace,
}

/// Allocation-free projection of the canonical process-static shell cohort.
/// The CP object.c static_types cohort includes the private buffer wrapper and
/// sequence iterator. Datetime extension types and Molt's internal carrier use
/// ordinary static-extension declarations, despite sharing runtime retirement.
pub fn builtin_static_type_runtime_cohort() -> impl Iterator<Item = StaticTypeRuntimeEntry> {
    type_static_ptrs()
        .map(|object| {
            let native_declarations = [
                (&raw mut MoltManaged_Type).cast::<PyObject>(),
                (&raw mut PyDateTime_DateTimeType).cast::<PyObject>(),
                (&raw mut PyDateTime_DateType).cast::<PyObject>(),
                (&raw mut PyDateTime_DeltaType).cast::<PyObject>(),
                (&raw mut PyDateTime_TZInfoType).cast::<PyObject>(),
                (&raw mut PyDateTime_TimeType).cast::<PyObject>(),
            ]
            .contains(&object);
            StaticTypeRuntimeEntry {
                type_ptr: object.cast(),
                bootstrap_ready: true,
                namespace: if native_declarations {
                    StaticTypeNamespace::NativeDeclarations
                } else {
                    StaticTypeNamespace::StaticBuiltin
                },
            }
        })
        .chain(exc_singletons().map(|(kind, object)| {
            let spec = kind.spec();
            StaticTypeRuntimeEntry {
                type_ptr: object.cast(),
                bootstrap_ready: false,
                namespace: if spec.is_heap_type() {
                    StaticTypeNamespace::SchemaHeapBuiltin
                } else {
                    StaticTypeNamespace::StaticBuiltin
                },
            }
        }))
        .chain(
            crate::api::typeobj::private_process_type_shells()
                .into_iter()
                .map(|type_ptr| StaticTypeRuntimeEntry {
                    type_ptr,
                    bootstrap_ready: false,
                    namespace: StaticTypeNamespace::StaticBuiltin,
                }),
        )
}

/// Open builtin type readiness for a new runtime, after its bindings are live.
///
/// # Safety
/// This is a bootstrap-only admission boundary, not a teardown callback API.
/// The previous runtime must have finished all root retirement and callbacks.
/// Call before `ready_exception_singleton_types`; failed bootstrap must close
/// the cohort again with `retire_static_type_runtime_state` while its
/// runtime and bindings are still available.
pub unsafe fn prepare_builtin_static_type_runtime_state() {
    let types: Vec<_> = builtin_static_type_runtime_cohort()
        .map(|entry| (entry.type_ptr, entry.bootstrap_ready))
        .collect();
    crate::api::typeobj::reopen_static_type_runtime_roots(&types);
    crate::api::typeobj::reset_type_watchers_for_runtime();
}

// ─── Exception singletons ──────────────────────────────────────────────────
//
// Extensions receive these as opaque `*mut PyObject` passed to PyErr_SetString.
// The exact type/content doesn't matter — they're identity-compared by the bridge.
// We create one sentinel PyObject per exception class.

// One exported type object per CPython 3.12 PyExc data symbol. Layout and
// inheritance come exclusively from molt-obj-model's shared schema; this list
// owns symbol storage only. Compatibility aliases canonicalize to OSError and
// never allocate a second object.
//
// CPython intentionally does not export PyExc_ExceptionGroup: that class is
// per-interpreter and published through builtins.  Molt still needs one exact
// in-process identity for constructor selection, but it must not become a
// C-ABI data symbol or leak into Python.h/stable-ABI manifests.
pub(crate) static mut PYEXC_EXCEPTION_GROUP_INTERNAL: PyHeapTypeObject =
    unsafe { std::mem::zeroed() };

/// Exact process storage declaration; never infer extent from public flags.
pub(crate) fn process_heap_type_storage(tp: *mut PyTypeObject) -> Option<*mut PyHeapTypeObject> {
    let heap = &raw mut PYEXC_EXCEPTION_GROUP_INTERNAL;
    std::ptr::eq(tp, heap.cast()).then_some(heap)
}

unsafe fn init_exception_singleton_type(
    ty: *mut PyTypeObject,
    tp_name: *const c_char,
    kind: BuiltinExc,
) {
    let spec = kind.spec();
    let root = spec.layout_root();
    let layout = spec.layout();
    unsafe {
        (*ty).ob_base.ob_base.refcount = CObjectRefcount::static_immortal();
        (*ty).ob_base.ob_base.ob_type = &raw mut PyType_Type;
        (*ty).tp_name = tp_name;
        (*ty).tp_basicsize = exception_layout_basicsize(layout);
        (*ty).tp_flags = Py_TPFLAGS_DEFAULT
            | Py_TPFLAGS_HAVE_GC
            | Py_TPFLAGS_BASETYPE
            | Py_TPFLAGS_IMMUTABLETYPE
            | Py_TPFLAGS_BASE_EXC_SUBCLASS;
        (*ty).tp_base = match spec.bases() {
            ExceptionBaseSpec::Root => &raw mut PyBaseObject_Type,
            ExceptionBaseSpec::One(parent) | ExceptionBaseSpec::Two(parent, _) => {
                exc_singleton_for_kind(parent)
                    .expect("parent exception singleton must exist")
                    .cast::<PyTypeObject>()
            }
        };
        (*ty).tp_init = Some(crate::api::errors::molt_native_exception_init);
        (*ty).tp_new = Some(crate::api::errors::molt_native_exception_new);
        (*ty).tp_dealloc = Some(crate::api::errors::molt_native_exception_dealloc);
        (*ty).tp_traverse = Some(crate::api::errors::molt_native_exception_traverse);
        (*ty).tp_clear = Some(crate::api::errors::molt_native_exception_clear);
        (*ty).tp_alloc = Some(crate::api::typeobj::PyType_GenericAlloc);
        (*ty).tp_free = Some(crate::api::memory::PyObject_GC_Del);
        (*ty).tp_getattro = Some(crate::api::object::PyObject_GenericGetAttr);
        (*ty).tp_setattro = Some(crate::api::object::PyObject_GenericSetAttr);
        (*ty).tp_dictoffset = core::mem::offset_of!(PyBaseExceptionObject, dict) as Py_ssize_t;
        (*ty).tp_members = crate::api::errors::native_exception_members_for_builtin(kind, root);
        (*ty).tp_getset = crate::api::errors::native_exception_getset_for_builtin(kind, root);
        // Normalization can construct an error while PyType_Ready is itself
        // failing. Its immutable inherited rendering slots must work without
        // allocating a namespace or recursively trying type readiness.
        let (string, repr) = spec.effective_render_slots();
        (*ty).tp_str = Some(crate::api::errors::exception_str_slot(string));
        (*ty).tp_repr = Some(crate::api::errors::exception_repr_slot(repr));
    }
}

macro_rules! exc_singletons {
    ($($kind:ident => $name:ident),* $(,)?) => {
        $(
            #[unsafe(no_mangle)]
            pub static mut $name: PyTypeObject = unsafe { std::mem::zeroed() };
        )*

        /// Identify a process-owned C shell by address without dereferencing it.
        pub fn exc_singleton_kind(ptr: *const PyObject) -> Option<BuiltinExc> {
            if std::ptr::eq(ptr, (&raw const PYEXC_EXCEPTION_GROUP_INTERNAL).cast()) {
                return Some(BuiltinExc::ExceptionGroup);
            }
            $(
                if std::ptr::eq(ptr, (&raw const $name).cast()) {
                    return Some(BuiltinExc::$kind);
                }
            )*
            None
        }

        /// C symbol spelling for diagnostics.
        pub fn exc_singleton_name(ptr: *const PyObject) -> Option<&'static str> {
            match exc_singleton_kind(ptr)? {
                BuiltinExc::ExceptionGroup => Some("PyExc_ExceptionGroup"),
                $(BuiltinExc::$kind => Some(stringify!($name)),)*
                _ => unreachable!("identified exception must have a C shell"),
            }
        }

        /// Resolve physical layout from the shell's exact identity.
        pub fn exc_singleton_layout_root(
            ptr: *const PyObject,
        ) -> Option<molt_lang_obj_model::ExceptionLayoutRoot> {
            Some(exc_singleton_kind(ptr)?.spec().layout_root())
        }

        /// The C shell for this builtin, where the ABI exposes one.
        pub fn exc_singleton_for_kind(kind: BuiltinExc) -> Option<*mut PyObject> {
            match kind {
                BuiltinExc::ExceptionGroup => {
                    Some((&raw mut PYEXC_EXCEPTION_GROUP_INTERNAL).cast())
                }
                $(BuiltinExc::$kind => Some((&raw mut $name).cast()),)*
                _ => None,
            }
        }

        /// Primary builtin base used by bootstrap subtype checks.
        pub fn exc_singleton_parent(ptr: *const PyObject) -> Option<*mut PyObject> {
            let parent = match exc_singleton_kind(ptr)?.spec().bases() {
                ExceptionBaseSpec::Root => return None,
                ExceptionBaseSpec::One(parent) | ExceptionBaseSpec::Two(parent, _) => parent,
            };
            exc_singleton_for_kind(parent)
        }

        /// Secondary base when the exception schema declares multiple inheritance.
        pub fn exc_singleton_secondary_parent(ptr: *const PyObject) -> Option<*mut PyObject> {
            let ExceptionBaseSpec::Two(_, parent) = exc_singleton_kind(ptr)?.spec().bases() else {
                return None;
            };
            exc_singleton_for_kind(parent)
        }

        /// Typed process-owned shells in declaration order, including the private
        /// ExceptionGroup shell at the end.
        pub fn exc_singletons() -> impl Iterator<Item = (BuiltinExc, *mut PyObject)> {
            [
                $((BuiltinExc::$kind, (&raw mut $name).cast()),)*
                (BuiltinExc::ExceptionGroup, (&raw mut PYEXC_EXCEPTION_GROUP_INTERNAL).cast()),
            ].into_iter()
        }

        pub unsafe fn init_exception_singleton_types() {
            $(
                let ty = &raw mut $name;
                unsafe {
                    init_exception_singleton_type(
                        ty,
                        concat!(stringify!($name), "\0").as_ptr().add(6).cast(),
                        BuiltinExc::$kind,
                    );
                }
            )*
            unsafe {
                init_exception_singleton_type(
                    (&raw mut PYEXC_EXCEPTION_GROUP_INTERNAL).cast::<PyTypeObject>(),
                    c"ExceptionGroup".as_ptr(),
                    BuiltinExc::ExceptionGroup,
                );
                // CPython creates ExceptionGroup through PyErr_NewException:
                // a mutable heap class, unlike the exported static exceptions.
                let ty = (&raw mut PYEXC_EXCEPTION_GROUP_INTERNAL).cast::<PyTypeObject>();
                (*ty).tp_flags = ((*ty).tp_flags & !Py_TPFLAGS_IMMUTABLETYPE) | Py_TPFLAGS_HEAPTYPE;
            }
        }

        /// Materialize exception descriptors and publish READY only after the
        /// runtime hook table is live. PyType_Ready allocates tp_dict through
        /// the runtime-owned dict authority, so doing this during bootstrap
        /// would recurse through fail-closed stubs.
        /// After runtime retirement, first call
        /// `prepare_builtin_static_type_runtime_state` under new-runtime custody.
        pub unsafe fn ready_exception_singleton_types() -> c_int {
            // Bootstrap-only READY is process-owned, but a builtin parent can
            // later acquire runtime-backed roots. Retirement clears READY only
            // for those ordinary shells; rebuild them under the new bindings
            // before publishing the exception hierarchy's descriptors/MROs.
            for object in type_static_ptrs() {
                let ty = object.cast::<PyTypeObject>();
                // The process bootstrap's READY marker initializes physical
                // slots only. The canonical readiness transaction also checks
                // dictionaries/bases/MRO; a flag alone cannot prove exposure.
                if unsafe { crate::api::typeobj::PyType_Ready(ty) } < 0 {
                    return -1;
                }
            }
            // Descriptor materialization and MRO publication belong to the
            // same readiness transaction as the type shells above.  Setting
            // READY by hand silently skipped tp_members/tp_getset and left the
            // public BaseException/typed-field ABI absent from tp_dict.
            $(
                if unsafe { crate::api::typeobj::PyType_Ready(&raw mut $name) } < 0 {
                    return -1;
                }
            )*
            if unsafe {
                crate::api::typeobj::PyType_Ready((&raw mut PYEXC_EXCEPTION_GROUP_INTERNAL).cast())
            } < 0
            {
                return -1;
            }
            0
        }
    };
}

exc_singletons!(
    BaseException => PyExc_BaseException,
    Exception => PyExc_Exception,
    BaseExceptionGroup => PyExc_BaseExceptionGroup,
    StopAsyncIteration => PyExc_StopAsyncIteration,
    StopIteration => PyExc_StopIteration,
    GeneratorExit => PyExc_GeneratorExit,
    ArithmeticError => PyExc_ArithmeticError,
    LookupError => PyExc_LookupError,
    AssertionError => PyExc_AssertionError,
    AttributeError => PyExc_AttributeError,
    BufferError => PyExc_BufferError,
    EOFError => PyExc_EOFError,
    FloatingPointError => PyExc_FloatingPointError,
    OSError => PyExc_OSError,
    ImportError => PyExc_ImportError,
    ModuleNotFoundError => PyExc_ModuleNotFoundError,
    IndexError => PyExc_IndexError,
    KeyError => PyExc_KeyError,
    KeyboardInterrupt => PyExc_KeyboardInterrupt,
    MemoryError => PyExc_MemoryError,
    NameError => PyExc_NameError,
    OverflowError => PyExc_OverflowError,
    RuntimeError => PyExc_RuntimeError,
    RecursionError => PyExc_RecursionError,
    NotImplementedError => PyExc_NotImplementedError,
    SyntaxError => PyExc_SyntaxError,
    IndentationError => PyExc_IndentationError,
    TabError => PyExc_TabError,
    ReferenceError => PyExc_ReferenceError,
    SystemError => PyExc_SystemError,
    SystemExit => PyExc_SystemExit,
    TypeError => PyExc_TypeError,
    UnboundLocalError => PyExc_UnboundLocalError,
    ValueError => PyExc_ValueError,
    UnicodeError => PyExc_UnicodeError,
    UnicodeEncodeError => PyExc_UnicodeEncodeError,
    UnicodeDecodeError => PyExc_UnicodeDecodeError,
    UnicodeTranslateError => PyExc_UnicodeTranslateError,
    ZeroDivisionError => PyExc_ZeroDivisionError,
    BlockingIOError => PyExc_BlockingIOError,
    ChildProcessError => PyExc_ChildProcessError,
    ConnectionError => PyExc_ConnectionError,
    BrokenPipeError => PyExc_BrokenPipeError,
    ConnectionAbortedError => PyExc_ConnectionAbortedError,
    ConnectionRefusedError => PyExc_ConnectionRefusedError,
    ConnectionResetError => PyExc_ConnectionResetError,
    FileExistsError => PyExc_FileExistsError,
    FileNotFoundError => PyExc_FileNotFoundError,
    InterruptedError => PyExc_InterruptedError,
    IsADirectoryError => PyExc_IsADirectoryError,
    NotADirectoryError => PyExc_NotADirectoryError,
    PermissionError => PyExc_PermissionError,
    ProcessLookupError => PyExc_ProcessLookupError,
    TimeoutError => PyExc_TimeoutError,
    Warning => PyExc_Warning,
    UserWarning => PyExc_UserWarning,
    DeprecationWarning => PyExc_DeprecationWarning,
    PendingDeprecationWarning => PyExc_PendingDeprecationWarning,
    SyntaxWarning => PyExc_SyntaxWarning,
    RuntimeWarning => PyExc_RuntimeWarning,
    FutureWarning => PyExc_FutureWarning,
    ImportWarning => PyExc_ImportWarning,
    UnicodeWarning => PyExc_UnicodeWarning,
    BytesWarning => PyExc_BytesWarning,
    EncodingWarning => PyExc_EncodingWarning,
    ResourceWarning => PyExc_ResourceWarning,
);

#[cfg(test)]
mod exc_hierarchy_tests {
    use super::*;

    /// Table-drift gate for the hand-synced parent edges: every chain must
    /// terminate at BaseException, and the documented 3.12 subclass chains
    /// hold (https://docs.python.org/3.12/library/exceptions.html).
    #[test]
    fn exception_hierarchy_matches_python_3_12() {
        fn chain(mut ptr: *mut PyObject) -> Vec<&'static str> {
            let mut names = vec![exc_singleton_name(ptr).unwrap()];
            while let Some(parent) = exc_singleton_parent(ptr) {
                names.push(exc_singleton_name(parent).unwrap());
                ptr = parent;
            }
            names
        }
        // Spot-pin the load-bearing chains.
        assert_eq!(
            chain((&raw mut PyExc_IndexError).cast::<crate::abi_types::PyObject>()),
            [
                "PyExc_IndexError",
                "PyExc_LookupError",
                "PyExc_Exception",
                "PyExc_BaseException"
            ]
        );
        assert_eq!(
            chain((&raw mut PyExc_OverflowError).cast::<crate::abi_types::PyObject>()),
            [
                "PyExc_OverflowError",
                "PyExc_ArithmeticError",
                "PyExc_Exception",
                "PyExc_BaseException"
            ]
        );
        assert_eq!(
            chain((&raw mut PyExc_UnicodeDecodeError).cast::<crate::abi_types::PyObject>()),
            [
                "PyExc_UnicodeDecodeError",
                "PyExc_UnicodeError",
                "PyExc_ValueError",
                "PyExc_Exception",
                "PyExc_BaseException"
            ]
        );
        assert_eq!(
            chain((&raw mut PyExc_BrokenPipeError).cast::<crate::abi_types::PyObject>()),
            [
                "PyExc_BrokenPipeError",
                "PyExc_ConnectionError",
                "PyExc_OSError",
                "PyExc_Exception",
                "PyExc_BaseException"
            ]
        );
        assert_eq!(
            chain((&raw mut PyExc_ModuleNotFoundError).cast::<crate::abi_types::PyObject>()),
            [
                "PyExc_ModuleNotFoundError",
                "PyExc_ImportError",
                "PyExc_Exception",
                "PyExc_BaseException"
            ]
        );
        // EVERY singleton chain terminates at BaseException with no cycle
        // (bounded walk) — a wrong edge cannot hide.
        for (_, ptr) in exc_singletons() {
            let names = chain(ptr);
            assert!(names.len() <= 8, "suspicious chain length for {names:?}");
            assert_eq!(*names.last().unwrap(), "PyExc_BaseException");
        }
    }

    #[test]
    fn all_exported_exception_types_use_shared_layout_and_true_aliases() {
        let _thread_state = crate::api::object::AbiTestThreadStateTransaction::new();
        crate::bridge::molt_cpython_abi_init();
        for (shell_kind, ptr) in exc_singletons() {
            let c_name = exc_singleton_name(ptr).expect("exported exception name");
            let builtin_name = c_name.strip_prefix("PyExc_").unwrap();
            assert_eq!(BuiltinExc::from_name(builtin_name), Some(shell_kind));
            assert_eq!(exc_singleton_for_kind(shell_kind), Some(ptr));
            let kind = molt_lang_obj_model::builtin_exception_spec(builtin_name)
                .expect("exported exception schema row")
                .layout();
            let ty = ptr.cast::<PyTypeObject>();
            assert_eq!(
                unsafe { (*ty).tp_basicsize },
                exception_layout_basicsize(kind),
                "{builtin_name} physical size"
            );
        }
        let os_error = (&raw mut PyExc_OSError).cast::<PyObject>();
        for alias in ["OSError", "EnvironmentError", "IOError", "WindowsError"] {
            let kind = molt_lang_obj_model::builtin_exception_spec(alias)
                .unwrap()
                .kind();
            assert_eq!(exc_singleton_for_kind(kind), Some(os_error));
        }
    }

    #[test]
    fn exception_layout_uses_static_base_identity_not_spoofable_tp_name() {
        let _thread_state = crate::api::object::AbiTestThreadStateTransaction::new();
        crate::bridge::molt_cpython_abi_init();
        let mut spoofed: PyTypeObject = unsafe { std::mem::zeroed() };
        spoofed.tp_name = c"OSError".as_ptr();
        spoofed.tp_base = &raw mut PyExc_Exception;
        assert_eq!(
            unsafe { exception_layout_root_for_type(&raw mut spoofed) },
            Some(molt_lang_obj_model::ExceptionLayoutRoot::Base),
            "a foreign type name must never choose OSError storage"
        );

        spoofed.tp_name = c"anything".as_ptr();
        spoofed.tp_base = &raw mut PyExc_UnicodeDecodeError;
        assert_eq!(
            unsafe { exception_layout_root_for_type(&raw mut spoofed) },
            Some(molt_lang_obj_model::ExceptionLayoutRoot::UnicodeDecodeError),
            "an honest subtype inherits its exact concrete Unicode root"
        );
    }

    #[test]
    fn exception_group_secondary_base_comes_from_shared_hierarchy_schema() {
        let _thread_state = crate::api::object::AbiTestThreadStateTransaction::new();
        crate::bridge::molt_cpython_abi_init();
        assert_eq!(
            exc_singleton_secondary_parent(
                (&raw const PYEXC_EXCEPTION_GROUP_INTERNAL).cast::<PyObject>()
            ),
            Some((&raw mut PyExc_Exception).cast::<PyObject>())
        );
        assert_eq!(
            exc_singleton_secondary_parent(
                (&raw const PyExc_BaseExceptionGroup).cast::<PyObject>()
            ),
            None
        );
    }

    #[test]
    fn typed_exception_structs_match_cpython_315_field_order() {
        use std::mem::{offset_of, size_of};

        let base = size_of::<PyBaseExceptionObject>();
        let pointer = size_of::<*mut PyObject>();
        assert_eq!(offset_of!(PyBaseExceptionGroupObject, msg), base);
        assert_eq!(offset_of!(PyBaseExceptionGroupObject, excs), base + pointer);
        assert_eq!(
            offset_of!(PyBaseExceptionGroupObject, excs_str),
            base + 2 * pointer
        );
        assert_eq!(size_of::<PyBaseExceptionGroupObject>(), base + 3 * pointer);

        assert_eq!(offset_of!(PySyntaxErrorObject, msg), base);
        assert_eq!(
            offset_of!(PySyntaxErrorObject, end_lineno),
            base + 4 * pointer
        );
        assert_eq!(offset_of!(PySyntaxErrorObject, text), base + 6 * pointer);
        assert_eq!(
            offset_of!(PySyntaxErrorObject, metadata),
            base + 8 * pointer
        );
        assert_eq!(size_of::<PySyntaxErrorObject>(), base + 9 * pointer);

        assert_eq!(offset_of!(PyImportErrorObject, msg), base);
        assert_eq!(
            offset_of!(PyImportErrorObject, name_from),
            base + 3 * pointer
        );
        assert_eq!(size_of::<PyImportErrorObject>(), base + 4 * pointer);

        assert_eq!(offset_of!(PyUnicodeErrorObject, encoding), base);
        assert_eq!(offset_of!(PyUnicodeErrorObject, start), base + 2 * pointer);
        assert_eq!(offset_of!(PyUnicodeErrorObject, end), base + 3 * pointer);
        assert_eq!(offset_of!(PyUnicodeErrorObject, reason), base + 4 * pointer);

        assert_eq!(offset_of!(PySystemExitObject, code), base);
        assert_eq!(offset_of!(PyStopIterationObject, value), base);
        assert_eq!(offset_of!(PyNameErrorObject, name), base);
        assert_eq!(offset_of!(PyAttributeErrorObject, obj), base);
        assert_eq!(offset_of!(PyAttributeErrorObject, name), base + pointer);

        assert_eq!(offset_of!(PyOSErrorObject, myerrno), base);
        assert_eq!(offset_of!(PyOSErrorObject, filename2), base + 3 * pointer);
        #[cfg(windows)]
        {
            assert_eq!(offset_of!(PyOSErrorObject, winerror), base + 4 * pointer);
            assert_eq!(offset_of!(PyOSErrorObject, written), base + 5 * pointer);
        }
        #[cfg(not(windows))]
        assert_eq!(offset_of!(PyOSErrorObject, written), base + 4 * pointer);
    }

    #[test]
    fn typed_object_slot_projection_excludes_scalars() {
        let mut object: PyUnicodeErrorObject = unsafe { std::mem::zeroed() };
        let base = (&raw mut object).cast::<PyBaseExceptionObject>();
        for field in [
            molt_lang_obj_model::ExceptionTypedField::UnicodeEncoding,
            molt_lang_obj_model::ExceptionTypedField::UnicodeObject,
            molt_lang_obj_model::ExceptionTypedField::UnicodeReason,
        ] {
            assert!(
                unsafe {
                    exception_typed_object_slot(
                        base,
                        molt_lang_obj_model::ExceptionLayoutKind::Unicode,
                        field,
                    )
                }
                .is_some()
            );
        }
        for field in [
            molt_lang_obj_model::ExceptionTypedField::UnicodeStart,
            molt_lang_obj_model::ExceptionTypedField::UnicodeEnd,
        ] {
            assert!(
                unsafe {
                    exception_typed_object_slot(
                        base,
                        molt_lang_obj_model::ExceptionLayoutKind::Unicode,
                        field,
                    )
                }
                .is_none()
            );
        }
    }
}

/// Best-effort human description of a `*mut PyObject` that failed bridge
/// resolution (`pyobj_to_handle` returned `None`), for the C-API silent-failure
/// diagnostic. Reads only the object header (`ob_type` → `tp_name`) plus an
/// identity check against the exception singletons, so it is safe for any
/// non-null pointer a C extension may hand us.
///
/// # Safety
/// `ptr` must be null or point to a readable `PyObject` header.
pub unsafe fn describe_unresolved_pyobject(ptr: *const PyObject) -> String {
    if ptr.is_null() {
        return "NULL".to_string();
    }
    if let Some(name) = exc_singleton_name(ptr) {
        return format!("exception-singleton {name}");
    }
    let ob_type = unsafe { (*ptr).ob_type };
    if ob_type.is_null() {
        // A non-null pointer to a bare `PyObject { ob_refcnt, ob_type: NULL }`
        // that is neither None/True/False nor one of the runtime's exception
        // singletons. In a split-runtime build this is the signature of a
        // *duplicated* cpython-abi data sentinel: the C extension linked its own
        // uninitialized copy of `Py_None`/`Py_True`/`Py_False`/`PyExc_*` at a
        // different address than the runtime's, so pointer-identity resolution
        // misses it. Emit the pointer plus the runtime's canonical sentinel
        // addresses so the split-runtime data-symbol duplication is diagnosable
        // directly from the failure record.
        let addr = ptr as usize;
        let none = &raw const Py_None as usize;
        let t = &raw const Py_True as usize;
        let f = &raw const Py_False as usize;
        return format!(
            "bare-sentinel(ob_type=NULL, addr={addr:#x}; runtime Py_None={none:#x} Py_True={t:#x} Py_False={f:#x})"
        );
    }
    let tp_name = unsafe { (*ob_type).tp_name };
    let type_name = if tp_name.is_null() {
        "<unnamed>".to_string()
    } else {
        unsafe { std::ffi::CStr::from_ptr(tp_name) }
            .to_string_lossy()
            .into_owned()
    };
    if std::ptr::eq(ob_type as *const PyTypeObject, &raw const PyType_Type) {
        format!("type-object '{type_name}'")
    } else {
        format!("instance-of '{type_name}'")
    }
}

include!("buffer_layout_generated.rs");

unsafe impl Send for PyMemoryViewObject {}
unsafe impl Sync for PyMemoryViewObject {}

/// NoneType type object (for type(None) checks).
#[allow(non_upper_case_globals)]
#[unsafe(no_mangle)]
pub static mut PyNone_Type: PyTypeObject = unsafe { std::mem::zeroed() };

/// NotImplemented type object.
#[allow(non_upper_case_globals)]
#[unsafe(no_mangle)]
pub static mut PyNotImplemented_Type: PyTypeObject = unsafe { std::mem::zeroed() };

/// Type of the unique Ellipsis value (public stable-ABI data symbol).
#[allow(non_upper_case_globals)]
#[unsafe(no_mangle)]
pub static mut PyEllipsis_Type: PyTypeObject = unsafe { std::mem::zeroed() };

/// Type type object.
#[allow(non_upper_case_globals)]
#[unsafe(no_mangle)]
pub static mut PyType_Type: PyTypeObject = unsafe { std::mem::zeroed() };

/// Base object type.
#[allow(non_upper_case_globals)]
#[unsafe(no_mangle)]
pub static mut PyBaseObject_Type: PyTypeObject = unsafe { std::mem::zeroed() };

/// FrozenSet type.
#[allow(non_upper_case_globals)]
#[unsafe(no_mangle)]
pub static mut PyFrozenSet_Type: PyTypeObject = unsafe { std::mem::zeroed() };

#[cfg(test)]
mod unresolved_pyobject_tests {
    use super::*;

    #[test]
    fn exc_singleton_name_identifies_exception_globals_by_address() {
        // A real exception-singleton pointer resolves to its C name; an
        // unrelated pointer does not. Address-identity only, so this is the
        // authority the silent-failure diagnostic relies on.
        assert_eq!(
            exc_singleton_name((&raw const PyExc_Exception).cast::<PyObject>()),
            Some("PyExc_Exception")
        );
        assert_eq!(
            exc_singleton_name((&raw const PyExc_ValueError).cast::<PyObject>()),
            Some("PyExc_ValueError")
        );
        let mut unrelated = PyObject::new(1, std::ptr::null_mut());
        assert_eq!(
            exc_singleton_name(&raw mut unrelated as *const PyObject),
            None
        );
    }

    #[test]
    fn describe_unresolved_pyobject_classifies_common_shapes() {
        // NULL.
        assert_eq!(
            unsafe { describe_unresolved_pyobject(std::ptr::null()) },
            "NULL"
        );
        // A runtime exception singleton is named directly.
        assert_eq!(
            unsafe {
                describe_unresolved_pyobject((&raw const PyExc_Exception).cast::<PyObject>())
            },
            "exception-singleton PyExc_Exception"
        );
        // A bare sentinel (ob_type == NULL) that is not an exception singleton —
        // the split-runtime duplicated-data-symbol signature. The message names
        // the runtime's canonical sentinel addresses for comparison.
        let mut bare = PyObject::static_immortal(std::ptr::null_mut());
        let desc = unsafe { describe_unresolved_pyobject(&raw mut bare) };
        assert!(
            desc.starts_with("bare-sentinel(ob_type=NULL"),
            "unexpected description: {desc}"
        );
        assert!(
            desc.contains("runtime Py_None="),
            "missing runtime addrs: {desc}"
        );
        // A type object (ob_type == &PyType_Type) is reported as a type-object.
        let mut named_type: PyTypeObject = unsafe { std::mem::zeroed() };
        named_type.tp_name = c"widget".as_ptr();
        let mut type_instance = PyObject::new(1, &raw mut named_type);
        // Point PyType_Type's identity check: mark the object's type as
        // PyType_Type so the classifier reports a type-object.
        unsafe {
            type_instance.ob_type = &raw mut PyType_Type;
            PyType_Type.tp_name = c"type".as_ptr();
        }
        let desc = unsafe { describe_unresolved_pyobject(&raw mut type_instance) };
        assert!(desc.starts_with("type-object "), "unexpected: {desc}");
    }

    #[test]
    fn type_static_ptrs_are_distinct_and_nonnull() {
        // Canonical builtin shells, including the internal managed carrier
        // and all three Context-family types. Guards
        // against an accidental drop/duplicate when the type static list changes.
        let ptrs: Vec<_> = type_static_ptrs().collect();
        for required in [
            &raw mut PyContextVar_Type,
            &raw mut PyContext_Type,
            &raw mut PyContextToken_Type,
        ] {
            assert!(ptrs.contains(&required.cast::<PyObject>()));
        }
        for p in &ptrs {
            assert!(!p.is_null());
        }
        let cohort: Vec<_> = builtin_static_type_runtime_cohort().collect();
        for required in [&raw mut PyUnicode_Type, &raw mut PyExc_ImportError]
            .into_iter()
            .chain(crate::api::typeobj::private_process_type_shells())
        {
            assert!(cohort.iter().any(|entry| entry.type_ptr == required
                && entry.namespace == StaticTypeNamespace::StaticBuiltin));
        }
        for extension in [&raw mut MoltManaged_Type, &raw mut PyDateTime_DateType] {
            assert!(cohort.iter().any(|entry| entry.type_ptr == extension
                && entry.namespace == StaticTypeNamespace::NativeDeclarations));
        }
        let group = exc_singleton_for_kind(BuiltinExc::ExceptionGroup)
            .unwrap()
            .cast();
        assert!(cohort.iter().any(|entry| entry.type_ptr == group
            && entry.namespace == StaticTypeNamespace::SchemaHeapBuiltin));
        let mut cohort_addresses: Vec<_> =
            cohort.iter().map(|entry| entry.type_ptr as usize).collect();
        cohort_addresses.sort_unstable();
        cohort_addresses.dedup();
        assert_eq!(cohort_addresses.len(), cohort.len());
        let mut addrs: Vec<usize> = ptrs.iter().map(|p| *p as usize).collect();
        addrs.sort_unstable();
        addrs.dedup();
        assert_eq!(
            addrs.len(),
            ptrs.len(),
            "duplicate type static in type_static_ptrs()"
        );
    }
}

#[cfg(test)]
mod immortal_authority_tests {
    //! CPython count encoding and lifetime behavior of static native storage.
    use super::*;

    /// CPython 3.15 Include/refcount.h uses different count thresholds on
    /// GIL LP64/LLP64 and ILP32, and distinct flags for static objects.
    #[test]
    fn immortal_refcnt_matches_cpython_for_this_width() {
        #[cfg(target_pointer_width = "64")]
        let (initial, minimum, static_initial) = (3 << 30, 1 << 31, 3 << 30);
        #[cfg(target_pointer_width = "32")]
        let (initial, minimum, static_initial) = (5 << 28, 1 << 30, 7 << 28);
        assert_eq!(IMMORTAL_REFCNT, initial);
        assert_eq!(CObjectRefcount::static_immortal().get(), static_initial);
        assert!(is_immortal_refcnt(minimum));
        assert!(!is_immortal_refcnt(minimum - 1));
        assert!(
            is_immortal_refcnt(IMMORTAL_REFCNT),
            "the immortal value must read immortal"
        );
        // A fresh/mortal refcount is NOT immortal — this is exactly what the old
        // `ob_refcnt: 1` exception singletons had, so the pre-fix state fails the
        // single-encoding gate below by construction.
        assert!(
            !is_immortal_refcnt(1),
            "refcount 1 (the old exc encoding) is mortal"
        );
        assert!(
            !is_immortal_refcnt(0),
            "refcount 0 (zeroed type static) is mortal"
        );
        assert!(!is_immortal_refcnt(4096), "an ordinary refcount is mortal");
    }

    /// Single-authority behavioural gate: after init, EVERY static singleton the
    /// runtime owns carries exactly `IMMORTAL_REFCNT` — no `1`, `0`, or `1<<30`
    /// survivor. A regression that re-introduces a second encoding on any of
    /// these trips here.
    #[test]
    fn all_static_singletons_share_the_one_immortal_encoding() {
        let _thread_state = crate::api::object::AbiTestThreadStateTransaction::new();
        crate::bridge::molt_cpython_abi_init();
        let mut singletons: Vec<*mut PyObject> = vec![
            &raw mut Py_None,
            (&raw mut Py_True).cast::<PyObject>(),
            (&raw mut Py_False).cast::<PyObject>(),
            &raw mut Py_NotImplementedSentinel,
            &raw mut Py_EllipsisObject,
            (&raw mut PyDateTime_TimeZone_UTC_Object).cast(),
        ];
        singletons.extend(exc_singletons().map(|(_, pointer)| pointer));
        singletons.extend(type_static_ptrs());
        for p in singletons {
            let rc = unsafe { (*p).refcount.get() };
            assert_eq!(
                rc,
                CObjectRefcount::static_immortal().get(),
                "singleton @ {p:p} uses a non-authority refcnt encoding: {rc:#x}"
            );
            assert!(
                is_immortal_refcnt(rc),
                "singleton @ {p:p} not detected immortal"
            );
        }
    }

    /// Mask-proof: `PyType_Type` (the `type` metatype) carries an identity
    /// `tp_hash` after init, so a foreign class object is hashable. Pre-fix the
    /// slot was NULL and hashing a (foreign) DType CLASS raised "unhashable
    /// type: 'type'", aborting numpy.dtypes registration during
    /// `_multiarray_umath` `Py_mod_exec`. CPython's `type` inherits
    /// `object.__hash__` = identity (`_Py_HashPointer`); numpy's `_DTypeMeta`
    /// (tp_base = &PyType_Type) inherits this slot via PyType_Ready.
    #[test]
    fn type_metatype_carries_identity_hash_slot() {
        let _thread_state = crate::api::object::AbiTestThreadStateTransaction::new();
        crate::bridge::molt_cpython_abi_init();
        let t = &raw mut PyType_Type;
        assert!(
            unsafe { (*t).tp_hash }.is_some(),
            "PyType_Type.tp_hash must be set (else every class is 'unhashable type: type')"
        );
        // The identity hash is stable per-address and never the -1 error sentinel.
        let a = 0x1000usize as *mut PyObject;
        let h1 = unsafe { crate::api::typeobj::molt_type_identity_hash(a) };
        let h2 = unsafe { crate::api::typeobj::molt_type_identity_hash(a) };
        assert_ne!(h1, -1, "identity hash must never be the -1 error sentinel");
        assert_eq!(h1, h2, "identity hash must be stable per address");
    }

    /// Mask-proof: `object` carries the identity hash (CPython `object.__hash__`)
    /// so a plain `object()` and inheriting-only-object subtypes are hashable —
    /// pre-fix the NULL slot made a foreign `object()` raise "unhashable type:
    /// 'object'", aborting numpy dtype registration. The builtin containers stay
    /// unhashable via their own `PyObject_HashNotImplemented` slot (not via the
    /// now-non-NULL object root).
    #[test]
    fn object_hashable_but_containers_unhashable() {
        let _thread_state = crate::api::object::AbiTestThreadStateTransaction::new();
        crate::bridge::molt_cpython_abi_init();
        unsafe {
            let obj = &raw const PyBaseObject_Type;
            assert!(
                (*obj).tp_hash.is_some(),
                "object.tp_hash must be identity (else object() is 'unhashable type: object')"
            );
            let hni = crate::api::typeobj::PyObject_HashNotImplemented as *const () as usize;
            for (name, t) in [
                ("list", &raw const PyList_Type),
                ("dict", &raw const PyDict_Type),
                ("set", &raw const PySet_Type),
                ("bytearray", &raw const PyByteArray_Type),
            ] {
                let h = (*t).tp_hash.map(|f| f as usize);
                assert_eq!(
                    h,
                    Some(hni),
                    "{name}.tp_hash must be PyObject_HashNotImplemented (stay unhashable)"
                );
            }
        }
    }

    /// Mask-proof: every static type object's metatype is `type`
    /// (`Py_TYPE(&Py*_Type) == &PyType_Type`). molt's `set_name!`/`shell!` left
    /// `ob_type` NULL from `zeroed()`, so hashing a static type object (numpy
    /// hashes the `object` type during dtype registration) found a NULL metatype
    /// -> NULL tp_hash -> "unhashable type: 'object'".
    #[test]
    fn static_types_carry_type_metatype() {
        let _thread_state = crate::api::object::AbiTestThreadStateTransaction::new();
        crate::bridge::molt_cpython_abi_init();
        unsafe {
            let type_type = &raw mut PyType_Type;
            for (nm, t) in [
                ("object", &raw const PyBaseObject_Type),
                ("type", &raw const PyType_Type),
                ("int", &raw const PyLong_Type),
                ("list", &raw const PyList_Type),
                ("dict", &raw const PyDict_Type),
                ("tuple", &raw const PyTuple_Type),
            ] {
                assert!(
                    std::ptr::eq((*t).ob_base.ob_base.ob_type, type_type),
                    "{nm}.ob_type (metatype) must be &PyType_Type, not NULL"
                );
            }
        }
    }

    /// Mask-proof (memory-corruption regression): a static exception singleton
    /// survives a net-negative over-DECREF. Pre-fix its `ob_refcnt` was `1`, which
    /// molt's own `Py_DECREF` treated as MORTAL, so a borrowed-ref over-DECREF
    /// reached 0 and `release_pyobj`/`tp_dealloc`'d statically-allocated memory
    /// AND dropped its bridge identity (breaking later `PyErr_SetString` matches).
    #[test]
    fn exc_singleton_survives_over_decref() {
        let _thread_state = crate::api::object::AbiTestThreadStateTransaction::new();
        crate::bridge::molt_cpython_abi_init();
        let exc = (&raw mut PyExc_ValueError).cast::<crate::abi_types::PyObject>();
        let rc_before = unsafe { (*exc).refcount.get() };
        assert!(
            is_immortal_refcnt(rc_before),
            "PyExc_ValueError must be immortal (pre-fix it was the mortal `1`)"
        );
        // 8 net-negative DECREFs — for a mortal `1` this reaches 0 and frees.
        for _ in 0..8 {
            unsafe { crate::api::refcount::Py_DECREF(exc) };
        }
        assert_eq!(
            unsafe { (*exc).refcount.get() },
            rc_before,
            "immortal exception singleton refcount changed under DECREF"
        );
    }

    /// Direct C ownership operations on an immortal exception type are no-ops.
    /// Runtime binding is an explicit authority installed by
    /// `register_cpython_hooks`; bootstrap does not mint a synthetic handle.
    #[test]
    fn immortal_exception_type_ignores_direct_incref() {
        let _thread_state = crate::api::object::AbiTestThreadStateTransaction::new();
        crate::bridge::molt_cpython_abi_init();
        let exc = (&raw mut PyExc_TypeError).cast::<crate::abi_types::PyObject>();
        let rc_before = unsafe { (*exc).refcount.get() };
        for _ in 0..16 {
            unsafe { crate::api::refcount::Py_INCREF(exc) };
        }
        assert_eq!(
            unsafe { (*exc).refcount.get() },
            rc_before,
            "Py_INCREF changed an immortal exception type"
        );
        assert!(
            is_immortal_refcnt(unsafe { (*exc).refcount.get() }),
            "singleton must remain immortal after bridge round-trips"
        );
    }

    /// Fix #3: the canonical `_Py_NoneStruct` data symbol has a non-null, correct
    /// `ob_type` (pre-fix `NULL` → `Py_TYPE(Py_None)->tp_name` null-deref) and
    /// resolves to the SAME `None` handle the runtime hands out for `Py_None`, so
    /// a real-CPython-header extension's `_Py_NoneStruct is None` holds.
    #[test]
    fn canonical_none_struct_is_typed_and_reconciled() {
        let _thread_state = crate::api::object::AbiTestThreadStateTransaction::new();
        crate::bridge::molt_cpython_abi_init();
        let none_struct = &raw mut crate::api::object::_Py_NoneStruct;
        assert!(
            std::ptr::eq(unsafe { (*none_struct).ob_type }, &raw mut PyNone_Type),
            "_Py_NoneStruct.ob_type must be &PyNone_Type (was NULL → null-deref)"
        );
        assert!(is_immortal_refcnt(unsafe { (*none_struct).refcount.get() }));
        let bridge = &*crate::bridge::GLOBAL_BRIDGE;
        let via_struct = unsafe { bridge.molt_value_for_pyobj(none_struct) };
        let via_py_none = unsafe { bridge.molt_value_for_pyobj(&raw mut Py_None) };
        assert_eq!(
            via_struct, via_py_none,
            "_Py_NoneStruct must resolve to the same handle as Py_None"
        );
        assert_eq!(
            via_struct,
            Some(molt_lang_obj_model::MoltObject::none().bits()),
            "and that handle is canonical None"
        );
    }

    /// Fix #1: the canonical bool data symbols are value-carrying `PyLongObject`s,
    /// so an extension's inlined `((PyLongObject*)Py_True)->long_value.ob_digit[0]`
    /// reads `1`/`0` IN BOUNDS (pre-fix they were bare `PyObject` → OOB read).
    /// `lv_tag`/`ob_digit` verified against CPython v3.12.0 (`_PyLong_TRUE_TAG`=8,
    /// `_PyLong_FALSE_TAG`=1). Also reconciled to the same True/False handles.
    #[test]
    fn canonical_bool_structs_have_pylongobject_shape_and_reconcile() {
        let _thread_state = crate::api::object::AbiTestThreadStateTransaction::new();
        crate::bridge::molt_cpython_abi_init();
        let t = &raw const crate::api::object::_Py_TrueStruct;
        let f = &raw const crate::api::object::_Py_FalseStruct;
        unsafe {
            assert_eq!((*t).long_value.ob_digit[0], 1, "True ob_digit[0]");
            assert_eq!(
                (*t).long_value.lv_tag.as_raw(),
                8,
                "True lv_tag == _PyLong_TRUE_TAG"
            );
            assert!(
                std::ptr::eq((*t).ob_base.ob_type, &raw mut PyBool_Type),
                "True ob_type == &PyBool_Type"
            );
            assert!(is_immortal_refcnt((*t).ob_base.refcount.get()));
            assert_eq!((*f).long_value.ob_digit[0], 0, "False ob_digit[0]");
            assert_eq!(
                (*f).long_value.lv_tag.as_raw(),
                1,
                "False lv_tag == _PyLong_FALSE_TAG"
            );
            assert!(
                std::ptr::eq((*f).ob_base.ob_type, &raw mut PyBool_Type),
                "False ob_type == &PyBool_Type"
            );
        }
        let t_obj = (&raw mut crate::api::object::_Py_TrueStruct).cast::<PyObject>();
        let f_obj = (&raw mut crate::api::object::_Py_FalseStruct).cast::<PyObject>();
        let bridge = &*crate::bridge::GLOBAL_BRIDGE;
        assert_eq!(
            unsafe { bridge.molt_value_for_pyobj(t_obj) },
            unsafe { bridge.molt_value_for_pyobj((&raw mut Py_True).cast::<PyObject>()) },
            "_Py_TrueStruct must resolve to the same handle as Py_True"
        );
        assert_eq!(
            unsafe { bridge.molt_value_for_pyobj(f_obj) },
            unsafe { bridge.molt_value_for_pyobj((&raw mut Py_False).cast::<PyObject>()) },
            "_Py_FalseStruct must resolve to the same handle as Py_False"
        );
    }

    /// Mask-proof (ABI-TYPEOBJECT-L4, singleton residual): the *live* molt-header
    /// singletons `Py_True`/`Py_False` — the exact storage `include/Python.h`'s
    /// `#define Py_True (&Py_True)` resolves for every witness extension — are now
    /// value-carrying `PyLongObject`s, NOT bare `PyObject`. So an extension's
    /// inlined `((PyLongObject*)Py_True)->long_value.ob_digit[0]` reads `1`/`0`
    /// IN BOUNDS. Pre-fix `Py_True` was a bare `PyObject` (16B native / 8B wasm32);
    /// the read of `long_value` at offset 16/8 landed OUT OF BOUNDS in adjacent
    /// static memory. Values verified against CPython v3.12.0 Objects/boolobject.c
    /// (`_PyLong_TRUE_TAG`=8, `_PyLong_FALSE_TAG`=1) + pycore_long.h
    /// (`TAG_FROM_SIGN_AND_SIZE`). This is the residual that made the LIVE symbol
    /// match the canonical `_Py_TrueStruct`/`_Py_FalseStruct` shape.
    #[test]
    fn live_bool_singletons_are_pylongobject_shaped_in_bounds() {
        let _thread_state = crate::api::object::AbiTestThreadStateTransaction::new();
        crate::bridge::molt_cpython_abi_init();
        // The static's Rust TYPE is now `PyLongObject`; the whole crate would fail
        // to compile if it were still `PyObject` (the `long_value` field access
        // below requires it). Read the value-carrying bytes through a raw pointer,
        // exactly as an extension's `(PyLongObject*)Py_True` cast would.
        let t = &raw const Py_True;
        let f = &raw const Py_False;
        unsafe {
            // True: lv_tag == _PyLong_TRUE_TAG == 8, ob_digit[0] == 1, in bounds.
            assert_eq!((*t).long_value.lv_tag.as_raw(), 8, "Py_True lv_tag");
            assert_eq!(
                (*t).long_value.ob_digit[0],
                1,
                "((PyLongObject*)Py_True)->ob_digit[0] == 1 (in bounds)"
            );
            assert!(
                std::ptr::eq((*t).ob_base.ob_type, &raw mut PyBool_Type),
                "Py_True ob_type == &PyBool_Type"
            );
            assert!(is_immortal_refcnt((*t).ob_base.refcount.get()));
            // False: lv_tag == _PyLong_FALSE_TAG == 1, ob_digit[0] == 0.
            assert_eq!((*f).long_value.lv_tag.as_raw(), 1, "Py_False lv_tag");
            assert_eq!(
                (*f).long_value.ob_digit[0],
                0,
                "((PyLongObject*)Py_False)->ob_digit[0] == 0 (in bounds)"
            );
            assert!(
                std::ptr::eq((*f).ob_base.ob_type, &raw mut PyBool_Type),
                "Py_False ob_type == &PyBool_Type"
            );
            assert!(is_immortal_refcnt((*f).ob_base.refcount.get()));
        }
    }

    /// Mask-proof (ABI-TYPEOBJECT-L4, type-shell flags/base): the builtin static
    /// type shells now carry their full CPython v3.12.0 `tp_flags` (was `READY`
    /// only → every `*_SUBCLASS`/`BASETYPE` fast-check answered 0) and a `tp_base`
    /// chain (was NULL → `PyType_IsSubtype` could not walk to a base). Verifies the
    /// exact checks numpy's inlined feature tests rely on; fails pre-fix.
    #[test]
    fn builtin_type_shells_carry_correct_fast_subclass_flags_and_base() {
        let _thread_state = crate::api::object::AbiTestThreadStateTransaction::new();
        crate::bridge::molt_cpython_abi_init();
        use crate::api::typeobj::{PyType_HasFeature, PyType_IsSubtype};
        unsafe {
            let long_t = &raw mut PyLong_Type;
            let bool_t = &raw mut PyBool_Type;
            let list_t = &raw mut PyList_Type;
            let dict_t = &raw mut PyDict_Type;
            let tuple_t = &raw mut PyTuple_Type;
            let unicode_t = &raw mut PyUnicode_Type;
            let type_t = &raw mut PyType_Type;
            let object_t = &raw mut PyBaseObject_Type;

            // FastSubclass = HasFeature(t, <TYPE>_SUBCLASS): each base carries its
            // own fast bit (pre-fix 0 → e.g. numpy's inlined PyLong_Check misses).
            assert_eq!(
                PyType_HasFeature(long_t, Py_TPFLAGS_LONG_SUBCLASS),
                1,
                "int LONG_SUBCLASS"
            );
            assert_eq!(
                PyType_HasFeature(list_t, Py_TPFLAGS_LIST_SUBCLASS),
                1,
                "list LIST_SUBCLASS"
            );
            assert_eq!(
                PyType_HasFeature(tuple_t, Py_TPFLAGS_TUPLE_SUBCLASS),
                1,
                "tuple TUPLE_SUBCLASS"
            );
            assert_eq!(
                PyType_HasFeature(dict_t, Py_TPFLAGS_DICT_SUBCLASS),
                1,
                "dict DICT_SUBCLASS"
            );
            assert_eq!(
                PyType_HasFeature(unicode_t, Py_TPFLAGS_UNICODE_SUBCLASS),
                1,
                "str UNICODE_SUBCLASS"
            );
            assert_eq!(
                PyType_HasFeature(type_t, Py_TPFLAGS_TYPE_SUBCLASS),
                1,
                "type TYPE_SUBCLASS"
            );

            // Subclassability: int/list/object ARE BASETYPE; bool is NOT (final).
            assert_eq!(
                PyType_HasFeature(long_t, Py_TPFLAGS_BASETYPE),
                1,
                "int subclassable"
            );
            assert_eq!(
                PyType_HasFeature(object_t, Py_TPFLAGS_BASETYPE),
                1,
                "object subclassable"
            );
            assert_eq!(
                PyType_HasFeature(bool_t, Py_TPFLAGS_BASETYPE),
                0,
                "bool is final (not BASETYPE)"
            );

            // bool IS an int subclass — via the fast bit AND the tp_base chain.
            assert_eq!(
                PyType_HasFeature(bool_t, Py_TPFLAGS_LONG_SUBCLASS),
                1,
                "bool inherits LONG_SUBCLASS"
            );
            assert_eq!(PyType_IsSubtype(bool_t, long_t), 1, "bool <: int");
            assert_eq!(
                PyType_IsSubtype(bool_t, object_t),
                1,
                "bool <: object (chain)"
            );
            assert_eq!(PyType_IsSubtype(long_t, object_t), 1, "int <: object");
            assert_eq!(PyType_IsSubtype(long_t, bool_t), 0, "int is NOT <: bool");

            // GC flag: containers carry HAVE_GC; leaf numerics do not.
            assert_eq!(
                PyType_HasFeature(list_t, Py_TPFLAGS_HAVE_GC),
                1,
                "list HAVE_GC"
            );
            assert_eq!(
                PyType_HasFeature(long_t, Py_TPFLAGS_HAVE_GC),
                0,
                "int no HAVE_GC"
            );
        }
    }

    /// `Py_TPFLAGS_DEFAULT` must be 0 on the standard 3.12 build (was `= BASETYPE`,
    /// a duplicate-authority drift vs the C header `Py_TPFLAGS_DEFAULT (0)`; matrix
    /// PyTypeObject #5).
    #[test]
    fn tpflags_default_is_zero_like_cpython_3_12() {
        assert_eq!(Py_TPFLAGS_DEFAULT, 0);
    }

    /// `tp_basicsize` on the value-carrying numeric/object leaves is non-zero and
    /// matches the molt struct layout (pre-fix 0 → a C subclass inherits a
    /// zero-size base and its instances are truncated). Verified against the exact
    /// CPython v3.12.0 variable-length scheme for int (offsetof(long_value.ob_digit)
    /// + itemsize=sizeof(digit)).
    #[test]
    fn builtin_numeric_leaves_have_correct_basicsize() {
        let _thread_state = crate::api::object::AbiTestThreadStateTransaction::new();
        crate::bridge::molt_cpython_abi_init();
        // Read the fields through raw pointers into locals first (edition-2024
        // forbids borrowing a `static mut` field, which `assert_eq!` would do).
        let obj_t = &raw const PyBaseObject_Type;
        let long_t = &raw const PyLong_Type;
        let bool_t = &raw const PyBool_Type;
        let float_t = &raw const PyFloat_Type;
        let complex_t = &raw const PyComplex_Type;
        unsafe {
            let obj_bs = (*obj_t).tp_basicsize;
            let long_bs = (*long_t).tp_basicsize;
            let long_is = (*long_t).tp_itemsize;
            let bool_bs = (*bool_t).tp_basicsize;
            let float_bs = (*float_t).tp_basicsize;
            let complex_bs = (*complex_t).tp_basicsize;
            assert_eq!(
                obj_bs,
                std::mem::size_of::<PyObject>() as Py_ssize_t,
                "object basicsize == sizeof(PyObject)"
            );
            assert_eq!(
                long_bs,
                core::mem::offset_of!(PyLongObject, long_value.ob_digit) as Py_ssize_t,
                "int basicsize == offsetof(long_value.ob_digit)"
            );
            assert_eq!(
                long_is,
                std::mem::size_of::<u32>() as Py_ssize_t,
                "int itemsize == sizeof(digit)"
            );
            assert_eq!(bool_bs, long_bs, "bool shares int's _longobject basicsize");
            assert!(
                float_bs
                    >= (std::mem::size_of::<PyObject>() + std::mem::size_of::<f64>()) as Py_ssize_t,
                "float basicsize holds a PyObject header + a double"
            );
            assert_eq!(
                complex_bs,
                std::mem::size_of::<PyComplexObject>() as Py_ssize_t,
                "complex basicsize == sizeof(PyComplexObject)"
            );
        }
    }

    /// Layout gate (ABI-TYPEOBJECT-L4 #4): the Rust `PyHeapTypeObject` mirror is
    /// byte-compatible with `include/Python.h`'s `_heaptypeobject` and CPython
    /// 3.15 `struct _heaptypeobject`. Field order is load-bearing (an
    /// extension casts `type` to `PyHeapTypeObject*` and reads the ht_* tail by
    /// offset), so this pins every offset: the header, the five inline protocol
    /// sub-tables in CPython order (no padding), then the pointer run
    /// ht_name/ht_slots/ht_qualname/ht_cached_keys/ht_module, _ht_tpname, ht_token,
    /// _spec_cache. A reorder or stray pad fails here (drift catch); the C
    /// compiler's `_Static_assert` on the same struct is the cross-check.
    #[test]
    fn pyheaptypeobject_layout_matches_c_header() {
        use core::mem::{offset_of, size_of};
        assert_eq!(offset_of!(PyHeapTypeObject, ht_type), 0, "ht_type first");
        // Sub-tables follow the header in order with no padding.
        assert_eq!(
            offset_of!(PyHeapTypeObject, as_async),
            size_of::<PyTypeObject>()
        );
        let after_subtables = size_of::<PyTypeObject>()
            + size_of::<PyAsyncMethods>()
            + size_of::<PyNumberMethods>()
            + size_of::<PyMappingMethods>()
            + size_of::<PySequenceMethods>()
            + size_of::<PyBufferProcs>();
        let p = size_of::<*mut PyObject>();
        assert_eq!(
            offset_of!(PyHeapTypeObject, ht_name),
            after_subtables,
            "ht_name past subtables"
        );
        assert_eq!(offset_of!(PyHeapTypeObject, ht_slots), after_subtables + p);
        assert_eq!(
            offset_of!(PyHeapTypeObject, ht_qualname),
            after_subtables + 2 * p
        );
        assert_eq!(
            offset_of!(PyHeapTypeObject, ht_cached_keys),
            after_subtables + 3 * p
        );
        assert_eq!(
            offset_of!(PyHeapTypeObject, ht_module),
            after_subtables + 4 * p,
            "ht_module offset"
        );
        assert_eq!(
            offset_of!(PyHeapTypeObject, _ht_tpname),
            after_subtables + 5 * p
        );
        assert_eq!(
            offset_of!(PyHeapTypeObject, ht_token),
            after_subtables + 6 * p
        );
        assert_eq!(
            offset_of!(PyHeapTypeObject, _spec_cache),
            after_subtables + 7 * p
        );
        assert_eq!(offset_of!(SpecializationCache, getitem), 0);
        assert_eq!(offset_of!(SpecializationCache, getitem_version), p);
        assert_eq!(offset_of!(SpecializationCache, init), 2 * p);
        assert_eq!(
            offset_of!(PyTypeObject, tp_versions_used),
            (offset_of!(PyTypeObject, tp_watched) + size_of::<u8>()).next_multiple_of(2)
        );
        assert_eq!(
            offset_of!(PyTypeObject, _tp_iteritem) + p,
            size_of::<PyTypeObject>()
        );
        // Strictly larger than a bare PyTypeObject (the pre-fix under-allocation).
        assert!(
            size_of::<PyHeapTypeObject>() > size_of::<PyTypeObject>(),
            "heap type must be larger than a bare PyTypeObject"
        );
    }
}

#[cfg(test)]
mod tuple_type_shell_tests {
    use super::*;

    #[test]
    fn tuple_type_shell_matches_cpython_312_protocol_shape() {
        let _thread_state = crate::api::object::AbiTestThreadStateTransaction::new();
        crate::bridge::molt_cpython_abi_init();
        let ty = &raw const PyTuple_Type;
        unsafe {
            assert_eq!(
                (*ty).tp_basicsize,
                core::mem::offset_of!(PyTupleObject, ob_item) as Py_ssize_t
            );
            assert_eq!(
                (*ty).tp_itemsize,
                core::mem::size_of::<*mut PyObject>() as Py_ssize_t
            );
            assert_eq!(
                (*ty).tp_dealloc.map(|slot| slot as usize),
                Some(crate::api::sequences::molt_tuple_subtype_dealloc as *const () as usize,)
            );
            assert!((*ty).tp_hash.is_some());
            assert!((*ty).tp_traverse.is_some());
            assert!(
                (*ty).tp_clear.is_none(),
                "immutable tuple must not define tp_clear"
            );
            assert!((*ty).tp_iter.is_some());
            assert!((*ty).tp_alloc.is_some());
            assert!((*ty).tp_new.is_some());
            assert!((*ty).tp_free.is_some());
            assert!((*ty).tp_richcompare.is_some());

            let sequence = (*ty).tp_as_sequence;
            assert!(!sequence.is_null());
            assert!((*sequence).sq_length.is_some());
            assert!((*sequence).sq_concat.is_some());
            assert!((*sequence).sq_repeat.is_some());
            assert!((*sequence).sq_item.is_some());
            assert!((*sequence).sq_ass_item.is_none());
            assert!((*sequence).sq_contains.is_some());
            assert!((*sequence).sq_inplace_concat.is_none());
            assert!((*sequence).sq_inplace_repeat.is_none());

            let mapping = (*ty).tp_as_mapping;
            assert!(!mapping.is_null());
            assert!((*mapping).mp_length.is_some());
            assert!((*mapping).mp_subscript.is_some());
            assert!((*mapping).mp_ass_subscript.is_none());
        }
    }
}
