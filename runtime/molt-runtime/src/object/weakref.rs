use super::gc::GcNode;
use super::heap_lifecycle::DetachedEdgeSink;
use super::layout::WeakrefHash;
use super::weak_container::{
    WeakEntryId, weakcontainer_target_dead, weakcontainer_target_dead_detach,
};
use crate::BuiltinExc;
use crate::state::runtime_state::{WeakRefEntry, WeakRefRegistry};
use crate::{MoltObject, PtrSlot, PyToken, raise_exception, runtime_state, type_name};
use crate::{
    alloc_list, call_callable1, dec_ref_bits, exception_pending, header_from_obj_ptr, inc_ref_bits,
    int_bits_from_i64, obj_from_bits,
};
use std::num::NonZeroU64;

/// Registration projects the sealed class admission record for every public
/// object. Generated heap facts are native-constructor inputs, never a second
/// builtin-vs-user registration policy. Missing construction metadata denies.
///
/// A C object also follows its live C type, which may declare the capability
/// without a managed class.
pub(crate) fn object_supports_weakrefs(_py: &PyToken<'_>, target_bits: u64) -> bool {
    let class_bits = match weak_target(target_bits) {
        None => return false,
        Some(GcNode::Runtime(_)) => crate::type_of_bits(_py, target_bits),
        Some(GcNode::Native(address)) => {
            if unsafe { molt_cpython_abi::native_supports_weakrefs(address) } {
                return true;
            }
            let Ok(class) = (unsafe { super::class_layout::real_type_bits(_py, target_bits) })
            else {
                return false;
            };
            // The live C object keeps its type, so the class stays borrowed.
            dec_ref_bits(_py, class);
            class
        }
    };
    let Some(class_ptr) = obj_from_bits(class_bits).as_ptr() else {
        return false;
    };
    unsafe {
        crate::object_type_id(class_ptr) == crate::TYPE_ID_TYPE
            && crate::builtins::attr::class_slots_info(_py, class_ptr)
                .is_some_and(|info| info.allows_weakref)
    }
}

/// The object a weak reference names. A wrapper names the C object it wraps.
fn weak_target(bits: u64) -> Option<GcNode> {
    let ptr = obj_from_bits(bits).as_ptr()?;
    Some(
        if unsafe { crate::object_type_id(ptr) } == crate::TYPE_ID_FOREIGN {
            GcNode::Native(unsafe { super::foreign::foreign_ptr_from_obj(ptr) })
        } else {
            GcNode::Runtime(PtrSlot(ptr))
        },
    )
}

/// One owned reference taken while the registry was locked. Making the wrapper
/// of a C object allocates and can collect, so that waits for the unlock.
#[must_use]
enum PinnedTarget {
    Runtime(u64),
    Native(usize),
}

impl PinnedTarget {
    /// Exchange the pin for one owned handle, or None with an exception.
    fn into_owned_bits(self) -> Option<u64> {
        match self {
            Self::Runtime(bits) => Some(bits),
            Self::Native(address) => unsafe {
                let bits = molt_cpython_abi::bridge::GLOBAL_BRIDGE
                    .molt_value_for_pyobj(std::ptr::with_exposed_provenance_mut(address));
                molt_cpython_abi::native_gc_node_decref(address);
                bits
            },
        }
    }
}

/// Upgrade a registered referent. Membership in `registry` proves its storage.
fn try_pin_target(registry: &WeakRefRegistry, target: GcNode) -> Option<PinnedTarget> {
    match target {
        GcNode::Runtime(slot) => {
            try_retain_registered_ptr(registry, slot.0).map(PinnedTarget::Runtime)
        }
        GcNode::Native(address) => unsafe {
            // A C destructor runs at count zero and clears this registration.
            if molt_cpython_abi::native_gc_node_refcount(address) <= 0 {
                return None;
            }
            molt_cpython_abi::native_gc_node_incref(address);
            Some(PinnedTarget::Native(address))
        },
    }
}

/// Take a target's registrations away. A C object that has a list slot reads
/// it to learn whether any registration is left.
fn detach_target(registry: &mut WeakRefRegistry, target: GcNode) -> Option<Vec<PtrSlot>> {
    let list = registry.by_target.remove(&target)?;
    if let GcNode::Native(address) = target {
        unsafe { molt_cpython_abi::native_publish_weakrefs(address, false) };
    }
    Some(list)
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct WeakContainerCookie {
    state_bits: NonZeroU64,
    pub(crate) entry: WeakEntryId,
}

impl WeakContainerCookie {
    pub(crate) fn new(state_bits: u64, entry: WeakEntryId) -> Option<Self> {
        Some(Self {
            state_bits: NonZeroU64::new(state_bits)?,
            entry,
        })
    }

    #[inline]
    pub(crate) fn state_bits(self) -> u64 {
        self.state_bits.get()
    }
}

/// A non-owning observation of one allocation lifetime. The caller owns the
/// target while registering; the token never postpones finalizers or weakrefs.
/// The existing registry mutex and checked live retain govern every upgrade.
/// A generation prevents a freed address reused by another object from matching.
pub(crate) struct WeakBorrow<'a, 'py> {
    py: &'a PyToken<'py>,
    bits: u64,
    generation: Option<u64>,
}

impl<'a, 'py> WeakBorrow<'a, 'py> {
    pub(crate) fn new(py: &'a PyToken<'py>, bits: u64) -> Result<Self, u64> {
        let mut observation = Self {
            py,
            bits,
            generation: None,
        };
        let Some(pointer) = obj_from_bits(bits).as_ptr() else {
            return Ok(observation);
        };
        let header = unsafe { header_from_obj_ptr(pointer) };
        if unsafe { (*header).load_synchronized_flags() } & super::HEADER_FLAG_IMMORTAL != 0 {
            return Ok(observation);
        }
        let slot = PtrSlot(pointer);
        let mut registry = runtime_state(py).weakrefs.lock().unwrap();
        let generation = if let Some(entry) = registry.borrowed_targets.get_mut(&slot) {
            let Some(borrowers) = entry.borrowers.checked_add(1) else {
                drop(registry);
                return Err(raise_exception(
                    py,
                    BuiltinExc::OverflowError,
                    "weak borrow count exhausted",
                ));
            };
            entry.borrowers = borrowers;
            entry.generation
        } else {
            let generation = registry.next_borrow_generation;
            let Some(next) = generation.checked_add(1) else {
                drop(registry);
                return Err(raise_exception(
                    py,
                    BuiltinExc::OverflowError,
                    "weak borrow generation exhausted",
                ));
            };
            if registry.borrowed_targets.try_reserve(1).is_err() {
                drop(registry);
                return Err(raise_exception(
                    py,
                    BuiltinExc::MemoryError,
                    "weak borrow registration failed",
                ));
            }
            registry.borrowed_targets.insert(
                slot,
                crate::state::runtime_state::WeakBorrowEntry {
                    generation,
                    borrowers: 1,
                },
            );
            registry.next_borrow_generation = next;
            generation
        };
        // Reuse the ordinary weak-link terminal-death path even for values
        // whose public Python weakref policy is Deny. This flag is sticky.
        unsafe {
            (*header).fetch_or_flags(super::HEADER_FLAG_HAS_WEAKREF);
        }
        observation.generation = Some(generation);
        Ok(observation)
    }

    pub(crate) fn upgrade_owned(&self) -> Option<u64> {
        let Some(generation) = self.generation else {
            inc_ref_bits(self.py, self.bits);
            return Some(self.bits);
        };
        let pointer = obj_from_bits(self.bits).as_ptr()?;
        let registry = runtime_state(self.py).weakrefs.lock().unwrap();
        if registry.borrowed_targets.get(&PtrSlot(pointer))?.generation != generation {
            return None;
        }
        try_retain_registered_ptr(&registry, pointer)
    }
}

impl Drop for WeakBorrow<'_, '_> {
    fn drop(&mut self) {
        let Some(generation) = self.generation else {
            return;
        };
        let slot = PtrSlot(
            obj_from_bits(self.bits)
                .as_ptr()
                .expect("borrowed heap target"),
        );
        let mut registry = runtime_state(self.py).weakrefs.lock().unwrap();
        if let Some(entry) = registry.borrowed_targets.get_mut(&slot)
            && entry.generation == generation
        {
            entry.borrowers -= 1;
            if entry.borrowers == 0 {
                registry.borrowed_targets.remove(&slot);
            }
        }
    }
}

struct PendingWeakDeath {
    weak_bits: Option<u64>,
    callback_bits: Option<u64>,
    cookie: Option<WeakContainerCookie>,
}

enum WeakRefRegisterFailure {
    AlreadyRegistered,
    OutOfMemory,
}

fn object_is_weakref_slot(weak_ptr: *mut u8) -> bool {
    (unsafe { crate::object_type_id(weak_ptr) }) == crate::TYPE_ID_WEAKREF
}

/// A `ReferenceType`, a proxy or a subclass instance: one heap kind.
pub(crate) fn is_weak_handle(bits: u64) -> bool {
    obj_from_bits(bits)
        .as_ptr()
        .is_some_and(object_is_weakref_slot)
}

fn registered_target_is_retiring(flags: u32) -> bool {
    flags & (super::HEADER_FLAG_REVIVAL_WINDOW | super::HEADER_FLAG_DEALLOCATING) != 0
}

/// Upgrade a raw registry link to one ordinary owned reference.
///
/// `registry` is the storage-lifetime token: weakref-object teardown removes
/// `by_ref` membership and referent teardown clears `by_target` membership
/// under the same mutex before either allocation can be freed.  The atomic
/// live retain then closes the remaining rc-to-zero race without resurrecting
/// a terminal object; immortals already are stable owned handles and require no
/// counter mutation.  Callers must verify the pointer's relevant registry
/// membership before invoking this helper and must release the returned bits.
#[inline]
fn try_retain_registered_ptr(_registry: &WeakRefRegistry, registered_ptr: *mut u8) -> Option<u64> {
    if registered_ptr.is_null() {
        return None;
    }
    let header = unsafe { header_from_obj_ptr(registered_ptr) };
    let flags = unsafe { (*header).load_synchronized_flags() };
    if registered_target_is_retiring(flags) {
        return None;
    }
    let bits = MoltObject::from_ptr(registered_ptr).bits();
    if flags & super::HEADER_FLAG_IMMORTAL != 0 {
        return Some(bits);
    }
    let retained = if flags & super::HEADER_FLAG_HAS_ABI_VIEW != 0 {
        // Collector custody is a physical lifetime owner. Only the collector's
        // reachability scratch excludes it, not a live registry upgrade.
        molt_cpython_abi::bridge::GLOBAL_BRIDGE
            .transition_runtime_owner_add(bits, false, 0, || unsafe {
                (*header).try_retain_live_previous()
            })
            .is_some()
    } else {
        unsafe { (*header).try_retain_live() }
    };
    retained.then_some(bits)
}

/// Retain a cookie's state object only if its ordinary owner count is still
/// live. Registry custody guarantees state drop cannot detach the cookie and
/// free storage while this inspects its header. The successful path releases
/// registry custody before taking the state lock; state drop likewise releases
/// the state lock before detaching cookies, so the order cannot deadlock.
fn try_pin_cookie_state(cookie: WeakContainerCookie) -> bool {
    let Some(state_ptr) = obj_from_bits(cookie.state_bits()).as_ptr() else {
        return false;
    };
    let header = unsafe { header_from_obj_ptr(state_ptr) };
    unsafe {
        if (*header).type_id != crate::TYPE_ID_WEAK_CONTAINER_STATE
            || ((*header).load_synchronized_flags() & super::HEADER_FLAG_DEALLOCATING) != 0
        {
            return false;
        }
        if (*header).try_retain_live() {
            debug_assert_eq!(
                (*header).load_synchronized_flags() & super::HEADER_FLAG_DEALLOCATING,
                0,
                "state entered terminal death after a successful live retain"
            );
            true
        } else {
            false
        }
    }
}

fn run_pending_weak_death(_py: &PyToken<'_>, death: PendingWeakDeath) {
    if let Some(cookie) = death.cookie {
        // The registry lock pinned state_bits before publishing this work.
        weakcontainer_target_dead(_py, cookie);
        dec_ref_bits(_py, cookie.state_bits());
    }
    if let Some(cb_bits) = death.callback_bits {
        // A registry entry does not own its weakref object.  If that object
        // reached terminal rc while target death held registry custody, its
        // callback edge still transfers here but the callback itself must not
        // run: CPython likewise calls callbacks only for surviving weakrefs.
        if let Some(weak_bits) = death.weak_bits {
            let res_bits = crate::builtins::exceptions::run_unraisable_with_policy(
                _py,
                || weakref_unraisable_policy(_py, cb_bits),
                || unsafe { call_callable1(_py, cb_bits, weak_bits) },
            );
            if !obj_from_bits(res_bits).is_none() {
                dec_ref_bits(_py, res_bits);
            }
            dec_ref_bits(_py, weak_bits);
        }
        dec_ref_bits(_py, cb_bits);
    }
}

fn run_pending_weak_deaths(_py: &PyToken<'_>, deaths: Vec<PendingWeakDeath>) {
    for death in deaths {
        run_pending_weak_death(_py, death);
    }
}

fn weakref_clear_noqueue(_py: &PyToken<'_>, target: GcNode) {
    let list = {
        let mut registry = runtime_state(_py).weakrefs.lock().unwrap();
        let Some(list) = detach_target(&mut registry, target) else {
            return;
        };
        for weak_slot in &list {
            if let Some(entry) = registry.by_ref.get_mut(weak_slot) {
                entry.target = None;
            }
        }
        list
    };
    for weak_slot in list.into_iter().rev() {
        let death = {
            let mut registry = runtime_state(_py).weakrefs.lock().unwrap();
            let Some(entry) = registry.by_ref.get_mut(&weak_slot) else {
                continue;
            };
            let cookie = entry
                .container_cookie
                .take()
                .filter(|cookie| try_pin_cookie_state(*cookie));
            let callback_bits = (!obj_from_bits(entry.callback_bits).is_none()).then(|| {
                let callback_bits = entry.callback_bits;
                entry.callback_bits = MoltObject::none().bits();
                callback_bits
            });
            let weak_bits =
                callback_bits.and_then(|_| try_retain_registered_ptr(&registry, weak_slot.0));
            PendingWeakDeath {
                weak_bits,
                callback_bits,
                cookie,
            }
        };
        run_pending_weak_death(_py, death);
    }
}

fn weakref_unraisable_policy(_py: &PyToken<'_>, callback_bits: u64) -> (u64, Option<String>) {
    if crate::object::ops_sys::runtime_target_minor(_py) >= 14 {
        let rendered = crate::builtins::exceptions::unraisable_context_repr(_py, callback_bits);
        (
            MoltObject::none().bits(),
            Some(format!(
                "Exception ignored while calling weakref callback {rendered}"
            )),
        )
    } else {
        (callback_bits, None)
    }
}

/// Committed death: retire internal observations, then clear Python weakrefs.
pub(crate) fn weakref_clear_for_ptr(_py: &PyToken<'_>, target_ptr: *mut u8) {
    clear_weakrefs_for_ptr(_py, target_ptr, true);
}

/// CPython gen_dealloc clears Python weakrefs before calling the finalizer.
/// This does not invalidate internal lifetime observations if it resurrects.
pub(crate) fn clear_python_weakrefs_for_ptr(_py: &PyToken<'_>, target_ptr: *mut u8) {
    clear_weakrefs_for_ptr(_py, target_ptr, false);
}

fn clear_weakrefs_for_ptr(_py: &PyToken<'_>, target_ptr: *mut u8, death_committed: bool) {
    if target_ptr.is_null() {
        return;
    }
    let target_slot = PtrSlot(target_ptr);
    // Only committed death retires internal observations. Generators and
    // GC clear Python weakrefs before finalization, which can resurrect.
    if death_committed {
        runtime_state(_py)
            .weakrefs
            .lock()
            .unwrap()
            .borrowed_targets
            .remove(&target_slot);
    }
    clear_weakrefs(_py, GcNode::Runtime(target_slot));
}

/// `PyObject_ClearWeakRefs`: the destructor of a C object clears every
/// registration before it frees the storage that the registry names.
pub(crate) fn clear_native_weakrefs(py: &PyToken<'_>, address: usize) {
    clear_weakrefs(py, GcNode::Native(address));
}

fn clear_weakrefs(_py: &PyToken<'_>, target: GcNode) {
    let capacity = runtime_state(_py)
        .weakrefs
        .lock()
        .unwrap()
        .by_target
        .get(&target)
        .map_or(0, Vec::len);
    if capacity == 0 {
        return;
    }
    let mut deaths: Vec<PendingWeakDeath> = Vec::new();
    if deaths.try_reserve_exact(capacity).is_err() {
        weakref_clear_noqueue(_py, target);
        return;
    }
    {
        let mut registry = runtime_state(_py).weakrefs.lock().unwrap();
        let Some(list) = detach_target(&mut registry, target) else {
            return;
        };
        // CPython invokes callbacks newest registration first.
        for weak_slot in list.into_iter().rev() {
            if weak_slot.0.is_null() {
                continue;
            }
            let Some(entry) = registry.by_ref.get_mut(&weak_slot) else {
                continue;
            };
            entry.target = None;
            let cookie = entry.container_cookie.take();
            let cookie = cookie.filter(|cookie| try_pin_cookie_state(*cookie));
            let cb_bits = entry.callback_bits;
            if !obj_from_bits(cb_bits).is_none() {
                // CPython runs weakref callbacks at most once.
                entry.callback_bits = MoltObject::none().bits();
                // Transfer the registration's owned callback edge into the
                // invocation queue. The non-owning weakref link is upgraded
                // only if that object is still live.
                let weak_bits = try_retain_registered_ptr(&registry, weak_slot.0);
                deaths.push(PendingWeakDeath {
                    weak_bits,
                    callback_bits: Some(cb_bits),
                    cookie,
                });
            } else if cookie.is_some() {
                deaths.push(PendingWeakDeath {
                    weak_bits: None,
                    callback_bits: None,
                    cookie,
                });
            }
        }
    }
    run_pending_weak_deaths(_py, deaths);
}

/// CPython `handle_weakrefs` for cyclic collection: clear every weakref into the
/// unreachable set before running any surviving callback.
pub(crate) fn weakref_handle_cycle_unreachable(
    _py: &PyToken<'_>,
    unreachable: &[GcNode],
    is_collecting: impl Fn(*mut u8) -> bool,
) {
    let capacity = {
        let registry = runtime_state(_py).weakrefs.lock().unwrap();
        unreachable
            .iter()
            .map(|node| registry.by_target.get(node).map_or(0, Vec::len))
            .sum()
    };
    let mut deaths: Vec<PendingWeakDeath> = Vec::new();
    let mut dropped_callbacks: Vec<u64> = Vec::new();
    if deaths.try_reserve_exact(capacity).is_err()
        || dropped_callbacks.try_reserve_exact(capacity).is_err()
    {
        weakref_handle_cycle_unreachable_noqueue(_py, unreachable, &is_collecting);
        return;
    }
    {
        let mut registry = runtime_state(_py).weakrefs.lock().unwrap();
        for &target in unreachable {
            let Some(list) = detach_target(&mut registry, target) else {
                continue;
            };
            // CPython invokes callbacks newest registration first.
            for weak_slot in list.into_iter().rev() {
                if weak_slot.0.is_null() {
                    continue;
                }
                let Some(entry) = registry.by_ref.get_mut(&weak_slot) else {
                    continue;
                };
                entry.target = None;
                let cookie = entry
                    .container_cookie
                    .take()
                    .filter(|cookie| try_pin_cookie_state(*cookie));
                let cb_bits = entry.callback_bits;
                if obj_from_bits(cb_bits).is_none() {
                    if cookie.is_some() {
                        deaths.push(PendingWeakDeath {
                            weak_bits: None,
                            callback_bits: None,
                            cookie,
                        });
                    }
                    continue;
                }
                entry.callback_bits = MoltObject::none().bits();
                if is_collecting(weak_slot.0) {
                    dropped_callbacks.push(cb_bits);
                    if cookie.is_some() {
                        deaths.push(PendingWeakDeath {
                            weak_bits: None,
                            callback_bits: None,
                            cookie,
                        });
                    }
                    continue;
                }
                // Transfer the registration's owned callback edge into the
                // invocation queue. The weakref is a raw registry link.
                let weak_bits = try_retain_registered_ptr(&registry, weak_slot.0);
                deaths.push(PendingWeakDeath {
                    weak_bits,
                    callback_bits: Some(cb_bits),
                    cookie,
                });
            }
        }
    }
    for cb_bits in dropped_callbacks {
        dec_ref_bits(_py, cb_bits);
    }
    run_pending_weak_deaths(_py, deaths);
}

fn weakref_handle_cycle_unreachable_noqueue(
    _py: &PyToken<'_>,
    unreachable: &[GcNode],
    is_collecting: &impl Fn(*mut u8) -> bool,
) {
    // Pass 1 clears every target before any callback, preserving CPython's
    // whole-unreachable-set ordering without allocating a side queue.
    {
        let mut registry = runtime_state(_py).weakrefs.lock().unwrap();
        for &target in unreachable {
            let Some(list) = detach_target(&mut registry, target) else {
                continue;
            };
            for weak_slot in &list {
                if let Some(entry) = registry.by_ref.get_mut(weak_slot) {
                    entry.target = None;
                }
            }
            registry.by_target.insert(target, list);
        }
    }
    // Pass 2 consumes the already-cleared registrations one at a time. The
    // removed target Vec is the worklist, so the OOM path stays allocation-free.
    for target in unreachable {
        let list = runtime_state(_py)
            .weakrefs
            .lock()
            .unwrap()
            .by_target
            .remove(target);
        let Some(list) = list else { continue };
        for weak_slot in list.into_iter().rev() {
            let collecting = is_collecting(weak_slot.0);
            let death = {
                let mut registry = runtime_state(_py).weakrefs.lock().unwrap();
                let Some(entry) = registry.by_ref.get_mut(&weak_slot) else {
                    continue;
                };
                let cookie = entry
                    .container_cookie
                    .take()
                    .filter(|cookie| try_pin_cookie_state(*cookie));
                let callback_bits = (!obj_from_bits(entry.callback_bits).is_none()).then(|| {
                    let bits = entry.callback_bits;
                    entry.callback_bits = MoltObject::none().bits();
                    bits
                });
                let weak_bits = if collecting || callback_bits.is_none() {
                    None
                } else {
                    try_retain_registered_ptr(&registry, weak_slot.0)
                };
                PendingWeakDeath {
                    weak_bits,
                    callback_bits,
                    cookie,
                }
            };
            if collecting {
                if let Some(callback_bits) = death.callback_bits {
                    dec_ref_bits(_py, callback_bits);
                }
                if let Some(cookie) = death.cookie {
                    weakcontainer_target_dead(_py, cookie);
                    dec_ref_bits(_py, cookie.state_bits());
                }
            } else {
                run_pending_weak_death(_py, death);
            }
        }
    }
}

fn unregister_weakref(_py: &PyToken<'_>, weak_ptr: *mut u8) -> Option<WeakRefEntry> {
    let weak_slot = PtrSlot(weak_ptr);
    let mut registry = runtime_state(_py).weakrefs.lock().unwrap();
    // Remove the raw weakref identity while holding the same custody consumed
    // by `try_retain_registered_ptr`. Terminal object storage cannot be freed
    // until this half of the protocol has completed.
    let mut entry = registry.by_ref.remove(&weak_slot);
    if entry.is_some() {
        // GC can clear a still-allocated reference. A later registration on
        // this object starts fresh, before releasing any callback or cookie.
        unsafe { WeakrefHash::get(weak_ptr) }
            .expect("a registered ReferenceType has its native prefix")
            .store(WeakrefHash::UNSET);
    }
    if let Some(entry) = entry.as_mut()
        && let Some(cookie) = entry.container_cookie
        && !try_pin_cookie_state(cookie)
    {
        entry.container_cookie = None;
    }
    if let Some(target) = entry.as_ref().and_then(|entry| entry.target)
        && let Some(list) = registry.by_target.get_mut(&target)
    {
        list.retain(|slot| *slot != weak_slot);
        if list.is_empty() {
            detach_target(&mut registry, target);
        }
    }
    entry
}

pub(crate) fn weakref_object_visit_owned_edges(
    _py: &PyToken<'_>,
    weak_ptr: *mut u8,
    mut visit: impl FnMut(u64),
) {
    let registry = runtime_state(_py).weakrefs.lock().unwrap();
    let Some(entry) = registry.by_ref.get(&PtrSlot(weak_ptr)) else {
        return;
    };
    visit(entry.callback_bits);
    if let Some(cookie) = entry.container_cookie {
        visit(cookie.state_bits());
    }
}

pub(crate) fn weakref_object_detach_owned_edges(
    _py: &PyToken<'_>,
    weak_ptr: *mut u8,
    sink: &mut DetachedEdgeSink,
) {
    let Some(entry) = unregister_weakref(_py, weak_ptr) else {
        return;
    };
    if let Some(cookie) = entry.container_cookie {
        weakcontainer_target_dead_detach(_py, cookie, sink);
        sink.detach_if_heap(cookie.state_bits());
    }
    sink.detach_if_heap(entry.callback_bits);
}

pub(crate) fn weakref_object_terminal_extra_edge_count(
    _py: &PyToken<'_>,
    weak_ptr: *mut u8,
) -> usize {
    let cookie = {
        let registry = runtime_state(_py).weakrefs.lock().unwrap();
        registry
            .by_ref
            .get(&PtrSlot(weak_ptr))
            .and_then(|entry| entry.container_cookie)
    };
    cookie.map_or(
        0,
        super::weak_container::weakcontainer_target_dead_detach_edge_count,
    )
}

fn weakref_resolve_target(registry: &WeakRefRegistry, weak_slot: PtrSlot) -> Option<GcNode> {
    registry.by_ref.get(&weak_slot)?.target
}

/// Only inspect a registered target while its weak handle is kept alive by the
/// caller. This check never retains or releases a target during a dict commit.
pub(crate) fn weakref_is_dead(py: &PyToken<'_>, ptr: *mut u8) -> bool {
    let registry = runtime_state(py).weakrefs.lock().unwrap();
    let target = match weakref_resolve_target(&registry, PtrSlot(ptr)) {
        None => return true,
        Some(GcNode::Native(address)) => {
            return unsafe { molt_cpython_abi::native_gc_node_refcount(address) } <= 0;
        }
        Some(GcNode::Runtime(slot)) => slot.0,
    };
    // Terminal release can precede registry detachment. The lock protects
    // header storage throughout this observation. No borrowed target escapes.
    let header = unsafe { &*header_from_obj_ptr(target) };
    let flags = header.load_synchronized_flags();
    registered_target_is_retiring(flags)
        || (flags & super::HEADER_FLAG_IMMORTAL == 0 && header.ref_count_snapshot() == 0)
}

fn target_is_retiring_runtime_class(target: GcNode) -> bool {
    let GcNode::Runtime(PtrSlot(target_ptr)) = target else {
        return false;
    };
    unsafe {
        crate::object_type_id(target_ptr) == crate::TYPE_ID_TYPE
            && super::class_is_runtime_retiring(target_ptr)
    }
}

pub(crate) fn weakref_attach_container_cookie(
    _py: &PyToken<'_>,
    weak_bits: u64,
    cookie: WeakContainerCookie,
) -> bool {
    let Some(weak_ptr) = obj_from_bits(weak_bits).as_ptr() else {
        return false;
    };
    let mut registry = runtime_state(_py).weakrefs.lock().unwrap();
    let Some(entry) = registry.by_ref.get_mut(&PtrSlot(weak_ptr)) else {
        return false;
    };
    if entry.container_cookie.is_some() || entry.target.is_none_or(target_is_retiring_runtime_class)
    {
        return false;
    }
    entry.container_cookie = Some(cookie);
    true
}

pub(crate) fn weakref_detach_container_cookie(_py: &PyToken<'_>, weak_bits: u64) {
    let Some(weak_ptr) = obj_from_bits(weak_bits).as_ptr() else {
        return;
    };
    if let Some(entry) = runtime_state(_py)
        .weakrefs
        .lock()
        .unwrap()
        .by_ref
        .get_mut(&PtrSlot(weak_ptr))
    {
        entry.container_cookie = None;
    }
}

pub(crate) fn weakref_container_cookie(
    _py: &PyToken<'_>,
    weak_bits: u64,
) -> Option<WeakContainerCookie> {
    let weak_ptr = obj_from_bits(weak_bits).as_ptr()?;
    runtime_state(_py)
        .weakrefs
        .lock()
        .unwrap()
        .by_ref
        .get(&PtrSlot(weak_ptr))
        .and_then(|entry| entry.container_cookie)
}

/// Resolve and pin a weak referent while target-link custody is held.
pub(crate) fn weakref_peek_owned(_py: &PyToken<'_>, weak_bits: u64) -> Option<u64> {
    let weak_ptr = obj_from_bits(weak_bits).as_ptr()?;
    let registry = runtime_state(_py).weakrefs.lock().unwrap();
    let target = weakref_resolve_target(&registry, PtrSlot(weak_ptr))?;
    let pinned = try_pin_target(&registry, target)?;
    drop(registry);
    pinned.into_owned_bits()
}

fn weakref_get_owned_or_none(_py: &PyToken<'_>, weak_bits: u64) -> u64 {
    if obj_from_bits(weak_bits).as_ptr().is_none() {
        return raise_exception::<_>(_py, BuiltinExc::TypeError, "weakref must be an object");
    }
    weakref_peek_owned(_py, weak_bits).unwrap_or_else(|| MoltObject::none().bits())
}

fn weakref_snapshot_for_target(_py: &PyToken<'_>, target: GcNode) -> Result<Vec<u64>, u64> {
    loop {
        let capacity = runtime_state(_py)
            .weakrefs
            .lock()
            .unwrap()
            .by_target
            .get(&target)
            .map_or(0, Vec::len);
        let mut out: Vec<u64> = Vec::new();
        out.try_reserve_exact(capacity).map_err(|_| {
            raise_exception::<u64>(
                _py,
                BuiltinExc::MemoryError,
                "weakref snapshot allocation failed",
            )
        })?;
        let registry = runtime_state(_py).weakrefs.lock().unwrap();
        let Some(ref_slots) = registry.by_target.get(&target) else {
            return Ok(out);
        };
        if ref_slots.len() > out.capacity() {
            continue;
        }
        for weak_slot in ref_slots.iter().rev() {
            let weak_ptr = weak_slot.0;
            if weak_ptr.is_null() {
                continue;
            }
            let Some(entry) = registry.by_ref.get(weak_slot) else {
                continue;
            };
            if entry.target != Some(target) {
                continue;
            }
            if let Some(weak_bits) = try_retain_registered_ptr(&registry, weak_ptr) {
                out.push(weak_bits);
            }
        }
        return Ok(out);
    }
}

pub(crate) fn molt_weakref_find_nocallback_attached_body(
    py: &crate::PyToken<'_>,
    target_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(py, py, {
        weakref_find_basic(py, target_bits, crate::builtin_classes(py).reference_type)
    })
}

// Store basic handles at the tail, so reverse traversal gives CPython's
// ref, proxy, newest-to-oldest callback order. A new ordinary registration
// moves at most two slots and callback teardown keeps its existing order.
#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd)]
enum Registration {
    Ordinary,
    Proxy,
    Reference,
}

fn registration(
    classes: &crate::builtins::classes::BuiltinClasses,
    class: u64,
    callback: u64,
) -> Registration {
    if obj_from_bits(callback).is_none() {
        if class == classes.reference_type {
            return Registration::Reference;
        }
        if classes.is_weak_proxy_class(class) {
            return Registration::Proxy;
        }
    }
    Registration::Ordinary
}

pub(crate) fn weakref_find_basic(py: &PyToken<'_>, target_bits: u64, class: u64) -> u64 {
    let none = MoltObject::none().bits();
    let Some(target) = weak_target(target_bits) else {
        return none;
    };
    if target_is_retiring_runtime_class(target) {
        return none;
    }
    let classes = crate::builtin_classes(py);
    let wanted = registration(classes, class, none);
    let registry = runtime_state(py).weakrefs.lock().unwrap();
    retain_basic(&registry, classes, target, wanted).unwrap_or(none)
}

// The speculative constructor lookup and the registry commit use the same
// ordering. A concurrent or reentrant constructor can win during allocation.
fn retain_basic(
    registry: &WeakRefRegistry,
    classes: &crate::builtins::classes::BuiltinClasses,
    target: GcNode,
    wanted: Registration,
) -> Option<u64> {
    if wanted == Registration::Ordinary {
        return None;
    }
    for slot in registry.by_target.get(&target)?.iter().rev() {
        let entry = &registry.by_ref[slot];
        let kind = registration(
            classes,
            unsafe { crate::object_class_bits(slot.0) },
            entry.callback_bits,
        );
        if kind < wanted {
            break;
        }
        if kind == wanted
            && let Some(bits) = try_retain_registered_ptr(registry, slot.0)
        {
            return Some(bits);
        }
    }
    None
}

pub(crate) fn molt_weakref_refs_attached_body(_py: &crate::PyToken<'_>, target_bits: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let Some(target) = weak_target(target_bits) else {
            let ptr = alloc_list(_py, &[]);
            return MoltObject::from_ptr(ptr).bits();
        };
        let refs = match weakref_snapshot_for_target(_py, target) {
            Ok(refs) => refs,
            Err(bits) => return bits,
        };
        let ptr = alloc_list(_py, refs.as_slice());
        for weak_bits in refs {
            dec_ref_bits(_py, weak_bits);
        }
        MoltObject::from_ptr(ptr).bits()
    })
}

/// The TIR reference audit reads the count at the terminal release.
#[cfg(test)]
pub(crate) fn live_registration_count(_py: &PyToken<'_>, target_ptr: *mut u8) -> usize {
    registration_count(_py, GcNode::Runtime(PtrSlot(target_ptr)))
}

/// Count live registrations without allocating a Python result or retaining
/// the target.
fn registration_count(_py: &PyToken<'_>, target: GcNode) -> usize {
    let registry = runtime_state(_py).weakrefs.lock().unwrap();
    let count = registry.by_target.get(&target).map_or(0, |refs| {
        refs.iter()
            .filter(|slot| {
                registry
                    .by_ref
                    .get(slot)
                    .is_some_and(|entry| entry.target == Some(target))
            })
            .count()
    });
    drop(registry);
    count
}

pub(crate) fn molt_weakref_count_attached_body(_py: &crate::PyToken<'_>, target_bits: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let Some(target) = weak_target(target_bits) else {
            return int_bits_from_i64(_py, 0);
        };
        let count = registration_count(_py, target);
        int_bits_from_i64(_py, count as i64)
    })
}

/// Return the head of the public weak reference list to `target_bits` as an owned
/// handle, or None when no live reference exists. This is the managed
/// `__weakref__` descriptor primitive; it deliberately avoids materializing
/// the public `getweakrefs()` list.
pub(crate) fn weakref_head_for_target(_py: &PyToken<'_>, target_bits: u64) -> u64 {
    let Some(target) = weak_target(target_bits) else {
        return MoltObject::none().bits();
    };
    let registry = runtime_state(_py).weakrefs.lock().unwrap();
    let Some(ref_slots) = registry.by_target.get(&target) else {
        return MoltObject::none().bits();
    };
    for weak_slot in ref_slots.iter().rev() {
        if weak_slot.0.is_null() {
            continue;
        }
        let Some(entry) = registry.by_ref.get(weak_slot) else {
            continue;
        };
        if entry.target == Some(target)
            && let Some(bits) = try_retain_registered_ptr(&registry, weak_slot.0)
        {
            return bits;
        }
    }
    MoltObject::none().bits()
}

pub(crate) fn molt_weakref_register_attached_body(
    _py: &crate::PyToken<'_>,
    weak_bits: u64,
    target_bits: u64,
    callback_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        match register_weakref(_py, weak_bits, target_bits, callback_bits) {
            Some(WeakRegistration::Inserted) => MoltObject::from_bool(true).bits(),
            Some(WeakRegistration::AlreadyRegistered) => MoltObject::from_bool(false).bits(),
            Some(WeakRegistration::Existing(bits)) => {
                dec_ref_bits(_py, bits);
                MoltObject::from_bool(false).bits()
            }
            None => MoltObject::none().bits(),
        }
    })
}

pub(crate) enum WeakRegistration {
    Inserted,
    AlreadyRegistered,
    Existing(u64),
}

pub(crate) fn register_weakref(
    _py: &PyToken<'_>,
    weak_bits: u64,
    target_bits: u64,
    callback_bits: u64,
) -> Option<WeakRegistration> {
    let Some(weak_ptr) = obj_from_bits(weak_bits).as_ptr() else {
        return raise_exception::<_>(_py, BuiltinExc::TypeError, "weakref must be an object");
    };
    if unsafe { WeakrefHash::get(weak_ptr) }.is_none() {
        return raise_exception::<_>(
            _py,
            BuiltinExc::TypeError,
            "weakref must be a ReferenceType",
        );
    }
    let weak_slot = PtrSlot(weak_ptr);
    if runtime_state(_py)
        .weakrefs
        .lock()
        .unwrap()
        .by_ref
        .contains_key(&weak_slot)
    {
        return Some(WeakRegistration::AlreadyRegistered);
    }
    let Some(target) = weak_target(target_bits) else {
        let type_label = type_name(_py, obj_from_bits(target_bits)).into_owned();
        let msg = format!("cannot create weak reference to '{type_label}' object");
        return raise_exception::<_>(_py, BuiltinExc::TypeError, &msg);
    };
    let supports_weakrefs = object_supports_weakrefs(_py, target_bits);
    if exception_pending(_py) {
        return None;
    }
    if !supports_weakrefs {
        let type_label = type_name(_py, obj_from_bits(target_bits)).into_owned();
        let msg = format!("cannot create weak reference to '{type_label}' object");
        return raise_exception::<_>(_py, BuiltinExc::TypeError, &msg);
    }
    let dying = match target {
        GcNode::Runtime(slot) => {
            let flags = unsafe { (*header_from_obj_ptr(slot.0)).load_synchronized_flags() };
            flags & super::HEADER_FLAG_DEALLOCATING != 0
        }
        GcNode::Native(address) => {
            let owners = unsafe { molt_cpython_abi::native_gc_node_refcount(address) };
            owners <= 0
        }
    };
    if dying {
        return raise_exception::<_>(
            _py,
            BuiltinExc::ReferenceError,
            "cannot create weak reference to deallocating object",
        );
    }
    if target_is_retiring_runtime_class(target) {
        return raise_exception::<_>(
            _py,
            BuiltinExc::ReferenceError,
            "cannot create weak reference to retiring runtime type",
        );
    }
    let mut prepared_target_list = Vec::new();
    if prepared_target_list.try_reserve_exact(1).is_err() {
        return raise_exception::<_>(_py, BuiltinExc::MemoryError, "weakref registration failed");
    }
    prepared_target_list.push(weak_slot);
    if !obj_from_bits(callback_bits).is_none() {
        inc_ref_bits(_py, callback_bits);
    }
    let classes = crate::builtin_classes(_py);
    let kind = registration(
        classes,
        unsafe { crate::object_class_bits(weak_ptr) },
        callback_bits,
    );
    let registration = {
        let mut registry = runtime_state(_py).weakrefs.lock().unwrap();
        if registry.by_ref.contains_key(&weak_slot) {
            Err(WeakRefRegisterFailure::AlreadyRegistered)
        } else if let Some(bits) = retain_basic(&registry, classes, target, kind) {
            // Only callback-free handles can be shared.
            return Some(WeakRegistration::Existing(bits));
        } else if registry.by_ref.try_reserve(1).is_err()
            || registry.by_target.try_reserve(1).is_err()
            || registry
                .by_target
                .get_mut(&target)
                .is_some_and(|list| list.try_reserve(1).is_err())
        {
            Err(WeakRefRegisterFailure::OutOfMemory)
        } else {
            registry.by_ref.insert(
                weak_slot,
                WeakRefEntry {
                    target: Some(target),
                    callback_bits,
                    container_cookie: None,
                },
            );
            let WeakRefRegistry {
                by_ref, by_target, ..
            } = &mut *registry;
            if let Some(list) = by_target.get_mut(&target) {
                let mut index = list.len();
                while index > 0 {
                    let slot = list[index - 1];
                    let other = registration(
                        classes,
                        unsafe { crate::object_class_bits(slot.0) },
                        by_ref[&slot].callback_bits,
                    );
                    if other <= kind {
                        break;
                    }
                    index -= 1;
                }
                list.insert(index, weak_slot);
            } else {
                registry.by_target.insert(target, prepared_target_list);
                if let GcNode::Native(address) = target {
                    unsafe { molt_cpython_abi::native_publish_weakrefs(address, true) };
                }
            }
            Ok(())
        }
    };
    match registration {
        Ok(()) => {}
        Err(failure) => {
            if !obj_from_bits(callback_bits).is_none() {
                dec_ref_bits(_py, callback_bits);
            }
            return match failure {
                WeakRefRegisterFailure::AlreadyRegistered => {
                    Some(WeakRegistration::AlreadyRegistered)
                }
                WeakRefRegisterFailure::OutOfMemory => raise_exception::<_>(
                    _py,
                    BuiltinExc::MemoryError,
                    "weakref registration failed",
                ),
            };
        }
    }
    // Publish sticky header facts only after the registry transaction has
    // committed. Failed initialization must not make an arbitrary object
    // enter weakref-specific deallocation.
    unsafe {
        if let GcNode::Runtime(slot) = target {
            (*header_from_obj_ptr(slot.0)).fetch_or_flags(super::HEADER_FLAG_HAS_WEAKREF);
        }
        (*header_from_obj_ptr(weak_ptr)).fetch_or_flags(super::HEADER_FLAG_IS_WEAKREF);
    }
    Some(WeakRegistration::Inserted)
}

/// A cached hash stays readable after referent death. Each call that starts
/// with an unset hash publishes its own result, even when the referent's
/// `__hash__` recursively hashed the same reference.
pub(crate) fn weakref_cached_hash_or_compute(_py: &PyToken<'_>, weak_bits: u64) -> i64 {
    let Some(weak_ptr) = obj_from_bits(weak_bits).as_ptr() else {
        raise_exception::<()>(_py, BuiltinExc::TypeError, "weakref must be an object");
        return -1;
    };
    let Some(slot) = (unsafe { WeakrefHash::get(weak_ptr) }) else {
        raise_exception::<()>(_py, BuiltinExc::TypeError, "weakref must be an object");
        return -1;
    };
    let cached = slot.load();
    if cached != WeakrefHash::UNSET {
        return cached;
    }
    let weak_slot = PtrSlot(weak_ptr);
    let pinned = {
        let registry = runtime_state(_py).weakrefs.lock().unwrap();
        if let Some(entry) = registry.by_ref.get(&weak_slot) {
            let cached = slot.load();
            if cached != WeakrefHash::UNSET {
                return cached;
            }
            entry
                .target
                .and_then(|target| try_pin_target(&registry, target))
        } else {
            None
        }
    };
    let Some(pinned) = pinned else {
        raise_exception::<()>(_py, BuiltinExc::TypeError, "weak object has gone away");
        return -1;
    };
    let Some(target_bits) = pinned.into_owned_bits() else {
        return -1;
    };

    let hash = super::ops_hash::hash_bits_signed(_py, target_bits);
    {
        let registry = runtime_state(_py).weakrefs.lock().unwrap();
        if let Some(entry) = registry.by_ref.get(&weak_slot)
            && entry.target == weak_target(target_bits)
        {
            // An outer failure restores the unset sentinel. Retiring the pin
            // can run a weakref callback that must see this completed result.
            slot.store(hash);
        }
    }
    dec_ref_bits(_py, target_bits);
    hash
}

/// Publish a hash already computed by a weak container into the registered
/// reference's native prefix. WeakKeyDictionary and WeakSet index their
/// tables with this value, so calling user `__hash__` a second time would be
/// redundant and could disagree with the table bucket.
pub(crate) fn weakref_seed_cached_hash(
    _py: &PyToken<'_>,
    weak_bits: u64,
    expected_target_bits: u64,
    hash: i64,
) -> bool {
    let Some(weak_ptr) = obj_from_bits(weak_bits).as_ptr() else {
        return false;
    };
    let Some(slot) = (unsafe { WeakrefHash::get(weak_ptr) }) else {
        return false;
    };
    let registry = runtime_state(_py).weakrefs.lock().unwrap();
    let Some(entry) = registry.by_ref.get(&PtrSlot(weak_ptr)) else {
        return false;
    };
    if entry.target.is_none()
        || entry.target != weak_target(expected_target_bits)
        || hash == WeakrefHash::UNSET
    {
        return false;
    }
    let cached = slot.load();
    if cached == WeakrefHash::UNSET {
        slot.store(hash);
        return true;
    }
    cached == hash
}

pub(crate) fn weakref_has_live_target(
    _py: &PyToken<'_>,
    weak_bits: u64,
    expected_target_bits: u64,
) -> bool {
    let Some(weak_ptr) = obj_from_bits(weak_bits).as_ptr() else {
        return false;
    };
    if !object_is_weakref_slot(weak_ptr) {
        return false;
    }
    runtime_state(_py)
        .weakrefs
        .lock()
        .unwrap()
        .by_ref
        .get(&PtrSlot(weak_ptr))
        .is_some_and(|entry| {
            entry.target.is_some() && entry.target == weak_target(expected_target_bits)
        })
}

pub(crate) fn molt_weakref_get_attached_body(_py: &crate::PyToken<'_>, weak_bits: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, { weakref_get_owned_or_none(_py, weak_bits) })
}

pub(crate) fn molt_weakref_callback_attached_body(_py: &crate::PyToken<'_>, weak_bits: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, { weakref_callback_owned(_py, weak_bits) })
}

pub(crate) fn weakref_callback_owned(_py: &PyToken<'_>, weak_bits: u64) -> u64 {
    let Some(weak_ptr) = obj_from_bits(weak_bits).as_ptr() else {
        return raise_exception::<_>(_py, BuiltinExc::TypeError, "weakref must be an object");
    };
    let weak_slot = PtrSlot(weak_ptr);
    let registry = runtime_state(_py).weakrefs.lock().unwrap();
    if weakref_resolve_target(&registry, weak_slot).is_none() {
        return MoltObject::none().bits();
    }
    let Some(entry) = registry.by_ref.get(&weak_slot) else {
        return MoltObject::none().bits();
    };
    if obj_from_bits(entry.callback_bits).is_none() {
        return MoltObject::none().bits();
    }
    let callback_bits = entry.callback_bits;
    inc_ref_bits(_py, callback_bits);
    callback_bits
}

pub(crate) fn molt_weakref_peek_attached_body(_py: &crate::PyToken<'_>, weak_bits: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, { weakref_get_owned_or_none(_py, weak_bits) })
}

include!("../attached_exports_generated/object/weakref.rs");

#[cfg(test)]
mod tests {
    use super::{
        WeakContainerCookie, try_pin_cookie_state, weakref_cached_hash_or_compute,
        weakref_head_for_target, weakref_peek_owned, weakref_seed_cached_hash,
        weakref_snapshot_for_target,
    };
    use std::sync::atomic::{AtomicU64, Ordering};

    #[test]
    fn internal_borrow_tracks_lifetime_without_owning_or_exposing_weakrefs() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            let baseline = crate::runtime_state(py)
                .weakrefs
                .lock()
                .unwrap()
                .borrowed_targets
                .len();
            let immediate = crate::MoltObject::from_int(19).bits();
            // Builtin classes are runtime-owned heap objects, not necessarily
            // immortal. Exercise the immortal path with a canonical string
            // and establish its actual lifetime flag before borrowing it.
            let immortal_ptr = crate::object::builders::alloc_interned_string(
                py,
                b"internal_borrow_immortal_fixture",
            );
            assert!(!immortal_ptr.is_null());
            assert_ne!(
                unsafe { (*crate::header_from_obj_ptr(immortal_ptr)).load_synchronized_flags() }
                    & crate::object::HEADER_FLAG_IMMORTAL,
                0,
            );
            let immortal = crate::MoltObject::from_ptr(immortal_ptr).bits();
            for bits in [immediate, immortal] {
                let borrowed = super::WeakBorrow::new(py, bits).unwrap();
                assert!(borrowed.generation.is_none());
                assert_eq!(borrowed.upgrade_owned(), Some(bits));
                crate::dec_ref_bits(py, bits);
            }
            assert_eq!(
                crate::runtime_state(py)
                    .weakrefs
                    .lock()
                    .unwrap()
                    .borrowed_targets
                    .len(),
                baseline
            );
            // Exact str is deliberately not public-weakrefable.
            let pointer =
                crate::object::builders::alloc_string_nointern(py, b"internal-lifetime-borrow");
            assert!(!pointer.is_null());
            let bits = crate::MoltObject::from_ptr(pointer).bits();
            assert!(!super::object_supports_weakrefs(py, bits));
            let owners = unsafe { (*crate::header_from_obj_ptr(pointer)).ref_count_snapshot() };
            assert_eq!(owners, 1, "the fixture must own a fresh mortal allocation");
            let first = super::WeakBorrow::new(py, bits).unwrap();
            let second = super::WeakBorrow::new(py, bits).unwrap();
            assert!(first.generation.is_some());
            assert_eq!(first.generation, second.generation);
            assert_eq!(
                unsafe { (*crate::header_from_obj_ptr(pointer)).ref_count_snapshot() },
                owners
            );
            assert_eq!(
                super::molt_weakref_count_attached_body(py, bits),
                crate::MoltObject::from_int(0).bits()
            );
            assert_eq!(first.upgrade_owned(), Some(bits));
            crate::dec_ref_bits(py, bits);
            drop(second);
            assert_eq!(
                crate::runtime_state(py)
                    .weakrefs
                    .lock()
                    .unwrap()
                    .borrowed_targets
                    .len(),
                baseline + 1
            );
            crate::dec_ref_bits(py, bits);
            assert!(first.upgrade_owned().is_none());
            assert_eq!(
                crate::runtime_state(py)
                    .weakrefs
                    .lock()
                    .unwrap()
                    .borrowed_targets
                    .len(),
                baseline
            );
            // A subsequent allocation receives a different generation even if
            // the allocator recycles this address. Dropping the old token must
            // not remove any new registration.
            let replacement =
                crate::object::builders::alloc_string_nointern(py, b"internal-lifetime-borrow");
            assert!(!replacement.is_null());
            let replacement_bits = crate::MoltObject::from_ptr(replacement).bits();
            let fresh = super::WeakBorrow::new(py, replacement_bits).unwrap();
            assert_ne!(fresh.generation, first.generation);
            assert!(first.upgrade_owned().is_none());
            drop(first);
            assert_eq!(fresh.upgrade_owned(), Some(replacement_bits));
            crate::dec_ref_bits(py, replacement_bits);
            drop(fresh);
            assert_eq!(
                crate::runtime_state(py)
                    .weakrefs
                    .lock()
                    .unwrap()
                    .borrowed_targets
                    .len(),
                baseline
            );
            crate::dec_ref_bits(py, replacement_bits);
            assert!(!crate::exception_pending(py));
        });
    }

    #[test]
    fn internal_borrow_is_nonrooting_and_retires_after_cycle_collection() {
        let _transaction = crate::test_support::RuntimeTestTransaction::with_gc_isolation();
        crate::with_gil_entry_nopanic!(py, {
            let pointer = crate::alloc_list(py, &[]);
            assert!(!pointer.is_null());
            let bits = crate::MoltObject::from_ptr(pointer).bits();
            let borrowed = super::WeakBorrow::new(py, bits).unwrap();
            crate::molt_list_append_attached_body(py, bits, bits);
            crate::dec_ref_bits(py, bits);
            assert_eq!(
                unsafe { crate::object::gc::collect_cycles(py) }.collected,
                1
            );
            assert!(borrowed.upgrade_owned().is_none());
            assert!(
                !crate::runtime_state(py)
                    .weakrefs
                    .lock()
                    .unwrap()
                    .borrowed_targets
                    .contains_key(&crate::PtrSlot(pointer))
            );
            assert!(!crate::exception_pending(py));
        });
    }

    static RETIRING_TARGET: AtomicU64 = AtomicU64::new(0);
    static RETIRING_RETRY_WEAK: AtomicU64 = AtomicU64::new(0);
    static RETIRING_CALLBACK: AtomicU64 = AtomicU64::new(0);
    static RETIRING_OBSERVATIONS: AtomicU64 = AtomicU64::new(0);
    static RETIRING_CALLBACK_CALLS: AtomicU64 = AtomicU64::new(0);

    fn take_retiring_registration_error(py: &crate::PyToken<'_>) -> bool {
        let matched = crate::builtins::exceptions::exception_last_bits_noinc(py)
            .and_then(|bits| crate::obj_from_bits(bits).as_ptr())
            .is_some_and(|ptr| {
                let class = unsafe { crate::object_class_bits(ptr) };
                class
                    == crate::builtins::exceptions::exception_class_bits(
                        py,
                        crate::BuiltinExc::ReferenceError,
                    )
                    && crate::builtins::exceptions::format_exception_message(py, ptr)
                        .contains("cannot create weak reference to retiring runtime type")
            });
        crate::clear_exception(py);
        matched
    }

    extern "C" fn observe_retiring_class_weakref(__context: u64, weak_bits: u64) -> u64 {
        assert_eq!(
            __context,
            crate::state::molt_attached_context(),
            "Python callback context identity"
        );
        let __py = unsafe { crate::PyToken::from_attached_context(__context) };

        {
            let py = __py;
            let target = RETIRING_TARGET.load(Ordering::SeqCst);
            let retry = RETIRING_RETRY_WEAK.load(Ordering::SeqCst);
            let callback = RETIRING_CALLBACK.load(Ordering::SeqCst);
            let ptr = crate::obj_from_bits(target).as_ptr().unwrap();
            let header = unsafe { crate::header_from_obj_ptr(ptr) };
            let mut observations = 0;
            RETIRING_CALLBACK_CALLS.fetch_add(1, Ordering::SeqCst);
            if crate::obj_from_bits(crate::object::weakref::molt_weakref_get_attached_body(
                py, weak_bits,
            ))
            .is_none()
            {
                observations |= 1;
            }

            // Ordinary attribute reads and strong ownership remain valid. The
            // retirement policy is not the terminal DEALLOCATING state.
            let name_key = crate::dynamic_attr_name_bits(py, b"__name__").unwrap();
            let name = crate::molt_get_attr_name_attached_body(py, target, name_key);
            if crate::object::ops_format::string_obj_matches_bytes(
                crate::obj_from_bits(name),
                b"int",
            ) && unsafe { crate::object_class_bits(ptr) } == crate::builtin_classes(py).type_obj
                && !crate::obj_from_bits(unsafe { crate::class_mro_bits(ptr) }).is_none()
                && unsafe { (*header).load_synchronized_flags() }
                    & crate::object::HEADER_FLAG_DEALLOCATING
                    == 0
            {
                observations |= 2;
            }
            crate::dec_ref_bits(py, name);
            crate::dec_ref_bits(py, name_key);
            let before = unsafe { (*header).ref_count_snapshot() };
            crate::molt_inc_ref_obj_attached_body(py, target);
            if unsafe { (*header).ref_count_snapshot() } == before + 1 {
                observations |= 4;
            }
            crate::molt_dec_ref_obj_attached_body(py, target);

            let callback_ptr = crate::obj_from_bits(callback).as_ptr().unwrap();
            let callback_header = unsafe { crate::header_from_obj_ptr(callback_ptr) };
            let callback_before = unsafe { (*callback_header).ref_count_snapshot() };
            let registered =
                crate::molt_weakref_register_attached_body(py, retry, target, callback);
            if unsafe { (*callback_header).ref_count_snapshot() } == callback_before {
                observations |= 16;
            }
            if crate::obj_from_bits(registered).is_none() && take_retiring_registration_error(py) {
                observations |= 8;
            }
            let constructed = crate::builtins::weakref_type::molt_weakref_new_attached_body(
                py,
                crate::builtin_classes(py).reference_type,
                target,
                crate::MoltObject::none().bits(),
            );
            if crate::obj_from_bits(constructed).is_none() && take_retiring_registration_error(py) {
                observations |= 32;
            } else if !crate::obj_from_bits(constructed).is_none() {
                crate::dec_ref_bits(py, constructed);
            }
            let retry_ptr = crate::obj_from_bits(retry).as_ptr().unwrap();
            let registry = crate::runtime_state(py).weakrefs.lock().unwrap();
            if !registry.by_ref.contains_key(&crate::PtrSlot(retry_ptr))
                && !registry
                    .by_target
                    .contains_key(&super::GcNode::Runtime(crate::PtrSlot(ptr)))
            {
                observations |= 64;
            }
            drop(registry);
            RETIRING_OBSERVATIONS.store(observations, Ordering::SeqCst);
            crate::MoltObject::none().bits()
        }
    }

    #[test]
    fn retiring_class_weakref_callback_cannot_rearm_but_can_read_and_retain_class() {
        crate::test_support::RuntimeTestTransaction::with_trusted_fresh_runtime(|| {
            crate::with_gil_entry_nopanic!(py, {
                let target = crate::builtin_classes(py).int;
                let reference = crate::builtin_classes(py).reference_type;
                let reference_ptr = crate::obj_from_bits(reference).as_ptr().unwrap();
                let retry = unsafe { crate::alloc_instance_for_class(py, reference_ptr) };
                let callback_ptr = crate::builtins::functions::alloc_runtime_function_obj(
                    py,
                    test_fn_ref!(observe_retiring_class_weakref),
                    1,
                );
                assert!(!callback_ptr.is_null());
                let callback = crate::MoltObject::from_ptr(callback_ptr).bits();
                RETIRING_TARGET.store(target, Ordering::SeqCst);
                RETIRING_RETRY_WEAK.store(retry, Ordering::SeqCst);
                RETIRING_CALLBACK.store(callback, Ordering::SeqCst);
                RETIRING_OBSERVATIONS.store(0, Ordering::SeqCst);
                RETIRING_CALLBACK_CALLS.store(0, Ordering::SeqCst);
                let weak = crate::builtins::weakref_type::molt_weakref_new_attached_body(
                    py, reference, target, callback,
                );
                let cached = crate::builtins::weakref_type::molt_weakref_new_attached_body(
                    py,
                    reference,
                    target,
                    crate::MoltObject::none().bits(),
                );
                assert!(crate::obj_from_bits(weak).as_ptr().is_some());
                assert!(crate::obj_from_bits(cached).as_ptr().is_some());
                assert!(!crate::exception_pending(py));

                let mut retirement = crate::object::class_storage::RuntimeClassRetirement::new();
                assert!(retirement.include(py, [target]));
                assert_eq!(RETIRING_CALLBACK_CALLS.load(Ordering::SeqCst), 1);
                assert_eq!(RETIRING_OBSERVATIONS.load(Ordering::SeqCst), 127);
                assert!(
                    crate::obj_from_bits(crate::object::weakref::molt_weakref_get_attached_body(
                        py, cached
                    ))
                    .is_none()
                );
                assert!(
                    crate::obj_from_bits(crate::molt_weakref_find_nocallback_attached_body(
                        py, target
                    ))
                    .is_none()
                );
                assert!(!crate::exception_pending(py));

                // Rejection neither corrupts the candidate weakref nor closes
                // unrelated targets: the same object can still register normally.
                let ordinary = crate::object::builders::alloc_set_with_entries(py, &[]);
                assert!(!ordinary.is_null());
                let ordinary_bits = crate::bits_from_ptr(ordinary);
                assert_eq!(
                    crate::molt_weakref_register_attached_body(
                        py,
                        retry,
                        ordinary_bits,
                        crate::MoltObject::none().bits()
                    ),
                    crate::MoltObject::from_bool(true).bits()
                );
                for bits in [retry, ordinary_bits, weak, cached, callback] {
                    crate::dec_ref_bits(py, bits);
                }
                retirement.release_pins(py);
                RETIRING_TARGET.store(0, Ordering::SeqCst);
                RETIRING_RETRY_WEAK.store(0, Ordering::SeqCst);
                RETIRING_CALLBACK.store(0, Ordering::SeqCst);
            });
        });
    }

    #[test]
    fn retiring_class_closes_cached_constructor_before_existing_links_are_detached() {
        crate::test_support::RuntimeTestTransaction::with_trusted_fresh_runtime(|| {
            crate::with_gil_entry_nopanic!(py, {
                let target = crate::builtin_classes(py).int;
                let target_ptr = crate::obj_from_bits(target).as_ptr().unwrap();
                let reference = crate::builtin_classes(py).reference_type;
                let weak = crate::builtins::weakref_type::molt_weakref_new_attached_body(
                    py,
                    reference,
                    target,
                    crate::MoltObject::none().bits(),
                );
                assert!(crate::obj_from_bits(weak).as_ptr().is_some());
                unsafe { crate::object::class_begin_runtime_retirement(target_ptr) };
                assert!(
                    crate::obj_from_bits(crate::molt_weakref_find_nocallback_attached_body(
                        py, target
                    ))
                    .is_none()
                );
                assert!(
                    crate::obj_from_bits(
                        crate::builtins::weakref_type::molt_weakref_new_attached_body(
                            py,
                            reference,
                            target,
                            crate::MoltObject::none().bits()
                        )
                    )
                    .is_none()
                );
                assert!(take_retiring_registration_error(py));
                // Weak-container insertion is another admission path through an
                // existing weakref. Cookie rejection must roll back its new entry.
                let container = crate::object::weak_container::molt_weakcontainer_new_attached_body(
                    py,
                    crate::MoltObject::from_int(3).bits(),
                );
                assert!(crate::obj_from_bits(container).as_ptr().is_some());
                crate::object::weak_container::molt_weakcontainer_store_commit_attached_body(
                    py,
                    container,
                    target,
                    target,
                    weak,
                    crate::MoltObject::from_int(0).bits(),
                );
                assert!(crate::exception_pending(py));
                crate::clear_exception(py);
                assert!(super::weakref_container_cookie(py, weak).is_none());
                assert_eq!(
                    crate::to_i64(crate::obj_from_bits(
                        crate::object::weak_container::molt_weakcontainer_len_attached_body(
                            py, container
                        )
                    )),
                    Some(0)
                );
                crate::dec_ref_bits(py, container);
                // Existing weakrefs can still upgrade their live target until the
                // retirement transaction publishes target death for the cohort.
                let retained = weakref_peek_owned(py, weak).expect("existing target remains live");
                assert_eq!(retained, target);
                crate::dec_ref_bits(py, retained);
                let mut retirement = crate::object::class_storage::RuntimeClassRetirement::new();
                assert!(retirement.include(py, [target]));
                assert!(weakref_peek_owned(py, weak).is_none());
                crate::dec_ref_bits(py, weak);
                retirement.release_pins(py);
                assert!(!crate::exception_pending(py));
            });
        });
    }

    #[test]
    fn weakref_registry_entry_stays_cache_compact() {
        assert_eq!(
            std::mem::size_of::<Option<WeakContainerCookie>>(),
            std::mem::size_of::<WeakContainerCookie>(),
            "the nonzero state handle must provide the Option niche",
        );
        assert!(
            std::mem::size_of::<crate::state::runtime_state::WeakRefEntry>() <= 48,
            "every registered weakref should leave headroom within one cache line",
        );
    }

    #[test]
    fn seeded_hash_is_idempotent_and_survives_target_death() {
        let _lock = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(_py, {
            let reference_type_bits = crate::builtins::classes::builtin_classes(_py).reference_type;
            let reference_type_ptr = crate::obj_from_bits(reference_type_bits)
                .as_ptr()
                .expect("reference type ptr");
            let target_ptr = crate::object::builders::alloc_set_with_entries(_py, &[]);
            let target_bits = crate::bits_from_ptr(target_ptr);
            let weak_bits = unsafe { crate::alloc_instance_for_class(_py, reference_type_ptr) };
            assert_eq!(
                crate::molt_weakref_register_attached_body(
                    _py,
                    weak_bits,
                    target_bits,
                    crate::MoltObject::none().bits(),
                ),
                crate::MoltObject::from_bool(true).bits(),
            );
            assert!(weakref_seed_cached_hash(_py, weak_bits, target_bits, 313));
            assert!(weakref_seed_cached_hash(_py, weak_bits, target_bits, 313));
            assert!(!weakref_seed_cached_hash(_py, weak_bits, target_bits, 919));
            assert!(!weakref_seed_cached_hash(
                _py,
                weak_bits,
                crate::MoltObject::none().bits(),
                313,
            ));
            crate::dec_ref_bits(_py, target_bits);
            assert_eq!(weakref_cached_hash_or_compute(_py, weak_bits), 313);
            // A dead referent leaves the registration and its hash intact.
            // Clearing the weakref itself retires both before releasing edges.
            let mut detached = super::DetachedEdgeSink::try_with_capacities(0, 0).unwrap();
            super::weakref_object_detach_owned_edges(
                _py,
                crate::obj_from_bits(weak_bits).as_ptr().unwrap(),
                &mut detached,
            );
            detached.release_all(_py);
            assert_eq!(weakref_cached_hash_or_compute(_py, weak_bits), -1);
            assert!(crate::exception_pending(_py));
            crate::clear_exception(_py);

            let next = crate::object::builders::alloc_set_with_entries(_py, &[]);
            let next_bits = crate::MoltObject::from_ptr(next).bits();
            let register = || {
                crate::molt_weakref_register_attached_body(
                    _py,
                    weak_bits,
                    next_bits,
                    crate::MoltObject::none().bits(),
                )
            };
            assert_eq!(register(), crate::MoltObject::from_bool(true).bits());
            assert!(weakref_seed_cached_hash(_py, weak_bits, next_bits, 919));
            assert_eq!(register(), crate::MoltObject::from_bool(false).bits());
            assert_eq!(weakref_cached_hash_or_compute(_py, weak_bits), 919);
            crate::dec_ref_bits(_py, next_bits);
            crate::dec_ref_bits(_py, weak_bits);
        });
    }

    #[test]
    fn registration_does_not_retain_the_weakref_object() {
        let _lock = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(_py, {
            let reference_type_bits = crate::builtins::classes::builtin_classes(_py).reference_type;
            let reference_type_ptr = crate::obj_from_bits(reference_type_bits)
                .as_ptr()
                .expect("reference type ptr");
            let target_ptr = crate::object::builders::alloc_set_with_entries(_py, &[]);
            let target_bits = crate::bits_from_ptr(target_ptr);
            let weak_bits = unsafe { crate::alloc_instance_for_class(_py, reference_type_ptr) };
            let weak_ptr = crate::obj_from_bits(weak_bits)
                .as_ptr()
                .expect("weakref ptr");
            assert_eq!(
                unsafe { (*crate::header_from_obj_ptr(weak_ptr)).ref_count_snapshot() },
                1
            );
            assert_eq!(
                crate::molt_weakref_register_attached_body(
                    _py,
                    weak_bits,
                    target_bits,
                    crate::MoltObject::none().bits(),
                ),
                crate::MoltObject::from_bool(true).bits(),
            );
            assert_eq!(
                unsafe { (*crate::header_from_obj_ptr(weak_ptr)).ref_count_snapshot() },
                1
            );
            crate::dec_ref_bits(_py, weak_bits);
            assert!(
                !crate::runtime_state(_py)
                    .weakrefs
                    .lock()
                    .unwrap()
                    .by_ref
                    .contains_key(&crate::PtrSlot(weak_ptr))
            );
            crate::dec_ref_bits(_py, target_bits);
        });
    }

    #[test]
    fn registry_lookup_family_retains_live_edges_once_and_rejects_terminal_objects() {
        let _lock = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(_py, {
            let reference_type_bits = crate::builtins::classes::builtin_classes(_py).reference_type;
            let reference_type_ptr = crate::obj_from_bits(reference_type_bits)
                .as_ptr()
                .expect("reference type ptr");
            let target_ptr = crate::object::builders::alloc_set_with_entries(_py, &[]);
            let target_bits = crate::bits_from_ptr(target_ptr);
            let weak_bits = unsafe { crate::alloc_instance_for_class(_py, reference_type_ptr) };
            let weak_ptr = crate::obj_from_bits(weak_bits)
                .as_ptr()
                .expect("weakref ptr");
            let target_header = unsafe { crate::header_from_obj_ptr(target_ptr) };
            let weak_header = unsafe { crate::header_from_obj_ptr(weak_ptr) };
            assert_eq!(
                crate::molt_weakref_register_attached_body(
                    _py,
                    weak_bits,
                    target_bits,
                    crate::MoltObject::none().bits(),
                ),
                crate::MoltObject::from_bool(true).bits(),
            );

            // Simulate another constructor winning between lookup and
            // registration. Only its handle may be visible in the snapshot.
            let contender = unsafe { crate::alloc_instance_for_class(_py, reference_type_ptr) };
            let Some(super::WeakRegistration::Existing(winner)) = super::register_weakref(
                _py,
                contender,
                target_bits,
                crate::MoltObject::none().bits(),
            ) else {
                panic!("duplicate basic registration");
            };
            assert_eq!(winner, weak_bits);
            assert_eq!(unsafe { (*weak_header).ref_count_snapshot() }, 2);
            crate::dec_ref_bits(_py, contender);
            crate::dec_ref_bits(_py, winner);

            let owned_target = weakref_peek_owned(_py, weak_bits).expect("live target pin");
            assert_eq!(owned_target, target_bits);
            assert_eq!(unsafe { (*target_header).ref_count_snapshot() }, 2);
            crate::dec_ref_bits(_py, owned_target);

            for lookup in [
                crate::molt_weakref_get as unsafe extern "C" fn(u64, u64) -> u64,
                crate::molt_weakref_peek as unsafe extern "C" fn(u64, u64) -> u64,
            ] {
                let owned_target = unsafe { lookup(_py.attached_context(), weak_bits) };
                assert_eq!(owned_target, target_bits);
                assert_eq!(unsafe { (*target_header).ref_count_snapshot() }, 2);
                crate::dec_ref_bits(_py, owned_target);
            }

            let snapshot = weakref_snapshot_for_target(
                _py,
                super::GcNode::Runtime(crate::PtrSlot(target_ptr)),
            )
            .expect("weakref snapshot");
            assert_eq!(snapshot, [weak_bits]);
            assert_eq!(unsafe { (*weak_header).ref_count_snapshot() }, 2);
            crate::dec_ref_bits(_py, snapshot[0]);

            let cached = crate::molt_weakref_find_nocallback_attached_body(_py, target_bits);
            assert_eq!(cached, weak_bits);
            assert_eq!(unsafe { (*weak_header).ref_count_snapshot() }, 2);
            crate::dec_ref_bits(_py, cached);

            let head = weakref_head_for_target(_py, target_bits);
            assert_eq!(head, weak_bits);
            assert_eq!(unsafe { (*weak_header).ref_count_snapshot() }, 2);
            crate::dec_ref_bits(_py, head);

            unsafe {
                (*target_header).fetch_or_flags(crate::object::HEADER_FLAG_REVIVAL_WINDOW);
            }
            assert_eq!(weakref_peek_owned(_py, weak_bits), None);
            unsafe {
                (*target_header).fetch_and_flags(!crate::object::HEADER_FLAG_REVIVAL_WINDOW);
                (*target_header).fetch_or_flags(crate::object::HEADER_FLAG_DEALLOCATING);
            }
            assert_eq!(weakref_peek_owned(_py, weak_bits), None);
            assert_eq!(
                crate::object::weakref::molt_weakref_get_attached_body(_py, weak_bits),
                crate::MoltObject::none().bits(),
            );
            assert_eq!(
                crate::object::weakref::molt_weakref_peek_attached_body(_py, weak_bits),
                crate::MoltObject::none().bits(),
            );
            unsafe {
                (*target_header).fetch_and_flags(!crate::object::HEADER_FLAG_DEALLOCATING);
                (*weak_header).fetch_or_flags(crate::object::HEADER_FLAG_DEALLOCATING);
            }
            assert!(
                weakref_snapshot_for_target(
                    _py,
                    super::GcNode::Runtime(crate::PtrSlot(target_ptr))
                )
                .expect("terminal weakref snapshot")
                .is_empty()
            );
            assert_eq!(
                crate::molt_weakref_find_nocallback_attached_body(_py, target_bits),
                crate::MoltObject::none().bits(),
            );
            assert_eq!(
                weakref_head_for_target(_py, target_bits),
                crate::MoltObject::none().bits(),
            );
            unsafe {
                (*weak_header).fetch_and_flags(!crate::object::HEADER_FLAG_DEALLOCATING);
            }

            assert_eq!(unsafe { (*target_header).ref_count_snapshot() }, 1);
            assert_eq!(unsafe { (*weak_header).ref_count_snapshot() }, 1);
            crate::dec_ref_bits(_py, weak_bits);
            crate::dec_ref_bits(_py, target_bits);
        });
    }

    #[test]
    fn registry_live_retain_preserves_immortal_referent_semantics() {
        let _lock = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(_py, {
            let reference_type_bits = crate::builtins::classes::builtin_classes(_py).reference_type;
            let reference_type_ptr = crate::obj_from_bits(reference_type_bits)
                .as_ptr()
                .expect("reference type ptr");
            let target_ptr = crate::object::builders::alloc_set_with_entries(_py, &[]);
            let target_bits = crate::bits_from_ptr(target_ptr);
            let target_header = unsafe { crate::header_from_obj_ptr(target_ptr) };
            unsafe {
                (*target_header).make_immortal();
            }
            assert_ne!(
                unsafe { (*target_header).load_synchronized_flags() }
                    & crate::object::HEADER_FLAG_IMMORTAL,
                0,
            );
            let before = unsafe { (*target_header).ref_count_snapshot() };
            let weak_bits = unsafe { crate::alloc_instance_for_class(_py, reference_type_ptr) };
            assert_eq!(
                crate::molt_weakref_register_attached_body(
                    _py,
                    weak_bits,
                    target_bits,
                    crate::MoltObject::none().bits(),
                ),
                crate::MoltObject::from_bool(true).bits(),
            );
            let owned_target = weakref_peek_owned(_py, weak_bits).expect("immortal target pin");
            assert_eq!(owned_target, target_bits);
            assert_eq!(unsafe { (*target_header).ref_count_snapshot() }, before);
            crate::dec_ref_bits(_py, owned_target);
            crate::dec_ref_bits(_py, weak_bits);
            crate::object::release_shutdown_owned_bits(_py, target_bits);
        });
    }

    #[test]
    fn terminal_weakref_suppresses_callback_and_releases_transferred_edge() {
        let _lock = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(_py, {
            let callback_ptr = crate::object::builders::alloc_set_with_entries(_py, &[]);
            let callback_bits = crate::bits_from_ptr(callback_ptr);
            let callback_header = unsafe { crate::header_from_obj_ptr(callback_ptr) };
            crate::inc_ref_bits(_py, callback_bits);
            assert_eq!(unsafe { (*callback_header).ref_count_snapshot() }, 2);
            super::run_pending_weak_death(
                _py,
                super::PendingWeakDeath {
                    weak_bits: None,
                    callback_bits: Some(callback_bits),
                    cookie: None,
                },
            );
            assert!(!crate::exception_pending(_py));
            assert_eq!(unsafe { (*callback_header).ref_count_snapshot() }, 1);
            crate::dec_ref_bits(_py, callback_bits);
        });
    }

    #[test]
    fn builtin_weakrefability_table_is_explicit_and_fail_closed() {
        for type_id in [
            crate::TYPE_ID_FUNCTION,
            crate::TYPE_ID_MODULE,
            crate::TYPE_ID_TYPE,
            crate::TYPE_ID_GENERATOR,
            crate::TYPE_ID_ASYNC_GENERATOR,
            crate::TYPE_ID_SET,
            crate::TYPE_ID_FROZENSET,
            crate::TYPE_ID_CODE,
            crate::TYPE_ID_MEMORYVIEW,
            crate::TYPE_ID_GENERIC_ALIAS,
            crate::TYPE_ID_BOUND_METHOD,
        ] {
            assert_eq!(
                crate::object::heap_weakref_policy(type_id),
                Some(crate::object::HeapWeakrefPolicy::Allow)
            );
        }
        for type_id in [
            crate::TYPE_ID_STRING,
            crate::TYPE_ID_DICT,
            crate::TYPE_ID_TUPLE,
            crate::TYPE_ID_BYTES,
            crate::TYPE_ID_BYTEARRAY,
            crate::TYPE_ID_RANGE,
            crate::TYPE_ID_SLICE,
            crate::TYPE_ID_EXCEPTION,
            crate::TYPE_ID_SUPER,
            crate::TYPE_ID_ENUMERATE,
            crate::TYPE_ID_ZIP,
            crate::TYPE_ID_MAP,
            crate::TYPE_ID_FILTER,
            crate::TYPE_ID_ITER,
            crate::TYPE_ID_WEAK_CONTAINER_STATE,
        ] {
            assert_eq!(
                crate::object::heap_weakref_policy(type_id),
                Some(crate::object::HeapWeakrefPolicy::Deny)
            );
        }
        // Wrapper subclasses carry their sealed class policy; the native
        // prefix alone must not categorically deny subclass weakrefs.
        for type_id in [
            crate::TYPE_ID_OBJECT,
            crate::TYPE_ID_LIST,
            crate::TYPE_ID_FOREIGN,
            crate::TYPE_ID_PROPERTY,
            crate::TYPE_ID_STATICMETHOD,
            crate::TYPE_ID_CLASSMETHOD,
        ] {
            assert_eq!(
                crate::object::heap_weakref_policy(type_id),
                Some(crate::object::HeapWeakrefPolicy::Class)
            );
        }
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            let none = crate::MoltObject::none().bits();
            let wrappers = [
                crate::object::builders::alloc_property_obj(py, none, none, none),
                crate::object::builders::alloc_staticmethod_obj(py, none),
                crate::object::builders::alloc_classmethod_obj(py, none),
            ];
            for ptr in wrappers {
                assert!(!ptr.is_null());
                let bits = crate::MoltObject::from_ptr(ptr).bits();
                assert!(crate::is_builtin_class_bits(
                    py,
                    crate::type_of_bits(py, bits)
                ));
                assert!(!super::object_supports_weakrefs(py, bits));
                let weak = crate::builtins::weakref_type::molt_weakref_new_attached_body(
                    py,
                    crate::builtin_classes(py).reference_type,
                    bits,
                    none,
                );
                assert!(crate::obj_from_bits(weak).is_none());
                let exception = crate::builtins::exceptions::exception_last_bits_noinc(py)
                    .and_then(|bits| crate::obj_from_bits(bits).as_ptr())
                    .expect("exact builtin wrapper weakref rejection");
                assert_eq!(
                    unsafe { crate::object_class_bits(exception) },
                    crate::builtins::exceptions::exception_class_bits(
                        py,
                        crate::BuiltinExc::TypeError
                    )
                );
                crate::clear_exception(py);
                crate::dec_ref_bits(py, bits);
            }
        });
    }

    #[test]
    fn cookie_pin_rejects_terminal_state_and_retains_live_state() {
        let _lock = crate::test_support::RuntimeTestTransaction::new();
        let fixture_execution = crate::concurrency::RuntimeExecutionGuard::enter();
        let py = fixture_execution.token();

        let state_bits = crate::object::weak_container::molt_weakcontainer_new_attached_body(
            py,
            crate::MoltObject::from_int(1).bits(),
        );
        crate::with_gil_entry_nopanic!(_py, {
            let state_ptr = crate::obj_from_bits(state_bits)
                .as_ptr()
                .expect("state ptr");
            let header = unsafe { crate::header_from_obj_ptr(state_ptr) };
            let cookie = WeakContainerCookie::new(
                state_bits,
                super::WeakEntryId {
                    slot: molt_codegen_abi::WeakSlot::from_index(0).expect("first weak slot"),
                    generation: molt_codegen_abi::WeakEntryGeneration::INITIAL,
                },
            )
            .expect("heap state bits are nonzero");
            assert!(try_pin_cookie_state(cookie));
            assert_eq!(unsafe { (*header).ref_count_snapshot() }, 2);
            crate::dec_ref_bits(_py, state_bits);
            unsafe {
                (*header).fetch_or_flags(crate::object::HEADER_FLAG_DEALLOCATING);
            }
            assert!(!try_pin_cookie_state(cookie));
            unsafe {
                (*header).fetch_and_flags(!crate::object::HEADER_FLAG_DEALLOCATING);
            }
            crate::dec_ref_bits(_py, state_bits);
        });
    }

    #[test]
    fn container_cookie_unlinks_for_both_gc_clear_orders() {
        let _lock = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(_py, {
            let reference_type_bits = crate::builtins::classes::builtin_classes(_py).reference_type;
            let reference_type_ptr = crate::obj_from_bits(reference_type_bits)
                .as_ptr()
                .expect("object class ptr");
            for weakref_first in [true, false] {
                let state_bits =
                    crate::object::weak_container::molt_weakcontainer_new_attached_body(
                        _py,
                        crate::MoltObject::from_int(3).bits(),
                    );
                let target_ptr = crate::object::builders::alloc_set_with_entries(_py, &[]);
                let weak_bits = unsafe { crate::alloc_instance_for_class(_py, reference_type_ptr) };
                let weak_ptr = crate::obj_from_bits(weak_bits)
                    .as_ptr()
                    .expect("weakref instance ptr");
                assert!(!target_ptr.is_null() && !weak_ptr.is_null());
                let target_bits = crate::bits_from_ptr(target_ptr);
                crate::molt_weakref_register_attached_body(
                    _py,
                    weak_bits,
                    target_bits,
                    crate::MoltObject::none().bits(),
                );
                assert_eq!(
                    unsafe { crate::object_type_id(weak_ptr) },
                    crate::TYPE_ID_WEAKREF
                );
                crate::object::weak_container::molt_weakcontainer_store_commit_attached_body(
                    _py,
                    state_bits,
                    target_bits,
                    target_bits,
                    weak_bits,
                    crate::MoltObject::from_int(0).bits(),
                );

                if weakref_first {
                    let mut sink = super::DetachedEdgeSink::try_with_capacities(3, 0)
                        .expect("weakref test sink allocation");
                    super::weakref_object_detach_owned_edges(_py, weak_ptr, &mut sink);
                    sink.release_all(_py);
                    assert_eq!(
                        crate::to_i64(crate::obj_from_bits(
                            crate::object::weak_container::molt_weakcontainer_len_attached_body(
                                _py, state_bits,
                            )
                        )),
                        Some(0),
                    );
                    crate::object::weak_container::molt_weakcontainer_clear_attached_body(
                        _py, state_bits,
                    );
                } else {
                    crate::object::weak_container::molt_weakcontainer_clear_attached_body(
                        _py, state_bits,
                    );
                    let mut sink = super::DetachedEdgeSink::try_with_capacities(3, 0)
                        .expect("weakref test sink allocation");
                    super::weakref_object_detach_owned_edges(_py, weak_ptr, &mut sink);
                    sink.release_all(_py);
                }

                crate::dec_ref_bits(_py, weak_bits);
                crate::dec_ref_bits(_py, target_bits);
                crate::dec_ref_bits(_py, state_bits);
            }
        });
    }
}
