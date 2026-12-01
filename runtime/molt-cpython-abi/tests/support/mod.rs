use molt_cpython_abi::abi_types::PyObject;
use molt_cpython_abi::hooks::RuntimeHooks;
use std::cell::RefCell;
use std::collections::HashMap;
use std::marker::PhantomData;
use std::rc::Rc;
use std::sync::{Mutex, MutexGuard};

#[cfg(not(target_arch = "wasm32"))]
#[allow(dead_code)]
mod cargo_test_artifacts {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../test_support/cargo_test_artifacts.rs"
    ));
}

#[cfg(not(target_arch = "wasm32"))]
#[allow(dead_code)]
pub mod captured_runtime_children {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../test_support/captured_runtime_children.rs"
    ));
}

#[allow(dead_code)]
pub mod fake_complex;
#[allow(dead_code)]
pub mod fake_foreign;
#[allow(dead_code)]
pub mod fake_numbers;
#[allow(dead_code)]
pub mod fake_runtime;
pub mod fake_strings;
#[allow(dead_code)]
pub mod warnings;

// Builtin shells and the hook table are process-owned. A per-thread ledger
// cannot retire their roots while another fixture is executing against them.
static ABI_TEST_LOCK: Mutex<()> = Mutex::new(());

#[derive(Clone, Copy, Debug, Default)]
struct NativeGcState {
    tracked: bool,
    finalized: bool,
    queued: bool,
    next: usize,
    restore_tracking: bool,
}

thread_local! {
    static NATIVE_GC_NODES: RefCell<HashMap<usize, NativeGcState>> =
        RefCell::new(HashMap::new());
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum HostScopeKind {
    Transaction,
    Ensure,
    Operation,
}
struct HostScope {
    id: u64,
    kind: HostScopeKind,
    previous_depth: usize,
}
struct StandaloneCustody {
    next: u64,
    depth: usize,
    scopes: Vec<HostScope>,
    suspended: Vec<(u64, u64, usize)>,
}
thread_local! {
    static HOST_CUSTODY: std::mem::ManuallyDrop<RefCell<StandaloneCustody>> = const {
        std::mem::ManuallyDrop::new(RefCell::new(StandaloneCustody {
            next: 0, depth: 0, scopes: Vec::new(), suspended: Vec::new(),
        }))
    };
}
fn enter_host_scope(kind: HostScopeKind) -> u64 {
    HOST_CUSTODY.with(|state| {
        let mut state = state.borrow_mut();
        state.next = state
            .next
            .checked_add(1)
            .expect("standalone host scope identity overflow");
        let id = state.next;
        let previous_depth = state.depth;
        state.depth += 1;
        state.scopes.push(HostScope {
            id,
            kind,
            previous_depth,
        });
        id
    })
}
fn leave_host_scope(id: u64, kind: HostScopeKind) {
    HOST_CUSTODY.with(|state| {
        let mut state = state.borrow_mut();
        let scope = state
            .scopes
            .last()
            .expect("standalone host scope is absent");
        assert!(scope.id == id && scope.kind == kind);
        assert_eq!(state.depth, scope.previous_depth + 1);
        let previous = scope.previous_depth;
        assert!(!state.suspended.iter().any(|(_, owner, _)| *owner == id));
        state.scopes.pop();
        state.depth = previous;
        if state.scopes.is_empty() {
            assert!(state.suspended.is_empty());
            state.scopes = Vec::new();
            state.suspended = Vec::new();
        }
    });
}
struct HostTransactionScope(u64);
impl HostTransactionScope {
    fn enter() -> Self {
        Self(enter_host_scope(HostScopeKind::Transaction))
    }
}
impl Drop for HostTransactionScope {
    fn drop(&mut self) {
        leave_host_scope(self.0, HostScopeKind::Transaction);
    }
}

pub(crate) unsafe extern "C" fn foreign_execution_capture()
-> molt_cpython_abi::hooks::ForeignExecutionSnapshot {
    use molt_cpython_abi::hooks::{ForeignExecutionDomain, ForeignExecutionSnapshot};
    let thread_state = unsafe { molt_cpython_abi::api::object::_PyThreadState_UncheckedGet() };
    HOST_CUSTODY.with(|cell| {
        let state = cell.borrow();
        if state.depth == 0 || state.scopes.is_empty() || thread_state.is_null() {
            return ForeignExecutionSnapshot::UNAVAILABLE;
        }
        ForeignExecutionSnapshot {
            domain: ForeignExecutionDomain::StandaloneHost,
            thread_record: std::ptr::from_ref(&*state) as u64,
            runtime_identity: std::ptr::from_ref(&ABI_TEST_LOCK) as u64,
            thread_state: thread_state as u64,
            gil_depth: state.depth,
            ensure_scope: state.scopes.last().unwrap().id,
            saved_scope: state.suspended.last().map_or(0, |saved| saved.0),
            ..ForeignExecutionSnapshot::UNAVAILABLE
        }
    })
}
pub(crate) unsafe extern "C" fn foreign_execution_validate(
    snapshot: molt_cpython_abi::hooks::ForeignExecutionSnapshot,
) -> i32 {
    i32::from(
        snapshot.domain == molt_cpython_abi::hooks::ForeignExecutionDomain::StandaloneHost
            && snapshot == unsafe { foreign_execution_capture() },
    )
}
unsafe extern "C" fn gil_release() {
    HOST_CUSTODY.with(|cell| {
        let mut state = cell.borrow_mut();
        assert_ne!(state.depth, 0);
        state.next = state
            .next
            .checked_add(1)
            .expect("standalone suspension identity overflow");
        let saved = (state.next, state.scopes.last().unwrap().id, state.depth);
        state.suspended.push(saved);
        state.depth = 0;
    });
}
unsafe extern "C" fn gil_restore() {
    HOST_CUSTODY.with(|cell| {
        let mut state = cell.borrow_mut();
        let saved = *state
            .suspended
            .last()
            .expect("standalone restore has no suspension");
        assert_eq!(state.depth, 0);
        assert_eq!(state.scopes.last().unwrap().id, saved.1);
        state.suspended.pop();
        state.depth = saved.2;
    });
}

unsafe extern "C" fn runtime_is_initialized() -> std::os::raw::c_int {
    1
}

unsafe extern "C" fn gil_ensure() -> std::os::raw::c_int {
    let unlocked = HOST_CUSTODY.with(|cell| cell.borrow().depth == 0);
    let _ = enter_host_scope(HostScopeKind::Ensure);
    i32::from(unlocked)
}
unsafe extern "C" fn gil_leave(returned_state: std::os::raw::c_int) {
    let (id, previous) = HOST_CUSTODY.with(|cell| {
        let state = cell.borrow();
        let scope = state.scopes.last().unwrap();
        (scope.id, scope.previous_depth)
    });
    assert_eq!(returned_state, i32::from(previous == 0));
    leave_host_scope(id, HostScopeKind::Ensure);
}
unsafe extern "C" fn gil_check() -> std::os::raw::c_int {
    i32::from(HOST_CUSTODY.with(|cell| cell.borrow().depth != 0))
}
pub(crate) unsafe extern "C" fn operation_enter() -> u64 {
    enter_host_scope(HostScopeKind::Operation)
}
pub(crate) unsafe extern "C" fn operation_leave(token: u64) {
    leave_host_scope(token, HostScopeKind::Operation);
}

unsafe extern "C" fn thread_state_drop_enter(runtime_owner: u64) -> u64 {
    assert_eq!(runtime_owner, std::ptr::from_ref(&ABI_TEST_LOCK) as u64);
    unsafe { operation_enter() }
}

pub(crate) unsafe extern "C" fn thread_state_drop_cleanup() -> std::os::raw::c_int {
    // This standalone ABI host owns no Molt TLS domain. Its C managed edges
    // are drained by the real object.rs fixed point, not simulated here.
    0
}

unsafe extern "C" fn thread_state_drop_leave(token: u64) {
    unsafe { operation_leave(token) };
}

unsafe extern "C" fn native_gc_allocate(addr: usize) -> std::os::raw::c_int {
    if addr == 0 {
        return -1;
    }
    NATIVE_GC_NODES.with(|nodes| {
        nodes.borrow_mut().entry(addr).or_default();
    });
    0
}

unsafe extern "C" fn native_gc_track(addr: usize) -> std::os::raw::c_int {
    NATIVE_GC_NODES.with(|nodes| {
        let mut nodes = nodes.borrow_mut();
        let Some(node) = nodes.get_mut(&addr) else {
            return -1;
        };
        if node.queued {
            return -1;
        }
        node.tracked = true;
        0
    })
}

unsafe extern "C" fn native_gc_untrack(addr: usize) {
    NATIVE_GC_NODES.with(|nodes| {
        if let Some(node) = nodes.borrow_mut().get_mut(&addr) {
            node.tracked = false;
        }
    });
}

unsafe extern "C" fn native_gc_defer(
    addr: usize,
    next: usize,
    restore_tracking: bool,
) -> std::os::raw::c_int {
    NATIVE_GC_NODES.with(|nodes| {
        let mut nodes = nodes.borrow_mut();
        let Some(node) = nodes.get_mut(&addr) else {
            return -1;
        };
        if node.queued {
            return -1;
        }
        node.queued = true;
        node.next = next;
        node.restore_tracking = restore_tracking && node.tracked;
        node.tracked = false;
        0
    })
}

unsafe extern "C" fn native_gc_resume(addr: usize) -> usize {
    NATIVE_GC_NODES.with(|nodes| {
        let mut nodes = nodes.borrow_mut();
        let Some(node) = nodes.get_mut(&addr) else {
            std::process::abort();
        };
        if !node.queued {
            std::process::abort();
        }
        node.queued = false;
        node.tracked = std::mem::take(&mut node.restore_tracking);
        std::mem::take(&mut node.next)
    })
}

unsafe extern "C" fn native_gc_deallocate(addr: usize) {
    NATIVE_GC_NODES.with(|nodes| {
        let mut nodes = nodes.borrow_mut();
        if nodes.get(&addr).is_none_or(|node| node.queued) {
            std::process::abort();
        }
        nodes.remove(&addr);
    });
}

unsafe extern "C" fn native_gc_is_tracked(addr: usize) -> std::os::raw::c_int {
    NATIVE_GC_NODES.with(|nodes| {
        std::os::raw::c_int::from(nodes.borrow().get(&addr).is_some_and(|node| node.tracked))
    })
}

unsafe extern "C" fn native_gc_is_finalized(addr: usize) -> std::os::raw::c_int {
    NATIVE_GC_NODES.with(|nodes| {
        std::os::raw::c_int::from(nodes.borrow().get(&addr).is_some_and(|node| node.finalized))
    })
}

unsafe extern "C" fn native_gc_claim_finalizer(addr: usize) -> std::os::raw::c_int {
    NATIVE_GC_NODES.with(|nodes| {
        let mut nodes = nodes.borrow_mut();
        let Some(node) = nodes.get_mut(&addr) else {
            return -1;
        };
        if node.finalized {
            0
        } else {
            node.finalized = true;
            1
        }
    })
}

// One field inventory drives both exhaustiveness and comparison. Adding a hook
// must choose its comparison class; no production layout or registry is added.
macro_rules! assert_same_runtime_hooks {
    ($requested:expr, $installed:expr;
     scalar { $($scalar:ident),* $(,)? }
     required { $($required:ident),* $(,)? }
     optional { $($optional:ident),* $(,)? }) => {{
        let RuntimeHooks {
            $($scalar,)*
            $($required,)*
            $($optional,)*
        } = $requested;
        let installed = $installed;
        $(assert_eq!($scalar, installed.$scalar,
            "ABI integration test requested incompatible RuntimeHooks.{}", stringify!($scalar));)*
        $(assert!(std::ptr::fn_addr_eq($required, installed.$required),
            "ABI integration test requested incompatible RuntimeHooks.{}", stringify!($required));)*
        $(assert!(match ($optional, installed.$optional) {
            (None, None) => true,
            (Some(requested), Some(installed)) => std::ptr::fn_addr_eq(requested, installed),
            _ => false,
        }, "ABI integration test requested incompatible RuntimeHooks.{}", stringify!($optional));)*
    }};
}

fn assert_installed_runtime_hooks(requested: RuntimeHooks) {
    let installed = molt_cpython_abi::hooks::hooks()
        .expect("ABI integration test RuntimeHooks registration failed before attachment");
    assert_same_runtime_hooks!(requested, installed;
        scalar {
            abi_magic,
            abi_version,
            struct_size,
        }
        required {
            gil_ensure,
            gil_leave,
            gil_release,
            gil_restore,
            gil_check,
            operation_enter,
            operation_leave,
            foreign_execution_capture,
            foreign_execution_validate,
            runtime_is_initialized,
            thread_state_drop_enter,
            thread_state_drop_cleanup,
            thread_state_drop_leave,
            attached_runtime_context,
            pending_call_error,
            warning_emit,
            memory_error,
            alloc_bytes,
            alloc_bytearray,
            float_payload,
            scalar_payload_borrowed,
            int_from_i64,
            int_from_u64,
            int_from_bytes,
            int_to_bytes,
            int_num_bits,
            int_max_str_digits,
            alloc_list,
            alloc_list_presized,
            list_append,
            list_reserve_additional,
            list_mutate_indices,
            list_len,
            list_item,
            list_set,
            list_insert,
            list_sort,
            list_reverse,
            list_set_slice,
            alloc_dict,
            mappingproxy_new,
            dict_resolve,
            dict_mutate,
            dict_get,
            dict_pop,
            dict_len,
            dict_next,
            str_data,
            unicode_new,
            unicode_commit,
            unicode_encode,
            bytes_data,
            bytearray_data,
            bytearray_resize,
            buffer_acquire,
            buffer_release,
            object_get_attr,
            object_set_attr,
            method_part,
            descriptor_protocol,
            descriptor_get,
            descriptor_set,
            object_format,
            unicode_format,
            object_str,
            object_repr,
            object_is_true,
            object_length,
            object_get_item,
            object_supports_subscript,
            object_set_item,
            object_get_iter,
            iter_check,
            iter_next,
            sys_get_object_borrowed,
            import_module_dict_borrowed,
            import_get_module,
            eval_get_builtins_borrowed,
            object_hash,
            type_dict_borrowed,
            type_metadata,
            type_lookup_borrowed,
            type_modified,
            builtin_slot_owner,
            inc_ref,
            dec_ref,
            try_mark_abi_view,
            alloc_module,
            alloc_extension_module,
            module_get_dict_borrowed,
            import_add_module_borrowed,
            module_set_attr,
            module_capi_register,
            module_capi_get_state,
            module_capi_get_def,
            module_state_add,
            module_state_find,
            module_state_remove,
            module_exec_begin,
            import_module,
            initialize_extension,
            exception_pending,
            pending_exception_class,
            object_richcompare,
            object_richcompare_builtin,
            number_binary_op,
            number_unary_op,
            number_power,
            target_python_at_least,
            dict_op,
            set_op,
            set_new,
            set_size,
            set_contains,
            set_add,
            set_discard,
            object_dir,
            object_call,
            object_vectorcall,
            object_is_callable,
            foreign_new,
            int_from_digits,
            int_from_f64_trunc,
            int_sign,
            complex_parts,
            complex_from_doubles,
            report_unraisable,
            exception_set_field,
            exception_get_field,
            exception_layout_kind,
            exception_snapshot,
            exception_commit_snapshot,
            type_is_subtype,
            take_pending_exception,
            clear_pending_exception,
            with_saved_pending_exception,
            handled_exception_get,
            handled_exception_set,
            managed_gc_control,
            managed_gc_traverse,
            managed_gc_clear,
            native_gc_track,
            native_gc_untrack,
            native_gc_defer,
            native_gc_resume,
            native_gc_deallocate,
            native_gc_is_tracked,
            native_gc_is_finalized,
            native_gc_claim_finalizer,
            gc_collect,
            gc_enable,
            gc_disable,
            gc_is_enabled,
            check_signals,
            set_interrupt,
            set_async_exc,
            interrupt_occurred,
            notify_pending_calls,
            sequence_check,
            sequence_item,
            object_length_hint,
            tuple_uses_length_hint,
            exception_group_admit,
            object_bytes,
            memoryview_new,
            memoryview_release,
            memoryview_from_buffer,
            memoryview_snapshot,
            private_c_heap_contains,
            slice_new,
            slice_item,
            object_contains,
            context_type_admit,
            context_new,
            context_copy_current,
            context_copy,
            context_enter,
            context_exit,
            context_var_new,
            context_var_get,
            context_var_set,
            context_var_reset,
            tuple_hidden_len,
            structseq_type_new,
            structseq_new,
            type_runtime_slots,
        }
        optional {
            marshal_write,
            marshal_read,
            alloc_str,
            numeric_identity_new,
            alloc_tuple,
            tuple_set,
            tuple_len,
            tuple_item,
            method_new,
            classify_heap,
            ref_count,
            register_c_function,
            object_classinfo_match,
            runtime_class_borrowed,
            native_gc_allocate,
        }
    );
}

/// Own the real CPython ABI runtime-execution boundary for one integration
/// test. Every test binary supplies its normal hook table; this transaction
/// adds only lifecycle/GC custody, installs the table once for that binary,
/// and publishes a thread-local `PyThreadState` through the production path.
#[must_use = "the ABI integration transaction must live for the whole C-API test"]
pub struct AbiTestThreadStateTransaction {
    _not_send: PhantomData<Rc<()>>,
    _host_scope: HostTransactionScope,
    _exclusive: MutexGuard<'static, ()>,
}

impl AbiTestThreadStateTransaction {
    pub fn new(mut hooks: RuntimeHooks) -> Self {
        let exclusive = ABI_TEST_LOCK
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let host_scope = HostTransactionScope::enter();
        hooks.runtime_is_initialized = runtime_is_initialized;
        hooks.memory_error = memory_error;
        hooks.gil_ensure = gil_ensure;
        hooks.operation_enter = operation_enter;
        hooks.operation_leave = operation_leave;
        hooks.gil_leave = gil_leave;
        hooks.gil_release = gil_release;
        hooks.gil_restore = gil_restore;
        hooks.foreign_execution_capture = foreign_execution_capture;
        hooks.foreign_execution_validate = foreign_execution_validate;
        hooks.gil_check = gil_check;
        hooks.thread_state_drop_enter = thread_state_drop_enter;
        hooks.thread_state_drop_cleanup = thread_state_drop_cleanup;
        hooks.thread_state_drop_leave = thread_state_drop_leave;
        hooks.native_gc_allocate = Some(native_gc_allocate);
        hooks.native_gc_track = native_gc_track;
        hooks.native_gc_untrack = native_gc_untrack;
        hooks.native_gc_defer = native_gc_defer;
        hooks.native_gc_resume = native_gc_resume;
        hooks.native_gc_deallocate = native_gc_deallocate;
        hooks.native_gc_is_tracked = native_gc_is_tracked;
        hooks.native_gc_is_finalized = native_gc_is_finalized;
        hooks.native_gc_claim_finalizer = native_gc_claim_finalizer;

        // Registration is immutable. Every later request must name the same
        // normalized table before it can prepare or attach execution state.
        let _installed = unsafe { molt_cpython_abi::try_set_runtime_hooks(hooks) };
        assert_installed_runtime_hooks(hooks);
        assert_ne!(
            unsafe { (molt_cpython_abi::hooks::hooks_or_stubs().runtime_is_initialized)() },
            0,
            "ABI integration test binary installed hooks without runtime lifecycle custody"
        );
        molt_cpython_abi::api::object::prepare_runtime_thread_state_lifetime();
        molt_cpython_abi::api::object::arm_runtime_thread_state_lifetime();
        assert!(
            molt_cpython_abi::api::object::attach_runtime_execution_thread(
                std::ptr::from_ref(&ABI_TEST_LOCK).expose_provenance(),
            ),
            "ABI integration test inherited an attached PyThreadState"
        );
        molt_cpython_abi::bridge::molt_cpython_abi_init();
        unsafe { molt_cpython_abi::abi_types::prepare_builtin_static_type_runtime_state() };
        Self {
            _not_send: PhantomData,
            _host_scope: host_scope,
            _exclusive: exclusive,
        }
    }
}

impl Drop for AbiTestThreadStateTransaction {
    fn drop(&mut self) {
        let primary_failure = std::thread::panicking();
        let cleanup = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            unsafe { molt_cpython_abi::api::errors::PyErr_Clear() };
            // Retire roots while hooks and the execution attachment still exist.
            // This does not sweep fixture-owned nodes or forgive leaked edges.
            unsafe { molt_cpython_abi::abi_types::retire_static_type_runtime_state(&[]) };
            molt_cpython_abi::api::object::detach_runtime_execution_thread();
            molt_cpython_abi::api::object::clear_runtime_execution_thread_state(|| false);
            NATIVE_GC_NODES.with(|nodes| {
                let nodes = nodes.borrow();
                assert!(
                    nodes.is_empty(),
                    "ABI integration test leaked native GC identities: {nodes:?}"
                );
            });
        }));
        if let Err(failure) = cleanup {
            if !primary_failure {
                std::panic::resume_unwind(failure);
            }
            // Keep cleanup evidence even when the original test silences its
            // panic hook. The original failure continues unwinding unchanged.
            use std::io::Write;
            let message = failure
                .downcast_ref::<String>()
                .map(String::as_str)
                .or_else(|| failure.downcast_ref::<&str>().copied())
                .unwrap_or("non-string cleanup panic");
            let _ = writeln!(std::io::stderr(), "ABI test cleanup also failed: {message}");
        }
    }
}

/// A test-owned static type shell whose published roots cannot outlive its
/// physical storage. PyObject_Free also revokes its production type receipt.
#[allow(dead_code)]
pub struct StaticType(*mut molt_cpython_abi::abi_types::PyTypeObject);

#[allow(dead_code)]
impl StaticType {
    pub fn new() -> Self {
        unsafe {
            let pointer = molt_cpython_abi::api::memory::PyObject_Malloc(std::mem::size_of::<
                molt_cpython_abi::abi_types::PyTypeObject,
            >())
            .cast::<molt_cpython_abi::abi_types::PyTypeObject>();
            assert!(!pointer.is_null());
            pointer.write(std::mem::zeroed());
            (*pointer).ob_base.ob_base.ob_refcnt = 1;
            Self(pointer)
        }
    }
    pub fn as_ptr(&self) -> *mut molt_cpython_abi::abi_types::PyTypeObject {
        self.0
    }
}
impl std::ops::Deref for StaticType {
    type Target = molt_cpython_abi::abi_types::PyTypeObject;
    fn deref(&self) -> &Self::Target {
        unsafe { &*self.0 }
    }
}
impl std::ops::DerefMut for StaticType {
    fn deref_mut(&mut self) -> &mut Self::Target {
        unsafe { &mut *self.0 }
    }
}
impl Drop for StaticType {
    fn drop(&mut self) {
        molt_cpython_abi::api::errors::with_preserved_error(|| unsafe {
            for field in [
                &raw mut (*self.0).tp_dict,
                &raw mut (*self.0).tp_mro,
                &raw mut (*self.0).tp_bases,
                &raw mut (*self.0).tp_cache,
            ] {
                molt_cpython_abi::api::refcount::Py_CLEAR(field);
            }
            molt_cpython_abi::api::memory::PyObject_Free(self.0.cast());
        });
    }
}

// Standalone ABI fixtures have their own admitted native allocation provider.
// Real zero-budget reserve behavior is exercised by runtime-backed tests, not
// by this provider that constructs a normal native exception.
unsafe extern "C" fn memory_error() {
    unsafe {
        molt_cpython_abi::api::errors::PyErr_SetNone(
            (&raw mut molt_cpython_abi::abi_types::PyExc_MemoryError).cast(),
        );
    }
}

#[allow(dead_code)]
pub fn stub_runtime_hooks() -> RuntimeHooks {
    molt_cpython_abi::hooks::STUB_HOOKS
}

/// Own the transaction in the test's lexical scope, before its fixture values.
/// A cleanup assertion then belongs to that test instead of aborting the entire
/// integration binary from a thread-local destructor.
#[allow(dead_code)]
pub fn enter_abi_test(hooks: RuntimeHooks) -> AbiTestThreadStateTransaction {
    NATIVE_GC_NODES.with(|_| {});
    AbiTestThreadStateTransaction::new(hooks)
}

#[allow(dead_code)]
pub fn enter_runtime_class_abi_test(mut hooks: RuntimeHooks) -> AbiTestThreadStateTransaction {
    fake_runtime::wire_class_identity(&mut hooks);
    let transaction = enter_abi_test(hooks);
    fake_runtime::prepare_class_bindings();
    transaction
}

/// Consume the exact pending exception and render its normalized instance.
/// Tests use the public ownership API rather than reviving the deleted
/// text-only error side channel.
#[allow(dead_code)]
pub fn take_current_error_text() -> Option<String> {
    let error = molt_cpython_abi::api::errors::take_current_error()?;
    if error.value.is_null() {
        return None;
    }
    unsafe {
        let rendered = molt_cpython_abi::api::typeobj::PyObject_Str(error.value);
        if rendered.is_null() {
            molt_cpython_abi::api::errors::PyErr_Clear();
            return None;
        }
        let mut len = 0;
        let data = molt_cpython_abi::api::strings::PyUnicode_AsUTF8AndSize(rendered, &raw mut len);
        let text = (!data.is_null() && len >= 0).then(|| {
            String::from_utf8_lossy(std::slice::from_raw_parts(data.cast::<u8>(), len as usize))
                .into_owned()
        });
        molt_cpython_abi::api::refcount::Py_DECREF(rendered.cast::<PyObject>());
        molt_cpython_abi::api::errors::PyErr_Clear();
        text
    }
}
