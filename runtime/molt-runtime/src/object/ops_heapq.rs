//! List operations for the native heap accelerator. Lib/heapq.py owns the
//! iterable algorithms. Keep comparisons observable even when keys tie.

use super::list_storage::ListStorage;
use super::ops_compare::{CompareBoolOutcome, CompareOp, rich_compare_op_bool};
use crate::BuiltinExc;
use crate::TypeNameForm;
use crate::builtins::type_names::object_type_name;
use crate::intrinsics::public_objects_generated::PublicObjectId;
use crate::*;
use molt_obj_model::MoltObject;

#[derive(Clone, Copy)]
enum HeapOrder {
    Min,
    Max,
}

/// Max heaps reverse operands, never the result. Both directions use only <.
fn heapq_precedes(py: &PyToken<'_>, order: HeapOrder, a: u64, b: u64) -> Option<bool> {
    let (left, right) = match order {
        HeapOrder::Min => (a, b),
        HeapOrder::Max => (b, a),
    };
    match rich_compare_op_bool(py, obj_from_bits(left), obj_from_bits(right), CompareOp::Lt) {
        CompareBoolOutcome::True => Some(true),
        CompareBoolOutcome::False => Some(false),
        CompareBoolOutcome::Error | CompareBoolOutcome::NotComparable => None,
    }
}

struct Heap<'a, 'py> {
    py: &'a PyToken<'py>,
    list: ListStorage<'a, 'py>,
    order: HeapOrder,
}

impl<'a, 'py> Heap<'a, 'py> {
    fn admit(
        py: &'a PyToken<'py>,
        bits: u64,
        order: HeapOrder,
        operation: PublicObjectId,
    ) -> Option<Self> {
        let list = ListStorage::from_bits(py, bits).or_else(|| {
            let name = operation.identity().name.as_str();
            // Before 3.14 the max operations are private names.
            let private = matches!(order, HeapOrder::Max)
                && !super::ops_sys::runtime_target_at_least(py, 3, 14);
            let prefix = if private { "_" } else { "" };
            let number = if operation
                .call_signature(super::ops_sys::runtime_target_at_least(py, 3, 14))?
                .arity
                == 1
            {
                ""
            } else {
                " 1"
            };
            raise_exception(
                py,
                BuiltinExc::TypeError,
                &format!(
                    "{prefix}{name}() argument{number} must be list, not {}",
                    object_type_name(py, TypeNameForm::BadArgument, bits)
                ),
            )
        })?;
        Some(Self { py, list, order })
    }

    /// Drop both pins before rechecking the length. A comparison or a
    /// finalizer can resize the list or replace either physical slot.
    fn precedes_at(&self, left: usize, right: usize, size: usize) -> Option<bool> {
        let a = self.list.item(left)?;
        let b = self.list.item(right)?;
        let result = heapq_precedes(self.py, self.order, a.bits(), b.bits());
        // Siftdown releases the parent first. Siftup releases siblings
        // in comparison order, which reverses for a max heap. The order
        // matters when __lt__ removes both entries and they own finalizers.
        if left < right && matches!(self.order, HeapOrder::Min) {
            drop(a);
            drop(b);
        } else {
            drop(b);
            drop(a);
        }
        let precedes = result?;
        if self.list.len()? != size {
            return raise_exception(
                self.py,
                BuiltinExc::RuntimeError,
                "list changed size during iteration",
            );
        }
        Some(precedes)
    }

    fn siftdown(&self, start: usize, mut pos: usize, size: usize) -> Option<()> {
        while pos > start {
            let parent = (pos - 1) / 2;
            if !self.precedes_at(pos, parent, size)? {
                break;
            }
            self.list.swap_indices(pos, parent).then_some(())?;
            pos = parent;
        }
        Some(())
    }

    fn siftup(&self, start: usize, size: usize) -> Option<()> {
        let mut pos = start;
        while pos < size / 2 {
            let mut child = 2 * pos + 1;
            if child + 1 < size && !self.precedes_at(child, child + 1, size)? {
                child += 1;
            }
            self.list.swap_indices(pos, child).then_some(())?;
            pos = child;
        }
        self.siftdown(start, pos, size)
    }

    fn heapify(&self) -> Option<u64> {
        let size = self.list.len()?;
        if size > 1 {
            self.list.promote().then_some(())?;
            let parents = size / 2;
            // CPython Modules/_heapqmodule.c changes comparison order above
            // 2500 items. Visit each sibling pair before its parent.
            if size > 2500 {
                let leftmost = (1usize << (parents + 1).ilog2()) - 1;
                for node in (parents / 2..leftmost)
                    .rev()
                    .chain((leftmost..parents).rev())
                {
                    let mut pos = node;
                    loop {
                        self.siftup(pos, size)?;
                        if pos & 1 == 0 {
                            break;
                        }
                        pos >>= 1;
                    }
                }
            } else {
                for node in (0..parents).rev() {
                    self.siftup(node, size)?;
                }
            }
        }
        Some(MoltObject::none().bits())
    }

    fn push(&self, item: u64) -> Option<u64> {
        self.list.append(item).then_some(())?;
        let size = self.list.len()?;
        self.siftdown(0, size - 1, size)?;
        Some(MoltObject::none().bits())
    }

    fn pop(&self) -> Option<u64> {
        let Some(last) = self.list.len()?.checked_sub(1) else {
            return raise_exception(self.py, BuiltinExc::IndexError, "index out of range");
        };
        self.list.promote().then_some(())?;
        let item = self.list.pop(last as isize);
        if exception_pending(self.py) {
            return None;
        }
        if last == 0 {
            return Some(item);
        }
        let result = self.replace(item);
        dec_ref_bits(self.py, item);
        result
    }

    fn replace(&self, item: u64) -> Option<u64> {
        let size = self.list.len()?;
        if size == 0 {
            return raise_exception(self.py, BuiltinExc::IndexError, "index out of range");
        }
        self.list.promote().then_some(())?;
        let old = self.list.item(0)?;
        self.list.replace_at(0, item).then_some(())?;
        self.siftup(0, size)?;
        Some(old.into_bits())
    }

    fn pushpop(&self, item: u64) -> Option<u64> {
        if self.list.len()? != 0 {
            let top = self.list.item(0)?;
            let precedes = heapq_precedes(self.py, self.order, top.bits(), item);
            drop(top);
            if precedes? {
                return self.replace(item);
            }
        }
        inc_ref_bits(self.py, item);
        Some(item)
    }
}

pub(crate) fn molt_heapq_heapify_attached_body(_py: &crate::PyToken<'_>, list_bits: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        Heap::admit(_py, list_bits, HeapOrder::Min, PublicObjectId::HeapqHeapify)
            .and_then(|heap| heap.heapify())
            .unwrap_or_else(|| MoltObject::none().bits())
    })
}

pub(crate) fn molt_heapq_heappush_attached_body(
    _py: &crate::PyToken<'_>,
    list_bits: u64,
    item_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        Heap::admit(
            _py,
            list_bits,
            HeapOrder::Min,
            PublicObjectId::HeapqHeappush,
        )
        .and_then(|heap| heap.push(item_bits))
        .unwrap_or_else(|| MoltObject::none().bits())
    })
}

pub(crate) fn molt_heapq_heappop_attached_body(_py: &crate::PyToken<'_>, list_bits: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        Heap::admit(_py, list_bits, HeapOrder::Min, PublicObjectId::HeapqHeappop)
            .and_then(|heap| heap.pop())
            .unwrap_or_else(|| MoltObject::none().bits())
    })
}

pub(crate) fn molt_heapq_heapreplace_attached_body(
    _py: &crate::PyToken<'_>,
    list_bits: u64,
    item_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        Heap::admit(
            _py,
            list_bits,
            HeapOrder::Min,
            PublicObjectId::HeapqHeapreplace,
        )
        .and_then(|heap| heap.replace(item_bits))
        .unwrap_or_else(|| MoltObject::none().bits())
    })
}

pub(crate) fn molt_heapq_heappushpop_attached_body(
    _py: &crate::PyToken<'_>,
    list_bits: u64,
    item_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        Heap::admit(
            _py,
            list_bits,
            HeapOrder::Min,
            PublicObjectId::HeapqHeappushpop,
        )
        .and_then(|heap| heap.pushpop(item_bits))
        .unwrap_or_else(|| MoltObject::none().bits())
    })
}

pub(crate) fn molt_heapq_heapify_max_attached_body(
    _py: &crate::PyToken<'_>,
    list_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        Heap::admit(
            _py,
            list_bits,
            HeapOrder::Max,
            PublicObjectId::HeapqHeapifyMax,
        )
        .and_then(|heap| heap.heapify())
        .unwrap_or_else(|| MoltObject::none().bits())
    })
}

pub(crate) fn molt_heapq_heappush_max_attached_body(
    _py: &crate::PyToken<'_>,
    list_bits: u64,
    item_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        Heap::admit(
            _py,
            list_bits,
            HeapOrder::Max,
            PublicObjectId::HeapqHeappushMax,
        )
        .and_then(|heap| heap.push(item_bits))
        .unwrap_or_else(|| MoltObject::none().bits())
    })
}

pub(crate) fn molt_heapq_heappop_max_attached_body(
    _py: &crate::PyToken<'_>,
    list_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        Heap::admit(
            _py,
            list_bits,
            HeapOrder::Max,
            PublicObjectId::HeapqHeappopMax,
        )
        .and_then(|heap| heap.pop())
        .unwrap_or_else(|| MoltObject::none().bits())
    })
}

pub(crate) fn molt_heapq_heapreplace_max_attached_body(
    _py: &crate::PyToken<'_>,
    list_bits: u64,
    item_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        Heap::admit(
            _py,
            list_bits,
            HeapOrder::Max,
            PublicObjectId::HeapqHeapreplaceMax,
        )
        .and_then(|heap| heap.replace(item_bits))
        .unwrap_or_else(|| MoltObject::none().bits())
    })
}

pub(crate) fn molt_heapq_heappushpop_max_attached_body(
    _py: &crate::PyToken<'_>,
    list_bits: u64,
    item_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        Heap::admit(
            _py,
            list_bits,
            HeapOrder::Max,
            PublicObjectId::HeapqHeappushpopMax,
        )
        .and_then(|heap| heap.pushpop(item_bits))
        .unwrap_or_else(|| MoltObject::none().bits())
    })
}

include!("../attached_exports_generated/object/ops_heapq.rs");
