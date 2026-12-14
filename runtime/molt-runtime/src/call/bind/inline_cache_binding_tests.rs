use super::*;
use crate::TYPE_ID_OBJECT;
use crate::call::bind::test_support::*;

#[test]
fn denied_ffi_bridge_releases_its_transferred_argument_builder() {
    crate::test_support::RuntimeTestTransaction::with_explicit_capabilities("", |py| {
        let builder = crate::call::bind::arguments::molt_callargs_new_attached_body(py, 0, 0);
        let pointer = obj_from_bits(builder).as_ptr().expect("argument builder");
        inc_ref_bits(py, builder);
        let refs = || unsafe { (*crate::header_from_obj_ptr(pointer)).ref_count_snapshot() };
        let before = refs();
        let none = MoltObject::none().bits();
        let result = molt_invoke_ffi_ic_attached_body(
            py,
            none,
            none,
            builder,
            MoltObject::from_int(1).bits(),
        );
        assert!(obj_from_bits(result).is_none());
        let error = crate::exception_last_bits_noinc(py).expect("pending capability error");
        assert!(crate::builtins::exceptions::exception_matches_kind(
            py,
            error,
            BuiltinExc::PermissionError
        ));
        assert_eq!(
            refs() + 1,
            before,
            "the denied call consumes its builder reference"
        );
        crate::molt_exception_clear_attached_body(py);
        dec_ref_bits(py, builder);
    });
}

static IC_INIT_ARGUMENTS: std::sync::Mutex<Vec<(u64, u64, Vec<u64>)>> =
    std::sync::Mutex::new(Vec::new());

fn observe_ic_init(context: u64, closure: u64, instance: u64, args: &[u64]) -> i64 {
    assert_eq!(context, crate::state::molt_attached_context());
    let py = unsafe { crate::PyToken::from_attached_context(context) };
    assert_eq!(py.attached_context(), context);
    let pointer = obj_from_bits(instance).as_ptr().expect("constructor self");
    assert_eq!(unsafe { object_type_id(pointer) }, TYPE_ID_OBJECT);
    IC_INIT_ARGUMENTS
        .lock()
        .unwrap()
        .push((closure, instance, args.to_vec()));
    MoltObject::none().bits() as i64
}

macro_rules! ic_init_fixture {
    ($name:ident, $($argument:ident),*) => {
        extern "C" fn $name(context: u64, instance: u64, $($argument: u64),*) -> i64 {
            observe_ic_init(context, 0, instance, &[$($argument),*])
        }
    };
    ($name:ident, closure; $($argument:ident),*) => {
        extern "C" fn $name(context: u64, closure: u64, instance: u64, $($argument: u64),*) -> i64 {
            observe_ic_init(context, closure, instance, &[$($argument),*])
        }
    };
}
ic_init_fixture!(ic_init0,);
ic_init_fixture!(ic_init1, a);
ic_init_fixture!(ic_init2, a, b);
ic_init_fixture!(ic_init3, a, b, c);
ic_init_fixture!(ic_init4, a, b, c, d);
ic_init_fixture!(ic_init5, a, b, c, d, e);
ic_init_fixture!(ic_closure_init0, closure;);
ic_init_fixture!(ic_closure_init1, closure; a);
ic_init_fixture!(ic_closure_init2, closure; a, b);
ic_init_fixture!(ic_closure_init3, closure; a, b, c);
ic_init_fixture!(ic_closure_init4, closure; a, b, c, d);
ic_init_fixture!(ic_closure_init5, closure; a, b, c, d, e);

#[test]
fn type_call_ic_forwards_context_self_closure_and_all_small_argument_widths() {
    let _transaction = crate::test_support::RuntimeTestTransaction::new();
    crate::with_gil_entry_nopanic!(py, {
        clear_call_bind_ic_cache(py);
        for (closure, callbacks) in [
            (
                0,
                [
                    ic_init0 as *const (),
                    ic_init1 as *const (),
                    ic_init2 as *const (),
                    ic_init3 as *const (),
                    ic_init4 as *const (),
                    ic_init5 as *const (),
                ],
            ),
            (
                MoltObject::from_int(97).bits(),
                [
                    ic_closure_init0 as *const (),
                    ic_closure_init1 as *const (),
                    ic_closure_init2 as *const (),
                    ic_closure_init3 as *const (),
                    ic_closure_init4 as *const (),
                    ic_closure_init5 as *const (),
                ],
            ),
        ] {
            for (width, callback) in callbacks.into_iter().enumerate() {
                let target = crate::test_callable_ref(callback);
                let function = crate::builtins::functions::alloc_runtime_function_obj(
                    py,
                    target,
                    width as u64 + 1,
                );
                assert!(!function.is_null());
                let function_bits = MoltObject::from_ptr(function).bits();
                if closure != 0 {
                    unsafe {
                        crate::object::layout::function_set_closure_bits(
                            py,
                            function,
                            closure,
                            crate::object::layout::FunctionCallAbi::OpaqueContextFirst,
                        );
                    }
                }
                let name = MoltObject::from_ptr(crate::alloc_string(py, b"ContextIcCtor")).bits();
                let init_name = crate::dynamic_attr_name_bits(py, b"__init__").unwrap();
                let attrs = [init_name, function_bits];
                let bases = [crate::builtin_classes(py).object];
                let class = unsafe {
                    crate::object::ops::molt_guarded_class_def_attached_body(
                        py,
                        name,
                        crate::provenance::abi::expose_address(bases.as_ptr()),
                        1,
                        crate::provenance::abi::expose_address(attrs.as_ptr()),
                        1,
                        std::mem::size_of::<u64>() as i64,
                        0,
                        1,
                    )
                };
                assert!(!crate::exception_pending(py));
                let class_ptr = obj_from_bits(class).as_ptr().unwrap();
                let layout =
                    unsafe { crate::call::class_init::class_layout_size_cached(py, class_ptr) }
                        .unwrap();
                let entry = CallBindIcEntry {
                    fn_ptr: unsafe { crate::object::layout::function_fn_ptr(function) },
                    target_bits: function_bits,
                    class_bits: class,
                    class_version: unsafe { crate::class_layout_version_bits(class_ptr) },
                    type_version: crate::global_type_version(),
                    function_version: unsafe {
                        crate::object::layout::function_mutation_version(function)
                    },
                    cached_alloc_size: layout
                        .checked_add(std::mem::size_of::<crate::object::MoltHeader>())
                        .unwrap(),
                    arity: width as u8,
                    kind: CALL_BIND_IC_KIND_TYPE_CALL,
                };
                let values = [17, 29, 41, 51, 63].map(|value| MoltObject::from_int(value).bits());
                IC_INIT_ARGUMENTS.lock().unwrap().clear();
                for _ in 0..2 {
                    let mut arguments = crate::call::bind::arguments::CallArguments::retained(
                        py,
                        None,
                        &values[..width],
                        &[],
                        &[],
                    )
                    .unwrap();
                    let instance =
                        unsafe { try_call_bind_ic_fast(py, entry, class, &mut arguments) }
                            .expect("cached constructor applies");
                    assert!(!crate::exception_pending(py));
                    let observation = IC_INIT_ARGUMENTS
                        .lock()
                        .unwrap()
                        .pop()
                        .expect("initializer called");
                    assert_eq!(observation, (closure, instance, values[..width].to_vec()));
                    let pointer = obj_from_bits(instance).as_ptr().unwrap();
                    assert_eq!(
                        unsafe { (*crate::header_from_obj_ptr(pointer)).ref_count_snapshot() },
                        1
                    );
                    dec_ref_bits(py, instance);
                }
                if width == 5 {
                    // Each execution of the same class statement may produce
                    // a different class object. The existing cache entry
                    // must decline that object until live admission succeeds.
                    const SLOT: u64 = 19;
                    let definition =
                        crate::object::layout::ClassDefinition::from_program_slot(SLOT).unwrap();
                    assert!(unsafe {
                        crate::object::layout::class_set_definition(class_ptr, definition)
                    });
                    let references =
                        || unsafe { (*crate::header_from_obj_ptr(function)).ref_count_snapshot() };
                    let before = references();
                    for _ in 0..2 {
                        inc_ref_bits(py, class);
                        let instance = unsafe {
                            super::super::call_owned_class_candidate(
                                py,
                                class,
                                &values,
                                SLOT,
                                entry.fn_ptr,
                            )
                        };
                        assert!(!crate::exception_pending(py));
                        assert_eq!(
                            IC_INIT_ARGUMENTS
                                .lock()
                                .unwrap()
                                .pop()
                                .expect("initializer called"),
                            (closure, instance, values.to_vec())
                        );
                        let selected = ic_tls_lookup(CallBindSite::ClassStatement(SLOT)).unwrap();
                        assert_eq!(selected.class_bits, class);
                        assert_eq!(selected.target_bits, 0);
                        assert_eq!(
                            references(),
                            before,
                            "the typed site does not retain the initializer"
                        );
                        dec_ref_bits(py, instance);
                    }
                }
                for bits in [class, function_bits, init_name, name] {
                    dec_ref_bits(py, bits);
                }
            }
        }
        clear_call_bind_ic_cache(py);
    });
}

#[test]
fn cached_method_name_must_match_even_at_the_same_site() {
    let _test = crate::test_support::RuntimeTestTransaction::new();
    crate::with_gil_entry_nopanic!(_py, {
        let alpha_ptr = crate::call::bind::alloc_string(_py, b"alpha");
        assert!(!alpha_ptr.is_null());
        let alpha_bits = MoltObject::from_ptr(alpha_ptr).bits();
        assert!(crate::object::ops_format::string_obj_matches_bytes(
            obj_from_bits(alpha_bits),
            b"alpha"
        ));
        assert!(
            !crate::object::ops_format::string_obj_matches_bytes(
                obj_from_bits(alpha_bits),
                b"beta"
            ),
            "a same-site lookup for another name must miss instead of reusing the target"
        );
        dec_ref_bits(_py, alpha_bits);
    });
}

#[test]
fn type_call_ic_returns_single_owned_constructor_result_after_borrowed_init() {
    let _test = crate::test_support::RuntimeTestTransaction::new();
    crate::with_gil_entry_nopanic!(_py, {
        clear_call_bind_ic_cache(_py);
        // Emulated compiled code: its entry address is its identity and target.
        let init_ptr = crate::object::builders::alloc_test_compiled_function_obj(
            _py,
            crate::provenance::abi::expose_function_address(
                compiled_init_borrows_self_for_type_call_ic as *const (),
            ),
            1,
        );
        assert!(!init_ptr.is_null());
        let init_bits = MoltObject::from_ptr(init_ptr).bits();
        let builtins = crate::builtins::classes::builtin_classes(_py);
        let name_ptr = crate::call::bind::alloc_string(_py, b"IcCtor");
        let init_name_ptr = crate::call::bind::alloc_string(_py, b"__init__");
        assert!(!name_ptr.is_null());
        assert!(!init_name_ptr.is_null());
        let name_bits = MoltObject::from_ptr(name_ptr).bits();
        let init_name_bits = MoltObject::from_ptr(init_name_ptr).bits();
        let attrs = [init_name_bits, init_bits];
        let bases = [builtins.object];
        let class_bits = unsafe {
            crate::object::ops::molt_guarded_class_def_attached_body(
                _py,
                name_bits,
                crate::provenance::abi::expose_address(bases.as_ptr()),
                bases.len() as u64,
                crate::provenance::abi::expose_address(attrs.as_ptr()),
                1,
                std::mem::size_of::<u64>() as i64,
                0,
                1, // Install the supplied bases before inherited-hook dispatch.
            )
        };
        assert!(!obj_from_bits(class_bits).is_none());
        let class_ptr = obj_from_bits(class_bits).as_ptr().expect("class ptr");
        let layout_size = unsafe {
            crate::call::class_init::class_layout_size_cached(_py, class_ptr)
                .expect("class layout must be representable")
        };
        let churn_name = crate::call::bind::alloc_string(_py, b"unrelated_attr");
        let churn_bits = MoltObject::from_ptr(churn_name).bits();
        assert_eq!(
            crate::molt_set_attr_name_attached_body(
                _py,
                class_bits,
                churn_bits,
                MoltObject::from_int(1).bits()
            ),
            MoltObject::none().bits()
        );
        assert_eq!(
            unsafe { crate::call::class_init::class_layout_size_cached(_py, class_ptr) },
            Some(layout_size),
            "ordinary class attribute churn must not invalidate immutable payload size"
        );
        dec_ref_bits(_py, churn_bits);

        let layout_name = crate::call::bind::alloc_string(_py, b"__molt_layout_size__");
        let layout_name_bits = MoltObject::from_ptr(layout_name).bits();
        let _ = crate::molt_set_attr_name_attached_body(
            _py,
            class_bits,
            layout_name_bits,
            MoltObject::from_int(1).bits(),
        );
        assert_eq!(
            crate::builtins::exceptions::molt_exception_pending_attached_body(_py),
            1
        );
        let _ = crate::molt_exception_clear_attached_body(_py);
        assert_eq!(
            unsafe { crate::call::class_init::class_layout_size_cached(_py, class_ptr) },
            Some(layout_size)
        );
        dec_ref_bits(_py, layout_name_bits);
        let entry = CallBindIcEntry {
            fn_ptr: crate::provenance::abi::expose_function_address(
                compiled_init_borrows_self_for_type_call_ic as *const (),
            ),
            target_bits: init_bits,
            class_bits,
            class_version: unsafe { crate::class_layout_version_bits(class_ptr) },
            type_version: crate::global_type_version(),
            function_version: 0,
            cached_alloc_size: layout_size
                .checked_add(std::mem::size_of::<crate::object::MoltHeader>())
                .expect("class allocation size must be representable"),
            arity: 0,
            kind: CALL_BIND_IC_KIND_TYPE_CALL,
        };
        let mut arguments =
            crate::call::bind::arguments::CallArguments::retained(_py, None, &[], &[], &[])
                .expect("an empty argument vector");
        let result_bits = unsafe {
            try_call_bind_ic_fast(_py, entry, class_bits, &mut arguments)
                .expect("type-call IC entry should apply")
        };
        let result_ptr = obj_from_bits(result_bits).as_ptr().expect("live instance");
        assert_eq!(unsafe { object_type_id(result_ptr) }, TYPE_ID_OBJECT);
        let ref_count =
            unsafe { (*crate::object::header_from_obj_ptr(result_ptr)).ref_count_snapshot() };
        assert_eq!(
            ref_count, 1,
            "type-call IC must return exactly the constructor result owner; borrowed __init__ self must not leave a hidden retain"
        );
        dec_ref_bits(_py, result_bits);
        // The same physical allocation shortcut must miss after abstractness
        // changes; the slow/default and explicit object allocators then agree.
        let abstract_name = crate::dynamic_attr_name_bits(_py, b"__abstractmethods__").unwrap();
        let methods =
            MoltObject::from_ptr(crate::alloc_tuple(_py, &[init_name_bits, name_bits])).bits();
        crate::molt_set_attr_name_attached_body(_py, class_bits, abstract_name, methods);
        assert!(!crate::exception_pending(_py));
        assert!(unsafe { try_call_bind_ic_fast(_py, entry, class_bits, &mut arguments) }.is_none());
        for direct in [false, true] {
            let rejected = if direct {
                crate::molt_object_new_bound_attached_body(_py, class_bits)
            } else {
                unsafe { crate::call::class_init::call_class_init_with_args(_py, class_ptr, &[]) }
            };
            assert!(obj_from_bits(rejected).is_none());
            let error = crate::exception_last_bits_noinc(_py).unwrap();
            assert_eq!(
                crate::format_exception_message(_py, obj_from_bits(error).as_ptr().unwrap()),
                "Can't instantiate abstract class IcCtor without an implementation for abstract methods 'IcCtor', '__init__'"
            );
            crate::molt_exception_clear_attached_body(_py);
        }
        crate::molt_del_attr_name_attached_body(_py, class_bits, abstract_name);
        let recovered = crate::molt_object_new_bound_attached_body(_py, class_bits);
        assert!(!obj_from_bits(recovered).is_none());
        assert!(!crate::exception_pending(_py));
        for bits in [recovered, methods, abstract_name] {
            dec_ref_bits(_py, bits);
        }
        drop(arguments);
        dec_ref_bits(_py, init_name_bits);
        dec_ref_bits(_py, name_bits);
        dec_ref_bits(_py, class_bits);
        dec_ref_bits(_py, init_bits);
    });
}

#[test]
fn clear_call_bind_ic_cache_clears_thread_local_cache() {
    let _test = crate::test_support::RuntimeTestTransaction::new();
    crate::with_gil_entry_nopanic!(_py, {
        let entry = CallBindIcEntry {
            fn_ptr: 11,
            target_bits: 22,
            class_bits: 0,
            class_version: 33,
            type_version: 0,
            function_version: 0,
            cached_alloc_size: 44,
            arity: 1,
            kind: CALL_BIND_IC_KIND_DIRECT_FUNC,
        };
        ic_tls_insert(_py, CallBindSite::Call(99), entry);
        assert!(ic_tls_lookup(CallBindSite::Call(99)).is_some());
        clear_call_bind_ic_cache(_py);
        assert!(ic_tls_lookup(CallBindSite::Call(99)).is_none());
    });
}

#[test]
fn mro_resolved_call_cache_owns_and_releases_target() {
    let _test = crate::test_support::RuntimeTestTransaction::new();
    crate::with_gil_entry_nopanic!(_py, {
        clear_call_bind_ic_cache(_py);
        let func_ptr = crate::builtins::functions::alloc_runtime_function_obj(
            _py,
            test_fn_ref!(compiled_init_borrows_self_for_type_call_ic),
            1,
        );
        assert!(!func_ptr.is_null());
        let target_bits = MoltObject::from_ptr(func_ptr).bits();
        let before = unsafe { (*crate::header_from_obj_ptr(func_ptr)).ref_count_snapshot() };
        let entry = CallBindIcEntry {
            fn_ptr: crate::provenance::abi::expose_function_address(
                compiled_init_borrows_self_for_type_call_ic as *const (),
            ),
            target_bits,
            class_bits: 0,
            class_version: 0,
            type_version: crate::global_type_version(),
            function_version: 0,
            cached_alloc_size: 0,
            arity: 0,
            kind: CALL_BIND_IC_KIND_HEAP_CALL_SIMPLE_BOUND_FUNC,
        };
        ic_tls_insert(_py, CallBindSite::Call(101), entry);
        let retained = unsafe { (*crate::header_from_obj_ptr(func_ptr)).ref_count_snapshot() };
        assert_eq!(retained, before + 1);
        clear_call_bind_ic_cache(_py);
        let released = unsafe { (*crate::header_from_obj_ptr(func_ptr)).ref_count_snapshot() };
        assert_eq!(released, before);
        dec_ref_bits(_py, target_bits);
    });
}

#[test]
fn public_gil_release_drains_foreign_thread_call_cache_owners() {
    let _guard = crate::test_support::RuntimeTestTransaction::new();
    assert_eq!(crate::c_api::molt_init(), 0);
    let (target_bits, target_address, before) = crate::with_gil_entry_nopanic!(_py, {
        let func_ptr = crate::builtins::functions::alloc_runtime_function_obj(
            _py,
            test_fn_ref!(compiled_init_borrows_self_for_type_call_ic),
            1,
        );
        assert!(!func_ptr.is_null());
        let target_bits = MoltObject::from_ptr(func_ptr).bits();
        let before = unsafe { (*crate::header_from_obj_ptr(func_ptr)).ref_count_snapshot() };
        (target_bits, func_ptr as usize, before)
    });

    let worker = std::thread::spawn(move || {
        assert_eq!(crate::c_api::molt_gil_acquire(), 0);
        let retained = crate::with_gil_entry_nopanic!(_py, {
            ic_tls_insert(
                _py,
                CallBindSite::Call(0x4d4f_4c54),
                CallBindIcEntry {
                    fn_ptr: crate::provenance::abi::expose_function_address(
                        compiled_init_borrows_self_for_type_call_ic as *const (),
                    ),
                    target_bits,
                    class_bits: 0,
                    class_version: 0,
                    type_version: crate::global_type_version(),
                    function_version: 0,
                    cached_alloc_size: 0,
                    arity: 0,
                    kind: CALL_BIND_IC_KIND_HEAP_CALL_SIMPLE_BOUND_FUNC,
                },
            );
            unsafe { (*crate::header_from_obj_ptr(target_address as *mut u8)).ref_count_snapshot() }
        });
        assert_eq!(crate::c_api::molt_gil_release(), 0);
        let released = unsafe {
            (*crate::header_from_obj_ptr(target_address as *mut u8)).ref_count_snapshot()
        };
        (retained, released)
    });
    let (retained, released) = worker.join().expect("foreign thread must exit cleanly");
    assert_eq!(retained, before + 1, "thread-local IC must own its target");
    assert_eq!(
        released, before,
        "outermost public GIL release must drain foreign-thread IC owners before detach"
    );
    crate::with_gil_entry_nopanic!(_py, {
        dec_ref_bits(_py, target_bits);
    });
}

#[cfg(feature = "l7-attestation-probe")]
#[test]
fn direct_call_ic_hot_path_is_allocation_free_with_slow_path_control() {
    let _guard = crate::test_support::RuntimeTestTransaction::new();
    crate::with_gil_entry_nopanic!(_py, {
        let func_ptr = crate::builtins::functions::alloc_runtime_function_obj(
            _py,
            test_fn_ref!(compiled_identity_returns_owned_arg),
            1,
        );
        assert!(!func_ptr.is_null());
        let func_bits = MoltObject::from_ptr(func_ptr).bits();
        let mut args = crate::call::bind::arguments::CallArguments::retained(
            _py,
            None,
            &[MoltObject::from_int(17).bits()],
            &[],
            &[],
        )
        .expect("an argument vector");
        let entry =
            unsafe { call_bind_ic_entry_for_call(_py, func_bits) }.expect("cacheable exact call");
        assert_eq!(entry.kind, CALL_BIND_IC_KIND_DIRECT_FUNC);
        for _ in 0..64 {
            assert_eq!(
                unsafe { try_call_bind_ic_fast(_py, entry, func_bits, &mut args) },
                Some(MoltObject::from_int(17).bits())
            );
        }

        crate::attestation_probe::reset();
        crate::attestation_probe::set_tracking(true);
        for _ in 0..10_000 {
            assert_eq!(
                unsafe { try_call_bind_ic_fast(_py, entry, func_bits, &mut args) },
                Some(MoltObject::from_int(17).bits())
            );
        }
        crate::attestation_probe::set_tracking(false);
        let fast = crate::attestation_probe::snapshot();
        assert_eq!(
            fast.allocations, 0,
            "direct IC hot path allocated: {fast:?}"
        );

        // Bypass the IC and exercise the production CallArgs/binder entry as
        // the observer control. This must register allocation traffic, or a
        // zero fast-path count would not be meaningful evidence.
        crate::attestation_probe::reset();
        crate::attestation_probe::set_tracking(true);
        for _ in 0..64 {
            let builder_bits =
                crate::call::bind::arguments::molt_callargs_new_attached_body(_py, 1, 0);
            assert!(!obj_from_bits(builder_bits).is_none());
            assert_eq!(
                unsafe {
                    crate::call::bind::arguments::molt_callargs_push_pos_attached_body(
                        _py,
                        builder_bits,
                        MoltObject::from_int(17).bits(),
                    )
                },
                MoltObject::none().bits()
            );
            assert_eq!(
                crate::call::bind::molt_call_bind_attached_body(_py, func_bits, builder_bits),
                MoltObject::from_int(17).bits()
            );
        }
        crate::attestation_probe::set_tracking(false);
        let slow = crate::attestation_probe::snapshot();
        assert!(
            slow.allocations > 0,
            "slow-path control observed no allocations: {slow:?}"
        );
        dec_ref_bits(_py, func_bits);
    });
}

#[test]
fn type_epoch_invalidates_every_mro_resolved_call_cache_family() {
    let recorded = crate::global_type_version();
    assert!(type_epoch_matches(recorded));
    assert!(type_resolution_epoch_is_stable(recorded));
    crate::bump_type_version();
    assert!(!type_epoch_matches(recorded));
    assert!(!type_resolution_epoch_is_stable(recorded));
}

mod explicit_getter_fixture {
    pub(super) extern "C" fn explicit_getter(__context: u64, receiver: u64, name: u64) -> u64 {
        assert_eq!(
            __context,
            crate::state::molt_attached_context(),
            "Python callback context identity"
        );
        let __py = unsafe { crate::PyToken::from_attached_context(__context) };

        crate::molt_object_getattribute_attached_body(__py, receiver, name)
    }
}

#[test]
fn native_method_load_preserves_descriptor_identity_and_one_receiver_owner() {
    use explicit_getter_fixture::*;
    let _test = crate::test_support::RuntimeTestTransaction::new();
    crate::with_gil_entry_nopanic!(py, {
        unsafe {
            let name = crate::dynamic_attr_name_bits(py, b"reverse").unwrap();
            let site = crate::call::bind::method_site::TestSite::new(b"reverse");
            let label = crate::dynamic_attr_name_bits(py, b"NoArgsList").unwrap();
            let class = crate::molt_class_new_attached_body(py, label);
            crate::molt_class_set_base_attached_body(py, class, builtin_classes(py).list);
            assert!(!exception_pending(py));
            let receiver = crate::call::bind::call_bind_borrowed(py, class, None, &[], &[], &[]);
            assert!(!exception_pending(py));
            let pointer = obj_from_bits(receiver)
                .as_ptr()
                .expect("list subtype instance");
            let refs = || (*crate::object::header_from_obj_ptr(pointer)).ref_count_snapshot();
            let original_refs = refs();

            // Initial and repeated lookup preserve descriptor identity before
            // and after C readiness publishes native slot-wrapper namespaces.
            // Each pair owns exactly one receiver edge, retired by CALL.
            for ready in [false, true, true] {
                if ready {
                    assert_eq!(
                        molt_cpython_abi::api::typeobj::PyType_Ready(
                            &raw mut molt_cpython_abi::abi_types::PyList_Type,
                        ),
                        0
                    );
                    assert!(!exception_pending(py));
                }
                let loaded = site.load(py, receiver);
                assert!(!exception_pending(py));
                assert_eq!(loaded.self_or_null, receiver);
                assert_eq!(refs(), original_refs + 1);
                let descriptor =
                    crate::molt_get_attr_name_attached_body(py, builtin_classes(py).list, name);
                assert_eq!(loaded.callable, descriptor);
                assert_eq!(
                    object_type_id(obj_from_bits(loaded.callable).as_ptr().unwrap()),
                    TYPE_ID_FUNCTION
                );
                dec_ref_bits(py, descriptor);
                let result = call_loaded_method(
                    py,
                    loaded.callable,
                    loaded.self_or_null,
                    &[MoltObject::from_int(1).bits()],
                );
                dec_ref_bits(py, result);
                let error = crate::exception_last_bits_noinc(py).unwrap();
                assert_eq!(
                    crate::format_exception_message(py, obj_from_bits(error).as_ptr().unwrap()),
                    "list.reverse() takes no arguments (1 given)"
                );
                crate::molt_exception_clear_attached_body(py);
                assert_eq!(refs(), original_refs);
            }

            let bound = crate::molt_get_attr_name_attached_body(py, receiver, name);
            assert_eq!(
                object_type_id(obj_from_bits(bound).as_ptr().unwrap()),
                TYPE_ID_BOUND_METHOD
            );
            assert_eq!(refs(), original_refs + 1);
            let result = crate::call::bind::call_bind_borrowed(
                py,
                bound,
                None,
                &[MoltObject::from_int(1).bits()],
                &[],
                &[],
            );
            dec_ref_bits(py, result);
            let error = crate::exception_last_bits_noinc(py).unwrap();
            assert_eq!(
                crate::format_exception_message(py, obj_from_bits(error).as_ptr().unwrap()),
                "NoArgsList.reverse() takes no arguments (1 given)"
            );
            crate::molt_exception_clear_attached_body(py);
            dec_ref_bits(py, bound);
            assert_eq!(refs(), original_refs);
            // Foreign calls below project their argument into C. Establish
            // that independent view owner explicitly after the pure method-
            // pair checks: one stable hold, no retained direct C reference.
            let bridge = &molt_cpython_abi::bridge::GLOBAL_BRIDGE;
            assert_eq!(bridge.managed_handle_is_uniquely_referenced(receiver), None);
            let view = bridge.handle_to_borrowed_pyobj(receiver);
            assert!(!view.is_null());
            let projected_refs = original_refs + 1;
            assert_eq!(refs(), projected_refs);
            assert_eq!(
                bridge.managed_handle_is_uniquely_referenced(receiver),
                Some(true)
            );
            assert!(!bridge.has_direct_c_refs(receiver));
            assert_eq!(bridge.gc_ref_adjustment(receiver), -1);

            // Installing a compatible builtin wrapper preserves direct
            // selection; an unrelated declaring owner remains an override.
            let getter_name = crate::dynamic_attr_name_bits(py, b"__getattribute__").unwrap();
            assert_eq!(
                molt_cpython_abi::api::typeobj::PyType_Ready(
                    &raw mut molt_cpython_abi::abi_types::PyTuple_Type,
                ),
                0
            );
            for source in [
                builtin_classes(py).object,
                builtin_classes(py).list,
                builtin_classes(py).tuple,
            ] {
                let wrapper = crate::molt_get_attr_name_attached_body(py, source, getter_name);
                assert!(!exception_pending(py));
                crate::molt_set_attr_name_attached_body(py, class, getter_name, wrapper);
                assert!(!exception_pending(py));
                let loaded = site.load(py, receiver);
                let modern = (molt_cpython_abi::hooks::hooks_or_stubs().target_python_version)()
                    .at_least(3, 14);
                if source == builtin_classes(py).tuple && !modern {
                    assert!(exception_pending(py));
                    assert_eq!(loaded.self_or_null, LoadedMethod::NULL);
                    let error = crate::exception_last_bits_noinc(py).unwrap();
                    assert_eq!(
                        crate::format_exception_message(py, obj_from_bits(error).as_ptr().unwrap()),
                        "descriptor '__getattribute__' requires a 'tuple' object but received a 'NoArgsList'"
                    );
                    crate::molt_exception_clear_attached_body(py);
                    // Explicit binding retains descr_check's distinct oracle.
                    assert!(
                        crate::builtins::attr::descriptor_bind(
                            py,
                            wrapper,
                            Some(class),
                            Some(receiver),
                        )
                        .is_err()
                    );
                    let error = crate::exception_last_bits_noinc(py).unwrap();
                    assert_eq!(
                        crate::format_exception_message(py, obj_from_bits(error).as_ptr().unwrap()),
                        "descriptor '__getattribute__' for 'tuple' objects doesn't apply to a 'NoArgsList' object"
                    );
                    crate::molt_exception_clear_attached_body(py);
                    // Two explicit arguments share the same direct-call
                    // receiver boundary, before the wrapper's arity check.
                    assert!(
                        crate::builtins::attr::descriptor_call2(
                            py,
                            wrapper,
                            obj_from_bits(class).as_ptr().unwrap(),
                            Some(receiver),
                            name,
                            MoltObject::none().bits(),
                        )
                        .is_err()
                    );
                    let error = crate::exception_last_bits_noinc(py).unwrap();
                    assert_eq!(
                        crate::format_exception_message(py, obj_from_bits(error).as_ptr().unwrap()),
                        "descriptor '__getattribute__' requires a 'tuple' object but received a 'NoArgsList'"
                    );
                    crate::molt_exception_clear_attached_body(py);
                } else {
                    assert!(!exception_pending(py));
                    assert_eq!(loaded.self_or_null, receiver);
                    assert_eq!(refs(), projected_refs + 1);
                    dec_ref_bits(py, loaded.self_or_null);
                }
                dec_ref_bits(py, loaded.callable);
                dec_ref_bits(py, wrapper);
                assert_eq!(refs(), projected_refs);
                assert_eq!(
                    bridge.managed_handle_is_uniquely_referenced(receiver),
                    Some(true)
                );
                assert!(!bridge.has_direct_c_refs(receiver));
            }
            let custom_ptr = crate::builtins::functions::alloc_runtime_function_obj(
                py,
                test_fn_ref!(explicit_getter),
                2,
            );
            assert!(!custom_ptr.is_null());
            let custom = MoltObject::from_ptr(custom_ptr).bits();
            crate::molt_set_attr_name_attached_body(py, class, getter_name, custom);
            assert!(!exception_pending(py));
            dec_ref_bits(py, custom);
            let through_hook = site.load(py, receiver);
            assert!(!exception_pending(py));
            assert_eq!(through_hook.self_or_null, LoadedMethod::NULL);
            assert_eq!(
                object_type_id(obj_from_bits(through_hook.callable).as_ptr().unwrap()),
                TYPE_ID_BOUND_METHOD
            );
            assert_eq!(refs(), projected_refs + 1);
            dec_ref_bits(py, through_hook.callable);
            assert_eq!(refs(), projected_refs);
            crate::molt_del_attr_name_attached_body(py, class, getter_name);
            assert!(!exception_pending(py));

            // An instance shadow must not acquire a synthetic receiver even
            // with the native default getter fully readied and cached.
            crate::molt_set_attr_name_attached_body(
                py,
                receiver,
                name,
                MoltObject::from_int(73).bits(),
            );
            assert!(!exception_pending(py));
            let shadow = site.load(py, receiver);
            assert!(!exception_pending(py));
            assert_eq!(shadow.callable, MoltObject::from_int(73).bits());
            assert_eq!(shadow.self_or_null, LoadedMethod::NULL);
            assert_eq!(refs(), projected_refs);
            dec_ref_bits(py, shadow.callable);
            assert_eq!(
                bridge.managed_handle_is_uniquely_referenced(receiver),
                Some(true)
            );
            assert!(!bridge.has_direct_c_refs(receiver));
            dec_ref_bits(py, receiver);
            // Releasing the final semantic owner retires the view's stable
            // hold too; an invocation or projection leak leaves an entry.
            assert_eq!(bridge.managed_handle_is_uniquely_referenced(receiver), None);
            site.release(py);
            for value in [class, label, name, getter_name] {
                dec_ref_bits(py, value);
            }
        }
    });
}
