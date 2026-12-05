use crate::BuiltinExc;
use std::sync::atomic::{AtomicPtr, Ordering};

use super::MoltAuxWord;
use crate::{
    AUX_SIDECAR_ALLOC_FAILURE_COUNT, AUX_SIDECAR_BYTES, AUX_SIDECAR_COUNT, AUX_SIDECAR_FREE_BYTES,
    AUX_SIDECAR_FREE_COUNT, profile_hit_bytes_unchecked, profile_hit_unchecked,
};

/// Stable, per-object metadata used only when the hot header's single aux word
/// cannot represent the object's complete auxiliary state.
///
/// A sidecar is initialized while the object is still unpublished. Its address
/// never changes and it is reclaimed exactly once, at object death. The
/// mutable lanes are atomic so readers do not depend on the GIL for memory
/// safety; the allocation extent is immutable after construction.
#[repr(C)]
pub(crate) struct MoltAuxSidecar {
    pub(crate) class_edge: MoltAuxWord,
    pub(crate) poll_fn: MoltAuxWord,
    pub(crate) state: MoltAuxWord,
    pub(crate) shape: MoltAuxWord,
    /// Owned Python globals captured when a compiled suspended frame is created.
    /// Zero denotes a runtime task without a Python namespace.
    frame_globals: MoltAuxWord,
    /// Builtins selected by the creation activation, not by a later globals lookup.
    frame_builtins: MoltAuxWord,
    /// Exact code object captured at construction, independent of symbol rebinding.
    frame_code: MoltAuxWord,
    /// Owned active await continuation. Wakeup subscriptions may disappear before
    /// resumption; they do not own Python delegation or cr_await introspection.
    frame_awaited: MoltAuxWord,
    /// Initialized local slots plus the monotonic count of published cells.
    /// `FRAME_LOCALS_PRESTART` marks a prefix a frame proxy initialized before
    /// the compiled prologue ran.
    frame_locals_phase: MoltAuxWord,
    /// Owned `FRAME_BINDINGS` payload of the activation's frame object,
    /// attached on first observation. The activation's completion or death
    /// hands its bindings to it (when an observer shares it) or detaches it
    /// before the task storage it reads goes away.
    frame_bindings: MoltAuxWord,
    /// The exception-handler state the activation keeps while suspended
    /// (`builtins::exceptions::activation`): zero, inline scalars, or an
    /// owned boxed state whose references GC traversal and detachment reach.
    frame_exceptions: MoltAuxWord,
    /// The header words of the activation's persistent frame record
    /// (`builtins::frames::records`, `FRAME_RECORD_STATEFUL`), as CPython
    /// embeds `gi_iframe` in the generator. Initialized once with the frame
    /// context; resume links it and suspension unlinks it, inline
    /// (`molt_codegen_abi::frame_record::generate_stateful_frame_link`). Its
    /// location word is the activation's location, running or suspended. All
    /// zero for a task without Python code. It owns nothing.
    frame_record: [MoltAuxWord; FRAME_RECORD_HEADER_WORDS],
    extent: SidecarExtent,
    /// Owned raised exception of a task. Its storage exists before the task
    /// can execute, so publishing an emergency exception cannot allocate.
    raised_exception: AtomicPtr<u8>,
    /// The original callable of a suspended Python activation.
    frame_function: MoltAuxWord,
}

/// Backing-allocation custody, fixed before the object is published.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SidecarPlacement {
    Separate,
    ObjectPrefix,
}

impl SidecarPlacement {
    pub(super) const fn prefix_bytes(self) -> usize {
        match self {
            Self::Separate => 0,
            Self::ObjectPrefix => aux_sidecar_size(),
        }
    }
}

/// Layout bounds object sizes by isize::MAX, so one word can hold both
/// the oversized object's exact extent and the sidecar's backing placement.
struct SidecarExtent(usize);

impl SidecarExtent {
    const PREFIX_BIT: usize = 1 << (usize::BITS - 1);

    fn new(size: usize, placement: SidecarPlacement) -> Self {
        debug_assert!(size < Self::PREFIX_BIT);
        Self(
            size | if placement == SidecarPlacement::ObjectPrefix {
                Self::PREFIX_BIT
            } else {
                0
            },
        )
    }

    fn size(&self) -> usize {
        self.0 & !Self::PREFIX_BIT
    }

    fn placement(&self) -> SidecarPlacement {
        if self.0 & Self::PREFIX_BIT == 0 {
            SidecarPlacement::Separate
        } else {
            SidecarPlacement::ObjectPrefix
        }
    }
}

const FRAME_RECORD_HEADER_WORDS: usize =
    molt_codegen_abi::FRAME_RECORD_HEADER_BYTES as usize / std::mem::size_of::<u64>();

// Compiled code finds the record base from the sidecar address.
const _: () = assert!(
    std::mem::offset_of!(MoltAuxSidecar, frame_record)
        + molt_codegen_abi::FRAME_RECORD_HEADER_BYTES as usize
        == molt_codegen_abi::SIDECAR_FRAME_RECORD_BASE_OFFSET as usize
);

impl MoltAuxSidecar {
    #[inline]
    fn new(class_edge: u64, state: i64, extended_size: usize, placement: SidecarPlacement) -> Self {
        Self {
            class_edge: MoltAuxWord::new(class_edge),
            poll_fn: MoltAuxWord::new(0),
            state: MoltAuxWord::new(state as u64),
            shape: MoltAuxWord::new(0),
            frame_globals: MoltAuxWord::new(0),
            frame_builtins: MoltAuxWord::new(0),
            frame_code: MoltAuxWord::new(0),
            frame_function: MoltAuxWord::new(0),
            frame_awaited: MoltAuxWord::new(0),
            frame_locals_phase: MoltAuxWord::new(0),
            frame_bindings: MoltAuxWord::new(0),
            frame_exceptions: MoltAuxWord::new(0),
            frame_record: std::array::from_fn(|_| MoltAuxWord::new(0)),
            extent: SidecarExtent::new(extended_size, placement),
            raised_exception: AtomicPtr::new(std::ptr::null_mut()),
        }
    }

    #[inline]
    pub(super) fn extended_size(&self) -> usize {
        self.extent.size()
    }

    #[inline]
    pub(crate) fn class_edge(&self) -> u64 {
        self.class_edge.load(Ordering::Acquire)
    }

    #[inline]
    pub(crate) fn poll_fn(&self) -> u64 {
        self.poll_fn.load(Ordering::Acquire)
    }

    #[inline]
    pub(crate) fn state(&self) -> i64 {
        self.state.load(Ordering::Acquire) as i64
    }

    #[inline]
    pub(crate) fn shape(&self) -> u16 {
        self.shape.load(Ordering::Acquire) as u16
    }
}

/// Borrow the globals, builtins and exact code retained by the suspended activation.
#[inline]
pub(crate) fn object_frame_context_bits(ptr: *mut u8) -> [u64; 3] {
    let snapshot = unsafe { super::object_aux_snapshot(ptr) };
    if snapshot.kind != super::HEADER_AUX_KIND_SIDECAR {
        return [0; 3];
    }
    let sidecar = unsafe { super::sidecar_from_snapshot(snapshot) };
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
    let snapshot = unsafe { super::object_aux_snapshot(ptr) };
    if snapshot.kind != super::HEADER_AUX_KIND_SIDECAR {
        return 0;
    }
    unsafe { super::sidecar_from_snapshot(snapshot) }
        .frame_function
        .load(Ordering::Acquire)
}

/// The base of the activation's persistent frame record (initialized or
/// not), or `None` for an object without a sidecar.
#[inline]
pub(crate) fn object_frame_record_base(ptr: *mut u8) -> Option<usize> {
    let snapshot = unsafe { super::object_aux_snapshot(ptr) };
    if snapshot.kind != super::HEADER_AUX_KIND_SIDECAR {
        return None;
    }
    let sidecar = unsafe { super::sidecar_from_snapshot(snapshot) };
    // The words are interior-mutable; the record is named by the address
    // past its header, as every frame record is.
    Some(
        sidecar
            .frame_record
            .as_ptr()
            .cast::<u64>()
            .wrapping_add(FRAME_RECORD_HEADER_WORDS)
            .expose_provenance(),
    )
}

/// The activation's location: its persistent record's location word, which
/// compiled code stores while it runs and which persists while it is
/// suspended. Zero for a task without Python code.
pub(crate) fn object_frame_location(ptr: *mut u8) -> u64 {
    let snapshot = unsafe { super::object_aux_snapshot(ptr) };
    if snapshot.kind != super::HEADER_AUX_KIND_SIDECAR {
        return 0;
    }
    unsafe { super::sidecar_from_snapshot(snapshot) }.frame_record[FRAME_RECORD_HEADER_WORDS - 1]
        .load(Ordering::Acquire)
}

/// Set in the locals phase while a frame proxy's write, not the compiled
/// prologue, initialized the body prefix of a created activation.
const FRAME_LOCALS_PRESTART: u64 = 1 << 62;

pub(crate) fn object_frame_locals_phase(ptr: *mut u8) -> usize {
    let snapshot = unsafe { super::object_aux_snapshot(ptr) };
    if snapshot.kind != super::HEADER_AUX_KIND_SIDECAR {
        return 0;
    }
    (unsafe { super::sidecar_from_snapshot(snapshot) }
        .frame_locals_phase
        .load(Ordering::Acquire)
        & !FRAME_LOCALS_PRESTART) as usize
}

/// Whether a frame proxy initialized the body prefix before the prologue.
pub(crate) fn object_frame_locals_prestart(ptr: *mut u8) -> bool {
    let snapshot = unsafe { super::object_aux_snapshot(ptr) };
    snapshot.kind == super::HEADER_AUX_KIND_SIDECAR
        && unsafe { super::sidecar_from_snapshot(snapshot) }
            .frame_locals_phase
            .load(Ordering::Acquire)
            & FRAME_LOCALS_PRESTART
            != 0
}

/// Caller holds the GIL and the compiled invocation's activation owner.
/// Publishing a phase ends a proxy's pre-start initialization.
pub(crate) unsafe fn object_set_frame_locals_phase(ptr: *mut u8, phase: usize) {
    let snapshot = unsafe { super::object_aux_snapshot(ptr) };
    assert_eq!(snapshot.kind, super::HEADER_AUX_KIND_SIDECAR);
    unsafe { super::sidecar_from_snapshot(snapshot) }
        .frame_locals_phase
        .store(phase as u64, Ordering::Release);
}

/// A frame proxy initialized a created activation's body prefix (phase 1)
/// before its prologue. Caller holds the GIL and has checked phase 0.
pub(crate) unsafe fn object_mark_frame_locals_prestart(ptr: *mut u8) {
    let snapshot = unsafe { super::object_aux_snapshot(ptr) };
    assert_eq!(snapshot.kind, super::HEADER_AUX_KIND_SIDECAR);
    unsafe { super::sidecar_from_snapshot(snapshot) }
        .frame_locals_phase
        .store(1 | FRAME_LOCALS_PRESTART, Ordering::Release);
}

/// Borrow the activation frame object's payload; zero until observed.
#[inline]
pub(crate) fn object_frame_bindings_bits(ptr: *mut u8) -> u64 {
    let snapshot = unsafe { super::object_aux_snapshot(ptr) };
    if snapshot.kind != super::HEADER_AUX_KIND_SIDECAR {
        return 0;
    }
    unsafe { super::sidecar_from_snapshot(snapshot) }
        .frame_bindings
        .load(Ordering::Acquire)
}

/// Install `payload` (the caller's owned reference moves in) unless a
/// payload is already attached. Returns the attached payload, borrowed; zero
/// when the task has no sidecar, in which case the caller keeps `payload`.
pub(crate) unsafe fn object_install_frame_bindings(ptr: *mut u8, payload: u64) -> u64 {
    let snapshot = unsafe { super::object_aux_snapshot(ptr) };
    if snapshot.kind != super::HEADER_AUX_KIND_SIDECAR {
        return 0;
    }
    match unsafe { super::sidecar_from_snapshot(snapshot) }
        .frame_bindings
        .compare_exchange(0, payload, Ordering::AcqRel, Ordering::Acquire)
    {
        Ok(_) => payload,
        Err(existing) => existing,
    }
}

/// Detach the frame object's payload; the caller owns the returned reference.
pub(crate) unsafe fn object_take_frame_bindings_bits(ptr: *mut u8) -> u64 {
    let snapshot = unsafe { super::object_aux_snapshot(ptr) };
    if snapshot.kind != super::HEADER_AUX_KIND_SIDECAR {
        return 0;
    }
    unsafe { super::sidecar_from_snapshot(snapshot) }
        .frame_bindings
        .swap(0, Ordering::AcqRel)
}

/// Borrow the task's raised exception while the holder has task and GIL custody.
#[inline]
pub(crate) fn task_raised_exception(task: crate::PtrSlot) -> Option<crate::PtrSlot> {
    let snapshot = unsafe { super::object_aux_snapshot(task.0) };
    if snapshot.kind != super::HEADER_AUX_KIND_SIDECAR {
        return None;
    }
    let sidecar = unsafe { super::sidecar_from_snapshot(snapshot) };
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
    let snapshot = unsafe { super::object_aux_snapshot(task.0) };
    if snapshot.kind != super::HEADER_AUX_KIND_SIDECAR {
        assert!(
            raised.is_none(),
            "executing task lacks its constructor-selected sidecar"
        );
        return None;
    }
    let sidecar = unsafe { super::sidecar_from_snapshot(snapshot) };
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
    let snapshot = unsafe { super::object_aux_snapshot(ptr) };
    if snapshot.kind != super::HEADER_AUX_KIND_SIDECAR {
        return 0;
    }
    unsafe { super::sidecar_from_snapshot(snapshot) }
        .frame_exceptions
        .load(Ordering::Acquire)
}

/// Take the activation's saved exception-state word, leaving zero.
///
/// # Safety
/// The caller holds the activation's execution or terminal authority.
#[inline]
pub(crate) unsafe fn object_take_frame_exceptions(ptr: *mut u8) -> u64 {
    let snapshot = unsafe { super::object_aux_snapshot(ptr) };
    if snapshot.kind != super::HEADER_AUX_KIND_SIDECAR {
        return 0;
    }
    unsafe { super::sidecar_from_snapshot(snapshot) }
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
    let snapshot = unsafe { super::object_aux_snapshot(ptr) };
    assert_eq!(snapshot.kind, super::HEADER_AUX_KIND_SIDECAR);
    let previous = unsafe { super::sidecar_from_snapshot(snapshot) }
        .frame_exceptions
        .swap(word, Ordering::AcqRel);
    debug_assert_eq!(previous, 0, "an activation's exception state has one owner");
}

/// Borrow the active continuation while holding the task's execution authority.
#[inline]
pub(crate) fn object_frame_awaited_bits(ptr: *mut u8) -> u64 {
    let snapshot = unsafe { super::object_aux_snapshot(ptr) };
    if snapshot.kind != super::HEADER_AUX_KIND_SIDECAR {
        return 0;
    }
    unsafe { super::sidecar_from_snapshot(snapshot) }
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
    let snapshot = unsafe { super::object_aux_snapshot(ptr) };
    assert_eq!(snapshot.kind, super::HEADER_AUX_KIND_SIDECAR);
    let sidecar = unsafe { super::sidecar_from_snapshot(snapshot) };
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
    let snapshot = unsafe { super::object_aux_snapshot(ptr) };
    if snapshot.kind != super::HEADER_AUX_KIND_SIDECAR {
        return 0;
    }
    unsafe { super::sidecar_from_snapshot(snapshot) }
        .frame_awaited
        .swap(0, Ordering::AcqRel)
}

/// A closed frame relinquishes its namespaces while cr_code remains observable.
pub(crate) unsafe fn object_take_frame_namespaces_bits(ptr: *mut u8) -> [u64; 3] {
    let snapshot = unsafe { super::object_aux_snapshot(ptr) };
    if snapshot.kind != super::HEADER_AUX_KIND_SIDECAR {
        return [0; 3];
    }
    let sidecar = unsafe { super::sidecar_from_snapshot(snapshot) };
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
        if !super::object_init_sidecar_unpublished(ptr) {
            return false;
        }
        let sidecar = super::sidecar_from_snapshot(super::object_aux_snapshot(ptr));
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
            let base = object_frame_record_base(ptr).expect("the sidecar was just initialized");
            crate::builtins::frames::records::init_stateful(
                base,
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
    let snapshot = unsafe { super::object_aux_snapshot(ptr) };
    if snapshot.kind != super::HEADER_AUX_KIND_SIDECAR {
        return [0; 4];
    }
    let sidecar = unsafe { super::sidecar_from_snapshot(snapshot) };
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
) -> u64 {
    unsafe {
        write_sidecar(
            prefix.as_ptr(),
            MoltAuxSidecar::new(0, 0, extended_size, SidecarPlacement::ObjectPrefix),
        )
    }
}

/// Allocate standalone metadata for storage the object allocator cannot extend.
#[inline]
pub(super) fn alloc_aux_sidecar(class: u64, state: i64, extended_size: usize) -> Option<u64> {
    let layout = std::alloc::Layout::new::<MoltAuxSidecar>();
    if crate::resource::charge_allocation(layout.size()).is_err() {
        profile_hit_unchecked(&AUX_SIDECAR_ALLOC_FAILURE_COUNT);
        return None;
    }
    let ptr = unsafe { std::alloc::alloc(layout).cast::<MoltAuxSidecar>() };
    if ptr.is_null() {
        crate::resource::release_allocation(layout.size());
        profile_hit_unchecked(&AUX_SIDECAR_ALLOC_FAILURE_COUNT);
        return None;
    }
    Some(unsafe {
        write_sidecar(
            ptr,
            MoltAuxSidecar::new(class, state, extended_size, SidecarPlacement::Separate),
        )
    })
}

#[inline]
unsafe fn write_sidecar(ptr: *mut MoltAuxSidecar, sidecar: MoltAuxSidecar) -> u64 {
    unsafe { ptr.write(sidecar) };
    profile_hit_unchecked(&AUX_SIDECAR_COUNT);
    profile_hit_bytes_unchecked(&AUX_SIDECAR_BYTES, aux_sidecar_size() as u64);
    ptr.expose_provenance() as u64
}

/// Resolve the address of initialized auxiliary storage.
///
/// # Safety
/// `word` must be the live aux word of a header whose kind is SIDECAR.
#[inline]
pub(crate) unsafe fn aux_sidecar_from_word(word: u64) -> &'static MoltAuxSidecar {
    debug_assert_ne!(word, 0, "SIDECAR aux word must carry a live address");
    let address = usize::try_from(word)
        .expect("runtime-owned sidecar address must fit the active address space");
    unsafe { &*std::ptr::with_exposed_provenance::<MoltAuxSidecar>(address) }
}

/// Retire the initialized sidecar and return its backing-allocation custody.
///
/// The object allocator releases a coallocated prefix together with the body.
///
/// # Safety
/// The owning object must be terminally unreachable, and `word` must not have
/// been freed previously. Object lifetime/RC is the reclamation authority: no
/// independent sidecar references may outlive the object.
#[inline]
pub(super) unsafe fn retire_aux_sidecar(word: u64) -> SidecarPlacement {
    debug_assert_ne!(word, 0);
    unsafe {
        let layout = std::alloc::Layout::new::<MoltAuxSidecar>();
        let address = usize::try_from(word)
            .expect("runtime-owned sidecar address must fit the active address space");
        let ptr = std::ptr::with_exposed_provenance_mut::<MoltAuxSidecar>(address);
        let placement = (*ptr).extent.placement();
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
        if placement == SidecarPlacement::Separate {
            std::alloc::dealloc(ptr.cast::<u8>(), layout);
            crate::resource::release_allocation(layout.size());
        }
        profile_hit_unchecked(&AUX_SIDECAR_FREE_COUNT);
        profile_hit_bytes_unchecked(&AUX_SIDECAR_FREE_BYTES, layout.size() as u64);
        placement
    }
}

#[inline]
pub(crate) const fn aux_sidecar_size() -> usize {
    std::mem::size_of::<MoltAuxSidecar>()
}

const _: () = {
    assert!(std::mem::align_of::<MoltAuxSidecar>() <= molt_codegen_abi::HEADER_ALLOC_ALIGN_BYTES);
    assert!(aux_sidecar_size().is_multiple_of(molt_codegen_abi::HEADER_ALLOC_ALIGN_BYTES));
};

#[cfg(test)]
mod tests {
    #[test]
    fn active_await_owner_survives_subscription_removal_and_retires_once() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            use crate::{dec_ref_bits, inc_ref_bits};
            let child = crate::task_new_for_pending_invocation(py, 1, 0, crate::TASK_KIND_FUTURE);
            let child_ptr = crate::obj_from_bits(child).as_ptr().unwrap();
            let refcount =
                || unsafe { (*crate::header_from_obj_ptr(child_ptr)).ref_count_snapshot() };
            let baseline = refcount();
            for clear_first in [false, true] {
                let parent =
                    crate::task_new_for_pending_invocation(py, 1, 0, crate::TASK_KIND_COROUTINE);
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
                crate::TASK_KIND_GENERATOR,
                crate::TASK_KIND_COROUTINE,
                crate::TASK_KIND_FUTURE,
            ] {
                for clear_first in [false, true] {
                    let task = crate::task_new_for_pending_invocation(
                        py,
                        1,
                        crate::GEN_CONTROL_SIZE as u64,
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

    #[test]
    #[cfg(target_pointer_width = "32")]
    #[should_panic(expected = "runtime-owned sidecar address must fit")]
    fn corrupted_sidecar_word_cannot_alias_a_low_address() {
        let malformed = u64::from(u32::MAX) + 1;
        let _ = unsafe { super::aux_sidecar_from_word(malformed) };
    }
}
