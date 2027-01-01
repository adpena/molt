//! CPython memory allocator ABI.

use crate::abi_types::{
    C_SEQUENCE_HASH_UNSET, NativeGcEdge, NativeGcEdgeWire, Py_TPFLAGS_BYTES_SUBCLASS,
    Py_TPFLAGS_TUPLE_SUBCLASS, Py_buffer, Py_ssize_t, PyBUF_FULL_RO, PyBUF_WRITE, PyBytesObject,
    PyMemoryViewObject, PyNativeMemoryViewExport, PyObject, PyTupleObject, PyTypeObject,
    PyVarObject,
};
use std::ffi::c_void;
use std::os::raw::{c_char, c_int};

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyMem_Malloc(size: usize) -> *mut c_void {
    // CPython obmalloc: `if (size == 0) size = 1;` so a 0-byte request returns a
    // unique non-NULL pointer a caller cannot mistake for allocation failure.
    unsafe { crate::platform::c_malloc(size) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyMem_Calloc(nelem: usize, elsize: usize) -> *mut c_void {
    // CPython: a 0-element/0-size request still returns a unique pointer.
    let size = if nelem == 0 || elsize == 0 {
        1
    } else {
        let Some(size) = nelem.checked_mul(elsize) else {
            return std::ptr::null_mut();
        };
        size
    };
    unsafe { crate::platform::c_calloc(size) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyMem_Realloc(ptr: *mut c_void, new_size: usize) -> *mut c_void {
    // CPython: Realloc(p, 0) behaves like Realloc(p, 1) — it never frees `p`
    // and never returns NULL-on-success (realloc(p, 0) may do both in C).
    // Realloc may release the old address before it returns, including for
    // RawRealloc callers without the GIL. Revoke before another allocation can
    // reuse it. Initialized types are never valid realloc inputs; ordinary
    // buffers have no type identity, including on allocation failure.
    crate::api::typeobj::unregister_type_address(ptr.addr());
    unsafe { crate::platform::c_realloc(ptr, new_size) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyMem_Free(ptr: *mut c_void) {
    crate::api::typeobj::unregister_type_address(ptr.addr());
    unsafe { crate::platform::c_free(ptr) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyMem_RawMalloc(size: usize) -> *mut c_void {
    unsafe { PyMem_Malloc(size) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyMem_RawCalloc(nelem: usize, elsize: usize) -> *mut c_void {
    unsafe { PyMem_Calloc(nelem, elsize) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyMem_RawRealloc(ptr: *mut c_void, new_size: usize) -> *mut c_void {
    unsafe { PyMem_Realloc(ptr, new_size) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyMem_RawFree(ptr: *mut c_void) {
    unsafe { PyMem_Free(ptr) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyObject_GC_Del(ptr: *mut c_void) {
    if !ptr.is_null() {
        if crate::bridge::GLOBAL_BRIDGE
            .managed_handle_for_pyobj(ptr.cast())
            .is_some()
        {
            unsafe {
                Py_FatalError(c"PyObject_GC_Del cannot free a managed runtime view".as_ptr())
            };
        }
        unsafe {
            native_gc_node_deallocate(ptr.addr());
            // The type outlives this call: its instance owner releases it later.
            let size = crate::api::typeobj::preheader_size((*ptr.cast::<PyObject>()).ob_type);
            PyMem_Free(ptr.byte_sub(size));
        }
    }
}

/// CPython `PyObject_Free` — release an object's memory. In CPython this is the
/// non-GC object deallocator (`object`'s default `tp_free`); Molt routes it
/// through the same cross-target allocation authority as
/// `PyMem_Free` (there is no separate obmalloc arena). GC allocations instead
/// retire their collector identity through `PyObject_GC_Del`. Provided
/// so `PyType_Ready` can install CPython's `tp_free` default: a static
/// C-extension type that leaves `tp_free` NULL (e.g. numpy's
/// `PyBoundArrayMethod_Type`) inherits `object.tp_free == PyObject_Free`, and
/// its `tp_dealloc`'s `Py_TYPE(self)->tp_free(self)` must resolve.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyObject_Free(ptr: *mut c_void) {
    unsafe { PyMem_Free(ptr) };
}

// CPython's `PyObject_Malloc`/`Calloc`/`Realloc` are the object-domain
// allocator (`obmalloc`). Semantically they are `malloc`/`calloc`/`realloc`
// with the same "0-size returns a unique non-NULL pointer" guarantee — Molt has
// no separate obmalloc arena, so they route through the same allocation path as
// `PyMem_*`/`PyObject_Free`. A C extension (numpy) that pairs `PyObject_Malloc`
// with `PyObject_Free` must see a matched allocator, which this guarantees.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyObject_Malloc(size: usize) -> *mut c_void {
    unsafe { PyMem_Malloc(size) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyObject_Calloc(nelem: usize, elsize: usize) -> *mut c_void {
    unsafe { PyMem_Calloc(nelem, elsize) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyObject_Realloc(ptr: *mut c_void, new_size: usize) -> *mut c_void {
    unsafe { PyMem_Realloc(ptr, new_size) }
}

pub(crate) unsafe fn molt_object_alloc(
    typeobj: *mut PyTypeObject,
    nitems: Py_ssize_t,
) -> *mut PyObject {
    unsafe { molt_object_alloc_with_tail(typeobj, nitems, false) }
}

/// The logical C layout is also the authority for negative dictionary offsets.
/// Generic allocation adds its sentinel; offset computation excludes it.
pub(crate) unsafe fn native_object_layout_size(
    typeobj: *mut PyTypeObject,
    nitems: Py_ssize_t,
    sentinel: bool,
) -> Option<usize> {
    unsafe {
        let basicsize = (*typeobj).tp_basicsize;
        let itemsize = (*typeobj).tp_itemsize;
        if basicsize < 0 || itemsize < 0 || nitems < 0 {
            return None;
        }
        let minimum = if itemsize > 0 || nitems > 0 {
            std::mem::size_of::<PyVarObject>()
        } else {
            std::mem::size_of::<PyObject>()
        };
        let base = (basicsize as usize).max(minimum);
        let needs_terminator = (*typeobj).tp_flags & Py_TPFLAGS_BYTES_SUBCLASS != 0;
        let count = (nitems as usize).checked_add(usize::from(sentinel || needs_terminator))?;
        native_layout_bytes(base, itemsize as usize, count)
    }
}

/// CPython's pointer-aligned variable layout, also used for member offsets
/// measured beyond the inline items.
pub(crate) fn native_layout_bytes(base: usize, itemsize: usize, count: usize) -> Option<usize> {
    let extra = itemsize.checked_mul(count)?;
    let alignment = std::mem::size_of::<*mut c_void>();
    base.checked_add(extra)?.checked_next_multiple_of(alignment)
}

/// GenericAlloc reserves one zero sentinel beyond the logical variable size.
/// Raw NewVar allocation has no sentinel contract. Both share checked sizing,
/// object initialization and native collector enrollment.
pub(crate) unsafe fn molt_object_alloc_with_tail(
    typeobj: *mut PyTypeObject,
    nitems: Py_ssize_t,
    sentinel: bool,
) -> *mut PyObject {
    if typeobj.is_null() {
        unsafe { crate::api::errors::PyErr_BadInternalCall() };
        return std::ptr::null_mut();
    }
    if unsafe { (*typeobj).tp_flags } & crate::abi_types::Py_TPFLAGS_HAVE_GC != 0
        && let Some(reason) = unsafe { native_gc_type_admission_error(typeobj) }
    {
        unsafe { raise_native_gc_admission_error(reason) };
        return std::ptr::null_mut();
    }
    let basicsize = unsafe { (*typeobj).tp_basicsize };
    let itemsize = unsafe { (*typeobj).tp_itemsize };
    if nitems < 0 || basicsize < 0 || itemsize < 0 || !unsafe { sequence_prefix_fits(typeobj) } {
        unsafe { crate::api::errors::PyErr_BadInternalCall() };
        return std::ptr::null_mut();
    }
    let Some(size) = (unsafe { native_object_layout_size(typeobj, nitems, sentinel) }) else {
        // Size overflow: CPython constructors set MemoryError before NULL.
        unsafe { crate::api::errors::PyErr_NoMemory() };
        return std::ptr::null_mut();
    };
    let type_storage = typeobj == &raw mut crate::abi_types::PyType_Type
        || unsafe {
            crate::api::typeobj::PyType_IsSubtype(typeobj, &raw mut crate::abi_types::PyType_Type)
        } != 0;
    if type_storage && size < std::mem::size_of::<crate::abi_types::PyHeapTypeObject>() {
        unsafe { crate::api::errors::PyErr_BadInternalCall() };
        return std::ptr::null_mut();
    }
    let preheader = unsafe { crate::api::typeobj::preheader_size(typeobj) };
    let storage = size
        .checked_add(preheader)
        .map_or(std::ptr::null_mut(), |size| unsafe {
            PyMem_Calloc(1, size)
        });
    if storage.is_null() {
        // OOM: `if (op == NULL) return PyErr_NoMemory();` (Objects/object.c) —
        // a NULL from _PyObject_New/_PyObject_NewVar/_PyObject_GC_New always
        // carries an active MemoryError.
        unsafe { crate::api::errors::PyErr_NoMemory() };
        return std::ptr::null_mut();
    }
    let raw = unsafe { storage.byte_add(preheader) }.cast::<PyObject>();
    if type_storage && !crate::api::typeobj::record_native_heap_type_allocation(raw.addr(), size) {
        unsafe { PyMem_Free(storage) };
        return unsafe { crate::api::errors::PyErr_NoMemory() };
    }
    let initialized = if nitems > 0 || itemsize > 0 {
        unsafe { PyObject_InitVar(raw.cast::<PyVarObject>(), typeobj, nitems) }.cast::<PyObject>()
    } else {
        unsafe { PyObject_Init(raw, typeobj) }
    };
    if !initialized.is_null()
        && unsafe { (*typeobj).tp_flags } & crate::abi_types::Py_TPFLAGS_HAVE_GC != 0
        && unsafe { crate::hooks::hooks_or_stubs().native_gc_allocate(initialized.addr()) } < 0
    {
        unsafe { crate::api::errors::check_native_status(-1, "native_gc_allocate") };
        unsafe {
            if (*typeobj).tp_flags & crate::abi_types::Py_TPFLAGS_HEAPTYPE != 0 {
                crate::api::refcount::Py_DECREF(typeobj.cast::<PyObject>());
            }
            PyMem_Free(storage);
        }
        return std::ptr::null_mut();
    }
    initialized
}

/// Failed native GC admission is a public C error, not optional trace data.
/// Allocation and exception construction share the same diagnostic boundary.
pub(crate) unsafe fn raise_native_gc_admission_error(reason: &'static str) {
    let message = std::ffi::CString::new(reason).expect("static GC admission message has no NUL");
    unsafe {
        crate::api::errors::PyErr_SetString(
            (&raw mut crate::abi_types::PyExc_SystemError).cast(),
            message.as_ptr(),
        )
    };
}

/// Return the exact unsupported surface that prevents a native object type
/// from entering the runtime-owned mixed collector.  Admission is deliberately
/// fail-closed: until the unified collector models legacy ``tp_del``
/// finalization, publishing that shape would make cycle reclamation
/// observably incorrect.
pub(crate) unsafe fn native_gc_type_admission_error(
    typeobj: *mut PyTypeObject,
) -> Option<&'static str> {
    if typeobj.is_null() {
        return Some("native GC type is null");
    }
    if unsafe { (*typeobj).tp_flags } & crate::abi_types::Py_TPFLAGS_HAVE_GC == 0 {
        return Some("native GC type lacks HAVE_GC");
    }
    if unsafe { (*typeobj).tp_traverse }.is_none() {
        return Some("native GC type lacks tp_traverse");
    }
    // These slots describe runtime storage, not a native allocation protocol.
    // Readiness must not make an opaque builtin shell (or a subtype inheriting
    // its slots) newly allocatable as an invented C container layout.
    if unsafe { crate::api::typeobj::gc_uses_managed_storage(typeobj) } {
        return Some("native allocation cannot use managed builtin GC storage slots");
    }
    if unsafe { (*typeobj).tp_del }.is_some() {
        return Some("native GC legacy tp_del finalization is not implemented");
    }
    None
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyObject_Init(
    op: *mut PyObject,
    typeobj: *mut PyTypeObject,
) -> *mut PyObject {
    // CPython: `if (op == NULL) return PyErr_NoMemory();` — the NULL input case
    // is an extension whose own allocation failed; it must observe MemoryError.
    if op.is_null() {
        return unsafe { crate::api::errors::PyErr_NoMemory() };
    }
    if typeobj.is_null() {
        unsafe { crate::api::errors::PyErr_BadInternalCall() };
        return std::ptr::null_mut();
    }
    unsafe {
        (*op).refcount.set(1);
        (*op).ob_type = typeobj;
        // _PyObject_Init (pycore_object.h): an instance of a HEAPTYPE owns a
        // reference to its type; without this incref the type's refcount
        // underflows into use-after-free when instances outlive creation scope.
        if (*typeobj).tp_flags & crate::abi_types::Py_TPFLAGS_HEAPTYPE != 0 {
            crate::api::refcount::Py_INCREF(typeobj.cast::<PyObject>());
        }
    }
    op
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyObject_InitVar(
    op: *mut PyVarObject,
    typeobj: *mut PyTypeObject,
    size: Py_ssize_t,
) -> *mut PyVarObject {
    if op.is_null() {
        return unsafe { crate::api::errors::PyErr_NoMemory() }.cast::<PyVarObject>();
    }
    if typeobj.is_null() || !unsafe { sequence_prefix_fits(typeobj) } {
        unsafe { crate::api::errors::PyErr_BadInternalCall() };
        return std::ptr::null_mut();
    }
    unsafe {
        // _PyObject_InitVar routes through _PyObject_Init (heap-type incref
        // included), then Py_SET_SIZE.
        PyObject_Init(op.cast::<PyObject>(), typeobj);
        (*op).ob_size = size;
        if (*typeobj).tp_flags & Py_TPFLAGS_TUPLE_SUBCLASS != 0 {
            std::ptr::addr_of_mut!((*op.cast::<PyTupleObject>()).ob_hash)
                .write(std::sync::atomic::AtomicIsize::new(C_SEQUENCE_HASH_UNSET));
        } else if (*typeobj).tp_flags & Py_TPFLAGS_BYTES_SUBCLASS != 0 {
            std::ptr::addr_of_mut!((*op.cast::<PyBytesObject>()).ob_shash)
                .write(std::sync::atomic::AtomicIsize::new(C_SEQUENCE_HASH_UNSET));
        }
    }
    op
}

unsafe fn sequence_prefix_fits(typeobj: *mut PyTypeObject) -> bool {
    unsafe {
        let flags = (*typeobj).tp_flags;
        let minimum = if flags & Py_TPFLAGS_TUPLE_SUBCLASS != 0 {
            std::mem::offset_of!(PyTupleObject, ob_item)
        } else if flags & Py_TPFLAGS_BYTES_SUBCLASS != 0 {
            std::mem::offset_of!(PyBytesObject, ob_sval)
        } else {
            return true;
        };
        (*typeobj).tp_basicsize >= minimum as Py_ssize_t
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _PyObject_New(typeobj: *mut PyTypeObject) -> *mut PyObject {
    unsafe { molt_object_alloc(typeobj, 0) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _PyObject_NewVar(
    typeobj: *mut PyTypeObject,
    nitems: Py_ssize_t,
) -> *mut PyVarObject {
    unsafe { molt_object_alloc(typeobj, nitems) }.cast::<PyVarObject>()
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _PyObject_GC_New(typeobj: *mut PyTypeObject) -> *mut PyObject {
    unsafe { molt_object_alloc(typeobj, 0) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _PyObject_GC_NewVar(
    typeobj: *mut PyTypeObject,
    nitems: Py_ssize_t,
) -> *mut PyVarObject {
    unsafe { molt_object_alloc(typeobj, nitems) }.cast::<PyVarObject>()
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyObject_GC_Track(op: *mut c_void) {
    if op.is_null() {
        return;
    }
    let _runtime_gil = crate::hooks::RuntimeGilGuard::ensure();
    let object = op.cast::<PyObject>();
    // Physical managed views must never become native nodes. The borrowed
    // lookup releases bridge locks before the runtime membership transaction.
    if let Some(bits) = crate::bridge::GLOBAL_BRIDGE.managed_handle_for_pyobj(object) {
        if unsafe {
            (crate::hooks::hooks_or_stubs().managed_gc_control)(
                bits,
                crate::hooks::ManagedGcAction::Track,
            )
        } != 0
        {
            unsafe {
                Py_FatalError(
                    c"PyObject_GC_Track requires an untracked GC-capable managed object".as_ptr(),
                )
            };
        }
        return;
    }
    let ty = unsafe { crate::bridge::object_type(object) };
    if let Some(reason) = unsafe { native_gc_type_admission_error(ty) } {
        eprintln!("PyObject_GC_Track: {reason}");
        unsafe { Py_FatalError(c"PyObject_GC_Track rejected native GC admission".as_ptr()) };
    }
    if unsafe { (crate::hooks::hooks_or_stubs().native_gc_is_tracked)(op.addr()) } != 0 {
        unsafe { Py_FatalError(c"PyObject_GC_Track object is already tracked".as_ptr()) };
    }
    if unsafe { (crate::hooks::hooks_or_stubs().native_gc_track)(op.addr()) } != 0 {
        unsafe {
            Py_FatalError(c"PyObject_GC_Track requires a registered native allocation".as_ptr())
        };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyObject_GC_UnTrack(op: *mut c_void) {
    if op.is_null() {
        return;
    }
    let _runtime_gil = crate::hooks::RuntimeGilGuard::ensure();
    if let Some(bits) = crate::bridge::GLOBAL_BRIDGE.managed_handle_for_pyobj(op.cast()) {
        if unsafe {
            (crate::hooks::hooks_or_stubs().managed_gc_control)(
                bits,
                crate::hooks::ManagedGcAction::Untrack,
            )
        } != 0
        {
            unsafe { Py_FatalError(c"PyObject_GC_UnTrack lost managed runtime identity".as_ptr()) };
        }
        return;
    }
    unsafe { (crate::hooks::hooks_or_stubs().native_gc_untrack)(op.addr()) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyObject_GC_IsTracked(op: *mut PyObject) -> c_int {
    if op.is_null() {
        return 0;
    }
    let _runtime_gil = crate::hooks::RuntimeGilGuard::ensure();
    if let Some(bits) = crate::bridge::GLOBAL_BRIDGE.managed_handle_for_pyobj(op) {
        return unsafe {
            (crate::hooks::hooks_or_stubs().managed_gc_control)(
                bits,
                crate::hooks::ManagedGcAction::IsTracked,
            )
        };
    }
    unsafe { (crate::hooks::hooks_or_stubs().native_gc_is_tracked)(op.addr()) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyObject_GC_IsFinalized(op: *mut PyObject) -> c_int {
    if op.is_null() {
        return 0;
    }
    let _runtime_gil = crate::hooks::RuntimeGilGuard::ensure();
    if let Some(bits) = crate::bridge::GLOBAL_BRIDGE.managed_handle_for_pyobj(op) {
        return unsafe {
            (crate::hooks::hooks_or_stubs().managed_gc_control)(
                bits,
                crate::hooks::ManagedGcAction::IsFinalized,
            )
        };
    }
    unsafe { (crate::hooks::hooks_or_stubs().native_gc_is_finalized)(op.addr()) }
}

impl NativeGcEdge {
    /// Classify a borrowed physical C edge without acquiring ownership or
    /// manufacturing a foreign wrapper. The caller pins the source object.
    pub fn from_pyobj(bridge: &crate::bridge::ObjectBridge, child: *mut PyObject) -> Option<Self> {
        let child = std::ptr::NonNull::new(child)?;
        Some(match bridge.managed_handle_for_pyobj(child.as_ptr()) {
            Some(handle) => Self::ManagedHandle(handle),
            None => Self::NativePointer(child),
        })
    }
}

pub type NativeGcVisitProc =
    unsafe extern "C" fn(edge: NativeGcEdgeWire, context: *mut c_void) -> c_int;

struct ManagedGcVisitContext {
    visit: crate::abi_types::PyGcVisitProc,
    argument: *mut c_void,
}

unsafe extern "C" fn managed_gc_visit_edge(edge: NativeGcEdgeWire, context: *mut c_void) -> c_int {
    let context = unsafe { &*context.cast::<ManagedGcVisitContext>() };
    let object = match edge.decode() {
        Some(NativeGcEdge::ManagedHandle(bits)) => unsafe {
            crate::bridge::GLOBAL_BRIDGE.handle_to_borrowed_pyobj(bits)
        },
        Some(NativeGcEdge::NativePointer(ptr)) => ptr.as_ptr(),
        None => return -1,
    };
    if object.is_null() {
        unsafe {
            crate::bridge::ensure_result_error(c"GC edge could not acquire its canonical C view")
        };
        return -1;
    }
    unsafe { (context.visit)(object, context.argument) }
}

/// Public builtin slots project the one runtime graph. They never enroll the
/// facade as a second native GC node and never commit mutable C projections.
pub unsafe extern "C" fn molt_managed_gc_traverse(
    object: *mut PyObject,
    visit: Option<crate::abi_types::PyGcVisitProc>,
    argument: *mut c_void,
) -> c_int {
    let _gil = crate::hooks::RuntimeGilGuard::ensure();
    let Some(bits) = crate::bridge::GLOBAL_BRIDGE.managed_handle_for_pyobj(object) else {
        unsafe {
            raise_native_gc_admission_error("builtin GC traversal requires runtime-owned storage")
        };
        return -1;
    };
    let Some(visit) = visit else {
        unsafe { crate::api::errors::PyErr_BadInternalCall() };
        return -1;
    };
    let mut context = ManagedGcVisitContext { visit, argument };
    unsafe {
        (crate::hooks::hooks_or_stubs().managed_gc_traverse)(
            bits,
            managed_gc_visit_edge,
            std::ptr::from_mut(&mut context).cast(),
        )
    }
}

pub unsafe extern "C" fn molt_managed_gc_clear(object: *mut PyObject) -> c_int {
    let _gil = crate::hooks::RuntimeGilGuard::ensure();
    let Some(bits) = crate::bridge::GLOBAL_BRIDGE.managed_handle_for_pyobj(object) else {
        unsafe {
            raise_native_gc_admission_error("builtin GC clear requires runtime-owned storage")
        };
        return -1;
    };
    let result = unsafe { (crate::hooks::hooks_or_stubs().managed_gc_clear)(bits) };
    if result < 0 {
        unsafe { crate::bridge::ensure_result_error(c"runtime builtin GC clear failed") };
    }
    result
}

/// Managed lists project their runtime inventory; genuine native lists own
/// their physical C edges. Allocation and mutation share this distinction.
pub unsafe extern "C" fn molt_list_gc_traverse(
    object: *mut PyObject,
    visit: Option<crate::abi_types::PyGcVisitProc>,
    argument: *mut c_void,
) -> c_int {
    let _gil = crate::hooks::RuntimeGilGuard::ensure();
    if crate::bridge::GLOBAL_BRIDGE
        .managed_handle_for_pyobj(object)
        .is_some()
    {
        return unsafe { molt_managed_gc_traverse(object, visit, argument) };
    }
    let Some(visit) = visit.filter(|_| !object.is_null()) else {
        unsafe { crate::api::errors::PyErr_BadInternalCall() };
        return -1;
    };
    let list = object.cast::<crate::abi_types::PyListObject>();
    let length = unsafe { (*list).ob_base.ob_size };
    let items = unsafe { (*list).ob_item };
    if length < 0 || (length != 0 && items.is_null()) {
        unsafe { crate::api::errors::PyErr_BadInternalCall() };
        return -1;
    }
    for index in (0..length).rev() {
        let child = unsafe { *items.offset(index) };
        if !child.is_null() {
            let status = unsafe { visit(child, argument) };
            if status != 0 {
                return status;
            }
        }
    }
    0
}

/// Clear the owning representation without changing collector membership.
/// Native list clear and delete-all share one detach-before-release operation;
/// managed buffers stay under the runtime projection owner.
pub unsafe extern "C" fn molt_list_gc_clear(object: *mut PyObject) -> c_int {
    let _gil = crate::hooks::RuntimeGilGuard::ensure();
    if crate::bridge::GLOBAL_BRIDGE
        .managed_handle_for_pyobj(object)
        .is_some()
    {
        return unsafe { molt_managed_gc_clear(object) };
    }
    if object.is_null() || unsafe { crate::api::sequences::PyList_Check(object) } == 0 {
        unsafe { crate::api::errors::PyErr_BadInternalCall() };
        return -1;
    }
    unsafe { crate::api::sequences::native_list::clear_native(object.cast()) }
}

/// Retire genuine native list storage. Managed views are consumed by bridge
/// reference counting before native deallocator dispatch. The heap-subtype
/// wrapper owns finalization and the instance's type reference.
pub unsafe extern "C" fn molt_list_dealloc(object: *mut PyObject) {
    let _gil = crate::hooks::RuntimeGilGuard::ensure();
    unsafe {
        let Some(deallocation) = crate::api::typeobj::NativeDeallocation::storage(object) else {
            return;
        };
        let list = object.cast::<crate::abi_types::PyListObject>();
        // Terminal list destruction differs from public clear: CPython keeps
        // the dying header through reverse item retirement. Do not let clear's
        // reentrant publication policy change that callback-visible phase.
        crate::api::sequences::native_list::release_buffer(
            (*list).ob_item,
            (*list).ob_base.ob_size,
        );
        if crate::hooks::target_python_version().at_least(3, 14) {
            // CPython 3.14 list_dealloc releases GC storage directly; 3.12/13
            // dispatch the actual type's free slot. This is a target fact.
            (*list).ob_item = std::ptr::null_mut();
            deallocation.finish_gc();
        } else {
            deallocation.finish();
        }
    }
}

struct NativeGcVisitContext {
    visit: NativeGcVisitProc,
    context: *mut c_void,
}

unsafe extern "C" fn native_gc_node_visit_edge(
    child: *mut PyObject,
    raw_context: *mut c_void,
) -> c_int {
    if raw_context.is_null() {
        return 0;
    }
    let context = unsafe { &mut *raw_context.cast::<NativeGcVisitContext>() };
    let Some(edge) = NativeGcEdge::from_pyobj(&crate::bridge::GLOBAL_BRIDGE, child) else {
        return 0;
    };
    unsafe { (context.visit)(NativeGcEdgeWire::encode(edge), context.context) }
}

/// Allocation-free edge projection for the runtime-owned mixed GC graph. The
/// runtime calls this only while its epoch/STW authority pins ``addr`` live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn native_gc_node_visit(
    addr: usize,
    visit: NativeGcVisitProc,
    context: *mut c_void,
) -> c_int {
    if addr == 0 {
        return -1;
    }
    let object = core::ptr::with_exposed_provenance_mut::<PyObject>(addr);
    let ty = unsafe { (*object).ob_type };
    let Some(traverse) = (!ty.is_null())
        .then(|| unsafe { (*ty).tp_traverse })
        .flatten()
    else {
        return -1;
    };
    let mut visit_context = NativeGcVisitContext { visit, context };
    unsafe {
        traverse(
            object,
            Some(native_gc_node_visit_edge),
            (&mut visit_context as *mut NativeGcVisitContext).cast::<c_void>(),
        )
    }
}

pub unsafe fn native_gc_node_refcount(addr: usize) -> isize {
    if addr == 0 {
        return 0;
    }
    unsafe {
        (*core::ptr::with_exposed_provenance_mut::<PyObject>(addr))
            .refcount
            .get()
    }
}

pub unsafe fn native_gc_node_incref(addr: usize) {
    if addr != 0 {
        unsafe {
            crate::api::refcount::Py_INCREF(core::ptr::with_exposed_provenance_mut::<PyObject>(
                addr,
            ))
        };
    }
}

pub unsafe fn native_gc_node_decref(addr: usize) {
    if addr != 0 {
        unsafe {
            crate::api::refcount::Py_DECREF(core::ptr::with_exposed_provenance_mut::<PyObject>(
                addr,
            ))
        };
    }
}

pub(crate) unsafe fn native_gc_node_deallocate(addr: usize) {
    if addr != 0 {
        unsafe { (crate::hooks::hooks_or_stubs().native_gc_deallocate)(addr) };
    }
}

unsafe fn run_native_finalizer_preserving_error(
    object: *mut PyObject,
    finalize: unsafe extern "C" fn(*mut PyObject),
) {
    crate::api::errors::with_preserved_error(|| unsafe {
        finalize(object);
        // Both outer channels remain detached through callback execution,
        // reporting and owner retirement; report only this callback's error.
        crate::api::errors::PyErr_WriteUnraisable(object);
    });
}

/// Invoke ``tp_finalize`` when present.  Return 1 only when a finalizer ran,
/// 0 for an admitted node without a finalizer, and -1 for an invalid node.
/// This keeps the runtime's finalized bit faithful to CPython: merely visiting
/// a node without ``tp_finalize`` must not make PyObject_GC_IsFinalized true.
pub unsafe fn native_gc_node_finalize(addr: usize) -> c_int {
    if addr == 0 {
        return -1;
    }
    let object = core::ptr::with_exposed_provenance_mut::<PyObject>(addr);
    let ty = unsafe { (*object).ob_type };
    if ty.is_null() {
        return -1;
    }
    if let Some(finalize) = unsafe { (*ty).tp_finalize } {
        let claim = unsafe { (crate::hooks::hooks_or_stubs().native_gc_claim_finalizer)(addr) };
        if claim <= 0 {
            return claim;
        }
        unsafe { run_native_finalizer_preserving_error(object, finalize) };
        return 1;
    }
    0
}

/// Break a native node's outgoing edges.
///
/// C-stable tri-state result: 0 means the type's ``tp_clear`` completed, 1
/// means the admitted node has no ``tp_clear`` (valid for immutable nodes),
/// and -1 means invalid input or a bare negative ``tp_clear`` status. Newly
/// raised callback errors are reported as unraisable here while both prior
/// error channels are restored exactly; this boundary never conflates a valid
/// no-op with failure or consumes unrelated error state.
pub unsafe fn native_gc_node_clear(addr: usize) -> c_int {
    if addr == 0 {
        return -1;
    }
    let object = core::ptr::with_exposed_provenance_mut::<PyObject>(addr);
    let ty = unsafe { (*object).ob_type };
    let Some(clear) = (!ty.is_null()).then(|| unsafe { (*ty).tp_clear }).flatten() else {
        return 1;
    };
    let (status, raised_error) = crate::api::errors::with_preserved_error(|| unsafe {
        let status = clear(object);
        let raised_error = crate::api::errors::raised_error_pending();
        crate::api::errors::PyErr_WriteUnraisable(object);
        (status, raised_error)
    });
    // A callback error has already been reported and suppressed, matching the
    // collector's continue-after-unraisable behavior. A bare negative status
    // remains an honest resource failure.
    if status < 0 && !raised_error { -1 } else { 0 }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyObject_CallFinalizerFromDealloc(op: *mut PyObject) -> c_int {
    if op.is_null() {
        return 0;
    }
    let typeobj = unsafe { crate::bridge::native_type(op) };
    if typeobj.is_null() {
        return 0;
    }
    if let Some(finalize) = unsafe { (*typeobj).tp_finalize } {
        // Only GC-capable objects have a collector identity/finalized bit.
        // CPython clears the finalized state of non-GC objects on resurrection,
        // so their next terminal attempt must invoke the finalizer again.
        if unsafe { (*typeobj).tp_flags } & crate::abi_types::Py_TPFLAGS_HAVE_GC != 0 {
            let claim =
                unsafe { (crate::hooks::hooks_or_stubs().native_gc_claim_finalizer)(op.addr()) };
            if claim < 0 {
                return -1;
            }
            if claim == 0 {
                return 0;
            }
        }
        // CPython Objects/object.c: temporarily resurrect to refcount 1 so the
        // finalizer runs against a live object, then detect resurrection — a
        // finalizer that stored a new reference leaves refcnt > 1, and the
        // deallocator must ABORT the free (return -1) instead of freeing a
        // live object (use-after-free).
        unsafe { (*op).refcount.set(1) };
        unsafe { run_native_finalizer_preserving_error(op, finalize) };
        let refcnt = unsafe { (*op).refcount.get() };
        if refcnt > 1 {
            // Object resurrected: undo the temporary reference.
            unsafe { (*op).refcount.set((*op).refcount.get() - 1) };
            return -1;
        }
        unsafe { (*op).refcount.set(0) };
    }
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyGC_Disable() -> c_int {
    unsafe { (crate::hooks::hooks_or_stubs().gc_disable)() }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyGC_Enable() -> c_int {
    unsafe { (crate::hooks::hooks_or_stubs().gc_enable)() }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyGC_IsEnabled() -> c_int {
    unsafe { (crate::hooks::hooks_or_stubs().gc_is_enabled)() }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyGC_Collect() -> Py_ssize_t {
    unsafe { (crate::hooks::hooks_or_stubs().gc_collect)() }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn Py_FatalError(message: *const c_char) -> ! {
    if !message.is_null() {
        let rendered = unsafe { std::ffi::CStr::from_ptr(message) }.to_string_lossy();
        eprintln!("molt-cpython-abi fatal error: {rendered}");
    } else {
        eprintln!("molt-cpython-abi fatal error");
    }
    std::process::abort()
}

// CPython 3.12 pycore_ceval.h C_RECURSION_LIMIT — the C-stack guard bound.
const C_RECURSION_LIMIT: usize = 800;

thread_local! {
    static C_RECURSION_DEPTH: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn Py_EnterRecursiveCall(where_: *const c_char) -> c_int {
    // CPython _Py_CheckRecursiveCall: when the C recursion budget is exhausted,
    // raise RecursionError "maximum recursion depth exceeded%s" and return -1 —
    // converting unbounded C recursion into a catchable error instead of a
    // wasm stack trap. The previous body returned 0 unconditionally (no guard).
    let depth = C_RECURSION_DEPTH.with(|d| {
        let v = d.get() + 1;
        d.set(v);
        v
    });
    if depth > C_RECURSION_LIMIT {
        C_RECURSION_DEPTH.with(|d| d.set(d.get().saturating_sub(1)));
        let suffix = if where_.is_null() {
            String::new()
        } else {
            unsafe { std::ffi::CStr::from_ptr(where_) }
                .to_string_lossy()
                .into_owned()
        };
        let msg = format!("maximum recursion depth exceeded{suffix}");
        if let Ok(c) = std::ffi::CString::new(msg) {
            unsafe {
                crate::api::errors::PyErr_SetString(
                    (&raw mut crate::abi_types::PyExc_RecursionError)
                        .cast::<crate::abi_types::PyObject>(),
                    c.as_ptr(),
                );
            }
        }
        return -1;
    }
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn Py_LeaveRecursiveCall() {
    C_RECURSION_DEPTH.with(|d| d.set(d.get().saturating_sub(1)));
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyTraceMalloc_Track(_domain: u32, _ptr: usize, _size: usize) -> c_int {
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyTraceMalloc_Untrack(_domain: u32, _ptr: usize) -> c_int {
    0
}

/// Shared native export. The master stays at its acquisition address for
/// exporters that publish pointers into it.
#[repr(transparent)]
pub struct BufferLease<P: crate::api::refcount::ReferenceRetirement> {
    export: std::ptr::NonNull<PyNativeMemoryViewExport>,
    policy: std::marker::PhantomData<P>,
}

pub type MemoryViewLease = BufferLease<crate::api::refcount::CReferenceRelease>;

const _: () = {
    assert!(std::mem::size_of::<MemoryViewLease>() == std::mem::size_of::<usize>());
    assert!(std::mem::align_of::<MemoryViewLease>() == std::mem::align_of::<usize>());
};

/// Distinguish preparation before exporter dispatch from an invoked exporter
/// failure. Consumers normalize only the latter; both leave the error set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BufferAcquireError {
    Preparation,
    Exporter,
}

impl<P: crate::api::refcount::ReferenceRetirement> BufferLease<P> {
    /// The declaring slot is passed explicitly by __buffer__ adapters; ordinary
    /// acquisition passes PyObject_GetBuffer. Failed callbacks own their cleanup.
    pub unsafe fn acquire(
        object: *mut PyObject,
        flags: c_int,
        get: unsafe extern "C" fn(*mut PyObject, *mut Py_buffer, c_int) -> c_int,
    ) -> Result<Self, BufferAcquireError> {
        let owner = unsafe { crate::api::refcount::PyObjectOwner::<P>::from_borrowed(object) };
        let pointer = unsafe { PyMem_Calloc(1, std::mem::size_of::<PyNativeMemoryViewExport>()) }
            .cast::<PyNativeMemoryViewExport>();
        let Some(pointer) = std::ptr::NonNull::new(pointer) else {
            unsafe { crate::api::errors::PyErr_NoMemory() };
            return Err(BufferAcquireError::Preparation);
        };
        unsafe {
            (&raw mut (*pointer.as_ptr()).references).write(std::sync::atomic::AtomicUsize::new(
                PyNativeMemoryViewExport::FIRST_OWNER,
            ))
        };
        let lease = Self {
            export: pointer,
            policy: std::marker::PhantomData,
        };
        let status = unsafe { get(owner.as_ptr(), &raw mut (*pointer.as_ptr()).master, flags) };
        if unsafe { crate::api::errors::check_native_status(status, "native buffer callback") } < 0
        {
            if status < 0 {
                unsafe { (&raw mut (*pointer.as_ptr()).master).write(std::mem::zeroed()) };
            }
            return Err(BufferAcquireError::Exporter);
        }
        Ok(lease)
    }

    pub fn owner(&self) -> *mut PyObject {
        unsafe { (*self.export.as_ptr()).master.obj }
    }
    pub fn descriptor(&self) -> *const Py_buffer {
        unsafe { &raw const (*self.export.as_ptr()).master }
    }
    pub fn gc_edge(&self) -> Option<NativeGcEdge> {
        NativeGcEdge::from_pyobj(&crate::bridge::GLOBAL_BRIDGE, self.owner())
    }

    /// Share the same acquired export with the receiving Rust caller's static
    /// retirement policy. Opaque ABI handoffs use this operation, never a cast
    /// between owners or a second retain implementation.
    #[inline]
    pub fn clone_with_policy<Q: crate::api::refcount::ReferenceRetirement>(
        &self,
    ) -> BufferLease<Q> {
        // Like Arc, an unreachable reference-count overflow must never wrap and
        // free live storage. No fallible allocation occurs during sharing.
        let old = unsafe {
            (*self.export.as_ptr()).references.fetch_add(
                PyNativeMemoryViewExport::FIRST_OWNER,
                std::sync::atomic::Ordering::Relaxed,
            )
        };
        if old >= PyNativeMemoryViewExport::OWNER_LIMIT {
            std::process::abort();
        }
        unsafe { crate::api::refcount::Py_XINCREF(self.owner()) };
        BufferLease {
            export: self.export,
            policy: std::marker::PhantomData,
        }
    }
}

impl<P: crate::api::refcount::ReferenceRetirement> Clone for BufferLease<P> {
    #[inline]
    fn clone(&self) -> Self {
        self.clone_with_policy()
    }
}

impl<P: crate::api::refcount::ReferenceRetirement> Drop for BufferLease<P> {
    #[inline]
    fn drop(&mut self) {
        P::retire(|| {
            let export = self.export.as_ptr();
            if unsafe {
                (*export).references.fetch_sub(
                    PyNativeMemoryViewExport::FIRST_OWNER,
                    std::sync::atomic::Ordering::AcqRel,
                )
            } != PyNativeMemoryViewExport::FIRST_OWNER
            {
                unsafe { crate::api::refcount::Py_XDECREF(self.owner()) };
                return;
            }
            unsafe {
                crate::api::buffer::PyBuffer_Release(&raw mut (*export).master);
                PyMem_Free(export.cast());
            }
        });
    }
}

unsafe fn runtime_memoryview_from_descriptor(
    info: *const Py_buffer,
    lease: *const MemoryViewLease,
    restricted: bool,
) -> *mut PyObject {
    let descriptor = match unsafe { crate::api::buffer::descriptor_from_pybuffer(info) } {
        Ok(view) => view,
        Err(crate::api::buffer::InvalidBufferDescriptor) => {
            unsafe {
                crate::api::errors::PyErr_SetString(
                    (&raw mut crate::abi_types::PyExc_BufferError).cast(),
                    c"invalid or indirect buffer descriptor for memoryview".as_ptr(),
                )
            };
            return std::ptr::null_mut();
        }
    };
    let format = if unsafe { (*info).format.is_null() } {
        c"B".as_ptr()
    } else {
        unsafe { (*info).format }
    };
    let result = unsafe {
        (crate::hooks::hooks_or_stubs().memoryview_from_buffer)(
            &descriptor,
            format,
            lease.cast(),
            restricted,
        )
    };
    unsafe { crate::bridge::GLOBAL_BRIDGE.owned_result_to_pyobj(result) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyMemoryView_FromMemory(
    mem: *mut c_char,
    size: Py_ssize_t,
    flags: c_int,
) -> *mut PyObject {
    if size < 0 || (mem.is_null() && size != 0) {
        unsafe { crate::api::errors::PyErr_BadInternalCall() };
        return std::ptr::null_mut();
    }
    let mut view: Py_buffer = unsafe { std::mem::zeroed() };
    if unsafe {
        crate::api::buffer::PyBuffer_FillInfo(
            &raw mut view,
            std::ptr::null_mut(),
            mem.cast(),
            size,
            (flags & PyBUF_WRITE == 0) as c_int,
            PyBUF_FULL_RO,
        )
    } < 0
    {
        return std::ptr::null_mut();
    }
    unsafe { runtime_memoryview_from_descriptor(&raw const view, std::ptr::null(), false) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyMemoryView_FromBuffer(info: *mut Py_buffer) -> *mut PyObject {
    // CPython copies descriptor values but does not own info.obj or its release.
    // The caller retains responsibility for the raw storage's lifetime.
    unsafe { runtime_memoryview_from_descriptor(info, std::ptr::null(), false) }
}

/// The native release callback's borrowed descriptor has no independent owner.
/// Runtime restrictions forbid every alias/export until it is released.
pub(crate) unsafe fn restricted_memoryview_from_buffer(info: *const Py_buffer) -> *mut PyObject {
    unsafe { runtime_memoryview_from_descriptor(info, std::ptr::null(), true) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyMemoryView_Check(op: *mut PyObject) -> c_int {
    crate::bridge::GLOBAL_BRIDGE.molt_handle_for_pyobj(op)
        .is_some_and(|bits| unsafe { crate::hooks::hooks_or_stubs().classify_heap(bits.bits()) }
            == crate::abi_types::MoltTypeTag::MemoryView) as c_int
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyMemoryView_GET_BASE(op: *mut PyObject) -> *mut PyObject {
    if unsafe { PyMemoryView_Check(op) } == 0 {
        return std::ptr::null_mut();
    }
    unsafe { (*op.cast::<PyMemoryViewObject>()).view.obj }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyMemoryView_GET_BUFFER(op: *mut PyObject) -> *mut Py_buffer {
    if unsafe { PyMemoryView_Check(op) } == 0 {
        return std::ptr::null_mut();
    }
    unsafe { &raw mut (*op.cast::<PyMemoryViewObject>()).view }
}

pub(crate) unsafe fn memoryview_from_buffer_proc(
    op: *mut PyObject,
    flags: c_int,
    get: unsafe extern "C" fn(*mut PyObject, *mut Py_buffer, c_int) -> c_int,
) -> *mut PyObject {
    if op.is_null() {
        unsafe { crate::api::errors::PyErr_BadInternalCall() };
        return std::ptr::null_mut();
    }
    let Ok(lease) = (unsafe { MemoryViewLease::acquire(op, flags, get) }) else {
        return std::ptr::null_mut();
    };
    unsafe { runtime_memoryview_from_descriptor(lease.descriptor(), &lease, false) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyMemoryView_FromObject(op: *mut PyObject) -> *mut PyObject {
    let Some(value) = (unsafe { crate::bridge::RuntimeValue::acquire(op) }) else {
        return std::ptr::null_mut();
    };
    let result = unsafe { (crate::hooks::hooks_or_stubs().memoryview_new)(value.bits()) };
    unsafe { crate::bridge::GLOBAL_BRIDGE.owned_result_to_pyobj(result) }
}

pub(crate) unsafe fn memoryview_release(op: *mut PyObject) -> *mut PyObject {
    let Some(value) = (unsafe { crate::bridge::RuntimeValue::acquire(op) }) else {
        return std::ptr::null_mut();
    };
    let result = unsafe { (crate::hooks::hooks_or_stubs().memoryview_release)(value.bits()) };
    unsafe { crate::bridge::GLOBAL_BRIDGE.owned_result_to_pyobj(result) }
}

/// Enter the memoryview declaring kernel, not the generic reflected dispatcher.
/// A mixed managed/native comparison reaches this slot through C type dispatch;
/// redispatching there would select this same slot recursively.
pub(crate) unsafe extern "C" fn memoryview_richcompare(
    left: *mut PyObject,
    right: *mut PyObject,
    op: c_int,
) -> *mut PyObject {
    use molt_scalar::comparison::RichCompareOp;
    if !RichCompareOp::from_i32(op).is_some_and(RichCompareOp::is_equality)
        || unsafe { PyMemoryView_Check(left) } == 0
    {
        let result = &raw mut crate::abi_types::Py_NotImplementedSentinel;
        unsafe { crate::api::refcount::Py_INCREF(result) };
        return result;
    }
    let _runtime_gil = crate::hooks::RuntimeGilGuard::ensure();
    let Some(left) = (unsafe { crate::bridge::RuntimeValue::acquire(left) }) else {
        return std::ptr::null_mut();
    };
    let Some(right) = (unsafe { crate::bridge::RuntimeValue::acquire(right) }) else {
        return std::ptr::null_mut();
    };
    unsafe {
        crate::api::typeobj::declaring_richcompare(
            &raw mut crate::abi_types::PyMemoryView_Type,
            left.bits(),
            right.bits(),
            op,
        )
    }
}

pub unsafe extern "C" fn memoryview_releasebuffer(_op: *mut PyObject, view: *mut Py_buffer) {
    unsafe { crate::api::buffer::release_managed_export(view) };
}

pub unsafe extern "C" fn memoryview_item(op: *mut PyObject, index: Py_ssize_t) -> *mut PyObject {
    let key = unsafe {
        crate::api::refcount::OwnedPyObject::from_owned(crate::api::numbers::PyLong_FromSsize_t(
            index,
        ))
    };
    if key.as_ptr().is_null() {
        return std::ptr::null_mut();
    }
    unsafe { crate::api::object::PyObject_GetItem(op, key.as_ptr()) }
}

pub unsafe extern "C" fn memoryview_ass_item(
    op: *mut PyObject,
    index: Py_ssize_t,
    value: *mut PyObject,
) -> c_int {
    let key = unsafe {
        crate::api::refcount::OwnedPyObject::from_owned(crate::api::numbers::PyLong_FromSsize_t(
            index,
        ))
    };
    if key.as_ptr().is_null() {
        return -1;
    }
    unsafe { crate::api::object::molt_ass_subscript(op, key.as_ptr(), value) }
}

#[cfg(test)]
mod object_allocator_tests {
    use super::*;

    unsafe extern "C" fn noop_traverse(
        _op: *mut PyObject,
        _visit: Option<crate::abi_types::PyGcVisitProc>,
        _arg: *mut c_void,
    ) -> c_int {
        0
    }

    unsafe extern "C" fn noop_del(_op: *mut PyObject) {}

    unsafe fn install_static_error(exc_type: *mut PyObject) {
        unsafe { crate::api::refcount::Py_INCREF(exc_type) };
        crate::api::errors::restore_current_error_exact(crate::api::errors::OwnedCError {
            exc_type,
            value: std::ptr::null_mut(),
            traceback: std::ptr::null_mut(),
        });
    }

    unsafe extern "C" fn callback_raises_type_error(_op: *mut PyObject) -> c_int {
        unsafe {
            install_static_error((&raw mut crate::abi_types::PyExc_TypeError).cast::<PyObject>())
        };
        -1
    }

    unsafe extern "C" fn finalizer_raises_type_error(_op: *mut PyObject) {
        unsafe {
            install_static_error((&raw mut crate::abi_types::PyExc_TypeError).cast::<PyObject>())
        };
    }

    unsafe extern "C" fn callback_bare_failure(_op: *mut PyObject) -> c_int {
        -1
    }

    #[test]
    fn native_gc_admission_rejects_unmodeled_lifecycle_surfaces() {
        let mut type_: PyTypeObject = unsafe { std::mem::zeroed() };
        type_.tp_flags = crate::abi_types::Py_TPFLAGS_HAVE_GC;
        type_.tp_traverse = Some(noop_traverse);
        assert_eq!(
            unsafe { native_gc_type_admission_error(&raw mut type_) },
            None
        );

        type_.tp_del = Some(noop_del);
        assert_eq!(
            unsafe { native_gc_type_admission_error(&raw mut type_) },
            Some("native GC legacy tp_del finalization is not implemented")
        );
    }

    #[test]
    fn native_lifecycle_callbacks_preserve_prior_error_and_consume_only_new_error() {
        let _thread_state = crate::api::object::AbiTestThreadStateTransaction::new();
        crate::bridge::molt_cpython_abi_init();
        drop(crate::api::errors::take_current_error());
        let prior = (&raw mut crate::abi_types::PyExc_ValueError).cast::<PyObject>();
        let mut type_: PyTypeObject = unsafe { std::mem::zeroed() };
        let mut object = PyObject::new(1, &raw mut type_);

        unsafe { install_static_error(prior) };
        unsafe { (*object.ob_type).tp_clear = Some(callback_raises_type_error) };
        assert_eq!(unsafe { native_gc_node_clear((&raw mut object).addr()) }, 0);
        let restored = crate::api::errors::take_current_error().expect("prior error restored");
        assert_eq!(restored.exc_type, prior);
        drop(restored);

        unsafe { install_static_error(prior) };
        unsafe { (*object.ob_type).tp_clear = Some(callback_bare_failure) };
        assert_eq!(
            unsafe { native_gc_node_clear((&raw mut object).addr()) },
            -1
        );
        let restored = crate::api::errors::take_current_error().expect("prior error preserved");
        assert_eq!(restored.exc_type, prior);
        drop(restored);

        unsafe { install_static_error(prior) };
        unsafe {
            run_native_finalizer_preserving_error(&raw mut object, finalizer_raises_type_error)
        };
        let restored = crate::api::errors::take_current_error().expect("prior error restored");
        assert_eq!(restored.exc_type, prior);
        drop(restored);
    }

    /// `PyObject_Malloc`/`Realloc`/`Free` round-trip real writable storage, and a
    /// 0-size `PyObject_Calloc` returns a unique non-NULL block (CPython's obmalloc
    /// contract), so a numpy pairing of `PyObject_Malloc` with `PyObject_Free`
    /// cannot fault or leak on the 0 edge.
    #[test]
    fn object_allocators_roundtrip() {
        unsafe {
            let p = PyObject_Malloc(64);
            assert!(!p.is_null(), "PyObject_Malloc(64) is NULL");
            std::ptr::write_bytes(p.cast::<u8>(), 0xAB, 64);
            let p = PyObject_Realloc(p, 256);
            assert!(!p.is_null(), "PyObject_Realloc(256) is NULL");
            assert_eq!(*p.cast::<u8>(), 0xAB, "realloc must preserve leading bytes");
            PyObject_Free(p);

            let zero = PyObject_Calloc(0, 0);
            assert!(!zero.is_null(), "PyObject_Calloc(0,0) must be non-NULL");
            PyObject_Free(zero);

            let c = PyObject_Calloc(8, 8);
            assert!(!c.is_null());
            assert_eq!(*c.cast::<u64>(), 0, "PyObject_Calloc must zero the block");
            PyObject_Free(c);
        }
    }
}
