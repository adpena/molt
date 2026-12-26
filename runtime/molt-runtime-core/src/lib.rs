//! Core API surface for molt-runtime subcrates.
//!
//! Extracted crates (molt-runtime-crypto, molt-runtime-http, etc.)
//! depend on this crate instead of the full molt-runtime.

const _: Option<&str> = option_env!("MOLT_CARGO_INPUT_MOLT_RUNTIME_CORE");

// Re-export the object model.
pub use molt_codegen_abi::attached_symbol;
pub use molt_codegen_abi::{RuntimeCallable, RuntimeCallableRef};

/// A runtime callable's typed identity and executable target, named together
/// (HF-881). The key comes from the generated catalog, never from the code
/// address, so byte-identical callables that the compiler folds stay distinct.
#[macro_export]
macro_rules! runtime_callable_ref {
    ($name:ident) => {
        $crate::RuntimeCallableRef {
            key: $crate::RuntimeCallable::$name.key(),
            target: $name as *const (),
        }
    };
}
pub use molt_obj_model::MoltObject;
pub use molt_obj_model::{opaque_handle_bits, resolve_opaque_ptr, resolve_ptr};

pub mod app_bootstrap;
pub mod cached_handle;
pub mod call_census;
mod call_census_names_generated;
pub mod cpu_count_config;
pub mod crc32;
pub mod divmod;
pub mod float_repr;
pub mod host_capabilities_generated;
pub mod integer_decimal;
pub mod molt_vec;
pub mod numeric_error_policy_generated;
pub mod numeric_ratio;
pub mod result_cache;
pub mod unicode_target;

pub use molt_codegen_abi::{CompletionStep, RUNTIME_ROOTS_FINGERPRINT, RuntimeRoot};

// ---------------------------------------------------------------------------
// Convenience helpers (mirror the signatures in molt-runtime/src/object/mod.rs)
// ---------------------------------------------------------------------------

/// Construct a `MoltObject` from its raw 64-bit NaN-boxed representation.
#[inline]
pub fn obj_from_bits(bits: u64) -> MoltObject {
    MoltObject::from_bits(bits)
}

/// Extract a raw pointer from a NaN-boxed `u64`.
///
/// Tries `MoltObject::as_ptr()` first; falls back to the pointer registry.
#[inline]
pub fn ptr_from_bits(bits: u64) -> *mut u8 {
    let obj = obj_from_bits(bits);
    if obj.is_ptr() {
        return obj.as_ptr().unwrap_or(std::ptr::null_mut());
    }
    resolve_ptr(bits).unwrap_or(std::ptr::null_mut())
}

/// Resolve an opaque runtime-owned handle from its immediate-int bits.
#[inline]
pub fn opaque_handle_ptr_from_bits(bits: u64) -> Option<*mut u8> {
    let addr = obj_from_bits(bits).as_int()?;
    if addr < 0 {
        return None;
    }
    resolve_opaque_ptr(addr as u64)
}

// ---------------------------------------------------------------------------
// Type ID constants (canonical copies — values must match molt-runtime)
// ---------------------------------------------------------------------------

mod heap_kinds_generated;

pub mod type_ids {
    pub use super::heap_kinds_generated::*;
}

pub use heap_kinds_generated::{
    ObjectShapeId, ObjectShapeLifecycleFamily, ObjectShapeResourceSlot, object_shape_is_task,
    object_shape_lifecycle_family, object_shape_resource_slot,
};

// ---------------------------------------------------------------------------
// GIL custody proof
// ---------------------------------------------------------------------------

/// Thread-affine borrowed view of permanent attached-context storage.
/// A token is never constructed by value or minted at a runtime operation.
#[repr(transparent)]
pub struct PyToken {
    storage: molt_codegen_abi::AttachedExecutionContextStorage,
    _not_send_sync: std::marker::PhantomData<std::rc::Rc<()>>,
}

impl PyToken {
    /// # Safety
    /// `context` addresses initialized permanent context storage for this
    /// thread, under live GIL/lifetime custody for the entire returned borrow.
    #[inline(always)]
    pub unsafe fn from_attached_context<'scope>(context: u64) -> &'scope Self {
        assert_ne!(context, 0, "missing attached execution context");
        unsafe { &*std::ptr::with_exposed_provenance::<Self>(context as usize) }
    }

    #[inline(always)]
    pub fn attached_context(&self) -> u64 {
        std::ptr::from_ref(self) as u64
    }

    #[inline(always)]
    pub fn thread_record_address(&self) -> u64 {
        self.storage.thread_record()
    }
}
const _: () = {
    assert!(
        std::mem::size_of::<PyToken>()
            == std::mem::size_of::<molt_codegen_abi::AttachedExecutionContextStorage>()
    );
    assert!(std::mem::offset_of!(PyToken, storage) == 0);
};

/// RAII guard that releases the GIL on creation and re-acquires on drop.
///
/// In the real runtime, this delegates to `molt-runtime`'s
/// `concurrency::GilReleaseGuard` via `#[no_mangle]` FFI functions.
/// The token preserves GIL depth so nested releases work correctly.
pub struct GilReleaseGuard {
    token: molt_codegen_abi::GilSuspensionToken,
    _not_send_sync: std::marker::PhantomData<std::rc::Rc<()>>,
}

impl GilReleaseGuard {
    /// Suspend current-thread GIL custody until this guard is dropped.
    ///
    /// # Panics
    ///
    /// Panics when the current thread does not hold the runtime GIL.
    #[inline]
    pub fn suspend() -> Self {
        let token = molt_codegen_abi::GilSuspensionToken::from_abi(unsafe {
            ffi::molt_gil_release_guard()
        });
        Self {
            token,
            _not_send_sync: std::marker::PhantomData,
        }
    }
}

impl Drop for GilReleaseGuard {
    #[inline]
    fn drop(&mut self) {
        unsafe { ffi::molt_gil_reacquire_guard(self.token.encode()) };
    }
}

/// Profile-conditional FFI-boundary body dispatch shared by every catching
/// GIL-entry macro (`with_gil_entry!` and `with_core_gil!` in this crate, plus
/// `molt-runtime`'s `with_gil_entry!`).  This is the single source of truth for
/// the FFI panic contract: centralising the `cfg(panic = ...)` selection here
/// is what keeps the historical macro copies from drifting apart (the audit's
/// Finding 4).
///
/// # Panic contract
///
/// Every `$body` used through a catching GIL-entry macro is required to
/// propagate **all Python-level error conditions explicitly** — set a pending
/// Python exception (e.g. `rt_raise_str` / `raise_exception`) and return the
/// runtime error sentinel — and must **never** rely on a Rust panic to surface
/// a recoverable Python error.  The only reachable panic is therefore a genuine
/// runtime *invariant violation* (a compiler/runtime bug: a poisoned lock, a
/// corrupted allocator, an unreachable branch), which is not a recoverable
/// Python exception and for which aborting the process is the correct,
/// fail-closed behavior.
///
/// Dispatch is on the crate panic strategy, fixed per build profile:
///
/// * `panic = "unwind"` (dev / dev-fast / release-fast — tests + CI): wrap
///   `$body` in `catch_unwind` as a defense-in-depth net so an invariant
///   violation becomes a catchable `RuntimeError` instead of an abort, and so
///   no unwind ever crosses the `extern "C"` boundary (which would be UB).
///
/// * `panic = "abort"` (release-output / wasm-release — the SHIPPED runtime):
///   `catch_unwind` is a documented no-op (the process aborts *at* the panic
///   site, before unwinding), so the catch is `cfg`-eliminated before codegen
///   and `$body` runs directly.  This is sound because the contract guarantees
///   the only reachable panics are invariant violations, for which abort is
///   correct.  Under this profile the FFI entry point genuinely contains no
///   `catch_unwind` — making the `Cargo.toml` `release-output` claim true.
///
/// The `raise: |msg| { .. }` fragment is a caller-supplied statement block run,
/// with `msg: &str` in scope, only on the `panic = "unwind"` catch path; it
/// sets the pending Python exception.  Under `panic = "abort"` it is
/// `cfg`-eliminated and never expanded into reachable code.
#[doc(hidden)]
#[macro_export]
macro_rules! with_gil_entry_body {
    // panic = "unwind": keep the catch_unwind defense-in-depth net.
    (@unwind |$msg:ident| $raise:block, $body:expr) => {{
        match ::std::panic::catch_unwind(::std::panic::AssertUnwindSafe(|| $body)) {
            Ok(val) => val,
            Err(payload) => {
                let __payload_msg: String = if let Some(s) = payload.downcast_ref::<&str>() {
                    s.to_string()
                } else if let Some(s) = payload.downcast_ref::<String>() {
                    s.clone()
                } else {
                    "unknown panic in FFI boundary".to_string()
                };
                let $msg: &str = &__payload_msg;
                $raise;
                // SAFETY: All FFI return types used with these macros (u64, i64,
                // i32, f64, *mut u8, *const u8, bool, ()) are safely zero-
                // initializable. The caller checks for the pending exception
                // before using this value.
                #[allow(unused_unsafe)]
                unsafe {
                    ::std::mem::zeroed()
                }
            }
        }
    }};
    // panic = "abort": catch_unwind is a no-op; run the body directly.
    (@abort |$msg:ident| $raise:block, $body:expr) => {{ $body }};
    // Entry: dispatch on the crate panic strategy, which is fixed per build
    // profile and known at compile time.  Exactly one of the two arms below is
    // `cfg`-compiled, and it is the *single tail expression* of this block — so
    // a diverging body (`!`, e.g. a bare `loop {}`) does not trip a spurious
    // `unreachable_code` warning (which an intermediate `let` binding would).
    (raise: |$msg:ident| $raise:block, $body:expr) => {{
        #[cfg(panic = "unwind")]
        {
            $crate::with_gil_entry_body!(@unwind |$msg| $raise, $body)
        }
        #[cfg(not(panic = "unwind"))]
        {
            $crate::with_gil_entry_body!(@abort |$msg| $raise, $body)
        }
    }};
}

/// Execute a body while holding the runtime GIL.
///
/// The FFI panic contract (catch under `panic = "unwind"`, direct under
/// `panic = "abort"`) is centralised in [`with_gil_entry_body!`].
#[macro_export]
macro_rules! with_gil_entry {
    ($py:ident, $body:expr) => {{
        let __gil_guard = $crate::CoreGilGuard::new();
        // SAFETY: the guard remains live across the complete macro body, and
        // the non-Clone token is only exposed to that body by reference.
        let __py_token = unsafe { __gil_guard.__token_unchecked() };
        let $py = &__py_token;

        $crate::with_gil_entry_body!(raise: |__msg| {
            $crate::rt_raise_str($py, $crate::BuiltinExc::RuntimeError, __msg);
        }, $body)
    }};
}

/// Borrow permanent execution storage already admitted by the caller. Panic
/// conversion uses that same token and never re-enters the GIL or TLS.
#[macro_export]
macro_rules! with_attached_entry {
    ($context:expr, $py:ident, $body:expr) => {{
        let $py: &$crate::PyToken = $context;
        $crate::with_gil_entry_body!(raise: |__msg| {
            $crate::rt_raise_str($py, $crate::BuiltinExc::RuntimeError, __msg);
        }, $body)
    }};
}

/// Non-catching attached body, retaining the owning export's panic policy.
#[macro_export]
macro_rules! with_attached_entry_nopanic {
    ($context:expr, $py:ident, { $($body:tt)* }) => {{
        let $py: &$crate::PyToken = $context;
        $($body)*
    }};
    ($context:expr, $py:ident, $body:expr) => {{
        let $py: &$crate::PyToken = $context;
        $body
    }};
}

// ---------------------------------------------------------------------------
// GIL acquisition — function-pointer dispatch so extracted crates can acquire
// the GIL without depending on molt-runtime.
// ---------------------------------------------------------------------------

use std::sync::atomic::{AtomicPtr, Ordering};

/// CoreGilToken is an alias for PyToken — both represent proof that the GIL is held.
/// This unifies the token type so bridge functions (which take &PyToken) work seamlessly
/// with with_core_gil! (which produces a CoreGilToken).
pub type CoreGilToken = PyToken;

/// GIL vtable — function pointers for acquire/release.
/// Populated by molt-runtime at init time.
#[repr(C)]
pub struct GilVtable {
    /// Acquire the GIL. Returns an opaque guard value.
    /// The guard must be passed to `release` when done.
    pub acquire: unsafe extern "C" fn() -> u64,
    /// Release the GIL. Takes the guard value from acquire.
    pub release: unsafe extern "C" fn(u64),
    /// Check if the GIL is currently held by this thread.
    pub is_held: unsafe extern "C" fn() -> bool,
    /// Borrow the context of the same-thread guard just acquired.
    pub context: unsafe extern "C" fn() -> u64,
}

static GIL_VTABLE: AtomicPtr<GilVtable> = AtomicPtr::new(std::ptr::null_mut());

fn install_gil_vtable(
    slot: &AtomicPtr<GilVtable>,
    vtable: &'static GilVtable,
) -> Result<(), *mut GilVtable> {
    let ptr = vtable as *const GilVtable as *mut GilVtable;
    match slot.compare_exchange(
        std::ptr::null_mut(),
        ptr,
        Ordering::AcqRel,
        Ordering::Acquire,
    ) {
        Ok(_) => Ok(()),
        Err(installed) if installed == ptr => Ok(()),
        Err(installed) => Err(installed),
    }
}

/// Publish the process-wide GIL authority before extracted runtime code runs.
/// Re-publishing the same static table is idempotent; replacement is rejected.
///
/// # Safety
///
/// Every function pointer must remain valid for the process lifetime and must
/// implement the encoded acquire/release custody contract.
pub unsafe fn set_gil_vtable(vtable: &'static GilVtable) {
    assert!(
        install_gil_vtable(&GIL_VTABLE, vtable).is_ok(),
        "attempted to replace the process GIL vtable authority"
    );
}

/// Acquire the GIL via the vtable. Panics if vtable not initialized.
#[inline]
fn core_gil_acquire() -> u64 {
    let ptr = GIL_VTABLE.load(Ordering::Acquire);
    assert!(
        !ptr.is_null(),
        "GIL vtable not initialized — call molt_runtime_init() first"
    );
    unsafe { ((*ptr).acquire)() }
}

/// Release the GIL via the vtable.
#[inline]
fn core_gil_release(guard: u64) {
    let ptr = GIL_VTABLE.load(Ordering::Acquire);
    assert!(
        !ptr.is_null(),
        "GIL vtable disappeared while encoded custody was live"
    );
    unsafe { ((*ptr).release)(guard) }
}

/// RAII guard for GIL acquisition, usable from any crate.
pub struct CoreGilGuard {
    guard_token: u64,
    context: u64,
    _not_send_sync: std::marker::PhantomData<std::rc::Rc<()>>,
}

impl CoreGilGuard {
    #[inline]
    pub fn new() -> Self {
        let guard_token = core_gil_acquire();
        let vtable = GIL_VTABLE.load(Ordering::Acquire);
        let context = unsafe { ((*vtable).context)() };
        Self {
            guard_token,
            context,
            _not_send_sync: std::marker::PhantomData,
        }
    }

    #[inline]
    #[doc(hidden)]
    pub unsafe fn __token_unchecked(&self) -> &CoreGilToken {
        unsafe { PyToken::from_attached_context(self.context) }
    }
}

impl Default for CoreGilGuard {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for CoreGilGuard {
    #[inline]
    fn drop(&mut self) {
        core_gil_release(self.guard_token);
    }
}

/// Cross-crate GIL entry macro — equivalent to `with_gil_entry!` but works from
/// any crate.
///
/// The FFI panic contract (catch under `panic = "unwind"`, direct under
/// `panic = "abort"`) is centralised in [`with_gil_entry_body!`].
#[macro_export]
macro_rules! with_core_gil {
    ($py:ident, $body:expr) => {{ $crate::with_gil_entry!($py, $body) }};
}

#[cfg(test)]
mod gil_tests {
    use super::{GilVtable, install_gil_vtable};
    use std::sync::atomic::AtomicPtr;

    unsafe extern "C" fn acquire_one() -> u64 {
        1
    }

    unsafe extern "C" fn acquire_two() -> u64 {
        2
    }

    unsafe extern "C" fn release(_: u64) {}

    unsafe extern "C" fn held() -> bool {
        true
    }

    static FIRST: GilVtable = GilVtable {
        acquire: acquire_one,
        release,
        is_held: held,
        context: acquire_one,
    };
    static SECOND: GilVtable = GilVtable {
        acquire: acquire_two,
        release,
        is_held: held,
        context: acquire_one,
    };

    #[test]
    fn gil_vtable_is_single_assignment_and_idempotent_for_same_authority() {
        let slot = AtomicPtr::new(std::ptr::null_mut());
        assert!(install_gil_vtable(&slot, &FIRST).is_ok());
        assert!(install_gil_vtable(&slot, &FIRST).is_ok());
        assert!(install_gil_vtable(&slot, &SECOND).is_err());
    }
}

// ---------------------------------------------------------------------------
// FFI — extern "C" declarations resolved by the linker from molt-runtime.
//
// These are the REAL runtime functions.  Each one has a matching
// `#[no_mangle] pub extern "C"` definition in molt-runtime (object/ops.rs,
// object/builders.rs, builtins/exceptions.rs, c_api.rs, etc.).
//
// Because every final binary links both molt-runtime and the extracted
// crates into a single artifact, the linker resolves these symbols
// automatically — no function-pointer tables, no traits, no init step.
// ---------------------------------------------------------------------------

pub mod ffi {
    //! Raw `extern "C"` imports from `molt-runtime`.
    //!
    //! Extracted crates can call these directly.  Safe wrappers are provided
    //! in the parent module for the most common operations.

    unsafe extern "C" {
        #[link_name = molt_codegen_abi::attached_symbol!("molt_memoryview_new")]
        pub fn molt_memoryview_new(context: u64, bits: u64) -> u64;
        #[link_name = molt_codegen_abi::attached_symbol!("molt_memoryview_tobytes")]
        pub fn molt_memoryview_tobytes(context: u64, bits: u64) -> u64;

        /// Canonical owned iteration transport. Writes an owned value and
        /// returns false for an item, true for exhaustion, or None on error.
        #[link_name = molt_codegen_abi::attached_symbol!("molt_iter_next_unboxed")]
        pub fn molt_iter_next_unboxed(context: u64, iter_bits: u64, value_out_bits: u64) -> u64;

        // -- Object allocation (c_api.rs) ------------------------------------

        /// Allocate a new string object from raw UTF-8 bytes.
        /// Returns the NaN-boxed `u64` handle (0/None on OOM).
        #[link_name = molt_codegen_abi::attached_symbol!("molt_string_from")]
        pub fn molt_string_from(context: u64, data: *const u8, len: u64) -> u64;

        /// Allocate a new bytes object from raw data.
        /// Returns the NaN-boxed `u64` handle.
        #[link_name = molt_codegen_abi::attached_symbol!("molt_bytes_from")]
        pub fn molt_bytes_from(context: u64, data: *const u8, len: u64) -> u64;

        /// Read the raw data pointer from a string handle.
        /// Writes the byte length into `*out_len`.
        #[link_name = molt_codegen_abi::attached_symbol!("molt_string_as_ptr")]
        pub fn molt_string_as_ptr(context: u64, string_bits: u64, out_len: *mut u64) -> *const u8;

        /// Read the raw data pointer from a bytes handle.
        /// Writes the byte length into `*out_len`.
        #[link_name = molt_codegen_abi::attached_symbol!("molt_bytes_as_ptr")]
        pub fn molt_bytes_as_ptr(context: u64, bytes_bits: u64, out_len: *mut u64) -> *const u8;

        /// Allocate a generic object with `size` user-data bytes.
        #[link_name = molt_codegen_abi::attached_symbol!("molt_alloc")]
        pub fn molt_alloc(context: u64, size_bits: u64) -> u64;

        /// Allocate a tuple from a C array of NaN-boxed elements.
        #[link_name = molt_codegen_abi::attached_symbol!("molt_tuple_from_array")]
        pub fn molt_tuple_from_array(context: u64, items: *const u64, len: u64) -> u64;

        /// Allocate a list from a C array of NaN-boxed elements.
        #[link_name = molt_codegen_abi::attached_symbol!("molt_list_from_array")]
        pub fn molt_list_from_array(context: u64, items: *const u64, len: u64) -> u64;

        /// Allocate a dict from parallel key/value C arrays.
        #[link_name = molt_codegen_abi::attached_symbol!("molt_dict_from_pairs")]
        pub fn molt_dict_from_pairs(
            context: u64,
            keys: *const u64,
            values: *const u64,
            len: u64,
        ) -> u64;

        /// Allocate a new empty dict with the given capacity hint.
        #[link_name = molt_codegen_abi::attached_symbol!("molt_dict_new")]
        pub fn molt_dict_new(context: u64, capacity_bits: u64) -> u64;

        // -- Scalar constructors (c_api.rs) ----------------------------------

        /// Box an `i64` into a NaN-boxed int handle.
        #[link_name = molt_codegen_abi::attached_symbol!("molt_int_from_i64")]
        pub fn molt_int_from_i64(context: u64, value: i64) -> u64;

        // -- Reference counting (object/ops.rs) ------------------------------

        /// Increment the reference count for a NaN-boxed object.
        #[link_name = molt_codegen_abi::attached_symbol!("molt_inc_ref_obj")]
        pub fn molt_inc_ref_obj(context: u64, bits: u64);

        /// Decrement the reference count for a NaN-boxed object.
        #[link_name = molt_codegen_abi::attached_symbol!("molt_dec_ref_obj")]
        pub fn molt_dec_ref_obj(context: u64, bits: u64);

        /// Release a temporary without replacing either pending-error channel.
        #[link_name = molt_codegen_abi::attached_symbol!("__molt_runtime_release_protected_value")]
        pub fn __molt_runtime_release_protected_value(context: u64, bits: u64);

        /// Batched inc-ref: adds `count` to the refcount in one atomic op.
        /// Returns `bits` unchanged (for chaining).
        #[link_name = molt_codegen_abi::attached_symbol!("molt_inc_ref_n")]
        pub fn molt_inc_ref_n(context: u64, bits: u64, count: u32) -> u64;

        /// Batched dec-ref: decrements `count` times (each may trigger dealloc).
        #[link_name = molt_codegen_abi::attached_symbol!("molt_dec_ref_n")]
        pub fn molt_dec_ref_n(context: u64, bits: u64, count: u32);

        // -- Low-level pointer refcount (object/mod.rs) ----------------------

        /// Increment refcount given a raw object pointer.
        #[link_name = molt_codegen_abi::attached_symbol!("molt_inc_ref")]
        pub fn molt_inc_ref(context: u64, ptr: *mut u8);

        /// Decrement refcount given a raw object pointer.
        #[link_name = molt_codegen_abi::attached_symbol!("molt_dec_ref")]
        pub fn molt_dec_ref(context: u64, ptr: *mut u8);

        // -- Exception machinery (builtins/exceptions.rs) --------------------

        /// Raise the canonical diagnostic exception of an `ExcKind` code.
        /// Empty messages carry no arguments; nonempty messages carry one
        /// string argument.
        #[link_name = molt_codegen_abi::attached_symbol!("molt_bridge_raise_exception")]
        pub fn molt_bridge_raise_exception(
            context: u64,
            kind_code: u16,
            msg_ptr: *const u8,
            msg_len: usize,
        ) -> u64;

        /// The owned class of an `ExcKind` code; None with SystemError pending
        /// when the code is invalid or its module row is unavailable.
        #[link_name = molt_codegen_abi::attached_symbol!("molt_bridge_exception_class")]
        pub fn molt_bridge_exception_class(context: u64, kind_code: u16) -> u64;

        /// Create a new exception object.
        /// `kind_bits`: NaN-boxed string for the exception class name.
        /// `args_bits`: NaN-boxed tuple of arguments.
        #[link_name = molt_codegen_abi::attached_symbol!("molt_exception_new")]
        pub fn molt_exception_new(context: u64, kind_bits: u64, args_bits: u64) -> u64;

        /// Construct from an actual owning module exception class.
        #[link_name = molt_codegen_abi::attached_symbol!("molt_exception_new_from_class")]
        pub fn molt_exception_new_from_class(context: u64, class_bits: u64, args_bits: u64) -> u64;

        /// Create a new exception object from a canonical builtin exception tag.
        /// `tag`: frontend/runtime agreed builtin-exception constructor tag.
        /// `args_bits`: NaN-boxed tuple of arguments.
        #[link_name = molt_codegen_abi::attached_symbol!("molt_exception_new_builtin")]
        pub fn molt_exception_new_builtin(context: u64, tag: u64, args_bits: u64) -> u64;

        /// Match an exception object against a canonical builtin exception tag.
        #[link_name = molt_codegen_abi::attached_symbol!("molt_exception_match_builtin")]
        pub fn molt_exception_match_builtin(context: u64, exc_bits: u64, tag: u64) -> u64;

        /// Raise an already-constructed exception object.
        /// Records it into the current exception slot. Returns None bits.
        #[link_name = molt_codegen_abi::attached_symbol!("molt_raise")]
        pub fn molt_raise(context: u64, exc_bits: u64) -> u64;

        /// Returns 1 if an exception is pending, 0 otherwise.
        #[link_name = molt_codegen_abi::attached_symbol!("molt_exception_pending")]
        pub fn molt_exception_pending(context: u64) -> u64;

        /// Returns the currently active exception handle (or None).
        #[link_name = molt_codegen_abi::attached_symbol!("molt_exception_active")]
        pub fn molt_exception_active(context: u64) -> u64;

        /// Clears the pending exception, returning None.
        #[link_name = molt_codegen_abi::attached_symbol!("molt_exception_clear")]
        pub fn molt_exception_clear(context: u64) -> u64;

        /// Returns the last recorded exception handle (for `sys.last_value`).
        #[link_name = molt_codegen_abi::attached_symbol!("molt_exception_last")]
        pub fn molt_exception_last(context: u64) -> u64;

        /// Push an exception-handler frame onto the exception stack.
        #[link_name = molt_codegen_abi::attached_symbol!("molt_exception_stack_enter")]
        pub fn molt_exception_stack_enter(context: u64) -> u64;

        /// Pop an exception-handler frame from the exception stack.
        #[link_name = molt_codegen_abi::attached_symbol!("molt_exception_stack_exit")]
        pub fn molt_exception_stack_exit(context: u64, prev_bits: u64) -> u64;

        /// Get the exception kind string from an exception handle.
        #[link_name = molt_codegen_abi::attached_symbol!("molt_exception_kind")]
        pub fn molt_exception_kind(context: u64, exc_bits: u64) -> u64;

        /// Get the message string from an exception handle.
        #[link_name = molt_codegen_abi::attached_symbol!("molt_exception_message")]
        pub fn molt_exception_message(context: u64, exc_bits: u64) -> u64;

        // -- Truthiness / type introspection (object/ops.rs) -----------------

        /// Returns 1 if the value is truthy, 0 otherwise, -1 on error.
        #[link_name = molt_codegen_abi::attached_symbol!("molt_is_truthy")]
        pub fn molt_is_truthy(context: u64, val: u64) -> i64;

        /// Fast truthy check for known-int values.  Zero is falsy.
        /// Falls back to `molt_is_truthy` for unexpected types.
        #[link_name = molt_codegen_abi::attached_symbol!("molt_is_truthy_int")]
        pub fn molt_is_truthy_int(context: u64, bits: u64) -> i64;

        /// GIL-free truthy for known-int.  No GIL, no catch_unwind, no signal checks.
        #[link_name = molt_codegen_abi::attached_symbol!("molt_is_truthy_int_nogil")]
        pub fn molt_is_truthy_int_nogil(context: u64, bits: u64) -> i64;

        /// Fast truthy check for known-bool values.  `False` is falsy.
        /// Falls back to `molt_is_truthy` for unexpected types.
        #[link_name = molt_codegen_abi::attached_symbol!("molt_is_truthy_bool")]
        pub fn molt_is_truthy_bool(context: u64, bits: u64) -> i64;

        /// GIL-free truthy for known-bool.  No GIL, no catch_unwind, no signal checks.
        #[link_name = molt_codegen_abi::attached_symbol!("molt_is_truthy_bool_nogil")]
        pub fn molt_is_truthy_bool_nogil(context: u64, bits: u64) -> i64;

        /// Raw-register list[int] getitem: raw i64 index in, raw i64 value out.
        #[link_name = molt_codegen_abi::attached_symbol!("molt_list_int_getitem_raw")]
        pub fn molt_list_int_getitem_raw(context: u64, list_bits: u64, raw_index: i64) -> i64;

        /// Raw-register list[int] getitem with IndexError semantics.
        #[link_name = molt_codegen_abi::attached_symbol!("molt_list_int_getitem_raw_checked")]
        pub fn molt_list_int_getitem_raw_checked(
            context: u64,
            list_bits: u64,
            raw_index: i64,
        ) -> i64;

        /// Returns a NaN-boxed `type` object for the given value.
        #[link_name = molt_codegen_abi::attached_symbol!("molt_type_of")]
        pub fn molt_type_of(context: u64, val_bits: u64) -> u64;

        // -- Conversions (object/ops.rs) -------------------------------------

        /// Convert any value to its `str()` representation (NaN-boxed string).
        #[link_name = molt_codegen_abi::attached_symbol!("molt_str_from_obj")]
        pub fn molt_str_from_obj(context: u64, val_bits: u64) -> u64;

        /// Convert any value to its `repr()` representation (NaN-boxed string).
        #[link_name = molt_codegen_abi::attached_symbol!("molt_repr_from_obj")]
        pub fn molt_repr_from_obj(context: u64, val_bits: u64) -> u64;

        /// Convert a value to int (like `int(x)`).
        #[link_name = molt_codegen_abi::attached_symbol!("molt_int_from_obj")]
        pub fn molt_int_from_obj(
            context: u64,
            val_bits: u64,
            base_bits: u64,
            has_base_bits: u64,
        ) -> u64;

        /// Convert a value to float (like `float(x)`).
        #[link_name = molt_codegen_abi::attached_symbol!("molt_float_from_obj")]
        pub fn molt_float_from_obj(context: u64, val_bits: u64) -> u64;

        /// The boxed word for a float that keeps its bits (runtime spec 2.1.1).
        #[link_name = molt_codegen_abi::attached_symbol!("__molt_float_result_bits")]
        pub fn __molt_float_result_bits(context: u64, val: f64) -> u64;

        // -- Fast-path bound-method dispatch ----------------------------------

        /// Fast-path `list.append(elem)` via bound method bits.
        #[link_name = molt_codegen_abi::attached_symbol!("molt_fast_list_append")]
        pub fn molt_fast_list_append(context: u64, method_bits: u64, elem_bits: u64) -> u64;

        /// Fast-path `str.join(iterable)` via bound method bits.
        #[link_name = molt_codegen_abi::attached_symbol!("molt_fast_str_join")]
        pub fn molt_fast_str_join(context: u64, method_bits: u64, iterable_bits: u64) -> u64;

        /// Fast-path `dict.get(key, default)` via bound method bits.
        #[link_name = molt_codegen_abi::attached_symbol!("molt_fast_dict_get")]
        pub fn molt_fast_dict_get(
            context: u64,
            method_bits: u64,
            key_bits: u64,
            default_bits: u64,
        ) -> u64;

        // -- Collection operations -------------------------------------------

        /// Append a value to a list. Returns None on success.
        #[link_name = molt_codegen_abi::attached_symbol!("molt_list_append")]
        pub fn molt_list_append(context: u64, list_bits: u64, val_bits: u64) -> u64;

        /// Pop an element from a list at the given index.
        #[link_name = molt_codegen_abi::attached_symbol!("molt_list_pop")]
        pub fn molt_list_pop(context: u64, list_bits: u64, index_bits: u64) -> u64;

        /// Extend a list with elements from another iterable.
        #[link_name = molt_codegen_abi::attached_symbol!("molt_list_extend")]
        pub fn molt_list_extend(context: u64, list_bits: u64, other_bits: u64) -> u64;

        /// Dict subscript get with default.
        #[link_name = molt_codegen_abi::attached_symbol!("molt_dict_get")]
        pub fn molt_dict_get(context: u64, dict_bits: u64, key_bits: u64, default_bits: u64)
        -> u64;

        /// Dict subscript set.
        #[link_name = molt_codegen_abi::attached_symbol!("molt_dict_set")]
        pub fn molt_dict_set(context: u64, dict_bits: u64, key_bits: u64, val_bits: u64) -> u64;

        /// Check if a string contains a substring. Returns bool bits.
        #[link_name = molt_codegen_abi::attached_symbol!("molt_str_contains")]
        pub fn molt_str_contains(context: u64, container_bits: u64, item_bits: u64) -> u64;

        /// Check if a list contains a value. Returns bool bits.
        #[link_name = molt_codegen_abi::attached_symbol!("molt_list_contains")]
        pub fn molt_list_contains(context: u64, container_bits: u64, item_bits: u64) -> u64;

        /// Check if a dict contains a key. Returns bool bits.
        #[link_name = molt_codegen_abi::attached_symbol!("molt_dict_contains")]
        pub fn molt_dict_contains(context: u64, container_bits: u64, item_bits: u64) -> u64;

        /// String equality check. Returns bool bits.
        #[link_name = molt_codegen_abi::attached_symbol!("molt_string_eq")]
        pub fn molt_string_eq(context: u64, a: u64, b: u64) -> u64;

        // -- Sequence unpacking (object/ops.rs) ------------------------------

        /// Unpack a sequence into `expected_count` elements written to `output_ptr`.
        /// Returns 0 on success, None bits on error.
        #[link_name = molt_codegen_abi::attached_symbol!("molt_unpack_sequence")]
        pub fn molt_unpack_sequence(
            context: u64,
            seq_bits: u64,
            expected_count: u64,
            output_ptr: *mut u64,
        ) -> u64;

        // -- GIL release/re-acquire (concurrency/gil.rs) ----------------------

        /// Release the GIL and return an opaque token encoding the saved depth.
        /// Resolved by `molt-runtime`'s concurrency::gil module.
        pub fn molt_gil_release_guard() -> u64;

        /// Re-acquire the GIL using the token returned by `molt_gil_release_guard`.
        pub fn molt_gil_reacquire_guard(token: u64);

        // -- Target-version gate (object/ops_sys.rs) -------------------------

        /// `1` when the configured target Python is `>= major.minor`, else `0`.
        /// Lets satellite stdlib modules version-gate behavior identically to
        /// their in-tree twin (the host owns the target-version state).
        #[link_name = molt_codegen_abi::attached_symbol!("molt_runtime_target_at_least")]
        pub fn molt_runtime_target_at_least(context: u64, major: i64, minor: i64) -> i64;
    }
}

// ---------------------------------------------------------------------------
// Safe wrapper helpers — ergonomic Rust API over the raw FFI.
//
// These let extracted crates write idiomatic Rust without unsafe blocks
// for the most common runtime operations.
// ---------------------------------------------------------------------------

/// Allocate a new Molt string from a Rust `&str`. Returns the NaN-boxed handle.
/// Returns `MoltObject::none().bits()` on allocation failure.
#[inline]
pub fn rt_string_from(py: &PyToken, s: &str) -> u64 {
    unsafe { ffi::molt_string_from(py.attached_context(), s.as_ptr(), s.len() as u64) }
}

/// Allocate a new Molt string from raw bytes. Returns the NaN-boxed handle.
#[inline]
pub fn rt_string_from_bytes(py: &PyToken, bytes: &[u8]) -> u64 {
    unsafe { ffi::molt_string_from(py.attached_context(), bytes.as_ptr(), bytes.len() as u64) }
}

/// Allocate a new Molt bytes object. Returns the NaN-boxed handle.
#[inline]
pub fn rt_bytes_from(py: &PyToken, bytes: &[u8]) -> u64 {
    unsafe { ffi::molt_bytes_from(py.attached_context(), bytes.as_ptr(), bytes.len() as u64) }
}

/// Return the singleton `None` handle.
#[inline]
pub fn rt_none() -> u64 {
    MoltObject::none().bits()
}

/// Box a Rust `i64` into a NaN-boxed int handle.
#[inline]
pub fn rt_int(py: &PyToken, value: i64) -> u64 {
    unsafe { ffi::molt_int_from_i64(py.attached_context(), value) }
}

/// Box a Rust `f64` into a NaN-boxed float handle.
#[inline]
pub fn rt_float(value: f64) -> u64 {
    MoltObject::from_float(value).bits()
}

/// Box a float that keeps its bits: a value read from external bits
/// (`struct`, `array`, a math result) rather than computed (runtime spec
/// 2.1.1, HF-833). Only a payload or negative quiet NaN allocates.
#[inline]
pub fn rt_float_result_bits(py: &PyToken, value: f64) -> u64 {
    unsafe { ffi::__molt_float_result_bits(py.attached_context(), value) }
}

/// Allocate a tuple from a slice of NaN-boxed elements.
#[inline]
pub fn rt_tuple(py: &PyToken, elems: &[u64]) -> u64 {
    unsafe { ffi::molt_tuple_from_array(py.attached_context(), elems.as_ptr(), elems.len() as u64) }
}

/// Allocate a list from a slice of NaN-boxed elements.
#[inline]
pub fn rt_list(py: &PyToken, elems: &[u64]) -> u64 {
    unsafe { ffi::molt_list_from_array(py.attached_context(), elems.as_ptr(), elems.len() as u64) }
}

/// Allocate a new empty dict with optional capacity hint.
#[inline]
pub fn rt_dict(py: &PyToken, capacity: usize) -> u64 {
    unsafe {
        ffi::molt_dict_new(
            py.attached_context(),
            MoltObject::from_int(capacity as i64).bits(),
        )
    }
}

/// Increment the reference count for a NaN-boxed object handle.
#[inline]
pub fn rt_inc_ref(py: &PyToken, bits: u64) {
    unsafe { ffi::molt_inc_ref_obj(py.attached_context(), bits) }
}

/// Decrement the reference count for a NaN-boxed object handle.
#[inline]
pub fn rt_dec_ref(py: &PyToken, bits: u64) {
    unsafe { ffi::molt_dec_ref_obj(py.attached_context(), bits) }
}

/// Static retirement policy for one live owned runtime value.
///
/// # Safety
/// Implementations must consume exactly one reference while the caller holds
/// the runtime GIL. Immediate values require no release.
pub unsafe trait RuntimeValueRelease {
    /// Consume one owned reference to a runtime value.
    ///
    /// # Safety
    /// The caller must hold the runtime GIL and transfer exactly one live owned
    /// reference represented by `bits`. Immediate values require no release.
    unsafe fn release(py: &PyToken, bits: u64);
}

/// Ordinary semantic retirement preserves native deallocator error visibility.
pub enum RuntimeReferenceRelease {}
unsafe impl RuntimeValueRelease for RuntimeReferenceRelease {
    #[inline]
    unsafe fn release(py: &PyToken, bits: u64) {
        rt_dec_ref(py, bits);
    }
}

/// Explicit cleanup that suppresses errors produced while releasing an owner.
pub enum ProtectedRuntimeReferenceRelease {}
unsafe impl RuntimeValueRelease for ProtectedRuntimeReferenceRelease {
    #[inline]
    unsafe fn release(py: &PyToken, bits: u64) {
        unsafe { ffi::__molt_runtime_release_protected_value(py.attached_context(), bits) };
    }
}

pub type OwnedRuntimeValue<'py> = RuntimeValueOwner<'py, RuntimeReferenceRelease>;
pub type ProtectedRuntimeValue<'py> = RuntimeValueOwner<'py, ProtectedRuntimeReferenceRelease>;

/// One runtime value owned under the caller's GIL custody. Immediate values,
/// including positive zero (raw bits zero), follow the same ownership contract.
pub struct RuntimeValueOwner<'py, P: RuntimeValueRelease> {
    bits: u64,
    py: &'py PyToken,
    policy: std::marker::PhantomData<P>,
}

impl<'py, P: RuntimeValueRelease> RuntimeValueOwner<'py, P> {
    /// Adopt exactly one owned reference returned by a runtime operation.
    ///
    /// # Safety
    /// `bits` must be a live value whose reference is transferred to this guard.
    #[inline]
    pub unsafe fn from_owned_bits(py: &'py PyToken, bits: u64) -> Self {
        Self {
            bits,
            py,
            policy: std::marker::PhantomData,
        }
    }

    #[inline]
    pub fn retain(py: &'py PyToken, bits: u64) -> Self {
        rt_inc_ref(py, bits);
        Self {
            bits,
            py,
            policy: std::marker::PhantomData,
        }
    }

    #[inline]
    pub fn bits(&self) -> u64 {
        self.bits
    }

    /// Borrow immutable string storage while both this owner and GIL custody live.
    /// No additional reference or allocation is created. `None` comes with a
    /// pending exception, as from [`rt_string_as_bytes`].
    ///
    /// ```compile_fail
    /// use molt_runtime_core::{OwnedRuntimeValue, PyToken};
    /// fn escape(py: &PyToken, owner: OwnedRuntimeValue<'_>) -> &'static [u8] {
    ///     owner.string_bytes(py).unwrap()
    /// }
    /// ```
    #[inline]
    pub fn string_bytes<'view>(&'view self, py: &'view PyToken) -> Option<&'view [u8]> {
        // SAFETY: self owns the immutable payload for the complete view and
        // _py borrows the caller's live execution custody for that same scope.
        unsafe { rt_string_as_bytes(py, self.bits) }
    }

    /// Borrow immutable bytes storage while both this owner and GIL custody live.
    /// Mutable exporters require the runtime's counted buffer export protocol.
    ///
    /// ```compile_fail
    /// use molt_runtime_core::{OwnedRuntimeValue, PyToken};
    /// fn retire(py: &PyToken, owner: OwnedRuntimeValue<'_>) {
    ///     let bytes = owner.bytes_slice(py).unwrap();
    ///     drop(owner);
    ///     std::hint::black_box(bytes);
    /// }
    /// ```
    #[inline]
    pub fn bytes_slice<'view>(&'view self, py: &'view PyToken) -> Option<&'view [u8]> {
        // SAFETY: bytes objects are immutable and this borrow retains their
        // existing owner and the caller's execution custody through every use.
        unsafe { rt_bytes_as_slice(py, self.bits) }
    }

    /// Transfer this reference to a result, field, or another owner.
    #[inline]
    pub fn into_bits(self) -> u64 {
        let bits = self.bits;
        std::mem::forget(self);
        bits
    }
}

impl<P: RuntimeValueRelease> Drop for RuntimeValueOwner<'_, P> {
    #[inline]
    fn drop(&mut self) {
        unsafe { P::release(self.py, self.bits) };
    }
}

/// Contiguous owned handles sharing one live execution token. This preserves
/// zero-copy slice transport while individual owners carry their real token.
pub struct RuntimeValueCollection<'py, P: RuntimeValueRelease = RuntimeReferenceRelease> {
    bits: Vec<u64>,
    py: &'py PyToken,
    policy: std::marker::PhantomData<P>,
}

impl<'py, P: RuntimeValueRelease> RuntimeValueCollection<'py, P> {
    pub fn new(py: &'py PyToken) -> Self {
        Self::with_capacity(py, 0)
    }
    pub fn with_capacity(py: &'py PyToken, capacity: usize) -> Self {
        Self {
            bits: Vec::with_capacity(capacity),
            py,
            policy: std::marker::PhantomData,
        }
    }
    pub fn push(&mut self, owner: RuntimeValueOwner<'py, P>) {
        assert!(
            std::ptr::eq(self.py, owner.py),
            "owned collection requires one execution context"
        );
        self.bits.push(owner.into_bits());
    }
    pub fn pop(&mut self) -> Option<RuntimeValueOwner<'py, P>> {
        self.bits
            .pop()
            .map(|bits| unsafe { RuntimeValueOwner::from_owned_bits(self.py, bits) })
    }
    pub fn len(&self) -> usize {
        self.bits.len()
    }
    pub fn try_reserve(
        &mut self,
        additional: usize,
    ) -> Result<(), std::collections::TryReserveError> {
        self.bits.try_reserve(additional)
    }
    pub fn try_reserve_exact(
        &mut self,
        additional: usize,
    ) -> Result<(), std::collections::TryReserveError> {
        self.bits.try_reserve_exact(additional)
    }
    pub fn is_empty(&self) -> bool {
        self.bits.is_empty()
    }
    pub fn as_bits_slice(&self) -> &[u64] {
        &self.bits
    }
    pub fn clear(&mut self) {
        // Vec<RuntimeValueOwner> retires in source order. Keep observable
        // finalizer ordering while retaining the contiguous allocation.
        for bits in self.bits.drain(..) {
            unsafe { P::release(self.py, bits) };
        }
    }
}
impl<P: RuntimeValueRelease> Drop for RuntimeValueCollection<'_, P> {
    fn drop(&mut self) {
        self.clear();
    }
}

pub struct RuntimeValueCollectionIntoIter<'py, P: RuntimeValueRelease> {
    bits: std::vec::IntoIter<u64>,
    py: &'py PyToken,
    policy: std::marker::PhantomData<P>,
}
impl<'py, P: RuntimeValueRelease> Iterator for RuntimeValueCollectionIntoIter<'py, P> {
    type Item = RuntimeValueOwner<'py, P>;
    fn next(&mut self) -> Option<Self::Item> {
        self.bits
            .next()
            .map(|bits| unsafe { RuntimeValueOwner::from_owned_bits(self.py, bits) })
    }
    fn size_hint(&self) -> (usize, Option<usize>) {
        self.bits.size_hint()
    }
}
impl<P: RuntimeValueRelease> ExactSizeIterator for RuntimeValueCollectionIntoIter<'_, P> {}
impl<P: RuntimeValueRelease> Drop for RuntimeValueCollectionIntoIter<'_, P> {
    fn drop(&mut self) {
        for bits in self.bits.by_ref() {
            unsafe { P::release(self.py, bits) };
        }
    }
}
impl<'py, P: RuntimeValueRelease> IntoIterator for RuntimeValueCollection<'py, P> {
    type Item = RuntimeValueOwner<'py, P>;
    type IntoIter = RuntimeValueCollectionIntoIter<'py, P>;
    fn into_iter(mut self) -> Self::IntoIter {
        RuntimeValueCollectionIntoIter {
            bits: std::mem::take(&mut self.bits).into_iter(),
            py: self.py,
            policy: std::marker::PhantomData,
        }
    }
}

#[cfg(test)]
mod owned_collection_tests {
    use super::*;
    use std::cell::RefCell;

    thread_local! {
        static RELEASED: RefCell<Vec<(u64, u64)>> = const { RefCell::new(Vec::new()) };
    }
    enum ObserveRelease {}
    unsafe impl RuntimeValueRelease for ObserveRelease {
        unsafe fn release(py: &PyToken, bits: u64) {
            RELEASED.with_borrow_mut(|released| released.push((py.attached_context(), bits)));
        }
    }

    #[test]
    fn contiguous_owners_forward_context_and_retire_once_in_source_order() {
        // Independent release oracle: no runtime FFI, refcount implementation
        // or GIL lookup supplies the observed owner ids or context address.
        let storage = Box::leak(Box::new(
            molt_codegen_abi::AttachedExecutionContextStorage::new(),
        ));
        static THREAD_RECORD: u64 = 0;
        storage.bind_thread_record(std::ptr::addr_of!(THREAD_RECORD) as u64);
        let context = std::ptr::from_ref(storage) as u64;
        let py = unsafe { PyToken::from_attached_context(context) };
        RELEASED.with_borrow_mut(Vec::clear);
        let mut owners = RuntimeValueCollection::<ObserveRelease>::with_capacity(py, 3);
        for bits in [11, 22, 33] {
            owners.push(unsafe { RuntimeValueOwner::from_owned_bits(py, bits) });
        }
        assert_eq!(owners.as_bits_slice(), &[11, 22, 33]);
        assert_eq!(owners.len(), 3);
        let last = owners.pop().unwrap();
        assert_eq!(last.into_bits(), 33);
        assert!(RELEASED.with_borrow(Vec::is_empty));
        let mut remaining = owners.into_iter();
        let first = remaining.next().unwrap();
        assert_eq!(first.bits(), 11);
        drop(first);
        drop(remaining);
        RELEASED.with_borrow(|released| assert_eq!(released, &[(context, 11), (context, 22)]));

        let mut owners = RuntimeValueCollection::<ObserveRelease>::new(py);
        for bits in [44, 55] {
            owners.push(unsafe { RuntimeValueOwner::from_owned_bits(py, bits) });
        }
        owners.clear();
        assert!(owners.is_empty());
        drop(owners);
        RELEASED.with_borrow(|released| {
            assert_eq!(
                released,
                &[(context, 11), (context, 22), (context, 44), (context, 55)]
            );
        });
    }
}

/// A runtime operation failed with its Python error indicator set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ErrorIndicatorSet;

/// The common owned projection of the runtime's unboxed iterator protocol.
/// Pending errors never advance input; values, exhaustion payloads and error
/// results are released or transferred exactly once. The caller owns the
/// iterator for its entire operation, including across multiple advances and
/// reentrant retirement of an iterator field. Advancing adds no iterator owner.
pub fn iter_next_owned<'py>(
    py: &'py PyToken,
    iterator: &OwnedRuntimeValue<'_>,
) -> Result<Option<OwnedRuntimeValue<'py>>, ErrorIndicatorSet> {
    if rt_exception_pending(py) {
        return Err(ErrorIndicatorSet);
    }
    let mut bits = MoltObject::none().bits();
    let done = unsafe {
        ffi::molt_iter_next_unboxed(
            py.attached_context(),
            iterator.bits(),
            (&raw mut bits) as usize as u64,
        )
    };
    let value = unsafe { OwnedRuntimeValue::from_owned_bits(py, bits) };
    if rt_exception_pending(py) {
        return Err(ErrorIndicatorSet);
    }
    match obj_from_bits(done).as_bool() {
        Some(false) => Ok(Some(value)),
        Some(true) => Ok(None),
        None => {
            rt_raise_str(
                py,
                BuiltinExc::SystemError,
                "invalid iterator completion result",
            );
            Err(ErrorIndicatorSet)
        }
    }
}

/// Check whether an exception is currently pending.
#[inline]
pub fn rt_exception_pending(py: &PyToken) -> bool {
    unsafe { ffi::molt_exception_pending(py.attached_context()) != 0 }
}

/// Borrow an already-constructed exception and publish a retained raised owner.
/// Returns None bits; the caller still owns its input reference.
#[inline]
pub fn rt_raise(py: &PyToken, exc_bits: u64) -> u64 {
    unsafe { ffi::molt_raise(py.attached_context(), exc_bits) }
}

/// Raise a diagnostic through the runtime's canonical exception constructor.
/// Empty diagnostics produce no arguments; nonempty diagnostics produce one
/// string argument. Explicit Python arguments use the exception constructors.
/// Construction and raised-owner transfer remain in the runtime authority.
#[inline]
pub fn rt_raise_str(py: &PyToken, kind: impl Into<ExcKind>, message: &str) -> u64 {
    unsafe {
        ffi::molt_bridge_raise_exception(
            py.attached_context(),
            kind.into().code(),
            message.as_ptr(),
            message.len(),
        )
    }
}

/// The owned class of a typed exception kind, for satellites that construct a
/// module exception with its own arguments. Check `rt_exception_pending`.
#[inline]
pub fn rt_exception_class(py: &PyToken, kind: impl Into<ExcKind>) -> u64 {
    unsafe { ffi::molt_bridge_exception_class(py.attached_context(), kind.into().code()) }
}

/// Raise the owning module's actual exception class, retaining each temporary
/// through construction and preserving failures from the existing authority.
pub fn rt_raise_class(py: &PyToken, class: u64, message: &str) -> u64 {
    let text = unsafe { OwnedRuntimeValue::from_owned_bits(py, rt_string_from(py, message)) };
    if rt_exception_pending(py) {
        return MoltObject::none().bits();
    }
    let args = unsafe { OwnedRuntimeValue::from_owned_bits(py, rt_tuple(py, &[text.bits()])) };
    if rt_exception_pending(py) {
        return MoltObject::none().bits();
    }
    let error = unsafe {
        OwnedRuntimeValue::from_owned_bits(
            py,
            ffi::molt_exception_new_from_class(py.attached_context(), class, args.bits()),
        )
    };
    if rt_exception_pending(py) {
        return MoltObject::none().bits();
    }
    rt_raise(py, error.bits())
}

/// Clear the pending exception. Returns None bits.
#[inline]
pub fn rt_exception_clear(py: &PyToken) -> u64 {
    unsafe { ffi::molt_exception_clear(py.attached_context()) }
}

/// Check truthiness of a NaN-boxed value.
#[inline]
pub fn rt_is_truthy(py: &PyToken, bits: u64) -> bool {
    unsafe { ffi::molt_is_truthy(py.attached_context(), bits) == 1 }
}

/// `true` when the configured target Python is `>= major.minor`. Lets satellite
/// stdlib modules version-gate behavior identically to their in-tree twin (the
/// host owns the target-version state, queried via `molt_runtime_target_at_least`).
#[inline]
pub fn rt_target_at_least(py: &PyToken, major: i64, minor: i64) -> bool {
    unsafe { ffi::molt_runtime_target_at_least(py.attached_context(), major, minor) != 0 }
}

/// Get the `str()` of a NaN-boxed value. Returns a NaN-boxed string handle.
#[inline]
pub fn rt_str(py: &PyToken, bits: u64) -> u64 {
    unsafe { ffi::molt_str_from_obj(py.attached_context(), bits) }
}

/// Get the `repr()` of a NaN-boxed value. Returns a NaN-boxed string handle.
#[inline]
pub fn rt_repr(py: &PyToken, bits: u64) -> u64 {
    unsafe { ffi::molt_repr_from_obj(py.attached_context(), bits) }
}

/// Borrow the encoded bytes of an externally owned Molt string.
///
/// Prefer `RuntimeValueOwner::string_bytes` for an existing Rust owner.
///
/// # Safety
/// `string_bits` must remain a live borrowed value for the entire returned
/// lifetime. The caller must hold execution/GIL custody throughout every use,
/// without suspension, shutdown or transfer to another thread. The token alone
/// does not own this value; its frame, argument or other real owner must remain
/// live. Returns `None` with a pending exception if the value is not a string
/// or the provider fails, so this is no test of a value's type.
///
/// ```compile_fail
/// fn unowned(bits: u64) -> Option<&'static [u8]> {
///     molt_runtime_core::rt_string_as_bytes(py, bits)
/// }
/// ```
pub unsafe fn rt_string_as_bytes<'borrow>(py: &PyToken, string_bits: u64) -> Option<&'borrow [u8]> {
    let mut len: u64 = 0;
    let ptr = unsafe { ffi::molt_string_as_ptr(py.attached_context(), string_bits, &mut len) };
    if ptr.is_null() {
        return None;
    }
    let len = usize::try_from(len).ok()?;
    Some(unsafe { std::slice::from_raw_parts(ptr, len) })
}

/// Borrow immutable bytes from an externally owned Molt bytes handle.
///
/// Prefer `RuntimeValueOwner::bytes_slice` for an existing Rust owner. This
/// bytes-only API does not admit bytearray or other mutable buffer exporters.
///
/// # Safety
/// `bytes_bits` must remain a live borrowed value for the entire returned
/// lifetime, under uninterrupted execution/GIL custody on the calling thread.
/// Its real owner must not be retired while the view is used. Mutable payloads
/// require a counted buffer export, never an inferred immutable borrow.
///
/// ```compile_fail
/// fn unowned(bits: u64) -> Option<&'static [u8]> {
///     molt_runtime_core::rt_bytes_as_slice(py, bits)
/// }
/// ```
pub unsafe fn rt_bytes_as_slice<'borrow>(py: &PyToken, bytes_bits: u64) -> Option<&'borrow [u8]> {
    let mut len: u64 = 0;
    let ptr = unsafe { ffi::molt_bytes_as_ptr(py.attached_context(), bytes_bits, &mut len) };
    if ptr.is_null() {
        return None;
    }
    let len = usize::try_from(len).ok()?;
    Some(unsafe { std::slice::from_raw_parts(ptr, len) })
}

unsafe extern "C" {
    fn __molt_bridge_free_u8(ptr: *mut u8, len: usize);
    fn __molt_bridge_free_u64(ptr: *mut u64, len: usize);
}

pub struct OwnedBridgeU8Buffer {
    ptr: *const u8,
    len: usize,
}

impl std::ops::Deref for OwnedBridgeU8Buffer {
    type Target = [u8];

    fn deref(&self) -> &Self::Target {
        if self.ptr.is_null() {
            &[]
        } else {
            unsafe { std::slice::from_raw_parts(self.ptr, self.len) }
        }
    }
}

impl Drop for OwnedBridgeU8Buffer {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            unsafe { __molt_bridge_free_u8(self.ptr as *mut u8, self.len) };
        }
    }
}

impl OwnedBridgeU8Buffer {
    pub fn into_vec(self) -> Vec<u8> {
        self.to_vec()
    }
}

pub struct OwnedBridgeU64Buffer {
    ptr: *const u64,
    len: usize,
}

impl std::ops::Deref for OwnedBridgeU64Buffer {
    type Target = [u64];

    fn deref(&self) -> &Self::Target {
        if self.ptr.is_null() {
            &[]
        } else {
            unsafe { std::slice::from_raw_parts(self.ptr, self.len) }
        }
    }
}

impl Drop for OwnedBridgeU64Buffer {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            unsafe { __molt_bridge_free_u64(self.ptr as *mut u64, self.len) };
        }
    }
}

impl OwnedBridgeU64Buffer {
    pub fn into_vec(self) -> Vec<u64> {
        self.to_vec()
    }
}

/// Wrap an owned runtime bridge `u8` buffer in a guard that releases it
/// through the runtime on drop.
///
/// # Safety
/// `ptr`/`len` must come from a Molt bridge function that returns an owned
/// `u8` buffer.
pub unsafe fn bridge_owned_u8_buffer(ptr: *const u8, len: usize) -> OwnedBridgeU8Buffer {
    OwnedBridgeU8Buffer { ptr, len }
}

/// Wrap an owned runtime bridge `u64` buffer in a guard that releases it
/// through the runtime on drop.
///
/// # Safety
/// `ptr`/`len` must come from a Molt bridge function that returns an owned
/// `u64` buffer.
pub unsafe fn bridge_owned_u64_buffer(ptr: *const u64, len: usize) -> OwnedBridgeU64Buffer {
    OwnedBridgeU64Buffer { ptr, len }
}

/// A read-only sequence or dictionary snapshot pinned by the runtime.
///
/// Satellite crates use this guard instead of borrowing the runtime's backing
/// `Vec<u64>` across an FFI boundary. The producing runtime increments every
/// handle before exporting the buffer; dropping the guard releases those
/// handles before returning the buffer to the runtime allocator.
pub struct OwnedBridgeHandleSnapshot<'py> {
    py: &'py PyToken,
    buffer: OwnedBridgeU64Buffer,
}

impl std::ops::Deref for OwnedBridgeHandleSnapshot<'_> {
    type Target = [u64];

    fn deref(&self) -> &Self::Target {
        &self.buffer
    }
}

impl AsRef<[u64]> for OwnedBridgeHandleSnapshot<'_> {
    fn as_ref(&self) -> &[u64] {
        &self.buffer
    }
}

impl Drop for OwnedBridgeHandleSnapshot<'_> {
    fn drop(&mut self) {
        for &bits in self.buffer.iter() {
            rt_dec_ref(self.py, bits);
        }
    }
}

/// Wrap a runtime-owned handle snapshot in a pinned read-only guard.
///
/// # Safety
/// `ptr`/`len` must come from a Molt owned-handle snapshot bridge function. Every
/// handle in the buffer must carry one reference owned by the snapshot.
pub unsafe fn bridge_owned_handle_snapshot<'py>(
    py: &'py PyToken,
    ptr: *const u64,
    len: usize,
) -> OwnedBridgeHandleSnapshot<'py> {
    OwnedBridgeHandleSnapshot {
        py,
        buffer: unsafe { bridge_owned_u64_buffer(ptr, len) },
    }
}

/// Copy an owned UTF-8 bridge buffer into a Rust `String` and release it
/// through the runtime that allocated it.
///
/// # Safety
/// `ptr`/`len` must come from a Molt bridge function that returns an owned
/// `u8` buffer.
pub unsafe fn bridge_owned_u8_to_string_lossy(ptr: *const u8, len: usize) -> String {
    if ptr.is_null() {
        return String::new();
    }
    let slice = unsafe { std::slice::from_raw_parts(ptr, len) };
    let out = String::from_utf8_lossy(slice).into_owned();
    unsafe { __molt_bridge_free_u8(ptr as *mut u8, len) };
    out
}

/// Copy an owned bridge buffer into a Rust `Vec<u8>` and release it through
/// the runtime that allocated it.
///
/// # Safety
/// `ptr`/`len` must come from a Molt bridge function that returns an owned
/// `u8` buffer.
pub unsafe fn bridge_owned_u8_to_vec(ptr: *const u8, len: usize) -> Vec<u8> {
    if ptr.is_null() {
        return Vec::new();
    }
    let slice = unsafe { std::slice::from_raw_parts(ptr, len) };
    let out = slice.to_vec();
    unsafe { __molt_bridge_free_u8(ptr as *mut u8, len) };
    out
}

/// Copy an owned bridge buffer into a Rust `Vec<u64>` and release it through
/// the runtime that allocated it.
///
/// # Safety
/// `ptr`/`len` must come from a Molt bridge function that returns an owned
/// `u64` buffer.
pub unsafe fn bridge_owned_u64_to_vec(ptr: *const u64, len: usize) -> Vec<u64> {
    if ptr.is_null() {
        return Vec::new();
    }
    let slice = unsafe { std::slice::from_raw_parts(ptr, len) };
    let out = slice.to_vec();
    unsafe { __molt_bridge_free_u64(ptr as *mut u64, len) };
    out
}

// ---------------------------------------------------------------------------
// Prelude — single glob-import for extracted crates
// ---------------------------------------------------------------------------

/// Prelude for extracted stdlib crates.
///
/// Provides type IDs, object model types, the GIL token, convenience
/// helpers, and safe wrappers over the runtime FFI.
/// The typed exception identity (`runtime/exception_kinds.toml`); bridge
/// raises carry its `u16` code, never a spelling.
pub use molt_obj_model::{BuiltinExc, ExcKind, ModuleExc};

pub mod prelude {
    pub use crate::HashContextCode;
    pub use crate::type_ids::*;
    pub use crate::with_core_gil;
    pub use crate::with_gil_entry;
    pub use crate::with_gil_entry_body;
    pub use crate::{BuiltinExc, ExcKind, ModuleExc};
    pub use crate::{
        CoreGilGuard, CoreGilToken, GilReleaseGuard, MoltObject, OwnedBridgeHandleSnapshot,
        OwnedRuntimeValue, ProtectedRuntimeValue, PyToken, RuntimeValueCollection,
        bridge_owned_handle_snapshot, bridge_owned_u8_buffer, bridge_owned_u8_to_string_lossy,
        bridge_owned_u8_to_vec, bridge_owned_u64_buffer, bridge_owned_u64_to_vec, iter_next_owned,
        obj_from_bits, opaque_handle_bits, opaque_handle_ptr_from_bits, ptr_from_bits,
    };
    pub use crate::{with_attached_entry, with_attached_entry_nopanic};

    // Safe runtime wrappers
    pub use crate::{
        rt_bytes_as_slice, rt_bytes_from, rt_dec_ref, rt_dict, rt_exception_clear,
        rt_exception_pending, rt_float, rt_inc_ref, rt_int, rt_is_truthy, rt_list, rt_none,
        rt_raise, rt_raise_str, rt_repr, rt_str, rt_string_as_bytes, rt_string_from,
        rt_string_from_bytes, rt_target_at_least, rt_tuple,
    };
}

// ---------------------------------------------------------------------------
// RuntimeVtable — single struct replacing 58 individual extern "C" FFI
// bridge functions between molt-runtime and molt-runtime-serial.
// ---------------------------------------------------------------------------

/// Function-pointer table for the runtime → serial bridge.
///
/// Instead of individual `extern "C"` imports, extracted crates receive a
/// single `&'static RuntimeVtable` whose fields are filled in at init time by
/// `molt-runtime`.  Every pointer uses an FFI-safe `extern "C"` signature so
/// the struct can be shared across dynamic-library boundaries.
pub type RuntimeExtensionStateInit = unsafe extern "C" fn() -> *mut u8;
pub type RuntimeExtensionStateClear = unsafe extern "C" fn(u64, *mut u8);
pub type RuntimeExtensionStateDrop = unsafe extern "C" fn(*mut u8);

/// `MOLTVTAB` encoded as a little-endian `u64`.
pub const RUNTIME_VTABLE_ABI_MAGIC: u64 = 0x4241_5456_544c_4f4d;
// Version 12 carries the attached execution context on Python-dependent slots.
pub const RUNTIME_VTABLE_ABI_VERSION: u32 = 12;

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RuntimeVtableHeader {
    pub abi_magic: u64,
    pub abi_version: u32,
    pub abi_size: usize,
}

#[repr(C)]
pub struct RuntimeVtable {
    pub header: RuntimeVtableHeader,

    // --- Runtime-scoped extension state ---
    pub runtime_state_get_or_init: unsafe extern "C" fn(
        u64,
        *const u8,
        usize,
        RuntimeExtensionStateInit,
        RuntimeExtensionStateClear,
        RuntimeExtensionStateDrop,
    ) -> *mut u8,

    // --- Exception handling ---
    pub raise_exception: unsafe extern "C" fn(u64, u16, *const u8, usize) -> u64,
    pub replace_exception: unsafe extern "C" fn(u64, u16, *const u8, usize) -> u64,
    pub exception_pending: unsafe extern "C" fn(u64) -> i32,
    pub exception_new_from_class: unsafe extern "C" fn(u64, u64, u64) -> u64,
    /// Run the actual strict ASCII codec and translate its UnicodeEncodeError.
    pub decode_ascii_input: unsafe extern "C" fn(u64, u64) -> u64,

    // --- Allocation ---
    pub alloc_tuple: unsafe extern "C" fn(u64, *const u64, usize) -> *mut u8,
    pub alloc_list: unsafe extern "C" fn(u64, *const u64, usize) -> *mut u8,
    pub alloc_string: unsafe extern "C" fn(u64, *const u8, usize) -> *mut u8,
    pub alloc_bytes: unsafe extern "C" fn(u64, *const u8, usize) -> *mut u8,
    pub alloc_dict_with_pairs: unsafe extern "C" fn(u64, *const u64, usize) -> *mut u8,

    // --- Object inspection ---
    pub object_type_id: unsafe extern "C" fn(*mut u8) -> u32,
    pub string_obj_to_owned: unsafe extern "C" fn(u64, *mut *const u8, *mut usize) -> i32,
    pub type_name: unsafe extern "C" fn(u64, u64, *mut *const u8, *mut usize) -> i32,
    pub is_truthy: unsafe extern "C" fn(u64, u64) -> i32,
    pub bytes_like_slice: unsafe extern "C" fn(*mut u8, *mut *const u8, *mut usize) -> i32,
    pub string_bytes: unsafe extern "C" fn(*mut u8, *mut *const u8, *mut usize) -> i32,
    pub string_len: unsafe extern "C" fn(*mut u8) -> usize,
    pub bytes_like_slice_raw: unsafe extern "C" fn(*mut u8, *mut *const u8, *mut usize) -> i32,
    pub format_obj: unsafe extern "C" fn(u64, u64, *mut *const u8, *mut usize) -> i32,
    pub format_obj_str: unsafe extern "C" fn(u64, u64, *mut *const u8, *mut usize) -> i32,
    pub class_name_for_error: unsafe extern "C" fn(u64, *mut *const u8, *mut usize) -> i32,
    pub type_of_bits: unsafe extern "C" fn(u64, u64) -> u64,
    pub maybe_ptr_from_bits: unsafe extern "C" fn(u64) -> *mut u8,
    pub molt_is_callable: unsafe extern "C" fn(u64, u64) -> i32,

    // --- Memoryview ---
    pub memoryview_is_c_contiguous_view: unsafe extern "C" fn(*mut u8) -> i32,
    pub memoryview_readonly: unsafe extern "C" fn(*mut u8) -> i32,
    pub memoryview_nbytes: unsafe extern "C" fn(*mut u8) -> usize,
    pub memoryview_offset: unsafe extern "C" fn(*mut u8) -> isize,
    pub memoryview_owner_bits: unsafe extern "C" fn(*mut u8) -> u64,
    pub memoryview_data: unsafe extern "C" fn(*mut u8) -> *mut u8,

    // --- Reference counting ---
    pub release_ptr: unsafe extern "C" fn(*mut u8),
    pub dec_ref_bits: unsafe extern "C" fn(u64, u64),
    pub inc_ref_bits: unsafe extern "C" fn(u64, u64),

    // --- Numerics ---
    pub to_i64: unsafe extern "C" fn(u64, *mut i64) -> i32,
    pub to_f64: unsafe extern "C" fn(u64, *mut f64) -> i32,
    pub to_bigint: unsafe extern "C" fn(u64, *mut i32, *mut *const u8, *mut usize) -> i32,
    pub int_bits_from_i64: unsafe extern "C" fn(u64, i64) -> u64,
    pub int_bits_from_i128: unsafe extern "C" fn(u64, u64, u64) -> u64,
    pub int_bits_from_bigint: unsafe extern "C" fn(u64, i32, *const u8, usize) -> u64,
    pub bigint_ptr_from_bits: unsafe extern "C" fn(u64) -> *mut u8,
    pub bigint_ref: unsafe extern "C" fn(*mut u8, *mut i32, *mut *const u8, *mut usize) -> i32,
    pub bigint_from_f64_trunc:
        unsafe extern "C" fn(f64, *mut i32, *mut *const u8, *mut usize) -> i32,
    pub bigint_bits: unsafe extern "C" fn(u64, i32, *const u8, usize) -> u64,
    pub bigint_to_inline: unsafe extern "C" fn(i32, *const u8, usize) -> u64,
    pub index_i64_from_obj: unsafe extern "C" fn(u64, u64, *const u8, usize) -> i64,
    pub index_bigint_from_obj: unsafe extern "C" fn(
        u64,
        u64,
        *const u8,
        usize,
        *mut i32,
        *mut *const u8,
        *mut usize,
    ) -> i32,

    // --- Callable / protocol ---
    pub call_callable0: unsafe extern "C" fn(u64, u64) -> u64,
    pub call_callable2: unsafe extern "C" fn(u64, u64, u64, u64) -> u64,
    pub intern_static_name: unsafe extern "C" fn(u64, *const u8, usize) -> u64,

    // --- Container helpers ---
    /// Lookup: 1 writes a borrowed value, 0 is absent, -1 retains an error.
    /// Absent/error outcomes leave the output unchanged.
    pub dict_get_in_place: unsafe extern "C" fn(u64, *mut u8, u64, *mut u64) -> i32,
    /// Mutation: 1 completed, 0 failed with the producer error retained.
    pub dict_set_in_place: unsafe extern "C" fn(u64, *mut u8, u64, u64) -> i32,
    pub list_len: unsafe extern "C" fn(*mut u8) -> usize,
    pub seq_snapshot: unsafe extern "C" fn(u64, *mut u8, *mut *const u64, *mut usize) -> i32,
    pub dict_snapshot: unsafe extern "C" fn(u64, *mut u8, *mut *const u64, *mut usize) -> i32,

    // --- Iteration ---
    pub molt_iter: unsafe extern "C" fn(u64, u64) -> u64,
    pub raise_not_iterable: unsafe extern "C" fn(u64, u64) -> u64,
    pub molt_sorted_builtin: unsafe extern "C" fn(u64, u64) -> u64,
    pub molt_mul: unsafe extern "C" fn(u64, u64, u64) -> u64,

    // --- OS ---
    pub fill_os_random: unsafe extern "C" fn(*mut u8, usize) -> i32,
    pub time_local_offset_host: unsafe extern "C" fn(u64, i64) -> i64,

    // --- Extended helpers (email / zipfile / decimal) ---
    pub alloc_list_with_capacity: unsafe extern "C" fn(u64, *const u64, usize, usize) -> *mut u8,
    pub attr_name_bits_from_bytes: unsafe extern "C" fn(u64, *const u8, usize, *mut u64) -> i32,
    pub call_class_init_with_args: unsafe extern "C" fn(u64, *mut u8, *const u64, usize) -> u64,
    pub missing_bits: unsafe extern "C" fn(u64) -> u64,
    pub molt_getattr_builtin: unsafe extern "C" fn(u64, u64, u64, u64) -> u64,
    /// `ensure_root` by `RuntimeRoot` index (bedrock §13 D6).
    pub molt_module_ensure_root: unsafe extern "C" fn(u64, u64) -> u64,

    // --- Hashability ---
    /// General unhashable-key check matching the in-tree `ensure_hashable`. The
    /// `ctx` argument is a `HashContextCode` discriminant selecting the
    /// CPython-version-gated TypeError context word (bare / set element / dict
    /// key). Returns 1 when the key is hashable; returns 0 AND raises a pending
    /// `TypeError` when it is not. This replaces per-satellite hardcoded
    /// type-list checks (list/dict/set), which missed bytearray and every other
    /// unhashable type and were not version-gated.
    pub ensure_hashable: unsafe extern "C" fn(u64, u64, i32) -> i32,

    // --- Numeric hashing ---
    /// CPython's exact modular numeric hash over a rational
    /// `numerator / denominator` (the in-tree `object::ops_hash::py_numeric_hash`).
    /// Each BigInt is passed as `(sign, big-endian magnitude bytes, len)`, the
    /// same encoding as `to_bigint`/`int_bits_from_bigint`: `sign` is -1/0/+1.
    /// The byte buffers are borrowed for the duration of the call. Returns the
    /// `i64` hash (already `-1 -> -2` fixed). This lets satellite crates
    /// (Decimal in `molt-runtime-serial`) hash through the single shared numeric
    /// authority so a Decimal hashes equal to a numerically-equal
    /// int/float/Fraction.
    pub py_numeric_hash: unsafe extern "C" fn(i32, *const u8, usize, i32, *const u8, usize) -> i64,
    /// CPython's finite `Decimal.__hash__`, computed without materializing
    /// `10**exp10`. The coefficient is passed as `(sign, big-endian magnitude
    /// bytes, len)` and the decimal value is `coefficient * 10**exp10`.
    pub py_decimal_hash: unsafe extern "C" fn(i32, *const u8, usize, i64) -> i64,
    /// CPython `_PyHASH_INF` (`314159`), shared with the in-tree float/Decimal
    /// hash paths so satellite crates do not spell their own infinity hash.
    pub py_hash_inf: unsafe extern "C" fn() -> i64,
}

/// Stable discriminant for the runtime's `HashContext`, passed across the FFI
/// bridge to `RuntimeVtable::ensure_hashable`. Mirrors the in-tree
/// `object::ops_hash::HashContext` ordering; do not renumber.
#[repr(i32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HashContextCode {
    /// Bare `unhashable type: 'X'` on every version.
    Bare = 0,
    /// `cannot use 'X' as a set element (...)` on 3.14; bare on 3.12/3.13.
    SetElement = 1,
    /// `cannot use 'X' as a dict key (...)` on 3.14; bare on 3.12/3.13.
    DictKey = 2,
}

// SAFETY: The vtable is populated once at init time and then only read.
// All function pointers are plain `extern "C"` fn pointers (Send + Sync).
unsafe impl Send for RuntimeVtable {}
unsafe impl Sync for RuntimeVtable {}

/// Transfer an existing typed Arc through its root native-handle bridge.
///
/// # Safety
/// `new` must be the concrete root bridge declared for this exact `T`; it must
/// consume the raw Arc on both success and allocation failure.
#[inline]
pub unsafe fn transfer_native_arc<T>(
    py: &PyToken,
    owner: std::sync::Arc<std::sync::Mutex<T>>,
    new: unsafe extern "C" fn(u64, *const std::ffi::c_void) -> u64,
) -> u64 {
    unsafe {
        new(
            py.attached_context(),
            std::sync::Arc::into_raw(owner).cast(),
        )
    }
}

/// Reconstruct the one typed Arc reference returned by its root clone bridge.
///
/// # Safety
/// `clone` must be the concrete root bridge declared for this exact `T`.
#[inline]
pub unsafe fn clone_native_arc<T>(
    py: &PyToken,
    bits: u64,
    clone: unsafe extern "C" fn(u64, u64) -> *const std::ffi::c_void,
) -> Option<std::sync::Arc<std::sync::Mutex<T>>> {
    let pointer = unsafe { clone(py.attached_context(), bits) };
    if pointer.is_null() {
        return None;
    }
    Some(unsafe { std::sync::Arc::from_raw(pointer.cast()) })
}
