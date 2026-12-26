//! The native types of CPython's `_collections`.
use std::sync::atomic::AtomicU64;

use crate::builtins::functions::RuntimeCallableRef;
use crate::builtins::functions::native_callable::NativeCallableKind;
use crate::builtins::types::{
    ClassSemanticPolicy, NO_RUNTIME_ARGUMENT_NAMES, RuntimeClassLayout,
    RuntimeClassMethodSpec as Method, RuntimeMethodSignature,
};
use crate::object::ObjectShapeId;
use crate::{MoltObject, NameId, PyToken};
use molt_runtime_core::OwnedRuntimeValue;

/// A runtime entry with one argument for each named value.
macro_rules! attached {
    ($name:ident, $py:ident, ($($argument:ident),*), $body:expr $(,)?) => {
        pub(crate) extern "C" fn $name(context: u64, $($argument: u64),*) -> u64 {
            let attached = unsafe { crate::PyToken::from_attached_context(context) };
            crate::with_attached_entry_nopanic!(attached, $py, { $body })
        }
    };
}

pub(crate) use attached;

pub(crate) mod default_dict;
pub(crate) mod deque;
mod key_order;
pub(crate) mod ordered_dict;
pub(crate) mod tuplegetter;

/// The runtime holds one reference to each class once a program asks for it.
#[derive(Default)]
pub(crate) struct CollectionsRuntimeState {
    default_dict: AtomicU64,
    deque: AtomicU64,
    deque_iterator: AtomicU64,
    deque_reverse_iterator: AtomicU64,
    ordered_dict: AtomicU64,
    ordered_dict_iterator: AtomicU64,
    ordered_items: AtomicU64,
    ordered_keys: AtomicU64,
    ordered_values: AtomicU64,
    tuplegetter: AtomicU64,
}

impl CollectionsRuntimeState {
    pub(crate) fn slots(&self) -> [&AtomicU64; 10] {
        [
            &self.default_dict,
            &self.deque,
            &self.deque_iterator,
            &self.deque_reverse_iterator,
            &self.ordered_dict,
            &self.ordered_dict_iterator,
            &self.ordered_items,
            &self.ordered_keys,
            &self.ordered_values,
            &self.tuplegetter,
        ]
    }
}

pub(crate) unsafe fn visit_owned_edges(shape: ObjectShapeId, ptr: *mut u8, visit: impl FnMut(u64)) {
    unsafe {
        match shape {
            // It owns no reference outside the dict tail.
            ObjectShapeId::DictSubclass => {}
            ObjectShapeId::CollectionsOrderedDict => ordered_dict::visit(ptr, visit),
            ObjectShapeId::CollectionsOrderedDictIterator => {
                ordered_dict::visit_iterator(ptr, visit)
            }
            ObjectShapeId::CollectionsDefaultDict => default_dict::visit(ptr, visit),
            ObjectShapeId::CollectionsDeque => deque::visit(ptr, visit),
            ObjectShapeId::CollectionsDequeIterator
            | ObjectShapeId::CollectionsDequeReverseIterator => deque::visit_iterator(ptr, visit),
            ObjectShapeId::CollectionsTupleGetter => tuplegetter::visit(ptr, visit),
            _ => unreachable!("non-collections object shape"),
        }
    }
}

/// Takes every owned edge and frees the native storage that held it.
pub(crate) unsafe fn detach_owned_edges(
    shape: ObjectShapeId,
    ptr: *mut u8,
    detach: impl FnMut(u64),
) {
    unsafe {
        match shape {
            ObjectShapeId::DictSubclass => {}
            ObjectShapeId::CollectionsOrderedDict => ordered_dict::detach(ptr, detach),
            ObjectShapeId::CollectionsOrderedDictIterator => {
                ordered_dict::detach_iterator(ptr, detach)
            }
            ObjectShapeId::CollectionsDefaultDict => default_dict::detach(ptr, detach),
            ObjectShapeId::CollectionsDeque => deque::detach(ptr, detach),
            ObjectShapeId::CollectionsDequeIterator
            | ObjectShapeId::CollectionsDequeReverseIterator => deque::detach_iterator(ptr, detach),
            ObjectShapeId::CollectionsTupleGetter => tuplegetter::detach(ptr, detach),
            _ => unreachable!("non-collections object shape"),
        }
    }
}

/// The native payload of `bits` when its object has this shape.
fn shaped<T>(bits: u64, shape: ObjectShapeId) -> Option<*mut T> {
    crate::obj_from_bits(bits)
        .as_ptr()
        .filter(|&ptr| unsafe {
            crate::object_type_id(ptr) == crate::TYPE_ID_OBJECT
                && crate::object::object_shape_id(ptr) == shape
        })
        .map(|ptr| ptr.cast())
}

fn none() -> u64 {
    MoltObject::none().bits()
}

/// The object at `ptr`, or None's bits after a failed allocation.
fn object_bits(ptr: *mut u8) -> u64 {
    if ptr.is_null() {
        none()
    } else {
        MoltObject::from_ptr(ptr).bits()
    }
}

/// `slot`'s value, made in a new box when it is absent. None, with nothing
/// changed, means that memory ran out: `Box::new` would end the process.
fn boxed_or_default<T: Default>(slot: &mut Option<Box<T>>) -> Option<&mut T> {
    if slot.is_none() {
        let layout = std::alloc::Layout::new::<T>();
        assert_ne!(layout.size(), 0, "a box without storage has no allocation");
        let ptr = unsafe { std::alloc::alloc(layout) }.cast::<T>();
        if ptr.is_null() {
            return None;
        }
        *slot = Some(unsafe {
            ptr.write(T::default());
            Box::from_raw(ptr)
        });
    }
    slot.as_deref_mut()
}

fn owned<'a>(py: &'a PyToken<'_>, bits: u64) -> OwnedRuntimeValue<'a> {
    unsafe { OwnedRuntimeValue::from_owned_bits(py.core_token(), bits) }
}

fn fixed(
    name: NameId,
    kind: NativeCallableKind,
    callable: RuntimeCallableRef,
    arity: u64,
) -> Method<'static> {
    Method::fixed(name, kind, callable, arity)
}

/// A method that reads its own `*args` and `**kwargs`.
fn variadic(
    name: NameId,
    kind: NativeCallableKind,
    callable: RuntimeCallableRef,
) -> Method<'static> {
    Method::with_signature(
        name,
        kind,
        callable,
        2,
        RuntimeMethodSignature::new(NO_RUNTIME_ARGUMENT_NAMES, true, true),
    )
}

fn heap_layout<T>(shape: ObjectShapeId, subclassable: bool) -> RuntimeClassLayout {
    RuntimeClassLayout {
        semantics: ClassSemanticPolicy::heap(true, subclassable),
        native_module: Some("collections"),
        layout_size: (std::mem::size_of::<T>()
            + std::mem::size_of::<molt_codegen_abi::InstanceDictTail>())
            as i64,
        instance_shape: Some(shape),
        native_slots: Some(crate::object::class_storage::ClassSlotPolicy {
            allows_dict: false,
            allows_weakref: subclassable,
            variable_sized: false,
        }),
    }
}

pub(crate) fn molt_collections_defaultdict_type_attached_body(py: &PyToken<'_>) -> u64 {
    crate::with_attached_entry_nopanic!(py, py, {
        crate::state::cache::retain_cached_result(py, default_dict::class(py))
    })
}

pub(crate) fn molt_collections_deque_type_attached_body(py: &PyToken<'_>) -> u64 {
    crate::with_attached_entry_nopanic!(py, py, {
        crate::state::cache::retain_cached_result(py, deque::class(py))
    })
}

pub(crate) fn molt_collections_deque_iterator_type_attached_body(py: &PyToken<'_>) -> u64 {
    crate::with_attached_entry_nopanic!(py, py, {
        crate::state::cache::retain_cached_result(py, deque::iterator_class(py))
    })
}

pub(crate) fn molt_collections_deque_reverse_iterator_type_attached_body(py: &PyToken<'_>) -> u64 {
    crate::with_attached_entry_nopanic!(py, py, {
        crate::state::cache::retain_cached_result(py, deque::reverse_iterator_class(py))
    })
}

pub(crate) fn molt_collections_ordered_dict_type_attached_body(py: &PyToken<'_>) -> u64 {
    crate::with_attached_entry_nopanic!(py, py, {
        crate::state::cache::retain_cached_result(py, ordered_dict::class(py))
    })
}

pub(crate) fn molt_collections_tuplegetter_type_attached_body(py: &PyToken<'_>) -> u64 {
    crate::with_attached_entry_nopanic!(py, py, {
        crate::state::cache::retain_cached_result(py, tuplegetter::class(py))
    })
}

include!("../attached_exports_generated/builtins/collections.rs");
