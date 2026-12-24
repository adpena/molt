//! `collections.OrderedDict`: a dict subclass whose order can change.
//!
//! The order is a linked list beside the dict storage ([`KeyOrder`]), as in
//! CPython: a step costs O(1) whatever keys were deleted, and a move leaves the
//! plain dict's own order alone. The first step after the storage was rebuilt
//! costs O(n), as in CPython. Pinned CPython Objects/odictobject.c owns the
//! order of calls, errors and mutation checks. A plain dict method on an
//! OrderedDict changes the storage alone; [`KeyOrder`] says what a key stands
//! for after that.
use super::key_order::{End, KeyOrder, NO_NODE};
use super::{boxed_or_default, fixed, heap_layout, none, object_bits, owned, shaped, variadic};
use crate::builtins::classes::class_short_name;
use crate::builtins::functions::native_callable::NativeCallableKind as Kind;
use crate::builtins::methods::{missing_bits, not_implemented_bits};
use crate::builtins::native_arguments::NativeArguments;
use crate::builtins::types::{
    ClassSemanticPolicy, RuntimeClassLayout, configure_runtime_class_methods,
    init_cached_runtime_class_configured, init_cached_runtime_class_with_base,
};
use crate::object::ObjectShapeId;
use crate::object::iterable::OwnedIterator;
use crate::object::ops::{
    DictAllocationFailure, dict_backing_bits, dict_find_entry_with_hash, dict_layout_epoch,
    dict_remove_row_at, dict_set_row_deferred, dict_update_set_via_store,
};
use crate::object::ops_compare::builtin_families::BuiltinComparison;
use crate::object::ops_compare::{CompareBoolOutcome, compare_object_eq_bool};
use crate::object::ops_dict::{DictSnapshotKind, allocate_view, dict_snapshot};
use crate::object::ops_format::{ReprGuard, dict_repr_slot, string_obj_bytes};
use crate::*;
use molt_codegen_abi::{DictionaryViewKind, DictionaryViewPayload};
use molt_runtime_core::OwnedRuntimeValue;
use molt_scalar::comparison::RichCompareOp;

const MUTATED: &str = "OrderedDict mutated during iteration";

/// Zeroed storage is an empty order.
#[repr(C)]
struct OrderedDict {
    /// CPython's `od_state`: every change of the order advances it.
    state: u64,
    order: Option<Box<KeyOrder>>,
}

#[repr(C)]
struct OrderedDictIterator {
    /// The OrderedDict; zero once the iterator has ended.
    owner: u64,
    /// The next key to give, owned while `node` is not `NO_NODE`.
    key: u64,
    /// Where the order had that key when the iterator took it.
    node: usize,
    state: u64,
    size: usize,
    /// Bits of `ITEMS`, `VALUES` and `REVERSE`.
    kind: u64,
}

const VALUES: u64 = 1;
const ITEMS: u64 = 2;
const REVERSE: u64 = 4;

pub(super) unsafe fn visit(ptr: *mut u8, visit: impl FnMut(u64)) {
    if let Some(order) = unsafe { &(*ptr.cast::<OrderedDict>()).order } {
        order.keys().for_each(visit);
    }
}

pub(super) unsafe fn detach(ptr: *mut u8, detach: impl FnMut(u64)) {
    let dict = unsafe { &mut *ptr.cast::<OrderedDict>() };
    if let Some(order) = dict.order.take() {
        dict.state += 1;
        order.keys().for_each(detach);
    }
}

pub(super) unsafe fn visit_iterator(ptr: *mut u8, mut visit: impl FnMut(u64)) {
    let iterator = unsafe { &*ptr.cast::<OrderedDictIterator>() };
    if iterator.owner != 0 {
        visit(iterator.owner);
        if iterator.node != NO_NODE {
            visit(iterator.key);
        }
    }
}

pub(super) unsafe fn detach_iterator(ptr: *mut u8, mut detach: impl FnMut(u64)) {
    let iterator = unsafe { &mut *ptr.cast::<OrderedDictIterator>() };
    let owner = std::mem::take(&mut iterator.owner);
    if owner != 0 {
        if std::mem::replace(&mut iterator.node, NO_NODE) != NO_NODE {
            detach(iterator.key);
        }
        detach(owner);
    }
}

fn payload(bits: u64) -> Option<*mut OrderedDict> {
    shaped(bits, ObjectShapeId::CollectionsOrderedDict)
}

/// An admitted OrderedDict and its dict storage, both borrowed.
#[derive(Clone, Copy)]
struct Receiver {
    bits: u64,
    object: *mut OrderedDict,
    storage: u64,
    dict: *mut u8,
}

impl Receiver {
    fn admit(py: &PyToken<'_>, bits: u64) -> Option<Self> {
        let Some(object) = payload(bits) else {
            return raise_exception(
                py,
                BuiltinExc::TypeError,
                "descriptor requires a 'collections.OrderedDict' object",
            );
        };
        let storage = dict_backing_bits(py, bits).ok()??;
        Some(Self {
            bits,
            object,
            storage,
            dict: obj_from_bits(storage).as_ptr()?,
        })
    }

    fn exact(self, py: &PyToken<'_>) -> bool {
        type_of_bits(py, self.bits) == class(py)
    }

    fn state(self) -> u64 {
        unsafe { (*self.object).state }
    }

    /// The order, or None while it is empty. No borrow may cross Python code.
    fn order<'a>(self) -> Option<&'a KeyOrder> {
        unsafe { (*self.object).order.as_deref() }
    }

    /// The order for one change of its state. No other borrow of it may live.
    fn change<'a>(self) -> Option<&'a mut KeyOrder> {
        unsafe {
            (*self.object).state += 1;
            (*self.object).order.as_deref_mut()
        }
    }

    fn end(self, end: End) -> usize {
        self.order().map_or(NO_NODE, |order| order.end(end))
    }

    /// What changes when the dict gains, loses or renumbers a row.
    fn place(self) -> (u64, usize, usize) {
        unsafe {
            (
                dict_layout_epoch(self.dict),
                dict_entries(self.dict).len(),
                dict_len(self.dict),
            )
        }
    }

    /// The order under the row numbers of the present storage. None means that
    /// it is empty, or that an error is pending. The search for an equal key can
    /// run Python code, and a change that this code makes starts it again.
    fn follow<'a>(self, py: &PyToken<'_>) -> Option<&'a mut KeyOrder> {
        let no_memory = || {
            crate::record_memory_error_without_allocation(py);
            None
        };
        'again: loop {
            let order = unsafe { (*self.object).order.as_deref_mut() }?;
            let place = self.place();
            if order.layout() == Some(place.0) {
                return Some(order);
            }
            let Some(mut strangers) = (unsafe { order.strangers(self.dict) }) else {
                return no_memory();
            };
            let state = self.state();
            for stranger in &mut strangers {
                let entry = self.order()?.node(stranger.node);
                inc_ref_bits(py, entry.key);
                let key = owned(py, entry.key);
                stranger.row =
                    unsafe { dict_find_entry_with_hash(py, self.dict, entry.key, entry.hash) }
                        .ok()?;
                drop(key);
                let renumbered = self.order()?.layout() == Some(place.0);
                if renumbered || self.state() != state || self.place() != place {
                    continue 'again;
                }
            }
            let order = unsafe { (*self.object).order.as_deref_mut() }?;
            if unsafe { order.renumber(self.dict, &strangers) }.is_none() {
                return no_memory();
            }
            return Some(order);
        }
    }

    /// The row of `key`, tried first at `near`, where the order had it. A search
    /// can run Python code; the caller holds the key and the dict. None with no
    /// error pending means that the dict does not have the key.
    fn row_near(self, py: &PyToken<'_>, key: u64, near: usize, hash: u64) -> Option<usize> {
        let there = unsafe { dict_entries(self.dict) }
            .get(near)
            .is_some_and(|row| {
                row.key == key && row.hash.is_some_and(|stored| stored.get() == hash)
            });
        if there {
            return Some(near);
        }
        unsafe { dict_find_entry_with_hash(py, self.dict, key, hash) }.ok()?
    }

    /// The row and the node of `key`. None means that an error is pending. As in
    /// CPython's `_odict_get_index`, the order follows the storage first.
    fn find_near(
        self,
        py: &PyToken<'_>,
        key: u64,
        near: usize,
        hash: u64,
    ) -> Option<(Option<usize>, Option<usize>)> {
        loop {
            self.follow(py);
            if exception_pending(py) {
                return None;
            }
            let row = self.row_near(py, key, near, hash);
            if exception_pending(py) {
                return None;
            }
            let (layout, extent, _) = self.place();
            let Some(order) = self.order() else {
                return Some((row, None));
            };
            if order.layout() == Some(layout) {
                let slot = row.unwrap_or(extent);
                return Some((row, order.has(slot).then_some(slot)));
            }
        }
    }

    /// The node of `key`. None raises KeyError.
    fn node_near(self, py: &PyToken<'_>, key: u64, near: usize, hash: u64) -> Option<usize> {
        let (_, node) = self.find_near(py, key, near, hash)?;
        node.or_else(|| raise_key_error_with_key(py, key))
    }

    /// `self[key] = value`. A subclass can override `__setitem__`.
    fn store(self, py: &PyToken<'_>, exact: bool, key: u64, value: u64) -> bool {
        if exact {
            self.set(py, key, value)
        } else {
            unsafe { dict_update_set_via_store(py, self.bits, key, value) }
        }
    }

    /// CPython's `PyODict_SetItem` hashes the key itself, so a hash error keeps
    /// its own text.
    fn set(self, py: &PyToken<'_>, key: u64, value: u64) -> bool {
        let hash = hash_bits(py, key);
        hash != u64::MAX && self.set_hashed(py, key, value, hash)
    }

    fn set_hashed(self, py: &PyToken<'_>, key: u64, value: u64, hash: u64) -> bool {
        let fallible = DictAllocationFailure::Fallible;
        let stored = unsafe { dict_set_row_deferred(py, self.dict, key, value, hash, fallible) };
        // The displaced value can run Python code. It goes after the order.
        let Ok((row, _retired)) = stored else {
            return false;
        };
        if boxed_or_default(unsafe { &mut (*self.object).order }).is_none() {
            crate::record_memory_error_without_allocation(py);
        }
        let place = self.place();
        self.follow(py);
        let kept = self.place() == place;
        if exception_pending(py) {
            if kept {
                let _reverted = unsafe { dict_remove_row_at(py, self.dict, row) };
            }
            return false;
        }
        // A search for an equal key can have moved the row.
        let (row, node) = if kept {
            let node = self.order().is_some_and(|order| order.has(row));
            (Some(row), node.then_some(row))
        } else {
            match self.find_near(py, key, row, hash) {
                Some(found) => found,
                None => return false,
            }
        };
        if let (Some(row), None) = (row, node)
            && let Some(order) = self.change()
        {
            inc_ref_bits(py, key);
            order.insert(row, key, hash, End::Last);
        }
        true
    }

    /// Takes `node` out of the order and gives its key.
    fn unlink<'a>(self, py: &'a PyToken<'_>, node: usize) -> Option<OwnedRuntimeValue<'a>> {
        Some(owned(py, self.change()?.remove(node).key))
    }

    /// Takes `node` out of the order and `row` out of the dict. Both change
    /// before any reference goes.
    fn remove<'a>(
        self,
        py: &'a PyToken<'_>,
        node: Option<usize>,
        row: usize,
    ) -> OwnedRuntimeValue<'a> {
        let value = unsafe { dict_entries(self.dict) }[row].value;
        inc_ref_bits(py, value);
        let value = owned(py, value);
        let _key = node.and_then(|node| self.unlink(py, node));
        drop(unsafe { dict_remove_row_at(py, self.dict, row) });
        value
    }

    /// Removes `key` and returns its value, held. `None` when it is absent or
    /// an error is pending. CPython's `PyODict_DelItem` and `pop` hash the key
    /// themselves, as `PyODict_SetItem` does. `del` alone also takes a key that
    /// only the dict has.
    fn take<'a>(self, py: &'a PyToken<'_>, key: u64, del: bool) -> Option<OwnedRuntimeValue<'a>> {
        let hash = hash_bits(py, key);
        if hash == u64::MAX {
            return None;
        }
        let (row, node) = self.find_near(py, key, NO_NODE, hash)?;
        match row {
            Some(row) if del || node.is_some() => Some(self.remove(py, node, row)),
            Some(_) => None,
            None => {
                let _key = node.and_then(|node| self.unlink(py, node));
                None
            }
        }
    }
}

/// A place in the order that stays correct while Python code runs, as long as
/// the state of the OrderedDict is the same. CPython holds the node itself.
struct Walk {
    node: usize,
    layout: Option<u64>,
    passed: usize,
}

impl Walk {
    fn start(dict: Receiver) -> Self {
        Self {
            node: dict.end(End::First),
            layout: dict.order().and_then(|order| order.layout()),
            passed: 0,
        }
    }

    fn step(&mut self, dict: Receiver) {
        let Some(order) = dict.order() else {
            self.node = NO_NODE;
            return;
        };
        self.passed += 1;
        // New row numbers for the same order are rare, so that walk starts again.
        self.node = if self.layout == order.layout() {
            order.toward(self.node, End::Last)
        } else {
            order.nth(self.passed)
        };
        self.layout = order.layout();
    }
}

pub(crate) fn class(py: &PyToken<'_>) -> u64 {
    let slot = |name, callable, arity| fixed(name, Kind::WrapperDescriptor, callable, arity);
    let method = |name, callable, arity| fixed(name, Kind::MethodDescriptor, callable, arity);
    let named = |name, callable| variadic(name, Kind::MethodDescriptor, callable);
    let methods = || {
        [
            variadic(
                NameId::DunderInit,
                Kind::WrapperDescriptor,
                fn_ref!(ordered_dict_init),
            ),
            slot(NameId::DunderRepr, fn_ref!(ordered_dict_repr), 1),
            slot(NameId::DunderSetitem, fn_ref!(ordered_dict_setitem), 3),
            slot(NameId::DunderDelitem, fn_ref!(ordered_dict_delitem), 2),
            slot(NameId::DunderIter, fn_ref!(ordered_dict_iter), 1),
            slot(NameId::DunderEq, fn_ref!(ordered_dict_eq), 2),
            slot(NameId::DunderNe, fn_ref!(ordered_dict_ne), 2),
            slot(NameId::DunderOr, fn_ref!(ordered_dict_or), 2),
            slot(NameId::DunderRor, fn_ref!(ordered_dict_ror), 2),
            slot(NameId::DunderIor, fn_ref!(ordered_dict_ior), 2),
            method(NameId::DunderReversed, fn_ref!(ordered_dict_reversed), 1),
            method(NameId::DunderReduce, fn_ref!(ordered_dict_reduce), 1),
            method(NameId::Keys, fn_ref!(ordered_dict_keys), 1),
            method(NameId::Values, fn_ref!(ordered_dict_values), 1),
            method(NameId::Items, fn_ref!(ordered_dict_items), 1),
            method(NameId::Copy, fn_ref!(ordered_dict_copy), 1),
            method(NameId::Clear, fn_ref!(ordered_dict_clear), 1),
            named(NameId::Setdefault, fn_ref!(ordered_dict_setdefault)),
            named(NameId::Pop, fn_ref!(ordered_dict_pop)),
            named(NameId::Popitem, fn_ref!(ordered_dict_popitem)),
            named(NameId::MoveToEnd, fn_ref!(ordered_dict_move_to_end)),
            named(NameId::Update, fn_ref!(ordered_dict_update)),
            variadic(
                NameId::Fromkeys,
                Kind::ClassMethodDescriptor,
                fn_ref!(ordered_dict_fromkeys),
            ),
        ]
    };
    init_cached_runtime_class_with_base(
        py,
        &runtime_state(py).collections.ordered_dict,
        "OrderedDict",
        builtin_classes(py).dict,
        RuntimeClassLayout {
            semantics: ClassSemanticPolicy::heap(true, true),
            native_module: Some("collections"),
            layout_size: (std::mem::size_of::<OrderedDict>()
                + std::mem::size_of::<molt_codegen_abi::DictSubclassTail>())
                as i64,
            instance_shape: Some(ObjectShapeId::CollectionsOrderedDict),
            native_slots: Some(crate::object::class_storage::ClassSlotPolicy {
                allows_dict: true,
                allows_weakref: true,
                variable_sized: false,
            }),
        },
        |owner, dict| configure_runtime_class_methods(py, owner, dict, &methods()),
    )
}

/// The view type of `kind`: a subclass of the dict view with its own iterators.
fn view_class(py: &PyToken<'_>, kind: DictionaryViewKind) -> u64 {
    let state = &runtime_state(py).collections;
    let builtins = builtin_classes(py);
    let (slot, name, base) = match kind {
        DictionaryViewKind::Keys => (&state.ordered_keys, "odict_keys", builtins.dict_keys),
        DictionaryViewKind::Values => (&state.ordered_values, "odict_values", builtins.dict_values),
        DictionaryViewKind::Items => (&state.ordered_items, "odict_items", builtins.dict_items),
    };
    let methods = || {
        [
            fixed(
                NameId::DunderIter,
                Kind::WrapperDescriptor,
                fn_ref!(ordered_dict_view_iter),
                1,
            ),
            fixed(
                NameId::DunderReversed,
                Kind::MethodDescriptor,
                fn_ref!(ordered_dict_view_reversed),
                1,
            ),
        ]
    };
    init_cached_runtime_class_with_base(
        py,
        slot,
        name,
        base,
        RuntimeClassLayout {
            semantics: ClassSemanticPolicy::heap(true, false),
            native_module: None,
            layout_size: std::mem::size_of::<DictionaryViewPayload>() as i64,
            instance_shape: None,
            native_slots: Some(crate::object::class_storage::ClassSlotPolicy {
                allows_dict: false,
                allows_weakref: false,
                variable_sized: false,
            }),
        },
        |owner, dict| configure_runtime_class_methods(py, owner, dict, &methods()),
    )
}

fn iterator_class(py: &PyToken<'_>) -> u64 {
    let methods = || {
        [
            fixed(
                NameId::DunderIter,
                Kind::WrapperDescriptor,
                fn_ref!(ordered_dict_iterator_iter),
                1,
            ),
            fixed(
                NameId::DunderNext,
                Kind::WrapperDescriptor,
                fn_ref!(ordered_dict_iterator_next),
                1,
            ),
            fixed(
                NameId::DunderReduce,
                Kind::MethodDescriptor,
                fn_ref!(ordered_dict_iterator_reduce),
                1,
            ),
        ]
    };
    let mut layout =
        heap_layout::<OrderedDictIterator>(ObjectShapeId::CollectionsOrderedDictIterator, false);
    layout.native_module = None;
    init_cached_runtime_class_configured(
        py,
        &runtime_state(py).collections.ordered_dict_iterator,
        "odict_iterator",
        layout,
        |owner, dict| configure_runtime_class_methods(py, owner, dict, &methods()),
    )
}

/// The items of a mapping argument, or the pairs of another iterable, stored
/// one by one. CPython's `mutablemapping_update_arg`.
fn update_from(py: &PyToken<'_>, target: Receiver, exact: bool, source: u64) -> bool {
    let kind = type_of_bits(py, source);
    if kind == builtin_classes(py).dict || kind == builtin_classes(py).frozendict {
        let Ok(Some(storage)) = dict_backing_bits(py, source) else {
            return false;
        };
        let Some(dict) = obj_from_bits(storage).as_ptr() else {
            return false;
        };
        let Some(entries) = (unsafe { dict_snapshot(py, dict, DictSnapshotKind::Entries) }) else {
            return false;
        };
        return entries
            .as_chunks::<2>()
            .0
            .iter()
            .all(|&[key, value]| target.store(py, exact, key, value));
    }
    let Some(call) = optional_call(py, source, NameId::Keys) else {
        return false;
    };
    if let Some(keys) = call {
        let keys = owned(py, keys);
        let Some(mut keys) = OwnedIterator::new(py, keys.bits()) else {
            return false;
        };
        loop {
            let key = match keys.next() {
                Ok(Some(key)) => owned(py, key),
                Ok(None) => return true,
                Err(_) => return false,
            };
            let value = owned(py, crate::molt_index_attached_body(py, source, key.bits()));
            if exception_pending(py) || !target.store(py, exact, key.bits(), value.bits()) {
                return false;
            }
        }
    }
    match optional_call(py, source, NameId::Items) {
        None => false,
        Some(Some(items)) => {
            let items = owned(py, items);
            store_pairs(py, target, exact, items.bits())
        }
        Some(None) => store_pairs(py, target, exact, source),
    }
}

/// The result of `object.name()`, or `Some(None)` when there is no such method.
fn optional_call(py: &PyToken<'_>, object: u64, name: NameId) -> Option<Option<u64>> {
    let missing = missing_bits(py);
    let method =
        crate::molt_get_attr_name_default_attached_body(py, object, name.bits(py), missing);
    if exception_pending(py) {
        return None;
    }
    let method = owned(py, method);
    if method.bits() == missing {
        return Some(None);
    }
    let result = unsafe { call_callable0(py, method.bits()) };
    if exception_pending(py) {
        return None;
    }
    Some(Some(result))
}

fn store_pairs(py: &PyToken<'_>, target: Receiver, exact: bool, pairs: u64) -> bool {
    let Some(mut pairs) = OwnedIterator::new(py, pairs) else {
        return false;
    };
    loop {
        let pair = match pairs.next() {
            Ok(Some(pair)) => owned(py, pair),
            Ok(None) => return true,
            Err(_) => return false,
        };
        let Some(mut parts) = OwnedIterator::new(py, pair.bits()) else {
            return false;
        };
        let mut unpacked = [None, None];
        for (count, part) in unpacked.iter_mut().enumerate() {
            match parts.next() {
                Ok(Some(value)) => *part = Some(owned(py, value)),
                Ok(None) => {
                    let message =
                        format!("need more than {count} value{} to unpack", plural(count));
                    return raise_exception(py, BuiltinExc::ValueError, &message);
                }
                Err(_) => return false,
            }
        }
        let [Some(key), Some(value)] = unpacked else {
            return false;
        };
        match parts.next() {
            Ok(None) => {}
            Ok(Some(extra)) => {
                dec_ref_bits(py, extra);
                return raise_exception(
                    py,
                    BuiltinExc::ValueError,
                    "too many values to unpack (expected 2)",
                );
            }
            Err(_) => return false,
        }
        if !target.store(py, exact, key.bits(), value.bits()) {
            return false;
        }
    }
}

fn plural(count: usize) -> &'static str {
    if count == 1 { "" } else { "s" }
}

/// `update(*args, **kwargs)` after the count check.
fn update(py: &PyToken<'_>, target: Receiver, call: &NativeArguments<'_, '_>) -> bool {
    let exact = target.exact(py);
    if let [source] = *call.values()
        && !update_from(py, target, exact, source)
    {
        return false;
    }
    call.keyword_pairs()
        .all(|(key, value)| target.store(py, exact, key, value))
}

attached!(ordered_dict_init, py, (args, kwargs), {
    let Some(call) = NativeArguments::read(py, "OrderedDict", args, kwargs) else {
        return none();
    };
    let Some(target) = call.receiver(py).and_then(|bits| Receiver::admit(py, bits)) else {
        return none();
    };
    let count = call.values().len();
    if count > 1 {
        let old = crate::object::ops_sys::runtime_target_minor(py) < 13;
        let plural = if old { "s" } else { "" };
        let message = format!("expected at most 1 argument{plural}, got {count}");
        return raise_exception(py, BuiltinExc::TypeError, &message);
    }
    update(py, target, &call);
    none()
});

attached!(ordered_dict_update, py, (args, kwargs), {
    let Some(call) = NativeArguments::read(py, "update", args, kwargs) else {
        return none();
    };
    let Some(target) = call.receiver(py).and_then(|bits| Receiver::admit(py, bits)) else {
        return none();
    };
    let count = call.values().len();
    if count > 1 {
        let message = format!("update() takes at most 1 positional argument ({count} given)");
        return raise_exception(py, BuiltinExc::TypeError, &message);
    }
    update(py, target, &call);
    none()
});

attached!(ordered_dict_fromkeys, py, (args, kwargs), {
    let Some(call) = NativeArguments::read(py, "fromkeys", args, kwargs) else {
        return none();
    };
    let Some(owner) = call.receiver(py) else {
        return none();
    };
    let Some(binding) = call.named(py, "fromkeys", ["iterable", "value"], 1) else {
        return none();
    };
    let ([Some(iterable), value], _guards) = binding.into_parts() else {
        return none();
    };
    crate::object::ops::dict_fromkeys_method(
        py.attached_context(),
        owner,
        iterable,
        value.unwrap_or_else(none),
    ) as u64
});

/// The receiver and the named arguments of one Argument Clinic method.
macro_rules! clinic {
    ($py:ident, $args:ident, $kwargs:ident, $name:literal, $names:expr, $required:literal,
     |$target:ident, $values:pat_param| $body:expr) => {{
        let Some(call) = NativeArguments::read($py, $name, $args, $kwargs) else {
            return none();
        };
        let Some($target) = call
            .receiver($py)
            .and_then(|bits| Receiver::admit($py, bits))
        else {
            return none();
        };
        let Some(binding) = call.named($py, $name, $names, $required) else {
            return none();
        };
        #[allow(irrefutable_let_patterns)]
        let ($values, _guards) = binding.into_parts() else {
            return none();
        };
        $body
    }};
}

attached!(ordered_dict_setitem, py, (bits, key, value), {
    if let Some(target) = Receiver::admit(py, bits) {
        let _ = target.set(py, key, value);
    }
    none()
});

attached!(ordered_dict_delitem, py, (bits, key), {
    if let Some(target) = Receiver::admit(py, bits)
        && target.take(py, key, true).is_none()
        && !exception_pending(py)
    {
        return raise_key_error_with_key(py, key);
    }
    none()
});

attached!(ordered_dict_setdefault, py, (args, kwargs), {
    clinic!(
        py,
        args,
        kwargs,
        "setdefault",
        ["key", "default"],
        1,
        |target, [Some(key), default]| {
            let default = default.unwrap_or_else(none);
            if target.exact(py) {
                let hash = hash_bits(py, key);
                if hash == u64::MAX {
                    return none();
                }
                let found = unsafe { dict_find_entry_with_hash(py, target.dict, key, hash) };
                let value = match found {
                    Ok(Some(row)) => {
                        let rows = unsafe { dict_entries(target.dict) };
                        rows[row].value
                    }
                    Ok(None) if target.set(py, key, default) => default,
                    _ => return none(),
                };
                inc_ref_bits(py, value);
                return value;
            }
            let found = crate::molt_contains_attached_body(py, target.bits, key);
            if exception_pending(py) {
                return none();
            }
            if obj_from_bits(found).as_bool() == Some(true) {
                return crate::molt_index_attached_body(py, target.bits, key);
            }
            if !target.store(py, false, key, default) {
                return none();
            }
            inc_ref_bits(py, default);
            default
        }
    )
});

attached!(ordered_dict_pop, py, (args, kwargs), {
    clinic!(py, args, kwargs, "pop", ["key", "default"], 1, |target,
                                                             [
        Some(key),
        default,
    ]| {
        match (target.take(py, key, false), default) {
            (Some(value), _) => value.into_bits(),
            (None, _) if exception_pending(py) => none(),
            (None, Some(default)) => {
                inc_ref_bits(py, default);
                default
            }
            (None, None) => raise_key_error_with_key(py, key),
        }
    })
});

/// The `last` argument, true by default. None means that its test raised.
fn end(py: &PyToken<'_>, last: Option<u64>) -> Option<End> {
    let last = last.is_none_or(|last| is_truthy(py, obj_from_bits(last)));
    if exception_pending(py) {
        return None;
    }
    Some(if last { End::Last } else { End::First })
}

attached!(ordered_dict_popitem, py, (args, kwargs), {
    clinic!(
        py,
        args,
        kwargs,
        "popitem",
        ["last"],
        0,
        |target, [last]| {
            let Some(end) = end(py, last) else {
                return none();
            };
            let node = target.end(end);
            let Some(order) = target.order().filter(|_| node != NO_NODE) else {
                return raise_exception(py, BuiltinExc::KeyError, "dictionary is empty");
            };
            let entry = order.node(node);
            inc_ref_bits(py, entry.key);
            let key = owned(py, entry.key);
            let Some(node) = target.node_near(py, key.bits(), node, entry.hash) else {
                return none();
            };
            // CPython reads a null pointer when no row holds the key.
            let stored = unsafe { dict_entries(target.dict) }
                .get(node)
                .is_some_and(|row| row.hash.is_some());
            if !stored {
                let _key = target.unlink(py, node);
                return raise_key_error_with_key(py, key.bits());
            }
            let value = target.remove(py, Some(node), node);
            object_bits(alloc_tuple(py, &[key.bits(), value.bits()]))
        }
    )
});

attached!(ordered_dict_move_to_end, py, (args, kwargs), {
    clinic!(
        py,
        args,
        kwargs,
        "move_to_end",
        ["key", "last"],
        1,
        |target, [Some(key), last]| {
            let Some(end) = end(py, last) else {
                return none();
            };
            // An empty order and the key already there need no hash.
            let at_end = target.end(end);
            let Some(order) = target.order().filter(|_| at_end != NO_NODE) else {
                return raise_key_error_with_key(py, key);
            };
            if order.node(at_end).key == key {
                return none();
            }
            let hash = hash_bits(py, key);
            if hash == u64::MAX {
                return none();
            }
            let node = match target.find_near(py, key, NO_NODE, hash) {
                Some((_, Some(node))) => node,
                _ if exception_pending(py) => return none(),
                _ => return raise_key_error_with_key(py, key),
            };
            // The search can run Python code, so the end is read again.
            if target.end(end) != node
                && let Some(order) = target.change()
            {
                let moved = order.remove(node);
                order.insert(node, moved.key, moved.hash, end);
            }
            none()
        }
    )
});

attached!(ordered_dict_clear, py, (bits), {
    let Some(dict) = Receiver::admit(py, bits) else {
        return none();
    };
    // Both are empty before a finalizer can run.
    let order = unsafe {
        (*dict.object).state += 1;
        (*dict.object).order.take()
    };
    let result = crate::molt_dict_clear_attached_body(py, bits);
    if let Some(order) = order {
        order.keys().for_each(|key| dec_ref_bits(py, key));
    }
    result
});

attached!(ordered_dict_copy, py, (bits), {
    let Some(source) = Receiver::admit(py, bits) else {
        return none();
    };
    let exact = source.exact(py);
    let kind = type_of_bits(py, bits);
    let copy = owned(py, unsafe { call_callable0(py, kind) });
    if exception_pending(py) {
        return none();
    }
    let target = if exact {
        Receiver::admit(py, copy.bits())
    } else {
        None
    };
    let state = source.state();
    let mut walk = Walk::start(source);
    while walk.node != NO_NODE {
        let Some(entry) = source.order().map(|order| order.node(walk.node)) else {
            return none();
        };
        inc_ref_bits(py, entry.key);
        let key = owned(py, entry.key);
        let stored = match target {
            Some(target) => {
                let hash = hash_bits(py, key.bits());
                if hash == u64::MAX {
                    return none();
                }
                let row = source.row_near(py, key.bits(), walk.node, hash);
                let Some(row) = row else {
                    if exception_pending(py) {
                        return none();
                    }
                    return raise_key_error_with_key(py, key.bits());
                };
                let value = unsafe { dict_entries(source.dict) }[row].value;
                inc_ref_bits(py, value);
                let value = owned(py, value);
                target.set_hashed(py, key.bits(), value.bits(), entry.hash)
            }
            None => {
                let value = owned(py, crate::molt_index_attached_body(py, bits, key.bits()));
                !exception_pending(py)
                    && unsafe {
                        dict_update_set_via_store(py, copy.bits(), key.bits(), value.bits())
                    }
            }
        };
        if !stored {
            return none();
        }
        if source.state() != state {
            return raise_exception(py, BuiltinExc::RuntimeError, MUTATED);
        }
        walk.step(source);
    }
    copy.into_bits()
});

fn union(py: &PyToken<'_>, left: u64, right: u64) -> u64 {
    let (this, other) = if payload(left).is_some() {
        (left, right)
    } else {
        (right, left)
    };
    if !crate::object::ops_arith::native_slots::admits_dict_union_operand(other) {
        return not_implemented_bits(py);
    }
    let kind = type_of_bits(py, this);
    let result = owned(py, unsafe { call_callable1(py, kind, left) });
    if exception_pending(py) {
        return none();
    }
    let Some(target) = Receiver::admit(py, result.bits()) else {
        return none();
    };
    if !update_from(py, target, target.exact(py), right) {
        return none();
    }
    result.into_bits()
}

attached!(ordered_dict_or, py, (bits, other), union(py, bits, other));
attached!(ordered_dict_ror, py, (bits, other), union(py, other, bits));

attached!(ordered_dict_ior, py, (bits, other), {
    let Some(target) = Receiver::admit(py, bits) else {
        return none();
    };
    if !update_from(py, target, target.exact(py), other) {
        return none();
    }
    inc_ref_bits(py, bits);
    bits
});

/// Same keys in the same order. None means that a comparison raised.
fn same_order(py: &PyToken<'_>, left: Receiver, right: Receiver) -> Option<bool> {
    let states = (left.state(), right.state());
    let (mut walk, mut other_walk) = (Walk::start(left), Walk::start(right));
    loop {
        if walk.node == NO_NODE || other_walk.node == NO_NODE {
            return Some(walk.node == other_walk.node);
        }
        let key = left.order()?.node(walk.node).key;
        let other = right.order()?.node(other_walk.node).key;
        inc_ref_bits(py, key);
        inc_ref_bits(py, other);
        let (key, other) = (owned(py, key), owned(py, other));
        let outcome =
            compare_object_eq_bool(py, obj_from_bits(key.bits()), obj_from_bits(other.bits()));
        if matches!(outcome, CompareBoolOutcome::Error) {
            return None;
        }
        if (left.state(), right.state()) != states {
            return raise_exception(py, BuiltinExc::RuntimeError, MUTATED);
        }
        if !matches!(outcome, CompareBoolOutcome::True) {
            return Some(false);
        }
        walk.step(left);
        other_walk.step(right);
    }
}

fn compare(py: &PyToken<'_>, bits: u64, other: u64, op: RichCompareOp) -> u64 {
    let Some(left) = Receiver::admit(py, bits) else {
        return none();
    };
    let items = BuiltinComparison::Dict.invoke(py, bits, other, op);
    if payload(other).is_none() || exception_pending(py) {
        return items;
    }
    let equal = op == RichCompareOp::Eq;
    if obj_from_bits(items).as_bool() != Some(equal) {
        return items;
    }
    let Some(right) = Receiver::admit(py, other) else {
        return none();
    };
    match same_order(py, left, right) {
        Some(same) => MoltObject::from_bool(same == equal).bits(),
        None => none(),
    }
}

attached!(
    ordered_dict_eq,
    py,
    (bits, other),
    compare(py, bits, other, RichCompareOp::Eq)
);
attached!(
    ordered_dict_ne,
    py,
    (bits, other),
    compare(py, bits, other, RichCompareOp::Ne)
);

attached!(ordered_dict_repr, py, (bits), {
    let Some(dict) = Receiver::admit(py, bits) else {
        return none();
    };
    let Some(ptr) = obj_from_bits(bits).as_ptr() else {
        return none();
    };
    let name = class_short_name(type_of_bits(py, bits));
    if unsafe { dict_len(dict.dict) } == 0 {
        return object_bits(alloc_string(py, &[&name[..], b"()"].concat()));
    }
    let guard = ReprGuard::new(py, ptr);
    if !guard.active() {
        if exception_pending(py) {
            return none();
        }
        return object_bits(alloc_string(py, b"..."));
    }
    // CPython copies through the mapping protocol of a subclass first.
    let copy = owned(py, crate::object::ops_dict::copy_dict(py, bits));
    if exception_pending(py) {
        return none();
    }
    let items = owned(py, dict_repr_slot(py.attached_context(), copy.bits()));
    if exception_pending(py) {
        return none();
    }
    let Some(items) = string_obj_bytes(obj_from_bits(items.bits())) else {
        return none();
    };
    object_bits(alloc_string(py, &[&name[..], b"(", &items, b")"].concat()))
});

attached!(ordered_dict_reduce, py, (bits), {
    let state = owned(py, crate::molt_object_getstate_attached_body(py, bits));
    if exception_pending(py) {
        return none();
    }
    let method = owned(
        py,
        crate::molt_get_attr_name_attached_body(py, bits, NameId::Items.bits(py)),
    );
    if exception_pending(py) {
        return none();
    }
    let items = owned(py, unsafe { call_callable0(py, method.bits()) });
    if exception_pending(py) {
        return none();
    }
    let iterator = owned(py, crate::molt_iter_checked_attached_body(py, items.bits()));
    if exception_pending(py) {
        return none();
    }
    let arguments = owned(py, object_bits(alloc_tuple(py, &[])));
    if exception_pending(py) {
        return none();
    }
    object_bits(alloc_tuple(
        py,
        &[
            type_of_bits(py, bits),
            arguments.bits(),
            state.bits(),
            none(),
            iterator.bits(),
        ],
    ))
});

fn view(py: &PyToken<'_>, bits: u64, kind: DictionaryViewKind) -> u64 {
    match Receiver::admit(py, bits) {
        Some(dict) => match view_class(py, kind) {
            0 => none(),
            class => allocate_view(py, dict.storage, bits, kind, class),
        },
        None => none(),
    }
}

attached!(
    ordered_dict_keys,
    py,
    (bits),
    view(py, bits, DictionaryViewKind::Keys)
);
attached!(
    ordered_dict_values,
    py,
    (bits),
    view(py, bits, DictionaryViewKind::Values)
);
attached!(
    ordered_dict_items,
    py,
    (bits),
    view(py, bits, DictionaryViewKind::Items)
);

fn iterate(py: &PyToken<'_>, bits: u64, kind: u64) -> u64 {
    let Some(dict) = Receiver::admit(py, bits) else {
        return none();
    };
    let iterator = match obj_from_bits(iterator_class(py)).as_ptr() {
        Some(class) => unsafe { alloc_instance_for_class(py, class) },
        None => none(),
    };
    let shape = ObjectShapeId::CollectionsOrderedDictIterator;
    let Some(ptr) = shaped::<OrderedDictIterator>(iterator, shape) else {
        return none();
    };
    let node = dict.end(if kind & REVERSE == 0 {
        End::First
    } else {
        End::Last
    });
    let order = dict.order().filter(|_| node != NO_NODE);
    let key = order.as_ref().map_or(0, |order| order.node(node).key);
    if node != NO_NODE {
        inc_ref_bits(py, key);
    }
    inc_ref_bits(py, bits);
    unsafe {
        ptr.write(OrderedDictIterator {
            owner: bits,
            key,
            node,
            state: dict.state(),
            size: dict_len(dict.dict),
            kind,
        });
    }
    iterator
}

attached!(ordered_dict_iter, py, (bits), iterate(py, bits, 0));
attached!(
    ordered_dict_reversed,
    py,
    (bits),
    iterate(py, bits, REVERSE)
);

/// A view of the exact view type of an OrderedDict, by its storage kind.
fn iterate_view(py: &PyToken<'_>, bits: u64, direction: u64) -> u64 {
    let ptr = obj_from_bits(bits).as_ptr();
    let kind = match ptr.map(|ptr| unsafe { object_type_id(ptr) }) {
        Some(TYPE_ID_DICT_KEYS_VIEW) => 0,
        Some(TYPE_ID_DICT_VALUES_VIEW) => VALUES,
        Some(TYPE_ID_DICT_ITEMS_VIEW) => ITEMS,
        _ => {
            return raise_exception(
                py,
                BuiltinExc::TypeError,
                "descriptor requires an OrderedDict view",
            );
        }
    };
    let owner = ptr.map_or(0, |ptr| unsafe {
        (*ptr.cast::<DictionaryViewPayload>()).owner
    });
    iterate(py, owner, kind | direction)
}

attached!(
    ordered_dict_view_iter,
    py,
    (bits),
    iterate_view(py, bits, 0)
);
attached!(
    ordered_dict_view_reversed,
    py,
    (bits),
    iterate_view(py, bits, REVERSE)
);

attached!(ordered_dict_iterator_iter, py, (bits), {
    inc_ref_bits(py, bits);
    bits
});

/// The next item, or None when the iterator has ended or has raised. CPython's
/// `odictiter_iternext`. A release or a key search can run code that uses this
/// iterator again, so no borrow of it lives across one.
fn advance(py: &PyToken<'_>, iterator: *mut OrderedDictIterator) -> Option<u64> {
    let OrderedDictIterator {
        owner,
        key,
        node,
        state,
        size,
        kind,
    } = unsafe { iterator.read() };
    if owner == 0 {
        return None;
    }
    let dict = Receiver::admit(py, owner)?;
    let ended = node == NO_NODE;
    if ended || dict.state() != state {
        unsafe {
            (*iterator).owner = 0;
            (*iterator).node = NO_NODE;
        }
        let _owner = owned(py, owner);
        if ended {
            return None;
        }
        let _key = owned(py, key);
        return raise_exception(py, BuiltinExc::RuntimeError, MUTATED);
    }
    if size != unsafe { dict_len(dict.dict) } {
        // No dict has this size, so the error stays.
        unsafe { (*iterator).size = usize::MAX };
        return raise_exception(
            py,
            BuiltinExc::RuntimeError,
            "OrderedDict changed size during iteration",
        );
    }
    // This step holds the dict and the key from here. The iterator keeps its
    // key while the key is hashed and compared, as CPython's does.
    inc_ref_bits(py, owner);
    let _dict = owned(py, owner);
    inc_ref_bits(py, key);
    let _searched = owned(py, key);
    let hash = hash_bits(py, key);
    let found = (hash != u64::MAX)
        .then(|| dict.node_near(py, key, node, hash))
        .flatten();
    // The iterator's key now: that code can have moved it on.
    let current = unsafe { (*iterator).node };
    unsafe { (*iterator).node = NO_NODE };
    let current = (current != NO_NODE).then(|| owned(py, unsafe { (*iterator).key }));
    let node = found?;
    let direction = if kind & REVERSE == 0 {
        End::Last
    } else {
        End::First
    };
    let order = dict.order()?;
    let next = order.toward(node, direction);
    if next != NO_NODE && unsafe { (*iterator).owner } != 0 {
        let key = order.node(next).key;
        inc_ref_bits(py, key);
        unsafe {
            (*iterator).key = key;
            (*iterator).node = next;
        }
    }
    let key = current?;
    if kind & (ITEMS | VALUES) == 0 {
        return Some(key.into_bits());
    }
    // CPython reads the value with a second lookup, which hashes the key again.
    let hash = hash_bits(py, key.bits());
    let row = (hash != u64::MAX)
        .then(|| dict.row_near(py, key.bits(), node, hash))
        .flatten();
    let Some(row) = row else {
        unsafe { detach_iterator(iterator.cast(), |bits| dec_ref_bits(py, bits)) };
        if exception_pending(py) {
            return None;
        }
        return raise_key_error_with_key(py, key.bits());
    };
    let value = unsafe { dict_entries(dict.dict) }[row].value;
    inc_ref_bits(py, value);
    let value = owned(py, value);
    if kind & VALUES != 0 {
        return Some(value.into_bits());
    }
    let item = object_bits(alloc_tuple(py, &[key.bits(), value.bits()]));
    (!exception_pending(py)).then_some(item)
}

fn iterator_payload(py: &PyToken<'_>, bits: u64) -> Option<*mut OrderedDictIterator> {
    shaped(bits, ObjectShapeId::CollectionsOrderedDictIterator).or_else(|| {
        raise_exception(
            py,
            BuiltinExc::TypeError,
            "descriptor requires an 'odict_iterator' object",
        )
    })
}

attached!(ordered_dict_iterator_next, py, (bits), {
    let Some(ptr) = iterator_payload(py, bits) else {
        return none();
    };
    match advance(py, ptr) {
        Some(item) => item,
        None if exception_pending(py) => none(),
        None => raise_exception(py, BuiltinExc::StopIteration, ""),
    }
});

// `(iter, (the items still to give,))`. The iterator does not move.
attached!(ordered_dict_iterator_reduce, py, (bits), {
    let Some(ptr) = iterator_payload(py, bits) else {
        return none();
    };
    let source = unsafe { &*ptr };
    let mut rest = OrderedDictIterator { ..*source };
    unsafe { visit_iterator((&raw mut rest).cast(), |bits| inc_ref_bits(py, bits)) };
    let mut items = Vec::new();
    let mut bits = Vec::new();
    while let Some(item) = advance(py, &raw mut rest) {
        let item = owned(py, item);
        // The walk has no end when plain dict methods made the order a cycle.
        if items.try_reserve(1).is_err() || bits.try_reserve(1).is_err() {
            crate::record_memory_error_without_allocation(py);
            break;
        }
        bits.push(item.bits());
        items.push(item);
    }
    unsafe { detach_iterator((&raw mut rest).cast(), |bits| dec_ref_bits(py, bits)) };
    if exception_pending(py) {
        return none();
    }
    let list = owned(py, object_bits(alloc_list(py, &bits)));
    if exception_pending(py) {
        return none();
    }
    let arguments = owned(py, object_bits(alloc_tuple(py, &[list.bits()])));
    if exception_pending(py) {
        return none();
    }
    let iter = match crate::builtins::functions::lookup_builtin_name(py, "iter") {
        Ok(Some(iter)) => owned(py, iter),
        Ok(None) => return raise_exception(py, BuiltinExc::AttributeError, "iter"),
        Err(()) => return none(),
    };
    object_bits(alloc_tuple(py, &[iter.bits(), arguments.bits()]))
});
