//! `collections.deque` and its two iterators.
//!
//! Pinned CPython Modules/_collectionsmodule.c owns the order of calls, errors
//! and mutation checks. The items sit in a ring buffer, so an index costs O(1)
//! where CPython walks 64-item blocks. Every method holds no borrow of the ring
//! while Python code can run.
use crate::TypeNameForm;
use crate::builtins::type_names::{class_type_name, object_type_name};
use std::collections::VecDeque;

use super::{boxed_or_default, fixed, heap_layout, none, object_bits, owned, shaped, variadic};
use crate::builtins::classes::class_short_name;
use crate::builtins::functions::native_callable::NativeCallableKind as Kind;
use crate::builtins::methods::not_implemented_bits;
use crate::builtins::native_arguments::NativeArguments;
use crate::builtins::numbers::{
    index_ssize_from_obj, int_bits_from_i64, sequence_index_i64_with_type_error,
};
use crate::builtins::types::{
    configure_runtime_class_methods, init_cached_runtime_class_configured,
};
use crate::object::ObjectShapeId;
use crate::object::class_storage::{class_declare_native_protocols, class_install_pattern_flags};
use crate::object::iterable::OwnedIterator;
use crate::object::ops_arith::native_slots::SequenceConcatKind;
use crate::object::ops_compare::{
    CompareBoolOutcome, CompareOp, compare_object_eq_bool, rich_compare_bool, rich_compare_op_bool,
};
use crate::object::ops_sys::runtime_target_minor;
use crate::*;
use molt_cpython_abi::abi_types::Py_TPFLAGS_SEQUENCE;
use molt_scalar::comparison::RichCompareOp;

const MUTATED: &str = "deque mutated during iteration";

/// Zeroed storage is an empty, unbounded deque, as `deque.__new__` makes it.
#[repr(C)]
struct Deque {
    /// Absent until the first item arrives and after retirement.
    #[expect(
        clippy::box_collection,
        reason = "zeroed storage must be a valid value: None of a box is zero, None of a VecDeque is not"
    )]
    items: Option<Box<VecDeque<u64>>>,
    /// Changes with every structural change; iterators and searches compare it.
    state: u64,
    /// `maxlen + 1`, or zero for no limit.
    limit: u64,
}

impl Deque {
    fn len(&self) -> usize {
        self.items.as_ref().map_or(0, |items| items.len())
    }

    fn maxlen(&self) -> Option<usize> {
        self.limit.checked_sub(1).map(|limit| limit as usize)
    }

    fn get(&self, index: usize) -> Option<u64> {
        self.items.as_ref()?.get(index).copied()
    }
}

#[repr(C)]
struct DequeIterator {
    /// Zero only after retirement.
    deque: u64,
    state: u64,
    /// The items still to give. The position follows from it.
    remaining: u64,
}

pub(super) unsafe fn visit(ptr: *mut u8, visit: impl FnMut(u64)) {
    if let Some(items) = unsafe { &(*ptr.cast::<Deque>()).items } {
        items.iter().copied().for_each(visit);
    }
}

pub(super) unsafe fn detach(ptr: *mut u8, detach: impl FnMut(u64)) {
    if let Some(items) = unsafe { (*ptr.cast::<Deque>()).items.take() } {
        items.into_iter().for_each(detach);
    }
}

pub(super) unsafe fn visit_iterator(ptr: *mut u8, mut visit: impl FnMut(u64)) {
    let deque = unsafe { (*ptr.cast::<DequeIterator>()).deque };
    if deque != 0 {
        visit(deque);
    }
}

pub(super) unsafe fn detach_iterator(ptr: *mut u8, mut detach: impl FnMut(u64)) {
    let deque = unsafe { std::mem::take(&mut (*ptr.cast::<DequeIterator>()).deque) };
    if deque != 0 {
        detach(deque);
    }
}

fn deque_ptr(bits: u64) -> Option<*mut Deque> {
    shaped(bits, ObjectShapeId::CollectionsDeque)
}

/// The deque behind a method receiver. Method admission refuses others first.
fn receiver(py: &PyToken<'_>, bits: u64) -> Option<*mut Deque> {
    deque_ptr(bits).or_else(|| {
        raise_exception(
            py,
            BuiltinExc::TypeError,
            "descriptor requires a 'collections.deque' object",
        )
    })
}

fn raise(py: &PyToken<'_>, kind: BuiltinExc, text: &str) -> u64 {
    raise_exception(py, kind, text)
}

fn truth(outcome: CompareBoolOutcome, not_comparable: bool) -> Option<bool> {
    match outcome {
        CompareBoolOutcome::True => Some(true),
        CompareBoolOutcome::False => Some(false),
        CompareBoolOutcome::NotComparable => Some(not_comparable),
        CompareBoolOutcome::Error => None,
    }
}

/// `PyObject_RichCompareBool(left, right, Py_EQ)`: identity is equality.
fn equal(py: &PyToken<'_>, left: u64, right: u64) -> Option<bool> {
    let outcome = compare_object_eq_bool(py, obj_from_bits(left), obj_from_bits(right));
    truth(outcome, false)
}

/// `PyObject_RichCompareBool(left, right, op)` for two different objects.
fn compare(py: &PyToken<'_>, left: u64, right: u64, op: RichCompareOp) -> Option<bool> {
    let (left, right) = (obj_from_bits(left), obj_from_bits(right));
    let ordered = |op| truth(rich_compare_op_bool(py, left, right, op), false);
    match op {
        RichCompareOp::Eq => equal(py, left.bits(), right.bits()),
        RichCompareOp::Ne => truth(rich_compare_bool(py, left, right, op), true),
        RichCompareOp::Lt => ordered(CompareOp::Lt),
        RichCompareOp::Le => ordered(CompareOp::Le),
        RichCompareOp::Gt => ordered(CompareOp::Gt),
        RichCompareOp::Ge => ordered(CompareOp::Ge),
    }
}

/// Adds an owned item at one end and trims the other to `maxlen`.
fn push(py: &PyToken<'_>, deque: *mut Deque, item: u64, left: bool) -> bool {
    let removed = {
        let deque = unsafe { &mut *deque };
        let limit = deque.maxlen();
        let Some(items) = boxed_or_default(&mut deque.items) else {
            dec_ref_bits(py, item);
            let _ = raise(py, BuiltinExc::MemoryError, "");
            return false;
        };
        // A full deque drops first, so that its ring does not grow.
        let removed = match limit {
            Some(0) => Some(item),
            Some(limit) if items.len() >= limit && left => items.pop_back(),
            Some(limit) if items.len() >= limit => items.pop_front(),
            _ => None,
        };
        if limit != Some(0) {
            if items.try_reserve(1).is_err() {
                dec_ref_bits(py, item);
                let _ = raise(py, BuiltinExc::MemoryError, "");
                return false;
            }
            if left {
                items.push_front(item);
            } else {
                items.push_back(item);
            }
        }
        deque.state += 1;
        removed
    };
    if let Some(removed) = removed {
        dec_ref_bits(py, removed);
    }
    true
}

fn clear(py: &PyToken<'_>, deque: *mut Deque) {
    let items = {
        let deque = unsafe { &mut *deque };
        if deque.len() == 0 {
            return;
        }
        deque.state += 1;
        deque.items.take()
    };
    for item in items.into_iter().flat_map(|items| items.into_iter()) {
        dec_ref_bits(py, item);
    }
}

fn extend(py: &PyToken<'_>, bits: u64, iterable: u64, left: bool) -> bool {
    let Some(deque) = receiver(py, bits) else {
        return false;
    };
    let snapshot;
    let source = if bits == iterable {
        let Some(list) = (unsafe { crate::object::ops::list_from_iter_bits(py, iterable) }) else {
            return false;
        };
        snapshot = owned(py, list);
        snapshot.bits()
    } else {
        iterable
    };
    let Some(mut iterator) = OwnedIterator::new(py, source) else {
        return false;
    };
    let discard = unsafe { (*deque).maxlen() } == Some(0);
    loop {
        match iterator.next() {
            Ok(Some(item)) if discard => dec_ref_bits(py, item),
            Ok(Some(item)) => {
                if !push(py, deque, item, left) {
                    return false;
                }
            }
            Ok(None) => return true,
            Err(_) => return false,
        }
    }
}

fn rotate(deque: *mut Deque, steps: i64) {
    let deque = unsafe { &mut *deque };
    let Some(items) = deque.items.as_mut().filter(|items| items.len() > 1) else {
        return;
    };
    deque.state += 1;
    let right = steps.rem_euclid(items.len() as i64) as usize;
    items.rotate_right(right);
}

/// An exact deque with no items and this limit.
fn new_exact(py: &PyToken<'_>, limit: u64) -> u64 {
    let instance = match obj_from_bits(class(py)).as_ptr() {
        Some(class) => unsafe { alloc_instance_for_class(py, class) },
        None => none(),
    };
    if let Some(deque) = deque_ptr(instance) {
        unsafe { (*deque).limit = limit };
    }
    instance
}

/// A second ring with the same items, which it does not own yet. None means
/// that memory ran out.
fn same_items(items: &VecDeque<u64>, capacity: usize) -> Option<VecDeque<u64>> {
    let mut ring = VecDeque::new();
    ring.try_reserve_exact(capacity.max(items.len())).ok()?;
    ring.extend(items);
    Some(ring)
}

fn copy(py: &PyToken<'_>, bits: u64) -> u64 {
    let Some(deque) = receiver(py, bits) else {
        return none();
    };
    let kind = type_of_bits(py, bits);
    if kind == class(py) {
        let result = owned(py, new_exact(py, unsafe { (*deque).limit }));
        let Some(target) = deque_ptr(result.bits()) else {
            return none();
        };
        // The new object could run a collection, so the items are read now.
        if let Some(items) = unsafe { (*deque).items.as_ref() } {
            let ring = same_items(items, items.len());
            let slot = boxed_or_default(unsafe { &mut (*target).items });
            let (Some(ring), Some(slot)) = (ring, slot) else {
                return raise(py, BuiltinExc::MemoryError, "");
            };
            ring.iter().for_each(|&item| inc_ref_bits(py, item));
            *slot = ring;
        }
        return result.into_bits();
    }
    let result = match unsafe { (*deque).maxlen() } {
        None => unsafe { call_callable1(py, kind, bits) },
        Some(maxlen) => {
            let maxlen = owned(py, int_bits_from_i64(py, maxlen as i64));
            unsafe { call_callable2(py, kind, bits, maxlen.bits()) }
        }
    };
    if exception_pending(py) {
        return none();
    }
    if deque_ptr(result).is_none() {
        let result = owned(py, result);
        return raise(
            py,
            BuiltinExc::TypeError,
            &format!(
                "{}() must return a deque, not {}",
                class_type_name(py, TypeNameForm::TpName200, kind),
                object_type_name(py, TypeNameForm::TpName200, result.bits()),
            ),
        );
    }
    result
}

fn repeat_in_place(py: &PyToken<'_>, bits: u64, count: i64) -> bool {
    let Some(deque) = receiver(py, bits) else {
        return false;
    };
    let size = unsafe { (*deque).len() };
    if size == 0 || count == 1 {
        return true;
    }
    if count <= 0 {
        clear(py, deque);
        return true;
    }
    let memory_error = || {
        let _ = raise(py, BuiltinExc::MemoryError, "");
        false
    };
    let deque = unsafe { &mut *deque };
    let limit = deque.maxlen();
    let Some(items) = deque.items.as_mut() else {
        return true;
    };
    // Wide arithmetic: the count can exceed a 32-bit address.
    let total = size as u128 * count as u128;
    if size > 1 && total > isize::MAX as u128 {
        return memory_error();
    }
    // The kept items are the last `keep` of the repeated sequence.
    let keep = limit.map_or(total, |limit| total.min(limit as u128));
    let mut repeated = VecDeque::new();
    if usize::try_from(keep).map_or(true, |keep| repeated.try_reserve_exact(keep).is_err()) {
        return memory_error();
    }
    for position in total - keep..total {
        let item = items[(position % size as u128) as usize];
        inc_ref_bits(py, item);
        repeated.push_back(item);
    }
    deque.state += 1;
    let old = std::mem::replace(&mut **items, repeated);
    for item in old {
        dec_ref_bits(py, item);
    }
    true
}

/// Compares each item with `value` until one is equal. The item is held during
/// the call, and a structural change by that call raises `mutated`.
fn find(
    py: &PyToken<'_>,
    deque: *mut Deque,
    value: u64,
    range: std::ops::Range<usize>,
    check: MutationCheck,
) -> Result<Option<usize>, ()> {
    let state = unsafe { (*deque).state };
    for position in range {
        let Some(item) = (unsafe { (*deque).get(position) }) else {
            return Ok(None);
        };
        let item = owned_copy(py, item);
        let equal = equal(py, item.bits(), value);
        drop(item);
        let equal = equal.ok_or(())?;
        let changed = unsafe { (*deque).state } != state;
        match check {
            MutationCheck::AfterMatch if equal => return Ok(Some(position)),
            MutationCheck::AfterMatch if changed => {
                let _ = raise(py, BuiltinExc::RuntimeError, MUTATED);
                return Err(());
            }
            MutationCheck::BeforeMatch if changed => {
                let _ = raise(py, BuiltinExc::IndexError, MUTATED);
                return Err(());
            }
            MutationCheck::BeforeMatch if equal => return Ok(Some(position)),
            MutationCheck::AfterMatch | MutationCheck::BeforeMatch => {}
        }
    }
    Ok(None)
}

/// `index` and `in` accept a match first; `remove` checks for a change first,
/// because it is about to use the position.
#[derive(Clone, Copy)]
enum MutationCheck {
    AfterMatch,
    BeforeMatch,
}

fn owned_copy<'a>(py: &'a PyToken<'_>, bits: u64) -> molt_runtime_core::OwnedRuntimeValue<'a> {
    molt_runtime_core::OwnedRuntimeValue::retain(py.core_token(), bits)
}

fn delete(py: &PyToken<'_>, deque: *mut Deque, position: usize) {
    let removed = {
        let deque = unsafe { &mut *deque };
        deque.state += 1;
        deque
            .items
            .as_mut()
            .and_then(|items| items.remove(position))
    };
    if let Some(removed) = removed {
        dec_ref_bits(py, removed);
    }
}

/// The position of a subscript, or `None` with the error raised.
fn position(
    py: &PyToken<'_>,
    deque: *mut Deque,
    key: u64,
    normalize_negative: bool,
) -> Option<usize> {
    let error = crate::builtins::numbers::LazyMessage(|| {
        format!(
            "sequence index must be integer, not '{}'",
            object_type_name(py, TypeNameForm::TpName200, key)
        )
    });
    let index = sequence_index_i64_with_type_error(py, key, error)?;
    let len = unsafe { (*deque).len() };
    let index = if index < 0 && normalize_negative {
        index + len as i64
    } else {
        index
    };
    usize::try_from(index)
        .ok()
        .filter(|&index| index < len)
        .or_else(|| raise_exception(py, BuiltinExc::IndexError, "deque index out of range"))
}

/// `deque_item` on native storage: None when the receiver is no deque.
pub(crate) fn native_item(
    py: &PyToken<'_>,
    bits: u64,
    key: u64,
    normalize_negative: bool,
) -> Option<Result<u64, ()>> {
    let deque = deque_ptr(bits)?;
    let item = position(py, deque, key, normalize_negative)
        .and_then(|position| unsafe { (*deque).get(position) });
    Some(item.ok_or(()).inspect(|&item| inc_ref_bits(py, item)))
}

/// `deque_len` on native storage: None when the receiver is no deque.
pub(crate) fn native_len(bits: u64) -> Option<usize> {
    deque_ptr(bits).map(|deque| unsafe { (*deque).len() })
}

pub(crate) fn class(py: &PyToken<'_>) -> u64 {
    let slot = |name, callable, arity| fixed(name, Kind::WrapperDescriptor, callable, arity);
    let method = |name, callable, arity| fixed(name, Kind::MethodDescriptor, callable, arity);
    let methods = || {
        [
            variadic(NameId::DunderNew, Kind::Constructor, fn_ref!(deque_new)).with_owner_context(),
            variadic(
                NameId::DunderInit,
                Kind::WrapperDescriptor,
                fn_ref!(deque_init),
            ),
            slot(NameId::DunderRepr, fn_ref!(deque_repr), 1),
            slot(NameId::DunderLen, fn_ref!(deque_len), 1),
            slot(NameId::DunderIter, fn_ref!(deque_iter), 1),
            slot(NameId::DunderContains, fn_ref!(deque_contains), 2),
            slot(NameId::DunderGetitem, fn_ref!(deque_getitem), 2),
            slot(NameId::DunderSetitem, fn_ref!(deque_setitem), 3),
            slot(NameId::DunderDelitem, fn_ref!(deque_delitem), 2),
            slot(NameId::DunderAdd, fn_ref!(deque_add), 2),
            slot(NameId::DunderIadd, fn_ref!(deque_iadd), 2),
            slot(NameId::DunderMul, fn_ref!(deque_mul), 2),
            slot(NameId::DunderRmul, fn_ref!(deque_mul), 2),
            slot(NameId::DunderImul, fn_ref!(deque_imul), 2),
            slot(NameId::DunderLt, fn_ref!(deque_lt), 2),
            slot(NameId::DunderLe, fn_ref!(deque_le), 2),
            slot(NameId::DunderEq, fn_ref!(deque_eq), 2),
            slot(NameId::DunderNe, fn_ref!(deque_ne), 2),
            slot(NameId::DunderGt, fn_ref!(deque_gt), 2),
            slot(NameId::DunderGe, fn_ref!(deque_ge), 2),
            fixed(
                NameId::DunderClassGetitem,
                Kind::ClassMethodDescriptor,
                fn_ref!(molt_generic_alias_new),
                2,
            ),
            method(NameId::DunderReversed, fn_ref!(deque_reversed), 1),
            method(NameId::DunderReduce, fn_ref!(deque_reduce), 1),
            method(NameId::DunderCopy, fn_ref!(deque_copy), 1),
            method(NameId::Copy, fn_ref!(deque_copy), 1),
            method(NameId::Append, fn_ref!(deque_append), 2),
            method(NameId::Appendleft, fn_ref!(deque_appendleft), 2),
            method(NameId::Extend, fn_ref!(deque_extend), 2),
            method(NameId::Extendleft, fn_ref!(deque_extendleft), 2),
            method(NameId::Pop, fn_ref!(deque_pop), 1),
            method(NameId::Popleft, fn_ref!(deque_popleft), 1),
            method(NameId::Clear, fn_ref!(deque_clear), 1),
            method(NameId::Count, fn_ref!(deque_count), 2),
            method(NameId::Insert, fn_ref!(deque_insert), 3),
            method(NameId::Remove, fn_ref!(deque_remove), 2),
            method(NameId::Reverse, fn_ref!(deque_reverse), 1),
            variadic(
                NameId::Rotate,
                Kind::MethodDescriptor,
                fn_ref!(deque_rotate),
            ),
            variadic(NameId::Index, Kind::MethodDescriptor, fn_ref!(deque_index)),
        ]
    };
    init_cached_runtime_class_configured(
        py,
        &runtime_state(py).collections.deque,
        "deque",
        heap_layout::<Deque>(ObjectShapeId::CollectionsDeque, true),
        |owner, dict| {
            // CPython sets Py_TPFLAGS_SEQUENCE, so `case [a, b]` accepts a deque.
            if let Some(class) = obj_from_bits(owner).as_ptr() {
                use molt_cpython_abi::hooks::NativeProtocolSlot as P;
                unsafe {
                    class_install_pattern_flags(class, Py_TPFLAGS_SEQUENCE);
                    class_declare_native_protocols(
                        class,
                        &[
                            P::SequenceLength,
                            P::SequenceConcat,
                            P::SequenceRepeat,
                            P::SequenceItem,
                            P::SequenceAssignItem,
                            P::SequenceContains,
                            P::SequenceInPlaceConcat,
                            P::SequenceInPlaceRepeat,
                        ],
                    );
                }
            }
            configure_runtime_class_methods(py, owner, dict, &methods())
                && publish_getter(py, owner, dict, NameId::Maxlen, fn_ref!(deque_maxlen))
                && crate::builtins::types::set_class_method(py, dict, NameId::DunderHash, none())
        },
    )
}

// `deque.__new__` ignores its arguments: `__init__` reads them.
attached!(deque_new, py, (owner, args, kwargs), {
    let class = NativeArguments::read(py, "__new__", args, kwargs)
        .and_then(|call| call.new_receiver(py, owner))
        .and_then(|class| obj_from_bits(class).as_ptr());
    match class {
        Some(class) => unsafe { alloc_instance_for_class(py, class) },
        None => none(),
    }
});

attached!(deque_init, py, (args, kwargs), {
    let Some(call) = NativeArguments::read(py, "deque", args, kwargs) else {
        return none();
    };
    let Some(bits) = call.receiver(py) else {
        return none();
    };
    let Some(binding) = call.named(py, "deque", ["iterable", "maxlen"], 0) else {
        return none();
    };
    let ([iterable, maxlen], _guards) = binding.into_parts();
    let Some(deque) = receiver(py, bits) else {
        return none();
    };
    let limit = match maxlen.filter(|&bits| !obj_from_bits(bits).is_none()) {
        None => 0,
        Some(maxlen) => {
            // CPython's PyLong_AsSsize_t: an int only, never __index__.
            if crate::builtins::numbers::index_integral_payload_bits(maxlen).is_none() {
                return raise(py, BuiltinExc::TypeError, "an integer is required");
            }
            let maxlen = index_ssize_from_obj(py, maxlen);
            if exception_pending(py) {
                return none();
            }
            if maxlen < 0 {
                return raise(py, BuiltinExc::ValueError, "maxlen must be non-negative");
            }
            maxlen as u64 + 1
        }
    };
    unsafe { (*deque).limit = limit };
    clear(py, deque);
    if let Some(iterable) = iterable {
        extend(py, bits, iterable, false);
    }
    none()
});

attached!(deque_maxlen, py, (_descriptor, bits), {
    match receiver(py, bits).and_then(|deque| unsafe { (*deque).maxlen() }) {
        Some(maxlen) => int_bits_from_i64(py, maxlen as i64),
        None => none(),
    }
});

attached!(deque_repr, py, (bits), {
    let Some(deque) = receiver(py, bits) else {
        return none();
    };
    let guard = crate::object::ops_format::ReprGuard::new(py, deque.cast());
    if !guard.active() {
        if exception_pending(py) {
            return none();
        }
        return object_bits(alloc_string(py, b"[...]"));
    }
    let maxlen = unsafe { (*deque).maxlen() };
    let Some(items) = (unsafe { crate::object::ops::list_from_iter_bits(py, bits) }) else {
        return none();
    };
    let items = owned(py, items);
    let items = owned(py, crate::molt_repr_builtin_attached_body(py, items.bits()));
    if exception_pending(py) {
        return none();
    }
    let Some(text) = crate::object::ops_format::string_obj_bytes(obj_from_bits(items.bits()))
    else {
        return none();
    };
    let mut repr = class_short_name(type_of_bits(py, bits));
    repr.push(b'(');
    repr.extend(text);
    if let Some(maxlen) = maxlen {
        repr.extend(format!(", maxlen={maxlen}").bytes());
    }
    repr.push(b')');
    object_bits(alloc_string(py, &repr))
});

attached!(deque_len, py, (bits), {
    match receiver(py, bits) {
        Some(deque) => int_bits_from_i64(py, unsafe { (*deque).len() } as i64),
        None => none(),
    }
});

attached!(deque_contains, py, (bits, value), {
    let Some(deque) = receiver(py, bits) else {
        return none();
    };
    let all = 0..unsafe { (*deque).len() };
    match find(py, deque, value, all, MutationCheck::AfterMatch) {
        Ok(found) => MoltObject::from_bool(found.is_some()).bits(),
        Err(()) => none(),
    }
});

attached!(deque_getitem, py, (bits, key), {
    let Some(deque) = receiver(py, bits) else {
        return none();
    };
    let Some(item) =
        position(py, deque, key, true).and_then(|position| unsafe { (*deque).get(position) })
    else {
        return none();
    };
    inc_ref_bits(py, item);
    item
});

attached!(deque_setitem, py, (bits, key, value), {
    let Some(deque) = receiver(py, bits) else {
        return none();
    };
    let Some(position) = position(py, deque, key, true) else {
        return none();
    };
    let slot = unsafe { (*deque).items.as_mut() }.and_then(|items| items.get_mut(position));
    if let Some(slot) = slot {
        inc_ref_bits(py, value);
        let old = std::mem::replace(slot, value);
        dec_ref_bits(py, old);
    }
    none()
});

attached!(deque_delitem, py, (bits, key), {
    let Some(deque) = receiver(py, bits) else {
        return none();
    };
    if let Some(position) = position(py, deque, key, true) {
        delete(py, deque, position);
    }
    none()
});

attached!(deque_add, py, (bits, other), {
    if deque_ptr(other).is_none() {
        return SequenceConcatKind::Deque.raise(py, bits, other);
    }
    let result = copy(py, bits);
    if exception_pending(py) {
        return none();
    }
    if !extend(py, result, other, false) {
        dec_ref_bits(py, result);
        return none();
    }
    result
});

fn itself(py: &PyToken<'_>, bits: u64) -> u64 {
    inc_ref_bits(py, bits);
    bits
}

attached!(deque_iadd, py, (bits, other), {
    if !extend(py, bits, other, false) {
        return none();
    }
    itself(py, bits)
});

attached!(deque_mul, py, (bits, count), {
    let Some(count) = crate::object::ops_arith::sequence_repeat_count(py, count) else {
        return none();
    };
    let result = copy(py, bits);
    if exception_pending(py) {
        return none();
    }
    if !repeat_in_place(py, result, count) {
        dec_ref_bits(py, result);
        return none();
    }
    result
});

attached!(deque_imul, py, (bits, count), {
    let Some(count) = crate::object::ops_arith::sequence_repeat_count(py, count) else {
        return none();
    };
    if !repeat_in_place(py, bits, count) {
        return none();
    }
    itself(py, bits)
});

fn order(py: &PyToken<'_>, left: u64, right: u64, op: RichCompareOp) -> u64 {
    let answer = |answer: bool| MoltObject::from_bool(answer).bits();
    let (Some(a), Some(b)) = (deque_ptr(left), deque_ptr(right)) else {
        return not_implemented_bits(py);
    };
    let (a_len, b_len) = unsafe { ((*a).len(), (*b).len()) };
    match op {
        RichCompareOp::Eq if left == right => return answer(true),
        RichCompareOp::Eq if a_len != b_len => return answer(false),
        RichCompareOp::Ne if left == right => return answer(false),
        RichCompareOp::Ne if a_len != b_len => return answer(true),
        _ => {}
    }
    let (Some(mut a_items), Some(mut b_items)) =
        (OwnedIterator::new(py, left), OwnedIterator::new(py, right))
    else {
        return none();
    };
    let item = |iterator: &mut OwnedIterator<'_, '_>| {
        iterator
            .next()
            .map(|item| item.map(|bits| owned(py, bits)))
            .ok()
    };
    let (a_more, b_more) = loop {
        let Some(x) = item(&mut a_items) else {
            return none();
        };
        let Some(y) = item(&mut b_items) else {
            return none();
        };
        let (Some(x), Some(y)) = (&x, &y) else {
            break (x.is_some(), y.is_some());
        };
        match equal(py, x.bits(), y.bits()) {
            Some(true) => {}
            Some(false) => {
                return compare(py, x.bits(), y.bits(), op).map_or_else(none, answer);
            }
            None => return none(),
        }
    };
    answer(match op {
        RichCompareOp::Lt => b_more,
        RichCompareOp::Le => !a_more,
        RichCompareOp::Eq => a_more == b_more,
        RichCompareOp::Ne => a_more != b_more,
        RichCompareOp::Gt => a_more,
        RichCompareOp::Ge => !b_more,
    })
}

attached!(deque_lt, py, (a, b), order(py, a, b, RichCompareOp::Lt));
attached!(deque_le, py, (a, b), order(py, a, b, RichCompareOp::Le));
attached!(deque_eq, py, (a, b), order(py, a, b, RichCompareOp::Eq));
attached!(deque_ne, py, (a, b), order(py, a, b, RichCompareOp::Ne));
attached!(deque_gt, py, (a, b), order(py, a, b, RichCompareOp::Gt));
attached!(deque_ge, py, (a, b), order(py, a, b, RichCompareOp::Ge));

attached!(deque_reduce, py, (bits), {
    let Some(deque) = receiver(py, bits) else {
        return none();
    };
    let state = owned(py, crate::molt_object_getstate_attached_body(py, bits));
    if exception_pending(py) {
        return none();
    }
    let iterator = owned(py, crate::molt_iter_checked_attached_body(py, bits));
    if exception_pending(py) {
        return none();
    }
    let empty = owned(py, object_bits(alloc_tuple(py, &[])));
    let arguments = match unsafe { (*deque).maxlen() } {
        None => empty,
        Some(maxlen) => {
            let maxlen = owned(py, int_bits_from_i64(py, maxlen as i64));
            owned(
                py,
                object_bits(alloc_tuple(py, &[empty.bits(), maxlen.bits()])),
            )
        }
    };
    if exception_pending(py) {
        return none();
    }
    let kind = type_of_bits(py, bits);
    object_bits(alloc_tuple(
        py,
        &[kind, arguments.bits(), state.bits(), iterator.bits()],
    ))
});

attached!(deque_copy, py, (bits), copy(py, bits));

fn add_item(py: &PyToken<'_>, bits: u64, item: u64, left: bool) -> u64 {
    if let Some(deque) = receiver(py, bits) {
        inc_ref_bits(py, item);
        push(py, deque, item, left);
    }
    none()
}

attached!(
    deque_append,
    py,
    (bits, item),
    add_item(py, bits, item, false)
);
attached!(
    deque_appendleft,
    py,
    (bits, item),
    add_item(py, bits, item, true)
);
attached!(deque_extend, py, (bits, iterable), {
    extend(py, bits, iterable, false);
    none()
});
attached!(deque_extendleft, py, (bits, iterable), {
    extend(py, bits, iterable, true);
    none()
});

/// A ring of this many items stays when the deque empties.
const SMALL_RING: usize = 64;

fn take(py: &PyToken<'_>, bits: u64, left: bool) -> u64 {
    let Some(deque) = receiver(py, bits) else {
        return none();
    };
    let deque = unsafe { &mut *deque };
    let item = deque.items.as_mut().and_then(|items| {
        let item = if left {
            items.pop_front()
        } else {
            items.pop_back()
        };
        // Free half of a ring that is three quarters empty: O(1) for each pop.
        if items.capacity() > SMALL_RING && items.len() < items.capacity() / 4 {
            // Without memory for the smaller ring, the large one stays.
            if let Some(ring) = same_items(items, items.capacity() / 2) {
                **items = ring;
            }
        }
        item
    });
    let Some(item) = item else {
        return raise(py, BuiltinExc::IndexError, "pop from an empty deque");
    };
    deque.state += 1;
    item
}

attached!(deque_pop, py, (bits), take(py, bits, false));
attached!(deque_popleft, py, (bits), take(py, bits, true));

attached!(deque_clear, py, (bits), {
    if let Some(deque) = receiver(py, bits) {
        clear(py, deque);
    }
    none()
});

attached!(deque_count, py, (bits, value), {
    let Some(deque) = receiver(py, bits) else {
        return none();
    };
    let (state, len) = unsafe { ((*deque).state, (*deque).len()) };
    let mut count = 0;
    for position in 0..len {
        let Some(item) = (unsafe { (*deque).get(position) }) else {
            break;
        };
        let item = owned_copy(py, item);
        let Some(equal) = equal(py, item.bits(), value) else {
            return none();
        };
        drop(item);
        count += i64::from(equal);
        if unsafe { (*deque).state } != state {
            return raise(py, BuiltinExc::RuntimeError, MUTATED);
        }
    }
    int_bits_from_i64(py, count)
});

attached!(deque_insert, py, (bits, index, item), {
    let Some(deque) = receiver(py, bits) else {
        return none();
    };
    let index = index_ssize_from_obj(py, index);
    if exception_pending(py) {
        return none();
    }
    let len = unsafe { (*deque).len() };
    if unsafe { (*deque).maxlen() } == Some(len) {
        return raise(
            py,
            BuiltinExc::IndexError,
            "deque already at its maximum size",
        );
    }
    let index = if index < 0 {
        index.saturating_add(len as i64).max(0)
    } else {
        index.min(len as i64)
    } as usize;
    let deque = unsafe { &mut *deque };
    let Some(items) = boxed_or_default(&mut deque.items) else {
        return raise(py, BuiltinExc::MemoryError, "");
    };
    if items.try_reserve(1).is_err() {
        return raise(py, BuiltinExc::MemoryError, "");
    }
    inc_ref_bits(py, item);
    items.insert(index, item);
    deque.state += 1;
    none()
});

attached!(deque_remove, py, (bits, value), {
    let Some(deque) = receiver(py, bits) else {
        return none();
    };
    let all = 0..unsafe { (*deque).len() };
    match find(py, deque, value, all, MutationCheck::BeforeMatch) {
        Ok(Some(position)) => {
            delete(py, deque, position);
            none()
        }
        Ok(None) => absent(py, value, "remove"),
        Err(()) => none(),
    }
});

/// CPython 3.14 stopped printing the value in this error.
fn absent(py: &PyToken<'_>, value: u64, method: &str) -> u64 {
    if runtime_target_minor(py) >= 14 {
        return raise(
            py,
            BuiltinExc::ValueError,
            &format!("deque.{method}(x): x not in deque"),
        );
    }
    let text = owned(py, crate::molt_repr_builtin_attached_body(py, value));
    if exception_pending(py) {
        return none();
    }
    let text = crate::object::ops_format::string_obj_bytes(obj_from_bits(text.bits()))
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
        .unwrap_or_default();
    raise(
        py,
        BuiltinExc::ValueError,
        &format!("{text} is not in deque"),
    )
}

attached!(deque_reverse, py, (bits), {
    if let Some(items) = receiver(py, bits).and_then(|deque| unsafe { (*deque).items.as_mut() }) {
        items.make_contiguous().reverse();
    }
    none()
});

/// The receiver and the positional arguments of a method that takes no keyword.
fn positional(
    py: &PyToken<'_>,
    name: &str,
    args: u64,
    kwargs: u64,
    allowed: std::ops::RangeInclusive<usize>,
) -> Option<(*mut Deque, Vec<u64>)> {
    let call = NativeArguments::read(py, name, args, kwargs)?;
    let deque = receiver(py, call.receiver(py)?)?;
    if !call.keyword_view().is_empty() {
        return raise_exception(
            py,
            BuiltinExc::TypeError,
            &format!("deque.{name}() takes no keyword arguments"),
        );
    }
    let count = call.values().len();
    if !allowed.contains(&count) {
        let (bound, limit) = if count < *allowed.start() {
            ("least", *allowed.start())
        } else {
            ("most", *allowed.end())
        };
        let plural = if limit == 1 { "" } else { "s" };
        return raise_exception(
            py,
            BuiltinExc::TypeError,
            &format!("{name} expected at {bound} {limit} argument{plural}, got {count}"),
        );
    }
    Some((deque, call.values().to_vec()))
}

attached!(deque_rotate, py, (args, kwargs), {
    let Some((deque, values)) = positional(py, "rotate", args, kwargs, 0..=1) else {
        return none();
    };
    let steps = values
        .first()
        .map_or(1, |&steps| index_ssize_from_obj(py, steps));
    if !exception_pending(py) {
        rotate(deque, steps);
    }
    none()
});

attached!(deque_index, py, (args, kwargs), {
    let Some((deque, values)) = positional(py, "index", args, kwargs, 1..=3) else {
        return none();
    };
    let bound = |at: usize, default: i64| match values.get(at) {
        None => Some(default),
        Some(&bits) => slice_bound(py, bits),
    };
    let Some(start) = bound(1, 0) else {
        return none();
    };
    let Some(stop) = bound(2, i64::MAX) else {
        return none();
    };
    let len = unsafe { (*deque).len() } as i64;
    let clamp = |bound: i64| {
        if bound < 0 {
            (bound + len).max(0)
        } else {
            bound.min(len)
        }
    };
    let (start, stop) = (clamp(start) as usize, clamp(stop) as usize);
    match find(py, deque, values[0], start..stop, MutationCheck::AfterMatch) {
        Ok(Some(position)) => int_bits_from_i64(py, position as i64),
        Ok(None) => absent(py, values[0], "index"),
        Err(()) => none(),
    }
});

/// `_PyEval_SliceIndexNotNone`: an index of any size, clipped to the word.
fn slice_bound(py: &PyToken<'_>, bits: u64) -> Option<i64> {
    let text = "slice indices must be integers or have an __index__ method";
    let value = crate::builtins::numbers::index_bigint_from_obj(py, bits, text)?;
    use num_traits::{Signed, ToPrimitive};
    Some(value.to_i64().unwrap_or(if value.is_negative() {
        i64::MIN / 2
    } else {
        i64::MAX
    }))
}

#[derive(Clone, Copy)]
enum Direction {
    Forward,
    Reverse,
}

impl Direction {
    const fn shape(self) -> ObjectShapeId {
        match self {
            Self::Forward => ObjectShapeId::CollectionsDequeIterator,
            Self::Reverse => ObjectShapeId::CollectionsDequeReverseIterator,
        }
    }
}

pub(crate) fn iterator_class(py: &PyToken<'_>) -> u64 {
    directed_class(py, Direction::Forward)
}

pub(crate) fn reverse_iterator_class(py: &PyToken<'_>) -> u64 {
    directed_class(py, Direction::Reverse)
}

fn directed_class(py: &PyToken<'_>, direction: Direction) -> u64 {
    let state = &runtime_state(py).collections;
    let (slot, name, new, next) = match direction {
        Direction::Forward => (
            &state.deque_iterator,
            "_deque_iterator",
            fn_ref!(deque_iterator_new),
            fn_ref!(deque_iterator_next),
        ),
        Direction::Reverse => (
            &state.deque_reverse_iterator,
            "_deque_reverse_iterator",
            fn_ref!(deque_reverse_iterator_new),
            fn_ref!(deque_reverse_iterator_next),
        ),
    };
    let methods = || {
        [
            variadic(NameId::DunderNew, Kind::Constructor, new).with_owner_context(),
            fixed(
                NameId::DunderIter,
                Kind::WrapperDescriptor,
                fn_ref!(deque_iterator_iter),
                1,
            ),
            fixed(NameId::DunderNext, Kind::WrapperDescriptor, next, 1),
            fixed(
                NameId::DunderLengthHint,
                Kind::MethodDescriptor,
                fn_ref!(deque_iterator_length_hint),
                1,
            ),
            fixed(
                NameId::DunderReduce,
                Kind::MethodDescriptor,
                fn_ref!(deque_iterator_reduce),
                1,
            ),
        ]
    };
    init_cached_runtime_class_configured(
        py,
        slot,
        name,
        heap_layout::<DequeIterator>(direction.shape(), false),
        |owner, dict| configure_runtime_class_methods(py, owner, dict, &methods()),
    )
}

fn iterate(py: &PyToken<'_>, bits: u64, direction: Direction) -> u64 {
    let Some(deque) = receiver(py, bits) else {
        return none();
    };
    let class = directed_class(py, direction);
    let iterator = match obj_from_bits(class).as_ptr() {
        Some(class) => unsafe { alloc_instance_for_class(py, class) },
        None => none(),
    };
    let Some(ptr) = shaped::<DequeIterator>(iterator, direction.shape()) else {
        return none();
    };
    inc_ref_bits(py, bits);
    unsafe {
        (*ptr).state = (*deque).state;
        (*ptr).remaining = (*deque).len() as u64;
        (*ptr).deque = bits;
    }
    iterator
}

attached!(
    deque_iter,
    py,
    (bits),
    iterate(py, bits, Direction::Forward)
);
attached!(
    deque_reversed,
    py,
    (bits),
    iterate(py, bits, Direction::Reverse)
);
attached!(deque_iterator_iter, py, (bits), itself(py, bits));

/// The next item, or `None` when the iterator is exhausted or has raised.
fn advance(py: &PyToken<'_>, bits: u64, direction: Direction) -> Option<u64> {
    let Some(ptr) = shaped::<DequeIterator>(bits, direction.shape()) else {
        return raise_exception(py, BuiltinExc::TypeError, "invalid deque iterator receiver");
    };
    let iterator = unsafe { &mut *ptr };
    let deque = deque_ptr(iterator.deque)?;
    // Only the forward iterator reports a change after its last item.
    if matches!(direction, Direction::Reverse) && iterator.remaining == 0 {
        return None;
    }
    let (state, len) = unsafe { ((*deque).state, (*deque).len()) };
    if state != iterator.state {
        iterator.remaining = 0;
        return raise_exception(py, BuiltinExc::RuntimeError, MUTATED);
    }
    if iterator.remaining == 0 {
        return None;
    }
    iterator.remaining -= 1;
    let left = iterator.remaining as usize;
    let position = match direction {
        Direction::Forward => len - 1 - left,
        Direction::Reverse => left,
    };
    let item = unsafe { (*deque).get(position) }?;
    inc_ref_bits(py, item);
    Some(item)
}

fn next(py: &PyToken<'_>, bits: u64, direction: Direction) -> u64 {
    match advance(py, bits, direction) {
        Some(item) => item,
        None if exception_pending(py) => none(),
        None => raise(py, BuiltinExc::StopIteration, ""),
    }
}

attached!(
    deque_iterator_next,
    py,
    (bits),
    next(py, bits, Direction::Forward)
);
attached!(
    deque_reverse_iterator_next,
    py,
    (bits),
    next(py, bits, Direction::Reverse)
);

fn new_iterator(py: &PyToken<'_>, owner: u64, args: u64, kwargs: u64, direction: Direction) -> u64 {
    let Some(call) = NativeArguments::read(py, "__new__", args, kwargs) else {
        return none();
    };
    if call.new_receiver(py, owner).is_none() {
        return none();
    }
    let (deque, skip) = match *call.values() {
        [deque] => (deque, None),
        [deque, skip] => (deque, Some(skip)),
        [] => {
            return raise(
                py,
                BuiltinExc::TypeError,
                "function missing required argument 'deque' (pos 1)",
            );
        }
        ref values => {
            return raise(
                py,
                BuiltinExc::TypeError,
                &format!(
                    "function takes at most 2 arguments ({} given)",
                    values.len()
                ),
            );
        }
    };
    if deque_ptr(deque).is_none() {
        return raise(
            py,
            BuiltinExc::TypeError,
            &format!(
                "argument 1 must be collections.deque, not {}",
                object_type_name(py, TypeNameForm::BadArgument, deque),
            ),
        );
    }
    let skip = skip.map_or(0, |skip| index_ssize_from_obj(py, skip));
    if exception_pending(py) {
        return none();
    }
    let iterator = iterate(py, deque, direction);
    if let Some(ptr) = shaped::<DequeIterator>(iterator, direction.shape()) {
        // No Python code runs here, so the skipped items need no calls.
        let remaining = unsafe { &mut (*ptr).remaining };
        *remaining = remaining.saturating_sub(skip.max(0) as u64);
    }
    iterator
}

attached!(deque_iterator_new, py, (owner, args, kwargs), {
    new_iterator(py, owner, args, kwargs, Direction::Forward)
});
attached!(deque_reverse_iterator_new, py, (owner, args, kwargs), {
    new_iterator(py, owner, args, kwargs, Direction::Reverse)
});

fn any_iterator(bits: u64) -> Option<*mut DequeIterator> {
    shaped(bits, Direction::Forward.shape()).or_else(|| shaped(bits, Direction::Reverse.shape()))
}

attached!(deque_iterator_length_hint, py, (bits), {
    match any_iterator(bits) {
        Some(ptr) => int_bits_from_i64(py, unsafe { (*ptr).remaining } as i64),
        None => none(),
    }
});

attached!(deque_iterator_reduce, py, (bits), {
    let Some(ptr) = any_iterator(bits) else {
        return none();
    };
    let (deque, remaining) = unsafe { ((*ptr).deque, (*ptr).remaining) };
    let len = deque_ptr(deque).map_or(0, |deque| unsafe { (*deque).len() });
    let given = owned(py, int_bits_from_i64(py, len as i64 - remaining as i64));
    let arguments = owned(py, object_bits(alloc_tuple(py, &[deque, given.bits()])));
    if exception_pending(py) {
        return none();
    }
    object_bits(alloc_tuple(py, &[type_of_bits(py, bits), arguments.bits()]))
});
