pub(crate) mod cache;
pub(crate) mod lifecycle;
pub(crate) mod metrics;
pub(crate) mod names;
mod names_generated;
#[cfg(all(
    feature = "pc-sampler",
    any(
        all(target_os = "macos", target_arch = "aarch64"),
        all(target_os = "linux", target_arch = "x86_64")
    )
))]
pub(crate) mod pc_sampler;
pub(crate) mod pending_work;
pub(crate) mod program_stack;
mod program_stack_generated;
pub(crate) mod recursion;
pub(crate) mod runtime_state;
pub(crate) mod thread_state;
pub(crate) mod tls;

#[cfg(all(test, not(target_arch = "wasm32")))]
pub(crate) use lifecycle::run_runtime_worker;
pub(crate) use lifecycle::{
    clear_worker_thread_state, runtime_reset_for_init, runtime_teardown,
    runtime_teardown_for_process_exit, runtime_teardown_isolate, touch_tls_guard,
};
pub(crate) use metrics::{
    EXPECTED_LIVE_OBJECTS, leak_assertion_enabled, process_memory_snapshot, profile_enabled,
    profile_enabled_unchecked, profile_hit, profile_hit_bytes, profile_hit_bytes_unchecked,
    profile_hit_unchecked,
};
// The extern "C" profiling entrypoints only exist on non-wasm32 targets.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use metrics::{
    molt_profile_handle_resolve, molt_profile_handle_resolve_attached_body, molt_profile_snapshot,
    molt_profile_snapshot_attached_body, molt_profile_struct_field_store,
    molt_profile_struct_field_store_attached_body,
};
pub(crate) use recursion::{
    DEFAULT_RECURSION_LIMIT, recursion_guard_enter, recursion_guard_exit, recursion_limit_get,
    recursion_limit_set,
};
pub(crate) use runtime_state::runtime_extension_state_get_or_init;
pub(crate) use runtime_state::{
    RuntimeState, clear_thread_runtime_state, runtime_extension_states_clear_and_drop,
    set_thread_runtime_state,
};
#[cfg(test)]
pub(crate) use tls::molt_attached_context;
pub(crate) use tls::{
    CONTEXT_STACK, ExecutionTls, PARSE_ARENA, REPR_DEPTH, REPR_SET, REPR_STACK, execution_tls,
};
