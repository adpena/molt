//! `collections.OrderedDict`: a dict subclass whose order can change.
//!
//! The order is the order of the dict storage's own rows, so repr, `dict(od)`,
//! equality and the C-API read it with no second structure. CPython keeps a
//! linked list beside the table instead. Pinned CPython Objects/odictobject.c
//! owns the order of calls, errors and mutation checks. The storage's structure
//! epoch does the work of CPython's `od_state`.
use super::{Method, fixed, heap_layout, none, object_bits, owned, shaped, variadic};
use crate::builtins::classes::class_name_for_error;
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
    DictEnd, dict_backing_bits, dict_find_entry_with_hash, dict_first_row, dict_last_row,
    dict_layout_epoch, dict_move_row, dict_remove_at, dict_remove_last,
    dict_set_with_hash_in_place, dict_structural_epoch, dict_update_set_via_store,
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

/// Every row before `first` is deleted while the storage has this layout epoch.
/// Zero is always a correct `first`.
#[repr(C)]
struct OrderedDict {
    first: u64,
    layout: u64,
}

const NO_ROW: u64 = u64::MAX;

#[repr(C)]
struct OrderedDictIterator {
    /// The dict storage; zero once the iterator has ended.
    storage: u64,
    state: u64,
    /// The next row to give, or `NO_ROW` after the last one.
    row: u64,
    /// Bits of `ITEMS`, `VALUES` and `REVERSE`.
    kind: u64,
}

const VALUES: u64 = 1;
const ITEMS: u64 = 2;
const REVERSE: u64 = 4;

pub(super) unsafe fn detach(ptr: *mut u8) {
    // The storage can go away here and come back with a new epoch.
    unsafe { (*ptr.cast::<OrderedDict>()).first = 0 };
}

pub(super) unsafe fn visit_iterator(ptr: *mut u8, mut visit: impl FnMut(u64)) {
    let storage = unsafe { (*ptr.cast::<OrderedDictIterator>()).storage };
    if storage != 0 {
        visit(storage);
    }
}

pub(super) unsafe fn detach_iterator(ptr: *mut u8, mut detach: impl FnMut(u64)) {
    let storage = unsafe { std::mem::take(&mut (*ptr.cast::<OrderedDictIterator>()).storage) };
    if storage != 0 {
        detach(storage);
    }
}

fn payload(bits: u64) -> Option<*mut OrderedDict> {
    shaped(bits, ObjectShapeId::CollectionsOrderedDict)
}

/// An admitted OrderedDict and its dict storage, both borrowed.
#[derive(Clone, Copy)]
struct Receiver {
    bits: u64,
    hint: *mut OrderedDict,
    storage: u64,
    dict: *mut u8,
}

impl Receiver {
    fn admit(py: &PyToken<'_>, bits: u64) -> Option<Self> {
        let Some(hint) = payload(bits) else {
            return raise_exception(
                py,
                BuiltinExc::TypeError,
                "descriptor requires a 'collections.OrderedDict' object",
            );
        };
        let storage = dict_backing_bits(py, bits).ok()??;
        Some(Self {
            bits,
            hint,
            storage,
            dict: obj_from_bits(storage).as_ptr()?,
        })
    }

    fn exact(self, py: &PyToken<'_>) -> bool {
        type_of_bits(py, self.bits) == class(py)
    }

    fn state(self) -> u64 {
        unsafe { dict_structural_epoch(self.dict) }
    }

    fn first(self) -> Option<usize> {
        let hint = unsafe { &*self.hint };
        let from = if hint.layout == unsafe { dict_layout_epoch(self.dict) } {
            hint.first as usize
        } else {
            0
        };
        let first = unsafe { dict_first_row(self.dict, from) }?;
        self.note_first(first);
        Some(first)
    }

    fn note_first(self, first: usize) {
        unsafe {
            (*self.hint).first = first as u64;
            (*self.hint).layout = dict_layout_epoch(self.dict);
        }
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
        hash != u64::MAX && unsafe { dict_set_with_hash_in_place(py, self.dict, key, value, hash) }
    }

    /// Removes `key` and returns its value, held. `None` when it is absent or
    /// an error is pending. CPython's `PyODict_DelItem` and `pop` hash the key
    /// themselves, as `PyODict_SetItem` does.
    fn take<'a>(self, py: &'a PyToken<'_>, key: u64) -> Option<OwnedRuntimeValue<'a>> {
        let hash = hash_bits(py, key);
        if hash == u64::MAX {
            return None;
        }
        let row = unsafe { dict_find_entry_with_hash(py, self.dict, key, hash) }.ok()??;
        let value = unsafe { dict_entries(self.dict) }[row].value;
        inc_ref_bits(py, value);
        let value = owned(py, value);
        drop(unsafe { dict_remove_at(py, self.dict, row) });
        Some(value)
    }
}

pub(crate) fn class(py: &PyToken<'_>) -> u64 {
    let slot = |name, callable, arity| fixed(name, Kind::WrapperDescriptor, callable, arity);
    let method = |name, callable, arity| fixed(name, Kind::MethodDescriptor, callable, arity);
    let named = |name, callable| variadic(name, Kind::MethodDescriptor, callable);
    let methods: [Method<'static>; 23] = [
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
    ];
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
        |owner, dict| configure_runtime_class_methods(py, owner, dict, &methods),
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
    let methods = [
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
    ];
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
        |owner, dict| configure_runtime_class_methods(py, owner, dict, &methods),
    )
}

fn iterator_class(py: &PyToken<'_>) -> u64 {
    let methods = [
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
    ];
    let mut layout =
        heap_layout::<OrderedDictIterator>(ObjectShapeId::CollectionsOrderedDictIterator, false);
    layout.native_module = None;
    init_cached_runtime_class_configured(
        py,
        &runtime_state(py).collections.ordered_dict_iterator,
        "odict_iterator",
        layout,
        |owner, dict| configure_runtime_class_methods(py, owner, dict, &methods),
    )
}

/// The items of a mapping argument, or the pairs of another iterable, stored
/// one by one. CPython's `mutablemapping_update_arg`.
fn update_from(py: &PyToken<'_>, target: Receiver, exact: bool, source: u64) -> bool {
    let kind = type_of_bits(py, source);
    if kind == builtin_classes(py).dict || (exact && kind == class(py)) {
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
        && target.take(py, key).is_none()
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
                return crate::molt_dict_setdefault_attached_body(py, target.bits, key, default);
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
        match (target.take(py, key), default) {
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
fn end(py: &PyToken<'_>, last: Option<u64>) -> Option<DictEnd> {
    let last = last.is_none_or(|last| is_truthy(py, obj_from_bits(last)));
    if exception_pending(py) {
        return None;
    }
    Some(if last { DictEnd::Last } else { DictEnd::First })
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
            let find = || match end {
                DictEnd::First => target.first(),
                DictEnd::Last => unsafe { dict_last_row(target.dict, usize::MAX) },
            };
            let Some(row) = find() else {
                return raise_exception(py, BuiltinExc::KeyError, "dictionary is empty");
            };
            let entry = unsafe { dict_entries(target.dict) }[row];
            let item = object_bits(alloc_tuple(py, &[entry.key, entry.value]));
            if exception_pending(py) {
                return none();
            }
            // The allocation can collect, and a finalizer can change the dict.
            let same =
                find().filter(|&now| unsafe { dict_entries(target.dict) }[now].key == entry.key);
            let Some(row) = same else {
                dec_ref_bits(py, item);
                return raise_exception(py, BuiltinExc::RuntimeError, MUTATED);
            };
            unsafe {
                match end {
                    DictEnd::First => drop(dict_remove_at(py, target.dict, row)),
                    DictEnd::Last => drop(dict_remove_last(py, target.dict)),
                }
            }
            item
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
            let at_end = match end {
                DictEnd::First => target.first(),
                DictEnd::Last => unsafe { dict_last_row(target.dict, usize::MAX) },
            };
            // An empty dict and the entry already there need no hash.
            let Some(at_end) = at_end else {
                return raise_key_error_with_key(py, key);
            };
            if unsafe { dict_entries(target.dict) }[at_end].key == key {
                return none();
            }
            let hash = hash_bits(py, key);
            if hash == u64::MAX {
                return none();
            }
            let row = match unsafe { dict_find_entry_with_hash(py, target.dict, key, hash) } {
                Ok(Some(row)) => row,
                Ok(None) => return raise_key_error_with_key(py, key),
                Err(()) => return none(),
            };
            // The search ran Python code, so the first row is read again.
            let first = target.first().unwrap_or(row);
            if let Some(row) = unsafe { dict_move_row(py, target.dict, row, first, end) }
                && end == DictEnd::First
            {
                target.note_first(row);
            }
            none()
        }
    )
});

attached!(
    ordered_dict_clear,
    py,
    (bits),
    crate::molt_dict_clear_attached_body(py, bits)
);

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
    let mut row = 0;
    while let Some(entry) = unsafe { dict_next_entry(source.dict, &mut row) } {
        inc_ref_bits(py, entry.key);
        let key = owned(py, entry.key);
        let stored = match (target, entry.hash) {
            (Some(target), Some(hash)) => unsafe {
                inc_ref_bits(py, entry.value);
                let value = owned(py, entry.value);
                dict_set_with_hash_in_place(py, target.dict, key.bits(), value.bits(), hash.get())
            },
            _ => {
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
    let (mut row, mut other_row) = (0, 0);
    loop {
        let entries = unsafe {
            (
                dict_next_entry(left.dict, &mut row),
                dict_next_entry(right.dict, &mut other_row),
            )
        };
        let (Some(entry), Some(other)) = entries else {
            return Some(entries.0.is_none() && entries.1.is_none());
        };
        inc_ref_bits(py, entry.key);
        inc_ref_bits(py, other.key);
        let (key, other) = (owned(py, entry.key), owned(py, other.key));
        match compare_object_eq_bool(py, obj_from_bits(key.bits()), obj_from_bits(other.bits())) {
            CompareBoolOutcome::True => {}
            CompareBoolOutcome::Error => return None,
            _ => return Some(false),
        }
        if (left.state(), right.state()) != states {
            return raise_exception(py, BuiltinExc::RuntimeError, MUTATED);
        }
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
    let name = class_name_for_error(type_of_bits(py, bits)).into_bytes();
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
    let row = if kind & REVERSE == 0 {
        dict.first()
    } else {
        unsafe { dict_last_row(dict.dict, usize::MAX) }
    };
    inc_ref_bits(py, dict.storage);
    unsafe {
        (*ptr).state = dict.state();
        (*ptr).row = row.map_or(NO_ROW, |row| row as u64);
        (*ptr).kind = kind;
        (*ptr).storage = dict.storage;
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

/// The next item, or None when the iterator has ended or has raised.
fn advance(py: &PyToken<'_>, iterator: &mut OrderedDictIterator) -> Option<u64> {
    let dict = obj_from_bits(iterator.storage).as_ptr()?;
    let live = iterator.row != NO_ROW;
    if !live || unsafe { dict_structural_epoch(dict) } != iterator.state {
        let storage = std::mem::take(&mut iterator.storage);
        dec_ref_bits(py, storage);
        if live {
            return raise_exception(py, BuiltinExc::RuntimeError, MUTATED);
        }
        return None;
    }
    let row = iterator.row as usize;
    let entry = unsafe { dict_entries(dict) }[row];
    let next = unsafe {
        if iterator.kind & REVERSE == 0 {
            dict_first_row(dict, row + 1)
        } else {
            dict_last_row(dict, row)
        }
    };
    iterator.row = next.map_or(NO_ROW, |row| row as u64);
    if iterator.kind & ITEMS != 0 {
        let item = object_bits(alloc_tuple(py, &[entry.key, entry.value]));
        return (!exception_pending(py)).then_some(item);
    }
    let item = if iterator.kind & VALUES != 0 {
        entry.value
    } else {
        entry.key
    };
    inc_ref_bits(py, item);
    Some(item)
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
    match advance(py, unsafe { &mut *ptr }) {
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
    let mut rest = OrderedDictIterator {
        storage: source.storage,
        state: source.state,
        row: source.row,
        kind: source.kind,
    };
    if rest.storage != 0 {
        inc_ref_bits(py, rest.storage);
    }
    let mut items = Vec::new();
    while let Some(item) = advance(py, &mut rest) {
        items.push(owned(py, item));
    }
    if rest.storage != 0 {
        dec_ref_bits(py, rest.storage);
    }
    if exception_pending(py) {
        return none();
    }
    let items: Vec<u64> = items.iter().map(|item| item.bits()).collect();
    let list = owned(py, object_bits(alloc_list(py, &items)));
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
