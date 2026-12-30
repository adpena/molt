use crate::BuiltinExc;
use crate::RuntimeName;
use crate::builtins::functions::native_callable::{NativeCallableKind, NativeCallableSpec};
use crate::runtime_flags::{self, RuntimeFlag};
use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};

use molt_obj_model::MoltObject;

use crate::state::{RuntimeState, cache::clear_atomic_slots};
use crate::{
    ClassEdgeOwnership, PyToken, TYPE_ID_DICT, TYPE_ID_GENERIC_ALIAS, TYPE_ID_STRING,
    TYPE_ID_TUPLE, TYPE_ID_TYPE, alloc_class_obj, alloc_dict_with_pairs, alloc_generic_alias,
    alloc_instance_for_class, alloc_list, alloc_property_obj, alloc_string, alloc_super_obj,
    alloc_tuple, builtin_classes, builtin_type_bits, call_callable0, call_callable1,
    call_callable2, class_bases_bits, class_bases_vec, class_bump_layout_version, class_dict_bits,
    class_layout_version_bits, class_mro_vec, class_set_qualname_bits, clear_exception,
    dec_ref_bits, dict_del_in_place, dict_get_in_place, dict_set_in_place, dict_update_apply,
    exception_pending, generic_alias_origin_bits, inc_ref_bits, init_atomic_bits,
    instance_dict_bits, is_truthy, isinstance_runtime, issubclass_bits, issubclass_runtime,
    missing_bits, molt_contains_attached_body, molt_dict_get_attached_body, molt_eq_attached_body,
    molt_getattr_builtin_attached_body, molt_index_attached_body, molt_iter_attached_body,
    molt_len_attached_body, molt_repr_from_obj_attached_body, molt_set_attr_name_attached_body,
    molt_setitem_method_attached_body, obj_from_bits, object_class_bits, object_type_id,
    property_del_bits, property_get_bits, property_set_bits, raise_exception, raise_not_iterable,
    runtime_state, string_obj_to_owned, to_i64, tuple_from_iter_bits, type_of_bits,
};
#[cfg(test)]
use crate::{dynamic_attr_name_bits, molt_hash_builtin_attached_body};

pub(crate) mod class_construction;
pub(crate) mod class_model;
pub(crate) mod compiled_loader;
pub(crate) mod concrete_types;
pub(crate) mod dataclasses;
pub(crate) mod descriptor_objects;
mod direct_member;
pub(crate) mod dynamic_class_attr;
pub(crate) mod keyword_metadata;
pub(crate) mod module_spec;
pub(crate) mod native_class;
pub(crate) mod native_constructors;
pub(crate) mod native_descriptors;
mod pinned_members;
#[cfg(test)]
mod runtime_class_policy_tests;
pub(crate) mod sentinel;
mod source_loader;
pub(crate) mod template;
pub(crate) mod typing;
pub(crate) mod union_type;
pub use typing::{
    molt_generic_base, molt_type_alias, molt_type_parameter, molt_typing_idfunc, molt_typing_types,
};
pub(crate) mod wrappers;

pub use class_construction::*;
pub(crate) use class_construction::{call_vararg_args, call_vararg_kwargs, call_with_kwargs};
pub use class_model::*;
pub use compiled_loader::*;
pub use concrete_types::*;
pub(crate) use concrete_types::{
    capsule_class, cell_class, frame_class_ready, frame_locals_proxy_class, mappingproxy_class,
    mappingproxy_class_bits, mappingproxy_from_mapping, method_class, method_ptr_from_bits,
    simplenamespace_class,
};
pub use dataclasses::*;
pub use descriptor_objects::*;
pub(crate) use direct_member::{class_runs, instance_runs};
pub(crate) use dynamic_class_attr::dynamic_class_attribute_class;
pub use dynamic_class_attr::*;
pub use keyword_metadata::*;
pub(crate) use module_spec::module_spec_suffix_value;
pub(crate) use module_spec::molt_importlib_module_spec_type_attached_body;
pub(crate) use module_spec::{alloc_module_spec, builtin_module_spec};
pub use native_descriptors::*;
pub(crate) use pinned_members::complete_pinned_function;
pub use pinned_members::{
    molt_importlib_bootstrap_external_function, molt_importlib_bootstrap_function,
};
pub use source_loader::*;
pub(crate) use source_loader::{runs_native_create, runs_native_exec, source_file_loader};
pub use wrappers::*;
pub use {
    module_spec::molt_importlib_module_spec_cached_get,
    module_spec::molt_importlib_module_spec_cached_set, module_spec::molt_importlib_module_spec_eq,
    module_spec::molt_importlib_module_spec_has_location_get,
    module_spec::molt_importlib_module_spec_has_location_set,
    module_spec::molt_importlib_module_spec_init, module_spec::molt_importlib_module_spec_parent,
    module_spec::molt_importlib_module_spec_repr, module_spec::molt_importlib_module_spec_type,
};

macro_rules! define_types_runtime_state {
    (@unit $field:ident) => {
        ()
    };
    ($($field:ident),+ $(,)?) => {
        const TYPES_RUNTIME_SLOT_COUNT: usize = <[()]>::len(&[
            $(define_types_runtime_state!(@unit $field)),+
        ]);

        pub(crate) struct TypesRuntimeState {
            $(pub(crate) $field: AtomicU64,)+
        }

        impl TypesRuntimeState {
            pub(crate) fn new() -> Self {
                Self {
                    $($field: AtomicU64::new(0),)+
                }
            }

            fn slots(&self) -> Vec<&AtomicU64> {
                let mut slots = Vec::with_capacity(TYPES_RUNTIME_SLOT_COUNT);
                $(slots.push(&self.$field);)+
                slots
            }
        }
    };
}

define_types_runtime_state! {
    io_rw_pair_class,
    io_newline_decoder_class,
    context_class,
    context_var_class,
    context_token_class,
    context_missing_class,
    context_missing,
    context_keys_iterator_class,
    context_values_iterator_class,
    context_items_iterator_class,
    mappingproxy_class,
    simplenamespace_class,
    sentinel_class,
    template_class,
    interpolation_class,
    template_iterator_class,
    ast_base,
    ast_load,
    ast_node_types,
    typing_typevar,
    typing_paramspec,
    typing_typevartuple,
    typing_args,
    typing_kwargs,
    typing_alias,
    typing_generic,
    typing_no_default_type,
    typing_no_default,
    typing_constevaluator,

    stat_result_class,
    capsule_class,
    cell_class,
    dynamic_class_attribute_class,
    method_class,
    member_descriptor_class,
    getset_descriptor_class,
    frame_f_locals_descriptor,
    frame_f_locals_get_fn,
    frame_f_lineno_get_fn,
    frame_f_lasti_get_fn,
    frame_f_back_get_fn,
    frame_locals_proxy_class,
    cell_contents_get_fn,
    cell_contents_set_fn,
    cell_contents_delete_fn,
    module_spec_class,
    compiled_loader_builtin_class,
    compiled_loader_frozen_class,
    compiled_extension_loader_class,
    path_finder_class,
    image_finder_class,
    loader_basics_class,
    source_loader_class,
    file_loader_class,
    source_file_loader_class,
    source_to_code,
    source_to_code_code,
    file_get_data,
    file_get_data_code,
    pinned_functions,
}

pub(crate) fn types_state(_py: &PyToken<'_>) -> &'static TypesRuntimeState {
    &runtime_state(_py).types
}

pub(crate) fn types_clear_runtime_state(_py: &PyToken<'_>, state: &RuntimeState) {
    crate::gil_assert();
    let slots = state.types.slots();
    clear_atomic_slots(_py, &slots);
}

pub(crate) fn types_runtime_class_roots(py: &PyToken<'_>, state: &RuntimeState) -> Vec<u64> {
    crate::state::cache::cached_runtime_class_roots(py, &state.types.slots())
}

/// Clear callback-bearing cache owners, retaining canonical class identities
/// until the shared runtime-class retirement transaction reaches its tail.
pub(crate) fn types_clear_runtime_callbacks(py: &PyToken<'_>, state: &RuntimeState) -> bool {
    crate::state::cache::clear_cached_runtime_callbacks(py, &state.types.slots())
}

pub(crate) use crate::builtins::methods::builtin_func_bits;

/// Allocate one owned helper for the fresh bootstrap payload. Public helpers
/// are retained by the receiving module namespace; the coroutine implementation
/// is retained privately by types.py. Neither family has a second cache owner.
fn alloc_bootstrap_runtime_function(
    py: &PyToken<'_>,
    callable: crate::builtins::functions::RuntimeCallableRef,
    arity: u64,
    signature: Option<(&[&[u8]], bool, bool)>,
) -> u64 {
    if exception_pending(py) {
        return 0;
    }
    let ptr = crate::builtins::functions::alloc_runtime_function_obj(py, callable, arity);
    if ptr.is_null() {
        return 0;
    }
    let bits = MoltObject::from_ptr(ptr).bits();
    if let Some((arg_names, has_vararg, has_varkw)) = signature
        && !crate::builtins::methods::configure_builtin_signature(
            py, bits, arg_names, has_vararg, has_varkw,
        )
    {
        dec_ref_bits(py, bits);
        return 0;
    }
    bits
}

fn runtime_class_init_failed(_py: &PyToken<'_>, class_bits: u64, name: &str) -> u64 {
    molt_cpython_abi::api::errors::with_preserved_error(|| {
        if let Some(class) = obj_from_bits(class_bits).as_ptr() {
            // This constructor owns the unpublished identity, including any
            // namespace callables and MRO edges installed before the failure.
            unsafe { crate::object::class_storage::clear_class_runtime_contents(_py, class) };
            crate::class_break_cycles(_py, class_bits);
            dec_ref_bits(_py, class_bits);
        }
    });
    if !exception_pending(_py) {
        let _ = raise_exception::<u64>(
            _py,
            BuiltinExc::SystemError,
            &format!("{name} class initialization failed"),
        );
    }
    0
}

pub(crate) use crate::object::class_storage::ClassSemanticPolicy;

/// Build a runtime-owned class completely before publishing its cache slot.
///
/// The `types`, `functools`, and `operator` factory callers use this authority
/// so base, layout, namespace, callable, definition-finalization, and mutation
/// policy failures cannot cache a partially initialized class.
pub(crate) struct RuntimeClassLayout {
    pub semantics: ClassSemanticPolicy,
    /// Native C-spec creation module, independent of later heap metadata edits.
    /// Python-defined runtime helpers leave this absent.
    pub native_module: Option<&'static str>,
    pub layout_size: i64,
    /// The type has state that its base has not, held in this shape. `Plain`
    /// is state in the storage that every object with a dictionary has.
    pub native_state: Option<crate::object::ObjectShapeId>,
    pub native_slots: Option<crate::object::class_storage::ClassSlotPolicy>,
}

impl RuntimeClassLayout {
    pub(crate) const PYTHON_HEAP_DICT: Self = Self {
        semantics: ClassSemanticPolicy::heap(false, true),
        native_module: None,
        layout_size: std::mem::size_of::<molt_codegen_abi::InstanceDictTail>() as i64,
        native_state: None,
        native_slots: None,
    };
}

pub(crate) fn init_cached_runtime_class_configured(
    _py: &PyToken<'_>,
    slot: &AtomicU64,
    name: &str,
    layout: RuntimeClassLayout,
    configure: impl FnOnce(u64, *mut u8) -> bool,
) -> u64 {
    let base = builtin_classes(_py).object;
    init_cached_runtime_class_with_bases(_py, slot, name, &[base], layout, configure)
}

pub(crate) fn init_cached_runtime_class_with_bases(
    _py: &PyToken<'_>,
    slot: &AtomicU64,
    name: &str,
    bases: &[u64],
    layout: RuntimeClassLayout,
    configure: impl FnOnce(u64, *mut u8) -> bool,
) -> u64 {
    let RuntimeClassLayout {
        semantics,
        native_module,
        layout_size,
        native_state,
        native_slots,
    } = layout;
    if exception_pending(_py) {
        return 0;
    }
    init_atomic_bits(_py, slot, || {
        let name_ptr = alloc_string(_py, name.as_bytes());
        if name_ptr.is_null() {
            return 0;
        }
        let name_bits = MoltObject::from_ptr(name_ptr).bits();
        let class_ptr = alloc_class_obj(_py, name_bits);
        dec_ref_bits(_py, name_bits);
        if class_ptr.is_null() {
            return 0;
        }
        let class_bits = MoltObject::from_ptr(class_ptr).bits();
        if let Some(policy) = native_slots {
            unsafe { crate::object::class_storage::class_declare_native_slots(class_ptr, policy) };
        }
        if let Some(shape) = native_state
            && !unsafe { crate::object::class_set_instance_shape_id(class_ptr, shape) }
        {
            return runtime_class_init_failed(_py, class_bits, name);
        }
        let builtins = builtin_classes(_py);
        if !unsafe {
            crate::object::object_init_class_edge_unpublished(
                _py,
                class_ptr,
                builtins.type_obj,
                ClassEdgeOwnership::Owned,
            )
        } {
            return runtime_class_init_failed(_py, class_bits, name);
        }

        let base_result = if let [base] = *bases {
            molt_class_set_base_attached_body(_py, class_bits, base)
        } else {
            let tuple = alloc_tuple(_py, bases);
            if tuple.is_null() {
                return runtime_class_init_failed(_py, class_bits, name);
            }
            let tuple = MoltObject::from_ptr(tuple).bits();
            let result = molt_class_set_base_attached_body(_py, class_bits, tuple);
            dec_ref_bits(_py, tuple);
            result
        };
        dec_ref_bits(_py, base_result);
        let published = class_bases_vec(unsafe { class_bases_bits(class_ptr) });
        if exception_pending(_py) || published.as_slice() != bases {
            return runtime_class_init_failed(_py, class_bits, name);
        }

        let dict_bits = unsafe { class_dict_bits(class_ptr) };
        let Some(dict_ptr) = obj_from_bits(dict_bits).as_ptr() else {
            return runtime_class_init_failed(_py, class_bits, name);
        };
        if unsafe { object_type_id(dict_ptr) } != TYPE_ID_DICT {
            return runtime_class_init_failed(_py, class_bits, name);
        }
        let layout_name = crate::NameId::DunderMoltLayoutSize.bits(_py);
        if layout_name == 0 || exception_pending(_py) {
            return runtime_class_init_failed(_py, class_bits, name);
        }
        let layout_bits = MoltObject::from_int(layout_size).bits();
        if !unsafe { dict_set_in_place(_py, dict_ptr, layout_name, layout_bits) }
            || !configure(class_bits, dict_ptr)
        {
            return runtime_class_init_failed(_py, class_bits, name);
        }
        let static_module = native_module
            .filter(|_| semantics.origin() == crate::object::class_storage::ClassOrigin::Static);
        if let Some(module) = native_module.filter(|_| static_module.is_none()) {
            let key = crate::NameId::DunderModule.owned_bits(_py);
            let value = crate::dynamic_attr_name_bits(_py, module.as_bytes());
            let (Some(key), Some(value)) = (key, value) else {
                for bits in key.into_iter().chain(value) {
                    dec_ref_bits(_py, bits);
                }
                return runtime_class_init_failed(_py, class_bits, name);
            };
            let configured = unsafe { dict_set_in_place(_py, dict_ptr, key, value) };
            dec_ref_bits(_py, key);
            dec_ref_bits(_py, value);
            if !configured {
                return runtime_class_init_failed(_py, class_bits, name);
            }
            if semantics.origin() == crate::object::class_storage::ClassOrigin::Heap
                && unsafe {
                    crate::object::class_storage::class_capture_native_module(_py, class_ptr, false)
                }
                .is_err()
            {
                return runtime_class_init_failed(_py, class_bits, name);
            }
        }
        if unsafe { crate::object::class_finish_definition(_py, class_ptr) }.is_err()
            || !unsafe { semantics.apply_with_static_module(_py, class_ptr, static_module) }
        {
            return runtime_class_init_failed(_py, class_bits, name);
        }
        // No observer can obtain the cached identity before its namespace,
        // physical layout, and explicit mutation policy have committed.
        class_bits
    })
}

#[derive(Clone, Copy)]
pub(crate) struct RuntimeMethodSignature<'a> {
    arg_names: &'a [&'a [u8]],
    has_vararg: bool,
    has_varkw: bool,
    positional_only: usize,
}

pub(crate) const NO_RUNTIME_ARGUMENT_NAMES: &[&[u8]] = &[];
pub(crate) const SELF_RUNTIME_ARGUMENT_NAMES: &[&[u8]] = &[b"self"];

impl<'a> RuntimeMethodSignature<'a> {
    pub(crate) const fn new(arg_names: &'a [&'a [u8]], has_vararg: bool, has_varkw: bool) -> Self {
        Self {
            arg_names,
            has_vararg,
            has_varkw,
            positional_only: 0,
        }
    }

    pub(crate) const fn with_positional_only(mut self, count: usize) -> Self {
        self.positional_only = count;
        self
    }
}

pub(crate) struct RuntimeClassMethodSpec<'a> {
    name: crate::NameId,
    kind: NativeCallableKind,
    callable: crate::builtins::functions::RuntimeCallableRef,
    arity: u64,
    signature: Option<RuntimeMethodSignature<'a>>,
    owner_context: bool,
    doc: Option<&'static str>,
}

impl<'a> RuntimeClassMethodSpec<'a> {
    pub(crate) const fn fixed(
        name: crate::NameId,
        kind: NativeCallableKind,
        callable: crate::builtins::functions::RuntimeCallableRef,
        arity: u64,
    ) -> Self {
        Self {
            name,
            kind,
            callable,
            arity,
            signature: None,
            owner_context: false,
            doc: None,
        }
    }

    pub(crate) const fn with_signature(
        name: crate::NameId,
        kind: NativeCallableKind,
        callable: crate::builtins::functions::RuntimeCallableRef,
        arity: u64,
        signature: RuntimeMethodSignature<'a>,
    ) -> Self {
        Self {
            name,
            kind,
            callable,
            arity,
            signature: Some(signature),
            owner_context: false,
            doc: None,
        }
    }
    pub(crate) const fn with_doc(mut self, doc: Option<&'static str>) -> Self {
        self.doc = doc;
        self
    }
    /// Retain the declaring class as the native entry's hidden first argument.
    /// Public receivers still pass through ordinary constructor admission.
    pub(crate) const fn with_owner_context(mut self) -> Self {
        self.owner_context = true;
        self
    }
}

pub(crate) fn init_cached_runtime_class(
    _py: &PyToken<'_>,
    slot: &AtomicU64,
    name: &str,
    layout: RuntimeClassLayout,
    methods: &[RuntimeClassMethodSpec<'_>],
) -> u64 {
    init_cached_runtime_class_configured(_py, slot, name, layout, |class_bits, dict_ptr| {
        configure_runtime_class_methods(_py, class_bits, dict_ptr, methods)
    })
}

pub(crate) fn configure_runtime_class_methods(
    _py: &PyToken<'_>,
    class_bits: u64,
    dict_ptr: *mut u8,
    methods: &[RuntimeClassMethodSpec<'_>],
) -> bool {
    for method in methods {
        let spec = if method.kind == NativeCallableKind::Constructor {
            NativeCallableSpec::constructor(class_bits)
        } else {
            NativeCallableSpec::declared(method.kind, class_bits, method.name)
        };
        let spec = NativeCallableSpec {
            doc: method.doc,
            ..spec
        };
        let bits = if let Some(signature) = method.signature {
            crate::builtins::methods::builtin_func_bits_with_signature(
                _py,
                spec,
                method.callable,
                method.arity,
                &[],
                signature.positional_only,
                signature.arg_names,
                signature.has_vararg,
                signature.has_varkw,
            )
        } else {
            crate::builtins::methods::builtin_func_bits(_py, spec, method.callable, method.arity)
        };
        if method.owner_context {
            let Some(ptr) = obj_from_bits(bits).as_ptr() else {
                return false;
            };
            unsafe {
                crate::object::layout::function_set_closure_bits(
                    _py,
                    ptr,
                    class_bits,
                    crate::FunctionCallAbi::OpaqueContextFirst,
                );
            }
        }
        if !set_class_method(_py, dict_ptr, method.name, bits) {
            return false;
        }
    }
    true
}

#[must_use]
pub(crate) fn set_class_method(
    _py: &PyToken<'_>,
    dict_ptr: *mut u8,
    name: crate::NameId,
    fn_bits: u64,
) -> bool {
    if fn_bits == 0 || exception_pending(_py) {
        return false;
    }
    let Some(name_bits) = name.owned_bits(_py) else {
        return false;
    };
    let published = unsafe { dict_set_in_place(_py, dict_ptr, name_bits, fn_bits) };
    dec_ref_bits(_py, name_bits);
    published
}

pub(crate) fn molt_types_coroutine_attached_body(_py: &crate::PyToken<'_>, func_bits: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        if !crate::builtins::callable::is_callable_impl(_py, func_bits) {
            return raise_exception::<_>(
                _py,
                BuiltinExc::TypeError,
                "types.coroutine() expects a callable",
            );
        }
        let Some(func_ptr) = obj_from_bits(func_bits).as_ptr() else {
            return raise_exception::<_>(
                _py,
                BuiltinExc::TypeError,
                "types.coroutine() expects a function",
            );
        };
        unsafe {
            if object_type_id(func_ptr) != crate::TYPE_ID_FUNCTION {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::TypeError,
                    "types.coroutine() runtime path expects a function",
                );
            }
            let code_bits = crate::function_code_bits(func_ptr);
            let Some(code_ptr) = obj_from_bits(code_bits).as_ptr() else {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::TypeError,
                    "types.coroutine() function has no code object",
                );
            };
            if object_type_id(code_ptr) != crate::TYPE_ID_CODE {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::TypeError,
                    "types.coroutine() function has invalid code object",
                );
            }
            match crate::object::layout::code_execution_kind(code_ptr) {
                crate::object::layout::CodeExecutionKind::Coroutine => {
                    inc_ref_bits(_py, func_bits);
                    func_bits
                }
                crate::object::layout::CodeExecutionKind::Generator => {
                    if crate::object::layout::code_protocol_flags(code_ptr)
                        & crate::object::layout::CO_ITERABLE_COROUTINE
                        != 0
                    {
                        inc_ref_bits(_py, func_bits);
                        return func_bits;
                    }
                    let clone = crate::object::builders::clone_code_obj_with_protocol_flags(
                        _py,
                        code_ptr,
                        crate::object::layout::CO_ITERABLE_COROUTINE,
                    );
                    if clone.is_null() {
                        return MoltObject::none().bits();
                    }
                    let clone_bits = MoltObject::from_ptr(clone).bits();
                    let attached = crate::function_set_code_bits(_py, func_ptr, clone_bits);
                    dec_ref_bits(_py, clone_bits);
                    if !attached {
                        return MoltObject::none().bits();
                    }
                    inc_ref_bits(_py, func_bits);
                    func_bits
                }
                crate::object::layout::CodeExecutionKind::Direct
                | crate::object::layout::CodeExecutionKind::AsyncGenerator => raise_exception::<_>(
                    _py,
                    BuiltinExc::TypeError,
                    "types.coroutine() runtime path expects a generator or coroutine function",
                ),
            }
        }
    })
}

/// Shared native class identities for the C provider and the type bootstrap.
/// The caller owns the staged namespace until every insertion succeeds.
pub(crate) fn publish_runtime_types(_py: &PyToken<'_>, dict_ptr: *mut u8) -> bool {
    let debug_bootstrap = runtime_flags::enabled(RuntimeFlag::MOLT_DEBUG_TYPES_BOOTSTRAP);
    let trace_stage = |stage: &str| {
        if debug_bootstrap {
            eprintln!("molt types bootstrap stage={stage}");
        }
    };
    let builtins = builtin_classes(_py);
    trace_stage("builtins");
    let mappingproxy_bits = mappingproxy_class(_py);
    trace_stage("mappingproxy");
    if mappingproxy_bits == 0 {
        return false;
    }
    let simplenamespace_bits = simplenamespace_class(_py);
    trace_stage("simplenamespace");
    if simplenamespace_bits == 0 {
        return false;
    }
    let capsule_bits = capsule_class(_py);
    trace_stage("capsule");
    if capsule_bits == 0 {
        return false;
    }
    let cell_bits = cell_class(_py);
    trace_stage("cell");
    if cell_bits == 0 {
        return false;
    }
    let method_type_bits = method_class(_py);
    trace_stage("method_type_done");
    if method_type_bits == 0 {
        return false;
    }

    // Bootstrap-critical descriptor exports must come from stable runtime
    // type objects, not reflective attribute probing that can recurse back
    // into the still-initializing attribute/type machinery.
    let wrapper_descriptor_bits = builtins.wrapper_descriptor;
    trace_stage("wrapper_descriptor");
    let method_wrapper_bits = builtins.method_wrapper;
    trace_stage("method_wrapper");
    let method_descriptor_bits = builtins.method_descriptor;
    trace_stage("method_descriptor");
    let classmethod_descriptor_bits = builtins.classmethod_descriptor;
    trace_stage("classmethod_descriptor");
    let getset_descriptor_bits = getset_descriptor_class(_py);
    trace_stage("getset_descriptor");
    if getset_descriptor_bits == 0 {
        return false;
    }
    let member_descriptor_bits = member_descriptor_class(_py);
    trace_stage("member_descriptor");
    if member_descriptor_bits == 0 {
        return false;
    }

    use molt_codegen_abi::RuntimeClassExport;
    for (name, slot) in RuntimeClassExport::entries(|major, minor| {
        crate::object::ops_sys::runtime_target_at_least(_py, major, minor)
    }) {
        let value = match slot {
            RuntimeClassExport::AsyncGeneratorType => builtins.async_generator,
            RuntimeClassExport::BuiltinFunctionType => builtins.builtin_function_or_method,
            RuntimeClassExport::BuiltinMethodType => builtins.builtin_function_or_method,
            RuntimeClassExport::CapsuleType => capsule_bits,
            RuntimeClassExport::CellType => cell_bits,
            RuntimeClassExport::ClassMethodDescriptorType => classmethod_descriptor_bits,
            RuntimeClassExport::CodeType => builtins.code,
            RuntimeClassExport::CoroutineType => builtins.coroutine,
            RuntimeClassExport::EllipsisType => builtins.ellipsis_type,
            RuntimeClassExport::FrameType => builtins.frame,
            RuntimeClassExport::FunctionType => builtins.function,
            RuntimeClassExport::GeneratorType => builtins.generator,
            RuntimeClassExport::MappingProxyType => mappingproxy_bits,
            RuntimeClassExport::MethodType => method_type_bits,
            RuntimeClassExport::MethodDescriptorType => method_descriptor_bits,
            RuntimeClassExport::MethodWrapperType => method_wrapper_bits,
            RuntimeClassExport::ModuleType => builtins.module,
            RuntimeClassExport::NoneType => builtins.none_type,
            RuntimeClassExport::NotImplementedType => builtins.not_implemented_type,
            RuntimeClassExport::GenericAlias => builtins.generic_alias,
            RuntimeClassExport::GetSetDescriptorType => getset_descriptor_bits,
            RuntimeClassExport::LambdaType => builtins.function,
            RuntimeClassExport::MemberDescriptorType => member_descriptor_bits,
            RuntimeClassExport::SimpleNamespace => simplenamespace_bits,
            RuntimeClassExport::TracebackType => builtins.traceback,
            RuntimeClassExport::UnionType => builtins.union_type,
            RuntimeClassExport::WrapperDescriptorType => wrapper_descriptor_bits,
            RuntimeClassExport::FrameLocalsProxyType => frame_locals_proxy_class(_py),
            RuntimeClassExport::LazyImportType => builtins.lazy_import,
        };
        let key = name.bits(_py);
        if value == 0 || key == 0 || !unsafe { dict_set_in_place(_py, dict_ptr, key, value) } {
            return false;
        }
    }
    true
}

fn build_types_bootstrap_dict(_py: &PyToken<'_>) -> u64 {
    let debug_bootstrap = runtime_flags::enabled(RuntimeFlag::MOLT_DEBUG_TYPES_BOOTSTRAP);
    let trace_stage = |stage: &str| {
        if debug_bootstrap {
            eprintln!("molt types bootstrap stage={stage}");
        }
    };
    trace_stage("start");
    let dict_ptr = alloc_dict_with_pairs(_py, &[]);
    if dict_ptr.is_null() {
        return 0;
    }
    let dict_bits = MoltObject::from_ptr(dict_ptr).bits();
    let release_failed_payload = || {
        dec_ref_bits(_py, dict_bits);
        0
    };
    if !publish_runtime_types(_py, dict_ptr) {
        return release_failed_payload();
    }
    let dynamic_class_attr_bits = dynamic_class_attribute_class(_py);
    trace_stage("dynamic_class_attribute");
    if dynamic_class_attr_bits == 0 {
        return release_failed_payload();
    }

    let key = crate::NameId::DynamicClassAttribute.bits(_py);
    if key == 0 || !unsafe { dict_set_in_place(_py, dict_ptr, key, dynamic_class_attr_bits) } {
        return release_failed_payload();
    }
    // Each bootstrap result owns its helper functions. types.py moves public
    // helpers into its module namespace and keeps coroutine under its private
    // implementation binding; releasing this payload releases its own edges.
    for (name, fn_ptr, arity, signature) in [
        ("coroutine", fn_ref!(molt_types_coroutine), 1, None),
        (
            "get_original_bases",
            fn_ref!(molt_types_get_original_bases),
            1,
            None,
        ),
        (
            "prepare_class",
            fn_ref!(molt_types_prepare_class),
            2,
            Some((NO_RUNTIME_ARGUMENT_NAMES, true, true)),
        ),
        (
            "resolve_bases",
            fn_ref!(molt_types_resolve_bases),
            2,
            Some((NO_RUNTIME_ARGUMENT_NAMES, true, true)),
        ),
        (
            "new_class",
            fn_ref!(molt_types_new_class),
            2,
            Some((NO_RUNTIME_ARGUMENT_NAMES, true, true)),
        ),
    ] {
        let value = alloc_bootstrap_runtime_function(_py, fn_ptr, arity, signature);
        if value == 0 {
            return release_failed_payload();
        }
        let _value_owner = crate::PtrDropGuard::new(
            _py,
            obj_from_bits(value).as_ptr().expect("bootstrap function"),
        );
        let key = alloc_string(_py, name.as_bytes());
        if key.is_null() {
            return release_failed_payload();
        }
        let _key_owner = crate::PtrDropGuard::new(_py, key);
        let completed =
            unsafe { dict_set_in_place(_py, dict_ptr, MoltObject::from_ptr(key).bits(), value) };
        if !completed {
            return release_failed_payload();
        }
    }
    trace_stage("dict_populated");
    trace_stage("done");
    dict_bits
}

pub(crate) fn molt_types_bootstrap_attached_body(_py: &crate::PyToken<'_>) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let dict_bits = build_types_bootstrap_dict(_py);
        if dict_bits == 0 {
            return MoltObject::none().bits();
        }
        dict_bits
    })
}
include!("../attached_exports_generated/builtins/types.rs");

#[cfg(test)]
mod tests {
    use super::*;
    use crate::function_dict_bits;
    use crate::object::maybe_ptr_from_bits;
    use crate::object::seq_access::locked_len;
    use std::sync::Once;
    use std::sync::atomic::Ordering;

    static INIT: Once = Once::new();

    fn init_runtime(py: &crate::PyToken<'_>) {
        INIT.call_once(|| {
            assert_ne!(crate::lifecycle::init(), 0);
        });
        let _ = crate::molt_exception_clear_attached_body(py);
    }

    unsafe fn ref_count(bits: u64) -> u32 {
        let ptr = maybe_ptr_from_bits(bits).expect("expected heap object");
        let header = unsafe { crate::header_from_obj_ptr(ptr) };
        unsafe { (*header).ref_count_snapshot() }
    }

    #[test]
    fn type_new_borrows_kwargs_dict() {
        let _test = crate::test_support::RuntimeTestTransaction::new();
        let fixture_execution = crate::concurrency::RuntimeExecutionGuard::enter();
        let py = fixture_execution.token();

        init_runtime(py);

        crate::with_gil_entry_nopanic!(_py, {
            unsafe {
                let builtins = builtin_classes(_py);
                let name_ptr = alloc_string(_py, b"KwargsBorrowedTypeNew");
                assert!(!name_ptr.is_null());
                let name_bits = MoltObject::from_ptr(name_ptr).bits();
                let bases_ptr = alloc_tuple(_py, &[builtins.object]);
                assert!(!bases_ptr.is_null());
                let bases_bits = MoltObject::from_ptr(bases_ptr).bits();
                let ns_ptr = alloc_dict_with_pairs(_py, &[]);
                assert!(!ns_ptr.is_null());
                let ns_bits = MoltObject::from_ptr(ns_ptr).bits();
                let kwargs_ptr = alloc_dict_with_pairs(_py, &[]);
                assert!(!kwargs_ptr.is_null());
                let kwargs_bits = MoltObject::from_ptr(kwargs_ptr).bits();
                inc_ref_bits(_py, kwargs_bits);
                let before = ref_count(kwargs_bits);

                let cls_bits = molt_type_new_attached_body(
                    _py,
                    builtins.type_obj,
                    name_bits,
                    bases_bits,
                    ns_bits,
                    kwargs_bits,
                );

                assert!(
                    !exception_pending(_py),
                    "type.__new__ with empty kwargs left an exception pending"
                );
                assert_eq!(
                    ref_count(kwargs_bits),
                    before,
                    "type.__new__ must borrow kwargs; caller owns argument cleanup"
                );

                dec_ref_bits(_py, cls_bits);
                dec_ref_bits(_py, kwargs_bits);
                dec_ref_bits(_py, kwargs_bits);
                dec_ref_bits(_py, ns_bits);
                dec_ref_bits(_py, bases_bits);
                dec_ref_bits(_py, name_bits);
            }
        });
    }

    #[test]
    fn type_init_borrows_kwargs_dict() {
        let _test = crate::test_support::RuntimeTestTransaction::new();
        let fixture_execution = crate::concurrency::RuntimeExecutionGuard::enter();
        let py = fixture_execution.token();

        init_runtime(py);

        crate::with_gil_entry_nopanic!(_py, {
            unsafe {
                let kwargs_ptr = alloc_dict_with_pairs(_py, &[]);
                assert!(!kwargs_ptr.is_null());
                let kwargs_bits = MoltObject::from_ptr(kwargs_ptr).bits();
                inc_ref_bits(_py, kwargs_bits);
                let before = ref_count(kwargs_bits);

                let result = molt_type_init_attached_body(
                    _py,
                    MoltObject::none().bits(),
                    MoltObject::none().bits(),
                    MoltObject::none().bits(),
                    MoltObject::none().bits(),
                    kwargs_bits,
                );

                assert!(obj_from_bits(result).is_none());
                assert_eq!(
                    ref_count(kwargs_bits),
                    before,
                    "type.__init__ must borrow kwargs; caller owns argument cleanup"
                );
                dec_ref_bits(_py, kwargs_bits);
                dec_ref_bits(_py, kwargs_bits);
            }
        });
    }

    #[test]
    fn types_bootstrap_payloads_own_their_helpers_without_runtime_cache_edges() {
        let _test = crate::test_support::RuntimeTestTransaction::new();
        let fixture_execution = crate::concurrency::RuntimeExecutionGuard::enter();
        let py = fixture_execution.token();

        init_runtime(py);

        let first_bits = molt_types_bootstrap_attached_body(py);
        let second_bits = molt_types_bootstrap_attached_body(py);

        crate::with_gil_entry_nopanic!(_py, {
            unsafe {
                assert!(
                    !exception_pending(_py),
                    "types bootstrap must not leave an exception pending"
                );
                assert_ne!(
                    first_bits, second_bits,
                    "types bootstrap must return independent module dicts"
                );

                let first_ptr = maybe_ptr_from_bits(first_bits).expect("first bootstrap dict");
                let second_ptr = maybe_ptr_from_bits(second_bits).expect("second bootstrap dict");
                assert_eq!(object_type_id(first_ptr), TYPE_ID_DICT);
                assert_eq!(object_type_id(second_ptr), TYPE_ID_DICT);

                for name in [
                    "coroutine",
                    "get_original_bases",
                    "prepare_class",
                    "resolve_bases",
                    "new_class",
                ] {
                    let key_ptr = alloc_string(_py, name.as_bytes());
                    assert!(!key_ptr.is_null());
                    let key_bits = MoltObject::from_ptr(key_ptr).bits();
                    let first_helper = dict_get_in_place(_py, first_ptr, key_bits)
                        .expect("dictionary lookup succeeds")
                        .expect("first helper");
                    let second_helper = dict_get_in_place(_py, second_ptr, key_bits)
                        .expect("dictionary lookup succeeds")
                        .expect("second helper");
                    assert_ne!(
                        first_helper, second_helper,
                        "independent bootstrap payloads own independent helpers"
                    );
                    assert_eq!(
                        ref_count(first_helper),
                        1,
                        "only this payload retains its helper"
                    );
                    assert_eq!(
                        ref_count(second_helper),
                        1,
                        "no second runtime cache retains a helper"
                    );
                    inc_ref_bits(_py, first_helper);
                    assert!(
                        dict_del_in_place(_py, first_ptr, key_bits)
                            .expect("payload dictionary deletion succeeds")
                    );
                    assert_eq!(
                        ref_count(first_helper),
                        1,
                        "payload deletion releases its helper edge"
                    );
                    assert!(!exception_pending(_py));
                    dec_ref_bits(_py, first_helper);
                    dec_ref_bits(_py, key_bits);
                }

                let cached_classes = [
                    ("MappingProxyType", mappingproxy_class(_py)),
                    ("SimpleNamespace", simplenamespace_class(_py)),
                    ("CapsuleType", capsule_class(_py)),
                    ("CellType", cell_class(_py)),
                    ("DynamicClassAttribute", dynamic_class_attribute_class(_py)),
                    ("MethodType", method_class(_py)),
                    ("GetSetDescriptorType", getset_descriptor_class(_py)),
                    ("MemberDescriptorType", member_descriptor_class(_py)),
                ];
                for (name, class) in cached_classes {
                    let key = alloc_string(_py, name.as_bytes());
                    assert!(!key.is_null());
                    let key = MoltObject::from_ptr(key).bits();
                    assert_eq!(
                        dict_get_in_place(_py, first_ptr, key).expect("dictionary lookup succeeds"),
                        Some(class)
                    );
                    assert_eq!(
                        dict_get_in_place(_py, second_ptr, key)
                            .expect("dictionary lookup succeeds"),
                        Some(class)
                    );
                    dec_ref_bits(_py, key);
                }
                let refs = cached_classes.map(|(_, class)| ref_count(class));
                dec_ref_bits(_py, first_bits);
                for ((_, class), before) in cached_classes.into_iter().zip(refs) {
                    assert_eq!(ref_count(class), before - 1);
                }
                dec_ref_bits(_py, second_bits);
                for ((_, class), before) in cached_classes.into_iter().zip(refs) {
                    assert_eq!(ref_count(class), before - 2);
                }
            }
        });
    }

    #[test]
    fn types_runtime_state_is_owned_and_clearable() {
        let _test = crate::test_support::RuntimeTestTransaction::new();
        let fixture_execution = crate::concurrency::RuntimeExecutionGuard::enter();
        let py = fixture_execution.token();

        init_runtime(py);

        let state = RuntimeState::new();
        for slot in state.types.slots() {
            slot.store(MoltObject::from_int(7).bits(), Ordering::Release);
        }

        crate::with_gil_entry_nopanic!(_py, {
            types_clear_runtime_state(_py, &state);
        });

        for slot in state.types.slots() {
            assert_eq!(slot.load(Ordering::Acquire), 0);
        }
    }

    #[test]
    fn cached_runtime_class_is_not_published_before_configuration_succeeds() {
        let _test = crate::test_support::RuntimeTestTransaction::new();
        let fixture_execution = crate::concurrency::RuntimeExecutionGuard::enter();
        let py = fixture_execution.token();

        init_runtime(py);

        crate::with_gil_entry_nopanic!(_py, {
            let slot = AtomicU64::new(0);
            let class_bits = init_cached_runtime_class_configured(
                _py,
                &slot,
                "FailureAtomicClass",
                crate::builtins::types::RuntimeClassLayout {
                    semantics: ClassSemanticPolicy::heap(true, true),
                    native_module: None,
                    layout_size: 0,
                    native_state: None,
                    native_slots: None,
                },
                |_class, _dict| false,
            );
            assert_eq!(class_bits, 0);
            assert_eq!(slot.load(Ordering::Acquire), 0);
            assert!(exception_pending(_py));
            clear_exception(_py);
        });
    }

    #[test]
    fn vararg_marker_reuses_typed_signature_and_preserves_lazy_dictionary() {
        let _test = crate::test_support::RuntimeTestTransaction::new();
        let fixture_execution = crate::concurrency::RuntimeExecutionGuard::enter();
        let py = fixture_execution.token();

        init_runtime(py);

        crate::with_gil_entry_nopanic!(_py, {
            unsafe {
                let func_bits = alloc_bootstrap_runtime_function(
                    _py,
                    fn_ref!(molt_types_prepare_class),
                    2,
                    Some((NO_RUNTIME_ARGUMENT_NAMES, true, true)),
                );
                assert_ne!(func_bits, 0);
                let func_ptr = maybe_ptr_from_bits(func_bits).expect("prepare_class function");

                let field = crate::object::function_metadata::FunctionMetadataField::ArgumentNames;
                let arg_names_bits = field.load(func_ptr).expect("empty arg-name metadata");
                assert_eq!(
                    function_dict_bits(func_ptr),
                    0,
                    "metadata cannot materialize __dict__"
                );

                assert!(crate::builtins::methods::configure_builtin_signature(
                    _py,
                    func_bits,
                    &[],
                    true,
                    true,
                ));
                assert_eq!(function_dict_bits(func_ptr), 0);
                assert_eq!(field.load(func_ptr), Some(arg_names_bits));
                let arg_names_ptr = maybe_ptr_from_bits(arg_names_bits).expect("arg names tuple");
                assert_eq!(object_type_id(arg_names_ptr), TYPE_ID_TUPLE);
                assert_eq!(
                    locked_len(arg_names_ptr),
                    0,
                    "non-self vararg helpers still need an explicit empty arg-name tuple"
                );
                dec_ref_bits(_py, func_bits);
            }
        });
    }

    #[test]
    fn types_coroutine_clones_generator_code_without_mutating_shared_authority() {
        let _test = crate::test_support::RuntimeTestTransaction::new();
        let fixture_execution = crate::concurrency::RuntimeExecutionGuard::enter();
        let py = fixture_execution.token();

        init_runtime(py);

        crate::with_gil_entry_nopanic!(_py, {
            unsafe {
                use crate::object::layout::{
                    CO_GENERATOR, CO_ITERABLE_COROUTINE, CodeExecutionKind, code_arg_names_bits,
                    code_argcount, code_callable_arity, code_callable_fn_ptr,
                    code_callable_identity, code_callable_trampoline_ptr, code_execution_kind,
                    code_filename_bits, code_firstlineno, code_flags, code_frame_slot_id,
                    code_kwonly_names_bits, code_kwonlyargcount, code_linetable_bits,
                    code_name_bits, code_names_bits, code_posonlyargcount, code_publish_policy,
                    code_set_frame_slot_id, code_set_signature_bits, code_signature_posonly_bits,
                    code_vararg_bits, code_varkw_bits, code_varnames_bits, function_code_bits,
                    function_set_code_bits, function_set_trampoline_ptr,
                };

                let filename = alloc_string(_py, b"coroutine_clone.py");
                let name = alloc_string(_py, b"shared_generator");
                let arg_name = alloc_string(_py, b"arg");
                let vararg = alloc_string(_py, b"args");
                let varkw = alloc_string(_py, b"kwargs");
                let empty = alloc_tuple(_py, &[]);
                assert!(
                    !filename.is_null()
                        && !name.is_null()
                        && !arg_name.is_null()
                        && !vararg.is_null()
                        && !varkw.is_null()
                        && !empty.is_null()
                );
                let filename_bits = MoltObject::from_ptr(filename).bits();
                let name_bits = MoltObject::from_ptr(name).bits();
                let arg_name_bits = MoltObject::from_ptr(arg_name).bits();
                let vararg_bits = MoltObject::from_ptr(vararg).bits();
                let varkw_bits = MoltObject::from_ptr(varkw).bits();
                let empty_bits = MoltObject::from_ptr(empty).bits();
                let arg_names = alloc_tuple(_py, &[arg_name_bits]);
                assert!(!arg_names.is_null());
                let arg_names_bits = MoltObject::from_ptr(arg_names).bits();
                let posonly_bits = MoltObject::from_int(1).bits();

                let original = crate::alloc_code_obj(
                    _py,
                    crate::object::layout::CodeScopeKind::Function,
                    filename_bits,
                    name_bits,
                    37,
                    MoltObject::none().bits(),
                    arg_names_bits,
                    empty_bits,
                    1,
                    1,
                    0,
                );
                assert!(!original.is_null());
                let original_bits = MoltObject::from_ptr(original).bits();
                let first = crate::object::builders::alloc_test_function_obj(_py, 0x101, 1);
                let sibling = crate::object::builders::alloc_test_function_obj(_py, 0x303, 9);
                assert!(!first.is_null() && !sibling.is_null());
                let first_bits = MoltObject::from_ptr(first).bits();
                let sibling_bits = MoltObject::from_ptr(sibling).bits();

                function_set_trampoline_ptr(_py, first, 0x202);
                code_set_signature_bits(
                    _py,
                    original,
                    arg_names_bits,
                    posonly_bits,
                    empty_bits,
                    vararg_bits,
                    varkw_bits,
                )
                .expect("valid compiled signature");
                assert!(function_set_code_bits(_py, first, original_bits));
                code_set_frame_slot_id(original, 23);
                assert_eq!(
                    code_publish_policy(original, CodeExecutionKind::Generator, 0),
                    Ok(())
                );

                // A different function cannot attach after publication or rewrite the
                // shared code object's callable or signature metadata.
                function_set_trampoline_ptr(_py, sibling, 0x404);
                assert!(!function_set_code_bits(_py, sibling, original_bits));
                assert!(exception_pending(_py));
                crate::clear_exception(_py);
                assert_eq!(function_code_bits(sibling), 0);
                assert!(
                    code_set_signature_bits(
                        _py,
                        original,
                        empty_bits,
                        MoltObject::from_int(0).bits(),
                        arg_names_bits,
                        MoltObject::none().bits(),
                        MoltObject::none().bits(),
                    )
                    .is_err()
                );
                assert!(exception_pending(_py));
                crate::clear_exception(_py);
                assert_eq!(code_callable_fn_ptr(original), 0x101);
                assert_eq!(code_callable_trampoline_ptr(original), 0x202);
                assert_eq!(code_callable_arity(original), 1);
                assert_eq!(
                    code_callable_identity(original).unwrap().call_abi,
                    crate::FunctionCallAbi::Positional
                );
                assert_eq!(code_arg_names_bits(original), arg_names_bits);
                assert_eq!(code_signature_posonly_bits(original), posonly_bits);
                assert_eq!(code_kwonly_names_bits(original), empty_bits);
                assert_eq!(code_vararg_bits(original), vararg_bits);
                assert_eq!(code_varkw_bits(original), varkw_bits);

                let decorated_result = molt_types_coroutine_attached_body(_py, first_bits);
                assert_eq!(decorated_result, first_bits);
                assert!(!exception_pending(_py));
                dec_ref_bits(_py, decorated_result);

                let clone_bits = function_code_bits(first);
                assert_ne!(clone_bits, original_bits);
                assert_eq!(function_code_bits(sibling), 0);
                let clone = obj_from_bits(clone_bits)
                    .as_ptr()
                    .expect("cloned code object");
                assert_eq!(code_execution_kind(original), CodeExecutionKind::Generator);
                assert_eq!(code_execution_kind(clone), CodeExecutionKind::Generator);
                assert_eq!(
                    code_flags(original) & (CO_GENERATOR | CO_ITERABLE_COROUTINE),
                    CO_GENERATOR
                );
                assert_eq!(
                    code_flags(clone) & (CO_GENERATOR | CO_ITERABLE_COROUTINE),
                    CO_GENERATOR | CO_ITERABLE_COROUTINE
                );

                assert_eq!(code_filename_bits(clone), code_filename_bits(original));
                assert_eq!(code_name_bits(clone), code_name_bits(original));
                assert_eq!(code_firstlineno(clone), code_firstlineno(original));
                assert_eq!(code_linetable_bits(clone), code_linetable_bits(original));
                assert_eq!(code_varnames_bits(clone), code_varnames_bits(original));
                assert_eq!(code_names_bits(clone), code_names_bits(original));
                assert_eq!(code_argcount(clone), code_argcount(original));
                assert_eq!(code_posonlyargcount(clone), code_posonlyargcount(original));
                assert_eq!(code_kwonlyargcount(clone), code_kwonlyargcount(original));
                assert_eq!(code_callable_fn_ptr(clone), code_callable_fn_ptr(original));
                assert_eq!(
                    code_callable_trampoline_ptr(clone),
                    code_callable_trampoline_ptr(original)
                );
                assert_eq!(code_callable_arity(clone), code_callable_arity(original));
                assert_eq!(
                    code_callable_identity(clone),
                    code_callable_identity(original)
                );
                assert_eq!(code_frame_slot_id(clone), code_frame_slot_id(original));
                assert_eq!(code_arg_names_bits(clone), code_arg_names_bits(original));
                assert_eq!(
                    code_signature_posonly_bits(clone),
                    code_signature_posonly_bits(original)
                );
                assert_eq!(
                    code_kwonly_names_bits(clone),
                    code_kwonly_names_bits(original)
                );
                assert_eq!(code_vararg_bits(clone), code_vararg_bits(original));
                assert_eq!(code_varkw_bits(clone), code_varkw_bits(original));

                let repeated_result = molt_types_coroutine_attached_body(_py, first_bits);
                assert_eq!(repeated_result, first_bits);
                assert_eq!(function_code_bits(first), clone_bits);
                assert!(!exception_pending(_py));
                dec_ref_bits(_py, repeated_result);

                dec_ref_bits(_py, first_bits);
                dec_ref_bits(_py, sibling_bits);
                dec_ref_bits(_py, original_bits);
                dec_ref_bits(_py, arg_names_bits);
                dec_ref_bits(_py, empty_bits);
                dec_ref_bits(_py, varkw_bits);
                dec_ref_bits(_py, vararg_bits);
                dec_ref_bits(_py, arg_name_bits);
                dec_ref_bits(_py, name_bits);
                dec_ref_bits(_py, filename_bits);
            }
        });
    }

    #[test]
    fn types_coroutine_is_identity_for_coroutines_and_rejects_noncallables() {
        let _test = crate::test_support::RuntimeTestTransaction::new();
        let fixture_execution = crate::concurrency::RuntimeExecutionGuard::enter();
        let py = fixture_execution.token();

        init_runtime(py);

        crate::with_gil_entry_nopanic!(_py, {
            unsafe {
                use crate::object::layout::{
                    CodeExecutionKind, code_publish_policy, function_set_code_bits,
                };

                let name = alloc_string(_py, b"native_coroutine");
                let empty = alloc_tuple(_py, &[]);
                assert!(!name.is_null() && !empty.is_null());
                let name_bits = MoltObject::from_ptr(name).bits();
                let empty_bits = MoltObject::from_ptr(empty).bits();
                let code = crate::alloc_code_obj(
                    _py,
                    crate::object::layout::CodeScopeKind::Function,
                    name_bits,
                    name_bits,
                    1,
                    MoltObject::none().bits(),
                    empty_bits,
                    empty_bits,
                    0,
                    0,
                    0,
                );
                let function = crate::object::builders::alloc_test_function_obj(_py, 0x505, 0);
                assert!(!code.is_null() && !function.is_null());
                let code_bits = MoltObject::from_ptr(code).bits();
                let function_bits = MoltObject::from_ptr(function).bits();
                assert!(function_set_code_bits(_py, function, code_bits));
                assert_eq!(
                    code_publish_policy(code, CodeExecutionKind::Coroutine, 0),
                    Ok(())
                );

                let result = molt_types_coroutine_attached_body(_py, function_bits);
                assert_eq!(result, function_bits);
                assert!(!exception_pending(_py));
                dec_ref_bits(_py, result);

                let rejected =
                    molt_types_coroutine_attached_body(_py, MoltObject::from_int(7).bits());
                assert!(obj_from_bits(rejected).is_none());
                assert!(exception_pending(_py));
                clear_exception(_py);

                dec_ref_bits(_py, function_bits);
                dec_ref_bits(_py, code_bits);
                dec_ref_bits(_py, empty_bits);
                dec_ref_bits(_py, name_bits);
            }
        });
    }

    #[test]
    fn method_comparison_hash_and_dictionary_keys_share_the_declared_protocol() {
        let _test = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            let function = MoltObject::from_ptr(crate::object::builders::alloc_test_function_obj(
                py, 0x505, 1,
            ))
            .bits();
            // Equal, unhashable receivers must remain distinct identities.
            let receiver = MoltObject::from_ptr(alloc_list(py, &[])).bits();
            let other_receiver = MoltObject::from_ptr(alloc_list(py, &[])).bits();
            let make =
                |value| molt_types_method_new_attached_body(py, method_class(py), function, value);
            let first = make(receiver);
            let same = make(receiver);
            let different = make(other_receiver);
            assert!(!exception_pending(py));
            assert_ne!(first, same);
            assert_eq!(
                molt_eq_attached_body(py, first, same),
                MoltObject::from_bool(true).bits()
            );
            assert_eq!(
                molt_eq_attached_body(py, first, different),
                MoltObject::from_bool(false).bits()
            );
            assert_eq!(
                crate::molt_ne_attached_body(py, first, different),
                MoltObject::from_bool(true).bits()
            );

            // CPython classobject.c uses object identity hash for the receiver,
            // then XORs the function's Python hash and normalizes the sentinel.
            let identity = crate::molt_object_hash_attached_body(py, receiver);
            let function_hash = molt_hash_builtin_attached_body(py, function);
            let expected = to_i64(obj_from_bits(identity)).unwrap()
                ^ to_i64(obj_from_bits(function_hash)).unwrap();
            let expected = if expected == -1 { -2 } else { expected };
            let hashed = molt_hash_builtin_attached_body(py, first);
            assert!(!exception_pending(py), "receiver __hash__ must not run");
            assert_eq!(to_i64(obj_from_bits(hashed)), Some(expected));

            let dict = alloc_dict_with_pairs(py, &[first, function]);
            assert!(!dict.is_null());
            assert_eq!(
                unsafe { dict_get_in_place(py, dict, same).expect("dictionary lookup succeeds") },
                Some(function)
            );
            assert_eq!(
                unsafe {
                    dict_get_in_place(py, dict, different).expect("dictionary lookup succeeds")
                },
                None
            );
            assert!(!exception_pending(py));

            let class = obj_from_bits(method_class(py)).as_ptr().unwrap();
            let class_dict = obj_from_bits(unsafe { class_dict_bits(class) })
                .as_ptr()
                .unwrap();
            for name in [b"__eq__".as_slice(), b"__ne__".as_slice()] {
                let key = dynamic_attr_name_bits(py, name).unwrap();
                let descriptor = unsafe {
                    dict_get_in_place(py, class_dict, key).expect("dictionary lookup succeeds")
                }
                .unwrap();
                let declined = unsafe { call_callable2(py, descriptor, first, receiver) };
                assert!(crate::is_not_implemented_bits(py, declined));
                dec_ref_bits(py, declined);
                let invalid = unsafe { call_callable2(py, descriptor, receiver, first) };
                dec_ref_bits(py, invalid);
                assert!(exception_pending(py));
                clear_exception(py);
                dec_ref_bits(py, key);
            }
            for bits in [
                MoltObject::from_ptr(dict).bits(),
                hashed,
                function_hash,
                identity,
                different,
                same,
                first,
                other_receiver,
                receiver,
                function,
            ] {
                dec_ref_bits(py, bits);
            }
        });
    }

    extern "C" fn method_operand_failure(__context: u64, _self: u64, _other: u64) -> u64 {
        assert_eq!(
            __context,
            crate::state::molt_attached_context(),
            "Python callback context identity"
        );
        let __py = unsafe { crate::PyToken::from_attached_context(__context) };

        {
            let py = __py;
            raise_exception(
                py,
                BuiltinExc::ValueError,
                "method function equality witness",
            )
        }
    }

    #[test]
    fn method_function_equality_and_hash_errors_use_python_protocols() {
        let _test = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            // The C constructor permits noncallable function operands. Equal
            // lists distinguish Python function equality from pointer equality,
            // and their disabled hash must propagate through the method.
            let value = MoltObject::from_int(9).bits();
            let left = MoltObject::from_ptr(alloc_list(py, &[value])).bits();
            let right = MoltObject::from_ptr(alloc_list(py, &[value])).bits();
            let receiver = MoltObject::from_ptr(alloc_list(py, &[])).bits();
            let first = crate::builtins::functions::explicit_bound_method_new(py, left, receiver);
            let second = crate::builtins::functions::explicit_bound_method_new(py, right, receiver);
            assert!(!exception_pending(py));
            assert_eq!(
                molt_eq_attached_body(py, first, second),
                MoltObject::from_bool(true).bits()
            );
            assert_eq!(
                crate::molt_ne_attached_body(py, first, second),
                MoltObject::from_bool(false).bits()
            );
            let hashed = molt_hash_builtin_attached_body(py, first);
            dec_ref_bits(py, hashed);
            assert!(exception_pending(py));
            let error = crate::molt_exception_last_attached_body(py);
            assert!(crate::builtins::exceptions::exception_matches_kind(
                py,
                error,
                crate::BuiltinExc::TypeError
            ));
            clear_exception(py);
            dec_ref_bits(py, error);
            for bits in [second, first, receiver, right, left] {
                dec_ref_bits(py, bits);
            }

            let name = dynamic_attr_name_bits(py, b"MethodFunctionOperand").unwrap();
            let class = crate::molt_class_new_attached_body(py, name);
            dec_ref_bits(py, name);
            let name = dynamic_attr_name_bits(py, b"__eq__").unwrap();
            let function =
                MoltObject::from_ptr(crate::builtins::functions::alloc_runtime_function_obj(
                    py,
                    test_fn_ref!(method_operand_failure),
                    2,
                ))
                .bits();
            let assigned = molt_set_attr_name_attached_body(py, class, name, function);
            dec_ref_bits(py, assigned);
            dec_ref_bits(py, function);
            dec_ref_bits(py, name);
            let class_ptr = obj_from_bits(class).as_ptr().unwrap();
            unsafe { crate::object::class_finish_definition(py, class_ptr) }.unwrap();
            let left = unsafe { alloc_instance_for_class(py, class_ptr) };
            let right = unsafe { alloc_instance_for_class(py, class_ptr) };
            assert!(!exception_pending(py));
            let first = crate::builtins::functions::explicit_bound_method_new(
                py,
                left,
                MoltObject::from_int(1).bits(),
            );
            let second = crate::builtins::functions::explicit_bound_method_new(
                py,
                right,
                MoltObject::from_int(2).bits(),
            );
            let result = molt_eq_attached_body(py, first, second);
            dec_ref_bits(py, result);
            assert!(
                exception_pending(py),
                "different receivers must not bypass function equality"
            );
            let error = crate::molt_exception_last_attached_body(py);
            assert!(crate::builtins::exceptions::exception_matches_kind(
                py,
                error,
                crate::BuiltinExc::ValueError
            ));
            clear_exception(py);
            dec_ref_bits(py, error);
            for bits in [second, first, right, left, class] {
                dec_ref_bits(py, bits);
            }
        });
    }

    #[test]
    fn cell_class_publishes_comparison_hash_and_contents_protocol() {
        let _test = crate::test_support::RuntimeTestTransaction::new();
        let fixture_execution = crate::concurrency::RuntimeExecutionGuard::enter();
        let py = fixture_execution.token();

        init_runtime(py);
        crate::with_gil_entry_nopanic!(py, {
            let class_bits = cell_class(py);
            assert_ne!(class_bits, 0);
            assert!(!exception_pending(py));
            let class = obj_from_bits(class_bits).as_ptr().unwrap();
            let dict_bits = unsafe { class_dict_bits(class) };
            let dict = obj_from_bits(dict_bits).as_ptr().unwrap();

            for name in ["__eq__", "__ne__", "__lt__", "__le__", "__gt__", "__ge__"] {
                let key = dynamic_attr_name_bits(py, name.as_bytes()).unwrap();
                let method = unsafe {
                    dict_get_in_place(py, dict, key).expect("dictionary lookup succeeds")
                }
                .unwrap();
                assert!(crate::builtins::callable::is_callable_impl(py, method));
                dec_ref_bits(py, key);
            }

            let hash_key = dynamic_attr_name_bits(py, b"__hash__").unwrap();
            assert!(
                obj_from_bits(
                    unsafe {
                        dict_get_in_place(py, dict, hash_key).expect("dictionary lookup succeeds")
                    }
                    .unwrap()
                )
                .is_none()
            );
            dec_ref_bits(py, hash_key);

            let contents_key = dynamic_attr_name_bits(py, b"cell_contents").unwrap();
            let descriptor = unsafe {
                dict_get_in_place(py, dict, contents_key).expect("dictionary lookup succeeds")
            }
            .unwrap();
            let descriptor_ptr = obj_from_bits(descriptor).as_ptr().unwrap();
            assert_eq!(
                unsafe { crate::object::layout::native_descriptor_flavor(descriptor_ptr) },
                Some(NativeDescriptorFlavor::GetSet),
            );
            assert_eq!(
                unsafe { crate::object::layout::native_descriptor_owner_bits(descriptor_ptr) },
                class_bits,
            );
            dec_ref_bits(py, contents_key);
        });
    }
}
