//! `X | Y`: the operands it takes, how its members merge, and the hash,
//! equality and slots of the result. Semantics: CPython
//! Objects/unionobject.c of each supported version.
//!
//! Through 3.13 only two generic aliases are compared by value, and a union is
//! hashed and compared as the frozenset of its members, built at each use.
//! From 3.14 all members merge by hash and equality. The union keeps that
//! frozenset, and beside it the members that have no hash.
use crate::builtins::exceptions::clear_exception;
use crate::object::layout::union_type_member_sets;
use crate::object::ops_compare::builtin_families::BuiltinComparison;
use crate::object::ops_compare::{CompareBoolOutcome, CompareValueOutcome, compare_object_eq_bool};
use crate::object::ops_hash::hash_bits_signed;
use crate::object::ops_set::{SetContainsPolicy, frozenset_add, set_contains};
use crate::object::ops_sys::runtime_target_at_least;
use crate::object::seq_access::pin_tuple;
use crate::*;
use molt_runtime_core::{ProtectedRuntimeReferenceRelease, ProtectedRuntimeValue as Owned};
use molt_scalar::comparison::RichCompareOp;

type Members<'a> = molt_runtime_core::RuntimeValueCollection<'a, ProtectedRuntimeReferenceRelease>;

fn none() -> u64 {
    MoltObject::none().bits()
}

fn physical_type(value: MoltObject) -> Option<u32> {
    value.as_ptr().map(|ptr| unsafe { object_type_id(ptr) })
}

fn owned<'a>(py: &'a PyToken<'_>, ptr: *mut u8) -> Option<Owned<'a>> {
    let bits = if ptr.is_null() {
        none()
    } else {
        MoltObject::from_ptr(ptr).bits()
    };
    let value = unsafe { Owned::from_owned_bits(py.core_token(), bits) };
    (!ptr.is_null() && !exception_pending(py)).then_some(value)
}

fn push<'a>(py: &'a PyToken<'_>, members: &mut Members<'a>, member: u64) -> Option<()> {
    if members.try_reserve(1).is_err() {
        return raise_exception(py, BuiltinExc::MemoryError, "union allocation failed");
    }
    members.push(Owned::retain(py.core_token(), member));
    Some(())
}

/// Identity or equality with one of `members`, in the order of a list search.
fn contains(py: &PyToken<'_>, members: &[u64], member: u64) -> Option<bool> {
    for &existing in members {
        match compare_object_eq_bool(py, obj_from_bits(existing), obj_from_bits(member)) {
            CompareBoolOutcome::True => return Some(true),
            CompareBoolOutcome::False | CompareBoolOutcome::NotComparable => {}
            CompareBoolOutcome::Error => return None,
        }
    }
    Some(false)
}

/// CPython's `is_unionable`.
pub(crate) fn is_operand(value: MoltObject) -> bool {
    value.is_none()
        || value.as_ptr().is_some_and(|ptr| unsafe {
            matches!(
                object_type_id(ptr),
                TYPE_ID_TYPE | TYPE_ID_GENERIC_ALIAS | TYPE_ID_UNION
            ) || super::sentinel::is_sentinel(ptr)
                || super::typing::is_alias(ptr)
        })
}

/// Whether the native slots answer `left | right` without a search: no class
/// of the two operands can replace them. `None | None` has no such slot.
pub(crate) fn native_slots_answer(py: &PyToken<'_>, left: MoltObject, right: MoltObject) -> bool {
    let builtins = builtin_classes(py);
    let native = |value: MoltObject| {
        value.is_none()
            || value.as_ptr().is_some_and(|ptr| unsafe {
                let class = object_class_bits(ptr);
                match object_type_id(ptr) {
                    TYPE_ID_TYPE => class == builtins.type_obj,
                    TYPE_ID_GENERIC_ALIAS => class == 0 || class == builtins.generic_alias,
                    TYPE_ID_UNION => true,
                    _ => false,
                }
            })
    };
    !(left.is_none() && right.is_none()) && native(left) && native(right)
}

/// The members of a union, or the one value itself. `None` stands for its type.
fn with_members<R>(
    py: &PyToken<'_>,
    value: u64,
    read: impl FnOnce(&[u64]) -> Option<R>,
) -> Option<R> {
    let value = if value == none() {
        builtin_classes(py).none_type
    } else {
        value
    };
    let ptr = obj_from_bits(value).as_ptr();
    let Some(ptr) = ptr.filter(|&ptr| unsafe { object_type_id(ptr) == TYPE_ID_UNION }) else {
        return read(&[value]);
    };
    let members = unsafe { pin_tuple(py, obj_from_bits(union_type_args_bits(ptr)).as_ptr()?) }?;
    read(&members)
}

/// The union of 3.14 and later (`unionbuilder`).
struct Builder<'a, 'py> {
    py: &'a PyToken<'py>,
    members: Members<'a>,
    hashable: Owned<'a>,
    unhashable: Members<'a>,
}

impl<'a, 'py> Builder<'a, 'py> {
    fn new(py: &'a PyToken<'py>) -> Option<Self> {
        let set = crate::object::builders::alloc_set_like_with_entries(py, &[], TYPE_ID_FROZENSET);
        Some(Self {
            py,
            members: Members::new(py.core_token()),
            hashable: owned(py, set)?,
            unhashable: Members::new(py.core_token()),
        })
    }

    fn add(&mut self, value: u64) -> Option<()> {
        let py = self.py;
        with_members(py, value, |members| {
            members
                .iter()
                .try_for_each(|&member| self.add_member(member))
        })
    }

    fn add_member(&mut self, member: u64) -> Option<()> {
        let py = self.py;
        // Every failure of a hash only means that the member has none.
        if hash_bits_signed(py, member) == -1 {
            clear_exception(py);
            if contains(py, self.unhashable.as_bits_slice(), member)? {
                return Some(());
            }
            push(py, &mut self.unhashable, member)?;
        } else {
            let set = self.hashable.bits();
            if set_contains(py, set, member, SetContainsPolicy::ExactKey).ok()? {
                return Some(());
            }
            if !frozenset_add(py, set, member) {
                return None;
            }
        }
        push(py, &mut self.members, member)
    }

    fn finish(self) -> Option<u64> {
        let py = self.py;
        if let [only] = self.members.as_bits_slice() {
            inc_ref_bits(py, *only);
            return Some(*only);
        }
        let members = owned(py, alloc_tuple(py, self.members.as_bits_slice()))?;
        let unhashable = if self.unhashable.is_empty() {
            None
        } else {
            Some(owned(py, alloc_tuple(py, self.unhashable.as_bits_slice()))?)
        };
        let union = alloc_union_type(
            py,
            members.bits(),
            self.hashable.bits(),
            unhashable.as_ref().map_or_else(none, Owned::bits),
        );
        owned(py, union).map(Owned::into_bits)
    }
}

/// The merge through 3.13 (`dedup_and_flatten_args`). A right operand that
/// adds nothing gives the left operand itself.
fn join_aliases(py: &PyToken<'_>, left: u64, right: u64) -> Option<u64> {
    let is_alias = |bits| physical_type(obj_from_bits(bits)) == Some(TYPE_ID_GENERIC_ALIAS);
    let mut members = Members::new(py.core_token());
    with_members(py, left, |values| {
        values
            .iter()
            .try_for_each(|&value| push(py, &mut members, value))
    })?;
    let from_left = members.len();
    with_members(py, right, |values| {
        for &value in values {
            let mut known = false;
            for index in 0..from_left {
                let existing = members.as_bits_slice()[index];
                known = existing == value
                    || (is_alias(existing) && is_alias(value) && contains(py, &[existing], value)?);
                if known {
                    break;
                }
            }
            if !known {
                push(py, &mut members, value)?;
            }
        }
        Some(())
    })?;
    if members.len() == from_left {
        let left = if left == none() {
            builtin_classes(py).none_type
        } else {
            left
        };
        inc_ref_bits(py, left);
        return Some(left);
    }
    let members = owned(py, alloc_tuple(py, members.as_bits_slice()))?;
    owned(py, alloc_union_type(py, members.bits(), none(), none())).map(Owned::into_bits)
}

/// `left | right` of two admitted operands.
pub(crate) fn join(py: &PyToken<'_>, left: u64, right: u64) -> u64 {
    if !runtime_target_at_least(py, 3, 14) {
        return join_aliases(py, left, right).unwrap_or_else(none);
    }
    Builder::new(py)
        .and_then(|mut builder| {
            builder.add(left)?;
            builder.add(right)?;
            builder.finish()
        })
        .unwrap_or_else(none)
}

/// CPython's `_Py_union_type_or`.
pub(crate) fn slot_result(py: &PyToken<'_>, left: u64, right: u64) -> u64 {
    if is_operand(obj_from_bits(left)) && is_operand(obj_from_bits(right)) {
        join(py, left, right)
    } else {
        not_implemented_bits(py)
    }
}

/// The checked union of 3.14 and later: `typing._type_check` answers for a
/// value that is no operand, so a string becomes a forward reference.
pub(super) fn checked(py: &PyToken<'_>, values: &[u64]) -> Option<u64> {
    if values.is_empty() {
        return raise_exception(
            py,
            BuiltinExc::TypeError,
            "Cannot take a Union of no types.",
        );
    }
    let mut builder = Builder::new(py)?;
    for &value in values {
        if is_operand(obj_from_bits(value)) {
            builder.add(value)?;
        } else {
            let checked =
                super::typing::type_check(py, value, "Union[arg, ...]: each arg must be a type.")?;
            builder.add(checked.bits())?;
        }
    }
    builder.finish()
}

fn or_slot(py: &PyToken<'_>, receiver: u64, left: u64, right: u64) -> u64 {
    if physical_type(obj_from_bits(receiver)) == Some(TYPE_ID_UNION)
        && runtime_target_at_least(py, 3, 14)
    {
        checked(py, &[left, right]).unwrap_or_else(none)
    } else {
        slot_result(py, left, right)
    }
}

/// `__or__` of `type`, a generic alias, a union and a sentinel.
pub(crate) extern "C" fn union_or(context: u64, value: u64, other: u64) -> u64 {
    let py = unsafe { PyToken::from_attached_context(context) };
    crate::with_attached_entry_nopanic!(py, py, { or_slot(py, value, value, other) })
}

pub(crate) extern "C" fn union_ror(context: u64, value: u64, other: u64) -> u64 {
    let py = unsafe { PyToken::from_attached_context(context) };
    crate::with_attached_entry_nopanic!(py, py, { or_slot(py, value, other, value) })
}

/// `__repr__` of `type`, a generic alias and a union: the native text, also
/// for a subclass that replaces the method.
pub(crate) extern "C" fn type_expression_repr(context: u64, value: u64) -> u64 {
    let py = unsafe { PyToken::from_attached_context(context) };
    crate::with_attached_entry_nopanic!(py, py, {
        obj_from_bits(value)
            .as_ptr()
            .and_then(|ptr| crate::object::ops_format::format_type_expression(py, ptr))
            .map_or_else(none, |text| text.into_bits(py))
    })
}

/// `__hash__` of a generic alias and a union.
pub(crate) extern "C" fn type_expression_hash(context: u64, value: u64) -> u64 {
    let py = unsafe { PyToken::from_attached_context(context) };
    crate::with_attached_entry_nopanic!(py, py, {
        let hash = obj_from_bits(value)
            .as_ptr()
            .and_then(|ptr| crate::object::ops_hash::hash_type_expression(py, ptr));
        match hash {
            Some(hash) if !exception_pending(py) => int_bits_from_i64(py, hash),
            _ => none(),
        }
    })
}

fn member_set<'a>(py: &'a PyToken<'_>, ptr: *mut u8) -> Option<Owned<'a>> {
    let [hashable, _] = unsafe { union_type_member_sets(ptr) };
    if hashable != none() {
        return Some(Owned::retain(py.core_token(), hashable));
    }
    let members = unsafe { pin_tuple(py, obj_from_bits(union_type_args_bits(ptr)).as_ptr()?) }?;
    owned(
        py,
        crate::object::builders::alloc_set_like_with_entries(py, &members, TYPE_ID_FROZENSET),
    )
}

/// CPython's `union_hash`: the hash of the frozenset, so the order of the
/// members never changes it. -1 reports a raised exception.
pub(crate) fn hash(py: &PyToken<'_>, ptr: *mut u8) -> i64 {
    let [_, unhashable] = unsafe { union_type_member_sets(ptr) };
    if let Some(unhashable) = obj_from_bits(unhashable).as_ptr() {
        let Some(members) = (unsafe { pin_tuple(py, unhashable) }) else {
            return -1;
        };
        // The error of the member itself comes first.
        for &member in members.iter() {
            if hash_bits_signed(py, member) == -1 {
                return -1;
            }
        }
        return raise_exception::<Option<i64>>(
            py,
            BuiltinExc::TypeError,
            &format!("union contains {} unhashable elements", members.len()),
        )
        .unwrap_or(-1);
    }
    member_set(py, ptr).map_or(-1, |set| hash_bits_signed(py, set.bits()))
}

/// CPython's `union_richcompare`.
pub(crate) fn compare(
    py: &PyToken<'_>,
    left: MoltObject,
    right: MoltObject,
    op: RichCompareOp,
) -> CompareValueOutcome {
    if !op.is_equality() || physical_type(right) != Some(TYPE_ID_UNION) {
        return CompareValueOutcome::NotComparable;
    }
    let (Some(left), Some(right)) = (left.as_ptr(), right.as_ptr()) else {
        return CompareValueOutcome::NotComparable;
    };
    let Some(_guard) = crate::state::recursion::RecursionGuard::enter_with_message(
        py,
        "maximum recursion depth exceeded in comparison",
    ) else {
        return CompareValueOutcome::Error;
    };
    match equal(py, left, right) {
        Some(equal) => CompareValueOutcome::Value(
            MoltObject::from_bool(equal == matches!(op, RichCompareOp::Eq)).bits(),
        ),
        None => CompareValueOutcome::Error,
    }
}

fn equal(py: &PyToken<'_>, left: *mut u8, right: *mut u8) -> Option<bool> {
    let left_set = member_set(py, left)?;
    let right_set = member_set(py, right)?;
    match BuiltinComparison::Frozenset.compare(
        py,
        obj_from_bits(left_set.bits()),
        obj_from_bits(right_set.bits()),
        RichCompareOp::Eq,
    ) {
        CompareValueOutcome::Value(bits) if bits == MoltObject::from_bool(true).bits() => {}
        CompareValueOutcome::Value(_) => return Some(false),
        _ => return None,
    }
    let unhashable = |ptr| {
        let [_, unhashable] = unsafe { union_type_member_sets(ptr) };
        obj_from_bits(unhashable).as_ptr()
    };
    let (Some(left), Some(right)) = (unhashable(left), unhashable(right)) else {
        return Some(unhashable(left).is_none() && unhashable(right).is_none());
    };
    let (left, right) = unsafe { (pin_tuple(py, left)?, pin_tuple(py, right)?) };
    if left.len() != right.len() {
        return Some(false);
    }
    for (members, others) in [(&left, &right), (&right, &left)] {
        for &member in members.iter() {
            if !contains(py, others, member)? {
                return Some(false);
            }
        }
    }
    Some(true)
}
