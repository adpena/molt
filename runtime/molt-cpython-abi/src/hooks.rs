//! Runtime hooks vtable — pluggable object allocators from `molt-lang-runtime`.
//!
//! `molt-lang-cpython-abi` cannot depend on `molt-lang-runtime` (that would
//! create a circular dependency). Instead, the runtime registers concrete
//! implementations at startup via [`try_set_runtime_hooks`].
//!
//! Every hook function uses `extern "C"` with stable wire types so the
//! registration call works across crate boundaries without monomorphisation.
//!
//! ## Handle encoding
//!
//! Value handles carry raw `MoltObject` bit patterns (QNAN-boxed), including
//! `0` for float +0.0. Typed handle results distinguish success, absence, and
//! failure by status, never by successful payload bits. Individual pointer-only
//! allocation hooks and optional container arguments document their own null
//! sentinels; those contracts do not apply to arbitrary value results.

use crate::abi_types::CGilState;
use molt_lang_obj_model::python_version::{PythonReleaseLevel, PythonVersionInfo};
use std::num::NonZeroU64;
use std::sync::OnceLock;

include!("runtime_hooks_layout_generated.rs");

impl DescriptorProtocol {
    pub const fn from_slots(get: bool, set: bool) -> Self {
        match (get, set) {
            (false, false) => Self::None,
            (true, false) => Self::Get,
            (false, true) => Self::Set,
            (true, true) => Self::GetSet,
        }
    }

    pub const fn has_get(self) -> bool {
        matches!(self, Self::Get | Self::GetSet)
    }

    pub const fn is_data(self) -> bool {
        matches!(self, Self::Set | Self::GetSet)
    }
}

// The class word distinguishes native sequence and mapping capabilities even
// when the Python methods have the same public name.
molt_codegen_abi::define_class_native_protocol_slots!();

/// Complete runtime-owned CPython type-flag domain. Physical readiness,
/// protocol and GC flags remain owned by each admitted C view.
pub const TYPE_SEMANTIC_FLAGS_MASK: std::os::raw::c_ulong = crate::abi_types::Py_TPFLAGS_HEAPTYPE
    | crate::abi_types::Py_TPFLAGS_IMMUTABLETYPE
    | crate::abi_types::Py_TPFLAGS_BASETYPE
    | crate::abi_types::Py_TPFLAGS_IS_ABSTRACT
    | crate::abi_types::Py_TPFLAGS_DISALLOW_INSTANTIATION;

impl CodeInspectionPart {
    pub const fn index(self) -> usize {
        self as usize
    }
}

impl ExecutionThreadAddress {
    pub fn new(address: u64) -> Option<Self> {
        std::num::NonZeroU64::new(address).map(Self)
    }

    pub fn get(self) -> u64 {
        self.0.get()
    }
}

pub const EXCEPTION_TYPED_MAX_FIELDS: usize = molt_lang_obj_model::MAX_EXCEPTION_TYPED_FIELDS;

impl Default for ExceptionSnapshot {
    fn default() -> Self {
        Self {
            present_mask: 0,
            typed_present_mask: 0,
            layout_kind: molt_lang_obj_model::ExceptionLayoutKind::Base as u8,
            _reserved: Default::default(),
            suppress_context: 0,
            dict: 0,
            args: 0,
            notes: 0,
            traceback: 0,
            context: 0,
            cause: 0,
            typed_handles: [0; EXCEPTION_TYPED_MAX_FIELDS],
            unicode_start: 0,
            unicode_end: 0,
            os_error_written: molt_lang_obj_model::exception_layout::EXCEPTION_PY_SSIZE_MISSING
                as isize,
        }
    }
}

impl ExceptionSnapshot {
    pub fn base_fields(&self) -> [Option<u64>; EXCEPTION_BASE_FIELD_MASKS.len()] {
        let payloads = self.base_payloads();
        std::array::from_fn(|index| {
            (self.present_mask & EXCEPTION_BASE_FIELD_MASKS[index] != 0).then_some(payloads[index])
        })
    }

    pub fn typed_fields(&self) -> [Option<u64>; EXCEPTION_TYPED_MAX_FIELDS] {
        std::array::from_fn(|index| {
            (self.typed_present_mask & (1u32 << index) != 0).then_some(self.typed_handles[index])
        })
    }

    /// One occurrence per owned edge, including aliases and boxed zero values.
    pub fn present_handles(&self) -> impl Iterator<Item = u64> {
        self.base_fields()
            .into_iter()
            .chain(self.typed_fields())
            .flatten()
    }

    /// Shared structural admission for both directions of the ABI transaction.
    /// Runtime object types and the receiving exception's identity are checked
    /// by the runtime before mutation; no payload bits imply object presence.
    pub fn validated_layout(
        &self,
        expected: Option<molt_lang_obj_model::ExceptionLayoutKind>,
    ) -> Option<molt_lang_obj_model::ExceptionLayoutKind> {
        use molt_lang_obj_model::{ExceptionFieldStorage, ExceptionLayoutKind};

        let kind = ExceptionLayoutKind::from_u8(self.layout_kind)?;
        if expected.is_some_and(|expected| expected != kind)
            || self._reserved.iter().any(|&byte| byte != 0)
            || self.suppress_context > 1
        {
            return None;
        }
        let known_base = EXCEPTION_BASE_FIELD_MASKS.into_iter().fold(0, |a, b| a | b);
        if self.present_mask & !known_base != 0
            || self.present_mask & EXCEPTION_SNAPSHOT_ARGS == 0
            || self
                .base_payloads()
                .into_iter()
                .zip(EXCEPTION_BASE_FIELD_MASKS)
                .any(|(bits, mask)| self.present_mask & mask == 0 && bits != 0)
        {
            return None;
        }
        let policies = kind.field_policies();
        let known_typed = if policies.len() == u32::BITS as usize {
            u32::MAX
        } else {
            (1u32 << policies.len()) - 1
        };
        if self.typed_present_mask & !known_typed != 0
            || self.typed_handles[policies.len()..]
                .iter()
                .any(|bits| *bits != 0)
        {
            return None;
        }
        for (index, policy) in policies.iter().enumerate() {
            let present = self.typed_present_mask & (1u32 << index) != 0;
            let bits = self.typed_handles[index];
            match policy.storage {
                ExceptionFieldStorage::Object | ExceptionFieldStorage::RuntimeMessage => {
                    if !present && bits != 0 {
                        return None;
                    }
                }
                ExceptionFieldStorage::PySsize if present || bits != 0 => return None,
                ExceptionFieldStorage::PySsize => {}
            }
        }
        match kind {
            ExceptionLayoutKind::Unicode
                if self.os_error_written
                    == molt_lang_obj_model::exception_layout::EXCEPTION_PY_SSIZE_MISSING
                        as isize => {}
            ExceptionLayoutKind::OSError if self.unicode_start == 0 && self.unicode_end == 0 => {}
            ExceptionLayoutKind::Unicode | ExceptionLayoutKind::OSError => return None,
            _ if self.unicode_start == 0
                && self.unicode_end == 0
                && self.os_error_written
                    == molt_lang_obj_model::exception_layout::EXCEPTION_PY_SSIZE_MISSING
                        as isize => {}
            _ => return None,
        }
        Some(kind)
    }
}

pub enum DecodedHandleResult {
    Ok(u64),
    Missing,
    Error,
}

impl HandleResultWire {
    const fn new(status: HandleResultStatus, bits: u64) -> Self {
        Self {
            status: status as i32,
            reserved: 0,
            bits,
        }
    }

    const fn decode(self) -> DecodedHandleResult {
        if self.reserved != 0 {
            return DecodedHandleResult::Error;
        }
        match HandleResultStatus::from_abi(self.status) {
            Some(HandleResultStatus::Ok) => DecodedHandleResult::Ok(self.bits),
            Some(HandleResultStatus::Missing) if self.bits == 0 => DecodedHandleResult::Missing,
            _ => DecodedHandleResult::Error,
        }
    }
}

macro_rules! handle_result {
    ($result:ident) => {
        impl $result {
            pub const fn ok(bits: u64) -> Self {
                Self(HandleResultWire::new(HandleResultStatus::Ok, bits))
            }
            pub const fn missing() -> Self {
                Self(HandleResultWire::new(HandleResultStatus::Missing, 0))
            }
            pub const fn error() -> Self {
                Self(HandleResultWire::new(HandleResultStatus::Error, 0))
            }
            pub const fn decode(self) -> DecodedHandleResult {
                self.0.decode()
            }
        }
    };
}

handle_result!(OwnedHandleResult);
handle_result!(BorrowedHandleResult);

#[cfg(test)]
mod handle_result_tests {
    use super::*;

    #[test]
    fn test_owned_result_status_preserves_zero_and_other_value_bits() {
        for bits in [
            0,
            (-0.0f64).to_bits(),
            1.5f64.to_bits(),
            molt_lang_obj_model::MoltObject::none().bits(),
        ] {
            assert!(matches!(
                OwnedHandleResult::ok(bits).decode(),
                DecodedHandleResult::Ok(value) if value == bits
            ));
        }
        assert!(matches!(
            OwnedHandleResult::missing().decode(),
            DecodedHandleResult::Missing
        ));
        assert!(matches!(
            OwnedHandleResult::error().decode(),
            DecodedHandleResult::Error
        ));
    }

    #[test]
    fn test_borrowed_result_status_preserves_zero_and_other_value_bits() {
        for bits in [
            0,
            (-0.0f64).to_bits(),
            1.5f64.to_bits(),
            molt_lang_obj_model::MoltObject::none().bits(),
        ] {
            assert!(matches!(
                BorrowedHandleResult::ok(bits).decode(),
                DecodedHandleResult::Ok(value) if value == bits
            ));
        }
        assert!(matches!(
            BorrowedHandleResult::missing().decode(),
            DecodedHandleResult::Missing
        ));
        assert!(matches!(
            BorrowedHandleResult::error().decode(),
            DecodedHandleResult::Error
        ));
    }

    #[test]
    fn test_handle_result_invalid_status_or_missing_payload_fails_closed() {
        for (status, reserved, bits) in [
            (HandleResultStatus::Missing as i32, 0, 1),
            (HandleResultStatus::Error as i32, 0, 0),
            (HandleResultStatus::Error as i32, 0, 1),
            (HandleResultStatus::Ok as i32, 1, 1),
            (2, 0, 0),
            (2, 0, 1),
        ] {
            let wire = HandleResultWire {
                status,
                reserved,
                bits,
            };
            let owned = OwnedHandleResult(wire);
            let borrowed = BorrowedHandleResult(wire);
            assert!(matches!(owned.decode(), DecodedHandleResult::Error));
            assert!(matches!(borrowed.decode(), DecodedHandleResult::Error));
        }
    }
}

pub const INT_BYTES_OK: std::os::raw::c_int = 0;
pub const INT_BYTES_OVERFLOW: std::os::raw::c_int = 1;
pub const INT_BYTES_NEGATIVE_UNSIGNED: std::os::raw::c_int = 2;
pub const INT_BYTES_INVALID: std::os::raw::c_int = -1;

pub const MOLT_BUFFER_MAX_NDIM: usize = crate::abi_types::PyBUF_MAX_NDIM;
pub use crate::abi_types::{MOLT_BUFFER_FORMAT_CAP, MoltBufferView};

impl ByteArrayViewState {
    /// # Safety
    /// The snapshot's backing must remain live under execution custody or a lease.
    pub unsafe fn data(self) -> *mut u8 {
        unsafe { crate::abi_types::PyBytesObject::data(self.backing) }
    }
}

impl MoltBufferView {
    pub const fn default_format() -> [u8; MOLT_BUFFER_FORMAT_CAP] {
        let mut format = [0; MOLT_BUFFER_FORMAT_CAP];
        format[0] = b'B';
        format
    }
}

impl Default for MoltBufferView {
    fn default() -> Self {
        Self {
            data: std::ptr::null_mut(),
            len: 0,
            backing_capacity: 0,
            readonly: 1,
            ndim: 1,
            itemsize: 1,
            offset: 0,
            owner: 0,
            base: 0,
            shape: [0; MOLT_BUFFER_MAX_NDIM],
            strides: [0; MOLT_BUFFER_MAX_NDIM],
            format: Self::default_format(),
        }
    }
}

impl ForeignExecutionSnapshot {
    pub const UNAVAILABLE: Self = Self {
        domain: ForeignExecutionDomain::Unavailable,
        thread_record: 0,
        runtime_identity: 0,
        thread_state: 0,
        suspension: 0,
        compiled_scope: 0,
        compiled_depth: 0,
        persistent_owner: 0,
        public_depth: 0,
        public_owns_persistent: false,
        gil_depth: 0,
        lease_depth: 0,
        shutdown_depth: 0,
        cext_depth: 0,
        ensure_scope: 0,
        saved_scope: 0,
    };
}

/// This owner must be inside every operand/container owner's lifetime, and
/// each such owner validates before Python-dependent cleanup as well.
#[doc(hidden)]
pub struct ForeignExecutionGuard {
    snapshot: ForeignExecutionSnapshot,
    validate: unsafe extern "C" fn(ForeignExecutionSnapshot) -> i32,
}
impl ForeignExecutionGuard {
    #[doc(hidden)]
    pub fn capture() -> Self {
        let hooks = hooks_or_stubs();
        let snapshot = unsafe { (hooks.foreign_execution_capture)() };
        let guard = Self {
            snapshot,
            validate: hooks.foreign_execution_validate,
        };
        guard.validate();
        guard
    }
    #[doc(hidden)]
    pub fn validate(&self) {
        if self.snapshot.domain == ForeignExecutionDomain::Unavailable
            || unsafe { (self.validate)(self.snapshot) } == 0
        {
            let observed = unsafe { (hooks_or_stubs().foreign_execution_capture)() };
            eprintln!(
                "molt fatal: foreign callback returned with invalid execution custody; expected={:?}; observed={observed:?}",
                self.snapshot
            );
            let backtrace = std::backtrace::Backtrace::capture();
            if backtrace.status() == std::backtrace::BacktraceStatus::Captured {
                eprintln!("{backtrace}");
            }
            std::process::abort();
        }
    }
}
impl Drop for ForeignExecutionGuard {
    fn drop(&mut self) {
        self.validate();
    }
}

#[inline]
fn runtime_hooks_layout_matches(abi_magic: u64, abi_version: u32, struct_size: u32) -> bool {
    abi_magic == RUNTIME_HOOKS_ABI_MAGIC
        && abi_version == RUNTIME_HOOKS_ABI_VERSION
        && struct_size as usize == std::mem::size_of::<RuntimeHooks>()
}

impl PendingCallErrorKind {
    pub fn message(self) -> &'static std::ffi::CStr {
        match self {
            Self::CallbackFailedWithoutException => {
                c"pending-call callback failed without setting an exception"
            }
            Self::RuntimeContextDetached => {
                c"pending-call execution requires an attached main-thread runtime context"
            }
        }
    }
}

/// Global hook table, set once by `molt-lang-runtime` at init time.
static RUNTIME_HOOKS: OnceLock<RuntimeHooks> = OnceLock::new();

/// Register the exact runtime hook vtable without panicking on host input.
///
/// Returns `true` if this call installed the hooks, or `false` if a prior
/// registration was already in effect or the table is incompatible. The
/// passed-in table is dropped in either failure case.
///
/// # Safety
/// Every function pointer in `hooks` must remain valid for the lifetime of the
/// process.
pub unsafe fn try_set_runtime_hooks(hooks: RuntimeHooks) -> bool {
    if !runtime_hooks_layout_matches(hooks.abi_magic, hooks.abi_version, hooks.struct_size)
        || hooks.abi_identity != RuntimeHookTableIdentity::CURRENT
    {
        return false;
    }
    RUNTIME_HOOKS.set(hooks).is_ok()
}

/// C-callable registration entry point for `molt-lang-runtime`.
///
/// # Safety
/// A non-null pointer must contain the readable ABI prefix through `struct_size`.
/// If that prefix declares the current layout, it must contain a complete valid
/// `RuntimeHooks` whose function pointers remain valid for the process lifetime.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn molt_cpython_abi_register_hooks(hooks: *const RuntimeHooks) -> i32 {
    if hooks.is_null() {
        return -1;
    }
    // Read only the integer prefix until the producer's layout is admitted.
    // Copying the current table first would overread a shorter old allocation
    // and could materialize invalid function pointers before rejecting it.
    let prefix = unsafe { hooks.cast::<RuntimeHooksPrefix>().read_unaligned() };
    if !runtime_hooks_layout_matches(prefix.abi_magic, prefix.abi_version, prefix.struct_size) {
        return -1;
    }
    let identity = unsafe { (&raw const (*hooks).abi_identity).read_unaligned() };
    if identity != RuntimeHookTableIdentity::CURRENT {
        return -1;
    }
    let hooks = unsafe { std::ptr::read_unaligned(hooks) };
    if !unsafe { try_set_runtime_hooks(hooks) } {
        return -1;
    }
    // The C registration entrypoint is itself a production bootstrap
    // boundary. Generic Rust fixtures use try_set_runtime_hooks directly and
    // therefore never acquire runtime-owned type dictionaries as a side
    // effect.
    if unsafe { crate::abi_types::ready_exception_singleton_types() } < 0 {
        -1
    } else {
        0
    }
}

#[cfg(test)]
#[path = "hooks_registration_tests.rs"]
mod registration_tests;

/// Access the runtime hooks. Returns `None` if hooks have not been registered
/// (pre-init or test contexts). Callers must degrade gracefully (return None/0).
#[inline]
pub fn hooks() -> Option<&'static RuntimeHooks> {
    RUNTIME_HOOKS.get()
}

/// Numeric semantic admission requires a real identity producer. Physical
/// standalone construction/extraction does not require this capability.
#[inline]
pub(crate) fn numeric_identity_available() -> bool {
    hooks().is_some_and(|runtime| runtime.numeric_identity_new.is_some())
}

/// Select callable ownership before construction. Producer failure never
/// licenses an unrelated physical fallback.
pub(crate) fn method_construction_available() -> bool {
    hooks().is_some_and(|runtime| runtime.method_new.is_some())
}

pub(crate) fn cfunction_registration_available() -> bool {
    hooks().is_some_and(|runtime| runtime.register_c_function.is_some())
}

/// Whether the registered runtime owns managed tuple construction. Before
/// runtime initialization (and in intentionally partial ABI fixtures), exact
/// C tuples use their native `PyTupleObject` allocation authority instead.
#[inline]
pub(crate) fn managed_tuple_construction_available() -> bool {
    hooks().is_some_and(|runtime| {
        runtime.alloc_tuple.is_some()
            && runtime.tuple_set.is_some()
            && runtime.tuple_len.is_some()
            && runtime.tuple_item.is_some()
            && runtime.ref_count.is_some()
            && runtime.classify_heap.is_some()
    })
}

/// Physical exception argument tuples and native exception instances require
/// the runtime's GC allocation authority. Registration alone is insufficient:
/// intentionally partial hook tables may omit that capability.
#[inline]
pub(crate) fn native_gc_allocation_available() -> bool {
    hooks().is_some_and(|runtime| runtime.native_gc_allocate.is_some())
}

/// A partial table cannot answer Python's generic class-info protocol through
/// the physical subtype predicate. Select the actual producer before calling.
#[inline]
pub(crate) fn classinfo_match_available() -> bool {
    hooks().is_some_and(|runtime| runtime.object_classinfo_match.is_some())
}

// Operation dispatch derives only from the optional callback field. None uses
// its canonical failure implementation before invocation; a Some callback's
// result is never reinterpreted as absence or retried through another owner.
impl RuntimeHooks {
    #[inline]
    #[expect(
        clippy::too_many_arguments,
        reason = "Forwards the fixed C-function producer ABI with its receiver"
    )]
    pub unsafe fn register_c_function(
        &self,
        meth_addr: u64,
        flags: std::os::raw::c_int,
        self_bits: u64,
        self_is_null: bool,
        defining_class_bits: u64,
        name_data: *const u8,
        name_len: usize,
    ) -> u64 {
        unsafe {
            (self.register_c_function.unwrap_or(stub_register_c_function))(
                meth_addr,
                flags,
                self_bits,
                self_is_null,
                defining_class_bits,
                name_data,
                name_len,
            )
        }
    }
    #[inline]
    pub unsafe fn alloc_tuple(&self, n: usize) -> u64 {
        unsafe { (self.alloc_tuple.unwrap_or(stub_alloc_tuple))(n) }
    }
    #[inline]
    pub unsafe fn tuple_set(
        &self,
        bits: u64,
        i: usize,
        val_bits: u64,
        exact_pointer: *mut crate::abi_types::PyObject,
    ) -> OwnedHandleResult {
        unsafe { (self.tuple_set.unwrap_or(stub_tuple_set))(bits, i, val_bits, exact_pointer) }
    }
    #[inline]
    pub unsafe fn tuple_len(&self, bits: u64) -> usize {
        unsafe { (self.tuple_len.unwrap_or(stub_tuple_len))(bits) }
    }
    #[inline]
    pub unsafe fn tuple_item(&self, bits: u64, i: usize) -> BorrowedHandleResult {
        unsafe { (self.tuple_item.unwrap_or(stub_tuple_item))(bits, i) }
    }
    #[inline]
    pub unsafe fn ref_count(&self, bits: u64) -> usize {
        unsafe { (self.ref_count.unwrap_or(stub_ref_count))(bits) }
    }
    #[inline]
    pub unsafe fn classify_heap(&self, bits: u64) -> crate::abi_types::MoltTypeTag {
        unsafe { (self.classify_heap.unwrap_or(stub_classify_heap))(bits) }
    }
    #[inline]
    pub unsafe fn native_gc_allocate(&self, addr: usize) -> std::os::raw::c_int {
        unsafe { (self.native_gc_allocate.unwrap_or(stub_native_gc_allocate))(addr) }
    }
    #[inline]
    pub unsafe fn object_classinfo_match(
        &self,
        operation: ClassInfoOperation,
        value_bits: u64,
        classinfo_bits: u64,
    ) -> std::os::raw::c_int {
        unsafe {
            (self
                .object_classinfo_match
                .unwrap_or(stub_object_classinfo_match))(
                operation, value_bits, classinfo_bits
            )
        }
    }
    #[inline]
    pub unsafe fn alloc_str(&self, data: *const u8, len: usize) -> u64 {
        unsafe { (self.alloc_str.unwrap_or(stub_alloc_str))(data, len) }
    }
    #[inline]
    pub unsafe fn runtime_class_borrowed(&self, value_bits: u64) -> BorrowedHandleResult {
        unsafe {
            (self
                .runtime_class_borrowed
                .unwrap_or(stub_runtime_class_borrowed))(value_bits)
        }
    }
    #[inline]
    pub unsafe fn numeric_identity_new(&self, bits: u64) -> OwnedHandleResult {
        unsafe {
            (self
                .numeric_identity_new
                .unwrap_or(stub_numeric_identity_new))(bits)
        }
    }
    #[inline]
    pub unsafe fn method_new(&self, function: u64, receiver: u64) -> OwnedHandleResult {
        unsafe { (self.method_new.unwrap_or(stub_method_new))(function, receiver) }
    }
}

// ─── No-op stubs for pre-init or test use ────────────────────────────────────

unsafe extern "C" fn stub_alloc_str(_data: *const u8, _len: usize) -> u64 {
    unsafe {
        crate::api::errors::PyErr_SetString(
            (&raw mut crate::abi_types::PyExc_SystemError).cast(),
            c"runtime text allocation is unavailable".as_ptr(),
        );
    }
    0
}
unsafe extern "C" fn stub_alloc_bytes(_data: *const u8, _len: usize) -> u64 {
    unsafe {
        crate::api::errors::PyErr_SetString(
            (&raw mut crate::abi_types::PyExc_SystemError).cast(),
            c"runtime text allocation is unavailable".as_ptr(),
        );
    }
    0
}
unsafe extern "C" fn stub_numeric_identity_new(_bits: u64) -> OwnedHandleResult {
    OwnedHandleResult::error()
}
unsafe extern "C" fn stub_warning_emit(
    _message: u64,
    _category: u64,
    _stacklevel: i64,
) -> std::os::raw::c_int {
    -1
}

unsafe extern "C" fn stub_scalar_payload_borrowed(
    _bits: u64,
    _kind: crate::abi_types::MoltTypeTag,
) -> BorrowedHandleResult {
    BorrowedHandleResult::error()
}

unsafe extern "C" fn stub_float_payload(_bits: u64, _out: *mut f64) -> std::os::raw::c_int {
    -1
}

unsafe extern "C" fn stub_int_from_i64(_value: i64) -> u64 {
    0
}
unsafe extern "C" fn stub_int_from_u64(_value: u64) -> u64 {
    0
}

unsafe extern "C" fn stub_int_from_bytes(
    _data: *const u8,
    _len: usize,
    _little_endian: std::os::raw::c_int,
    _signed: std::os::raw::c_int,
) -> u64 {
    0
}

unsafe extern "C" fn stub_int_from_digits(
    _digits: *const u8,
    _len: usize,
    _base: u32,
    _negative: std::os::raw::c_int,
) -> u64 {
    0
}

unsafe extern "C" fn stub_int_from_f64_trunc(_value: f64) -> u64 {
    0
}

unsafe extern "C" fn stub_int_sign(_bits: u64) -> std::os::raw::c_int {
    0
}

unsafe extern "C" fn stub_int_to_bytes(
    _bits: u64,
    _data: *mut u8,
    _len: usize,
    _little_endian: std::os::raw::c_int,
    _signed: std::os::raw::c_int,
) -> std::os::raw::c_int {
    INT_BYTES_INVALID
}

unsafe extern "C" fn stub_int_num_bits(_bits: u64, _out: *mut usize) -> std::os::raw::c_int {
    -1
}

unsafe extern "C" fn stub_int_max_str_digits() -> usize {
    4300
}

unsafe extern "C" fn stub_complex_parts(_bits: u64, _real: *mut f64, _imag: *mut f64) -> i32 {
    -1
}
unsafe extern "C" fn stub_complex_from_doubles(_real: f64, _imag: f64) -> OwnedHandleResult {
    OwnedHandleResult::error()
}
unsafe extern "C" fn stub_alloc_list() -> u64 {
    0
}
unsafe extern "C" fn stub_alloc_list_presized(_len: usize) -> u64 {
    0
}
unsafe extern "C" fn stub_list_append(
    _list_bits: u64,
    _item_bits: u64,
    _item_ptr: *mut crate::abi_types::PyObject,
) -> std::os::raw::c_int {
    -1
}
unsafe extern "C" fn stub_list_reserve_additional(
    _bits: u64,
    _additional: usize,
) -> std::os::raw::c_int {
    -1
}
unsafe extern "C" fn stub_list_mutate_indices(
    _list: u64,
    _indices: *const usize,
    _count: usize,
    _replacement: *const u64,
    _future: *const *mut crate::abi_types::PyObject,
    _len: usize,
) -> std::os::raw::c_int {
    -1
}

unsafe extern "C" fn stub_list_len(_bits: u64) -> usize {
    0
}
unsafe extern "C" fn stub_list_item(_bits: u64, _i: usize) -> BorrowedHandleResult {
    BorrowedHandleResult::error()
}
unsafe extern "C" fn stub_list_set(
    _list_bits: u64,
    _i: usize,
    _val_bits: u64,
) -> OwnedHandleResult {
    OwnedHandleResult::error()
}
unsafe extern "C" fn stub_list_insert(
    _list_bits: u64,
    _where_: isize,
    _item_bits: u64,
    _item_ptr: *mut crate::abi_types::PyObject,
) -> std::os::raw::c_int {
    -1
}
unsafe extern "C" fn stub_list_sort(_list_bits: u64) -> std::os::raw::c_int {
    -1
}
unsafe extern "C" fn stub_list_reverse(_list_bits: u64) -> std::os::raw::c_int {
    -1
}
unsafe extern "C" fn stub_list_set_slice(
    _list_bits: u64,
    _ilow: isize,
    _ihigh: isize,
    _replacement: *const u64,
    _replacement_len: usize,
    _future_pointers: *const *mut crate::abi_types::PyObject,
    _future_len: usize,
) -> std::os::raw::c_int {
    -1
}
unsafe extern "C" fn stub_alloc_tuple(_n: usize) -> u64 {
    0
}
unsafe extern "C" fn stub_tuple_set(
    _bits: u64,
    _i: usize,
    _val: u64,
    _exact_pointer: *mut crate::abi_types::PyObject,
) -> OwnedHandleResult {
    OwnedHandleResult::error()
}
unsafe extern "C" fn stub_tuple_len(_bits: u64) -> usize {
    0
}

unsafe extern "C" fn stub_tuple_hash_snapshot(_bits: u64) -> crate::abi_types::Py_hash_t {
    crate::abi_types::C_SEQUENCE_HASH_UNSET
}
unsafe extern "C" fn stub_tuple_item(_bits: u64, _i: usize) -> BorrowedHandleResult {
    BorrowedHandleResult::error()
}
unsafe extern "C" fn stub_slice_new(_: u64, _: u64, _: u64) -> OwnedHandleResult {
    OwnedHandleResult::error()
}
unsafe extern "C" fn stub_mappingproxy_new(_: u64) -> OwnedHandleResult {
    OwnedHandleResult::error()
}

unsafe extern "C" fn stub_alloc_dict() -> u64 {
    0
}
unsafe extern "C" fn stub_dict_resolve(_: u64, _: DictResolve) -> BorrowedHandleResult {
    BorrowedHandleResult::error()
}
unsafe extern "C" fn stub_dict_mutate(
    _d: u64,
    _k: u64,
    _v: u64,
    _delete: u8,
    _publish: Option<DictPublishCallback>,
    _context: *mut std::ffi::c_void,
) -> std::os::raw::c_int {
    -1
}
unsafe extern "C" fn stub_dict_get(
    _d: u64,
    _k: u64,
    _: DictHashSource,
    _: i64,
) -> BorrowedHandleResult {
    BorrowedHandleResult::error()
}
unsafe extern "C" fn stub_dict_pop(_d: u64, _k: u64) -> OwnedHandleResult {
    OwnedHandleResult::error()
}

unsafe extern "C" fn stub_dict_len(_bits: u64) -> usize {
    0
}
unsafe extern "C" fn stub_dict_snapshot(
    _bits: u64,
    _snapshot: *mut crate::abi_types::DictViewState,
) -> i32 {
    -1
}
unsafe extern "C" fn stub_dict_next(
    _dict_bits: u64,
    _position: *mut usize,
    _out_key: *mut u64,
    _out_val: *mut u64,
    _out_hash: *mut i64,
) -> std::os::raw::c_int {
    0
}
unsafe extern "C" fn stub_dict_set_with_hash(
    _dict_bits: u64,
    _key_bits: u64,
    _val_bits: u64,
    _hash: i64,
) -> std::os::raw::c_int {
    -1
}
unsafe extern "C" fn stub_unicode_new(_len: usize, _maxchar: u32) -> OwnedHandleResult {
    OwnedHandleResult::error()
}
unsafe extern "C" fn stub_unicode_commit(
    _bits: u64,
    _data: *const u8,
    _len: usize,
) -> std::os::raw::c_int {
    -1
}
unsafe extern "C" fn stub_unicode_encode(
    _bits: u64,
    _encoding: u64,
    _errors: u64,
) -> OwnedHandleResult {
    OwnedHandleResult::error()
}

unsafe extern "C" fn stub_unicode_intern(_bits: u64) -> OwnedHandleResult {
    OwnedHandleResult::error()
}

unsafe extern "C" fn stub_unicode_interning(_bits: u64) -> crate::abi_types::CUnicodeInterning {
    crate::abi_types::CUnicodeInterning::NotInterned
}
unsafe extern "C" fn stub_str_data(_bits: u64, out_len: *mut usize) -> *const u8 {
    if !out_len.is_null() {
        unsafe {
            *out_len = 0;
        }
    }
    c"".as_ptr().cast()
}
unsafe extern "C" fn stub_bytes_data(_bits: u64, out_len: *mut usize) -> *const u8 {
    if !out_len.is_null() {
        unsafe {
            *out_len = 0;
        }
    }
    std::ptr::null()
}
unsafe extern "C" fn stub_bytes_commit(_bits: u64, _data: *const u8, _len: usize) -> i32 {
    -1
}
unsafe extern "C" fn stub_bytes_hash_snapshot(_bits: u64) -> crate::abi_types::Py_hash_t {
    crate::abi_types::C_SEQUENCE_HASH_UNSET
}
unsafe extern "C" fn stub_bytes_hash_data(
    _data: *const u8,
    _len: usize,
) -> crate::abi_types::Py_hash_t {
    crate::abi_types::C_SEQUENCE_HASH_UNSET
}
unsafe extern "C" fn stub_bytearray_snapshot(
    _bits: u64,
    _snapshot: *mut ByteArrayViewState,
) -> std::os::raw::c_int {
    -1
}
unsafe extern "C" fn stub_bytearray_resize(_bits: u64, _len: usize) -> std::os::raw::c_int {
    -1
}
unsafe extern "C" fn stub_descriptor_protocol(_bits: u64) -> DescriptorProtocol {
    DescriptorProtocol::Error
}
unsafe extern "C" fn stub_descriptor_get(
    _descriptor: u64,
    _receiver: *const u64,
    _owner: *const u64,
) -> OwnedHandleResult {
    OwnedHandleResult::error()
}
unsafe extern "C" fn stub_descriptor_set(
    _descriptor: u64,
    _receiver: u64,
    _value: *const u64,
) -> DescriptorMutationStatus {
    DescriptorMutationStatus::Error
}
unsafe extern "C" fn stub_buffer_acquire(
    _bits: u64,
    out_view: *mut MoltBufferView,
) -> std::os::raw::c_int {
    if !out_view.is_null() {
        unsafe {
            *out_view = MoltBufferView::default();
        }
    }
    -1
}
unsafe extern "C" fn stub_buffer_release(view: *mut MoltBufferView) -> std::os::raw::c_int {
    if !view.is_null() {
        unsafe {
            *view = MoltBufferView::default();
        }
    }
    0
}
unsafe extern "C" fn stub_type_dict_borrowed(_type: u64) -> BorrowedHandleResult {
    BorrowedHandleResult::error()
}

unsafe extern "C" fn stub_structseq_type_new(
    _: *const crate::abi_types::PyStructSequence_Desc,
    _: *mut crate::abi_types::PyTypeObject,
) -> OwnedHandleResult {
    OwnedHandleResult::error()
}
unsafe extern "C" fn stub_structseq_new(_: u64) -> OwnedHandleResult {
    OwnedHandleResult::error()
}
unsafe extern "C" fn stub_type_runtime_slots(_: *mut crate::abi_types::PyTypeObject) -> bool {
    false
}

unsafe extern "C" fn stub_type_metadata(
    _type: u64,
    _field: TypeMetadataField,
) -> OwnedHandleResult {
    OwnedHandleResult::error()
}
unsafe extern "C" fn stub_type_lookup_borrowed(
    _type: u64,
    _name: u64,
    _mro: u8,
) -> BorrowedHandleResult {
    BorrowedHandleResult::error()
}
// There are no runtime type observations before runtime hook registration.
unsafe extern "C" fn stub_type_modified(_type: u64) {}
unsafe extern "C" fn stub_object_get_attr(
    _obj: u64,
    _name: u64,
    _access: AttributeAccess,
    _dictionary: *const u64,
    _suppress: bool,
) -> OwnedHandleResult {
    OwnedHandleResult::error()
}
unsafe extern "C" fn stub_object_set_attr(
    _obj: u64,
    _name: u64,
    _value: u64,
    _delete: bool,
    _access: AttributeMutation,
) -> std::os::raw::c_int {
    -1
}
unsafe extern "C" fn stub_object_format(_obj: u64, _spec: u64) -> OwnedHandleResult {
    OwnedHandleResult::error()
}
unsafe extern "C" fn stub_object_stringify(_value: u64) -> OwnedHandleResult {
    OwnedHandleResult::error()
}
unsafe extern "C" fn stub_object_contains(_container: u64, _needle: u64) -> std::os::raw::c_int {
    -1
}
unsafe extern "C" fn stub_object_is_true(_value: u64) -> std::os::raw::c_int {
    -1
}
unsafe extern "C" fn stub_object_length(_value: u64) -> isize {
    -1
}
unsafe extern "C" fn stub_object_get_item(_obj: u64, _key: u64) -> OwnedHandleResult {
    OwnedHandleResult::error()
}
unsafe extern "C" fn stub_object_set_item(
    _obj: u64,
    _key: u64,
    _value: *const u64,
) -> std::os::raw::c_int {
    -1
}
unsafe extern "C" fn stub_sys_get_object_borrowed(
    _data: *const u8,
    _len: usize,
    _policy: SysLookupPolicy,
) -> BorrowedHandleResult {
    BorrowedHandleResult::error()
}
unsafe extern "C" fn stub_eval_get_builtins_borrowed() -> BorrowedHandleResult {
    BorrowedHandleResult::error()
}
unsafe extern "C" fn stub_import_module_dict_borrowed() -> BorrowedHandleResult {
    BorrowedHandleResult::error()
}
unsafe extern "C" fn stub_import_get_module(_name: u64) -> OwnedHandleResult {
    OwnedHandleResult::error()
}
unsafe extern "C" fn stub_classify_heap(_bits: u64) -> crate::abi_types::MoltTypeTag {
    crate::abi_types::MoltTypeTag::Other
}
unsafe extern "C" fn stub_object_hash(_bits: u64) -> i64 {
    -1
}
unsafe extern "C" fn stub_inc_ref(_bits: u64) {}
unsafe extern "C" fn stub_dec_ref(_bits: u64) {}
unsafe extern "C" fn stub_ref_count(_bits: u64) -> usize {
    0
}
unsafe extern "C" fn stub_alloc_module(_data: *const u8, _len: usize) -> u64 {
    0
}
unsafe extern "C" fn stub_alloc_extension_module(data: *const u8, len: usize) -> u64 {
    // Hook-only ABI fixtures have no active initializer scope. The real runtime
    // supplies the scoped resolver; ordinary module allocation stays shared.
    unsafe { (hooks_or_stubs().alloc_module)(data, len) }
}
unsafe extern "C" fn stub_module_get_dict_borrowed(_module_bits: u64) -> BorrowedHandleResult {
    BorrowedHandleResult::error()
}
unsafe extern "C" fn stub_import_add_module_borrowed(
    _data: *const u8,
    _len: usize,
) -> BorrowedHandleResult {
    BorrowedHandleResult::error()
}
unsafe extern "C" fn stub_module_set_attr(
    _m: u64,
    _data: *const u8,
    _len: usize,
    _v: u64,
) -> std::os::raw::c_int {
    -1
}
unsafe extern "C" fn stub_module_capi_register(
    _module_bits: u64,
    _module_def_ptr: usize,
    _module_state_size: u64,
    _defer_state: bool,
    _callbacks: ModuleGcCallbacks,
) -> std::os::raw::c_int {
    -1
}
unsafe extern "C" fn stub_module_capi_get_state(_module_bits: u64) -> *mut u8 {
    std::ptr::null_mut()
}
unsafe extern "C" fn stub_module_capi_get_def(_module_bits: u64) -> usize {
    0
}
unsafe extern "C" fn stub_module_state_add(
    _module_bits: u64,
    _module_def_ptr: usize,
) -> std::os::raw::c_int {
    -1
}
unsafe extern "C" fn stub_module_state_find(_module_def_ptr: usize) -> BorrowedHandleResult {
    BorrowedHandleResult::missing()
}
unsafe extern "C" fn stub_module_state_remove(_module_def_ptr: usize) -> std::os::raw::c_int {
    -1
}
unsafe extern "C" fn stub_register_c_function(
    _meth: u64,
    _flags: std::os::raw::c_int,
    _self_bits: u64,
    _self_is_null: bool,
    _defining_class_bits: u64,
    _data: *const u8,
    _len: usize,
) -> u64 {
    0
}
unsafe extern "C" fn stub_import_module(_data: *const u8, _len: usize) -> u64 {
    0
}
unsafe extern "C" fn stub_initialize_extension(
    _init: ExtensionInitCallback,
    _name: u64,
    _origin: u64,
    _spec: u64,
    _create_only: bool,
) -> OwnedHandleResult {
    OwnedHandleResult::error()
}
unsafe extern "C" fn stub_module_exec_begin(_module: u64, _def: usize) -> std::os::raw::c_int {
    -1
}
unsafe extern "C" fn stub_exception_pending() -> std::os::raw::c_int {
    0
}

unsafe extern "C" fn stub_pending_exception_class() -> PendingExceptionClass {
    PendingExceptionClass::None
}
unsafe extern "C" fn stub_object_richcompare(
    _op: i32,
    _left: u64,
    _right: u64,
) -> OwnedHandleResult {
    OwnedHandleResult::error()
}
unsafe extern "C" fn stub_object_richcompare_builtin(
    _owner: u64,
    _op: i32,
    _left: u64,
    _right: u64,
) -> OwnedHandleResult {
    OwnedHandleResult::error()
}
unsafe extern "C" fn stub_number_binary_op(
    _op: u32,
    _mode: u32,
    _a: u64,
    _b: u64,
) -> OwnedHandleResult {
    OwnedHandleResult::error()
}
unsafe extern "C" fn stub_number_unary_op(_op: u32, _a: u64) -> OwnedHandleResult {
    OwnedHandleResult::error()
}
unsafe extern "C" fn stub_number_power(
    _mode: u32,
    _a: u64,
    _b: u64,
    _mod_bits: u64,
) -> OwnedHandleResult {
    OwnedHandleResult::error()
}
unsafe extern "C" fn stub_target_python_version() -> PythonVersionInfo {
    // Standalone ABI operations explicitly model the declared CPython baseline.
    PythonVersionInfo {
        major: 3,
        minor: 12,
        micro: 0,
        releaselevel: PythonReleaseLevel::Final,
        serial: 0,
    }
}
unsafe extern "C" fn stub_dict_op(_op: u32, _dict: u64) -> u64 {
    0
}
unsafe extern "C" fn stub_set_op(_op: u32, _set: u64) -> OwnedHandleResult {
    OwnedHandleResult::error()
}
// Set stubs fail closed with the CPython error sentinel (0 / -1). Without the
// runtime set authority registered, returning a fake success would silently
// corrupt set semantics; the API wrappers turn these sentinels into NULL / -1
// with an exception set.
unsafe extern "C" fn stub_set_new(_iterable: BorrowedHandleResult, _frozen: bool) -> u64 {
    0
}
unsafe extern "C" fn stub_set_size(_set: u64) -> std::os::raw::c_int {
    -1
}
unsafe extern "C" fn stub_set_contains(_set: u64, _key: u64) -> std::os::raw::c_int {
    -1
}
unsafe extern "C" fn stub_set_add(_set: u64, _key: u64) -> std::os::raw::c_int {
    -1
}
unsafe extern "C" fn stub_set_discard(_set: u64, _key: u64) -> std::os::raw::c_int {
    -1
}
unsafe extern "C" fn stub_object_dir(_obj: u64) -> OwnedHandleResult {
    OwnedHandleResult::error()
}

unsafe extern "C" fn stub_memoryview_new(_bits: u64) -> OwnedHandleResult {
    OwnedHandleResult::error()
}
unsafe extern "C" fn stub_memoryview_from_buffer(
    _view: *const MoltBufferView,
    _format: *const std::ffi::c_char,
    _lease: *const std::ffi::c_void,
    _restricted: bool,
) -> OwnedHandleResult {
    OwnedHandleResult::error()
}
unsafe extern "C" fn stub_memoryview_snapshot(
    _bits: u64,
    _snapshot: *mut MemoryViewSnapshot,
) -> MemoryViewSnapshotStatus {
    MemoryViewSnapshotStatus::Error
}
unsafe extern "C" fn stub_bytes_join(_separator: u64, _items: u64) -> OwnedHandleResult {
    OwnedHandleResult::error()
}
unsafe extern "C" fn stub_call_iter_new(_callable: u64, _sentinel: u64) -> OwnedHandleResult {
    OwnedHandleResult::error()
}
unsafe extern "C" fn stub_object_bytes(_obj: u64, _special: bool) -> OwnedHandleResult {
    OwnedHandleResult::error()
}
unsafe extern "C" fn stub_object_call(
    _callable: u64,
    _args: u64,
    _kwargs: u64,
) -> OwnedHandleResult {
    OwnedHandleResult::error()
}
unsafe extern "C" fn stub_method_new(_func: u64, _receiver: u64) -> OwnedHandleResult {
    OwnedHandleResult::error()
}
unsafe extern "C" fn stub_method_part(_method: u64, _part: MethodPart) -> BorrowedHandleResult {
    BorrowedHandleResult::error()
}

unsafe extern "C" fn stub_code_inspection(_code: u64, _out: *mut CodeInspectionSnapshot) -> i32 {
    -1
}

unsafe extern "C" fn stub_code_empty(
    _filename: *const u8,
    _filename_len: usize,
    _name: *const u8,
    _name_len: usize,
    _line: i32,
) -> OwnedHandleResult {
    OwnedHandleResult::error()
}

unsafe extern "C" fn stub_code_from_metadata(
    _input: *const CodeInspectionInput,
) -> OwnedHandleResult {
    OwnedHandleResult::error()
}

unsafe extern "C" fn stub_code_adaptive_bytes(_bits: u64, _size: *mut usize) -> *const u8 {
    std::ptr::null()
}

unsafe extern "C" fn stub_code_class() -> BorrowedHandleResult {
    BorrowedHandleResult::missing()
}

unsafe extern "C" fn stub_frame_create(
    _code: u64,
    _globals: u64,
    _locals: u64,
) -> OwnedHandleResult {
    OwnedHandleResult::error()
}

unsafe extern "C" fn stub_frame_inspection(
    _frame: u64,
    _part: FrameInspectionPart,
) -> OwnedHandleResult {
    OwnedHandleResult::error()
}

unsafe extern "C" fn stub_frame_thread_record() -> u64 {
    0
}

unsafe extern "C" fn stub_frame_from_thread(
    _thread: *mut crate::abi_types::PyThreadState,
    _identity: FrameThreadIdentity,
) -> OwnedHandleResult {
    OwnedHandleResult::missing()
}

unsafe extern "C" fn stub_traceback_create(_frame: u64, _previous: u64) -> OwnedHandleResult {
    OwnedHandleResult::error()
}

unsafe extern "C" fn stub_traceback_inspection(_bits: u64, _out: *mut TracebackInspection) -> i32 {
    -1
}

unsafe extern "C" fn stub_traceback_write_next(_bits: u64, _next: u64) -> i32 {
    -1
}

unsafe extern "C" fn stub_traceback_print(_bits: u64, _file: u64) -> i32 {
    -1
}

unsafe extern "C" fn stub_object_vectorcall(
    _callable: u64,
    _values: *const u64,
    _positional_count: usize,
    _names: *const u64,
    _keyword_count: usize,
) -> OwnedHandleResult {
    OwnedHandleResult::error()
}
unsafe extern "C" fn stub_object_is_callable(_obj: u64) -> std::os::raw::c_int {
    0
}
unsafe extern "C" fn stub_object_classinfo_match(
    _operation: ClassInfoOperation,
    _value_bits: u64,
    _classinfo_bits: u64,
) -> std::os::raw::c_int {
    -1
}
unsafe extern "C" fn stub_private_c_heap_contains(_pointer: usize) -> std::os::raw::c_int {
    0
}
unsafe extern "C" fn stub_foreign_new(_c_ptr: usize) -> u64 {
    0
}
unsafe extern "C" fn stub_gil_ensure() -> CGilState {
    CGilState::LOCKED
}
unsafe extern "C" fn stub_gil_leave(_state: CGilState) {}
unsafe extern "C" fn stub_gil_release() {}
unsafe extern "C" fn stub_gil_restore() {}
unsafe extern "C" fn stub_gil_check() -> std::os::raw::c_int {
    0
}
unsafe extern "C" fn stub_operation_enter() -> u64 {
    0
}
unsafe extern "C" fn stub_operation_leave(_token: u64) {}
unsafe extern "C" fn stub_foreign_execution_capture() -> ForeignExecutionSnapshot {
    ForeignExecutionSnapshot::UNAVAILABLE
}
unsafe extern "C" fn stub_foreign_execution_validate(_: ForeignExecutionSnapshot) -> i32 {
    0
}
unsafe extern "C" fn stub_runtime_is_initialized() -> std::os::raw::c_int {
    0
}
unsafe extern "C" fn stub_thread_state_drop_enter(_runtime_owner: u64) -> u64 {
    0
}
unsafe extern "C" fn stub_thread_state_drop_leave(_token: u64) {}
unsafe extern "C" fn stub_attached_runtime_context() -> u32 {
    AttachedRuntimeContextKind::Detached as u32
}
unsafe extern "C" fn stub_pending_call_error(_reason: u32) {}
unsafe extern "C" fn stub_try_mark_abi_view(
    _bits: u64,
    _present: std::os::raw::c_int,
) -> std::os::raw::c_int {
    1
}
unsafe extern "C" fn stub_report_unraisable(
    _context_bits: u64,
    _type_bits: u64,
    _value_bits: u64,
    _traceback_bits: u64,
    message: *const u8,
    message_len: usize,
    _err_msg: *const u8,
    _err_msg_len: usize,
    _has_err_msg: std::os::raw::c_int,
) {
    let text = if message.is_null() {
        "<unraisable exception>".into()
    } else {
        String::from_utf8_lossy(unsafe { std::slice::from_raw_parts(message, message_len) })
            .into_owned()
    };
    eprintln!("[molt-cpython-abi] unraisable exception: {text}");
}
unsafe extern "C" fn stub_exception_set_field(
    _exception_bits: u64,
    _field: u32,
    _value_bits: u64,
    _has_value: std::os::raw::c_int,
) -> std::os::raw::c_int {
    -1
}
unsafe extern "C" fn stub_exception_get_field(
    _exception_bits: u64,
    _field: u32,
) -> OwnedHandleResult {
    OwnedHandleResult::error()
}
unsafe extern "C" fn stub_runtime_class_borrowed(_value_bits: u64) -> BorrowedHandleResult {
    BorrowedHandleResult::error()
}
unsafe extern "C" fn stub_exception_layout_kind(_exception_bits: u64) -> u8 {
    u8::MAX
}
unsafe extern "C" fn stub_exception_snapshot(
    _exception_bits: u64,
    _out: *mut ExceptionSnapshot,
) -> std::os::raw::c_int {
    -1
}
unsafe extern "C" fn stub_exception_commit_snapshot(
    _exception_bits: u64,
    _snapshot: *const ExceptionSnapshot,
) -> std::os::raw::c_int {
    -1
}

unsafe extern "C" fn stub_type_is_subtype(
    _subclass_bits: u64,
    _class_bits: u64,
) -> std::os::raw::c_int {
    0
}
unsafe extern "C" fn stub_take_pending_exception(
    _actual_class_bits: *mut u64,
    _traceback_bits: *mut u64,
) -> OwnedHandleResult {
    OwnedHandleResult::error()
}
unsafe extern "C" fn stub_handled_exception_get() -> OwnedHandleResult {
    OwnedHandleResult::missing()
}
unsafe extern "C" fn stub_clear_pending_exception() {}
unsafe extern "C" fn stub_with_saved_pending_exception(
    callback: SavedExceptionCallback,
    context: *mut std::ffi::c_void,
) {
    unsafe { callback(context) };
}
unsafe extern "C" fn stub_handled_exception_set(_owned_exception_bits: u64) -> std::os::raw::c_int {
    -1
}
unsafe extern "C" fn stub_sequence_item(_bits: u64, _index: isize) -> OwnedHandleResult {
    OwnedHandleResult::error()
}
unsafe extern "C" fn stub_sequence_check(_bits: u64) -> std::os::raw::c_int {
    -1
}
unsafe extern "C" fn stub_iter_next(
    _bits: u64,
    _exhausted: *mut std::os::raw::c_int,
) -> OwnedHandleResult {
    OwnedHandleResult::error()
}

unsafe extern "C" fn stub_object_length_hint(_bits: u64, _default: isize) -> isize {
    -1
}
unsafe extern "C" fn stub_tuple_uses_length_hint() -> bool {
    false
}
unsafe extern "C" fn stub_native_gc_allocate(_addr: usize) -> std::os::raw::c_int {
    -1
}
unsafe extern "C" fn stub_managed_gc_control(
    _bits: u64,
    action: ManagedGcAction,
) -> std::os::raw::c_int {
    match action {
        ManagedGcAction::Track | ManagedGcAction::Untrack => -1,
        ManagedGcAction::IsTracked | ManagedGcAction::IsFinalized => 0,
    }
}
unsafe extern "C" fn stub_native_gc_track(_addr: usize) -> std::os::raw::c_int {
    -1
}
unsafe extern "C" fn stub_managed_gc_traverse(
    _bits: u64,
    _visit: crate::api::memory::NativeGcVisitProc,
    _context: *mut std::ffi::c_void,
) -> std::os::raw::c_int {
    -1
}
unsafe extern "C" fn stub_managed_gc_clear(_bits: u64) -> std::os::raw::c_int {
    -1
}
unsafe extern "C" fn stub_native_gc_untrack(_addr: usize) {}
unsafe extern "C" fn stub_native_gc_defer(
    _addr: usize,
    _next: usize,
    _restore_tracking: bool,
) -> std::os::raw::c_int {
    -1
}
unsafe extern "C" fn stub_native_gc_resume(_addr: usize) -> usize {
    std::process::abort()
}

unsafe extern "C" fn stub_native_gc_deallocate(_addr: usize) {}
unsafe extern "C" fn stub_native_weakrefs_clear(_addr: usize) {}
unsafe extern "C" fn stub_weakref_new(
    _object: u64,
    _callback: u64,
    _proxy: bool,
) -> OwnedHandleResult {
    OwnedHandleResult::error()
}
unsafe extern "C" fn stub_weakref_check(_bits: u64) -> std::os::raw::c_int {
    0
}
unsafe extern "C" fn stub_weakref_referent(_bits: u64) -> OwnedHandleResult {
    OwnedHandleResult::error()
}
unsafe extern "C" fn stub_native_gc_is_tracked(_addr: usize) -> std::os::raw::c_int {
    0
}
unsafe extern "C" fn stub_native_gc_is_finalized(_addr: usize) -> std::os::raw::c_int {
    0
}
unsafe extern "C" fn stub_native_gc_claim_finalizer(_addr: usize) -> std::os::raw::c_int {
    -1
}
unsafe extern "C" fn stub_gc_collect() -> isize {
    0
}
unsafe extern "C" fn stub_gc_enable() -> std::os::raw::c_int {
    0
}
unsafe extern "C" fn stub_gc_disable() -> std::os::raw::c_int {
    0
}
unsafe extern "C" fn stub_gc_is_enabled() -> std::os::raw::c_int {
    0
}
unsafe extern "C" fn stub_check_signals() -> std::os::raw::c_int {
    0
}
unsafe extern "C" fn stub_set_interrupt(signum: std::os::raw::c_int) -> std::os::raw::c_int {
    if signum < 1 { -1 } else { 0 }
}
unsafe extern "C" fn stub_set_async_exc(
    _thread_id: u64,
    _exception_bits: u64,
    _present: bool,
) -> std::os::raw::c_int {
    0
}
unsafe extern "C" fn stub_interrupt_occurred() -> std::os::raw::c_int {
    0
}
unsafe extern "C" fn stub_notify_pending_calls() {}
unsafe extern "C" fn stub_exception_group_admit(
    _request: u32,
    _type_name: *const std::os::raw::c_char,
    _args_bits: u64,
    _out: *mut ExceptionGroupAdmission,
) -> std::os::raw::c_int {
    -1
}

/// A no-op hooks table used when the runtime hasn't registered yet.
unsafe extern "C" fn stub_builtin_slot_owner(_descriptor: u64, _name: u16) -> BorrowedHandleResult {
    BorrowedHandleResult::missing()
}

// Optional callback fields are the sole authority for capability absence.
unsafe extern "C" fn stub_context_type_admit(_: usize) -> i32 {
    -1
}
unsafe extern "C" fn stub_context_new() -> OwnedHandleResult {
    OwnedHandleResult::error()
}
unsafe extern "C" fn stub_context_copy(_: u64) -> OwnedHandleResult {
    OwnedHandleResult::error()
}
unsafe extern "C" fn stub_context_transition(_: u64) -> i32 {
    -1
}
unsafe extern "C" fn stub_context_optional(_: u64, _: u64, _: i32) -> OwnedHandleResult {
    OwnedHandleResult::error()
}
unsafe extern "C" fn stub_context_set(_: u64, _: u64) -> OwnedHandleResult {
    OwnedHandleResult::error()
}
unsafe extern "C" fn stub_context_reset(_: u64, _: u64) -> i32 {
    -1
}

unsafe extern "C" fn stub_memory_error() {
    eprintln!("molt fatal: PyErr_NoMemory called before runtime exception bootstrap");
    std::process::abort();
}

pub const STUB_HOOKS: RuntimeHooks = RuntimeHooks {
    abi_magic: RUNTIME_HOOKS_ABI_MAGIC,
    abi_version: RUNTIME_HOOKS_ABI_VERSION,
    struct_size: std::mem::size_of::<RuntimeHooks>() as u32,
    abi_identity: RuntimeHookTableIdentity::CURRENT,
    gil_ensure: stub_gil_ensure,
    gil_leave: stub_gil_leave,
    gil_release: stub_gil_release,
    gil_restore: stub_gil_restore,
    gil_check: stub_gil_check,
    operation_enter: stub_operation_enter,
    operation_leave: stub_operation_leave,
    foreign_execution_capture: stub_foreign_execution_capture,
    foreign_execution_validate: stub_foreign_execution_validate,
    runtime_is_initialized: stub_runtime_is_initialized,
    thread_state_drop_enter: stub_thread_state_drop_enter,
    thread_state_drop_cleanup: stub_runtime_is_initialized,
    thread_state_drop_leave: stub_thread_state_drop_leave,
    attached_runtime_context: stub_attached_runtime_context,
    pending_call_error: stub_pending_call_error,
    warning_emit: stub_warning_emit,
    memory_error: stub_memory_error,
    alloc_str: None,
    alloc_bytes: stub_alloc_bytes,
    alloc_bytearray: stub_alloc_bytes,
    numeric_identity_new: None,
    scalar_payload_borrowed: stub_scalar_payload_borrowed,
    float_payload: stub_float_payload,
    int_from_i64: stub_int_from_i64,
    int_from_u64: stub_int_from_u64,

    int_from_digits: stub_int_from_digits,
    int_from_f64_trunc: stub_int_from_f64_trunc,
    int_sign: stub_int_sign,

    int_from_bytes: stub_int_from_bytes,
    int_to_bytes: stub_int_to_bytes,
    int_num_bits: stub_int_num_bits,
    int_max_str_digits: stub_int_max_str_digits,
    complex_parts: stub_complex_parts,
    complex_from_doubles: stub_complex_from_doubles,
    alloc_list: stub_alloc_list,
    alloc_list_presized: stub_alloc_list_presized,
    list_append: stub_list_append,
    list_reserve_additional: stub_list_reserve_additional,
    list_mutate_indices: stub_list_mutate_indices,
    list_len: stub_list_len,
    list_item: stub_list_item,
    list_set: stub_list_set,
    list_insert: stub_list_insert,
    list_sort: stub_list_sort,
    list_reverse: stub_list_reverse,
    list_set_slice: stub_list_set_slice,
    alloc_tuple: None,
    tuple_set: None,
    tuple_len: None,
    tuple_hash_snapshot: stub_tuple_hash_snapshot,
    tuple_hidden_len: stub_tuple_len,
    structseq_type_new: stub_structseq_type_new,
    structseq_new: stub_structseq_new,
    type_runtime_slots: stub_type_runtime_slots,
    tuple_item: None,
    alloc_dict: stub_alloc_dict,
    mappingproxy_new: stub_mappingproxy_new,
    dict_resolve: stub_dict_resolve,
    dict_mutate: stub_dict_mutate,
    dict_set_with_hash: stub_dict_set_with_hash,
    dict_get: stub_dict_get,
    dict_pop: stub_dict_pop,
    dict_len: stub_dict_len,
    dict_snapshot: stub_dict_snapshot,
    dict_next: stub_dict_next,
    str_data: stub_str_data,
    unicode_new: stub_unicode_new,
    unicode_commit: stub_unicode_commit,
    unicode_intern: stub_unicode_intern,
    unicode_interning: stub_unicode_interning,
    unicode_encode: stub_unicode_encode,
    bytes_data: stub_bytes_data,
    bytes_commit: stub_bytes_commit,
    bytes_hash_snapshot: stub_bytes_hash_snapshot,
    bytes_hash_data: stub_bytes_hash_data,
    bytearray_snapshot: stub_bytearray_snapshot,
    bytearray_resize: stub_bytearray_resize,
    buffer_acquire: stub_buffer_acquire,
    buffer_release: stub_buffer_release,
    object_get_attr: stub_object_get_attr,
    type_dict_borrowed: stub_type_dict_borrowed,
    type_metadata: stub_type_metadata,
    builtin_slot_owner: stub_builtin_slot_owner,
    type_lookup_borrowed: stub_type_lookup_borrowed,
    type_modified: stub_type_modified,
    object_set_attr: stub_object_set_attr,
    descriptor_protocol: stub_descriptor_protocol,
    descriptor_get: stub_descriptor_get,
    descriptor_set: stub_descriptor_set,
    object_format: stub_object_format,
    unicode_format: stub_object_format,
    object_str: stub_object_stringify,
    object_repr: stub_object_stringify,
    object_is_true: stub_object_is_true,
    object_length: stub_object_length,
    object_get_item: stub_object_get_item,
    object_supports_subscript: stub_object_is_true,
    object_set_item: stub_object_set_item,
    object_get_iter: stub_object_stringify,
    iter_check: stub_object_is_callable,
    iter_next: stub_iter_next,
    sys_get_object_borrowed: stub_sys_get_object_borrowed,
    import_module_dict_borrowed: stub_import_module_dict_borrowed,
    import_get_module: stub_import_get_module,
    eval_get_builtins_borrowed: stub_eval_get_builtins_borrowed,
    classify_heap: None,
    object_hash: stub_object_hash,
    inc_ref: stub_inc_ref,
    dec_ref: stub_dec_ref,
    ref_count: None,
    try_mark_abi_view: stub_try_mark_abi_view,
    alloc_module: stub_alloc_module,
    alloc_extension_module: stub_alloc_extension_module,
    module_get_dict_borrowed: stub_module_get_dict_borrowed,
    import_add_module_borrowed: stub_import_add_module_borrowed,
    module_set_attr: stub_module_set_attr,
    module_capi_register: stub_module_capi_register,
    module_capi_get_state: stub_module_capi_get_state,
    module_capi_get_def: stub_module_capi_get_def,
    module_state_add: stub_module_state_add,
    module_state_find: stub_module_state_find,
    module_state_remove: stub_module_state_remove,
    module_exec_begin: stub_module_exec_begin,
    register_c_function: None,
    import_module: stub_import_module,
    initialize_extension: stub_initialize_extension,
    exception_pending: stub_exception_pending,
    pending_exception_class: stub_pending_exception_class,
    object_richcompare: stub_object_richcompare,
    object_richcompare_builtin: stub_object_richcompare_builtin,
    number_binary_op: stub_number_binary_op,
    number_unary_op: stub_number_unary_op,
    number_power: stub_number_power,
    target_python_version: stub_target_python_version,
    dict_op: stub_dict_op,
    set_op: stub_set_op,
    set_new: stub_set_new,
    set_size: stub_set_size,
    set_contains: stub_set_contains,
    set_add: stub_set_add,
    set_discard: stub_set_discard,
    object_dir: stub_object_dir,
    object_call: stub_object_call,
    object_vectorcall: stub_object_vectorcall,
    method_new: None,
    method_part: stub_method_part,
    code_inspection: stub_code_inspection,
    code_empty: stub_code_empty,
    code_from_metadata: stub_code_from_metadata,
    code_adaptive_bytes: stub_code_adaptive_bytes,
    code_class: stub_code_class,
    frame_create: stub_frame_create,
    frame_inspection: stub_frame_inspection,
    frame_thread_record: stub_frame_thread_record,
    frame_from_thread: stub_frame_from_thread,
    traceback_create: stub_traceback_create,
    traceback_inspection: stub_traceback_inspection,
    traceback_write_next: stub_traceback_write_next,
    traceback_print: stub_traceback_print,
    object_is_callable: stub_object_is_callable,
    object_classinfo_match: None,
    foreign_new: stub_foreign_new,
    report_unraisable: stub_report_unraisable,
    exception_set_field: stub_exception_set_field,
    exception_get_field: stub_exception_get_field,
    runtime_class_borrowed: None,
    exception_layout_kind: stub_exception_layout_kind,
    exception_snapshot: stub_exception_snapshot,
    exception_commit_snapshot: stub_exception_commit_snapshot,
    type_is_subtype: stub_type_is_subtype,
    take_pending_exception: stub_take_pending_exception,
    clear_pending_exception: stub_clear_pending_exception,
    with_saved_pending_exception: stub_with_saved_pending_exception,
    handled_exception_get: stub_handled_exception_get,
    handled_exception_set: stub_handled_exception_set,
    native_gc_allocate: None,
    managed_gc_control: stub_managed_gc_control,
    managed_gc_traverse: stub_managed_gc_traverse,
    managed_gc_clear: stub_managed_gc_clear,
    native_gc_track: stub_native_gc_track,
    native_gc_untrack: stub_native_gc_untrack,
    native_gc_defer: stub_native_gc_defer,
    native_gc_resume: stub_native_gc_resume,
    native_gc_deallocate: stub_native_gc_deallocate,
    native_gc_is_tracked: stub_native_gc_is_tracked,
    native_gc_is_finalized: stub_native_gc_is_finalized,
    native_gc_claim_finalizer: stub_native_gc_claim_finalizer,
    native_weakrefs_clear: stub_native_weakrefs_clear,
    weakref_new: stub_weakref_new,
    weakref_check: stub_weakref_check,
    weakref_referent: stub_weakref_referent,
    gc_collect: stub_gc_collect,
    gc_enable: stub_gc_enable,
    gc_disable: stub_gc_disable,
    gc_is_enabled: stub_gc_is_enabled,
    check_signals: stub_check_signals,
    set_interrupt: stub_set_interrupt,
    set_async_exc: stub_set_async_exc,
    interrupt_occurred: stub_interrupt_occurred,
    notify_pending_calls: stub_notify_pending_calls,
    sequence_check: stub_sequence_check,
    sequence_item: stub_sequence_item,
    object_length_hint: stub_object_length_hint,
    tuple_uses_length_hint: stub_tuple_uses_length_hint,
    exception_group_admit: stub_exception_group_admit,
    private_c_heap_contains: stub_private_c_heap_contains,
    bytes_join: stub_bytes_join,
    call_iter_new: stub_call_iter_new,
    object_bytes: stub_object_bytes,
    memoryview_new: stub_memoryview_new,
    memoryview_release: stub_memoryview_new,
    memoryview_from_buffer: stub_memoryview_from_buffer,
    memoryview_snapshot: stub_memoryview_snapshot,
    slice_new: stub_slice_new,
    slice_item: stub_tuple_item,
    object_contains: stub_object_contains,
    marshal_write: None,
    marshal_read: None,
    context_type_admit: stub_context_type_admit,
    context_new: stub_context_new,
    context_copy_current: stub_context_new,
    context_copy: stub_context_copy,
    context_enter: stub_context_transition,
    context_exit: stub_context_transition,
    context_var_new: stub_context_optional,
    context_var_get: stub_context_optional,
    context_var_set: stub_context_set,
    context_var_reset: stub_context_reset,
};

/// Return the registered hooks or the typed fail-closed bootstrap table.
/// Stubs provide ABI-safe sentinels, never alternate runtime semantics.
#[inline]
pub fn hooks_or_stubs() -> &'static RuntimeHooks {
    RUNTIME_HOOKS.get().unwrap_or(&STUB_HOOKS)
}

#[inline]
pub(crate) fn target_python_version() -> PythonVersionInfo {
    unsafe { (hooks_or_stubs().target_python_version)() }
}

/// Pins runtime lifetime and the GIL for a complete ABI bridge transaction.
///
/// Acquiring once before any bridge shard lock preserves the global lock order
/// (`runtime GIL -> bridge locks`) and avoids the inversion that would result
/// from acquiring inside `try_mark_abi_view` while address/handle shards are
/// held. Calls made from an existing Molt execution frame are a zero-acquire
/// fast path: `gil_check` observes the current owner and Drop does nothing.
/// A cold operation preserves its caller's thread/error state; only an actual
/// embedding or worker boundary is allowed to perform terminal cleanup.
pub(crate) struct RuntimeGilGuard {
    token: Option<NonZeroU64>,
}

impl RuntimeGilGuard {
    /// A cold foreign entry can run callbacks which release the GIL. Ask the
    /// execution owner to retain admission even when the lock is already held;
    /// raw GIL ownership alone does not pin RuntimeState.
    #[cfg(all(feature = "extension-loader", not(target_arch = "wasm32")))]
    pub(crate) fn enter() -> Self {
        Self {
            token: NonZeroU64::new(unsafe { (hooks_or_stubs().operation_enter)() }),
        }
    }

    #[inline]
    pub(crate) fn ensure() -> Self {
        let hooks = hooks_or_stubs();
        if unsafe { (hooks.gil_check)() } != 0 {
            Self { token: None }
        } else {
            Self {
                token: NonZeroU64::new(unsafe { (hooks.operation_enter)() }),
            }
        }
    }
}

impl Drop for RuntimeGilGuard {
    #[inline]
    fn drop(&mut self) {
        if let Some(token) = self.token {
            unsafe { (hooks_or_stubs().operation_leave)(token.get()) };
        }
    }
}
