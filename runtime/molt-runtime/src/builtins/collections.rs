//! The native types of CPython's `_collections`.
use std::sync::atomic::AtomicU64;

use crate::PyToken;
use crate::object::ObjectShapeId;

pub(crate) mod tuplegetter;

/// The runtime holds one reference to each class once a program asks for it.
#[derive(Default)]
pub(crate) struct CollectionsRuntimeState {
    tuplegetter: AtomicU64,
}

impl CollectionsRuntimeState {
    pub(crate) fn slots(&self) -> [&AtomicU64; 1] {
        [&self.tuplegetter]
    }
}

pub(crate) unsafe fn visit_owned_edges(shape: ObjectShapeId, ptr: *mut u8, visit: impl FnMut(u64)) {
    match shape {
        ObjectShapeId::CollectionsTupleGetter => unsafe { tuplegetter::visit(ptr, visit) },
        _ => unreachable!("non-collections object shape"),
    }
}

pub(crate) unsafe fn detach_owned_edges(
    shape: ObjectShapeId,
    ptr: *mut u8,
    detach: impl FnMut(u64),
) {
    match shape {
        ObjectShapeId::CollectionsTupleGetter => unsafe { tuplegetter::detach(ptr, detach) },
        _ => unreachable!("non-collections object shape"),
    }
}

pub(crate) fn molt_collections_tuplegetter_type_attached_body(py: &PyToken<'_>) -> u64 {
    crate::with_attached_entry_nopanic!(py, py, {
        crate::state::cache::retain_cached_result(py, tuplegetter::class(py))
    })
}

include!("../attached_exports_generated/builtins/collections.rs");
