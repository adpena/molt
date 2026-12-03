//! The `molt_*` public C API — lifecycle, GIL, handles, objects, modules, errors.

use super::*;
use crate::BuiltinExc;

static C_HEAP_OBJECTS: std::sync::LazyLock<std::sync::Mutex<std::collections::HashSet<usize>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashSet::new()));
static C_HEAP_TYPES: std::sync::LazyLock<std::sync::Mutex<std::collections::HashMap<u32, usize>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashMap::new()));

#[unsafe(no_mangle)]
pub extern "C" fn molt_c_api_version() -> u32 {
    MOLT_C_API_VERSION
}

#[unsafe(no_mangle)]
pub extern "C" fn molt_init() -> i32 {
    if molt_runtime_init() == 0 || !crate::cpython_abi_hooks::expose_cpython_types() {
        -1
    } else {
        0
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn molt_shutdown() -> i32 {
    while crate::state::execution_tls().public_gil_depth.get() != 0 {
        if molt_gil_release() != 0 {
            return -1;
        }
    }
    let result = molt_runtime_shutdown();
    if result == 0 && crate::state::runtime_state::runtime_is_initialized() {
        -1
    } else {
        0
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn molt_gil_acquire() -> i32 {
    let tls = crate::state::execution_tls();
    let current = tls.public_gil_depth.get();
    let Some(next) = current.checked_add(1) else {
        return -1;
    };
    if current == 0 {
        let borrowed = crate::concurrency::execution::has_persistent_runtime_execution();
        if !borrowed {
            molt_runtime_ensure_gil();
        }
        tls.public_gil_owns_persistent.set(!borrowed);
        // The release below undoes exactly this acquisition, so the depth is
        // published before the first public use exposes the CPython types.
        tls.public_gil_depth.set(next);
        if !crate::cpython_abi_hooks::expose_cpython_types() {
            let _ = molt_gil_release();
            return -1;
        }
        return 0;
    }
    tls.public_gil_depth.set(next);
    0
}

#[unsafe(no_mangle)]
pub extern "C" fn molt_gil_release() -> i32 {
    let tls = crate::state::execution_tls();
    let current = tls.public_gil_depth.get();
    if current == 0 {
        return -1;
    }
    if current != 1 {
        tls.public_gil_depth.set(current - 1);
        return 0;
    }
    let owns_persistent = tls.public_gil_owns_persistent.get();
    // Refuse before public depth, attachment, saved frames or persistent
    // ownership change. Dormant compiled frames retain this dependency.
    if owns_persistent && (tls.compiled_public_dependencies.get() != 0 || tls.gil_depth.get() == 0)
    {
        return -1;
    }
    if owns_persistent && !crate::concurrency::release_persistent_runtime_execution() {
        return -1;
    }
    tls.public_gil_depth.set(0);
    tls.public_gil_owns_persistent.set(false);
    0
}

#[unsafe(no_mangle)]
pub extern "C" fn molt_gil_is_held() -> i32 {
    if gil_held() { 1 } else { 0 }
}

pub(crate) fn molt_handle_incref_attached_body(_py: &crate::PyToken<'_>, handle: MoltHandle) {
    crate::with_attached_entry_nopanic!(_py, _py, {
        inc_ref_bits(_py, handle);
    })
}

pub(crate) fn molt_handle_decref_attached_body(_py: &crate::PyToken<'_>, handle: MoltHandle) {
    crate::with_attached_entry_nopanic!(_py, _py, {
        dec_ref_bits(_py, handle);
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn molt_c_heap_register(ptr: usize) -> i32 {
    if ptr == 0 {
        return -1;
    }
    C_HEAP_OBJECTS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(ptr);
    0
}

#[unsafe(no_mangle)]
pub extern "C" fn molt_c_heap_unregister(ptr: usize) -> i32 {
    if ptr == 0 {
        return -1;
    }
    C_HEAP_OBJECTS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .remove(&ptr);
    // Revoke any canonical type mapping and buffer exporter/releaser hooks owned
    // by this type pointer. A stale type authority must not keep future buffer
    // exports alive after its type object is unregistered: without this, a kind
    // whose canonical type was `ptr` would keep matching `header.type_ptr` and
    // hand out leases through the dead registration.
    C_HEAP_TYPES
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .retain(|_, canonical| *canonical != ptr);
    C_HEAP_BUFFER_EXPORTERS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .retain(|_, entry| entry.type_ptr != ptr);
    0
}

#[unsafe(no_mangle)]
pub extern "C" fn molt_c_heap_contains(ptr: usize) -> i32 {
    if ptr == 0 {
        return 0;
    }
    if C_HEAP_OBJECTS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .contains(&ptr)
    {
        1
    } else {
        0
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn molt_c_heap_type_canonicalize(kind: u32, ptr: usize) -> usize {
    if kind == 0 || ptr == 0 {
        return 0;
    }
    let canonical = {
        let mut guard = C_HEAP_TYPES
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard.entry(kind).or_insert(ptr)
    };
    C_HEAP_OBJECTS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(canonical);
    canonical
}

// --- C-heap ndarray buffer lease custody -------------------------------------
//
// The buffer-lease surface lets a source-recompiled extension (e.g. the numpy
// PyArrayObject header) publish a typed strided buffer through the same runtime
// authority that owns `MoltBufferView` descriptor validation. It is strictly
// additive over the `molt_c_heap_{register,unregister,contains,type_canonicalize}`
// registry above: the register functions keep their existing membership-only
// semantics, and the lease path layers a per-kind exporter/releaser table plus
// C-heap header validation on top so a lease is only ever handed out for a
// registered object whose typed header agrees with the registered exporter.

/// Magic word stamped into the shared `_MoltCHeapObject` header (`"MOLTCOBJ"`).
const C_HEAP_MAGIC: u64 = 0x4d4f4c54434f424a;
const C_HEAP_REFCNT_IMMORTAL: u32 = molt_codegen_abi::IMMORTAL_REFCOUNT;
const C_HEAP_KIND_TAG_MASK: u32 = 0x0000_ff00;
const C_HEAP_OBJECT_KIND_TAG: u32 = 0x0000_4100;
const C_HEAP_TYPE_KIND_TAG: u32 = 0x0000_5400;

static C_HEAP_BUFFER_EXPORTERS: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<u32, CHeapBufferExporterEntry>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashMap::new()));

/// The prefix of every registered C-heap object/type: mirrors `_MoltCHeapObject`
/// in `include/molt/Python.h`. Validated (never dereferenced blindly) before any
/// buffer lease is exported.
#[repr(C)]
struct CHeapHeader {
    magic: u64,
    refcnt: u32,
    kind: u32,
    type_ptr: usize,
    dealloc: usize,
}

unsafe fn c_heap_header(ptr: usize) -> Option<&'static CHeapHeader> {
    if ptr == 0 || !ptr.is_multiple_of(std::mem::align_of::<CHeapHeader>()) {
        return None;
    }
    let header = unsafe { &*(ptr as *const CHeapHeader) };
    if header.magic != C_HEAP_MAGIC || header.kind == 0 {
        return None;
    }
    Some(header)
}

fn c_heap_object_registered(ptr: usize) -> bool {
    C_HEAP_OBJECTS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .contains(&ptr)
}

fn c_heap_kind_is_type_kind(kind: u32) -> bool {
    kind & C_HEAP_KIND_TAG_MASK == C_HEAP_TYPE_KIND_TAG
}

fn c_heap_object_kind_matches_type_kind(object_kind: u32, type_kind: u32) -> bool {
    object_kind & C_HEAP_KIND_TAG_MASK == C_HEAP_OBJECT_KIND_TAG
        && type_kind == ((object_kind & !C_HEAP_KIND_TAG_MASK) | C_HEAP_TYPE_KIND_TAG)
}

fn c_heap_header_has_self_typed_type_shape(ptr: usize, header: &CHeapHeader) -> bool {
    header.type_ptr == ptr
        && header.refcnt == C_HEAP_REFCNT_IMMORTAL
        && c_heap_kind_is_type_kind(header.kind)
}

/// Admit a C-heap lease descriptor's PEP 3118 `format` only through the same
/// `memoryview_format_from_str` authority the runtime uses everywhere else. A
/// forged exporter must not slip an unsupported or mislabeled format past the
/// ABI boundary: the format bytes must be a valid NUL-terminated non-empty
/// UTF-8 string naming a supported code whose item size agrees with the
/// declared `view.itemsize`. This closes the default-format fallback that would
/// otherwise accept whatever `itemsize` the exporter claimed.
fn c_heap_buffer_format_is_valid(view: &MoltBufferView, itemsize: usize) -> bool {
    let Some(format_len) = view.format.iter().position(|&byte| byte == 0) else {
        return false;
    };
    if format_len == 0 {
        return false;
    }
    let Ok(format) = std::str::from_utf8(&view.format[..format_len]) else {
        return false;
    };
    let Some(format) = crate::object::memoryview::memoryview_format_from_str(format) else {
        return false;
    };
    format.itemsize == itemsize
}

/// Decode the canonical `MoltBufferView.readonly` u32 boolean domain: `0` is
/// writable, `1` is read-only, and every other value is rejected. Both C-heap
/// lease admission and `molt_memoryview_from_buffer` route the flag through this
/// one decoder so an arbitrary nonzero value can never silently collapse into
/// read-only truth via `readonly != 0`.
fn buffer_readonly_from_flag(readonly: u32) -> Option<bool> {
    match readonly {
        0 => Some(false),
        1 => Some(true),
        _ => None,
    }
}

type CHeapBufferExporter = unsafe extern "C" fn(usize, *mut MoltBufferView) -> i32;
type CHeapBufferReleaser = unsafe extern "C" fn(usize, *mut MoltBufferView) -> i32;

#[derive(Clone, Copy)]
struct CHeapBufferExporterEntry {
    type_ptr: usize,
    exporter: CHeapBufferExporter,
    releaser: Option<CHeapBufferReleaser>,
}

/// Validate a freshly-exported lease descriptor through the runtime's typed
/// strided storage authority (`TypedStridedStorage` + `fits_in_backing_len`),
/// the same authority `molt_memoryview_from_buffer` uses. A C-heap lease owns
/// its own backing, so it must declare neither an `owner` nor a `base`; the
/// declared logical length must match the shape/itemsize product, and the span
/// must fit inside the declared backing capacity.
fn c_heap_buffer_view_is_valid(ptr: usize, view: &MoltBufferView) -> bool {
    if view.owner != 0 || view.base != 0 {
        return false;
    }
    if view.data.is_null() && view.len != 0 {
        return false;
    }
    if unsafe { c_heap_header(ptr).is_none() } {
        return false;
    }
    let Ok(backing_capacity) = usize::try_from(view.backing_capacity) else {
        return false;
    };
    let Ok(itemsize) = usize::try_from(view.itemsize) else {
        return false;
    };
    if itemsize == 0 {
        return false;
    }
    if !c_heap_buffer_format_is_valid(view, itemsize) {
        return false;
    }
    let Some(readonly) = buffer_readonly_from_flag(view.readonly) else {
        return false;
    };
    let ndim = view.ndim as usize;
    if ndim > MOLT_BUFFER_MAX_NDIM {
        return false;
    }
    let shape = view.shape[..ndim].to_vec();
    let strides = view.strides[..ndim].to_vec();
    let Some(storage) = crate::object::memoryview::TypedStridedStorage::new(
        view.data,
        readonly,
        itemsize,
        view.offset,
        0,
        0,
        shape,
        strides,
    ) else {
        return false;
    };
    let Ok(logical_len) = u64::try_from(storage.len) else {
        return false;
    };
    logical_len == view.len && storage.fits_in_backing_len(backing_capacity)
}

#[unsafe(no_mangle)]
pub extern "C" fn molt_c_heap_register_buffer_exporter(
    kind: u32,
    type_ptr: usize,
    exporter: Option<CHeapBufferExporter>,
) -> i32 {
    let Some(exporter) = exporter else {
        return -1;
    };
    if kind == 0 || c_heap_kind_is_type_kind(kind) || type_ptr == 0 {
        return -1;
    }
    let Some(type_header) = (unsafe { c_heap_header(type_ptr) }) else {
        return -1;
    };
    if !c_heap_header_has_self_typed_type_shape(type_ptr, type_header)
        || !c_heap_object_kind_matches_type_kind(kind, type_header.kind)
        || !c_heap_object_registered(type_ptr)
    {
        return -1;
    }
    let entry = CHeapBufferExporterEntry {
        type_ptr,
        exporter,
        releaser: None,
    };
    let mut exporters = C_HEAP_BUFFER_EXPORTERS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(existing) = exporters.get(&kind) {
        return if existing.type_ptr == type_ptr { 0 } else { -1 };
    }
    exporters.insert(kind, entry);
    0
}

#[unsafe(no_mangle)]
pub extern "C" fn molt_c_heap_register_buffer_releaser(
    kind: u32,
    type_ptr: usize,
    releaser: Option<CHeapBufferReleaser>,
) -> i32 {
    let Some(releaser) = releaser else {
        return -1;
    };
    if kind == 0 || c_heap_kind_is_type_kind(kind) || type_ptr == 0 {
        return -1;
    }
    let Some(type_header) = (unsafe { c_heap_header(type_ptr) }) else {
        return -1;
    };
    if !c_heap_header_has_self_typed_type_shape(type_ptr, type_header)
        || !c_heap_object_kind_matches_type_kind(kind, type_header.kind)
        || !c_heap_object_registered(type_ptr)
    {
        return -1;
    }
    let mut exporters = C_HEAP_BUFFER_EXPORTERS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let Some(entry) = exporters.get_mut(&kind) else {
        return -1;
    };
    if entry.type_ptr != type_ptr {
        return -1;
    }
    if entry.releaser.is_some() {
        return 0;
    }
    entry.releaser = Some(releaser);
    0
}

pub(crate) unsafe fn molt_c_heap_export_buffer_attached_body(
    _py: &crate::PyToken<'_>,
    ptr: usize,
    out_view: *mut MoltBufferView,
) -> i32 {
    if out_view.is_null() || ptr == 0 || !c_heap_object_registered(ptr) {
        return -1;
    }
    let Some(header) = (unsafe { c_heap_header(ptr) }) else {
        return -1;
    };
    let Some(entry) = C_HEAP_BUFFER_EXPORTERS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get(&header.kind)
        .copied()
    else {
        return -1;
    };
    if header.type_ptr != entry.type_ptr {
        return -1;
    }
    let rc = {
        let foreign = molt_cpython_abi::hooks::ForeignExecutionGuard::capture();
        let result = unsafe { (entry.exporter)(ptr, out_view) };
        foreign.validate();
        result
    };
    if rc != 0 {
        return rc;
    }
    let view = unsafe { &*out_view };
    if c_heap_buffer_view_is_valid(ptr, view) {
        0
    } else {
        unsafe {
            if let Some(releaser) = entry.releaser {
                let foreign = molt_cpython_abi::hooks::ForeignExecutionGuard::capture();
                let _ = releaser(ptr, out_view);
                foreign.validate();
            }
            *out_view = MoltBufferView::default();
        }
        -1
    }
}

pub(crate) unsafe fn molt_c_heap_release_buffer_attached_body(
    _py: &crate::PyToken<'_>,
    ptr: usize,
    view: *mut MoltBufferView,
) -> i32 {
    if view.is_null() || ptr == 0 || !c_heap_object_registered(ptr) {
        return -1;
    }
    let Some(header) = (unsafe { c_heap_header(ptr) }) else {
        return -1;
    };
    let Some(entry) = C_HEAP_BUFFER_EXPORTERS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get(&header.kind)
        .copied()
    else {
        return -1;
    };
    if header.type_ptr != entry.type_ptr {
        return -1;
    }
    if let Some(releaser) = entry.releaser {
        let foreign = molt_cpython_abi::hooks::ForeignExecutionGuard::capture();
        let result = unsafe { releaser(ptr, view) };
        foreign.validate();
        result
    } else {
        0
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn molt_none() -> MoltHandle {
    none_bits()
}

#[unsafe(no_mangle)]
pub extern "C" fn molt_bool_from_i32(value: i32) -> MoltHandle {
    crate::with_gil_entry_nopanic!(_py, { MoltObject::from_bool(value != 0).bits() })
}

pub(crate) fn molt_int_from_i64_attached_body(_py: &crate::PyToken<'_>, value: i64) -> MoltHandle {
    // This is the backend's FULL-RANGE i64 boxing entrypoint — the cold path
    // of every native escape site (`ensure_boxed_overflow_safe`) and the
    // checked_int_loops raw-carrier boxing. It MUST allocate a heap BigInt for
    // values outside the 47-bit inline window. It previously delegated to
    // `MoltObject::from_int` (the inline-window constructor), which silently
    // truncated mod 2^47 — a latent silent-integer miscompile that was
    // unreachable while the carrier chains only admitted inline-proven
    // values, and detonated the moment full-range raw carriers landed.
    // An int from an i64 has a fixed size: a failed allocation ends the
    // process (`fatal_allocation_failure`), so boxing never raises.
    crate::with_attached_entry_nopanic!(_py, _py, {
        let bits = crate::builtins::numbers::int_bits_from_i128(_py, value as i128);
        if obj_from_bits(bits).is_none() {
            crate::object::fatal_allocation_failure(
                crate::object::AllocationKind::Int,
                std::mem::size_of::<i64>(),
            );
        }
        bits
    })
}

/// Raise a fresh `TypeError(message)` ONLY when no exception is already pending.
///
/// The `molt_*_as_*` extraction primitives recover a concrete value (raw f64,
/// i64, buffer pointer) from a boxed handle. Native codegen and the C API chain
/// them onto the result of a *fallible* boxing call — e.g. the native `float(x)`
/// lowering calls `molt_float_from_obj` and then `molt_float_as_f64` to land the
/// result in a raw-f64 lane. When that prior call raised — e.g. `float("nope")`
/// raised `ValueError: could not convert string to float: 'nope'` — it returns
/// the `None` error sentinel, which then fails this extractor's type check.
/// Raising the generic "X expected" `TypeError` at that point would CLOBBER the
/// real, more specific exception. Guarding on `exception_pending` preserves it;
/// the genuine wrong-type case (no exception pending) still raises as before.
/// Callers return their own error sentinel after this returns either way.
#[inline]
fn raise_type_error_unless_pending(_py: &PyToken<'_>, message: &str) {
    if !exception_pending(_py) {
        raise_exception::<()>(_py, BuiltinExc::TypeError, message);
    }
}

pub(crate) fn molt_int_as_i64_attached_body(
    _py: &crate::PyToken<'_>,
    value_bits: MoltHandle,
) -> i64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        if let Some(value) = to_i64(obj_from_bits(value_bits)) {
            return value;
        }
        if !exception_pending(_py)
            && let Some(value) = crate::builtins::numbers::integer_storage_i64(_py, value_bits)
        {
            return value;
        }
        raise_type_error_unless_pending(_py, "int-compatible object expected");
        -1
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn molt_float_from_f64(value: f64) -> MoltHandle {
    crate::with_gil_entry_nopanic!(_py, { MoltObject::from_float(value).bits() })
}

pub(crate) fn molt_float_as_f64_attached_body(
    _py: &crate::PyToken<'_>,
    value_bits: MoltHandle,
) -> f64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let value_obj = obj_from_bits(value_bits);
        if let Some(value) = as_float_extended(value_obj) {
            return value;
        }
        if let Some(value) = to_i64(value_obj) {
            return value as f64;
        }
        match crate::builtins::numbers::float_storage_value(_py, value_bits) {
            Ok(Some(value)) => return value,
            Ok(None) => {}
            Err(()) => return -1.0,
        }
        if !exception_pending(_py)
            && let Some(value) = crate::builtins::numbers::integer_storage_i64(_py, value_bits)
        {
            return value as f64;
        }
        raise_type_error_unless_pending(_py, "float-compatible object expected");
        -1.0
    })
}

pub(crate) unsafe fn molt_err_set_attached_body(
    _py: &crate::PyToken<'_>,
    exc_type_bits: MoltHandle,
    message_ptr: *const u8,
    message_len: u64,
) -> i32 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let Some(message) = (unsafe { bytes_slice_from_raw(message_ptr, message_len) }) else {
            return raise_i32(
                _py,
                BuiltinExc::TypeError,
                "exception message pointer cannot be null when len > 0",
            );
        };
        set_exception_from_message(_py, exc_type_bits, message)
    })
}

pub(crate) unsafe fn molt_err_format_attached_body(
    _py: &crate::PyToken<'_>,
    exc_type_bits: MoltHandle,
    message_ptr: *const u8,
    message_len: u64,
) -> i32 {
    unsafe { molt_err_set_attached_body(_py, exc_type_bits, message_ptr, message_len) }
}

pub(crate) fn molt_err_clear_attached_body(_py: &crate::PyToken<'_>) -> i32 {
    let _ = molt_exception_clear_attached_body(_py);
    0
}

pub(crate) fn molt_err_pending_attached_body(_py: &crate::PyToken<'_>) -> i32 {
    crate::with_attached_entry_nopanic!(_py, _py, { if exception_pending(_py) { 1 } else { 0 } })
}

pub(crate) fn molt_err_peek_attached_body(_py: &crate::PyToken<'_>) -> MoltHandle {
    crate::with_attached_entry_nopanic!(_py, _py, {
        if !exception_pending(_py) {
            return none_bits();
        }
        molt_exception_last_pending_attached_body(_py)
    })
}

pub(crate) fn molt_err_fetch_attached_body(_py: &crate::PyToken<'_>) -> MoltHandle {
    crate::with_attached_entry_nopanic!(_py, _py, {
        if !exception_pending(_py) {
            return none_bits();
        }
        let exc_bits = molt_exception_last_pending_attached_body(_py);
        let _ = molt_exception_clear_attached_body(_py);
        exc_bits
    })
}

pub(crate) fn molt_err_restore_attached_body(
    _py: &crate::PyToken<'_>,
    exc_bits: MoltHandle,
) -> i32 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        if obj_from_bits(exc_bits).is_none() {
            return -1;
        }
        let _ = molt_exception_set_last_attached_body(_py, exc_bits);
        if exception_pending(_py) { 0 } else { -1 }
    })
}

pub(crate) fn molt_err_matches_attached_body(
    _py: &crate::PyToken<'_>,
    exc_type_bits: MoltHandle,
) -> i32 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let Some(exc_type_ptr) = obj_from_bits(exc_type_bits).as_ptr() else {
            return -1;
        };
        unsafe {
            if object_type_id(exc_type_ptr) != TYPE_ID_TYPE {
                return -1;
            }
        }
        if !exception_pending(_py) {
            return 0;
        }
        let Some(exc_bits) = exception_last_bits_noinc(_py) else {
            return 0;
        };
        let matches = exception_matches_type(_py, exc_bits, exc_type_bits);
        if matches { 1 } else { 0 }
    })
}

pub(crate) fn molt_object_getattr_attached_body(
    _py: &crate::PyToken<'_>,
    obj_bits: MoltHandle,
    name_bits: MoltHandle,
) -> MoltHandle {
    molt_get_attr_name_attached_body(_py, obj_bits, name_bits)
}

pub(crate) unsafe fn molt_object_getattr_bytes_attached_body(
    _py: &crate::PyToken<'_>,
    obj_bits: MoltHandle,
    name_ptr: *const u8,
    name_len: u64,
) -> MoltHandle {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let Some(name_bytes) = (unsafe { bytes_slice_from_raw(name_ptr, name_len) }) else {
            return raise_exception::<u64>(
                _py,
                BuiltinExc::TypeError,
                "attribute name pointer cannot be null when len > 0",
            );
        };
        let Some(name_bits) = crate::builtins::attr::dynamic_attr_name_bits(_py, name_bytes) else {
            if exception_pending(_py) {
                return none_bits();
            }
            return raise_exception::<u64>(
                _py,
                BuiltinExc::RuntimeError,
                "failed to intern attribute name",
            );
        };
        let out = molt_get_attr_name_attached_body(_py, obj_bits, name_bits);
        dec_ref_bits(_py, name_bits);
        out
    })
}

pub(crate) unsafe fn molt_object_setattr_bytes_attached_body(
    _py: &crate::PyToken<'_>,
    obj_bits: MoltHandle,
    name_ptr: *const u8,
    name_len: u64,
    val_bits: MoltHandle,
) -> i32 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let Some(name_bytes) = (unsafe { bytes_slice_from_raw(name_ptr, name_len) }) else {
            return raise_i32(
                _py,
                BuiltinExc::TypeError,
                "attribute name pointer cannot be null when len > 0",
            );
        };
        let Some(name_bits) = crate::builtins::attr::dynamic_attr_name_bits(_py, name_bytes) else {
            if exception_pending(_py) {
                return -1;
            }
            return raise_i32(
                _py,
                BuiltinExc::RuntimeError,
                "failed to intern attribute name",
            );
        };
        let set_out = molt_set_attr_name_attached_body(_py, obj_bits, name_bits, val_bits);
        dec_ref_bits(_py, name_bits);
        if set_out != 0 {
            dec_ref_bits(_py, set_out);
        }
        if exception_pending(_py) { -1 } else { 0 }
    })
}

pub(crate) fn molt_object_hasattr_attached_body(
    _py: &crate::PyToken<'_>,
    obj_bits: MoltHandle,
    name_bits: MoltHandle,
) -> i32 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let has_bits = molt_has_attr_name_attached_body(_py, obj_bits, name_bits);
        if exception_pending(_py) {
            dec_ref_bits(_py, has_bits);
            return -1;
        }
        let out = if is_truthy(_py, obj_from_bits(has_bits)) {
            1
        } else {
            0
        };
        dec_ref_bits(_py, has_bits);
        out
    })
}

pub(crate) fn molt_object_call_attached_body(
    _py: &crate::PyToken<'_>,
    callable_bits: MoltHandle,
    args_bits: MoltHandle,
    kwargs_bits: MoltHandle,
) -> MoltHandle {
    crate::with_attached_entry_nopanic!(_py, _py, {
        callargs_builder_for_call(_py, callable_bits, args_bits, kwargs_bits)
    })
}

pub(crate) fn molt_object_repr_attached_body(
    _py: &crate::PyToken<'_>,
    obj_bits: MoltHandle,
) -> MoltHandle {
    molt_repr_from_obj_attached_body(_py, obj_bits)
}

pub(crate) fn molt_object_str_attached_body(
    _py: &crate::PyToken<'_>,
    obj_bits: MoltHandle,
) -> MoltHandle {
    molt_str_from_obj_attached_body(_py, obj_bits)
}

pub(crate) fn molt_object_truthy_attached_body(
    _py: &crate::PyToken<'_>,
    obj_bits: MoltHandle,
) -> i32 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let out = is_truthy(_py, obj_from_bits(obj_bits));
        if exception_pending(_py) {
            -1
        } else if out {
            1
        } else {
            0
        }
    })
}

pub(crate) fn molt_object_equal_attached_body(
    _py: &crate::PyToken<'_>,
    lhs_bits: MoltHandle,
    rhs_bits: MoltHandle,
) -> i32 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let eq_bits = molt_eq_attached_body(_py, lhs_bits, rhs_bits);
        bool_handle_to_i32(_py, eq_bits)
    })
}

pub(crate) fn molt_object_not_equal_attached_body(
    _py: &crate::PyToken<'_>,
    lhs_bits: MoltHandle,
    rhs_bits: MoltHandle,
) -> i32 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let ne_bits = molt_ne_attached_body(_py, lhs_bits, rhs_bits);
        bool_handle_to_i32(_py, ne_bits)
    })
}

pub(crate) fn molt_object_contains_attached_body(
    _py: &crate::PyToken<'_>,
    container_bits: MoltHandle,
    item_bits: MoltHandle,
) -> i32 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let contains_bits = molt_contains_attached_body(_py, container_bits, item_bits);
        bool_handle_to_i32(_py, contains_bits)
    })
}

pub(crate) fn molt_type_ready_attached_body(
    _py: &crate::PyToken<'_>,
    type_bits: MoltHandle,
) -> i32 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        if require_type_handle(_py, type_bits).is_err() {
            return -1;
        }
        0
    })
}

pub(crate) fn molt_module_create_attached_body(
    _py: &crate::PyToken<'_>,
    name_bits: MoltHandle,
) -> MoltHandle {
    molt_module_new_attached_body(_py, name_bits)
}

pub(crate) fn molt_module_get_dict_attached_body(
    _py: &crate::PyToken<'_>,
    module_bits: MoltHandle,
) -> MoltHandle {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let module_ptr = match require_module_handle(_py, module_bits) {
            Ok(ptr) => ptr,
            Err(_) => return none_bits(),
        };
        unsafe {
            let dict_bits = module_dict_bits(module_ptr);
            if obj_from_bits(dict_bits).is_none() {
                return raise_exception::<u64>(
                    _py,
                    BuiltinExc::RuntimeError,
                    "module dict missing",
                );
            }
            inc_ref_bits(_py, dict_bits);
            dict_bits
        }
    })
}

pub(crate) fn molt_module_capi_register_attached_body(
    _py: &crate::PyToken<'_>,
    module_bits: MoltHandle,
    module_def_ptr: usize,
    module_state_size: u64,
) -> i32 {
    register_module_capi(module_bits, module_def_ptr, module_state_size, false)
}

pub(crate) fn register_module_capi(
    module_bits: MoltHandle,
    module_def_ptr: usize,
    module_state_size: u64,
    defer_state: bool,
) -> i32 {
    register_module_capi_with_callbacks(
        module_bits,
        module_def_ptr,
        module_state_size,
        defer_state,
        molt_cpython_abi::hooks::ModuleGcCallbacks::default(),
    )
}

pub(crate) fn register_module_capi_with_callbacks(
    module_bits: MoltHandle,
    module_def_ptr: usize,
    module_state_size: u64,
    defer_state: bool,
    callbacks: molt_cpython_abi::hooks::ModuleGcCallbacks,
) -> i32 {
    crate::with_gil_entry_nopanic!(_py, {
        let module_ptr = match require_module_handle(_py, module_bits) {
            Ok(ptr) => ptr,
            Err(code) => return code,
        };
        let module_key = module_ptr_key(module_ptr);
        if c_api_module_state(_py).metadata.contains_key(&module_key) {
            return raise_i32(
                _py,
                BuiltinExc::SystemError,
                "module C-API metadata is already registered",
            );
        }
        let size = match usize::try_from(module_state_size) {
            Ok(value) => value,
            Err(_) => {
                return raise_i32(
                    _py,
                    BuiltinExc::OverflowError,
                    "module state size does not fit in usize",
                );
            }
        };
        let state = if defer_state || size == 0 {
            None
        } else {
            match alloc_zeroed_state(_py, size) {
                Ok(value) => Some(value),
                Err(code) => return code,
            }
        };
        let metadata = CApiModuleMetadata {
            module_def_ptr,
            module_state: state,
            handle_slots: None,
            module_state_size: size,
            exec_started: false,
            static_extension: None,
            callbacks,
            callback_depth: 0,
            clear_active: false,
            free_started: false,
        };
        c_api_module_state(_py)
            .metadata
            .insert(module_key, metadata);
        0
    })
}

pub(crate) fn molt_module_capi_get_def_attached_body(
    _py: &crate::PyToken<'_>,
    module_bits: MoltHandle,
) -> usize {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let module_ptr = match require_module_handle(_py, module_bits) {
            Ok(ptr) => ptr,
            Err(_) => return 0,
        };
        let module_key = module_ptr_key(module_ptr);
        c_api_module_state(_py)
            .metadata
            .get(&module_key)
            .map_or(0, |entry| entry.module_def_ptr)
    })
}

pub(crate) fn record_static_extension_module(
    py: &crate::PyToken<'_>,
    module: MoltHandle,
    provider: ExtensionImportIdentity,
    exports_started: bool,
) -> bool {
    let Some(ptr) = obj_from_bits(module).as_ptr() else {
        return false;
    };
    let mut state = c_api_module_state(py);
    let Some(metadata) = state.metadata.get_mut(&module_ptr_key(ptr)) else {
        return false;
    };
    let static_extension = metadata
        .static_extension
        .get_or_insert_with(|| StaticExtensionModule {
            provider: provider.clone(),
            exports_started,
        });
    if static_extension.provider != provider {
        return false;
    }
    static_extension.exports_started |= exports_started;
    true
}

pub(crate) fn begin_static_extension_exec(
    py: &crate::PyToken<'_>,
    module: MoltHandle,
    provider: &ExtensionImportIdentity,
) -> Option<bool> {
    let ptr = obj_from_bits(module).as_ptr()?;
    let mut state = c_api_module_state(py);
    let static_extension = state
        .metadata
        .get_mut(&module_ptr_key(ptr))?
        .static_extension
        .as_mut()?;
    if &static_extension.provider != provider {
        return None;
    }
    Some(!std::mem::replace(
        &mut static_extension.exports_started,
        true,
    ))
}

/// Importlib's once-entered check is distinct from PyModule_ExecDef, whose
/// direct C callers may deliberately run execution slots more than once.
pub(crate) fn module_exec_started(module_bits: MoltHandle) -> bool {
    crate::with_gil_entry_nopanic!(_py, {
        let Some(module_ptr) = obj_from_bits(module_bits).as_ptr() else {
            return false;
        };
        c_api_module_state(_py)
            .metadata
            .get(&module_ptr_key(module_ptr))
            .is_some_and(|metadata| metadata.exec_started)
    })
}

/// Allocate the CPython md_state marker before arbitrary slots, including for
/// zero-sized state. Failed allocation leaves execution eligible for retry;
/// a callback failure does not undo the entered marker.
pub(crate) fn module_exec_begin(module_bits: MoltHandle, def: usize) -> i32 {
    crate::with_gil_entry_nopanic!(_py, {
        let module_ptr = match require_module_handle(_py, module_bits) {
            Ok(ptr) => ptr,
            Err(code) => return code,
        };
        let mut state = c_api_module_state(_py);
        let Some(metadata) = state.metadata.get_mut(&module_ptr_key(module_ptr)) else {
            drop(state);
            return raise_i32(
                _py,
                BuiltinExc::SystemError,
                "extension module has no C-API metadata",
            );
        };
        if metadata.module_def_ptr != def {
            drop(state);
            return raise_i32(
                _py,
                BuiltinExc::SystemError,
                "extension module definition mismatch",
            );
        }
        let started = metadata.exec_started;
        if metadata.module_state.is_none() {
            let size = metadata.module_state_size;
            // Allocation can raise; do not hold the C-API state lock then.
            drop(state);
            let allocation = match alloc_zeroed_state(_py, size) {
                Ok(value) => value,
                Err(code) => return code,
            };
            state = c_api_module_state(_py);
            let metadata = state.metadata.get_mut(&module_ptr_key(module_ptr)).unwrap();
            metadata.module_state = Some(allocation);
        }
        let metadata = state.metadata.get_mut(&module_ptr_key(module_ptr)).unwrap();
        metadata.exec_started = true;
        i32::from(started)
    })
}

pub(crate) fn molt_module_capi_get_state_attached_body(
    _py: &crate::PyToken<'_>,
    module_bits: MoltHandle,
) -> *mut u8 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let module_ptr = match require_module_handle(_py, module_bits) {
            Ok(ptr) => ptr,
            Err(_) => return std::ptr::null_mut(),
        };
        let module_key = module_ptr_key(module_ptr);
        c_api_module_state(_py)
            .metadata
            .get_mut(&module_key)
            .map_or(std::ptr::null_mut(), |entry| {
                entry
                    .module_state
                    .as_mut()
                    .map_or(std::ptr::null_mut(), |state| state.as_mut_ptr())
            })
    })
}

pub(crate) fn molt_module_state_add_attached_body(
    _py: &crate::PyToken<'_>,
    module_bits: MoltHandle,
    module_def_ptr: usize,
) -> i32 {
    module_state_add_with_import(module_bits, module_def_ptr, None)
}

pub(crate) fn module_state_add_with_import(
    module_bits: MoltHandle,
    module_def_ptr: usize,
    import: Option<(&ExtensionImportIdentity, Option<u64>)>,
) -> i32 {
    crate::with_gil_entry_nopanic!(_py, {
        if module_def_ptr == 0 {
            return raise_i32(
                _py,
                BuiltinExc::TypeError,
                "module definition pointer must not be NULL",
            );
        }
        let module_ptr = match require_module_handle(_py, module_bits) {
            Ok(ptr) => ptr,
            Err(code) => return code,
        };
        let module_key = module_ptr_key(module_ptr);
        let def_key = module_def_ptr;
        let mut decref_bits: Vec<MoltHandle> = Vec::new();
        {
            let mut guard = c_api_module_state(_py);

            if let Some(existing) = guard
                .state_registry
                .by_def
                .get(&def_key)
                .and_then(|entry| entry.module_bits)
                && existing == module_bits
                && guard.state_registry.by_module.get(&module_key).copied() == Some(def_key)
                && import.is_none()
            {
                return 0;
            }

            if let Some(old_def) = guard.state_registry.by_module.get(&module_key).copied()
                && old_def != def_key
                && let Some(old_bits) =
                    c_api_module_state_take_module(&mut guard.state_registry, old_def)
            {
                decref_bits.push(old_bits);
            }

            let old_bits = guard
                .state_registry
                .by_def
                .entry(def_key)
                .or_default()
                .module_bits
                .replace(module_bits);
            if old_bits != Some(module_bits) {
                inc_ref_bits(_py, module_bits);
            }
            if let Some(old_bits) = old_bits
                && old_bits != module_bits
            {
                if let Some(old_ptr) = obj_from_bits(old_bits).as_ptr() {
                    guard
                        .state_registry
                        .by_module
                        .remove(&module_ptr_key(old_ptr));
                }
                decref_bits.push(old_bits);
            }

            guard.state_registry.by_module.insert(module_key, def_key);
            if let Some((identity, dict_bits)) = import {
                // Transfer the cache-key association atomically: nested
                // initialization may have registered another definition for
                // this identity before the outer transaction resumed.
                for (&other_def, other) in &mut guard.state_registry.by_def {
                    if other_def == def_key {
                        continue;
                    }
                    let old_len = other.imports.len();
                    other.imports.retain(|existing| existing != identity);
                    if other.imports.len() != old_len
                        && other.imports.is_empty()
                        && let Some(snapshot) = other.legacy.take()
                    {
                        decref_bits.push(snapshot.dict_bits);
                    }
                }
                // Independent PyState module ownership remains registered.
                guard.state_registry.by_def.retain(|_, entry| {
                    entry.module_bits.is_some()
                        || !entry.imports.is_empty()
                        || entry.legacy.is_some()
                });
                let entry = guard.state_registry.by_def.get_mut(&def_key).unwrap();
                if !entry.imports.contains(identity) {
                    entry.imports.push(identity.clone());
                }
                if let Some(dict_bits) = dict_bits {
                    // Publish the lookup identity and snapshot before any
                    // displaced owner can reenter extension creation.
                    inc_ref_bits(_py, dict_bits);
                    if let Some(snapshot) = &mut entry.legacy {
                        decref_bits.push(std::mem::replace(&mut snapshot.dict_bits, dict_bits));
                    } else {
                        entry.legacy = Some(LegacyExtensionSnapshot { dict_bits });
                    }
                }
            }
        }
        for bits in decref_bits {
            if !obj_from_bits(bits).is_none() {
                dec_ref_bits(_py, bits);
            }
        }
        0
    })
}

pub(crate) fn molt_module_state_find_attached_body(
    _py: &crate::PyToken<'_>,
    module_def_ptr: usize,
) -> MoltHandle {
    crate::with_attached_entry_nopanic!(_py, _py, {
        if module_def_ptr == 0 {
            return crate::abi_return::fail::<crate::abi_return::NullHandle>(
                _py,
                BuiltinExc::TypeError,
                "module definition pointer must not be NULL",
            );
        }
        c_api_module_state(_py)
            .state_registry
            .by_def
            .get(&module_def_ptr)
            .and_then(|entry| entry.module_bits)
            .unwrap_or(0)
    })
}

/// The existing extension registry owns first-init/reload admission. A
/// returned legacy snapshot is independently owned; repeatable imports have
/// no snapshot but retain identity after PyState_RemoveModule.
pub(crate) fn module_extension_import(
    py: &PyToken<'_>,
    identity: &ExtensionImportIdentity,
) -> Option<(usize, Option<u64>)> {
    let state = c_api_module_state(py);
    for (&def, entry) in &state.state_registry.by_def {
        if entry.imports.contains(identity) {
            let snapshot = entry.legacy.as_ref().map(|snapshot| {
                inc_ref_bits(py, snapshot.dict_bits);
                snapshot.dict_bits
            });
            return Some((def, snapshot));
        }
    }
    None
}

/// CPython legacy snapshot reimports are ordinary fresh modules with no md_def.
/// Their loader execution is complete, even after their PyState entry changes.
pub(crate) fn module_mark_legacy_reimport(py: &PyToken<'_>, module_bits: u64) {
    let ptr = obj_from_bits(module_bits).as_ptr().expect("fresh module");
    let mut state = c_api_module_state(py);
    let metadata = state.metadata.entry(module_ptr_key(ptr)).or_default();
    if metadata.module_def_ptr == 0 {
        metadata.exec_started = true;
    }
}

pub(crate) fn molt_module_state_remove_attached_body(
    _py: &crate::PyToken<'_>,
    module_def_ptr: usize,
) -> i32 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        if module_def_ptr == 0 {
            return raise_i32(
                _py,
                BuiltinExc::TypeError,
                "module definition pointer must not be NULL",
            );
        }
        let Some(bits) = c_api_module_state_registry_remove_def(_py, module_def_ptr) else {
            return raise_i32(
                _py,
                BuiltinExc::RuntimeError,
                "module definition was not registered",
            );
        };
        if !obj_from_bits(bits).is_none() {
            dec_ref_bits(_py, bits);
        }
        0
    })
}

pub(crate) fn molt_module_add_object_attached_body(
    _py: &crate::PyToken<'_>,
    module_bits: MoltHandle,
    name_bits: MoltHandle,
    value_bits: MoltHandle,
) -> i32 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        module_add_object_impl(_py, module_bits, name_bits, value_bits)
    })
}

pub(crate) unsafe fn molt_module_add_object_bytes_attached_body(
    _py: &crate::PyToken<'_>,
    module_bits: MoltHandle,
    name_ptr: *const u8,
    name_len: u64,
    value_bits: MoltHandle,
) -> i32 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let Some(name_bytes) = (unsafe { bytes_slice_from_raw(name_ptr, name_len) }) else {
            return raise_i32(
                _py,
                BuiltinExc::TypeError,
                "module attribute name pointer cannot be null when len > 0",
            );
        };
        let Some(name_bits) = crate::builtins::attr::dynamic_attr_name_bits(_py, name_bytes) else {
            if exception_pending(_py) {
                return -1;
            }
            return raise_i32(
                _py,
                BuiltinExc::RuntimeError,
                "failed to intern module attribute name",
            );
        };
        let rc = module_add_object_impl(_py, module_bits, name_bits, value_bits);
        dec_ref_bits(_py, name_bits);
        rc
    })
}

pub(crate) fn molt_module_get_object_attached_body(
    _py: &crate::PyToken<'_>,
    module_bits: MoltHandle,
    name_bits: MoltHandle,
) -> MoltHandle {
    crate::with_attached_entry_nopanic!(_py, _py, {
        module_get_object_impl(_py, module_bits, name_bits)
    })
}

pub(crate) unsafe fn molt_module_get_object_bytes_attached_body(
    _py: &crate::PyToken<'_>,
    module_bits: MoltHandle,
    name_ptr: *const u8,
    name_len: u64,
) -> MoltHandle {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let Some(name_bytes) = (unsafe { bytes_slice_from_raw(name_ptr, name_len) }) else {
            return raise_exception::<u64>(
                _py,
                BuiltinExc::TypeError,
                "module attribute name pointer cannot be null when len > 0",
            );
        };
        let Some(name_bits) = crate::builtins::attr::dynamic_attr_name_bits(_py, name_bytes) else {
            if exception_pending(_py) {
                return none_bits();
            }
            return raise_exception::<u64>(
                _py,
                BuiltinExc::RuntimeError,
                "failed to intern module attribute name",
            );
        };
        let out = module_get_object_impl(_py, module_bits, name_bits);
        dec_ref_bits(_py, name_bits);
        out
    })
}

pub(crate) fn molt_module_add_type_attached_body(
    _py: &crate::PyToken<'_>,
    module_bits: MoltHandle,
    type_bits: MoltHandle,
) -> i32 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        if require_type_handle(_py, type_bits).is_err() {
            return -1;
        }
        let type_name_bits = unsafe {
            molt_object_getattr_bytes_attached_body(
                _py,
                type_bits,
                b"__name__".as_ptr(),
                b"__name__".len() as u64,
            )
        };
        if exception_pending(_py) {
            if !obj_from_bits(type_name_bits).is_none() {
                dec_ref_bits(_py, type_name_bits);
            }
            return -1;
        }
        let rc = module_add_object_impl(_py, module_bits, type_name_bits, type_bits);
        if !obj_from_bits(type_name_bits).is_none() {
            dec_ref_bits(_py, type_name_bits);
        }
        rc
    })
}

pub(crate) fn molt_module_add_int_constant_attached_body(
    _py: &crate::PyToken<'_>,
    module_bits: MoltHandle,
    name_bits: MoltHandle,
    value: i64,
) -> i32 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        // Full-range: a module int constant outside the 47-bit inline window
        // must become a heap BigInt, not a truncated inline box.
        module_add_object_impl(
            _py,
            module_bits,
            name_bits,
            crate::builtins::numbers::int_bits_from_i128(_py, value as i128),
        )
    })
}

pub(crate) unsafe fn molt_module_add_string_constant_attached_body(
    _py: &crate::PyToken<'_>,
    module_bits: MoltHandle,
    name_bits: MoltHandle,
    value_ptr: *const u8,
    value_len: u64,
) -> i32 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let Some(value_bytes) = (unsafe { bytes_slice_from_raw(value_ptr, value_len) }) else {
            return raise_i32(
                _py,
                BuiltinExc::TypeError,
                "string constant pointer cannot be null when len > 0",
            );
        };
        let string_ptr = alloc_string(_py, value_bytes);
        if string_ptr.is_null() {
            return -1;
        }
        let string_bits = MoltObject::from_ptr(string_ptr).bits();
        let rc = module_add_object_impl(_py, module_bits, name_bits, string_bits);
        dec_ref_bits(_py, string_bits);
        rc
    })
}

pub(crate) fn molt_capi_method_dispatch_attached_body(
    _py: &crate::PyToken<'_>,
    closure_bits: MoltHandle,
    args_tuple_bits: MoltHandle,
    kwargs_bits: MoltHandle,
) -> MoltHandle {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let (self_bits, flags, callback_target) =
            match c_api_method_decode_closure(_py, closure_bits) {
                Ok(value) => value,
                Err(bits) => return bits,
            };
        let args_ptr = match c_api_method_require_tuple(_py, args_tuple_bits) {
            Ok(ptr) => ptr,
            Err(bits) => return bits,
        };
        let Some(args_vec) = (unsafe {
            crate::object::seq_access::snapshot(
                _py,
                args_ptr,
                "C-API callback argument snapshot allocation failed",
            )
        }) else {
            return none_bits();
        };
        let dynamic_self = obj_from_bits(self_bits).is_none();
        let callback_self_bits = if dynamic_self {
            if args_vec.is_empty() {
                return raise_exception::<u64>(
                    _py,
                    BuiltinExc::TypeError,
                    "C-API method requires a bound self/cls argument",
                );
            }
            args_vec[0]
        } else {
            self_bits
        };
        let kwargs_present = match c_api_method_kwargs_present(_py, kwargs_bits) {
            Ok(value) => value,
            Err(bits) => return bits,
        };
        let kwargs_for_callback = if kwargs_bits == 0 || obj_from_bits(kwargs_bits).is_none() {
            0
        } else {
            kwargs_bits
        };
        let mut callback_args_owner_bits = 0u64;
        let result = unsafe {
            match flags {
                C_API_METH_VARARGS => {
                    if kwargs_present {
                        return raise_exception::<u64>(
                            _py,
                            BuiltinExc::TypeError,
                            "C-API method does not accept keyword arguments",
                        );
                    }
                    let callback_args_bits = if dynamic_self {
                        let tail_ptr = alloc_tuple(_py, &args_vec[1..]);
                        if tail_ptr.is_null() {
                            return none_bits();
                        }
                        callback_args_owner_bits = MoltObject::from_ptr(tail_ptr).bits();
                        callback_args_owner_bits
                    } else {
                        args_tuple_bits
                    };
                    // SAFETY: `fn_ptr` is a C-API METH_VARARGS callback registered via the
                    // extension module. The method flags guarantee a (self, args) -> obj signature.
                    let func: extern "C" fn(u64, u64) -> u64 = std::mem::transmute(callback_target);
                    func(callback_self_bits, callback_args_bits)
                }
                C_API_METH_VARARGS_KEYWORDS => {
                    let callback_args_bits = if dynamic_self {
                        let tail_ptr = alloc_tuple(_py, &args_vec[1..]);
                        if tail_ptr.is_null() {
                            return none_bits();
                        }
                        callback_args_owner_bits = MoltObject::from_ptr(tail_ptr).bits();
                        callback_args_owner_bits
                    } else {
                        args_tuple_bits
                    };
                    // SAFETY: `fn_ptr` is a C-API METH_VARARGS|METH_KEYWORDS callback. The method
                    // flags guarantee a (self, args, kwargs) -> obj signature. UB if fn_ptr is invalid.
                    let func: extern "C" fn(u64, u64, u64) -> u64 =
                        std::mem::transmute(callback_target);
                    func(callback_self_bits, callback_args_bits, kwargs_for_callback)
                }
                C_API_METH_NOARGS => {
                    if kwargs_present {
                        return raise_exception::<u64>(
                            _py,
                            BuiltinExc::TypeError,
                            "C-API noargs method does not accept keyword arguments",
                        );
                    }
                    let expected = if dynamic_self { 1 } else { 0 };
                    if c_api_method_tuple_len(_py, args_ptr) != expected {
                        return raise_exception::<u64>(
                            _py,
                            BuiltinExc::TypeError,
                            "C-API noargs method expects no positional arguments",
                        );
                    }
                    // SAFETY: `fn_ptr` is a C-API METH_NOARGS callback. The method flags guarantee
                    // a (self, null) -> obj signature. Arg count validated above. UB if fn_ptr is invalid.
                    let func: extern "C" fn(u64, u64) -> u64 = std::mem::transmute(callback_target);
                    func(callback_self_bits, 0)
                }
                C_API_METH_O => {
                    if kwargs_present {
                        return raise_exception::<u64>(
                            _py,
                            BuiltinExc::TypeError,
                            "C-API METH_O method does not accept keyword arguments",
                        );
                    }
                    let expected = if dynamic_self { 2 } else { 1 };
                    if c_api_method_tuple_len(_py, args_ptr) != expected {
                        return raise_exception::<u64>(
                            _py,
                            BuiltinExc::TypeError,
                            "C-API METH_O method expects exactly one argument",
                        );
                    }
                    let arg0_bits = if dynamic_self {
                        args_vec[1]
                    } else {
                        args_vec[0]
                    };
                    // SAFETY: `fn_ptr` is a C-API METH_O callback. The method flags guarantee
                    // a (self, arg) -> obj signature. Arg count validated above. UB if fn_ptr is invalid.
                    let func: extern "C" fn(u64, u64) -> u64 = std::mem::transmute(callback_target);
                    func(callback_self_bits, arg0_bits)
                }
                _ => {
                    return raise_exception::<u64>(
                        _py,
                        BuiltinExc::TypeError,
                        "unsupported C-API method flags",
                    );
                }
            }
        };
        if callback_args_owner_bits != 0 && result == callback_args_owner_bits {
            inc_ref_bits(_py, result);
        }
        if callback_args_owner_bits != 0 {
            dec_ref_bits(_py, callback_args_owner_bits);
        }
        if result == 0 {
            if exception_pending(_py) {
                return none_bits();
            }
            return raise_exception::<u64>(
                _py,
                BuiltinExc::RuntimeError,
                "C-API method returned NULL without setting an exception",
            );
        }
        result
    })
}

#[allow(
    clippy::too_many_arguments,
    reason = "the body takes the intrinsic ABI's parameters one for one"
)]
pub(crate) unsafe fn molt_cfunction_create_bytes_attached_body(
    _py: &crate::PyToken<'_>,
    self_bits: MoltHandle,
    name_ptr: *const u8,
    name_len: u64,
    method_ptr: Option<extern "C" fn(u64, u64) -> u64>,
    method_flags: u32,
    doc_ptr: *const u8,
    doc_len: u64,
) -> MoltHandle {
    crate::with_attached_entry_nopanic!(_py, _py, {
        if method_flags == C_API_METH_VARARGS_KEYWORDS {
            return raise_exception::<u64>(
                _py,
                BuiltinExc::TypeError,
                "METH_KEYWORDS callbacks must use molt_cfunction_create_keywords_bytes",
            );
        }
        let Some(name_bytes) = (unsafe { bytes_slice_from_raw(name_ptr, name_len) }) else {
            return raise_exception::<u64>(
                _py,
                BuiltinExc::TypeError,
                "method name pointer cannot be null when len > 0",
            );
        };
        let doc_bytes = if doc_ptr.is_null() && doc_len == 0 {
            None
        } else {
            let Some(bytes) = (unsafe { bytes_slice_from_raw(doc_ptr, doc_len) }) else {
                return raise_exception::<u64>(
                    _py,
                    BuiltinExc::TypeError,
                    "method doc pointer cannot be null when len > 0",
                );
            };
            Some(bytes)
        };
        match c_api_method_build_function(
            _py,
            self_bits,
            name_bytes,
            method_ptr.map_or(std::ptr::null(), |func| func as *const ()),
            method_flags,
            doc_bytes,
        ) {
            Ok(bits) => bits,
            Err(_) => none_bits(),
        }
    })
}

#[allow(
    clippy::too_many_arguments,
    reason = "the body takes the intrinsic ABI's parameters one for one"
)]
pub(crate) unsafe fn molt_cfunction_create_keywords_bytes_attached_body(
    _py: &crate::PyToken<'_>,
    self_bits: MoltHandle,
    name_ptr: *const u8,
    name_len: u64,
    method_ptr: Option<extern "C" fn(u64, u64, u64) -> u64>,
    method_flags: u32,
    doc_ptr: *const u8,
    doc_len: u64,
) -> MoltHandle {
    crate::with_attached_entry_nopanic!(_py, _py, {
        if method_flags != C_API_METH_VARARGS_KEYWORDS {
            return raise_exception::<u64>(
                _py,
                BuiltinExc::TypeError,
                "keywords callback requires METH_VARARGS | METH_KEYWORDS",
            );
        }
        let Some(name_bytes) = (unsafe { bytes_slice_from_raw(name_ptr, name_len) }) else {
            return raise_exception::<u64>(
                _py,
                BuiltinExc::TypeError,
                "method name pointer cannot be null when len > 0",
            );
        };
        let doc_bytes = if doc_ptr.is_null() && doc_len == 0 {
            None
        } else {
            let Some(bytes) = (unsafe { bytes_slice_from_raw(doc_ptr, doc_len) }) else {
                return raise_exception::<u64>(
                    _py,
                    BuiltinExc::TypeError,
                    "method doc pointer cannot be null when len > 0",
                );
            };
            Some(bytes)
        };
        match c_api_method_build_function(
            _py,
            self_bits,
            name_bytes,
            method_ptr.map_or(std::ptr::null(), |func| func as *const ()),
            method_flags,
            doc_bytes,
        ) {
            Ok(bits) => bits,
            Err(_) => none_bits(),
        }
    })
}

#[allow(
    clippy::too_many_arguments,
    reason = "the body takes the intrinsic ABI's parameters one for one"
)]
pub(crate) unsafe fn molt_module_add_cfunction_bytes_attached_body(
    _py: &crate::PyToken<'_>,
    module_bits: MoltHandle,
    name_ptr: *const u8,
    name_len: u64,
    method_ptr: Option<extern "C" fn(u64, u64) -> u64>,
    method_flags: u32,
    doc_ptr: *const u8,
    doc_len: u64,
) -> i32 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        if method_flags == C_API_METH_VARARGS_KEYWORDS {
            return raise_i32(
                _py,
                BuiltinExc::TypeError,
                "METH_KEYWORDS callbacks must use molt_module_add_cfunction_keywords_bytes",
            );
        }
        let Some(name_bytes) = (unsafe { bytes_slice_from_raw(name_ptr, name_len) }) else {
            return raise_i32(
                _py,
                BuiltinExc::TypeError,
                "method name pointer cannot be null when len > 0",
            );
        };
        if require_module_handle(_py, module_bits).is_err() {
            return -1;
        }
        let doc_bytes = if doc_ptr.is_null() && doc_len == 0 {
            None
        } else {
            let Some(bytes) = (unsafe { bytes_slice_from_raw(doc_ptr, doc_len) }) else {
                return raise_i32(
                    _py,
                    BuiltinExc::TypeError,
                    "method doc pointer cannot be null when len > 0",
                );
            };
            Some(bytes)
        };
        let func_bits = match c_api_method_build_function(
            _py,
            module_bits,
            name_bytes,
            method_ptr.map_or(std::ptr::null(), |func| func as *const ()),
            method_flags,
            doc_bytes,
        ) {
            Ok(bits) => bits,
            Err(code) => return code,
        };
        let name_ptr_obj = alloc_string(_py, name_bytes);
        if name_ptr_obj.is_null() {
            dec_ref_bits(_py, func_bits);
            return -1;
        }
        let name_bits = MoltObject::from_ptr(name_ptr_obj).bits();
        let module_name_bits = unsafe {
            molt_object_getattr_bytes_attached_body(
                _py,
                module_bits,
                b"__name__".as_ptr(),
                b"__name__".len() as u64,
            )
        };
        if !obj_from_bits(module_name_bits).is_none() && !exception_pending(_py) {
            let _ = c_api_method_set_attr(
                _py,
                func_bits,
                crate::NameId::DunderModule,
                module_name_bits,
            );
            dec_ref_bits(_py, module_name_bits);
            if exception_pending(_py) {
                dec_ref_bits(_py, func_bits);
                dec_ref_bits(_py, name_bits);
                return -1;
            }
        } else if exception_pending(_py) {
            let _ = molt_exception_clear_attached_body(_py);
        }
        let rc = module_add_object_impl(_py, module_bits, name_bits, func_bits);
        dec_ref_bits(_py, func_bits);
        dec_ref_bits(_py, name_bits);
        rc
    })
}

#[allow(
    clippy::too_many_arguments,
    reason = "the body takes the intrinsic ABI's parameters one for one"
)]
pub(crate) unsafe fn molt_module_add_cfunction_keywords_bytes_attached_body(
    _py: &crate::PyToken<'_>,
    module_bits: MoltHandle,
    name_ptr: *const u8,
    name_len: u64,
    method_ptr: Option<extern "C" fn(u64, u64, u64) -> u64>,
    method_flags: u32,
    doc_ptr: *const u8,
    doc_len: u64,
) -> i32 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        if method_flags != C_API_METH_VARARGS_KEYWORDS {
            return raise_i32(
                _py,
                BuiltinExc::TypeError,
                "keywords callback requires METH_VARARGS | METH_KEYWORDS",
            );
        }
        let Some(name_bytes) = (unsafe { bytes_slice_from_raw(name_ptr, name_len) }) else {
            return raise_i32(
                _py,
                BuiltinExc::TypeError,
                "method name pointer cannot be null when len > 0",
            );
        };
        if require_module_handle(_py, module_bits).is_err() {
            return -1;
        }
        let doc_bytes = if doc_ptr.is_null() && doc_len == 0 {
            None
        } else {
            let Some(bytes) = (unsafe { bytes_slice_from_raw(doc_ptr, doc_len) }) else {
                return raise_i32(
                    _py,
                    BuiltinExc::TypeError,
                    "method doc pointer cannot be null when len > 0",
                );
            };
            Some(bytes)
        };
        let func_bits = match c_api_method_build_function(
            _py,
            module_bits,
            name_bytes,
            method_ptr.map_or(std::ptr::null(), |func| func as *const ()),
            method_flags,
            doc_bytes,
        ) {
            Ok(bits) => bits,
            Err(code) => return code,
        };
        let name_ptr_obj = alloc_string(_py, name_bytes);
        if name_ptr_obj.is_null() {
            dec_ref_bits(_py, func_bits);
            return -1;
        }
        let name_bits = MoltObject::from_ptr(name_ptr_obj).bits();
        let module_name_bits = unsafe {
            molt_object_getattr_bytes_attached_body(
                _py,
                module_bits,
                b"__name__".as_ptr(),
                b"__name__".len() as u64,
            )
        };
        if !obj_from_bits(module_name_bits).is_none() && !exception_pending(_py) {
            let _ = c_api_method_set_attr(
                _py,
                func_bits,
                crate::NameId::DunderModule,
                module_name_bits,
            );
            dec_ref_bits(_py, module_name_bits);
            if exception_pending(_py) {
                dec_ref_bits(_py, func_bits);
                dec_ref_bits(_py, name_bits);
                return -1;
            }
        } else if exception_pending(_py) {
            let _ = molt_exception_clear_attached_body(_py);
        }
        let rc = module_add_object_impl(_py, module_bits, name_bits, func_bits);
        dec_ref_bits(_py, func_bits);
        dec_ref_bits(_py, name_bits);
        rc
    })
}

pub(crate) fn molt_number_add_attached_body(
    _py: &crate::PyToken<'_>,
    a_bits: MoltHandle,
    b_bits: MoltHandle,
) -> MoltHandle {
    molt_add_attached_body(_py, a_bits, b_bits)
}

pub(crate) fn molt_number_sub_attached_body(
    _py: &crate::PyToken<'_>,
    a_bits: MoltHandle,
    b_bits: MoltHandle,
) -> MoltHandle {
    molt_sub_attached_body(_py, a_bits, b_bits)
}

pub(crate) fn molt_number_mul_attached_body(
    _py: &crate::PyToken<'_>,
    a_bits: MoltHandle,
    b_bits: MoltHandle,
) -> MoltHandle {
    molt_mul_attached_body(_py, a_bits, b_bits)
}

pub(crate) fn molt_number_truediv_attached_body(
    _py: &crate::PyToken<'_>,
    a_bits: MoltHandle,
    b_bits: MoltHandle,
) -> MoltHandle {
    molt_div_attached_body(_py, a_bits, b_bits)
}

pub(crate) fn molt_number_floordiv_attached_body(
    _py: &crate::PyToken<'_>,
    a_bits: MoltHandle,
    b_bits: MoltHandle,
) -> MoltHandle {
    molt_floordiv_attached_body(_py, a_bits, b_bits)
}

pub(crate) fn molt_number_long_attached_body(
    _py: &crate::PyToken<'_>,
    obj_bits: MoltHandle,
) -> MoltHandle {
    molt_int_from_obj_attached_body(_py, obj_bits, none_bits(), 0)
}

pub(crate) fn molt_number_float_attached_body(
    _py: &crate::PyToken<'_>,
    obj_bits: MoltHandle,
) -> MoltHandle {
    molt_float_from_obj_attached_body(_py, obj_bits)
}

pub(crate) fn molt_sequence_length_attached_body(
    _py: &crate::PyToken<'_>,
    seq_bits: MoltHandle,
) -> i64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let len_bits = molt_len_attached_body(_py, seq_bits);
        if exception_pending(_py) {
            return -1;
        }
        let out = len_bits_to_i64(_py, len_bits);
        dec_ref_bits(_py, len_bits);
        out
    })
}

pub(crate) fn molt_sequence_getitem_attached_body(
    _py: &crate::PyToken<'_>,
    seq_bits: MoltHandle,
    key_bits: MoltHandle,
) -> MoltHandle {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let index = index_i64_from_obj(_py, key_bits, "sequence index must be an integer");
        if exception_pending(_py) {
            return MoltObject::none().bits();
        }
        crate::object::sequence_index::sequence_item_at_index(_py, seq_bits, index)
    })
}

pub(crate) fn molt_sequence_setitem_attached_body(
    _py: &crate::PyToken<'_>,
    seq_bits: MoltHandle,
    key_bits: MoltHandle,
    val_bits: MoltHandle,
) -> i32 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let _ = molt_setitem_method_attached_body(_py, seq_bits, key_bits, val_bits);
        if exception_pending(_py) { -1 } else { 0 }
    })
}

pub(crate) fn molt_mapping_getitem_attached_body(
    _py: &crate::PyToken<'_>,
    mapping_bits: MoltHandle,
    key_bits: MoltHandle,
) -> MoltHandle {
    molt_getitem_method_attached_body(_py, mapping_bits, key_bits)
}

pub(crate) fn molt_mapping_setitem_attached_body(
    _py: &crate::PyToken<'_>,
    mapping_bits: MoltHandle,
    key_bits: MoltHandle,
    val_bits: MoltHandle,
) -> i32 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let _ = molt_setitem_method_attached_body(_py, mapping_bits, key_bits, val_bits);
        if exception_pending(_py) { -1 } else { 0 }
    })
}

pub(crate) fn molt_mapping_length_attached_body(
    _py: &crate::PyToken<'_>,
    mapping_bits: MoltHandle,
) -> i64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let len_bits = molt_len_attached_body(_py, mapping_bits);
        if exception_pending(_py) {
            return -1;
        }
        let out = len_bits_to_i64(_py, len_bits);
        dec_ref_bits(_py, len_bits);
        out
    })
}

pub(crate) fn molt_mapping_keys_attached_body(
    _py: &crate::PyToken<'_>,
    mapping_bits: MoltHandle,
) -> MoltHandle {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let keys_method_bits = unsafe {
            molt_object_getattr_bytes_attached_body(_py, mapping_bits, b"keys".as_ptr(), 4)
        };
        if exception_pending(_py) {
            if !obj_from_bits(keys_method_bits).is_none() {
                dec_ref_bits(_py, keys_method_bits);
            }
            return none_bits();
        }
        let out = molt_object_call_attached_body(_py, keys_method_bits, none_bits(), none_bits());
        if !obj_from_bits(keys_method_bits).is_none() {
            dec_ref_bits(_py, keys_method_bits);
        }
        if exception_pending(_py) {
            if !obj_from_bits(out).is_none() {
                dec_ref_bits(_py, out);
            }
            return none_bits();
        }
        out
    })
}

pub(crate) unsafe fn molt_tuple_from_array_attached_body(
    _py: &crate::PyToken<'_>,
    items: *const MoltHandle,
    len: u64,
) -> MoltHandle {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let Some(elems) = (unsafe { handles_slice_from_raw(items, len) }) else {
            return raise_exception::<u64>(
                _py,
                BuiltinExc::TypeError,
                "tuple source pointer cannot be null when len > 0",
            );
        };
        let ptr = alloc_tuple(_py, elems);
        if ptr.is_null() {
            return none_bits();
        }
        MoltObject::from_ptr(ptr).bits()
    })
}

pub(crate) unsafe fn molt_list_from_array_attached_body(
    _py: &crate::PyToken<'_>,
    items: *const MoltHandle,
    len: u64,
) -> MoltHandle {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let Some(elems) = (unsafe { handles_slice_from_raw(items, len) }) else {
            return raise_exception::<u64>(
                _py,
                BuiltinExc::TypeError,
                "list source pointer cannot be null when len > 0",
            );
        };
        let ptr = alloc_list(_py, elems);
        if ptr.is_null() {
            return none_bits();
        }
        MoltObject::from_ptr(ptr).bits()
    })
}

pub(crate) unsafe fn molt_dict_from_pairs_attached_body(
    _py: &crate::PyToken<'_>,
    keys: *const MoltHandle,
    values: *const MoltHandle,
    len: u64,
) -> MoltHandle {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let Some(key_slice) = (unsafe { handles_slice_from_raw(keys, len) }) else {
            return raise_exception::<u64>(
                _py,
                BuiltinExc::TypeError,
                "dict key pointer cannot be null when len > 0",
            );
        };
        let Some(value_slice) = (unsafe { handles_slice_from_raw(values, len) }) else {
            return raise_exception::<u64>(
                _py,
                BuiltinExc::TypeError,
                "dict value pointer cannot be null when len > 0",
            );
        };
        let ptr = crate::object::builders::alloc_dict_from_items(
            _py,
            key_slice.len(),
            crate::object::builders::DictItems::Split {
                keys: key_slice,
                values: value_slice,
            },
        );
        if ptr.is_null() {
            return none_bits();
        }
        MoltObject::from_ptr(ptr).bits()
    })
}

pub(crate) unsafe fn molt_buffer_acquire_attached_body(
    _py: &crate::PyToken<'_>,
    obj_bits: MoltHandle,
    out_view: *mut MoltBufferView,
) -> i32 {
    crate::with_attached_entry_nopanic!(_py, py, {
        if crate::object::buffer_exports::is_exact_builtin_storage(py, obj_bits)
            || crate::obj_from_bits(obj_bits)
                .as_ptr()
                .is_some_and(|pointer| unsafe {
                    crate::object_type_id(pointer) == crate::TYPE_ID_NATIVE_HANDLE
                        && crate::builtins::array_mod::array_supports_buffer(py, obj_bits)
                })
        {
            return unsafe { acquire_physical_buffer(obj_bits, out_view) };
        }
        // The transport API requests a complete readonly descriptor. Its
        // memoryview retains the one public-protocol lease; the physical leaf
        // below only pins that already acquired storage.
        let view = crate::object::ops_memoryview::molt_memoryview_new_attached_body(_py, obj_bits);
        if crate::exception_pending(py) {
            crate::dec_ref_bits(py, view);
            return -1;
        }
        let status = unsafe { acquire_physical_buffer(view, out_view) };
        crate::dec_ref_bits(py, view);
        status
    })
}

pub(crate) unsafe fn acquire_physical_buffer(
    obj_bits: MoltHandle,
    out_view: *mut MoltBufferView,
) -> i32 {
    crate::with_gil_entry_nopanic!(_py, {
        if out_view.is_null() {
            return raise_i32(_py, BuiltinExc::TypeError, "out_view cannot be null");
        }
        let owner_bits = match crate::object::buffer_exports::acquire_owner(_py, obj_bits) {
            Ok(owner_bits) => owner_bits,
            Err(()) => return -1,
        };
        // Pin before describing storage: creating an array lease can allocate
        // and re-enter finalizers. Describe that exact pinned cell, not a second
        // lookup of an object's possibly changed array handle.
        let mut export = MoltBufferView::default();
        let source = if owner_bits != 0 {
            owner_bits
        } else {
            obj_bits
        };
        if unsafe {
            molt_buffer_export_attached_body(_py, source, &mut export as *mut MoltBufferView)
        } != 0
        {
            crate::object::buffer_exports::release_owner(_py, owner_bits);
            return -1;
        }
        if owner_bits != obj_bits {
            export.base = obj_bits;
        }
        if export.base != 0 && export.base != owner_bits {
            inc_ref_bits(_py, export.base);
        }
        unsafe {
            export.owner = owner_bits;
            *out_view = export;
        }
        0
    })
}

pub(crate) unsafe fn molt_buffer_release_attached_body(
    _py: &crate::PyToken<'_>,
    view: *mut MoltBufferView,
) -> i32 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        if view.is_null() {
            return -1;
        }
        unsafe {
            let owner = (*view).owner;
            let base = (*view).base;
            (*view).data = std::ptr::null_mut();
            (*view).len = 0;
            (*view).backing_capacity = 0;
            (*view).readonly = 1;
            (*view).ndim = 1;
            (*view).itemsize = 1;
            (*view).offset = 0;
            (*view).owner = 0;
            (*view).base = 0;
            (*view).shape = [0; MOLT_BUFFER_MAX_NDIM];
            (*view).strides = [0; MOLT_BUFFER_MAX_NDIM];
            (*view).format = [0; MOLT_BUFFER_FORMAT_CAP];
            (*view).format[0] = b'B';
            // Invalidate first, then discharge exactly one counted owner and
            // the distinct descriptor base edge. Repeated release is inert.
            crate::object::buffer_exports::release_owner(_py, owner);
            if owner != 0 && base != 0 && base != owner {
                dec_ref_bits(_py, base);
            }
        }
        0
    })
}

pub(crate) fn molt_memoryview_check_attached_body(
    _py: &crate::PyToken<'_>,
    obj_bits: MoltHandle,
) -> i32 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let Some(ptr) = obj_from_bits(obj_bits).as_ptr() else {
            return 0;
        };
        unsafe { (object_type_id(ptr) == TYPE_ID_MEMORYVIEW) as i32 }
    })
}

pub(crate) unsafe fn molt_memoryview_from_buffer_attached_body(
    _py: &crate::PyToken<'_>,
    view: *const MoltBufferView,
) -> MoltHandle {
    crate::with_attached_entry_nopanic!(_py, _py, {
        if view.is_null() {
            return raise_exception::<u64>(
                _py,
                BuiltinExc::TypeError,
                "buffer view cannot be null",
            );
        }
        // Never retain a borrowed C descriptor across allocation/reentry.
        let mut view = unsafe { *view };
        if view.data.is_null() && view.len != 0 {
            return raise_exception::<u64>(
                _py,
                BuiltinExc::BufferError,
                "buffer descriptor has no data pointer",
            );
        }
        if view.ndim as usize > MOLT_BUFFER_MAX_NDIM {
            return raise_exception::<u64>(
                _py,
                BuiltinExc::BufferError,
                "buffer ndim exceeds Molt limit",
            );
        }
        if view.itemsize == 0 {
            return raise_exception::<u64>(
                _py,
                BuiltinExc::BufferError,
                "buffer itemsize cannot be zero",
            );
        }
        let Some(readonly) = buffer_readonly_from_flag(view.readonly) else {
            return raise_exception::<u64>(
                _py,
                BuiltinExc::BufferError,
                "buffer readonly flag must be 0 or 1",
            );
        };
        let Ok(backing_capacity) = usize::try_from(view.backing_capacity) else {
            return raise_exception::<u64>(
                _py,
                BuiltinExc::BufferError,
                "buffer backing capacity exceeds Molt limit",
            );
        };
        let Ok(itemsize) = usize::try_from(view.itemsize) else {
            return raise_exception::<u64>(
                _py,
                BuiltinExc::BufferError,
                "buffer itemsize exceeds the active address space",
            );
        };

        let mut native_lease = None;
        let mut source_pin = None;
        let mut source_kind = crate::object::MemoryViewKind::Ordinary;
        let mut derived_owner = None;
        let mut source_span = None;
        let mut source_format = None;
        // Every managed exporter supplies the same geometry and permission
        // authority. A descriptor cannot grant write access that its source
        // storage did not grant, including immutable bytes roots.
        let source_owner = if view.owner != 0 {
            view.owner
        } else {
            view.base
        };
        if source_owner != 0 {
            let source_is_memoryview = obj_from_bits(source_owner)
                .as_ptr()
                .is_some_and(|ptr| unsafe { object_type_id(ptr) == TYPE_ID_MEMORYVIEW });
            if source_is_memoryview
                && !unsafe {
                    crate::object::memoryview::require_exportable(
                        _py,
                        obj_from_bits(source_owner).as_ptr().unwrap(),
                    )
                }
            {
                return none_bits();
            }
            let source_storage = match unsafe {
                crate::object::memoryview::TypedStridedStorage::from_object_bits(source_owner)
            } {
                Ok(storage) => storage,
                Err(crate::object::memoryview::TypedStridedStorageError::ReleasedMemoryView) => {
                    return raise_released_memoryview(_py);
                }
                Err(_) => match crate::builtins::array_mod::array_storage_from_object_bits(
                    _py,
                    source_owner,
                ) {
                    Ok(storage) => storage,
                    Err(_) => {
                        if exception_pending(_py) {
                            return none_bits();
                        }
                        return raise_exception(
                            _py,
                            BuiltinExc::BufferError,
                            "invalid source buffer",
                        );
                    }
                },
            };
            let low = source_storage
                .data
                .addr()
                .checked_add_signed(source_storage.min_offset);
            let high = source_storage
                .data
                .addr()
                .checked_add_signed(source_storage.max_end_offset);
            let origin = usize::try_from(source_storage.offset)
                .ok()
                .and_then(|offset| source_storage.data.addr().checked_sub(offset));
            let (Some(low), Some(high), Some(origin)) = (low, high, origin) else {
                return raise_exception(
                    _py,
                    BuiltinExc::BufferError,
                    "source buffer span overflow",
                );
            };
            source_span = Some((low, high, origin, source_storage.readonly));
            if source_is_memoryview {
                let Some(format_ptr) = obj_from_bits(source_storage.format_bits).as_ptr() else {
                    return raise_exception(
                        _py,
                        BuiltinExc::SystemError,
                        "source memoryview has no format",
                    );
                };
                source_format = Some(
                    unsafe {
                        std::slice::from_raw_parts(
                            crate::string_bytes(format_ptr),
                            crate::string_len(format_ptr),
                        )
                    }
                    .to_vec(),
                );
                native_lease = source_storage.native_lease.clone();
                view.base = source_storage.base_bits;
                source_kind = source_storage.kind;
                derived_owner = Some(source_storage.owner_bits);
                source_pin = match crate::object::builders::PinnedMemoryViewStorage::new(
                    _py,
                    source_storage,
                ) {
                    Ok(pinned) => Some(pinned),
                    Err(()) => return none_bits(),
                };
            }
        }
        inc_ref_bits(_py, view.base);
        let _base = crate::object::builders::PtrDropGuard::new(
            _py,
            obj_from_bits(view.base)
                .as_ptr()
                .unwrap_or(std::ptr::null_mut()),
        );
        // Derived views retain the root exporter, not an export on the source
        // view. Pin the exact storage before format allocation can run Python.
        let owner = if view.owner == 0 {
            view.base
        } else {
            view.owner
        };
        // A managed source descriptor already supplied the canonical typed
        // owner, including callback scope and any real native alias lease.
        // Keep that pin across format allocation without re-admitting a source
        // that can be explicitly released by an allocation callback.
        let pinned = if source_pin.is_none() {
            match crate::object::buffer_exports::ScopedBufferExport::new(_py, owner) {
                Ok(pinned) => Some(pinned),
                Err(()) => return none_bits(),
            }
        } else {
            None
        };
        let owner = derived_owner.unwrap_or_else(|| pinned.as_ref().unwrap().owner_bits());
        let ndim = view.ndim as usize;
        let shape = view.shape[..ndim].to_vec();
        let strides = view.strides[..ndim].to_vec();
        let format_len = view
            .format
            .iter()
            .position(|&byte| byte == 0)
            .unwrap_or(MOLT_BUFFER_FORMAT_CAP)
            .max(1);
        let format_ptr = alloc_string(
            _py,
            source_format
                .as_deref()
                .unwrap_or(&view.format[..format_len]),
        );
        if format_ptr.is_null() {
            return none_bits();
        }
        let format_bits = MoltObject::from_ptr(format_ptr).bits();
        let storage = crate::object::memoryview::TypedStridedStorage::new(
            view.data,
            readonly,
            itemsize,
            view.offset,
            view.base,
            format_bits,
            shape,
            strides,
        )
        .map(|storage| {
            let mut storage = storage.with_owner(owner).with_native_lease(native_lease);
            storage.kind = source_kind;
            storage
        });
        let out_ptr = match storage {
            Some(storage) => {
                let Ok(logical_len) = u64::try_from(storage.len) else {
                    dec_ref_bits(_py, format_bits);
                    return raise_exception::<u64>(
                        _py,
                        BuiltinExc::BufferError,
                        "buffer logical length exceeds Molt limit",
                    );
                };

                let in_source_span = source_span.map(|(low, high, origin, source_readonly)| {
                    let first = storage.data.addr().checked_add_signed(storage.min_offset);
                    let last = storage.data.addr().checked_add_signed(storage.max_end_offset);
                    let candidate_origin = usize::try_from(storage.offset).ok()
                        .and_then(|offset| storage.data.addr().checked_sub(offset));
                    matches!((first, last), (Some(first), Some(last)) if first >= low && last <= high)
                        && candidate_origin == Some(origin) && (!source_readonly || readonly)
                });
                let valid = if let Some(in_bounds) = in_source_span {
                    in_bounds && storage.span_len <= backing_capacity && storage.offset >= 0
                } else {
                    storage.fits_in_backing_len(backing_capacity)
                };
                if logical_len == view.len && valid {
                    crate::object::builders::alloc_memoryview_from_storage(_py, storage)
                } else {
                    std::ptr::null_mut()
                }
            }
            None => std::ptr::null_mut(),
        };
        dec_ref_bits(_py, format_bits);
        if out_ptr.is_null() {
            if exception_pending(_py) {
                return none_bits();
            }
            return raise_exception::<u64>(
                _py,
                BuiltinExc::BufferError,
                "invalid buffer descriptor for memoryview",
            );
        }
        MoltObject::from_ptr(out_ptr).bits()
    })
}

pub(crate) unsafe fn molt_bytes_from_attached_body(
    _py: &crate::PyToken<'_>,
    data: *const u8,
    len: u64,
) -> MoltHandle {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let Some(bytes) = (unsafe { bytes_slice_from_raw(data, len) }) else {
            return raise_exception::<u64>(
                _py,
                BuiltinExc::TypeError,
                "bytes source pointer cannot be null when len > 0",
            );
        };
        let ptr = alloc_bytes(_py, bytes);
        if ptr.is_null() {
            return none_bits();
        }
        MoltObject::from_ptr(ptr).bits()
    })
}

pub(crate) unsafe fn molt_bytes_as_ptr_attached_body(
    _py: &crate::PyToken<'_>,
    bytes_bits: MoltHandle,
    out_len: *mut u64,
) -> *const u8 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let Some(ptr) = obj_from_bits(bytes_bits).as_ptr() else {
            raise_type_error_unless_pending(_py, "bytes object expected");
            return std::ptr::null();
        };
        unsafe {
            if object_type_id(ptr) != TYPE_ID_BYTES {
                raise_type_error_unless_pending(_py, "bytes object expected");
                return std::ptr::null();
            }
            if !out_len.is_null() {
                *out_len = bytes_len(ptr) as u64;
            }
            bytes_data(ptr)
        }
    })
}

pub(crate) unsafe fn molt_string_from_attached_body(
    _py: &crate::PyToken<'_>,
    data: *const u8,
    len: u64,
) -> MoltHandle {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let Some(bytes) = (unsafe { bytes_slice_from_raw(data, len) }) else {
            return raise_exception::<u64>(
                _py,
                BuiltinExc::TypeError,
                "string source pointer cannot be null when len > 0",
            );
        };
        let ptr = alloc_string(_py, bytes);
        if ptr.is_null() {
            return none_bits();
        }
        MoltObject::from_ptr(ptr).bits()
    })
}

pub(crate) unsafe fn molt_string_as_ptr_attached_body(
    _py: &crate::PyToken<'_>,
    string_bits: MoltHandle,
    out_len: *mut u64,
) -> *const u8 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let Some(ptr) = obj_from_bits(string_bits).as_ptr() else {
            raise_type_error_unless_pending(_py, "string object expected");
            return std::ptr::null();
        };
        unsafe {
            if object_type_id(ptr) != TYPE_ID_STRING {
                raise_type_error_unless_pending(_py, "string object expected");
                return std::ptr::null();
            }
            if !out_len.is_null() {
                *out_len = string_len(ptr) as u64;
            }
            string_bytes(ptr)
        }
    })
}

pub(crate) unsafe fn molt_bytearray_from_attached_body(
    _py: &crate::PyToken<'_>,
    data: *const u8,
    len: u64,
) -> MoltHandle {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let Some(bytes) = (unsafe { bytes_slice_from_raw(data, len) }) else {
            return raise_exception::<u64>(
                _py,
                BuiltinExc::TypeError,
                "bytearray source pointer cannot be null when len > 0",
            );
        };
        let ptr = alloc_bytearray(_py, bytes);
        if ptr.is_null() {
            return none_bits();
        }
        MoltObject::from_ptr(ptr).bits()
    })
}

pub(crate) unsafe fn molt_bytearray_as_ptr_attached_body(
    _py: &crate::PyToken<'_>,
    bytearray_bits: MoltHandle,
    out_len: *mut u64,
) -> *mut u8 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let Some(ptr) = obj_from_bits(bytearray_bits).as_ptr() else {
            raise_type_error_unless_pending(_py, "bytearray object expected");
            return std::ptr::null_mut();
        };
        unsafe {
            if object_type_id(ptr) != TYPE_ID_BYTEARRAY {
                raise_type_error_unless_pending(_py, "bytearray object expected");
                return std::ptr::null_mut();
            }
            let (data, len) = crate::object::buffer_exports::bytearray_data(ptr);
            if !out_len.is_null() {
                *out_len = len as u64;
            }
            data
        }
    })
}

// ---------------------------------------------------------------------------
// GIL release/re-acquire — resolved by molt-runtime-core's FFI declarations
// ---------------------------------------------------------------------------

/// Release the GIL and return an opaque token encoding the saved state.
///
/// The opaque token identifies this thread's exact saved custody frame. Its
/// matching restore consumes that frame once, in suspension order.
#[unsafe(no_mangle)]
pub extern "C" fn molt_gil_release_guard() -> u64 {
    #[cfg(not(target_arch = "wasm32"))]
    {
        crate::concurrency::GilReleaseGuard::suspend().into_encoded_state()
    }
    #[cfg(target_arch = "wasm32")]
    {
        // Single-threaded: no GIL state to save.
        0
    }
}

/// Re-acquire the GIL using the token returned by `molt_gil_release_guard`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn molt_gil_reacquire_guard(token: u64) {
    #[cfg(not(target_arch = "wasm32"))]
    {
        // SAFETY: this unsafe ABI requires the unmatched, same-thread token
        // returned by `molt_gil_release_guard` and consumes it exactly once.
        drop(unsafe { crate::concurrency::GilReleaseGuard::from_encoded_state(token) });
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = token; // Single-threaded: nothing to reacquire.
    }
}

include!("../attached_exports_generated/c_api/molt_api.rs");
