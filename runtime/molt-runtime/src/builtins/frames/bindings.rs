//! Binding storage of Python activations and the frame-object state that
//! observes it.
//!
//! A synchronous Python activation's *homes* own its bindings: two words per
//! code slot, a storage kind and its bits (`molt_codegen_abi::FRAME_HOME_*`),
//! indexed by the code object's localsplus layout ([`code_slots`]):
//! * `PLAIN` owns one reference to the bound object and `RAW_INT` holds an
//!   integer with no reference; either is a CPython plain local;
//! * `CELL` owns a reference to the frame's cell of a variable that closures
//!   capture (or of a free variable); the binding is the cell's contents;
//! * `PRIVATE_CELL` owns a reference to a cell the compiler keeps for a plain
//!   local; the binding is its contents, with plain-local proxy semantics;
//! * `UNBOUND` holds nothing.
//!
//! The homes of an optimized code object's synchronous activation are part of
//! its frame record ([`super::records`]): they follow the record's header in
//! the thread's frame arena, unbound, and go back with it at the frame's exit.
//! A compiled synchronous function pushes that record inline; the runtime
//! links every other frame, sized by its code slot's [`FramePlan`]. The
//! record's base is the homes base compiled code addresses. Compiled code owns
//! nothing a home holds: a store hands its operand's reference to the home,
//! publishes the new pair, then releases the displaced reference (CPython's
//! STORE_FAST); `del` releases it; a read borrows it while no write can
//! intervene, otherwise it reads the home again; a PEP 709 comprehension takes
//! the enclosing binding out and stores it back.
//!
//! A stateful activation (generator, coroutine) keeps its bindings in its task
//! payload, which `activation.rs` projects through the compiler's registered
//! layout.
//!
//! An observer (traceback capture, `sys._getframe`, `gi_frame`, `locals()`)
//! never copies bindings eagerly. It shares the activation's `FRAME_BINDINGS`
//! payload, the state of CPython's frame object:
//! * live over homes: it reads and writes the running frame's homes. Any
//!   thread holding the runtime GIL may do so; the owning thread touches its
//!   homes only while it holds the GIL too;
//! * live over an activation: it reads and writes the task payload;
//! * retired: it owns every binding in its own slot pairs.
//!
//! The payload also owns what only the frame object owns: before PEP 667 the
//! activation's one `f_locals` dict, afterwards the extra locals a proxy
//! wrote, and from 3.14 the plain values proxy writes displaced (CPython's
//! overwritten fast locals).
//!
//! An exiting activation is unlinked first, so every finalizer its releases
//! run sees the caller as the executing frame. A payload an observer shares
//! then takes the bindings over (CPython's `take_ownership`); otherwise they
//! are released in the target's clear order, after an unshared 3.13+ frame
//! object's own extra locals and overwritten values. The homes stay reserved
//! until those releases finish. Runtime teardown exits every abandoned entry
//! the same way. A retired payload releases its bindings when `frame.clear()`
//! runs (CPython `frame_tp_clear` order) or when it dies (`frame_dealloc`
//! order); the two orders differ.

use crate::BuiltinExc;
use molt_codegen_abi::{
    FrameBindingField, FrameBindingHome, FrameBindingSource, FrameBindingState,
    FrameBindingsPayload, FrameHeaderField, FrameHomeKind, FramePlanWord, FramePolicyBits,
    FramePolicyFlag,
};
use molt_obj_model::MoltObject;
use molt_obj_model::python_version::{PythonVersionInfo, TargetPythonFeature};

use super::locations::LocationId;
use super::records;
use crate::builtins::exceptions::raise_key_error_with_key;
use crate::object::HEADER_FLAG_IMMORTAL;
use crate::object::cells::{cell_detach_value, cell_ptr_from_bits, cell_value_bits};
use crate::object::code_layout::{CodeNameId, CodeSlotRole, code_slots, project_code_slots};
use crate::object::layout::{CO_OPTIMIZED, code_flags};
use crate::{
    MoltHeader, PyToken, TYPE_ID_DICT, TYPE_ID_FRAME_BINDINGS, alloc_dict_with_pairs, alloc_object,
    dec_ref_bits, dict_del_in_place, dict_set_in_place, exception_pending, header_from_obj_ptr,
    inc_ref_bits, is_missing_bits, missing_bits, obj_from_bits, object_mark_has_ptrs,
    object_type_id, raise_exception,
};

/// The target's frame-object semantics. Derived once per compiled code object
/// (`CompiledCodeSlot`) for its activations, and once per payload at its first
/// observation; never re-read from the target version at a call.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct FramePolicy(FramePolicyBits);

impl FramePolicy {
    fn for_target(target: PythonVersionInfo) -> Self {
        use FramePolicyFlag::*;
        let mut policy = FramePolicyBits::default();
        if target.at_least(3, 13) {
            policy = policy.with(Pep667).with(UnlinksGeneratorCaller);
        }
        for (feature, flag) in [
            (TargetPythonFeature::FrameClearDescending, Descending),
            (TargetPythonFeature::FrameKeepsHistory, KeepsHistory),
            (
                TargetPythonFeature::FrameReleasesUnstarted,
                ReleasesUnstarted,
            ),
        ] {
            if target.has(feature) {
                policy = policy.with(flag);
            }
        }
        if target.at_least(3, 15) {
            policy = policy.with(ClearMessage315);
        }
        Self(policy)
    }

    /// Reads the runtime target version: code publication and first
    /// observation of code without a compiled slot only, never a call.
    pub(crate) fn of_runtime(py: &PyToken<'_>) -> Self {
        Self::for_target(crate::object::ops_sys::runtime_target_python_info(
            crate::runtime_state(py),
        ))
    }

    pub(crate) fn pep667(self) -> bool {
        self.0.contains(FramePolicyFlag::Pep667)
    }

    pub(super) fn keeps_generator_caller(self) -> bool {
        !self.0.contains(FramePolicyFlag::UnlinksGeneratorCaller)
    }

    pub(super) fn reject_suspended_clear(self, py: &PyToken<'_>) -> Result<(), ()> {
        let message = if self.0.contains(FramePolicyFlag::ClearMessage315) {
            "cannot clear an suspended frame"
        } else {
            "cannot clear a suspended frame"
        };
        raise_exception::<u64>(py, BuiltinExc::RuntimeError, message);
        Err(())
    }

    pub(crate) fn descending(self) -> bool {
        self.0.contains(FramePolicyFlag::Descending)
    }

    fn keeps_history(self) -> bool {
        self.0.contains(FramePolicyFlag::KeepsHistory)
    }

    pub(crate) fn releases_unstarted(self) -> bool {
        self.0.contains(FramePolicyFlag::ReleasesUnstarted)
    }

    /// Visit `count` slot indices in this target's frame-clear order.
    pub(crate) fn for_each_slot(self, count: usize, visit: impl FnMut(usize)) {
        if self.descending() {
            (0..count).rev().for_each(visit);
        } else {
            (0..count).for_each(visit);
        }
    }
}

/// What a compiled code slot's synchronous activations take at frame entry,
/// derived once when the slot is published. Only an optimized code object
/// (CPython `CO_OPTIMIZED`) keeps its bindings in homes, one per localsplus
/// slot, even when it has none; a module body binds a namespace instead. The
/// default plan (an unpublished slot) takes nothing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct FramePlan {
    pub(crate) optimized: bool,
    pub(crate) homes: u32,
    pub(crate) policy: FramePolicy,
}

impl FramePlan {
    /// The plan of `code_bits` on this runtime's target. `Err`: the code
    /// object's slot layout is malformed.
    pub(crate) fn for_code(py: &PyToken<'_>, code_bits: u64) -> Result<Self, &'static str> {
        let Some(code_ptr) = obj_from_bits(code_bits).as_ptr() else {
            return Err("frame plan requires a code object");
        };
        let optimized = unsafe { code_flags(code_ptr) } & CO_OPTIMIZED != 0;
        let homes = if optimized {
            let count = unsafe { code_slots(py, code_ptr) }?.names.len();
            u32::try_from(count).map_err(|_| "code object has too many frame slots")?
        } else {
            0
        };
        Ok(Self {
            optimized,
            homes,
            policy: FramePolicy::of_runtime(py),
        })
    }

    pub(crate) fn bits(self) -> u64 {
        if self.optimized {
            FramePlanWord::pack(self.homes, self.policy.0).word()
        } else {
            0
        }
    }

    pub(crate) fn from_bits(bits: u64) -> Self {
        let plan = FramePlanWord::from_word(bits).expect("registered frame plan encoding");
        Self {
            optimized: plan.optimized(),
            homes: plan.homes(),
            policy: FramePolicy(plan.policy()),
        }
    }
}

/// Which of CPython's frame-object release paths runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FrameRelease {
    /// `frame.clear()` and cycle collection (`frame_tp_clear`), and an
    /// exiting frame whose unshared frame object dies first
    /// (`frame_dealloc`, then `_PyFrame_ClearLocals`).
    Clear,
    /// A frame object's destruction after it took over the bindings
    /// (`frame_dealloc` of a frame it owns).
    Destroy,
}

/// One part of what a frame object releases.
#[derive(Clone, Copy)]
enum FramePart {
    /// Every code slot, in the target's clear order.
    Slots,
    /// Before PEP 667 the `f_locals` dict, afterwards the extra locals.
    Locals,
    /// The overwritten values, newest first (3.14).
    History,
}

impl FrameRelease {
    fn parts(self, policy: FramePolicy) -> &'static [FramePart] {
        use FramePart::{History, Locals, Slots};
        match (self, policy.pep667()) {
            (Self::Clear, false) => &[Slots, Locals],
            (Self::Clear, true) => &[Locals, History, Slots],
            (Self::Destroy, false) => &[Locals, Slots],
            (Self::Destroy, true) => &[Slots, Locals, History],
        }
    }
}

#[inline]
fn word(ptr: *mut u8, field: FrameBindingField) -> *mut u64 {
    ptr.wrapping_add(field.byte_offset()).cast()
}

#[inline]
fn retired_slot(ptr: *mut u8, slot: usize) -> *mut FrameBindingHome {
    FrameBindingsPayload::homes(ptr).wrapping_add(slot)
}

/// Whether the frame object keeps `bits` when a 3.14 proxy write displaces
/// it: every heap object that is not immortal.
fn history_keeps(bits: u64) -> bool {
    obj_from_bits(bits)
        .as_ptr()
        .is_some_and(|ptr| unsafe { !(*header_from_obj_ptr(ptr)).has_flag(HEADER_FLAG_IMMORTAL) })
}

/// One frame entry's binding homes and its observers' payload.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct FrameBindings {
    /// Owned `FRAME_BINDINGS` payload of a synchronous frame, zero until an
    /// observer asks for one; the captured payload of a traceback frame. A
    /// stateful frame's payload belongs to its task.
    pub(crate) payload_bits: u64,
    /// An optimized synchronous activation: its bindings are its homes.
    optimized: bool,
    /// The frame record's base, where its homes begin and below which its
    /// location word sits; zero for a copy that owns no record.
    homes: usize,
    home_count: u32,
    /// A cold spliced record borrows its activation's identity word for this
    /// bracket. Its caller owns that word across yields and exception edges.
    splice_slot: usize,
    policy: FramePolicy,
}

impl FrameBindings {
    /// The frame of a traceback payload or a frame view: no homes, the
    /// captured payload.
    pub(crate) fn captured(payload_bits: u64) -> Self {
        Self {
            payload_bits,
            optimized: obj_from_bits(payload_bits)
                .as_ptr()
                .is_some_and(|ptr| state_of(ptr).optimized()),
            ..Self::default()
        }
    }

    /// The bindings of a frame of `plan` whose record's base is `base`. The
    /// record owns the homes and the location word.
    pub(crate) fn over(plan: FramePlan, base: usize) -> Self {
        Self {
            optimized: plan.optimized,
            policy: plan.policy,
            homes: base,
            home_count: plan.homes,
            ..Self::default()
        }
    }

    pub(super) fn set_splice_slot(&mut self, slot: usize) {
        self.splice_slot = slot;
    }

    pub(crate) fn has_python_bindings(self) -> bool {
        self.optimized
    }

    pub(super) fn writable_home_count(self) -> usize {
        if self.optimized {
            self.home_count as usize
        } else {
            0
        }
    }

    pub(crate) fn location_address(self) -> usize {
        self.homes
            .checked_add_signed(FrameHeaderField::Location.offset() as isize)
            .unwrap_or(0)
    }

    pub(crate) fn location(self) -> LocationId {
        if self.homes != 0 {
            LocationId::from_word(unsafe { *(self.location_address() as *const u64) })
        } else if let Some(ptr) = obj_from_bits(self.payload_bits).as_ptr() {
            payload_location(ptr)
        } else {
            LocationId::ABSENT
        }
    }

    pub(crate) fn set_location(self, location: LocationId) {
        if self.homes != 0 {
            unsafe { *(self.location_address() as *mut u64) = location.word() }
        }
    }
}

/// Why a frame's payload could not be attached. A traceback capture that
/// meets one is abandoned whole: the raise keeps its original exception.
#[derive(Debug)]
pub(crate) enum ObserveError {
    Layout(&'static str),
    Allocation,
}

impl ObserveError {
    /// Report on behalf of an observer that is not itself recording a raise.
    pub(crate) fn raise(self, py: &PyToken<'_>) {
        match self {
            Self::Layout(message) => {
                if !exception_pending(py) {
                    raise_exception::<u64>(py, BuiltinExc::SystemError, message);
                }
            }
            Self::Allocation => crate::record_memory_error_without_allocation(py),
        }
    }
}

/// Bind each home of the optimized frame `record` to its slot's value in the tuple `values_bits`. A cell or free slot takes the
/// cell itself, and a local that compiled code keeps in a cell does too. The
/// missing sentinel leaves its slot unbound. A record that the arena linked
/// without homes binds nothing.
pub(super) fn bind_slots(
    py: &PyToken<'_>,
    record: records::FrameRecord,
    values_bits: u64,
) -> Result<(), &'static str> {
    let homes = record.bindings().writable_home_count();
    if homes == 0 {
        return Ok(());
    }
    let code = obj_from_bits(record.code_bits())
        .as_ptr()
        .ok_or("a frame's bindings require a code object")?;
    let mut roles = vec![CodeSlotRole::Local; homes];
    let slots = unsafe {
        project_code_slots(py, code, |slot, role| {
            if let Some(entry) = roles.get_mut(slot) {
                *entry = role;
            }
        })
    }?;
    let base = record.base() as *mut FrameBindingHome;
    let mut displaced = Vec::with_capacity(homes);
    let bound = obj_from_bits(values_bits)
        .as_ptr()
        .filter(|&ptr| unsafe { object_type_id(ptr) } == crate::TYPE_ID_TUPLE)
        .and_then(|ptr| unsafe {
            crate::object::seq_access::with_immutable_tuple_slice(ptr, |values| {
                if values.len() != homes || slots.names.len() != homes {
                    return Err("a frame's values disagree with its code slots");
                }
                for (slot, (&value, role)) in values.iter().zip(&roles).enumerate() {
                    let next = match (role, cell_ptr_from_bits(value).is_some()) {
                        _ if is_missing_bits(py, value) => FrameBindingHome::UNBOUND,
                        (CodeSlotRole::Local, false) => {
                            FrameBindingHome::new(FrameHomeKind::Plain, value)
                        }
                        (CodeSlotRole::Local, true) => {
                            FrameBindingHome::new(FrameHomeKind::PrivateCell, value)
                        }
                        (_, true) => FrameBindingHome::new(FrameHomeKind::Cell, value),
                        (_, false) => return Err("a cell slot requires a cell"),
                    };
                    if next.holds_reference() {
                        inc_ref_bits(py, value);
                    }
                    let previous = base.add(slot).replace(next);
                    if previous.holds_reference() {
                        displaced.push(previous.bits);
                    }
                }
                Ok(())
            })
        })
        .ok_or("a frame's values are not a tuple")
        .flatten();
    // A release can run code that observes the frame, so it comes last.
    for bits in displaced {
        dec_ref_bits(py, bits);
    }
    bound
}

fn code_slot_count(py: &PyToken<'_>, code_bits: u64) -> Result<usize, ObserveError> {
    let Some(code_ptr) = obj_from_bits(code_bits).as_ptr() else {
        return Ok(0);
    };
    unsafe { code_slots(py, code_ptr) }
        .map(|slots| slots.names.len())
        .map_err(ObserveError::Layout)
}

/// A payload over `source` for an activation of `code_bits`, owned by the
/// caller, every slot pair unbound.
fn alloc_payload(
    py: &PyToken<'_>,
    code_bits: u64,
    count: usize,
    state: FrameBindingState,
    source: u64,
) -> Result<u64, ObserveError> {
    let size = FrameBindingsPayload::byte_len(count)
        .and_then(|bytes| bytes.checked_add(std::mem::size_of::<MoltHeader>()))
        .ok_or(ObserveError::Allocation)?;
    let ptr = alloc_object(py, size, TYPE_ID_FRAME_BINDINGS);
    if ptr.is_null() {
        return Err(ObserveError::Allocation);
    }
    unsafe {
        inc_ref_bits(py, code_bits);
        *word(ptr, FrameBindingField::Code) = code_bits;
        FrameBindingsPayload::state_slot(ptr).write(state);
        *word(ptr, FrameBindingField::Count) = count as u64;
        *word(ptr, FrameBindingField::Source) = source;
        *word(ptr, FrameBindingField::Locals) = 0;
        *word(ptr, FrameBindingField::History) = 0;
        *word(ptr, FrameBindingField::IdentityOwners) = 1;
        *word(ptr, FrameBindingField::FrameObject) = 0;
        *word(ptr, FrameBindingField::Back) = 0;
        *word(ptr, FrameBindingField::LocationPointer) = 0;
        *word(ptr, FrameBindingField::LocationFrozen) = LocationId::ABSENT.word();
        std::ptr::write_bytes(FrameBindingsPayload::homes(ptr), 0, count);
        object_mark_has_ptrs(py, ptr);
    }
    Ok(MoltObject::from_ptr(ptr).bits())
}

/// A C-created frame owns retired, initially unbound homes when its code
/// claims optimized storage. It never enters the live frame chain.
pub(super) fn inspection_bindings(
    py: &PyToken<'_>,
    code_bits: u64,
    optimized: bool,
) -> Result<u64, ObserveError> {
    let count = if optimized {
        code_slot_count(py, code_bits)?
    } else {
        0
    };
    let state = FrameBindingState::new(
        FrameBindingSource::Retired,
        optimized,
        FramePolicy::of_runtime(py).0,
    );
    alloc_payload(py, code_bits, count, state, 0)
}

/// A traceback from a delayed operation owns its frozen location. It
/// retains no reference to the activation that created the binding.
pub(super) fn frozen_location_payload(
    py: &PyToken<'_>,
    code: u64,
    location: LocationId,
) -> Result<u64, ObserveError> {
    let payload = inspection_bindings(py, code, false)?;
    let ptr = obj_from_bits(payload)
        .as_ptr()
        .expect("allocated frame bindings");
    unsafe {
        *word(ptr, FrameBindingField::LocationFrozen) = location.word();
    }
    Ok(payload)
}

/// The payload of the Python frame `index` records above the outermost.
#[cfg(test)]
pub(crate) fn frame_bindings_observe(py: &PyToken<'_>, index: usize) -> Result<u64, ObserveError> {
    records::at(index).map_or(Ok(0), |record| frame_record_observe(py, record))
}

/// The payload of the linked frame `record`, attaching one on first
/// observation. Borrowed: a synchronous frame's record owns it, a stateful
/// frame's task does. `Ok(0)`: the frame has no optimized Python bindings (a
/// runtime context, a module body). Attaching allocates and can run
/// finalizers; those run in frames above `record` and cannot pop it. A record
/// that a reentrant finalizer observed first keeps its payload and the fresh
/// one is dropped.
pub(crate) fn frame_record_observe(
    py: &PyToken<'_>,
    record: records::FrameRecord,
) -> Result<u64, ObserveError> {
    observe_record_while(py, record, || true)
}

/// The caller holds the captured code and task across allocation. A remote
/// record may disappear during that allocation; revalidate its selection
/// before reading or publishing through the borrowed address again.
pub(super) fn observe_record_while(
    py: &PyToken<'_>,
    record: records::FrameRecord,
    selected: impl Fn() -> bool,
) -> Result<u64, ObserveError> {
    let (code_bits, activation_bits) = (record.code_bits(), record.activation_bits());
    if let Some(task) = obj_from_bits(activation_bits).as_ptr() {
        // The task owns its frame's payload; the record reads it there.
        return attach_activation_while(py, task, true, selected);
    }
    // An observed frame answers from its record alone.
    if code_bits == 0 || record.observer() != 0 {
        return Ok(record.observer());
    }
    let bindings = record.bindings();
    let count = if bindings.optimized {
        code_slot_count(py, code_bits)?
    } else {
        0
    };
    if count != bindings.home_count as usize {
        return Err(ObserveError::Layout(
            "frame binding homes do not match the code layout",
        ));
    }
    // The record's plan holds a policy only for the homes it releases: a class
    // body, a module body and a frame without a plan have none. The frame
    // object of each of them still follows the target.
    let policy = FramePolicy::of_runtime(py);
    let payload = alloc_payload(
        py,
        code_bits,
        count,
        FrameBindingState::new(FrameBindingSource::LiveHomes, bindings.optimized, policy.0),
        bindings.homes as u64,
    )?;
    if !selected() {
        dec_ref_bits(py, payload);
        return Ok(0);
    }
    unsafe {
        *word(
            obj_from_bits(payload).as_ptr().unwrap(),
            FrameBindingField::LocationPointer,
        ) = bindings.location_address() as u64;
    }
    // Allocation can run a finalizer that observed this frame first.
    if record.attach_observer(payload) {
        if bindings.splice_slot != 0 {
            let slot = bindings.splice_slot as *mut u64;
            debug_assert_eq!(unsafe { *slot }, 0);
            inc_ref_bits(py, payload);
            // The splice slot owns the activation pin across all brackets.
            unsafe { slot.write(payload) };
        }
        Ok(payload)
    } else {
        let existing = record.observer();
        dec_ref_bits(py, payload);
        Ok(existing)
    }
}

/// The payload of a stateful activation, attached to its task on first
/// observation. Borrowed from the task. `Ok(0)`: a runtime-native task has no
/// Python frame, and a finished activation seen from outside (`gi_frame`)
/// reports none. An `executing` activation's frame, on this thread's stack,
/// keeps its bindings until it exits, whatever its completion flags say.
pub(crate) fn frame_bindings_attach_activation(
    py: &PyToken<'_>,
    task: *mut u8,
    executing: bool,
) -> Result<u64, ObserveError> {
    attach_activation_while(py, task, executing, || true)
}

fn attach_activation_while(
    py: &PyToken<'_>,
    task: *mut u8,
    executing: bool,
    selected: impl Fn() -> bool,
) -> Result<u64, ObserveError> {
    if !executing && unsafe { super::activation::activation_finished(task) } {
        return Ok(0);
    }
    let existing = crate::object::aux_header::object_frame_bindings_bits(task);
    if existing != 0 {
        return Ok(existing);
    }
    let code_bits = crate::object::aux_header::object_frame_code_bits(task);
    if code_bits == 0 {
        return Ok(0);
    }
    let count = code_slot_count(py, code_bits)?;
    let policy = frame_policy_for_code(py, code_bits);
    let payload = alloc_payload(
        py,
        code_bits,
        count,
        FrameBindingState::new(FrameBindingSource::LiveActivation, true, policy.0),
        crate::provenance::abi::expose_address(task),
    )?;
    if !selected() || (!executing && unsafe { super::activation::activation_finished(task) }) {
        dec_ref_bits(py, payload);
        return Ok(0);
    }
    let ptr = obj_from_bits(payload).as_ptr().unwrap();
    // A live activation's payload reads its task's persistent record
    // (`payload_location`), running or suspended.
    unsafe {
        *word(ptr, FrameBindingField::LocationPointer) = 0;
        *word(ptr, FrameBindingField::LocationFrozen) =
            crate::object::aux_header::object_frame_location(task);
    }
    // Allocation can run a finalizer that observed the same activation.
    let installed =
        unsafe { crate::object::aux_header::object_install_frame_bindings(task, payload) };
    if installed == payload {
        Ok(payload)
    } else {
        dec_ref_bits(py, payload);
        Ok(installed)
    }
}

/// The frame policy of an activation of `code_bits`: its compiled code slot's,
/// or the runtime target's for code that no compiled slot publishes.
pub(crate) fn frame_policy_for_code(py: &PyToken<'_>, code_bits: u64) -> FramePolicy {
    super::compiled_slot_for_code(code_bits)
        .and_then(|slot| {
            crate::runtime_state(py)
                .code_slots
                .get()
                .and_then(|slots| slots.get(usize::try_from(slot).ok()?))
                .map(|slot| slot.frame_plan())
                .filter(|plan| plan.optimized)
                .map(|plan| plan.policy)
        })
        .unwrap_or_else(|| FramePolicy::of_runtime(py))
}

/// Report bindings that held an invalid kind: malformed transport, never an
/// unbound slot. An exception already pending wins.
fn report_malformed(py: &PyToken<'_>) {
    if !exception_pending(py) {
        raise_exception::<u64>(
            py,
            BuiltinExc::SystemError,
            "frame binding home has an invalid storage kind",
        );
    }
}

fn state_of(ptr: *mut u8) -> FrameBindingState {
    unsafe { FrameBindingsPayload::state_slot(ptr).read() }
}

fn source_of(ptr: *mut u8) -> FrameBindingSource {
    state_of(ptr)
        .source()
        .expect("admitted frame bindings state")
}

pub(crate) fn frame_bindings_policy(ptr: *mut u8) -> FramePolicy {
    FramePolicy(state_of(ptr).policy())
}

fn set_source_state(ptr: *mut u8, source: FrameBindingSource) {
    unsafe {
        let state = FrameBindingsPayload::state_slot(ptr);
        state.write(state.read().with_source(source));
        if !source.is_live() {
            *word(ptr, FrameBindingField::Source) = 0;
        }
    }
}

/// A frame is published only after every allocation succeeds. Allocation can
/// reenter this activation, so the first completed publication wins.
pub(super) fn cached_frame(ptr: *mut u8) -> Option<u64> {
    let bits = unsafe { *word(ptr, FrameBindingField::FrameObject) };
    (bits != 0).then_some(bits)
}

pub(super) fn publish_frame(py: &PyToken<'_>, ptr: *mut u8, fresh: u64) -> u64 {
    if let Some(existing) = cached_frame(ptr) {
        inc_ref_bits(py, existing);
        dec_ref_bits(py, fresh);
        return existing;
    }
    if unsafe { *word(ptr, FrameBindingField::IdentityOwners) } != 0 {
        inc_ref_bits(py, fresh);
        unsafe { *word(ptr, FrameBindingField::FrameObject) = fresh };
    }
    fresh
}

pub(super) fn retain_identity_owner(ptr: *mut u8) {
    unsafe { *word(ptr, FrameBindingField::IdentityOwners) += 1 };
}

/// Transfer the cache's reference when no activation or lazy traceback can
/// ask for the frame again. A materialized traceback already owns its frame.
pub(super) fn release_identity_owner(ptr: *mut u8) -> u64 {
    unsafe {
        let count = word(ptr, FrameBindingField::IdentityOwners);
        if source_of(ptr) == FrameBindingSource::Detached {
            return 0;
        }
        *count = count.read().checked_sub(1).expect("frame identity owner");
        if *count == 0 {
            return word(ptr, FrameBindingField::FrameObject).replace(0);
        }
        0
    }
}

/// The caller of a linked activation is borrowed while the GIL is held.
/// Synchronous records withdraw their location pointer before running exit
/// callbacks. A suspended task has a persistent record with a null caller.
pub(super) fn live_caller(py: &PyToken<'_>, owner: *mut u8) -> Option<records::FrameRecord> {
    let record = match source_of(owner) {
        FrameBindingSource::LiveHomes => records::FrameRecord::from_location_word(unsafe {
            *word(owner, FrameBindingField::LocationPointer)
        })?,
        FrameBindingSource::LiveActivation => {
            let task = crate::provenance::abi::mut_ptr::<u8>(unsafe {
                *word(owner, FrameBindingField::Source)
            })?;
            records::FrameRecord::from_word(crate::object::aux_header::object_frame_record_base(
                task,
            )? as u64)?
        }
        FrameBindingSource::Retired
        | FrameBindingSource::SuspendedSplice
        | FrameBindingSource::Detached => return None,
    };
    std::iter::successors(record.prev(), |record| record.prev())
        .find(|record| record.python_visible(py))
}

pub(super) fn frozen_back(ptr: *mut u8) -> u64 {
    unsafe { *word(ptr, FrameBindingField::Back) }
}

/// Take the last live caller before this observed activation relinquishes its
/// record. A later traceback can then materialize the frame independently of
/// its own, possibly shortened or re-raised, chain.
pub(super) fn freeze_back(py: &PyToken<'_>, ptr: *mut u8) {
    if shared(ptr) && frozen_back(ptr) == 0 {
        crate::builtins::exceptions::with_saved_raised_exception(py, || {
            match super::frame_at_depth(py, 0) {
                Ok(Some(caller)) => unsafe { *word(ptr, FrameBindingField::Back) = caller },
                Ok(None) => {}
                Err(()) => crate::clear_exception(py),
            }
            true
        });
    }
}

/// Whether anything besides the one owner the caller holds shares `ptr`.
pub(crate) fn shared(ptr: *mut u8) -> bool {
    unsafe { !(*header_from_obj_ptr(ptr)).is_uniquely_owned() }
}

/// Take the frame object's extras out of a payload: its locals dict, and its
/// overwritten values, newest last.
unsafe fn take_extras(ptr: *mut u8) -> (u64, Vec<u64>) {
    unsafe {
        let locals = word(ptr, FrameBindingField::Locals).replace(0);
        let history = word(ptr, FrameBindingField::History).replace(0);
        let history = if history == 0 {
            Vec::new()
        } else {
            *Box::from_raw(
                crate::provenance::abi::mut_ptr::<Vec<u64>>(history)
                    .expect("frame binding history word names a runtime allocation"),
            )
        };
        (locals, history)
    }
}

/// Release a frame's slots at `pairs` and its frame object's detached
/// `locals` and `history` in `parts` order, each pair unbound before its
/// object is released. `Err` when a pair held an invalid kind.
unsafe fn release_parts(
    py: &PyToken<'_>,
    parts: &[FramePart],
    policy: FramePolicy,
    pairs: *mut FrameBindingHome,
    count: usize,
    locals: u64,
    history: Vec<u64>,
) -> Result<(), ()> {
    let mut malformed = false;
    let mut history = Some(history);
    for part in parts {
        match part {
            FramePart::Slots => policy.for_each_slot(count, |slot| unsafe {
                let home = pairs.add(slot).replace(FrameBindingHome::UNBOUND);
                if home.holds_reference() {
                    dec_ref_bits(py, home.bits);
                } else if home.kind().is_none() && !home.is_retired_malformed() {
                    malformed = true;
                }
            }),
            FramePart::Locals => dec_ref_bits(py, locals),
            FramePart::History => {
                for bits in history.take().into_iter().flatten().rev() {
                    dec_ref_bits(py, bits);
                }
            }
        }
    }
    // Only a 3.14 frame keeps overwritten values, and it releases them above.
    debug_assert!(history.is_none_or(|history| history.is_empty()));
    if malformed { Err(()) } else { Ok(()) }
}

/// Move a live payload's bindings from `homes` into its own pairs: CPython's
/// frame object taking ownership of an exiting frame's locals. Nothing is
/// retained or released.
unsafe fn retire_homes(
    py: &PyToken<'_>,
    ptr: *mut u8,
    homes: *mut FrameBindingHome,
    count: usize,
    state: FrameBindingSource,
) {
    let mut malformed = false;
    unsafe {
        for slot in 0..count {
            let home = homes.add(slot).replace(FrameBindingHome::UNBOUND);
            let retired = if home.kind().is_some() {
                home
            } else {
                // An invalid kind's bits cannot be trusted as an owner.
                malformed = true;
                FrameBindingHome::RETIRED_MALFORMED
            };
            retired_slot(ptr, slot).write(retired);
        }
    }
    set_source_state(ptr, state);
    if malformed {
        report_malformed(py);
    }
}

/// The previous bracket retired the frame's homes into this same payload.
/// Reattach it to the new record before dropping the old bindings so any
/// finalizer sees the currently executing activation.
pub(super) fn resume_splice(py: &PyToken<'_>, record: records::FrameRecord, bits: u64) {
    let ptr = obj_from_bits(bits)
        .as_ptr()
        .expect("observed splice has a payload");
    let bindings = record.bindings();
    debug_assert_eq!(bindings.home_count as usize, frame_bindings_slot_count(ptr));
    inc_ref_bits(py, bits);
    assert!(record.attach_observer(bits));
    unsafe {
        *word(ptr, FrameBindingField::Source) = bindings.homes as u64;
        *word(ptr, FrameBindingField::LocationPointer) = bindings.location_address() as u64;
        set_source_state(ptr, FrameBindingSource::LiveHomes);
        let released = release_parts(
            py,
            &[FramePart::Slots],
            bindings.policy,
            FrameBindingsPayload::homes(ptr),
            frame_bindings_slot_count(ptr),
            0,
            Vec::new(),
        );
        if released.is_err() {
            report_malformed(py);
        }
    }
}

/// Retire a completed splice's payload. Its frame keeps the caller it left,
/// as CPython's exiting frame object takes `f_back` with its locals, except a
/// generator's terminal frame on a target that unlinks the resumer first
/// (3.13+). A synchronous splice (an inlined call) is never a generator.
pub(super) fn finish_splice(py: &PyToken<'_>, bits: u64) {
    let ptr = obj_from_bits(bits)
        .as_ptr()
        .expect("observed spliced frame");
    set_source_state(ptr, FrameBindingSource::Retired);
    dec_ref_bits(py, release_identity_owner(ptr));
    let stateful = obj_from_bits(unsafe { *word(ptr, FrameBindingField::Code) })
        .as_ptr()
        .is_some_and(|code| unsafe {
            crate::object::layout::code_execution_kind(code)
                != crate::object::layout::CodeExecutionKind::Direct
        });
    if !stateful || frame_bindings_policy(ptr).keeps_generator_caller() {
        freeze_back(py, ptr);
    }
    dec_ref_bits(py, bits);
}

/// The popped frame's bindings leave its homes. A payload an observer shares
/// takes them over. Otherwise the frame object dies first, as CPython's
/// `frame_dealloc` precedes `_PyFrame_ClearLocals`: 3.13+ extra locals, then
/// 3.14 overwritten values newest first, then the slots in the target's
/// clear order; before PEP 667 the slots precede the activation's `f_locals`
/// dict. Runs after the pop, so each finalizer sees the caller; the homes stay
/// reserved until [`FrameBindings::exit`].
pub(crate) fn frame_bindings_exit(py: &PyToken<'_>, bindings: &FrameBindings) {
    if let Some(ptr) = obj_from_bits(bindings.payload_bits).as_ptr() {
        freeze_location(ptr);
        if bindings.splice_slot == 0 {
            dec_ref_bits(py, release_identity_owner(ptr));
            freeze_back(py, ptr);
        }
    }
    let state = if bindings.splice_slot == 0 {
        FrameBindingSource::Retired
    } else {
        FrameBindingSource::SuspendedSplice
    };
    if !bindings.optimized {
        if let Some(ptr) = obj_from_bits(bindings.payload_bits).as_ptr() {
            set_source_state(ptr, state);
        }
        return;
    }
    // Null only when the code has no slots: nothing below reads it then.
    let homes = bindings.homes as *mut FrameBindingHome;
    let count = bindings.home_count as usize;
    let (locals, history) = match obj_from_bits(bindings.payload_bits).as_ptr() {
        Some(ptr) if shared(ptr) => {
            unsafe { retire_homes(py, ptr, homes, count, state) };
            return;
        }
        Some(ptr) => {
            // Only the entry holds the frame object: it owns no binding from
            // here on and dies when the entry drops it.
            set_source_state(ptr, state);
            unsafe { take_extras(ptr) }
        }
        None => (0, Vec::new()),
    };
    let parts = FrameRelease::Clear.parts(bindings.policy);
    if unsafe { release_parts(py, parts, bindings.policy, homes, count, locals, history) }.is_err()
    {
        report_malformed(py);
    }
}

/// A home address compiled code was never lent: malformed ABI input, since a
/// failed lend leaves on its exception edge before any home operation. An
/// exception already pending is kept.
fn unlent_home(py: &PyToken<'_>) -> u64 {
    if !exception_pending(py) {
        raise_exception::<u64>(
            py,
            BuiltinExc::SystemError,
            "compiled frame used a binding home it was never lent",
        );
    }
    MoltObject::none().bits()
}

/// A compiled read of a plain binding whose home does not hold a boxed
/// object (`frame_home_load`'s slow path; backends read `PLAIN` inline).
/// Returns the binding borrowed from its home: an unbound slot reads as the
/// missing sentinel; a raw integer is boxed into the home first, so the
/// result borrows the home's own reference. `home` is the slot's address in
/// the frame's record. A failed boxing leaves its exception
/// pending and the home unchanged; a cell or invalid kind raises
/// `SystemError`.
pub(crate) fn molt_frame_home_load_attached_body(_py: &crate::PyToken<'_>, home: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        let Some(pair) =
            crate::provenance::abi::mut_ptr::<FrameBindingHome>(home).filter(|p| !p.is_null())
        else {
            return unlent_home(py);
        };
        unsafe { plain_home_value(py, pair) }.unwrap_or_else(|()| missing_bits(py))
    })
}

/// Borrow the plain binding from its persistent owner. Every raw-home
/// observation publishes the first box into this pair, including observations
/// of retired frame storage; subsequent observations retain or move that same
/// object. Boxing failure preserves the raw binding and the pending exception.
///
/// `pair` must address a live home reserved by its activation or a pair in an
/// owned retired payload, under the GIL. Detached payloads have no pair. Integer
/// boxing allocates a non-cyclic BigInt without calling Python or releasing the
/// GIL, so publication cannot race a rebinding, retirement or clear.
unsafe fn plain_home_value(py: &PyToken<'_>, pair: *mut FrameBindingHome) -> Result<u64, ()> {
    let home = unsafe { pair.read() };
    match home.kind() {
        Some(FrameHomeKind::Plain) => Ok(home.bits),
        Some(FrameHomeKind::Unbound) => Ok(missing_bits(py)),
        Some(FrameHomeKind::RawInt) => {
            // Do not mint and then discard an owner under an earlier error.
            if exception_pending(py) {
                return Err(());
            }
            let boxed = crate::int_bits_from_i64(py, home.bits as i64);
            if exception_pending(py) {
                return Err(());
            }
            unsafe {
                pair.write(FrameBindingHome::new(FrameHomeKind::Plain, boxed));
            }
            Ok(boxed)
        }
        _ => invalid(py, "frame binding home holds no plain binding"),
    }
}

/// Move a binding out of its home (`frame_home_take`): the home becomes
/// unbound and the caller owns what it held, an object or a cell, a boxed raw
/// integer, or the missing sentinel for an unbound slot. PEP 709's save of an
/// enclosing binding, which a store puts back. A failed boxing leaves its
/// exception pending and the home unchanged.
pub(crate) fn molt_frame_home_take_attached_body(_py: &crate::PyToken<'_>, home: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        let Some(pair) =
            crate::provenance::abi::mut_ptr::<FrameBindingHome>(home).filter(|p| !p.is_null())
        else {
            return unlent_home(py);
        };
        let missing = missing_bits(py);
        let home = unsafe { pair.read() };
        let taken = match home.kind() {
            Some(FrameHomeKind::Plain | FrameHomeKind::Cell | FrameHomeKind::PrivateCell) => {
                home.bits
            }
            Some(FrameHomeKind::Unbound) => return missing,
            Some(FrameHomeKind::RawInt) => {
                let Ok(boxed) = (unsafe { plain_home_value(py, pair) }) else {
                    return missing;
                };
                boxed
            }
            None => {
                report_malformed(py);
                return missing;
            }
        };
        unsafe { pair.write(FrameBindingHome::UNBOUND) };
        taken
    })
}

/// Argument zero of the executing synchronous frame, for zero-argument
/// `super()`: the current binding of its first code slot, owned (a cell
/// slot's contents), as CPython reads `localsplus[0]`. Nothing else owns a
/// copy, so a rebinding or a proxy write is what `super()` sees. `Ok(None)`:
/// the slot is unbound (`arg[0] deleted`). `Err`: an exception is pending.
pub(crate) fn frame_argument_zero(py: &PyToken<'_>) -> Result<Option<u64>, ()> {
    let home = records::top()
        .map(records::FrameRecord::bindings)
        .filter(|bindings| bindings.optimized && bindings.home_count > 0)
        .map(|bindings| bindings.homes as *mut FrameBindingHome);
    let Some(pair) = home else {
        return invalid(py, "super(): the executing frame has no argument-zero home");
    };
    let home = unsafe { pair.read() };
    let value = match home.kind() {
        Some(FrameHomeKind::Unbound) => return Ok(None),
        Some(FrameHomeKind::Plain | FrameHomeKind::RawInt) => {
            unsafe { plain_home_value(py, pair) }?
        }
        Some(FrameHomeKind::Cell | FrameHomeKind::PrivateCell) => {
            match cell_ptr_from_bits(home.bits) {
                Some(cell) => unsafe { cell_value_bits(cell) },
                None => return invalid(py, "frame cell slot does not hold a cell"),
            }
        }
        None => return invalid(py, "frame binding home has an invalid storage kind"),
    };
    if is_missing_bits(py, value) {
        return Ok(None);
    }
    inc_ref_bits(py, value);
    Ok(Some(value))
}

/// The `__class__` cell of a synchronous frame, borrowed from its home, for
/// zero-argument `super()`: the home of the code's `__class__` free variable,
/// as CPython's `super_init_without_args` scans `co_localsplusnames` for a
/// free `__class__`. `None`: the code has no such free variable, or its home
/// holds no cell.
pub(crate) fn frame_class_cell(bindings: &FrameBindings, code_bits: u64) -> Option<u64> {
    if !bindings.optimized {
        return None;
    }
    let code = obj_from_bits(code_bits).as_ptr()?;
    let (position, free) =
        unsafe { crate::object::code_layout::code_free_variable(code, crate::NameId::DunderClass) }
            .ok()
            .flatten()?;
    // Free variables take the last slots of the localsplus layout.
    let slot = (bindings.home_count as usize).checked_sub(free)? + position;
    let pair = unsafe { (bindings.homes as *mut FrameBindingHome).add(slot) };
    let home = unsafe { pair.read() };
    (home.kind() == Some(FrameHomeKind::Cell) && cell_ptr_from_bits(home.bits).is_some())
        .then_some(home.bits)
}

/// Code slots' current bindings, as an observer sees them.
pub(crate) struct FrameBindingItems<'a, 'py> {
    py: &'a PyToken<'py>,
    /// Owned name and value edges in slot order; `None` is an unbound slot.
    pub(crate) slots: Vec<(u64, Option<u64>)>,
    /// Owned extra-locals dict of a PEP 667 frame, or zero.
    extra: u64,
}

impl FrameBindingItems<'_, '_> {
    pub(crate) fn bound(&self) -> impl Iterator<Item = (u64, u64)> + '_ {
        self.slots
            .iter()
            .filter_map(|&(name, value)| value.map(|value| (name, value)))
    }

    /// Record one slot, retaining its name and value.
    fn push(&mut self, name: u64, value: Option<u64>) {
        inc_ref_bits(self.py, name);
        if let Some(value) = value {
            inc_ref_bits(self.py, value);
        }
        self.slots.push((name, value));
    }
}

impl Drop for FrameBindingItems<'_, '_> {
    fn drop(&mut self) {
        for (name, value) in self.slots.drain(..) {
            dec_ref_bits(self.py, name);
            if let Some(bits) = value {
                dec_ref_bits(self.py, bits);
            }
        }
        if self.extra != 0 {
            dec_ref_bits(self.py, std::mem::take(&mut self.extra));
        }
    }
}

fn invalid<T>(py: &PyToken<'_>, message: &'static str) -> Result<T, ()> {
    if !exception_pending(py) {
        raise_exception::<u64>(py, BuiltinExc::SystemError, message);
    }
    Err(())
}

/// Check a payload reference before reading any payload word. A frame
/// object's, a proxy's or a traceback's typed field is the only way to reach
/// one, but the extent is checked at every fallible entry regardless.
pub(crate) fn frame_bindings_ptr(py: &PyToken<'_>, payload_bits: u64) -> Result<*mut u8, ()> {
    let Some(ptr) = obj_from_bits(payload_bits).as_ptr() else {
        return invalid(py, "frame bindings reference is not an object");
    };
    unsafe {
        if object_type_id(ptr) != TYPE_ID_FRAME_BINDINGS {
            return invalid(py, "frame bindings reference has the wrong type");
        }
        let size = crate::object::object_payload_size(ptr);
        if size < FrameBindingsPayload::HOME_OFFSET {
            return invalid(py, "frame bindings prefix lies outside its object");
        }
        let count = usize::try_from(*word(ptr, FrameBindingField::Count)).ok();
        let required = count.and_then(FrameBindingsPayload::byte_len);
        if required.is_none_or(|bytes| bytes > size) || !state_of(ptr).is_valid() {
            return invalid(py, "invalid frame bindings extent or state");
        }
    }
    Ok(ptr)
}

/// Whether the target observes this payload's frame through a PEP 667 proxy.
pub(crate) fn frame_bindings_pep667(ptr: *mut u8) -> bool {
    frame_bindings_policy(ptr).pep667()
}

pub(crate) fn payload_location(ptr: *mut u8) -> LocationId {
    unsafe {
        let address = *word(ptr, FrameBindingField::LocationPointer);
        if address != 0 {
            LocationId::from_word(*(address as *const u64))
        } else if source_of(ptr) == FrameBindingSource::LiveActivation {
            let task = *word(ptr, FrameBindingField::Source) as *mut u8;
            LocationId::from_word(crate::object::aux_header::object_frame_location(task))
        } else {
            LocationId::from_word(*word(ptr, FrameBindingField::LocationFrozen))
        }
    }
}

pub(crate) fn freeze_location(ptr: *mut u8) {
    let location = payload_location(ptr);
    unsafe {
        *word(ptr, FrameBindingField::LocationFrozen) = location.word();
        *word(ptr, FrameBindingField::LocationPointer) = 0;
    }
}

pub(crate) fn payload_code(ptr: *mut u8) -> u64 {
    unsafe { *word(ptr, FrameBindingField::Code) }
}

/// The slot pairs a payload reads: the running frame's homes while live over
/// them, its own once retired. `None` for a stateful activation's live
/// bindings (`activation.rs` projects them) and once detached.
unsafe fn binding_homes(ptr: *mut u8) -> Option<*mut FrameBindingHome> {
    unsafe {
        let source = source_of(ptr);
        if source == FrameBindingSource::LiveHomes {
            Some(
                crate::provenance::abi::mut_ptr::<FrameBindingHome>(*word(
                    ptr,
                    FrameBindingField::Source,
                ))
                .expect("live frame homes word names a runtime address"),
            )
        } else if source.has_retired_slots() {
            Some(FrameBindingsPayload::homes(ptr))
        } else {
            None
        }
    }
}

/// The stateful activation a live payload reads, borrowed.
pub(crate) fn frame_bindings_live_activation(ptr: *mut u8) -> Option<*mut u8> {
    (source_of(ptr) == FrameBindingSource::LiveActivation)
        .then(|| {
            crate::provenance::abi::mut_ptr::<u8>(unsafe { *word(ptr, FrameBindingField::Source) })
                .expect("live activation word names a runtime address")
        })
        .filter(|task| !task.is_null())
}

fn code_of(py: &PyToken<'_>, ptr: *mut u8) -> Result<*mut u8, ()> {
    match obj_from_bits(unsafe { *word(ptr, FrameBindingField::Code) }).as_ptr() {
        Some(code) => Ok(code),
        None => invalid(py, "frame bindings payload lost its code object"),
    }
}

/// The payload's code slot named `key`, in localsplus order (a name that is
/// both a local and a cell has one slot). `Ok(None)`: not a code slot.
fn code_slot_of(py: &PyToken<'_>, ptr: *mut u8, key: u64) -> Result<Option<usize>, ()> {
    if !has_code_slots(ptr) {
        return Ok(None);
    }
    // The caller holds the key; the code object holds the slot names.
    let Some(key) = CodeNameId::lookup(py, key) else {
        return Ok(None);
    };
    let code = code_of(py, ptr)?;
    let layout = match unsafe { code_slots(py, code) } {
        Ok(layout) => layout,
        Err(message) => return invalid(py, message),
    };
    if layout.names.len() != unsafe { *word(ptr, FrameBindingField::Count) } as usize {
        return invalid(py, "frame bindings payload does not match its code layout");
    }
    Ok(layout
        .names
        .iter()
        .position(|&name| CodeNameId::lookup(py, name) == Some(key)))
}

/// Whether the payload's activation keeps its bindings in code slots
/// (`CO_OPTIMIZED`). A module or class body binds names in a namespace instead,
/// and its payload has no homes.
fn has_code_slots(ptr: *mut u8) -> bool {
    state_of(ptr).optimized()
}

/// Every code slot of the observed frame in slot order, each bound value
/// retained (a cell slot shows the cell's contents, a raw integer is boxed into
/// its home before the observation retains its own reference),
/// plus a PEP 667 frame's extra locals. `Err`: an exception is pending; an
/// invalid payload is reported as `SystemError`, never as empty locals.
pub(crate) fn frame_bindings_items<'a, 'py>(
    py: &'a PyToken<'py>,
    payload_bits: u64,
) -> Result<FrameBindingItems<'a, 'py>, ()> {
    let ptr = frame_bindings_ptr(py, payload_bits)?;
    let mut items = FrameBindingItems {
        py,
        slots: Vec::new(),
        extra: 0,
    };
    if frame_bindings_pep667(ptr) {
        let extra = unsafe { *word(ptr, FrameBindingField::Locals) };
        if extra != 0 {
            inc_ref_bits(py, extra);
            items.extra = extra;
        }
    }
    if !has_code_slots(ptr) {
        return Ok(items);
    }
    if let Some(task) = frame_bindings_live_activation(ptr) {
        // Owned pairs, in the activation's layout order.
        let pairs = unsafe { super::activation::activation_binding_pairs(py, task) }?;
        items.slots = pairs
            .into_iter()
            .map(|(name, value)| (name, Some(value)))
            .collect();
        return Ok(items);
    }
    let Some(pairs) = (unsafe { binding_homes(ptr) }) else {
        return Ok(items);
    };
    let code = code_of(py, ptr)?;
    let layout = match unsafe { code_slots(py, code) } {
        Ok(layout) => layout,
        Err(message) => return invalid(py, message),
    };
    let count = unsafe { *word(ptr, FrameBindingField::Count) } as usize;
    if layout.names.len() != count {
        return invalid(py, "frame bindings payload does not match its code layout");
    }
    items.slots.reserve(count);
    for (slot, &name) in layout.names.iter().enumerate() {
        let pair = unsafe { pairs.add(slot) };
        let home = unsafe { pair.read() };
        let value = match home.kind() {
            Some(FrameHomeKind::Unbound) => None,
            Some(FrameHomeKind::Plain | FrameHomeKind::RawInt) => {
                let value = unsafe { plain_home_value(py, pair) }?;
                (!is_missing_bits(py, value)).then_some(value)
            }
            Some(FrameHomeKind::Cell | FrameHomeKind::PrivateCell) => {
                let Some(cell) = cell_ptr_from_bits(home.bits) else {
                    return invalid(py, "frame cell slot does not hold a cell");
                };
                let contents = unsafe { cell_value_bits(cell) };
                (!is_missing_bits(py, contents)).then_some(contents)
            }
            None => return invalid(py, "frame binding home has an invalid storage kind"),
        };
        items.push(name, value);
    }
    Ok(items)
}

fn alloc_locals_dict(py: &PyToken<'_>, items: &FrameBindingItems<'_, '_>) -> Result<u64, ()> {
    let mut pairs: Vec<u64> = items
        .bound()
        .flat_map(|(name, value)| [name, value])
        .collect();
    let extra = if let Some(extra) = obj_from_bits(items.extra)
        .as_ptr()
        .filter(|dict| unsafe { object_type_id(*dict) } == TYPE_ID_DICT)
    {
        Some(
            unsafe {
                crate::object::ops_dict::dict_snapshot(
                    py,
                    extra,
                    crate::object::ops_dict::DictSnapshotKind::Entries,
                )
            }
            .ok_or(())?,
        )
    } else {
        None
    };
    if let Some(extra) = &extra {
        pairs.extend(extra.iter().copied());
    }
    let dict = alloc_dict_with_pairs(py, &pairs);
    if dict.is_null() {
        return Err(());
    }
    Ok(MoltObject::from_ptr(dict).bits())
}

/// A fresh dict of the bound slots and extra locals (PEP 667 `locals()` and
/// proxy reads). Owned. `Err`: an exception is pending.
pub(crate) fn frame_bindings_snapshot(py: &PyToken<'_>, payload_bits: u64) -> Result<u64, ()> {
    let items = frame_bindings_items(py, payload_bits)?;
    alloc_locals_dict(py, &items)
}

/// The activation's one `f_locals` dict before PEP 667 (3.12), refreshed from
/// its bindings as `PyFrame_FastToLocals` does: bound slots are set, unbound
/// ones removed, other keys kept. Shared by every frame object of the
/// activation and by `locals()`. Owned. `Err`: an exception is pending.
pub(crate) fn frame_bindings_locals_dict(py: &PyToken<'_>, payload_bits: u64) -> Result<u64, ()> {
    let items = frame_bindings_items(py, payload_bits)?;
    let ptr = frame_bindings_ptr(py, payload_bits)?;
    let cached = unsafe { *word(ptr, FrameBindingField::Locals) };
    let Some(dict) = obj_from_bits(cached)
        .as_ptr()
        .filter(|dict| unsafe { object_type_id(*dict) } == TYPE_ID_DICT)
    else {
        let dict = alloc_locals_dict(py, &items)?;
        // Allocation can run a finalizer that asked for the same dict.
        let previous = unsafe { word(ptr, FrameBindingField::Locals).replace(dict) };
        inc_ref_bits(py, dict);
        if previous != 0 {
            dec_ref_bits(py, previous);
        }
        return Ok(dict);
    };
    inc_ref_bits(py, cached);
    for &(name, value) in &items.slots {
        let completed = unsafe {
            match value {
                Some(value) => dict_set_in_place(py, dict, name, value),
                None => dict_del_in_place(py, dict, name).is_ok(),
            }
        };
        if !completed {
            dec_ref_bits(py, cached);
            return Err(());
        }
    }
    Ok(cached)
}

/// `locals()` of an optimized activation: before PEP 667 its one refreshed
/// `f_locals` dict, afterwards an independent snapshot. Owned. `Err`: an
/// exception is pending.
pub(crate) fn frame_bindings_locals(py: &PyToken<'_>, payload_bits: u64) -> Result<u64, ()> {
    let ptr = frame_bindings_ptr(py, payload_bits)?;
    if frame_bindings_pep667(ptr) {
        frame_bindings_snapshot(py, payload_bits)
    } else {
        frame_bindings_locals_dict(py, payload_bits)
    }
}

/// Make room for one more overwritten value, allocating the history on first
/// use. `Err`: `MemoryError` is pending and nothing changed.
unsafe fn history_reserve(py: &PyToken<'_>, ptr: *mut u8) -> Result<*mut Vec<u64>, ()> {
    unsafe {
        let slot = word(ptr, FrameBindingField::History);
        if *slot == 0 {
            let layout = std::alloc::Layout::new::<Vec<u64>>();
            let history = std::alloc::alloc(layout).cast::<Vec<u64>>();
            if history.is_null() {
                crate::record_memory_error_without_allocation(py);
                return Err(());
            }
            history.write(Vec::new());
            *slot = crate::provenance::abi::expose_address(history.cast_const());
        }
        let history = crate::provenance::abi::mut_ptr::<Vec<u64>>(*slot)
            .expect("frame binding history word names a runtime allocation");
        // Amortized growth: one reservation per write, never a copy per write.
        if (*history).try_reserve(1).is_err() {
            crate::record_memory_error_without_allocation(py);
            return Err(());
        }
        Ok(history)
    }
}

/// How a proxy write disposes of the plain value it displaces: from 3.14 the
/// frame object keeps a displaced non-immortal object until it is cleared;
/// earlier targets release it during the write. Room is reserved before the
/// write publishes anything.
pub(crate) enum Displacement {
    Release,
    Keep(*mut Vec<u64>),
}

impl Displacement {
    /// Plan displacing `bits` from a plain slot of the frame whose payload is
    /// `ptr`. `Err`: `MemoryError` is pending and nothing changed.
    pub(crate) fn plan(py: &PyToken<'_>, ptr: *mut u8, bits: u64) -> Result<Self, ()> {
        if frame_bindings_policy(ptr).keeps_history() && history_keeps(bits) {
            Ok(Self::Keep(unsafe { history_reserve(py, ptr)? }))
        } else {
            Ok(Self::Release)
        }
    }

    /// Dispose of the displaced owned reference, after the new binding is
    /// published.
    pub(crate) fn finish(self, py: &PyToken<'_>, bits: u64) {
        match self {
            Self::Keep(history) => unsafe { (*history).push(bits) },
            Self::Release => dec_ref_bits(py, bits),
        }
    }
}

/// Write `value` into one pair of live homes or a retired payload. An actual
/// cell's contents change and the old contents are released during the
/// write, on every target. A plain binding (a private cell's contents too) is
/// published before what it displaces is released (3.13) or kept by the frame
/// object (3.14). Writing the identical object changes nothing.
unsafe fn write_pair(
    py: &PyToken<'_>,
    ptr: *mut u8,
    pair: *mut FrameBindingHome,
    value: u64,
) -> Result<(), ()> {
    unsafe {
        let home = pair.read();
        let kind = home.kind();
        let bits = home.bits;
        match kind {
            Some(FrameHomeKind::Cell | FrameHomeKind::PrivateCell) => {
                let Some(cell) = cell_ptr_from_bits(bits) else {
                    return invalid(py, "frame cell slot does not hold a cell");
                };
                let contents = cell_value_bits(cell);
                if contents == value {
                    return Ok(());
                }
                let displacement =
                    if kind == Some(FrameHomeKind::PrivateCell) && !is_missing_bits(py, contents) {
                        Displacement::plan(py, ptr, contents)?
                    } else {
                        Displacement::Release
                    };
                inc_ref_bits(py, value);
                let displaced = cell_detach_value(cell, value);
                displacement.finish(py, displaced);
                Ok(())
            }
            Some(FrameHomeKind::Plain | FrameHomeKind::RawInt | FrameHomeKind::Unbound) => {
                if kind == Some(FrameHomeKind::Plain) && bits == value {
                    return Ok(());
                }
                let displacement = if kind == Some(FrameHomeKind::Plain) {
                    Some(Displacement::plan(py, ptr, bits)?)
                } else {
                    None
                };
                inc_ref_bits(py, value);
                pair.write(FrameBindingHome::new(FrameHomeKind::Plain, value));
                // Published first: a finalizer the release runs sees the new
                // binding.
                if let Some(displacement) = displacement {
                    displacement.finish(py, bits);
                }
                Ok(())
            }
            None => invalid(py, "frame binding home has an invalid storage kind"),
        }
    }
}

/// The payload's extra-locals dict, created on demand. `Ok(None)`: none yet
/// and `create` is false.
pub(crate) fn frame_bindings_extra_locals(
    py: &PyToken<'_>,
    ptr: *mut u8,
    create: bool,
) -> Result<Option<*mut u8>, ()> {
    let bits = unsafe { *word(ptr, FrameBindingField::Locals) };
    if let Some(dict) = obj_from_bits(bits).as_ptr() {
        if unsafe { object_type_id(dict) } != TYPE_ID_DICT {
            return invalid(py, "frame extra locals are not a dict");
        }
        return Ok(Some(dict));
    }
    if !create {
        return Ok(None);
    }
    let dict = alloc_dict_with_pairs(py, &[]);
    if dict.is_null() {
        return Err(());
    }
    // Allocation can run a finalizer that created the same dict.
    let previous =
        unsafe { word(ptr, FrameBindingField::Locals).replace(MoltObject::from_ptr(dict).bits()) };
    if previous != 0 {
        dec_ref_bits(py, previous);
    }
    Ok(Some(dict))
}

/// A PEP 667 proxy write (`value`) or deletion (`None`) of `key` in the frame
/// of `payload_bits`. A code slot's binding is replaced in the frame's storage
/// (a cell's contents for a cell slot) and cannot be deleted (`ValueError`);
/// any other key lives in the frame's extra locals, where deleting a missing
/// key raises `KeyError`. `Err`: an exception is pending.
pub(crate) fn frame_bindings_write(
    py: &PyToken<'_>,
    payload_bits: u64,
    key: u64,
    value: Option<u64>,
) -> Result<(), ()> {
    let ptr = frame_bindings_ptr(py, payload_bits)?;
    if !frame_bindings_pep667(ptr) {
        return invalid(
            py,
            "frame locals are written through a proxy only from 3.13",
        );
    }
    if let Some(slot) = code_slot_of(py, ptr, key)? {
        let Some(value) = value else {
            raise_exception::<u64>(
                py,
                BuiltinExc::ValueError,
                "cannot remove local variables from FrameLocalsProxy",
            );
            return Err(());
        };
        if let Some(task) = frame_bindings_live_activation(ptr) {
            return unsafe {
                super::activation::activation_write_binding(py, task, ptr, key, value)
            };
        }
        let Some(pairs) = (unsafe { binding_homes(ptr) }) else {
            return invalid(py, "frame bindings were detached");
        };
        let result = unsafe { write_pair(py, ptr, pairs.add(slot), value) };
        return match result {
            Ok(()) if exception_pending(py) => Err(()),
            other => other,
        };
    }
    let Some(dict) = frame_bindings_extra_locals(py, ptr, value.is_some())? else {
        raise_key_error_with_key::<u64>(py, key);
        return Err(());
    };
    unsafe {
        match value {
            Some(value) => {
                if dict_set_in_place(py, dict, key, value) {
                    Ok(())
                } else {
                    Err(())
                }
            }
            None => {
                if !dict_del_in_place(py, dict, key)? {
                    raise_key_error_with_key::<u64>(py, key);
                    return Err(());
                }
                Ok(())
            }
        }
    }
}

/// The code slot count of a payload.
pub(crate) fn frame_bindings_slot_count(ptr: *mut u8) -> usize {
    unsafe { *word(ptr, FrameBindingField::Count) as usize }
}

/// Take ownership of a finishing stateful activation's bindings: `pairs` are
/// `(code slot, kind, owned bits)`, moved in. The payload stops reading the
/// task; slots `pairs` does not name stay unbound.
pub(crate) fn frame_bindings_retire_activation(
    py: &PyToken<'_>,
    ptr: *mut u8,
    pairs: impl IntoIterator<Item = (usize, FrameHomeKind, u64)>,
) {
    freeze_location(ptr);
    let count = frame_bindings_slot_count(ptr);
    for (slot, kind, bits) in pairs {
        if slot >= count {
            // No slot can receive it: the owner it carries ends here.
            if kind.holds_reference() {
                dec_ref_bits(py, bits);
            }
            continue;
        }
        unsafe {
            let previous = retired_slot(ptr, slot).replace(FrameBindingHome::new(kind, bits));
            if previous.holds_reference() {
                dec_ref_bits(py, previous.bits);
            }
        }
    }
    set_source_state(ptr, FrameBindingSource::Retired);
}

/// Stop a stateful payload from reading its task, keeping no binding: the
/// task finishes or dies without an observer that shares the payload, or
/// runtime teardown abandons it.
pub(crate) fn frame_bindings_detach_activation(ptr: *mut u8) {
    freeze_location(ptr);
    if source_of(ptr) == FrameBindingSource::LiveActivation {
        set_source_state(ptr, FrameBindingSource::Retired);
    }
}

/// Release what an unshared stateful payload owns as its frame object dies
/// before its activation's slots are cleared (3.13+: extra locals, then 3.14
/// overwritten values newest first). Before PEP 667 the activation's
/// `f_locals` dict is returned for release after the slots. Owned.
pub(crate) fn frame_bindings_release_extras(py: &PyToken<'_>, ptr: *mut u8) -> u64 {
    let (locals, history) = unsafe { take_extras(ptr) };
    if !frame_bindings_pep667(ptr) {
        return locals;
    }
    dec_ref_bits(py, locals);
    for bits in history.into_iter().rev() {
        dec_ref_bits(py, bits);
    }
    0
}

/// `frame.clear()` through a frame object's payload. An executing frame (a
/// synchronous frame on the stack, or a running activation) raises
/// `RuntimeError`; a stateful frame follows the target's generator rules; a
/// finished frame releases what its frame object owns in the explicit-clear
/// order (CPython `frame_tp_clear`) and stays retired with every slot
/// unbound. `Err`: an exception is pending.
pub(crate) fn frame_bindings_clear(py: &PyToken<'_>, payload_bits: u64) -> Result<(), ()> {
    let ptr = frame_bindings_ptr(py, payload_bits)?;
    let source = source_of(ptr);
    let policy = frame_bindings_policy(ptr);
    if source == FrameBindingSource::LiveHomes {
        raise_exception::<u64>(
            py,
            BuiltinExc::RuntimeError,
            "cannot clear an executing frame",
        );
        return Err(());
    }
    if source == FrameBindingSource::SuspendedSplice && policy.pep667() {
        return policy.reject_suspended_clear(py);
    }
    if let Some(task) = frame_bindings_live_activation(ptr) {
        return unsafe { super::activation::activation_frame_clear(py, task, policy) };
    }
    if source.has_retired_slots() {
        let count = frame_bindings_slot_count(ptr);
        let pairs = FrameBindingsPayload::homes(ptr);
        let (locals, history) = unsafe { take_extras(ptr) };
        let parts = FrameRelease::Clear.parts(policy);
        if unsafe { release_parts(py, parts, policy, pairs, count, locals, history) }.is_err() {
            report_malformed(py);
        }
    }
    if exception_pending(py) {
        Err(())
    } else {
        Ok(())
    }
}

/// Every owned edge of a payload: its code object, its locals dict, its
/// overwritten values, and the bound objects and cells once retired. A live
/// payload's bindings belong to the running frame or task.
///
/// # Safety
/// `ptr` must be a live `FRAME_BINDINGS` payload.
pub(crate) unsafe fn frame_bindings_visit(ptr: *mut u8, visit: &mut dyn FnMut(u64)) {
    unsafe {
        visit(*word(ptr, FrameBindingField::Code));
        visit(*word(ptr, FrameBindingField::FrameObject));
        visit(*word(ptr, FrameBindingField::Back));
        visit(*word(ptr, FrameBindingField::Locals));
        let history = *word(ptr, FrameBindingField::History);
        if history != 0 {
            let history = crate::provenance::abi::const_ptr::<Vec<u64>>(history)
                .expect("frame binding history word names a runtime allocation");
            for &bits in (*history).iter() {
                visit(bits);
            }
        }
        if !source_of(ptr).has_retired_slots() {
            return;
        }
        for slot in 0..frame_bindings_slot_count(ptr) {
            let home = retired_slot(ptr, slot).read();
            if home.holds_reference() {
                visit(home.bits);
            }
        }
    }
}

/// Detach every edge of a payload for release, in the order of the frame
/// object's `entry` path, then the code object. A live payload stops reading
/// its frame: its bindings stay with their owner. The payload is left
/// detached.
///
/// # Safety
/// `ptr` must be a live `FRAME_BINDINGS` payload under the GIL.
pub(crate) unsafe fn frame_bindings_detach(
    ptr: *mut u8,
    entry: FrameRelease,
    mut detach: impl FnMut(u64),
) {
    unsafe {
        let policy = frame_bindings_policy(ptr);
        freeze_location(ptr);
        let retired = source_of(ptr).has_retired_slots();
        let count = frame_bindings_slot_count(ptr);
        set_source_state(ptr, FrameBindingSource::Detached);
        for slot in [FrameBindingField::FrameObject, FrameBindingField::Back] {
            let bits = word(ptr, slot).replace(0);
            if bits != 0 {
                detach(bits);
            }
        }
        let (locals, history) = take_extras(ptr);
        for part in entry.parts(policy) {
            match part {
                FramePart::Slots if retired => policy.for_each_slot(count, |slot| {
                    let home = retired_slot(ptr, slot).replace(FrameBindingHome::UNBOUND);
                    if home.holds_reference() {
                        detach(home.bits);
                    }
                }),
                FramePart::Slots => {}
                FramePart::Locals => {
                    if locals != 0 {
                        detach(locals);
                    }
                }
                FramePart::History => {
                    for &bits in history.iter().rev() {
                        detach(bits);
                    }
                }
            }
        }
        detach(word(ptr, FrameBindingField::Code).replace(MoltObject::none().bits()));
    }
}

#[cfg(test)]
#[path = "bindings_tests.rs"]
pub(super) mod tests;

include!("../../attached_exports_generated/builtins/frames/bindings.rs");
