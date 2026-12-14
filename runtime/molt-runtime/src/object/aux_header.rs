use crate::BuiltinExc;
use molt_codegen_abi::{FRAME_RECORD_HEADER_WORDS, FrameHeaderField, FrameLocalsState};
use std::sync::atomic::{AtomicPtr, Ordering};

use super::MoltAuxWord;
use crate::{
    AUX_SIDECAR_BYTES, AUX_SIDECAR_COUNT, AUX_SIDECAR_FREE_BYTES, AUX_SIDECAR_FREE_COUNT,
    profile_hit_bytes_unchecked, profile_hit_unchecked,
};

// Stable auxiliary storage for an object whose inline aux word cannot carry
// its metadata. The address and backing placement are fixed before publication.
// Frame globals, builtins, code, await continuation, bindings and suspended
// exceptions each retain their own owner. A persistent frame record owns no
// edges and keeps the location of the executing or suspended activation.
molt_codegen_abi::define_aux_sidecar!(MoltAuxWord);

impl MoltAuxSidecar {
    #[inline]
    fn new(extended_size: usize) -> Self {
        Self {
            class_edge: MoltAuxWord::new(0),
            poll_fn: MoltAuxWord::new(0),
            state: MoltAuxWord::new(0),
            shape: MoltAuxWord::new(0),
            frame_globals: MoltAuxWord::new(0),
            frame_builtins: MoltAuxWord::new(0),
            frame_code: MoltAuxWord::new(0),
            frame_function: MoltAuxWord::new(0),
            frame_awaited: MoltAuxWord::new(0),
            frame_locals_phase: MoltAuxWord::new(FrameLocalsState::CREATED.word()),
            frame_bindings: MoltAuxWord::new(0),
            frame_exceptions: MoltAuxWord::new(0),
            frame_record: std::array::from_fn(|_| MoltAuxWord::new(0)),
            extent: extended_size,
            raised_exception: AtomicPtr::new(std::ptr::null_mut()),
        }
    }

    #[inline]
    pub(super) fn extended_size(&self) -> usize {
        self.extent
    }

    #[inline]
    pub(crate) fn poll_fn(&self) -> u64 {
        self.poll_fn.load(Ordering::Acquire)
    }

    #[inline]
    pub(crate) fn shape(&self) -> u16 {
        self.shape.load(Ordering::Acquire) as u16
    }

    #[inline]
    fn frame_record_base(&self) -> usize {
        // The record is named by the address immediately past its header.
        self.frame_record
            .as_ptr()
            .cast::<u64>()
            .wrapping_add(FRAME_RECORD_HEADER_WORDS)
            .expose_provenance()
    }
}

/// Borrow the globals, builtins and exact code retained by the suspended activation.
#[inline]
pub(crate) fn object_frame_context_bits(ptr: *mut u8) -> [u64; 3] {
    let Some(sidecar) = (unsafe { super::object_sidecar(ptr) }) else {
        return [0; 3];
    };
    let sidecar = unsafe { sidecar.as_ref() };
    [
        sidecar.frame_globals.load(Ordering::Acquire),
        sidecar.frame_builtins.load(Ordering::Acquire),
        sidecar.frame_code.load(Ordering::Acquire),
    ]
}

#[inline]
pub(crate) fn object_frame_code_bits(ptr: *mut u8) -> u64 {
    object_frame_context_bits(ptr)[2]
}

/// Borrow the original callable of a suspended Python activation.
pub(crate) fn object_frame_function_bits(ptr: *mut u8) -> u64 {
    let Some(sidecar) = (unsafe { super::object_sidecar(ptr) }) else {
        return 0;
    };
    unsafe { sidecar.as_ref() }
        .frame_function
        .load(Ordering::Acquire)
}

/// The base of the activation's persistent frame record (initialized or
/// not), or `None` for an object without a sidecar.
#[inline]
pub(crate) fn object_frame_record_base(ptr: *mut u8) -> Option<usize> {
    let sidecar = unsafe { super::object_sidecar(ptr) }?;
    Some(unsafe { sidecar.as_ref() }.frame_record_base())
}

/// The activation's location: its persistent record's location word, which
/// compiled code stores while it runs and which persists while it is
/// suspended. Zero for a task without Python code.
pub(crate) fn object_frame_location(ptr: *mut u8) -> u64 {
    let Some(sidecar) = (unsafe { super::object_sidecar(ptr) }) else {
        return 0;
    };
    unsafe { sidecar.as_ref() }.frame_record[FrameHeaderField::Location.word_index()]
        .load(Ordering::Acquire)
}

pub(crate) fn object_frame_locals_state(ptr: *mut u8) -> FrameLocalsState {
    let Some(sidecar) = (unsafe { super::object_sidecar(ptr) }) else {
        return FrameLocalsState::CREATED;
    };
    let word = unsafe { sidecar.as_ref() }
        .frame_locals_phase
        .load(Ordering::Acquire);
    FrameLocalsState::from_word(word).expect("published frame locals state")
}

/// Caller holds the GIL and the compiled invocation's activation owner.
pub(crate) unsafe fn object_set_frame_locals_state(ptr: *mut u8, state: FrameLocalsState) {
    let sidecar =
        unsafe { super::object_sidecar(ptr) }.expect("task allocation reserves its sidecar");
    unsafe { sidecar.as_ref() }
        .frame_locals_phase
        .store(state.word(), Ordering::Release);
}

/// Borrow the activation frame object's payload; zero until observed.
#[inline]
pub(crate) fn object_frame_bindings_bits(ptr: *mut u8) -> u64 {
    let Some(sidecar) = (unsafe { super::object_sidecar(ptr) }) else {
        return 0;
    };
    unsafe { sidecar.as_ref() }
        .frame_bindings
        .load(Ordering::Acquire)
}

/// Install `payload` (the caller's owned reference moves in) unless a
/// payload is already attached. Returns the attached payload, borrowed; zero
/// when the task has no sidecar, in which case the caller keeps `payload`.
pub(crate) unsafe fn object_install_frame_bindings(ptr: *mut u8, payload: u64) -> u64 {
    let Some(sidecar) = (unsafe { super::object_sidecar(ptr) }) else {
        return 0;
    };
    match unsafe { sidecar.as_ref() }.frame_bindings.compare_exchange(
        0,
        payload,
        Ordering::AcqRel,
        Ordering::Acquire,
    ) {
        Ok(_) => payload,
        Err(existing) => existing,
    }
}

/// Detach the frame object's payload; the caller owns the returned reference.
pub(crate) unsafe fn object_take_frame_bindings_bits(ptr: *mut u8) -> u64 {
    let Some(sidecar) = (unsafe { super::object_sidecar(ptr) }) else {
        return 0;
    };
    unsafe { sidecar.as_ref() }
        .frame_bindings
        .swap(0, Ordering::AcqRel)
}

/// Borrow the task's raised exception while the holder has task and GIL custody.
#[inline]
pub(crate) fn task_raised_exception(task: crate::PtrSlot) -> Option<crate::PtrSlot> {
    let sidecar = unsafe { super::object_sidecar(task.0) }?;
    let sidecar = unsafe { sidecar.as_ref() };
    let ptr = sidecar.raised_exception.load(Ordering::Acquire);
    (!ptr.is_null()).then_some(crate::PtrSlot(ptr))
}

/// Transfer a raised owner to the task, returning its previous owner. The
/// task stays alive and execution/edge publication holds the GIL throughout.
#[inline]
pub(crate) fn replace_task_raised_exception(
    task: crate::PtrSlot,
    raised: Option<crate::PtrSlot>,
) -> Option<crate::PtrSlot> {
    let Some(sidecar) = (unsafe { super::object_sidecar(task.0) }) else {
        assert!(
            raised.is_none(),
            "executing task lacks its constructor-selected sidecar"
        );
        return None;
    };
    let sidecar = unsafe { sidecar.as_ref() };
    let ptr = raised.map_or(std::ptr::null_mut(), |p| p.0);
    let previous = if ptr.is_null() && sidecar.raised_exception.load(Ordering::Acquire).is_null() {
        return None;
    } else {
        sidecar.raised_exception.swap(ptr, Ordering::AcqRel)
    };
    (!previous.is_null()).then_some(crate::PtrSlot(previous))
}

/// The activation's saved exception-state word (see `frame_exceptions`).
#[inline]
pub(crate) fn object_frame_exceptions(ptr: *mut u8) -> u64 {
    let Some(sidecar) = (unsafe { super::object_sidecar(ptr) }) else {
        return 0;
    };
    unsafe { sidecar.as_ref() }
        .frame_exceptions
        .load(Ordering::Acquire)
}

/// Take the activation's saved exception-state word, leaving zero.
///
/// # Safety
/// The caller holds the activation's execution or terminal authority.
#[inline]
pub(crate) unsafe fn object_take_frame_exceptions(ptr: *mut u8) -> u64 {
    let Some(sidecar) = (unsafe { super::object_sidecar(ptr) }) else {
        return 0;
    };
    unsafe { sidecar.as_ref() }
        .frame_exceptions
        .swap(0, Ordering::AcqRel)
}

/// Publish the activation's saved exception-state word.
///
/// # Safety
/// The caller holds the activation's execution authority, the word is
/// currently zero, and the activation has its constructor-selected sidecar.
#[inline]
pub(crate) unsafe fn object_set_frame_exceptions(ptr: *mut u8, word: u64) {
    let sidecar =
        unsafe { super::object_sidecar(ptr) }.expect("task allocation reserves its sidecar");
    let previous = unsafe { sidecar.as_ref() }
        .frame_exceptions
        .swap(word, Ordering::AcqRel);
    debug_assert_eq!(previous, 0, "an activation's exception state has one owner");
}

/// Borrow the active continuation while holding the task's execution authority.
#[inline]
pub(crate) fn object_frame_awaited_bits(ptr: *mut u8) -> u64 {
    let Some(sidecar) = (unsafe { super::object_sidecar(ptr) }) else {
        return 0;
    };
    unsafe { sidecar.as_ref() }
        .frame_awaited
        .load(Ordering::Acquire)
}

/// Transfer a new owned continuation to an existing task. Publish before any
/// callback-capable release; a finalizer may inspect or resume another task.
/// The task must already have its constructor-selected sidecar.
pub(crate) unsafe fn object_replace_frame_awaited_owned(
    py: &crate::PyToken<'_>,
    ptr: *mut u8,
    bits: u64,
) {
    let sidecar =
        unsafe { super::object_sidecar(ptr) }.expect("task allocation reserves its sidecar");
    let sidecar = unsafe { sidecar.as_ref() };
    let bits = if crate::obj_from_bits(bits).is_none() {
        0
    } else {
        bits
    };
    let previous = sidecar.frame_awaited.swap(bits, Ordering::AcqRel);
    if previous != 0 {
        crate::dec_ref_bits(py, previous);
    }
}

/// Detach without releasing so GC and terminal cleanup can first publish the
/// complete inert activation, then release all of its owned edges together.
pub(crate) unsafe fn object_take_frame_awaited_bits(ptr: *mut u8) -> u64 {
    let Some(sidecar) = (unsafe { super::object_sidecar(ptr) }) else {
        return 0;
    };
    unsafe { sidecar.as_ref() }
        .frame_awaited
        .swap(0, Ordering::AcqRel)
}

/// A closed frame relinquishes its namespaces while cr_code remains observable.
pub(crate) unsafe fn object_take_frame_namespaces_bits(ptr: *mut u8) -> [u64; 3] {
    let Some(sidecar) = (unsafe { super::object_sidecar(ptr) }) else {
        return [0; 3];
    };
    let sidecar = unsafe { sidecar.as_ref() };
    [
        sidecar.frame_globals.swap(0, Ordering::AcqRel),
        sidecar.frame_builtins.swap(0, Ordering::AcqRel),
        sidecar.frame_function.swap(0, Ordering::AcqRel),
    ]
}

#[inline]
#[cfg(test)]
pub(crate) fn object_frame_globals_bits(ptr: *mut u8) -> u64 {
    object_frame_context_bits(ptr)[0]
}

#[inline]
#[cfg(test)]
pub(crate) fn object_frame_builtins_bits(ptr: *mut u8) -> u64 {
    object_frame_context_bits(ptr)[1]
}

/// Install an acquired activation namespace before task publication. An unavailable
/// namespace stays unavailable rather than being recomputed on resume.
///
/// # Safety
/// The task must be unpublished and have a preselected sidecar.
pub(crate) unsafe fn object_init_frame_context_unpublished(
    py: &crate::PyToken<'_>,
    ptr: *mut u8,
    namespace: crate::builtins::frames::OwnedFrameNamespace<'_, '_>,
    function: u64,
) -> bool {
    let [globals_bits, _, code_bits] = namespace.bits();
    if namespace.bits() == [0; 3] {
        return true;
    }
    unsafe {
        let globals_valid = globals_bits == 0
            || match crate::builtins::frames::globals_namespace_storage_bits(py, globals_bits) {
                Ok(storage) => storage.is_some(),
                Err(()) => return false,
            };
        if !globals_valid && crate::exception_pending(py) {
            return false;
        }
        if !globals_valid
            || (code_bits != 0
                && crate::obj_from_bits(code_bits)
                    .as_ptr()
                    .is_none_or(|code_ptr| super::object_type_id(code_ptr) != crate::TYPE_ID_CODE))
        {
            crate::raise_exception::<u64>(
                py,
                BuiltinExc::SystemError,
                "invalid suspended frame context",
            );
            return false;
        }
        let sidecar = super::object_sidecar(ptr).expect("task allocation reserves its sidecar");
        let sidecar = sidecar.as_ref();
        debug_assert_eq!(sidecar.frame_globals.load(Ordering::Acquire), 0);
        debug_assert_eq!(sidecar.frame_builtins.load(Ordering::Acquire), 0);
        debug_assert_eq!(sidecar.frame_code.load(Ordering::Acquire), 0);
        let [globals_bits, builtins_bits, code_bits] = namespace.into_bits();
        sidecar.frame_globals.store(globals_bits, Ordering::Release);
        sidecar
            .frame_builtins
            .store(builtins_bits, Ordering::Release);
        sidecar.frame_code.store(code_bits, Ordering::Release);
        debug_assert_eq!(sidecar.frame_function.load(Ordering::Acquire), 0);
        crate::inc_ref_bits(py, function);
        sidecar.frame_function.store(function, Ordering::Release);
        if code_bits != 0 {
            // The activation's frame record, written once: every resume
            // links it as it stands.
            crate::builtins::frames::records::init_stateful(
                sidecar.frame_record_base(),
                crate::MoltObject::from_ptr(ptr).bits(),
                code_bits,
            );
        }
        crate::object_mark_has_ptrs(py, ptr);
    }
    true
}

/// Detach every activation owner before any callback-capable releases. Cyclic GC
/// and terminal destruction use this transfer, so each owner retires once even
/// when globals and builtins are the same dictionary.
pub(crate) unsafe fn object_take_frame_context_bits(ptr: *mut u8) -> [u64; 4] {
    let Some(sidecar) = (unsafe { super::object_sidecar(ptr) }) else {
        return [0; 4];
    };
    let sidecar = unsafe { sidecar.as_ref() };
    [
        sidecar.frame_globals.swap(0, Ordering::AcqRel),
        sidecar.frame_builtins.swap(0, Ordering::AcqRel),
        sidecar.frame_code.swap(0, Ordering::AcqRel),
        sidecar.frame_function.swap(0, Ordering::AcqRel),
    ]
}

/// Construct a sidecar in the prefix of a live heap allocation.
///
/// # Safety
/// The prefix must be aligned writable storage reserved for exactly one
/// sidecar and share the owning object's backing allocation.
pub(super) unsafe fn init_prefix_sidecar(
    prefix: std::ptr::NonNull<MoltAuxSidecar>,
    extended_size: usize,
) {
    unsafe { prefix.as_ptr().write(MoltAuxSidecar::new(extended_size)) };
    profile_hit_unchecked(&AUX_SIDECAR_COUNT);
    profile_hit_bytes_unchecked(&AUX_SIDECAR_BYTES, aux_sidecar_layout().bytes as u64);
}

/// Retire the initialized sidecar and return its backing-allocation custody.
///
/// The object allocator releases a coallocated prefix together with the body.
///
/// # Safety
/// The owning object must be terminally unreachable and the prefix still live. Object lifetime/RC is the reclamation authority: no
/// independent sidecar references may outlive the object.
#[inline]
pub(super) unsafe fn retire_aux_sidecar(sidecar: std::ptr::NonNull<MoltAuxSidecar>) {
    unsafe {
        let ptr = sidecar.as_ptr();
        {
            debug_assert!(
                (*ptr).raised_exception.load(Ordering::Acquire).is_null(),
                "a task died holding its raised exception",
            );
            // Death detaches a boxed exception state (`task_detach_owned_edges`);
            // only zero or inline scalars may remain.
            debug_assert!(
                {
                    let saved = (*ptr).frame_exceptions.load(Ordering::Acquire);
                    saved == 0 || saved & 1 != 0
                },
                "an activation died holding its saved exception state"
            );
            // A dead activation is not executing, so its record, which owns
            // nothing, is unlinked.
            ptr.drop_in_place();
        }
        profile_hit_unchecked(&AUX_SIDECAR_FREE_COUNT);
        profile_hit_bytes_unchecked(&AUX_SIDECAR_FREE_BYTES, aux_sidecar_layout().bytes as u64);
    }
}

#[inline]
pub(super) const fn aux_sidecar_layout() -> molt_codegen_abi::AuxSidecarLayout {
    molt_codegen_abi::aux_sidecar_layout(molt_codegen_abi::HOST_PLATFORM.pointer_width)
}

#[cfg(test)]
mod tests {
    #[test]
    fn active_await_owner_survives_subscription_removal_and_retires_once() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            use crate::{dec_ref_bits, inc_ref_bits};
            let child = crate::task_new_for_pending_invocation(
                py,
                1,
                0,
                molt_codegen_abi::TASK_KIND_FUTURE,
            );
            let child_ptr = crate::obj_from_bits(child).as_ptr().unwrap();
            let refcount =
                || unsafe { (*crate::header_from_obj_ptr(child_ptr)).ref_count_snapshot() };
            let baseline = refcount();
            for clear_first in [false, true] {
                let parent = crate::task_new_for_pending_invocation(
                    py,
                    1,
                    0,
                    molt_codegen_abi::TASK_KIND_COROUTINE,
                );
                let parent_ptr = crate::obj_from_bits(parent).as_ptr().unwrap();
                inc_ref_bits(py, child);
                unsafe { super::object_replace_frame_awaited_owned(py, parent_ptr, child) };
                assert_eq!(refcount(), baseline + 1);
                crate::await_waiter_register(py, parent_ptr, child_ptr);
                crate::await_waiter_clear(py, parent_ptr);
                assert_eq!(super::object_frame_awaited_bits(parent_ptr), child);
                assert_eq!(refcount(), baseline + 1);
                let mut occurrences = 0;
                unsafe {
                    crate::object::heap_lifecycle::visit_owned_values(
                        py,
                        parent_ptr,
                        &mut |edge| {
                            occurrences += usize::from(edge == child);
                        },
                    );
                }
                assert_eq!(occurrences, 1);
                if clear_first {
                    for _ in 0..2 {
                        unsafe { crate::object::heap_lifecycle::clear_cycle_edges(py, parent_ptr) };
                        assert_eq!(super::object_frame_awaited_bits(parent_ptr), 0);
                        assert_eq!(refcount(), baseline);
                    }
                }
                dec_ref_bits(py, parent);
                assert_eq!(refcount(), baseline);
            }
            dec_ref_bits(py, child);
            assert!(!crate::exception_pending(py));
        });
    }

    #[test]
    fn suspended_namespace_aliases_are_two_owners_with_idempotent_retirement() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            use crate::{MoltObject, alloc_dict_with_pairs, dec_ref_bits};
            let dictionary = alloc_dict_with_pairs(py, &[]);
            assert!(!dictionary.is_null());
            let bits = MoltObject::from_ptr(dictionary).bits();
            let refcount =
                || unsafe { (*crate::header_from_obj_ptr(dictionary)).ref_count_snapshot() };
            let baseline = refcount();
            let name = MoltObject::from_ptr(crate::alloc_string(py, b"suspended-context")).bits();
            let empty = MoltObject::from_ptr(crate::alloc_tuple(py, &[])).bits();
            let code = crate::object::builders::alloc_code_obj(
                py,
                crate::object::layout::CodeScopeKind::Function,
                name,
                name,
                1,
                MoltObject::none().bits(),
                empty,
                empty,
                0,
                0,
                0,
            );
            let code_bits = MoltObject::from_ptr(code).bits();
            let code_refcount =
                || unsafe { (*crate::header_from_obj_ptr(code)).ref_count_snapshot() };
            let code_baseline = code_refcount();
            dec_ref_bits(py, name);
            dec_ref_bits(py, empty);
            for kind in [
                molt_codegen_abi::TASK_KIND_GENERATOR,
                molt_codegen_abi::TASK_KIND_COROUTINE,
                molt_codegen_abi::TASK_KIND_FUTURE,
            ] {
                for clear_first in [false, true] {
                    let task = crate::task_new_for_pending_invocation(
                        py,
                        1,
                        molt_codegen_abi::GENERATOR_CONTROL_BYTES as u64,
                        kind,
                    );
                    let ptr = crate::obj_from_bits(task).as_ptr().unwrap();
                    assert_eq!(super::object_frame_context_bits(ptr), [0; 3]);
                    assert!(unsafe {
                        super::object_init_frame_context_unpublished(
                            py,
                            ptr,
                            crate::builtins::frames::OwnedFrameNamespace::retain(
                                py,
                                [bits, bits, code_bits],
                            ),
                            0,
                        )
                    });
                    assert_eq!(refcount(), baseline + 2);
                    assert_eq!(code_refcount(), code_baseline + 1);
                    let mut aliases = 0;
                    unsafe {
                        crate::object::heap_lifecycle::visit_owned_values(py, ptr, &mut |edge| {
                            aliases += usize::from(edge == bits);
                        });
                    }
                    assert_eq!(aliases, 2, "GC must count both owned alias edges");
                    let (capacity, _) =
                        unsafe { crate::object::heap_lifecycle::terminal_detach_capacity(py, ptr) };
                    assert!(
                        capacity >= 3,
                        "terminal sink must reserve all context owners"
                    );
                    if clear_first {
                        for _ in 0..2 {
                            unsafe {
                                crate::object::heap_lifecycle::clear_cycle_edges(py, ptr);
                            }
                            assert_eq!(super::object_frame_context_bits(ptr), [0; 3]);
                            assert_eq!(refcount(), baseline);
                            assert_eq!(code_refcount(), code_baseline);
                        }
                    }
                    dec_ref_bits(py, task);
                    assert_eq!(
                        refcount(),
                        baseline,
                        "terminal release must not duplicate GC clear"
                    );
                    assert_eq!(code_refcount(), code_baseline);
                }
            }
            dec_ref_bits(py, bits);
            dec_ref_bits(py, code_bits);
            assert!(!crate::exception_pending(py));
        });
    }
}
