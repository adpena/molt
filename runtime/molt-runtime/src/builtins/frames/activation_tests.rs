//! Activation locals and pre-entry frames project one registered layout.
use super::*;
use crate::BuiltinExc;
use crate::state::runtime_state::PollOwner;
use molt_codegen_abi::FrameState;

const GEN_POLL: u64 = 0x5eed_0001;
const CORO_POLL: u64 = 0x5eed_0002;
const REJECTED_POLL: u64 = 0x5eed_0003;
const CAPTURE_BASE: usize = molt_codegen_abi::GENERATOR_CONTROL_BYTES as usize;

fn string(py: &PyToken<'_>, text: &[u8]) -> u64 {
    // Ownership assertions need mortal names, including identifier-like strings.
    let ptr = crate::object::builders::alloc_string_nointern(py, text);
    assert!(!ptr.is_null());
    MoltObject::from_ptr(ptr).bits()
}

fn tuple(py: &PyToken<'_>, items: &[u64]) -> u64 {
    let ptr = crate::alloc_tuple(py, items);
    assert!(!ptr.is_null());
    MoltObject::from_ptr(ptr).bits()
}

fn dict(py: &PyToken<'_>) -> u64 {
    let ptr = alloc_dict_with_pairs(py, &[]);
    assert!(!ptr.is_null());
    MoltObject::from_ptr(ptr).bits()
}

fn int(value: usize) -> u64 {
    MoltObject::from_int(value as i64).bits()
}

fn cell(py: &PyToken<'_>, value: u64) -> u64 {
    let bits = crate::object::cells::molt_cell_new_attached_body(py, value);
    assert!(crate::object::cells::cell_ptr_from_bits(bits).is_some());
    bits
}

fn refs(bits: u64) -> u32 {
    unsafe {
        (*crate::header_from_obj_ptr(obj_from_bits(bits).as_ptr().unwrap())).ref_count_snapshot()
    }
}

fn lookup(py: &PyToken<'_>, mapping: u64, key: u64) -> Option<u64> {
    unsafe {
        dict_get_in_place(py, obj_from_bits(mapping).as_ptr().unwrap(), key)
            .expect("dictionary lookup succeeds")
    }
}

/// Transfer one owned value into an activation payload slot.
fn store_owned(py: &PyToken<'_>, task: *mut u8, offset: usize, bits: u64) {
    unsafe { crate::object::payload_refs::store_borrowed(py, task, offset, bits) };
    dec_ref_bits(py, bits);
}

fn take_error(py: &PyToken<'_>, name: crate::BuiltinExc) {
    assert!(crate::exception_pending(py));
    let exception = crate::molt_exception_last_pending_attached_body(py);
    assert!(crate::builtins::exceptions::exception_matches_kind(
        py, exception, name
    ));
    crate::clear_exception(py);
    dec_ref_bits(py, exception);
}

fn unregister(py: &PyToken<'_>, poll: u64) {
    let layout = crate::runtime_state(py)
        .stateful_locals
        .lock()
        .unwrap()
        .remove(&PollOwner::Compiled(poll));
    if let Some(layout) = layout {
        crate::state::runtime_state::release_stateful_locals_layout(py, layout);
    }
}

fn register(py: &PyToken<'_>, poll: u64, names: &[u64], fields: [u64; 5]) {
    let names = tuple(py, names);
    let layout = tuple(py, &fields);
    super::activation::molt_stateful_locals_register_attached_body(py, poll, names, layout);
    for bits in fields {
        dec_ref_bits(py, bits);
    }
    dec_ref_bits(py, layout);
    dec_ref_bits(py, names);
}

fn activation_code(
    py: &PyToken<'_>,
    varnames: &[u64],
    cellvars: &[u64],
    freevars: &[u64],
    parameters: u64,
) -> (*mut u8, u64) {
    let filename = string(py, b"<activation-test>");
    let name = string(py, b"activation_test");
    let varnames = tuple(py, varnames);
    let cellvars = tuple(py, cellvars);
    let freevars = tuple(py, freevars);
    let names = tuple(py, &[]);
    let table = MoltObject::from_ptr(crate::alloc_bytes(py, b"\xe8\x00")).bits();
    let code = crate::object::builders::alloc_code_obj(
        py,
        crate::object::layout::CodeScopeKind::Function,
        filename,
        name,
        7,
        table,
        varnames,
        names,
        parameters,
        0,
        0,
    );
    assert!(!code.is_null());
    assert!(unsafe { crate::code_publish_lexical_metadata(py, code, freevars, cellvars) });
    for bits in [filename, name, varnames, cellvars, freevars, names, table] {
        dec_ref_bits(py, bits);
    }
    (code, MoltObject::from_ptr(code).bits())
}

#[test]
fn created_and_suspended_generator_locals_follow_the_registered_layout() {
    let _transaction = crate::test_support::RuntimeTestTransaction::new();
    crate::with_gil_entry_nopanic!(py, {
        let names = [
            string(py, b"x"),
            string(py, b"c"),
            string(py, b"body"),
            string(py, b"boxed"),
            string(py, b"free"),
        ];
        let [x, c, body, boxed, free] = names;
        let (code_ptr, code) = activation_code(py, &[x, c, body, boxed], &[c, boxed], &[free], 2);
        let globals = dict(py);
        let slot = crate::test_support::publish_test_code_slot(py, code, globals);
        let builtins = dict(py);
        // Payload: closure tuple, parameters `x` and cell parameter `c`, body
        // local `body` and body cell `boxed`; free variable `free`.
        let task = crate::task_new_for_pending_invocation(
            py,
            GEN_POLL,
            (CAPTURE_BASE + 5 * 8) as u64,
            molt_codegen_abi::TASK_KIND_GENERATOR,
        );
        let ptr = obj_from_bits(task).as_ptr().expect("generator task");
        assert!(unsafe {
            crate::object::aux_header::object_init_frame_context_unpublished(
                py,
                ptr,
                crate::builtins::frames::OwnedFrameNamespace::retain(py, [globals, builtins, code]),
                0,
            )
        });
        register(
            py,
            GEN_POLL,
            &names,
            [
                int(2),
                tuple(
                    py,
                    &[
                        int(CAPTURE_BASE + 8),
                        int(CAPTURE_BASE + 16),
                        int(CAPTURE_BASE + 24),
                        int(CAPTURE_BASE + 32),
                    ],
                ),
                tuple(
                    py,
                    &[
                        MoltObject::from_int(-1).bits(),
                        int(0),
                        MoltObject::from_int(-1).bits(),
                        int(1),
                    ],
                ),
                int(CAPTURE_BASE),
                MoltObject::none().bits(),
            ],
        );
        assert!(!crate::exception_pending(py));
        // The constructor wrote the closure and bound arguments only; body
        // slots still hold the allocator's None.
        let free_cell = cell(py, int(7));
        store_owned(py, ptr, CAPTURE_BASE, tuple(py, &[free_cell]));
        dec_ref_bits(py, free_cell);
        store_owned(py, ptr, CAPTURE_BASE + 8, int(19));
        store_owned(py, ptr, CAPTURE_BASE + 16, int(5));

        let created = unsafe { activation_locals_bits(py, ptr) }.expect("created locals");
        assert_eq!(lookup(py, created, x), Some(int(19)));
        assert_eq!(lookup(py, created, c), Some(int(5)));
        assert_eq!(lookup(py, created, free), Some(int(7)));
        assert_eq!(lookup(py, created, body), None, "body locals are unbound");
        assert_eq!(lookup(py, created, boxed), None, "body cells are unbound");
        dec_ref_bits(py, created);

        // Throw before first execution: exactly one owned target frame, no
        // compiled-entry handoff, and a traceback payload that outlives it.
        // The frame's bindings are the task's, read through its payload.
        let depth = crate::builtins::frames::records::depth();
        let owners = [refs(globals), refs(builtins)];
        let snapshot_of =
            |bindings: u64| bindings::frame_bindings_snapshot(py, bindings).expect("frame locals");
        let payload = {
            let scope = unsafe { ActivationFrameScope::enter(py, ptr) }.expect("admitted");
            let top = crate::builtins::frames::frame_stack_top_entry().unwrap();
            assert_eq!(crate::builtins::frames::records::depth(), depth + 1);
            assert_eq!(
                [
                    top.code_bits,
                    top.globals_bits,
                    top.builtins_bits,
                    top.activation_bits
                ],
                [code, globals, builtins, task]
            );
            assert_eq!(top.source_line(), unsafe {
                crate::code_firstlineno(code_ptr)
            });
            let live = snapshot_of(bindings::frame_bindings_observe(py, depth).unwrap());
            assert_eq!(lookup(py, live, x), Some(int(19)));
            assert_eq!(lookup(py, live, body), None);
            dec_ref_bits(py, live);
            assert!(matches!(take_invocation_namespace(py, slot), Ok(None)));
            let payload = frame_stack_trace_payload_bits(py).unwrap();
            drop(scope);
            payload
        };
        assert_eq!(crate::builtins::frames::records::depth(), depth);
        let entry =
            unsafe { traceback_payload_frame_entry(obj_from_bits(payload).as_ptr().unwrap()) };
        assert_eq!(entry.code_bits, code);
        let recorded = snapshot_of(entry.bindings.payload_bits);
        assert_eq!(lookup(py, recorded, x), Some(int(19)));
        dec_ref_bits(py, recorded);
        dec_ref_bits(py, payload);
        // The task holds its bindings payload, and so its code, while it lives.
        assert_eq!([refs(globals), refs(builtins)], owners);

        // The compiled prologue boxes cell bindings and initializes body
        // locals; suspended views dereference exactly those cells.
        unsafe {
            crate::async_rt::generators::generator_set_state_for_test(ptr, FrameState::Suspended)
        };
        store_owned(py, ptr, CAPTURE_BASE + 16, cell(py, int(5)));
        store_owned(py, ptr, CAPTURE_BASE + 24, int(11));
        store_owned(
            py,
            ptr,
            CAPTURE_BASE + 32,
            cell(py, crate::missing_bits(py)),
        );
        let published = molt_codegen_abi::FrameLocalsState::INITIALIZED
            .publish_cell(0)
            .unwrap()
            .publish_cell(1)
            .unwrap();
        unsafe { crate::object::aux_header::object_set_frame_locals_state(ptr, published) };
        let started = unsafe { activation_locals_bits(py, ptr) }.expect("suspended locals");
        assert_eq!(lookup(py, started, x), Some(int(19)));
        assert_eq!(
            lookup(py, started, c),
            Some(int(5)),
            "cells are dereferenced"
        );
        assert_eq!(lookup(py, started, body), Some(int(11)));
        assert_eq!(lookup(py, started, boxed), None, "an empty cell is unbound");
        assert_eq!(lookup(py, started, free), Some(int(7)));
        dec_ref_bits(py, started);

        // A started cell slot without a cell violates the layout; it is never
        // reported as the raw slot word.
        store_owned(py, ptr, CAPTURE_BASE + 16, int(5));
        assert!(unsafe { activation_locals_bits(py, ptr) }.is_none());
        take_error(py, crate::BuiltinExc::SystemError);

        unsafe {
            crate::async_rt::generators::generator_set_state_for_test(ptr, FrameState::Completed)
        };
        let closed = unsafe { activation_locals_bits(py, ptr) }.expect("closed locals");
        assert_eq!(
            lookup(py, closed, x),
            None,
            "terminal activations report nothing"
        );
        dec_ref_bits(py, closed);

        unregister(py, GEN_POLL);
        dec_ref_bits(py, task);
        for bits in names.into_iter().chain([code, globals, builtins]) {
            dec_ref_bits(py, bits);
        }
    });
}

#[test]
fn coroutine_locals_use_the_same_layout_without_generator_control() {
    let _transaction = crate::test_support::RuntimeTestTransaction::new();
    crate::with_gil_entry_nopanic!(py, {
        let task = crate::task_new_for_pending_invocation(
            py,
            CORO_POLL,
            16,
            molt_codegen_abi::TASK_KIND_COROUTINE,
        );
        let ptr = obj_from_bits(task).as_ptr().expect("coroutine task");
        let x = string(py, b"x");
        let local = string(py, b"local");
        register(
            py,
            CORO_POLL,
            &[x, local],
            [
                int(1),
                tuple(py, &[int(0), int(8)]),
                tuple(
                    py,
                    &[
                        MoltObject::from_int(-1).bits(),
                        MoltObject::from_int(-1).bits(),
                    ],
                ),
                MoltObject::none().bits(),
                MoltObject::none().bits(),
            ],
        );
        assert!(!crate::exception_pending(py));
        store_owned(py, ptr, 0, int(3));
        let created = unsafe { activation_locals_bits(py, ptr) }.expect("created coroutine");
        assert_eq!(lookup(py, created, x), Some(int(3)));
        assert_eq!(lookup(py, created, local), None);
        dec_ref_bits(py, created);
        // A runtime-native coroutine has no code identity and never fabricates
        // a Python frame, even before first execution.
        let depth = crate::builtins::frames::records::depth();
        drop(unsafe { ActivationFrameScope::enter(py, ptr) }.expect("inert scope"));
        assert_eq!(crate::builtins::frames::records::depth(), depth);
        crate::task_mark_done(py, ptr);
        let done = unsafe { activation_locals_bits(py, ptr) }.expect("done coroutine");
        assert_eq!(lookup(py, done, x), None);
        dec_ref_bits(py, done);
        unregister(py, CORO_POLL);
        for bits in [task, x, local] {
            dec_ref_bits(py, bits);
        }
    });
}

#[test]
fn malformed_locals_layouts_fail_before_publication() {
    let _transaction = crate::test_support::RuntimeTestTransaction::new();
    crate::with_gil_entry_nopanic!(py, {
        let x = string(py, b"x");
        let free = string(py, b"free");
        let none = MoltObject::none().bits();
        let cases: [(&[u64], [u64; 5]); 5] = [
            // Unaligned slot offset.
            (
                &[x],
                [
                    int(1),
                    tuple(py, &[int(12)]),
                    tuple(py, &[MoltObject::from_int(-1).bits()]),
                    none,
                    none,
                ],
            ),
            // More parameters than slots.
            (
                &[x],
                [
                    int(2),
                    tuple(py, &[int(8)]),
                    tuple(py, &[MoltObject::from_int(-1).bits()]),
                    none,
                    none,
                ],
            ),
            // A closure slot without free variables.
            (
                &[x],
                [
                    int(1),
                    tuple(py, &[int(8)]),
                    tuple(py, &[MoltObject::from_int(-1).bits()]),
                    int(0),
                    none,
                ],
            ),
            // Free variables without a closure slot.
            (
                &[x, free],
                [
                    int(1),
                    tuple(py, &[int(8)]),
                    tuple(py, &[MoltObject::from_int(-1).bits()]),
                    none,
                    none,
                ],
            ),
            // The prepared iterator cannot occupy a public slot.
            (
                &[x, free],
                [
                    int(1),
                    tuple(py, &[int(8), int(16)]),
                    tuple(py, &[MoltObject::from_int(-1).bits(); 2]),
                    none,
                    int(16),
                ],
            ),
        ];
        for (names, fields) in cases {
            register(py, REJECTED_POLL, names, fields);
            take_error(py, crate::BuiltinExc::TypeError);
            assert!(
                !crate::runtime_state(py)
                    .stateful_locals
                    .lock()
                    .unwrap()
                    .contains_key(&PollOwner::Compiled(REJECTED_POLL))
            );
        }
        let bare = tuple(py, &[x]);
        super::activation::molt_stateful_locals_register_attached_body(
            py,
            REJECTED_POLL,
            bare,
            int(1),
        );
        take_error(py, crate::BuiltinExc::TypeError);
        for bits in [bare, x, free] {
            dec_ref_bits(py, bits);
        }
    });
}

#[test]
fn live_poll_frame_owns_locals_across_partial_cell_publication_and_terminal_unwind() {
    let _transaction = crate::test_support::RuntimeTestTransaction::new();
    crate::with_gil_entry_nopanic!(py, {
        for minor in [12, 13, 14] {
            _transaction.with_target_python_minor(py, minor, || {
                let x = string(py, b"x");
                let body = string(py, b"body");
                // Live projection reads the activation layout; retirement moves
                // those bindings into the code object's matching localsplus slots.
                let (_, code) = activation_code(py, &[x, body], &[x, body], &[], 1);
                let globals = dict(py);
                let slot = crate::test_support::publish_test_code_slot(py, code, globals);
                let builtins = dict(py);
                let task = crate::task_new_for_pending_invocation(
                    py,
                    GEN_POLL,
                    (CAPTURE_BASE + 16) as u64,
                    molt_codegen_abi::TASK_KIND_GENERATOR,
                );
                let ptr = obj_from_bits(task).as_ptr().unwrap();
                assert!(unsafe {
                    crate::object::aux_header::object_init_frame_context_unpublished(
                        py,
                        ptr,
                        crate::builtins::frames::OwnedFrameNamespace::retain(
                            py,
                            [globals, builtins, code],
                        ),
                        0,
                    )
                });
                register(
                    py,
                    GEN_POLL,
                    &[x, body],
                    [
                        int(1),
                        tuple(py, &[int(CAPTURE_BASE), int(CAPTURE_BASE + 8)]),
                        tuple(py, &[int(0), int(1)]),
                        MoltObject::none().bits(),
                        MoltObject::none().bits(),
                    ],
                );
                // A Python cell is itself a lawful argument value. Before prologue
                // publication it must not be confused with the argument's own cell.
                let raw_cell = cell(py, int(19));
                unsafe {
                    crate::object::payload_refs::store_borrowed(py, ptr, CAPTURE_BASE, raw_cell)
                };
                unsafe {
                    crate::async_rt::generators::generator_set_state_for_test(
                        ptr,
                        FrameState::Suspended,
                    )
                };
                let baseline = refs(task);
                // A compiled resume links the task's persistent record inline.
                let record = crate::builtins::frames::records::link_stateful(ptr)
                    .expect("a task with code has its record");
                assert_eq!(frame_stack_active_activation_bits(), task);
                assert_eq!(
                    refs(task),
                    baseline,
                    "the linked frame borrows its activation"
                );
                assert!(matches!(take_invocation_namespace(py, slot), Ok(None)));
                let before = unsafe { activation_locals_bits(py, ptr) }.unwrap();
                assert_eq!(lookup(py, before, x), Some(raw_cell));
                assert_eq!(lookup(py, before, body), None);
                dec_ref_bits(py, before);
                // Constructor admission is checked before any prologue stores. A
                // non-None body owner cannot be discarded by allocation-free init.
                store_owned(py, ptr, CAPTURE_BASE + 8, int(77));
                molt_frame_locals_begin_attached_body(py);
                take_error(py, crate::BuiltinExc::SystemError);
                assert_eq!(
                    crate::object::aux_header::object_frame_locals_state(ptr),
                    molt_codegen_abi::FrameLocalsState::CREATED,
                );
                assert_eq!(unsafe { *ptr.add(CAPTURE_BASE + 8).cast::<u64>() }, int(77));
                store_owned(py, ptr, CAPTURE_BASE + 8, MoltObject::none().bits());
                molt_frame_locals_begin_attached_body(py);
                assert!(!crate::exception_pending(py));
                // This observation has exactly the state seen by a finalizer reentering
                // during CELL_NEW, before the first canonical cell is published.
                let partial = unsafe { activation_locals_bits(py, ptr) }.unwrap();
                assert_eq!(lookup(py, partial, x), Some(raw_cell));
                assert_eq!(lookup(py, partial, body), None);
                dec_ref_bits(py, partial);
                let x_cell = cell(py, raw_cell);
                molt_frame_cell_publish_attached_body(py, int(CAPTURE_BASE), x_cell);
                dec_ref_bits(py, x_cell);
                let partial = unsafe { activation_locals_bits(py, ptr) }.unwrap();
                assert_eq!(lookup(py, partial, x), Some(raw_cell));
                assert_eq!(lookup(py, partial, body), None);
                dec_ref_bits(py, partial);
                let body_cell = cell(py, int(29));
                molt_frame_cell_publish_attached_body(py, int(CAPTURE_BASE + 8), body_cell);
                dec_ref_bits(py, body_cell);
                assert!(!crate::exception_pending(py));
                // Once published, a cell role cannot silently revert to a raw word.
                // Error capture must also avoid recursively projecting this bad slot.
                let published = unsafe { *ptr.add(CAPTURE_BASE).cast::<u64>() };
                inc_ref_bits(py, published);
                store_owned(py, ptr, CAPTURE_BASE, int(99));
                let mut observed_source = None;
                for _ in 0..2 {
                    // Frame identity and binding attachment remain valid. Projection
                    // is the boundary that observes the malformed canonical cell.
                    let frame = frame_at_depth(py, 0)
                        .expect("lazy frame materialization")
                        .expect("live Python frame");
                    assert!(!crate::exception_pending(py));
                    let frame_ptr = obj_from_bits(frame).as_ptr().expect("frame object");
                    let mut sources = Vec::new();
                    unsafe {
                        locals_proxy::frame_object_visit(frame_ptr, |source| sources.push(source))
                    };
                    // Location and binding ownership are separate edges to
                    // the same optimized activation payload.
                    assert_eq!(sources.len(), 2);
                    assert_eq!(sources[0], sources[1]);
                    assert_ne!(sources[0], 0);
                    if let Some(source) = observed_source {
                        assert_eq!(
                            sources[0], source,
                            "reattachment must retain the same bindings"
                        );
                    } else {
                        observed_source = Some(sources[0]);
                    }
                    let locals = locals_proxy::molt_frame_f_locals_get_attached_body(
                        py,
                        MoltObject::none().bits(),
                        frame,
                    );
                    if minor >= 13 {
                        assert!(!obj_from_bits(locals).is_none());
                        assert!(
                            !crate::exception_pending(py),
                            "PEP 667 proxy construction is lazy"
                        );
                        let projected = locals_proxy::molt_frame_locals_proxy_getitem_attached_body(
                            py, locals, x,
                        );
                        assert!(obj_from_bits(projected).is_none());
                        dec_ref_bits(py, projected);
                    } else {
                        assert!(obj_from_bits(locals).is_none());
                    }
                    take_error(py, crate::BuiltinExc::SystemError);
                    dec_ref_bits(py, locals);
                    dec_ref_bits(py, frame);
                }
                store_owned(py, ptr, CAPTURE_BASE, published);
                // Marking a task terminal does not invalidate the live compiled frame's
                // owned payload. Suspended views are empty; unwind snapshots keep locals.
                unsafe {
                    crate::async_rt::generators::generator_set_state_for_test(
                        ptr,
                        FrameState::Completed,
                    )
                };
                let terminal = unsafe { activation_locals_bits(py, ptr) }.unwrap();
                assert_eq!(lookup(py, terminal, x), None);
                dec_ref_bits(py, terminal);
                let payload = frame_stack_trace_payload_bits(py).unwrap();
                let entry = unsafe {
                    traceback_payload_frame_entry(obj_from_bits(payload).as_ptr().unwrap())
                };
                let unwind_locals = || {
                    bindings::frame_bindings_snapshot(py, entry.bindings.payload_bits)
                        .expect("locals")
                };
                let recorded = unwind_locals();
                assert_eq!(lookup(py, recorded, x), Some(raw_cell));
                assert_eq!(lookup(py, recorded, body), Some(int(29)));
                dec_ref_bits(py, recorded);
                assert!(crate::builtins::frames::records::top() == Some(record));
                crate::builtins::frames::frame_stack_pop(py);
                assert_eq!(refs(task), baseline);
                dec_ref_bits(py, task);
                // The traceback's frame took the dead activation's bindings over.
                let recorded = unwind_locals();
                assert_eq!(lookup(py, recorded, x), Some(raw_cell));
                assert_eq!(lookup(py, recorded, body), Some(int(29)));
                dec_ref_bits(py, recorded);
                dec_ref_bits(py, payload);
                unregister(py, GEN_POLL);
                for bits in [raw_cell, x, body, code, globals, builtins] {
                    dec_ref_bits(py, bits);
                }
            });
        }
    });
}

#[test]
fn traceback_prefix_preserves_observed_tail_identity_and_lazy_tail_contents() {
    let _transaction = crate::test_support::RuntimeTestTransaction::new();
    crate::with_gil_entry_nopanic!(py, {
        let (_, code) =
            super::tests::alloc_test_code(py, crate::object::layout::CodeScopeKind::Function);
        let globals = dict(py);
        let builtins = dict(py);
        for bits in [code, globals, builtins] {
            inc_ref_bits(py, bits);
        }
        assert!(frame_stack_enter(
            py,
            crate::builtins::frames::OwnedFrameNamespace::adopt(py, [globals, builtins, code]),
            FramePlan::default()
        ));
        super::frame_stack_top_entry()
            .unwrap()
            .bindings
            .set_location(locations::LocationId::from_word(1));
        let lazy = frame_stack_trace_payload_bits(py).unwrap();
        let prior = crate::builtins::exceptions::alloc_exception(
            py,
            BuiltinExc::LookupError,
            "prior trace error",
        );
        assert!(!prior.is_null());
        let prior = crate::builtins::exceptions::ExceptionValue::adopt(
            py,
            MoltObject::from_ptr(prior).bits(),
        );
        crate::record_exception(py, obj_from_bits(prior.bits()).as_ptr().unwrap());
        let eager = traceback_payload_to_traceback_bits(py, lazy).expect("materialized traceback");
        assert_eq!(crate::exception_last_bits_noinc(py), Some(prior.bits()));
        crate::clear_exception(py);
        assert!(!obj_from_bits(eager).is_none());
        // A failed lazy materialization selects its allocation error, rather
        // than returning absence or reviving the admitted incoming exception.
        {
            use crate::resource::{LimitedTracker, ResourceLimits, set_tracker};
            crate::record_exception(py, obj_from_bits(prior.bits()).as_ptr().unwrap());
            set_tracker(Box::new(LimitedTracker::new(&ResourceLimits {
                max_allocations: Some(0),
                ..Default::default()
            })));
            let budget = crate::test_support::restore_unlimited_tracker_on_drop();
            let failed = traceback_payload_to_traceback_bits(py, lazy);
            drop(budget);
            assert_eq!(failed, None);
            assert_eq!(
                crate::builtins::exceptions::pending_exception_class(py),
                molt_cpython_abi::hooks::PendingExceptionClass::Class(crate::exception_class_bits(
                    py,
                    BuiltinExc::MemoryError
                ))
            );
            assert!(crate::exception_last_bits_noinc(py).is_some());
            assert_eq!(
                unsafe { molt_cpython_abi::api::errors::PyErr_Occurred() },
                (&raw mut molt_cpython_abi::abi_types::PyExc_MemoryError).cast()
            );
            crate::clear_exception(py);
        }
        super::frame_stack_top_entry()
            .unwrap()
            .bindings
            .set_location(locations::LocationId::from_word(2));
        let prefix = frame_stack_trace_payload_prepend_bits(py, eager).unwrap();
        let observed =
            traceback_payload_to_traceback_bits(py, prefix).expect("materialized traceback");
        let key = string(py, b"tb_next");
        let next = unsafe {
            dict_get_in_place(
                py,
                obj_from_bits(crate::instance_dict_bits(
                    obj_from_bits(observed).as_ptr().unwrap(),
                ))
                .as_ptr()
                .unwrap(),
                key,
            )
            .expect("dictionary lookup succeeds")
        };
        assert_eq!(
            next,
            Some(eager),
            "materialization must retain the exact observed tail"
        );
        let prefix_lazy = frame_stack_trace_payload_prepend_bits(py, lazy).unwrap();
        let entries = crate::object::ops_sys::traceback_payload_from_lazy_chain(
            py,
            prefix_lazy,
            None,
            &mut Default::default(),
        );
        assert_eq!(
            entries.iter().map(|entry| entry.lineno).collect::<Vec<_>>(),
            [20, 10]
        );
        let mixed = crate::object::ops_sys::traceback_payload_from_lazy_chain(
            py,
            prefix,
            None,
            &mut Default::default(),
        );
        assert_eq!(
            mixed.iter().map(|entry| entry.lineno).collect::<Vec<_>>(),
            [20, 10]
        );
        frame_stack_pop(py);
        for bits in [
            observed,
            prefix,
            prefix_lazy,
            eager,
            lazy,
            key,
            code,
            globals,
            builtins,
        ] {
            dec_ref_bits(py, bits);
        }
    });
}

#[test]
fn shared_layout_names_remain_owned_until_the_last_reader_after_replacement() {
    use crate::state::runtime_state::StatefulLocalsLease;
    let _transaction = crate::test_support::RuntimeTestTransaction::new();
    crate::with_gil_entry_nopanic!(py, {
        let old_name = string(py, b"old_binding_name");
        let new_name = string(py, b"new_binding_name");
        let baseline = [refs(old_name), refs(new_name)];
        assert_eq!(baseline, [1, 1], "each fixture owns one mortal name");
        let register_name = |name| {
            register(
                py,
                GEN_POLL,
                &[name],
                [
                    int(1),
                    tuple(py, &[int(CAPTURE_BASE)]),
                    tuple(py, &[MoltObject::from_int(-1).bits()]),
                    MoltObject::none().bits(),
                    MoltObject::none().bits(),
                ],
            )
        };
        register_name(old_name);
        let old_reader = {
            let registry = crate::runtime_state(py).stateful_locals.lock().unwrap();
            StatefulLocalsLease::acquire(py, registry.get(&PollOwner::Compiled(GEN_POLL)).unwrap())
        };
        register_name(new_name);
        assert_eq!(refs(old_name), baseline[0] + 1);
        assert_eq!(old_reader.slots[0].name.bits, old_name);
        let new_reader = {
            let registry = crate::runtime_state(py).stateful_locals.lock().unwrap();
            StatefulLocalsLease::acquire(py, registry.get(&PollOwner::Compiled(GEN_POLL)).unwrap())
        };
        unregister(py, GEN_POLL);
        assert_eq!(refs(new_name), baseline[1] + 1);
        drop(old_reader);
        assert_eq!(refs(old_name), baseline[0]);
        drop(new_reader);
        assert_eq!(refs(new_name), baseline[1]);
        dec_ref_bits(py, old_name);
        dec_ref_bits(py, new_name);
    });
}
