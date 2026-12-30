use crate::BuiltinExc;
use crate::PyToken;
use crate::object::layout::{
    CodeExecutionKind, code_callable_identity, code_cellvars_bits, code_frame_slot_id,
    code_freevars_bits, code_protocol_flags, code_publish_callable_identity,
    code_publish_lexical_metadata, code_publish_policy, code_published_execution_kind,
    code_set_frame_slot_id, code_set_signature_bits,
};
use crate::object::ops::{DictAllocationFailure, dict_set_in_place_with_allocation};
use crate::object::{ClassEdgeOwnership, MoltAuxWord, object_init_class_edge_unpublished};
use crate::runtime_flags::{self, RuntimeFlag};
use crate::*;
use molt_codegen_abi::{BoundMethodPayload, FunctionPayloadSlot};
use molt_codegen_abi::{CLASS_PAYLOAD_BYTES, CLASS_STRUCT_SEQUENCE_PAYLOAD_BYTES};
use molt_codegen_abi::{
    CODE_CALL_ABI_UNPUBLISHED, CODE_EXECUTION_KIND_UNPUBLISHED, CODE_FRAME_SLOT_UNPUBLISHED,
    CODE_PAYLOAD_BYTES, CodePayloadSlot, FUNCTION_PAYLOAD_BYTES, SEQUENCE_STORAGE_WORD_BYTES,
};
use molt_cpython_abi::abi_types::CUnicodeInterning;

pub(crate) fn molt_header_size_attached_body(_py: &crate::PyToken<'_>) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, { std::mem::size_of::<MoltHeader>() as u64 })
}

/// Allocate compiler-owned boxed fields, not arbitrary raw bytes. The same
/// generated shape owns field traversal, cycle detachment and terminal release.
pub(crate) fn molt_alloc_attached_body(_py: &crate::PyToken<'_>, size_bits: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let Some(total_size) = crate::object::boxed_object_total_size(_py, size_bits) else {
            return MoltObject::none().bits();
        };
        let obj_ptr = crate::object::alloc_object_zeroed_unpublished_with_aux(
            _py,
            total_size,
            TYPE_ID_OBJECT,
            ObjectAuxPreselection::Default,
        );
        if obj_ptr.is_null() {
            return MoltObject::none().bits();
        }
        unsafe {
            let header = crate::object::header_from_obj_ptr(obj_ptr);
            (*header).fetch_or_flags(crate::object::HEADER_FLAG_RAW_ALLOC);
        }
        MoltObject::from_ptr(obj_ptr).bits()
    })
}

pub(crate) fn molt_alloc_class_attached_body(
    _py: &crate::PyToken<'_>,
    size_bits: u64,
    class_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        // The ABI carries a raw byte extent, never a boxed Python integer.
        let Some(size) = usize_from_bits(size_bits) else {
            return MoltObject::none().bits();
        };
        alloc_class_instance(_py, size, class_bits)
    })
}

/// The allocator behind compiled inline allocation (call_anatomy.md 4.5,
/// "Implementation (object lifecycle)"): `bytes` of storage aligned for a
/// header. A planned instance's size is fixed when it is compiled, so a
/// refused charge or a failed allocation ends the process
/// (`fatal_allocation_failure`). A C program pays the same allocator call.
pub(crate) fn molt_heap_alloc_attached_body(_py: &crate::PyToken<'_>, bytes: u64) -> u64 {
    let Ok(bytes) = usize::try_from(bytes) else {
        return 0;
    };
    if crate::resource::charge_allocation(bytes).is_err() {
        super::fatal_allocation_failure(super::AllocationKind::Instance, bytes);
    }
    let Ok(layout) =
        std::alloc::Layout::from_size_align(bytes, molt_codegen_abi::HEADER_ALLOC_ALIGN_BYTES)
    else {
        crate::resource::release_allocation(bytes);
        return 0;
    };
    // SAFETY: a planned allocation is never zero-sized.
    let base = unsafe { std::alloc::alloc(layout) };
    if base.is_null() {
        crate::resource::release_allocation(bytes);
        super::fatal_allocation_failure(super::AllocationKind::Instance, bytes);
    }
    base as u64
}

/// Free a planned plain instance after an inline terminal release proved
/// nothing can observe its death (`molt_codegen_abi::object_lifecycle`). The
/// header still names the allocation's size class and GC head; the collector
/// state is already retired. A C program pays the same `free`.
pub(crate) fn molt_heap_free_attached_body(_py: &crate::PyToken<'_>, object: u64) {
    let data = object as *mut u8;
    unsafe {
        let header = super::header_from_obj_ptr(data);
        let flags = (*header).load_metadata_flags();
        let prefix = super::object_storage_prefix_bytes(
            super::HeaderAuxKind::ClassInline,
            flags & super::HEADER_FLAG_GC_HEAD != 0,
        );
        let bytes = super::SIZE_CLASS_TABLE[usize::from((*header).size_class)] + prefix;
        #[cfg(debug_assertions)]
        molt_obj_model::release_ptr(data);
        crate::resource::release_allocation(bytes);
        std::alloc::dealloc(
            header.cast::<u8>().sub(prefix),
            std::alloc::Layout::from_size_align_unchecked(
                bytes,
                molt_codegen_abi::HEADER_ALLOC_ALIGN_BYTES,
            ),
        );
    }
}

pub(crate) fn molt_object_publish_initialized_attached_body(
    _py: &crate::PyToken<'_>,
    obj_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let Some(ptr) = obj_from_bits(obj_bits).as_ptr() else {
            return obj_bits;
        };
        unsafe {
            if (*header_from_obj_ptr(ptr)).gc_is_published() {
                return raise_exception::<u64>(
                    _py,
                    BuiltinExc::SystemError,
                    "object construction published more than once",
                );
            }
            crate::object::gc::gc_publish_initialized(_py, ptr);
        }
        obj_bits
    })
}

/// The plan path of instance allocation (call_anatomy.md 4.5, "Implementation
/// (object lifecycle)", step 4): a sealed plain class allocates its size
/// class, stores the header, fills its fields with the missing word and owns
/// its class edge, with no re-validation. The plan exists only for a sealed
/// class, and every mutation that could change it rewrites it first. Every
/// word is written once, so the allocation needs no zeroing pass. The object
/// is unpublished; the caller publishes it.
pub(crate) unsafe fn alloc_planned_instance(
    py: &PyToken<'_>,
    class: *mut u8,
    plan: super::lifecycle_plan::ClassLifecyclePlan,
) -> u64 {
    debug_assert!(plan.allocates_inline());
    let gc_head = !plan.instances_untracked();
    let prefix = super::object_storage_prefix_bytes(super::HeaderAuxKind::ClassInline, gc_head);
    let size_class = plan.size_class();
    let object_size = super::SIZE_CLASS_TABLE[size_class as usize];
    let alloc_size = object_size + prefix;
    if crate::resource::charge_allocation(alloc_size).is_err() {
        record_memory_error_without_allocation(py);
        return MoltObject::none().bits();
    }
    unsafe {
        let layout = std::alloc::Layout::from_size_align_unchecked(
            alloc_size,
            molt_codegen_abi::HEADER_ALLOC_ALIGN_BYTES,
        );
        let base = std::alloc::alloc(layout);
        if base.is_null() {
            crate::resource::release_allocation(alloc_size);
            record_memory_error_without_allocation(py);
            return MoltObject::none().bits();
        }
        if gc_head {
            // The head reads "untracked" until admission below.
            base.add(molt_codegen_abi::INLINE_AUX_WORD_BYTES)
                .cast::<u64>()
                .write(0);
        }
        let header = base.add(prefix).cast::<MoltHeader>();
        (*header).type_id = TYPE_ID_OBJECT;
        MoltHeader::initialize_refcount_before_publication(header);
        MoltHeader::initialize_flags_gc_unpublished(
            header,
            if gc_head {
                super::HEADER_FLAG_GC_HEAD
            } else {
                0
            },
        );
        (*header).size_class = size_class;
        // The class lane owns one class reference from here on.
        let class_bits = MoltObject::from_ptr(class).bits();
        inc_ref_bits(py, class_bits);
        base.cast::<MoltAuxWord>()
            .write(MoltAuxWord::new(super::class_word(
                class_bits,
                ClassEdgeOwnership::Owned,
            )));
        (*header).aux_kind = super::HeaderAuxKind::ClassInline;
        // The header image compiled allocation writes inline is this one
        // (`molt_codegen_abi::object_lifecycle::planned_header_words`).
        #[cfg(debug_assertions)]
        {
            let flags = super::HEADER_FLAG_GC_UNPUBLISHED
                | if gc_head {
                    super::HEADER_FLAG_GC_HEAD
                } else {
                    0
                };
            let image = molt_codegen_abi::object_lifecycle::planned_header_words(size_class, flags);
            assert_eq!(header.cast::<u64>().read(), image[0]);
            assert_eq!(header.cast::<u64>().add(1).read(), image[1]);
        }
        // Fields hold the immortal missing word (no retain, no HAS_PTRS);
        // the size-class tail, whose last word is the dictionary, is empty.
        let data = super::payload_from_header(header);
        let words = (object_size - std::mem::size_of::<MoltHeader>()) / SEQUENCE_STORAGE_WORD_BYTES;
        let fields = plan.field_words();
        let missing = if fields == 0 { 0 } else { missing_bits(py) };
        for index in 0..words {
            data.cast::<u64>()
                .add(index)
                .write(if index < fields { missing } else { 0 });
        }
        if crate::profile_enabled(py) {
            super::record_allocation_profile(py, header, TYPE_ID_OBJECT, alloc_size);
        }
        if gc_head {
            super::gc::gc_track_if_cyclic(py, data, TYPE_ID_OBJECT);
        }
        MoltObject::from_ptr(data).bits()
    }
}

/// Allocate with a native byte extent; only the external ABI decodes raw u64 sizes.
pub(crate) fn alloc_class_instance(_py: &PyToken<'_>, size: usize, class_bits: u64) -> u64 {
    let mut type_id = TYPE_ID_OBJECT;
    if class_bits != 0 {
        let Some(class_ptr) = obj_from_bits(class_bits).as_ptr() else {
            return MoltObject::none().bits();
        };
        unsafe {
            if object_type_id(class_ptr) != TYPE_ID_TYPE {
                return MoltObject::none().bits();
            }
            let plan = super::lifecycle_plan::plan(class_ptr);
            if plan.allocates_inline() && size == plan.payload_bytes() {
                return alloc_planned_instance(_py, class_ptr, plan);
            }
            if crate::object::class_finish_definition(_py, class_ptr).is_err() {
                return MoltObject::none().bits();
            }
            type_id = crate::object::class_instance_type_id(class_ptr);
        }
    }
    if !super::heap_kind_has_class_shape(type_id) {
        return raise_exception::<_>(
            _py,
            BuiltinExc::TypeError,
            "native payload requires its declaring constructor",
        );
    }
    if let Some(class) = obj_from_bits(class_bits).as_ptr()
        && unsafe { super::layout::class_cached_layout_size(class) }
            .is_some_and(|required| size < required)
    {
        return raise_exception::<u64>(
            _py,
            BuiltinExc::SystemError,
            "instance allocation is smaller than sealed class layout",
        );
    }
    let Some(total_size) = crate::object::checked_object_total_size(size) else {
        record_memory_error_without_allocation(_py);
        return MoltObject::none().bits();
    };
    let aux = if class_bits == 0 {
        ObjectAuxPreselection::Default
    } else {
        ObjectAuxPreselection::ClassInline
    };
    // CPython never tracks an exact `object()`: it takes no GC head.
    let untracked = obj_from_bits(class_bits)
        .as_ptr()
        .is_some_and(|class| unsafe { super::lifecycle_plan::plan(class) }.instances_untracked());
    let gc_head = super::kind_reserves_gc_head(type_id) && !untracked;
    let obj_ptr =
        super::alloc_object_zeroed_with_aux_policy(_py, total_size, type_id, aux, true, gc_head);
    if obj_ptr.is_null() {
        return MoltObject::none().bits();
    }
    unsafe {
        if !super::layout::class_initialize_native_prefix_unpublished(_py, obj_ptr) {
            dec_ref_bits(_py, MoltObject::from_ptr(obj_ptr).bits());
            if exception_pending(_py) {
                return MoltObject::none().bits();
            }
            return raise_exception::<u64>(
                _py,
                BuiltinExc::SystemError,
                "instance allocation cannot initialize its native prefix",
            );
        }
        if let Some(class) = obj_from_bits(class_bits).as_ptr()
            && super::field_storage::initialize_fields(_py, obj_ptr, class, size).is_err()
        {
            dec_ref_bits(_py, MoltObject::from_ptr(obj_ptr).bits());
            return MoltObject::none().bits();
        }
        // Prepare eager dictionary backing under local ownership. Until the
        // class edge exists, ordinary dictionary access and lifecycle traversal
        // deliberately reject this classless allocation's trailing word.
        let dictionary = if type_id == TYPE_ID_MODULE {
            // Module namespaces record builtin binding guard bits (HF-79).
            let dictionary = crate::builtins::binding_guards::alloc_namespace_dict(_py);
            if dictionary.is_null() {
                dec_ref_bits(_py, MoltObject::from_ptr(obj_ptr).bits());
                return MoltObject::none().bits();
            }
            MoltObject::from_ptr(dictionary).bits()
        } else {
            0
        };
        // Commit the class and prepared dictionary without allocation or Python
        // callbacks between the stores. Rollback before this point must never
        // invoke a user finalizer against incomplete native backing.
        if class_bits != 0
            && !object_init_class_edge_unpublished(
                _py,
                obj_ptr,
                class_bits,
                ClassEdgeOwnership::Owned,
            )
        {
            if dictionary != 0 {
                dec_ref_bits(_py, dictionary);
            }
            dec_ref_bits(_py, MoltObject::from_ptr(obj_ptr).bits());
            return raise_exception::<u64>(
                _py,
                BuiltinExc::SystemError,
                "instance allocation cannot initialize its class edge",
            );
        }
        if dictionary != 0 {
            super::instance_set_dict_bits(_py, obj_ptr, dictionary);
        }
    }
    MoltObject::from_ptr(obj_ptr).bits()
}

/// Allocate the shared dict/set/frozenset storage transaction, still unpublished.
/// Each admitted buffer immediately belongs to the zeroed object, so the normal
/// lifecycle is the single rollback authority even after partial allocation.
fn alloc_hash_aggregate_unpublished(_py: &PyToken<'_>, capacity: usize, type_id: u32) -> *mut u8 {
    alloc_hash_aggregate_for_class_unpublished(_py, TableSize::Hint(capacity), type_id, None)
}

/// How a fresh hash aggregate sizes its index table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TableSize {
    /// A capacity hint, bounded as CPython's `_PyDict_NewPresized` bounds it:
    /// up to five entries start with no table.
    Hint(usize),
    /// The literal's actual pair count, subject to the same presize cap.
    /// A nonempty literal starts with the table its first insert needs.
    Entries(usize),
}

fn alloc_hash_aggregate_for_class_unpublished(
    _py: &PyToken<'_>,
    size: TableSize,
    type_id: u32,
    class: Option<u64>,
) -> *mut u8 {
    debug_assert!(matches!(
        type_id,
        TYPE_ID_DICT | TYPE_ID_FROZENDICT | TYPE_ID_SET | TYPE_ID_FROZENSET
    ));
    let capacity = match size {
        TableSize::Hint(capacity) | TableSize::Entries(capacity) => capacity,
    };
    let table_capacity = if type_id == TYPE_ID_DICT {
        match size {
            TableSize::Hint(hint) => crate::object::ops::dict_presize_capacity(hint),
            TableSize::Entries(entries) => crate::object::ops::dict_literal_capacity(entries),
        }
    } else if capacity == 0 {
        Some(0)
    } else {
        crate::object::ops::checked_set_table_capacity(capacity)
    };
    let Some(table_capacity) = table_capacity else {
        record_memory_error_without_allocation(_py);
        return std::ptr::null_mut();
    };
    if type_id == TYPE_ID_DICT {
        debug_assert!(
            class.is_none(),
            "dict subclasses keep an exact backing dict"
        );
        return alloc_dict_unpublished(_py, table_capacity, DictAllocation::Plain);
    }
    let total = std::mem::size_of::<MoltHeader>() + std::mem::size_of::<SetStorage>();
    let ptr = if let Some(class) = class {
        let kind = match type_id {
            TYPE_ID_SET => super::native_instance::NativePayload::Set,
            TYPE_ID_FROZENSET => super::native_instance::NativePayload::Frozenset,
            _ => unreachable!("only sets reach the class allocation"),
        };
        unsafe { super::native_instance::alloc_unpublished(_py, class, kind, 0) }
    } else {
        crate::object::alloc_object_zeroed_unpublished_with_aux(
            _py,
            total,
            type_id,
            if matches!(type_id, TYPE_ID_FROZENSET | TYPE_ID_FROZENDICT) {
                ObjectAuxPreselection::StateInline
            } else {
                ObjectAuxPreselection::Default
            },
        )
    };
    if ptr.is_null() {
        return ptr;
    }
    unsafe {
        set_storage_ptr(ptr).write(SetStorage {
            entries: std::ptr::null_mut(),
            table: std::ptr::null_mut(),
            live: 0,
            fill: 0,
        });
        let initialized = (|| {
            (*set_storage_ptr(ptr)).entries =
                crate::object::backing::tracked_vec_box_with_capacity::<SetEntry>(capacity)?;
            (*set_storage_ptr(ptr)).table =
                crate::object::backing::tracked_vec_box_zeroed::<usize>(table_capacity)?;
            Some(())
        })();
        if initialized.is_none() {
            record_memory_error_without_allocation(_py);
            dec_ref_bits(_py, MoltObject::from_ptr(ptr).bits());
            return std::ptr::null_mut();
        }
    }
    ptr
}

/// An exact dictionary with a table of `table_capacity` slots, still
/// unpublished: its keys block first (the shared empty block for no table),
/// then the object, which owns the block from its first write.
enum DictAllocation {
    Plain,
    Namespace(i64),
    Frozen(u64),
}

fn alloc_dict_unpublished(
    _py: &PyToken<'_>,
    table_capacity: usize,
    allocation: DictAllocation,
) -> *mut u8 {
    let keys = if table_capacity == 0 {
        crate::object::dict_keys::empty()
    } else {
        match crate::object::dict_keys::allocate(table_capacity) {
            Some(keys) => keys,
            None => {
                record_memory_error_without_allocation(_py);
                return std::ptr::null_mut();
            }
        }
    };
    let ptr = if let DictAllocation::Frozen(class) = allocation {
        unsafe {
            super::native_instance::alloc_unpublished(
                _py,
                class,
                super::native_instance::NativePayload::Frozendict,
                0,
            )
        }
    } else {
        let aux = if matches!(allocation, DictAllocation::Namespace(_)) {
            ObjectAuxPreselection::StateInline
        } else {
            ObjectAuxPreselection::Default
        };
        crate::object::alloc_object_zeroed_unpublished_with_aux(
            _py,
            std::mem::size_of::<MoltHeader>() + std::mem::size_of::<DictStorage>(),
            TYPE_ID_DICT,
            aux,
        )
    };
    unsafe {
        if ptr.is_null() {
            crate::object::dict_keys::free(keys);
            return ptr;
        }
        dict_storage_ptr(ptr).write(DictStorage {
            keys,
            live: 0,
            usable: crate::object::ops::dict_usable_capacity(table_capacity),
            slots: Default::default(),
            structure_epoch: crate::object::backing::Generation::new(),
            layout_epoch: crate::object::backing::Generation::new(),
            kind: DictKeyKind::Unicode,
            lock: crate::object::backing::MutationLock::new(),
        });
    }
    if let DictAllocation::Namespace(state) = allocation {
        crate::object::object_set_state(ptr, state);
    }
    ptr
}

/// Borrowed dictionary literal inputs. Both physical transports share key-kind
/// admission and insertion; neither acquires a temporary array of owners.
#[derive(Clone, Copy)]
pub(crate) enum DictItems<'a> {
    Interleaved(&'a [u64]),
    Split { keys: &'a [u64], values: &'a [u64] },
}

impl DictItems<'_> {
    fn len(self) -> usize {
        match self {
            Self::Interleaved(words) => words.len() / 2,
            Self::Split { keys, values } => {
                debug_assert_eq!(keys.len(), values.len());
                keys.len()
            }
        }
    }

    fn pair(self, index: usize) -> (u64, u64) {
        match self {
            Self::Interleaved(words) => (words[index * 2], words[index * 2 + 1]),
            Self::Split { keys, values } => (keys[index], values[index]),
        }
    }
}

/// Storage and initial edges remain unpublished until complete. Each write
/// applies the shared sticky GC tracking law; publication exposes the complete
/// payload without scanning it again or forgetting a replaced trackable edge.
pub(crate) fn alloc_dict_with_capacity_and_pairs(
    py: &PyToken<'_>,
    capacity_hint: usize,
    pairs: &[u64],
) -> *mut u8 {
    alloc_dict_from_items(py, capacity_hint, DictItems::Interleaved(pairs))
}

pub(crate) fn alloc_dict_from_items(
    py: &PyToken<'_>,
    capacity_hint: usize,
    items: DictItems<'_>,
) -> *mut u8 {
    // _PyDict_FromItems selects key layout from every already-evaluated key
    // before allocation/insertion. A later non-string must not shrink an empty
    // presized table or compact earlier literal entries.
    let unicode = dict_items_all_exact_str(py, &items);
    // A literal of string keys sizes its table for every entry; any other
    // key keeps CPython's presize law, whose small dicts start empty.
    let size = if unicode && capacity_hint <= items.len() {
        TableSize::Entries(items.len())
    } else {
        TableSize::Hint(capacity_hint.max(items.len()))
    };
    let ptr = alloc_hash_aggregate_for_class_unpublished(py, size, TYPE_ID_DICT, None);
    if ptr.is_null() {
        return ptr;
    }
    unsafe { fill_fresh_dict(py, ptr, unicode, items, DictAllocationFailure::Fallible) }
}

/// Whether every key of `items` is an exact str.
fn dict_items_all_exact_str(py: &PyToken<'_>, items: &DictItems<'_>) -> bool {
    (0..items.len()).all(|index| unsafe {
        crate::object::ops::exact_string_bytes(py, items.pair(index).0).is_some()
    })
}

/// A compiled dict literal `{k: v, ...}`: its pair count is a compile-time
/// count, so its allocations use the fixed-size policy and a failure ends the process
/// (`fatal_allocation_failure`); inserting a key can still raise (a user
/// `__hash__` or `__eq__`). The final table is the one CPython's
/// `_PyDict_FromItems` reaches (`dict_literal_capacity`).
pub(crate) fn alloc_dict_literal(py: &PyToken<'_>, items: DictItems<'_>) -> *mut u8 {
    let unicode = dict_items_all_exact_str(py, &items);
    let ptr = alloc_hash_aggregate_for_class_unpublished(
        py,
        TableSize::Entries(items.len()),
        TYPE_ID_DICT,
        None,
    );
    if ptr.is_null() {
        super::fatal_allocation_failure(super::AllocationKind::Dict, items.len());
    }
    unsafe {
        fill_fresh_dict(
            py,
            ptr,
            unicode,
            items,
            DictAllocationFailure::FixedLiteral(items.len()),
        )
    }
}

/// Fill a fresh, unpublished dict with `items`, then publish it; releases it
/// and returns null when an insert raises.
unsafe fn fill_fresh_dict(
    py: &PyToken<'_>,
    ptr: *mut u8,
    unicode: bool,
    items: DictItems<'_>,
    allocation: DictAllocationFailure,
) -> *mut u8 {
    unsafe {
        if dict_table_slots(ptr) != 0 && !unicode {
            (*dict_storage_ptr(ptr)).kind = DictKeyKind::General;
        }
        // A string-keyed literal fills its fresh table in one batch.
        if unicode && (*dict_storage_ptr(ptr)).usable >= items.len() {
            if !crate::object::ops::dict_fill_fresh_string_keys(py, ptr, items.len(), |index| {
                items.pair(index)
            }) {
                dec_ref_bits(py, MoltObject::from_ptr(ptr).bits());
                return std::ptr::null_mut();
            }
            crate::object::gc::gc_publish_initialized(py, ptr);
            return ptr;
        }
        for index in 0..items.len() {
            let (key, value) = items.pair(index);
            if !dict_set_in_place_with_allocation(py, ptr, key, value, allocation) {
                dec_ref_bits(py, MoltObject::from_ptr(ptr).bits());
                return std::ptr::null_mut();
            }
        }
        crate::object::gc::gc_publish_initialized(py, ptr);
    }
    ptr
}

/// Populate the real dictionary payload before publishing a frozen receiver.
pub(crate) fn alloc_frozendict(
    py: &PyToken<'_>,
    class: u64,
    source: Option<u64>,
    keywords: impl IntoIterator<Item = (u64, u64)>,
) -> *mut u8 {
    build_frozendict(py, class, |ptr| unsafe {
        let target = crate::DictUpdateTarget::Storage(MoltObject::from_ptr(ptr).bits());
        source
            .into_iter()
            .all(|source| crate::dict_update_apply(py, target, source))
            && keywords
                .into_iter()
                .all(|(key, value)| dict_set_in_place(py, ptr, key, value))
    })
}

pub(crate) fn build_frozendict(
    py: &PyToken<'_>,
    class: u64,
    initialize: impl FnOnce(*mut u8) -> bool,
) -> *mut u8 {
    let ptr = alloc_dict_unpublished(py, 0, DictAllocation::Frozen(class));
    let ptr = unsafe { super::native_instance::prepare_publication(py, ptr, class) };
    if ptr.is_null() {
        return ptr;
    }
    if !initialize(ptr) {
        dec_ref_bits(py, MoltObject::from_ptr(ptr).bits());
        return std::ptr::null_mut();
    }
    unsafe {
        (*super::header_from_obj_ptr(ptr)).fetch_or_flags(super::HEADER_FLAG_FROZEN_DICT_STORAGE);
        crate::object::gc::gc_publish_initialized(py, ptr);
    }
    ptr
}

/// Allocate private runtime storage without a public GC-observable interval.
/// The ordinary dictionary owner still supplies tracking, mutation and cleanup.
pub(crate) fn alloc_internal_dict(py: &PyToken<'_>) -> *mut u8 {
    let ptr = alloc_hash_aggregate_unpublished(py, 0, TYPE_ID_DICT);
    unsafe { publish_internal_owner(py, ptr) }
}

/// # Safety
/// `ptr` must be null or an initialized, GC-unpublished allocation.
unsafe fn publish_internal_owner(py: &PyToken<'_>, ptr: *mut u8) -> *mut u8 {
    if !ptr.is_null() {
        unsafe {
            (*super::header_from_obj_ptr(ptr)).fetch_or_flags(super::HEADER_FLAG_INTERNAL_OWNER);
            super::gc::gc_publish_initialized(py, ptr);
        }
    }
    ptr
}

pub(crate) fn alloc_dict_with_pairs(_py: &PyToken<'_>, pairs: &[u64]) -> *mut u8 {
    alloc_dict_with_capacity_and_pairs(_py, pairs.len() / 2, pairs)
}

/// An empty exact dict whose inline aux state word starts at `state`. Plain
/// dicts carry no state word; a namespace dict uses it for binding guards.
pub(crate) fn alloc_dict_with_state(_py: &PyToken<'_>, state: i64) -> *mut u8 {
    let ptr = alloc_dict_unpublished(_py, 0, DictAllocation::Namespace(state));
    if ptr.is_null() {
        return ptr;
    }
    unsafe { crate::object::gc::gc_publish_initialized(_py, ptr) };
    ptr
}

pub(crate) fn alloc_set_like_with_entries(
    _py: &PyToken<'_>,
    entries: &[u64],
    type_id: u32,
) -> *mut u8 {
    alloc_set_like_with_capacity_and_entries(_py, entries.len(), entries, type_id)
}

pub(crate) fn alloc_set_like_with_capacity_and_entries(
    _py: &PyToken<'_>,
    capacity_hint: usize,
    entries: &[u64],
    type_id: u32,
) -> *mut u8 {
    let ptr = alloc_hash_aggregate_unpublished(_py, capacity_hint.max(entries.len()), type_id);
    if ptr.is_null() {
        return ptr;
    }
    unsafe {
        for &entry in entries {
            if !set_add_in_place(_py, ptr, entry, HashContext::SetElement) {
                dec_ref_bits(_py, MoltObject::from_ptr(ptr).bits());
                return std::ptr::null_mut();
            }
        }
        crate::object::gc::gc_publish_initialized(_py, ptr);
    }
    ptr
}

pub(crate) fn alloc_set_with_entries(_py: &PyToken<'_>, entries: &[u64]) -> *mut u8 {
    alloc_set_like_with_entries(_py, entries, TYPE_ID_SET)
}

#[inline]
fn debug_list_builder_enabled() -> bool {
    runtime_flags::enabled(RuntimeFlag::MOLT_DEBUG_LIST_BUILDER)
}

/// Cached `MOLT_TRACE_CALLARGS` flag. `PtrDropGuard::drop` runs on every
/// CallArgs-builder drop — i.e. on every function/method/constructor call that
/// builds an argument tuple. Reading the env var there (`std::env::var`) took
/// the libc environ lock and heap-allocated per call; profiling a call-heavy
/// ETL loop showed `getenv` internals as a dominant frame. Cache it once.
#[inline]
fn trace_callargs_enabled() -> bool {
    runtime_flags::enabled(RuntimeFlag::MOLT_TRACE_CALLARGS)
}

pub(crate) fn molt_list_builder_new_attached_body(
    _py: &crate::PyToken<'_>,
    capacity_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        if exception_pending(_py) {
            return MoltObject::none().bits();
        }
        let debug = debug_list_builder_enabled();
        if debug {
            eprintln!(
                "molt debug list_builder_new capacity_bits=0x{:016x}",
                capacity_bits
            );
        }
        // Allocate wrapper object
        let total = std::mem::size_of::<MoltHeader>()
            + std::mem::size_of::<*mut crate::object::molt_vec::MoltVec<u64>>(); // Store pointer to Vec
        let ptr = alloc_object(_py, total, TYPE_ID_LIST_BUILDER);
        if ptr.is_null() {
            return MoltObject::none().bits();
        }
        unsafe {
            let capacity_obj = MoltObject::from_bits(capacity_bits);
            let capacity_hint = if capacity_obj.is_int() {
                let val = capacity_obj.as_int_unchecked();
                if val > 0 { val as usize } else { 0 }
            } else if capacity_obj.is_float() {
                let Some(capacity) = usize_from_bits(capacity_bits) else {
                    record_memory_error_without_allocation(_py);
                    dec_ref_bits(_py, MoltObject::from_ptr(ptr).bits());
                    return MoltObject::none().bits();
                };
                capacity
            } else {
                0
            };
            if debug {
                eprintln!(
                    "molt debug list_builder_new capacity_hint={}",
                    capacity_hint
                );
            }
            let Some(vec_ptr) =
                crate::object::backing::tracked_vec_box_with_capacity::<u64>(capacity_hint)
            else {
                record_memory_error_without_allocation(_py);
                dec_ref_bits(_py, MoltObject::from_ptr(ptr).bits());
                return MoltObject::none().bits();
            };
            *(ptr as *mut *mut crate::object::molt_vec::MoltVec<u64>) = vec_ptr;
        }
        bits_from_ptr(ptr)
    })
}

pub(crate) struct PtrDropGuard<'py> {
    py: &'py PyToken<'py>,
    ptr: *mut u8,
    active: bool,
    preserve_error: bool,
}

impl<'py> PtrDropGuard<'py> {
    pub(crate) fn new(py: &'py PyToken<'py>, ptr: *mut u8) -> Self {
        Self {
            py,
            ptr,
            active: !ptr.is_null(),
            preserve_error: false,
        }
    }

    /// Explicitly suppress release-time errors for projection rollback or
    /// cleanup. Ordinary semantic owners use `new` so native deallocators
    /// can observe the active exception.
    pub(crate) fn preserving(py: &'py PyToken<'py>, ptr: *mut u8) -> Self {
        let mut guard = Self::new(py, ptr);
        guard.preserve_error = true;
        guard
    }

    pub(crate) fn release(&mut self) {
        self.active = false;
    }
}

impl Drop for PtrDropGuard<'_> {
    fn drop(&mut self) {
        if self.active && !self.ptr.is_null() {
            let release = || unsafe {
                if trace_callargs_enabled() && object_type_id(self.ptr) == TYPE_ID_CALLARGS {
                    let args_ptr = crate::call::bind::callargs_ptr(self.ptr);
                    eprintln!(
                        "[molt callargs] guard_drop builder_ptr=0x{:x} args_ptr=0x{:x}",
                        self.ptr as usize, args_ptr as usize,
                    );
                }
                molt_dec_ref_attached_body(self.py, self.ptr);
            };
            if self.preserve_error {
                molt_cpython_abi::api::errors::with_preserved_error(release);
            } else {
                release();
            }
        }
    }
}

/// # Safety
/// Caller must ensure `builder_bits` points to a live list builder. `val` is
/// borrowed. Return 0 after retaining it into owned storage, or 1 on failure
/// without retaining it. A pending exception must abort the builder, not publish
/// its partial contents.
pub(crate) unsafe fn molt_list_builder_append_attached_body(
    _py: &crate::PyToken<'_>,
    builder_bits: u64,
    val: u64,
) -> i32 {
    unsafe {
        crate::with_attached_entry_nopanic!(_py, _py, {
            if exception_pending(_py) {
                return 1;
            }
            let builder_ptr = ptr_from_bits(builder_bits);
            if builder_ptr.is_null() {
                raise_exception::<()>(_py, BuiltinExc::RuntimeError, "invalid list builder");
                return 1;
            }
            let vec_ptr = *(builder_ptr as *mut *mut crate::object::molt_vec::MoltVec<u64>);
            if vec_ptr.is_null() {
                raise_exception::<()>(_py, BuiltinExc::RuntimeError, "consumed list builder");
                return 1;
            }
            let required = (&*vec_ptr).len().saturating_add(1);
            if !crate::object::backing::tracked_vec_reserve_for_len(vec_ptr, required) {
                crate::record_memory_error_without_allocation(_py);
                return 1;
            }
            inc_ref_bits(_py, val);
            (&mut *vec_ptr).push(val);
            0
        })
    }
}

/// # Safety
/// Caller must transfer one live list-builder owner. Success transfers all
/// retained elements into the list; failure releases them and returns None.
pub(crate) unsafe fn molt_list_builder_finish_attached_body(
    _py: &crate::PyToken<'_>,
    builder_bits: u64,
) -> u64 {
    unsafe {
        crate::with_attached_entry_nopanic!(_py, _py, {
            finish_sequence_builder(_py, builder_bits, |py, values, capacity| {
                alloc_list_with_capacity_owned(py, values, capacity.max(MAX_SMALL_LIST))
            })
        })
    }
}

/// The list finish export consumes the builder and its owned element references.
/// A preexisting failure drops the partial builder without allocating a result.
/// After detaching storage, allocator failure releases each element exactly once.
unsafe fn finish_sequence_builder(
    py: &PyToken<'_>,
    builder_bits: u64,
    allocate: impl FnOnce(&PyToken<'_>, &[u64], usize) -> *mut u8,
) -> u64 {
    unsafe {
        let builder_ptr = ptr_from_bits(builder_bits);
        if builder_ptr.is_null() {
            if !exception_pending(py) {
                raise_exception::<()>(py, BuiltinExc::RuntimeError, "invalid list builder");
            }
            return MoltObject::none().bits();
        }
        let _guard = PtrDropGuard::new(py, builder_ptr);
        if exception_pending(py) {
            return MoltObject::none().bits();
        }
        let vec_ptr = *(builder_ptr as *mut *mut crate::object::molt_vec::MoltVec<u64>);
        if vec_ptr.is_null() {
            return raise_exception::<_>(py, BuiltinExc::RuntimeError, "consumed list builder");
        }
        *(builder_ptr as *mut *mut crate::object::molt_vec::MoltVec<u64>) = std::ptr::null_mut();
        let vec = crate::object::backing::tracked_vec_box_from_raw(vec_ptr);
        let result = allocate(py, vec.as_slice(), vec.capacity());
        if result.is_null() {
            for &elem in vec.iter() {
                dec_ref_bits(py, elem);
            }
            MoltObject::none().bits()
        } else {
            MoltObject::from_ptr(result).bits()
        }
    }
}

/// Decode a compiler-owned borrowed word range. All fixed aggregate consumers
/// preserve an existing exception and use the same target-width/range checks.
///
/// # Safety
/// A nonempty range must name initialized words that remain live for the borrow.
pub(crate) unsafe fn borrowed_constructor_values<'a>(
    py: &PyToken<'_>,
    address: u64,
    len: u64,
) -> Option<&'a [u64]> {
    if exception_pending(py) {
        return None;
    }
    let Some(ptr) = crate::provenance::abi::const_ptr::<u64>(address) else {
        return raise_exception(
            py,
            BuiltinExc::MemoryError,
            "constructor values address exceeds the active address space",
        );
    };
    let Some(values) = (unsafe { crate::provenance::abi::slice(ptr, len) }) else {
        return raise_exception(
            py,
            BuiltinExc::RuntimeError,
            "constructor values range is invalid for the active target",
        );
    };
    Some(values)
}

#[derive(Clone, Copy)]
enum FixedSequenceKind {
    List,
    Tuple,
}

unsafe fn sequence_from_values(
    py: &PyToken<'_>,
    address: u64,
    len: u64,
    kind: FixedSequenceKind,
) -> u64 {
    let Some(values) = (unsafe { borrowed_constructor_values(py, address, len) }) else {
        return MoltObject::none().bits();
    };
    let (ptr, allocation) = match kind {
        // The frontend also starts comprehensions and starred displays with
        // an empty list, then appends or extends it as inputs arrive.
        FixedSequenceKind::List if values.is_empty() => {
            (alloc_list(py, values), super::AllocationKind::List)
        }
        FixedSequenceKind::List => (
            alloc_list_with_capacity(py, values, values.len()),
            super::AllocationKind::List,
        ),
        FixedSequenceKind::Tuple => (alloc_tuple(py, values), super::AllocationKind::Tuple),
    };
    // A literal's item count is a compile-time count: a fixed allocation.
    if ptr.is_null() {
        super::fatal_allocation_failure(allocation, values.len());
    }
    MoltObject::from_ptr(ptr).bits()
}

/// Construct a tuple by copying and retaining a borrowed word range.
/// # Safety
/// The address must encode `len` initialized, live NaN-boxed words, or null for zero length.
pub(crate) unsafe fn molt_tuple_from_values_attached_body(
    _py: &crate::PyToken<'_>,
    address: u64,
    len: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        unsafe { sequence_from_values(py, address, len, FixedSequenceKind::Tuple) }
    })
}

/// Construct a compiled dict literal from two borrowed word ranges of `len`
/// keys and values (`alloc_dict_literal`).
/// # Safety
/// Each address must encode `len` initialized, live NaN-boxed words, or be
/// null for zero length.
pub(crate) unsafe fn molt_dict_literal_attached_body(
    _py: &crate::PyToken<'_>,
    keys: *const u64,
    values: *const u64,
    len: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        let len = usize::try_from(len).expect("a literal's pair count fits in usize");
        let (keys, values): (&[u64], &[u64]) = if len == 0 {
            (&[], &[])
        } else {
            unsafe {
                (
                    std::slice::from_raw_parts(keys, len),
                    std::slice::from_raw_parts(values, len),
                )
            }
        };
        let ptr = alloc_dict_literal(py, DictItems::Split { keys, values });
        if ptr.is_null() {
            return MoltObject::none().bits();
        }
        MoltObject::from_ptr(ptr).bits()
    })
}

/// Construct a fresh mutable list by copying and retaining a borrowed word range.
/// # Safety
/// The address must encode `len` initialized, live NaN-boxed words, or null for zero length.
pub(crate) unsafe fn molt_list_from_values_attached_body(
    _py: &crate::PyToken<'_>,
    address: u64,
    len: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        unsafe { sequence_from_values(py, address, len, FixedSequenceKind::List) }
    })
}

// --- Allocation helpers ---

/// The bytes of a generic list object whose storage owner is boxed: the
/// header, the storage pointer and two payload words.
const LIST_OBJECT_BYTES: usize =
    std::mem::size_of::<MoltHeader>() + molt_codegen_abi::LIST_OBJECT_PAYLOAD_BYTES;

const SPECIALIZED_LIST_OBJECT_BYTES: usize =
    std::mem::size_of::<MoltHeader>() + molt_codegen_abi::SPECIALIZED_LIST_OBJECT_PAYLOAD_BYTES;

/// A generic list of `elems` with room for `capacity`, its storage owner
/// inline. `retain` retains each element (a borrowed range); otherwise the
/// list adopts the caller's references.
/// An exact list needs no class lane. Subtypes allocate their own class and
/// instance storage through the native subtype constructor.
fn alloc_list_inline(py: &PyToken<'_>, elems: &[u64], capacity: usize, retain: bool) -> *mut u8 {
    let total = LIST_OBJECT_BYTES + crate::object::backing::TRACKED_VEC_INLINE_BYTES;
    let ptr = alloc_object(py, total, TYPE_ID_LIST);
    if ptr.is_null() {
        return ptr;
    }
    unsafe {
        let Some(vec_ptr) = crate::object::backing::tracked_vec_init_inline_from_slice(
            ptr.add(molt_codegen_abi::LIST_INLINE_OWNER_OFFSET),
            elems,
            capacity,
        ) else {
            // No owner was written: the storage pointer stays null, which
            // the list's release skips.
            record_memory_error_without_allocation(py);
            dec_ref_bits(py, MoltObject::from_ptr(ptr).bits());
            return std::ptr::null_mut();
        };
        if retain {
            for &elem in elems {
                inc_ref_bits(py, elem);
            }
        }
        crate::object::backing::tracked_vec_set_heap_edge_count(
            vec_ptr,
            crate::object::refcount_opt::slice_heap_ref_count(elems),
        );
        *super::layout::list_storage_slot(ptr) = vec_ptr;
        if crate::object::refcount_opt::slice_contains_heap_refs(elems) {
            (*header_from_obj_ptr(ptr)).mark_contains_refs();
        }
    }
    ptr
}

pub(crate) fn alloc_list_with_capacity(
    _py: &PyToken<'_>,
    elems: &[u64],
    capacity: usize,
) -> *mut u8 {
    alloc_list_inline(_py, elems, capacity, true)
}

/// Adopt retained, resource-accounted snapshot backing without copying its
/// elements or repeating INCREF/DECREF traffic. Failure leaves the snapshot's
/// ordinary owner responsible for releasing every element and backing charge.
pub(crate) fn alloc_list_from_snapshot(
    py: &PyToken<'_>,
    snapshot: super::seq_access::PinnedSequenceSnapshot<'_, '_>,
) -> *mut u8 {
    let total = LIST_OBJECT_BYTES;
    let object = alloc_object(py, total, TYPE_ID_LIST);
    if object.is_null() {
        return object;
    }
    let heap_edges = super::refcount_opt::slice_heap_ref_count(&snapshot);
    let storage = snapshot.into_owned_values().into_raw();
    unsafe {
        super::backing::tracked_vec_set_heap_edge_count(storage, heap_edges);
        *super::layout::list_storage_slot(object) = storage;
        if heap_edges != 0 {
            (*header_from_obj_ptr(object)).fetch_or_flags(super::HEADER_FLAG_CONTAINS_REFS);
        }
    }
    object
}

/// Allocate a list whose logical length is established in the same allocation
/// as its backing store. The CPython ABI uses this for `PyList_New(size)`:
/// callers must observe `size` immediately, while the bridge separately tracks
/// that the physical slots are not yet safe to read until populated.
pub(crate) fn alloc_list_filled(_py: &PyToken<'_>, len: usize, value: MoltObject) -> *mut u8 {
    let total = LIST_OBJECT_BYTES;
    let ptr = alloc_object(_py, total, TYPE_ID_LIST);
    if ptr.is_null() {
        return ptr;
    }
    unsafe {
        let Some(vec_ptr) = crate::object::backing::tracked_vec_box_with_capacity::<u64>(len)
        else {
            record_memory_error_without_allocation(_py);
            dec_ref_bits(_py, MoltObject::from_ptr(ptr).bits());
            return std::ptr::null_mut();
        };
        (*vec_ptr).resize(len, value.bits());
        if let Some(fill_ptr) = value.as_ptr() {
            if len <= 1 || super::rc_transition_trace_enabled() {
                // Preserve individual transitions when tracing slot ownership.
                for _ in 0..len {
                    super::inc_ref_ptr(_py, fill_ptr);
                }
            } else {
                super::inc_ref_n_ptr(_py, fill_ptr, len);
            }
        }
        crate::object::backing::tracked_vec_set_heap_edge_count(
            vec_ptr,
            usize::from(value.is_ptr()).saturating_mul(len),
        );
        *super::layout::list_storage_slot(ptr) = vec_ptr;
        if len != 0 && value.is_ptr() {
            (*header_from_obj_ptr(ptr)).mark_contains_refs();
        }
    }
    ptr
}

pub(crate) fn alloc_list_with_capacity_owned(
    _py: &PyToken<'_>,
    elems: &[u64],
    capacity: usize,
) -> *mut u8 {
    alloc_list_inline(_py, elems, capacity, false)
}

#[inline]
unsafe fn drop_list_int_storage(storage_ptr: *mut crate::object::layout::ListIntStorage) {
    unsafe {
        drop(crate::object::backing::tracked_vec_box_from_raw(
            storage_ptr,
        ));
    }
}

#[inline]
unsafe fn drop_list_bool_storage(storage_ptr: *mut crate::object::layout::ListBoolStorage) {
    unsafe {
        drop(crate::object::backing::tracked_vec_box_from_raw(
            storage_ptr,
        ));
    }
}

unsafe fn alloc_list_int_with_storage(
    _py: &PyToken<'_>,
    storage_ptr: *mut crate::object::layout::ListIntStorage,
) -> Result<*mut u8, u64> {
    let out_ptr = alloc_object(_py, SPECIALIZED_LIST_OBJECT_BYTES, TYPE_ID_LIST_INT);
    if out_ptr.is_null() {
        unsafe {
            drop_list_int_storage(storage_ptr);
        }
        return Err(MoltObject::none().bits());
    }
    unsafe {
        *super::layout::list_storage_slot(out_ptr) = storage_ptr;
    }
    Ok(out_ptr)
}

unsafe fn alloc_list_bool_with_storage(
    _py: &PyToken<'_>,
    storage_ptr: *mut crate::object::layout::ListBoolStorage,
) -> Result<*mut u8, u64> {
    let out_ptr = alloc_object(_py, SPECIALIZED_LIST_OBJECT_BYTES, TYPE_ID_LIST_BOOL);
    if out_ptr.is_null() {
        unsafe {
            drop_list_bool_storage(storage_ptr);
        }
        return Err(MoltObject::none().bits());
    }
    unsafe {
        *super::layout::list_storage_slot(out_ptr) = storage_ptr;
    }
    Ok(out_ptr)
}

pub(crate) fn alloc_list_int_from_raw_slice(
    py: &PyToken<'_>,
    elems: &[i64],
) -> Result<*mut u8, u64> {
    alloc_list_int_from_raw_iter(py, elems.len(), |index| elems[index])
}

/// Copy slots already admitted to integer-list storage (a slice or copy of a
/// live integer list) with one block copy. Every such slot is an inline
/// integer by the storage invariant, so no slot is admitted again.
pub(crate) fn alloc_list_int_from_admitted_slice(
    py: &PyToken<'_>,
    elems: &[i64],
) -> Result<*mut u8, u64> {
    debug_assert!(
        elems
            .iter()
            .all(|&raw| crate::object::layout::InlineListInt::from_raw(raw).is_some())
    );
    let Some(storage_ptr) = crate::object::backing::tracked_vec_box_from_slice(elems, elems.len())
    else {
        record_memory_error_without_allocation(py);
        return Err(MoltObject::none().bits());
    };
    unsafe { alloc_list_int_with_storage(py, storage_ptr) }
}

pub(crate) fn alloc_list_bool_from_raw_slice(
    _py: &PyToken<'_>,
    elems: &[u8],
) -> Result<*mut u8, u64> {
    let Some(storage_ptr) = crate::object::backing::tracked_vec_box_from_slice(elems, elems.len())
    else {
        record_memory_error_without_allocation(_py);
        return Err(MoltObject::none().bits());
    };
    unsafe { alloc_list_bool_with_storage(_py, storage_ptr) }
}

/// Retain a supplied Python fill owner whenever it is not an inline integer.
pub(crate) fn alloc_list_int_from_fill(
    py: &PyToken<'_>,
    len: usize,
    fill: u64,
) -> Result<*mut u8, u64> {
    if exception_pending(py) {
        return Err(MoltObject::none().bits());
    }
    if let Some(value) = crate::object::layout::InlineListInt::from_bits(fill) {
        let Some(storage) = crate::object::backing::tracked_vec_box_filled(len, value.raw()) else {
            record_memory_error_without_allocation(py);
            return Err(MoltObject::none().bits());
        };
        return unsafe { alloc_list_int_with_storage(py, storage) };
    }
    let ptr = alloc_list_filled(py, len, obj_from_bits(fill));
    if ptr.is_null() {
        Err(MoltObject::none().bits())
    } else {
        Ok(ptr)
    }
}

#[cfg(test)]
pub(crate) fn alloc_list_int_filled(
    py: &PyToken<'_>,
    len: usize,
    value: i64,
) -> Result<*mut u8, u64> {
    if len == 0 {
        return alloc_list_int_from_raw_slice(py, &[]);
    }
    let fill = int_bits_from_i64(py, value);
    let result = alloc_list_int_from_fill(py, len, fill);
    dec_ref_bits(py, fill);
    result
}

pub(crate) fn alloc_list_bool_filled(
    _py: &PyToken<'_>,
    len: usize,
    value: u8,
) -> Result<*mut u8, u64> {
    let Some(storage_ptr) = crate::object::backing::tracked_vec_box_filled(len, value) else {
        record_memory_error_without_allocation(_py);
        return Err(MoltObject::none().bits());
    };
    unsafe { alloc_list_bool_with_storage(_py, storage_ptr) }
}

pub(crate) fn alloc_list_int_from_repeated_raw_slice(
    py: &PyToken<'_>,
    elems: &[i64],
    times: usize,
) -> Result<*mut u8, u64> {
    let Some(len) = elems.len().checked_mul(times) else {
        record_memory_error_without_allocation(py);
        return Err(MoltObject::none().bits());
    };
    if len == 0 {
        return alloc_list_int_from_raw_slice(py, &[]);
    }
    if elems
        .iter()
        .all(|&value| crate::object::layout::InlineListInt::from_raw(value).is_some())
    {
        return alloc_list_int_from_raw_iter(py, len, |index| elems[index % elems.len()]);
    }
    // Materialize source occurrences once, then repeat their retained owners.
    let source = alloc_list_int_from_raw_slice(py, elems)?;
    let guard = PtrDropGuard::new(py, source);
    let count = match i64::try_from(times) {
        Ok(count) => count,
        Err(_) => {
            record_memory_error_without_allocation(py);
            return Err(MoltObject::none().bits());
        }
    };
    let repeated = crate::object::ops_arith::repeat_sequence(py, source, count);
    drop(guard);
    repeated
        .and_then(|bits| obj_from_bits(bits).as_ptr())
        .ok_or_else(|| MoltObject::none().bits())
}

pub(crate) fn alloc_list_bool_from_repeated_raw_slice(
    _py: &PyToken<'_>,
    elems: &[u8],
    times: usize,
) -> Result<*mut u8, u64> {
    let Some(storage_ptr) = crate::object::backing::tracked_vec_box_repeated(elems, times) else {
        record_memory_error_without_allocation(_py);
        return Err(MoltObject::none().bits());
    };
    unsafe { alloc_list_bool_with_storage(_py, storage_ptr) }
}

pub(crate) fn alloc_list_int_from_raw_iter<F>(
    py: &PyToken<'_>,
    len: usize,
    mut raw_at: F,
) -> Result<*mut u8, u64>
where
    F: FnMut(usize) -> i64,
{
    use crate::object::layout::InlineListInt;
    let none = MoltObject::none().bits();
    if exception_pending(py) {
        return Err(none);
    }
    let Some(storage_ptr) = crate::object::backing::tracked_vec_box_with_capacity::<i64>(len)
    else {
        record_memory_error_without_allocation(py);
        return Err(none);
    };
    // Build the inline prefix without Python owners. The first heap-sized
    // value moves that prefix through canonical promotion exactly once.
    for index in 0..len {
        let value = raw_at(index);
        if let Some(value) = InlineListInt::from_raw(value) {
            if unsafe { !crate::object::layout::list_storage_push(storage_ptr, value.raw()) } {
                record_memory_error_without_allocation(py);
                unsafe { drop_list_int_storage(storage_ptr) };
                return Err(none);
            }
            continue;
        }
        let ptr = unsafe { alloc_list_int_with_storage(py, storage_ptr)? };
        let mut guard = PtrDropGuard::new(py, ptr);
        unsafe { crate::object::ops_list::promote_list_int_to_list(py, ptr) };
        if exception_pending(py) {
            return Err(none);
        }
        for current in index..len {
            let raw = if current == index {
                value
            } else {
                raw_at(current)
            };
            let bits = int_bits_from_i64(py, raw);
            if exception_pending(py) {
                dec_ref_bits(py, bits);
                return Err(none);
            }
            let appended = unsafe { crate::object::list_mutation::append(py, ptr, bits) };
            dec_ref_bits(py, bits);
            if !appended {
                return Err(none);
            }
        }
        guard.release();
        return Ok(ptr);
    }
    unsafe { alloc_list_int_with_storage(py, storage_ptr) }
}

pub(crate) fn alloc_list_bool_from_raw_iter<F>(
    _py: &PyToken<'_>,
    len: usize,
    mut raw_at: F,
) -> Result<*mut u8, u64>
where
    F: FnMut(usize) -> u8,
{
    let Some(storage_ptr) = crate::object::backing::tracked_vec_box_with_capacity::<u8>(len) else {
        record_memory_error_without_allocation(_py);
        return Err(MoltObject::none().bits());
    };
    unsafe {
        for idx in 0..len {
            if !crate::object::layout::list_storage_push(storage_ptr, raw_at(idx)) {
                record_memory_error_without_allocation(_py);
                drop_list_bool_storage(storage_ptr);
                return Err(MoltObject::none().bits());
            }
        }
        alloc_list_bool_with_storage(_py, storage_ptr)
    }
}

pub(crate) fn alloc_list(_py: &PyToken<'_>, elems: &[u64]) -> *mut u8 {
    let cap = if elems.len() <= MAX_SMALL_LIST {
        MAX_SMALL_LIST
    } else {
        elems.len()
    };
    alloc_list_with_capacity(_py, elems, cap)
}

pub(crate) fn alloc_tuple_unpublished(
    _py: &PyToken<'_>,
    elems: &[u64],
    owned: bool,
    class: Option<u64>,
) -> *mut u8 {
    let Some(total) = crate::object::layout::TupleStorage::object_size(elems.len()) else {
        record_memory_error_without_allocation(_py);
        return std::ptr::null_mut();
    };
    let ptr = if let Some(class) = class {
        unsafe {
            super::native_instance::alloc_unpublished(
                _py,
                class,
                super::native_instance::NativePayload::Tuple,
                elems.len(),
            )
        }
    } else {
        crate::object::alloc_object_zeroed_unpublished_with_aux(
            _py,
            total,
            TYPE_ID_TUPLE,
            ObjectAuxPreselection::StateInline,
        )
    };
    if ptr.is_null() {
        return ptr;
    }
    unsafe {
        crate::object::layout::tuple_storage_set_len_unpublished(ptr, elems.len());
        let items = crate::object::layout::tuple_storage_items_mut(ptr);
        std::ptr::copy_nonoverlapping(elems.as_ptr(), items, elems.len());
        if !owned {
            for &elem in elems {
                inc_ref_bits(_py, elem);
            }
        }
        if crate::object::refcount_opt::slice_contains_heap_refs(elems) {
            (*header_from_obj_ptr(ptr)).mark_contains_refs();
        }
    }
    ptr
}

fn alloc_tuple_exact(_py: &PyToken<'_>, elems: &[u64], owned: bool) -> *mut u8 {
    let ptr = alloc_tuple_unpublished(_py, elems, owned, None);
    if !ptr.is_null() {
        unsafe {
            crate::object::gc::gc_publish_initialized(_py, ptr);
        }
    }
    ptr
}

/// Fresh subtype tuples share native-extension admission, field addressing and
/// lifecycle with every other native subtype. Exact tuple owners never move.
pub(crate) unsafe fn alloc_tuple_subclass(py: &PyToken<'_>, class: u64, elems: &[u64]) -> u64 {
    let ptr = alloc_tuple_unpublished(py, elems, false, Some(class));
    if ptr.is_null() {
        return MoltObject::none().bits();
    }
    let ptr = unsafe { super::native_instance::publish(py, ptr, class) };
    if ptr.is_null() {
        MoltObject::none().bits()
    } else {
        MoltObject::from_ptr(ptr).bits()
    }
}

/// Allocate a fixed-length tuple whose slots begin as the canonical internal
/// missing singleton, never a Python value such as float +0.0. This is the
/// construction-only authority for `PyTuple_New`; later writes cannot grow it.
pub(crate) fn alloc_tuple_uninitialized(_py: &PyToken<'_>, len: usize) -> *mut u8 {
    if len == 0 {
        return alloc_tuple(_py, &[]);
    }
    let Some(total) = crate::object::layout::TupleStorage::object_size(len) else {
        record_memory_error_without_allocation(_py);
        return std::ptr::null_mut();
    };
    let missing = missing_bits(_py);
    if obj_from_bits(missing).as_ptr().is_none() {
        return std::ptr::null_mut();
    }
    let ptr = alloc_object_with_aux(
        _py,
        total,
        TYPE_ID_TUPLE,
        ObjectAuxPreselection::StateInline,
    );
    if ptr.is_null() {
        return ptr;
    }
    unsafe {
        crate::object::layout::tuple_storage_set_len_unpublished(ptr, len);
        let items = crate::object::layout::tuple_storage_items_mut(ptr);
        for index in 0..len {
            items.add(index).write(missing);
        }
        (*header_from_obj_ptr(ptr)).mark_contains_refs();
    }
    ptr
}

/// Allocate an exact tuple by transferring the caller's existing element
/// references. Ownership transfers only on success.
pub(crate) fn alloc_tuple_owned(_py: &PyToken<'_>, elems: &[u64]) -> *mut u8 {
    if elems.is_empty() {
        return alloc_tuple(_py, elems);
    }
    alloc_tuple_exact(_py, elems, true)
}

/// Runtime-owned authority for stable-address canonical heap objects.
///
/// Fixed singleton hits are lock-free. Construct candidates before taking the
/// publication locks: allocation failure can retire a prior error and reenter
/// this cache. Recheck under the lock and make only the winner immortal; a
/// losing candidate retires after unlocking. Runtime teardown drains every
/// pointer from this owner before the state itself is dropped.
/// The class builder is a managed semantic identity: it retires in the
/// callback-root fixed point, before builtin class metadata, not with the
/// terminal immortal data pool.
/// One canonical singleton's address, held as a 64-bit word on every target.
/// Compiled code reads the missing singleton's slot with one 64-bit load
/// through the thread record (`require_missing_word` in molt-codegen-abi), so
/// the slot is a word, never a target pointer: on wasm32 a 4-byte pointer slot
/// lends that load its neighbour's bytes as the high half (HF-1008).
pub(crate) struct SingletonSlot(std::sync::atomic::AtomicU64);

const _: () = assert!(std::mem::size_of::<SingletonSlot>() == 8);

impl SingletonSlot {
    const fn empty() -> Self {
        Self(std::sync::atomic::AtomicU64::new(0))
    }

    fn load(&self) -> *mut u8 {
        let bits = self.0.load(std::sync::atomic::Ordering::Acquire);
        std::ptr::with_exposed_provenance_mut(bits as usize)
    }

    fn publish(&self, ptr: *mut u8) {
        self.0.store(
            ptr.expose_provenance() as u64,
            std::sync::atomic::Ordering::Release,
        );
    }

    /// Empty the slot and hand its object to the caller.
    fn take(&self) -> *mut u8 {
        let bits = self.0.swap(0, std::sync::atomic::Ordering::AcqRel);
        std::ptr::with_exposed_provenance_mut(bits as usize)
    }

    fn address(&self) -> u64 {
        std::ptr::from_ref(&self.0) as u64
    }
}

pub(crate) struct CanonicalObjectCache {
    singleton_init: std::sync::Mutex<()>,
    empty_tuple: SingletonSlot,
    empty_string: SingletonSlot,
    empty_bytes: SingletonSlot,
    missing: SingletonSlot,
    not_implemented: SingletonSlot,
    ellipsis: SingletonSlot,
    class_builder: std::sync::atomic::AtomicU64,
    latin1_chars: [SingletonSlot; 256],
    byte_singletons: [SingletonSlot; 256],
    interned_strings: std::sync::Mutex<std::collections::HashMap<Box<[u8]>, InternedString>>,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum InternedStringCustody {
    Weak,
    PoolImmortal,
    ExternalImmortal,
}

#[derive(Clone, Copy)]
struct InternedString {
    address: usize,
    custody: InternedStringCustody,
}

impl InternedString {
    fn new(ptr: *mut u8, custody: InternedStringCustody) -> Self {
        Self {
            address: ptr.expose_provenance(),
            custody,
        }
    }

    fn pointer(self) -> *mut u8 {
        std::ptr::with_exposed_provenance_mut(self.address)
    }
}

impl CanonicalObjectCache {
    /// Compare an existing object to the isolate's sentinel without creating it.
    pub(crate) fn is_published_missing(&self, ptr: *mut u8) -> bool {
        !ptr.is_null() && self.missing.load() == ptr
    }

    /// The address of the missing singleton's slot, which compiled allocation
    /// reads through the thread record (`THREAD_RECORD_MISSING_SLOT_OFFSET`).
    pub(crate) fn missing_slot_address(&self) -> u64 {
        self.missing.address()
    }

    pub(crate) fn new() -> Self {
        Self {
            singleton_init: std::sync::Mutex::new(()),
            empty_tuple: SingletonSlot::empty(),
            empty_string: SingletonSlot::empty(),
            empty_bytes: SingletonSlot::empty(),
            missing: SingletonSlot::empty(),
            not_implemented: SingletonSlot::empty(),
            ellipsis: SingletonSlot::empty(),
            class_builder: std::sync::atomic::AtomicU64::new(0),
            latin1_chars: [const { SingletonSlot::empty() }; 256],
            byte_singletons: [const { SingletonSlot::empty() }; 256],
            interned_strings: std::sync::Mutex::new(std::collections::HashMap::new()),
        }
    }
}

#[inline]
unsafe fn prepare_canonical_object(ptr: *mut u8, interned: bool) {
    unsafe {
        let header = header_from_obj_ptr(ptr);
        if interned {
            (*header).fetch_or_flags(crate::object::HEADER_FLAG_INTERNED);
        }
        (*header).make_immortal();
    }
}

/// One publication protocol for every fixed canonical singleton. The object is
/// fully initialized and immortal before a lock-free reader can observe it.
fn canonical_singleton(
    py: &PyToken<'_>,
    slot: &SingletonSlot,
    interned: bool,
    allocate: impl FnOnce() -> *mut u8,
) -> *mut u8 {
    let cached = slot.load();
    if !cached.is_null() {
        return cached;
    }
    let ptr = allocate();
    if ptr.is_null() {
        return ptr;
    }
    let mut candidate = PtrDropGuard::new(py, ptr);
    {
        let _init = runtime_state(py)
            .canonical_objects
            .singleton_init
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let cached = slot.load();
        if cached.is_null() {
            unsafe { prepare_canonical_object(ptr, interned) };
            slot.publish(ptr);
            candidate.release();
            ptr
        } else {
            cached
        }
    }
}

/// The first evaluation of a compiled str, bytes or big-integer literal
/// (call_anatomy.md 4.9, HF-856): build the literal's object once, publish it
/// into the literal's cell and make it immortal, so every later evaluation is
/// one load in compiled code. An identifier-like or one-character str already
/// is the runtime's interned immortal singleton and is published as it is. Two
/// threads may race to fill one cell: only the object the cell publishes is
/// made immortal, and the loser releases its own.
///
/// # Safety
/// `cell` is the literal's writable, 8-byte-aligned cell; `data` points to
/// `len_bits` bytes of the literal's payload.
pub(crate) unsafe fn molt_literal_cell_fill_attached_body(
    _py: &PyToken<'_>,
    cell: *mut u64,
    data: *const u8,
    kind_bits: u64,
    len_bits: u64,
) -> u64 {
    use molt_codegen_abi::literal_cell::LiteralKind;
    use std::sync::atomic::{AtomicU64, Ordering};
    unsafe {
        crate::with_attached_entry_nopanic!(_py, _py, {
            // SAFETY: the compiled cell is a live, aligned word for the program's lifetime.
            let cell = &*cell.cast::<AtomicU64>();
            let cached = cell.load(Ordering::Acquire);
            if cached != 0 {
                return cached;
            }
            let Some(len) = usize_from_bits(len_bits).filter(|len| *len <= isize::MAX as usize)
            else {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::OverflowError,
                    "literal byte length is too large",
                );
            };
            let bytes: &[u8] = if len == 0 {
                &[]
            } else {
                std::slice::from_raw_parts(data, len)
            };
            let bits = match LiteralKind::from_bits(kind_bits) {
                // A literal's size is a compile-time count: a fixed
                // allocation, whose failure ends the process.
                Some(LiteralKind::Str) => {
                    let ptr = alloc_string(_py, bytes);
                    if ptr.is_null() {
                        super::fatal_allocation_failure(super::AllocationKind::Str, len);
                    }
                    MoltObject::from_ptr(ptr).bits()
                }
                Some(LiteralKind::Bytes) => {
                    let ptr = alloc_bytes(_py, bytes);
                    if ptr.is_null() {
                        super::fatal_allocation_failure(super::AllocationKind::Bytes, len);
                    }
                    MoltObject::from_ptr(ptr).bits()
                }
                Some(LiteralKind::BigInt) => {
                    if bytes.is_empty() {
                        return raise_exception::<_>(
                            _py,
                            BuiltinExc::ValueError,
                            "integer literal requires nonempty signed bytes",
                        );
                    }
                    // The compiler admits minimal signed big-endian bytes.
                    let parsed = crate::builtins::numbers::bigint_from_bytes(bytes, false, true);
                    match crate::builtins::numbers::bigint_to_inline(&parsed) {
                        Some(value) => MoltObject::from_int(value).bits(),
                        None => {
                            let bits = crate::builtins::numbers::bigint_bits(_py, parsed);
                            if obj_from_bits(bits).is_none() {
                                super::fatal_allocation_failure(super::AllocationKind::Int, len);
                            }
                            bits
                        }
                    }
                }
                None => {
                    return raise_exception::<_>(
                        _py,
                        BuiltinExc::SystemError,
                        "literal cell names no literal kind",
                    );
                }
            };
            if obj_from_bits(bits).is_none() {
                // The constructor failed; its exception is pending.
                return bits;
            }
            publish_literal(_py, cell, bits)
        })
    }
}

/// Publish a literal's freshly built object into its cell (the
/// `canonical_singleton` protocol over an object word).
fn publish_literal(py: &PyToken<'_>, cell: &std::sync::atomic::AtomicU64, bits: u64) -> u64 {
    use std::sync::atomic::Ordering;
    let Some(ptr) = MoltObject::from_bits(bits).as_ptr() else {
        // An inline integer is its own word; any racer stores the same one.
        cell.store(bits, Ordering::Release);
        return bits;
    };
    // SAFETY: `ptr` is the live object the constructor just returned.
    if unsafe { (*header_from_obj_ptr(ptr)).has_flag(crate::object::HEADER_FLAG_IMMORTAL) } {
        // An interned singleton: every racer publishes the same object.
        let _ = cell.compare_exchange(0, bits, Ordering::AcqRel, Ordering::Acquire);
        return cell.load(Ordering::Acquire);
    }
    let mut candidate = PtrDropGuard::new(py, ptr);
    let _init = runtime_state(py)
        .canonical_objects
        .singleton_init
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let current = cell.load(Ordering::Acquire);
    if current != 0 {
        // A racer published first; the guard releases this copy.
        return current;
    }
    // SAFETY: the object is fully built and unpublished.
    unsafe { prepare_canonical_object(ptr, false) };
    cell.store(bits, Ordering::Release);
    candidate.release();
    bits
}

#[cfg(test)]
pub(crate) fn canonical_cache_locks_available_for_test(py: &PyToken<'_>) -> bool {
    let cache = &runtime_state(py).canonical_objects;
    cache.singleton_init.try_lock().is_ok() && cache.interned_strings.try_lock().is_ok()
}

/// The canonical class builder is an identity, not a name-keyed registry hit.
/// The slot owns one ordinary reference; callers receive a separate reference.
pub(crate) fn canonical_class_builder_bits(
    py: &PyToken<'_>,
    allocate: impl FnOnce() -> Option<u64>,
) -> Option<u64> {
    let slot = &runtime_state(py).canonical_objects.class_builder;
    let bits = crate::object::init_atomic_bits(py, slot, || allocate().unwrap_or(0));
    if bits == 0 {
        None
    } else {
        inc_ref_bits(py, bits);
        Some(bits)
    }
}

pub(crate) fn clear_class_builder(py: &PyToken<'_>, state: &crate::RuntimeState) -> bool {
    let bits = state
        .canonical_objects
        .class_builder
        .swap(0, std::sync::atomic::Ordering::AcqRel);
    if bits == 0 {
        return false;
    }
    dec_ref_bits(py, bits);
    true
}

#[cfg(test)]
pub(crate) fn canonical_singleton_allocation_probe(py: &PyToken<'_>) -> bool {
    let slot = SingletonSlot::empty();
    let ptr = canonical_singleton(py, &slot, false, || {
        alloc_object(py, std::mem::size_of::<MoltHeader>(), TYPE_ID_OBJECT)
    });
    if !ptr.is_null() {
        // This local slot owns its winner, just as the runtime cache does.
        // Reuse its terminal ownership release before the local slot disappears.
        super::release_shutdown_owned_bits(py, MoltObject::from_ptr(ptr).bits());
    }
    !ptr.is_null()
}

#[cfg(test)]
pub(crate) fn uncached_ascii_character_for_test(py: &PyToken<'_>) -> Option<u8> {
    runtime_state(py).canonical_objects.latin1_chars[..128]
        .iter()
        .position(|slot| slot.load().is_null())
        .map(|index| index as u8)
}

#[derive(Clone, Copy)]
pub(crate) enum CanonicalSpecialSingleton {
    Missing,
    NotImplemented,
    Ellipsis,
}

pub(crate) fn canonical_special_singleton_bits(
    py: &PyToken<'_>,
    kind: CanonicalSpecialSingleton,
) -> u64 {
    let cache = &runtime_state(py).canonical_objects;
    let (slot, type_id) = match kind {
        CanonicalSpecialSingleton::Missing => (&cache.missing, TYPE_ID_OBJECT),
        CanonicalSpecialSingleton::NotImplemented => {
            (&cache.not_implemented, TYPE_ID_NOT_IMPLEMENTED)
        }
        CanonicalSpecialSingleton::Ellipsis => (&cache.ellipsis, TYPE_ID_ELLIPSIS),
    };
    let ptr = canonical_singleton(py, slot, false, || {
        let size = std::mem::size_of::<MoltHeader>();
        if matches!(kind, CanonicalSpecialSingleton::Missing) {
            // An empty cell owns this marker, but it has no public referent.
            // Mark it before either GC or singleton publication.
            let ptr = super::alloc_object_zeroed_unpublished_with_aux(
                py,
                size,
                type_id,
                ObjectAuxPreselection::Default,
            );
            unsafe { publish_internal_owner(py, ptr) }
        } else {
            alloc_object(py, size, type_id)
        }
    });
    if ptr.is_null() {
        MoltObject::none().bits()
    } else {
        MoltObject::from_ptr(ptr).bits()
    }
}

pub(crate) fn alloc_tuple(_py: &PyToken<'_>, elems: &[u64]) -> *mut u8 {
    // Fast path: return the immortal empty tuple singleton.
    if elems.is_empty() {
        let slot = &runtime_state(_py).canonical_objects.empty_tuple;
        return canonical_singleton(_py, slot, false, || {
            let candidate = alloc_tuple_exact(_py, &[], false);
            if !candidate.is_null() {
                unsafe {
                    crate::object::gc::gc_untrack(
                        _py,
                        candidate,
                        TYPE_ID_TUPLE,
                        crate::object::gc::GcUntrackReason::DynamicProjection,
                    );
                }
            }
            candidate
        });
    }
    alloc_tuple_exact(_py, elems, false)
}

pub(crate) fn alloc_range(
    _py: &PyToken<'_>,
    start_bits: u64,
    stop_bits: u64,
    step_bits: u64,
) -> *mut u8 {
    use crate::object::heap_kinds_generated::HeapAcyclicSlot;
    if !acyclic_slot_edge(HeapAcyclicSlot::RangeStart, start_bits)
        || !acyclic_slot_edge(HeapAcyclicSlot::RangeStop, stop_bits)
        || !acyclic_slot_edge(HeapAcyclicSlot::RangeStep, step_bits)
    {
        raise_exception::<u64>(
            _py,
            BuiltinExc::SystemError,
            "range constructor violated generated int_triplet acyclic capability",
        );
        return std::ptr::null_mut();
    }
    let total =
        std::mem::size_of::<MoltHeader>() + std::mem::size_of::<molt_codegen_abi::RangePayload>();
    let ptr = alloc_object(_py, total, TYPE_ID_RANGE);
    if ptr.is_null() {
        return ptr;
    }
    unsafe {
        ptr.cast::<molt_codegen_abi::RangePayload>()
            .write(molt_codegen_abi::RangePayload {
                start: start_bits,
                stop: stop_bits,
                step: step_bits,
            });
        inc_ref_bits(_py, start_bits);
        inc_ref_bits(_py, stop_bits);
        inc_ref_bits(_py, step_bits);
    }
    ptr
}

#[inline]
fn acyclic_int_edge(bits: u64) -> bool {
    let obj = obj_from_bits(bits);
    obj.as_int().is_some()
        || obj
            .as_ptr()
            .is_some_and(|ptr| unsafe { object_type_id(ptr) == TYPE_ID_BIGINT })
}

fn code_string_tuple_edge(bits: u64) -> bool {
    let Some(ptr) = obj_from_bits(bits).as_ptr() else {
        return false;
    };
    if unsafe { object_type_id(ptr) } != TYPE_ID_TUPLE {
        return false;
    }
    unsafe {
        crate::object::seq_access::with_immutable_tuple_slice(ptr, |items| {
            items.iter().copied().all(|item| {
                obj_from_bits(item)
                    .as_ptr()
                    .is_some_and(|item_ptr| object_type_id(item_ptr) == TYPE_ID_STRING)
            })
        })
    }
    .unwrap_or(false)
}

#[inline]
pub(crate) fn acyclic_slot_edge(
    slot: crate::object::heap_kinds_generated::HeapAcyclicSlot,
    bits: u64,
) -> bool {
    use crate::object::heap_kinds_generated::{HeapAcyclicEdgeDomain, heap_acyclic_slot_domain};
    match heap_acyclic_slot_domain(slot) {
        HeapAcyclicEdgeDomain::Int => acyclic_int_edge(bits),
    }
}

pub(crate) fn code_metadata_slot_edge(
    slot: crate::object::layout::CodeMetadataSlot,
    bits: u64,
) -> bool {
    use crate::object::layout::CodeMetadataSlot;
    let object = obj_from_bits(bits);
    let string = || {
        object
            .as_ptr()
            .is_some_and(|ptr| unsafe { object_type_id(ptr) == TYPE_ID_STRING })
    };
    match slot {
        CodeMetadataSlot::Filename | CodeMetadataSlot::Name | CodeMetadataSlot::Qualname => {
            string()
        }
        CodeMetadataSlot::Linetable => {
            object.is_none()
                || object
                    .as_ptr()
                    .is_some_and(|ptr| unsafe { object_type_id(ptr) == TYPE_ID_BYTES })
        }
        CodeMetadataSlot::Varnames
        | CodeMetadataSlot::Names
        | CodeMetadataSlot::ArgNames
        | CodeMetadataSlot::Kwonly
        | CodeMetadataSlot::Freevars
        | CodeMetadataSlot::Cellvars => code_string_tuple_edge(bits),
        CodeMetadataSlot::Posonly => acyclic_int_edge(bits),
        CodeMetadataSlot::Vararg
        | CodeMetadataSlot::Varkw
        | CodeMetadataSlot::GpuDescriptor
        | CodeMetadataSlot::Doc => object.is_none() || string(),
    }
}

pub(crate) fn alloc_slice_obj(
    _py: &PyToken<'_>,
    start_bits: u64,
    stop_bits: u64,
    step_bits: u64,
) -> *mut u8 {
    use molt_codegen_abi::SlicePayload;

    let total = std::mem::size_of::<MoltHeader>() + std::mem::size_of::<SlicePayload>();
    let ptr = alloc_object(_py, total, TYPE_ID_SLICE);
    if ptr.is_null() {
        return ptr;
    }
    unsafe {
        ptr.cast::<SlicePayload>().write(SlicePayload {
            start: start_bits,
            stop: stop_bits,
            step: step_bits,
        });
        inc_ref_bits(_py, start_bits);
        inc_ref_bits(_py, stop_bits);
        inc_ref_bits(_py, step_bits);
    }
    ptr
}

pub(crate) fn alloc_generic_alias(_py: &PyToken<'_>, origin_bits: u64, args_bits: u64) -> *mut u8 {
    alloc_alias(_py, origin_bits, args_bits, false)
}

/// An alias of a subclass of `types.GenericAlias`. The class can declare slots
/// and a dictionary, which follow the payload.
pub(crate) fn alloc_generic_alias_subtype(
    py: &PyToken<'_>,
    class: u64,
    origin: u64,
    args: u64,
) -> *mut u8 {
    use super::native_instance::{NativePayload, alloc_unpublished, publish};
    unsafe {
        let ptr = alloc_unpublished(py, class, NativePayload::GenericAlias, 0);
        if ptr.is_null() {
            return ptr;
        }
        write_alias_payload(py, ptr, origin, args, false);
        publish(py, ptr, class)
    }
}

/// Fill a new allocation. The payload takes its own references.
unsafe fn write_alias_payload(
    py: &PyToken<'_>,
    ptr: *mut u8,
    origin: u64,
    args: u64,
    unpacked: bool,
) {
    use molt_codegen_abi::{GenericAliasPayload, TypeParametersCache};
    unsafe {
        ptr.cast::<GenericAliasPayload>()
            .write(GenericAliasPayload {
                origin,
                args,
                unpacked: MoltObject::from_bool(unpacked).bits(),
                parameters: TypeParametersCache::empty(),
            });
        inc_ref_bits(py, origin);
        inc_ref_bits(py, args);
    }
}

/// The starred form of `alias`, `*list[int]`: an exact `types.GenericAlias`
/// also for an alias of a subclass.
pub(crate) unsafe fn alloc_unpacked_alias(py: &PyToken<'_>, alias: *mut u8) -> *mut u8 {
    let [origin, args] = unsafe {
        [
            super::layout::generic_alias_origin_bits(alias),
            super::layout::generic_alias_args_bits(alias),
        ]
    };
    alloc_alias(py, origin, args, true)
}

fn alloc_alias(_py: &PyToken<'_>, origin_bits: u64, args_bits: u64, unpacked: bool) -> *mut u8 {
    let total = std::mem::size_of::<MoltHeader>()
        + std::mem::size_of::<molt_codegen_abi::GenericAliasPayload>();
    let ptr = super::alloc_object_zeroed_unpublished_with_aux(
        _py,
        total,
        TYPE_ID_GENERIC_ALIAS,
        ObjectAuxPreselection::ClassInline,
    );
    if ptr.is_null() {
        return ptr;
    }
    unsafe {
        write_alias_payload(_py, ptr, origin_bits, args_bits, unpacked);
        super::gc::gc_publish_initialized(_py, ptr);
    }
    ptr
}

pub(crate) fn alloc_union_type(
    _py: &PyToken<'_>,
    args_bits: u64,
    hashable: u64,
    unhashable: u64,
) -> *mut u8 {
    use molt_codegen_abi::{TypeParametersCache, UnionPayload};

    let total = std::mem::size_of::<MoltHeader>() + std::mem::size_of::<UnionPayload>();
    let ptr = super::alloc_object_zeroed_unpublished_with_aux(
        _py,
        total,
        TYPE_ID_UNION,
        ObjectAuxPreselection::Default,
    );
    if ptr.is_null() {
        return ptr;
    }
    unsafe {
        ptr.cast::<UnionPayload>().write(UnionPayload {
            args: args_bits,
            hashable,
            unhashable,
            parameters: TypeParametersCache::empty(),
        });
        for edge in [args_bits, hashable, unhashable] {
            inc_ref_bits(_py, edge);
        }
        super::gc::gc_publish_initialized(_py, ptr);
    }
    ptr
}

// Context manager alloc moved to runtime/molt-runtime/src/builtins/context.rs.

/// Test fixture: a function object whose identity is the raw word `word`,
/// typed by the range rule, with no call target yet. Tests emulate compiled
/// and foreign callables with it and set a target themselves when they call.
#[cfg(test)]
pub(crate) fn alloc_test_function_obj(_py: &PyToken<'_>, word: u64, arity: u64) -> *mut u8 {
    alloc_function_obj(
        _py,
        crate::builtins::functions::CallableIdentity::from_word(word),
        std::ptr::null(),
        arity,
    )
}

/// Test fixture: emulated compiled code whose entry word `word` is both its
/// identity and its call target.
#[cfg(test)]
pub(crate) fn alloc_test_compiled_function_obj(
    _py: &PyToken<'_>,
    word: u64,
    arity: u64,
) -> *mut u8 {
    alloc_function_obj(
        _py,
        crate::builtins::functions::CallableIdentity::from_word(word),
        crate::provenance::abi::function_ptr(word).unwrap_or(std::ptr::null()),
        arity,
    )
}

/// Allocate a function object. `identity` is its typed identity word and
/// `call_target` its executable target, which the caller's producer named
/// together; nothing re-resolves the target from the identity (HF-881).
pub(crate) fn alloc_function_obj(
    _py: &PyToken<'_>,
    identity: crate::builtins::functions::CallableIdentity,
    call_target: *const (),
    arity: u64,
) -> *mut u8 {
    let total = std::mem::size_of::<MoltHeader>() + FUNCTION_PAYLOAD_BYTES;
    let ptr = alloc_object_with_aux(
        _py,
        total,
        TYPE_ID_FUNCTION,
        ObjectAuxPreselection::ClassInline,
    );
    if ptr.is_null() {
        return ptr;
    }
    unsafe {
        *FunctionPayloadSlot::Identity.address(ptr) = identity.word();
        *FunctionPayloadSlot::Arity.address(ptr) = arity;
        *FunctionPayloadSlot::Dict.address(ptr) = 0;
        *FunctionPayloadSlot::Closure.address(ptr) = 0;
        std::ptr::write(
            FunctionPayloadSlot::Code
                .address(ptr)
                .cast::<std::sync::atomic::AtomicU64>(),
            std::sync::atomic::AtomicU64::new(0),
        );
        *FunctionPayloadSlot::Trampoline.address(ptr) = 0;
        *FunctionPayloadSlot::Annotations.address(ptr) = 0;
        let none_bits = MoltObject::none().bits();
        *FunctionPayloadSlot::Annotate.address(ptr) = none_bits;
        *FunctionPayloadSlot::CallTarget
            .address(ptr)
            .cast::<*const ()>() = call_target;
        *FunctionPayloadSlot::Globals.address(ptr) = 0;
        *FunctionPayloadSlot::MutationVersion.address(ptr) = 0;
        *FunctionPayloadSlot::Builtins.address(ptr) = 0;
        *FunctionPayloadSlot::CallAbi.address(ptr) =
            crate::object::layout::FunctionCallAbi::Positional as u64;
        crate::object::function_metadata::initialize(ptr);
        inc_ref_bits(_py, none_bits);
        // Even raw runtime-function allocation may select a specialized
        // binder. All fields are initialized; this projection needs no builtin
        // class initialization, allocation, or Python callback.
        crate::call::bind::refresh_function_requires_binder_flag(_py, ptr);
    }
    ptr
}

#[allow(clippy::too_many_arguments)]
/// Allocate a code object and retain all object-valued fields.
///
/// `filename_bits`, `name_bits`, `linetable_bits`, `varnames_bits`, and
/// `names_bits` are borrowed inputs.  The returned code object owns one
/// reference to each non-zero field; callers that created temporary field
/// objects must drop their creator reference after this constructor returns.
pub(crate) fn alloc_code_obj(
    _py: &PyToken<'_>,
    scope: crate::object::layout::CodeScopeKind,
    filename_bits: u64,
    name_bits: u64,
    firstlineno: i64,
    linetable_bits: u64,
    varnames_bits: u64,
    names_bits: u64,
    argcount: u64,
    posonlyargcount: u64,
    kwonlyargcount: u64,
) -> *mut u8 {
    if !crate::object::builders::code_metadata_slot_edge(
        crate::object::layout::CodeMetadataSlot::Filename,
        filename_bits,
    ) || !crate::object::builders::code_metadata_slot_edge(
        crate::object::layout::CodeMetadataSlot::Name,
        name_bits,
    ) || !crate::object::builders::code_metadata_slot_edge(
        crate::object::layout::CodeMetadataSlot::Linetable,
        linetable_bits,
    ) || !crate::object::builders::code_metadata_slot_edge(
        crate::object::layout::CodeMetadataSlot::Varnames,
        varnames_bits,
    ) || !crate::object::builders::code_metadata_slot_edge(
        crate::object::layout::CodeMetadataSlot::Names,
        names_bits,
    ) {
        raise_exception::<u64>(
            _py,
            BuiltinExc::SystemError,
            "code constructor violated code metadata field types",
        );
        return std::ptr::null_mut();
    }
    if crate::object::code_layout::admit_code_names(_py, varnames_bits).is_err() {
        return std::ptr::null_mut();
    }
    let empty_lexical_ptr = alloc_tuple(_py, &[]);
    if empty_lexical_ptr.is_null() {
        return std::ptr::null_mut();
    }
    let empty_lexical_bits = MoltObject::from_ptr(empty_lexical_ptr).bits();
    let total = std::mem::size_of::<MoltHeader>() + CODE_PAYLOAD_BYTES;
    let ptr = alloc_object(_py, total, TYPE_ID_CODE);
    if ptr.is_null() {
        dec_ref_bits(_py, empty_lexical_bits);
        return ptr;
    }
    unsafe {
        *CodePayloadSlot::Filename.address(ptr) = filename_bits;
        *CodePayloadSlot::Name.address(ptr) = name_bits;
        *CodePayloadSlot::Firstlineno.address(ptr).cast::<i64>() = firstlineno;
        *CodePayloadSlot::Linetable.address(ptr) = linetable_bits;
        *CodePayloadSlot::Varnames.address(ptr) = varnames_bits;
        *CodePayloadSlot::Names.address(ptr) = names_bits;
        *CodePayloadSlot::Argcount.address(ptr) = argcount;
        *CodePayloadSlot::Posonlyargcount.address(ptr) = posonlyargcount;
        *CodePayloadSlot::Kwonlyargcount.address(ptr) = kwonlyargcount;
        *CodePayloadSlot::Identity.address(ptr) = 0;
        *CodePayloadSlot::Trampoline.address(ptr) = 0;
        *CodePayloadSlot::CallableArity.address(ptr) = 0;
        *CodePayloadSlot::ArgNames.address(ptr) = 0;
        *CodePayloadSlot::Posonly.address(ptr) = 0;
        *CodePayloadSlot::Kwonly.address(ptr) = 0;
        *CodePayloadSlot::Vararg.address(ptr) = 0;
        *CodePayloadSlot::Varkw.address(ptr) = 0;
        *CodePayloadSlot::FrameSlot.address(ptr) = CODE_FRAME_SLOT_UNPUBLISHED;
        // Execution kind is published exactly once with the packed function
        // metadata. Until then readers conservatively expose Direct behavior.
        *CodePayloadSlot::ExecutionKind.address(ptr) = CODE_EXECUTION_KIND_UNPUBLISHED;
        *CodePayloadSlot::Freevars.address(ptr) = empty_lexical_bits;
        *CodePayloadSlot::Cellvars.address(ptr) = empty_lexical_bits;
        *CodePayloadSlot::CallAbi.address(ptr) = CODE_CALL_ABI_UNPUBLISHED;
        *CodePayloadSlot::GpuDescriptor.address(ptr) = 0;
        *CodePayloadSlot::Qualname.address(ptr) = 0;
        *CodePayloadSlot::Doc.address(ptr) = 0;
        *CodePayloadSlot::Auxiliary.address(ptr) = 0;
        *CodePayloadSlot::CallTarget.address(ptr) = 0;
        *CodePayloadSlot::Scope.address(ptr) = scope as u64;
        if filename_bits != 0 {
            inc_ref_bits(_py, filename_bits);
        }
        if name_bits != 0 {
            inc_ref_bits(_py, name_bits);
        }
        if linetable_bits != 0 {
            inc_ref_bits(_py, linetable_bits);
        }
        if varnames_bits != 0 {
            inc_ref_bits(_py, varnames_bits);
        }
        if names_bits != 0 {
            inc_ref_bits(_py, names_bits);
        }
        inc_ref_bits(_py, empty_lexical_bits);
        inc_ref_bits(_py, empty_lexical_bits);
    }
    unsafe {
        crate::object::gc::gc_track_owned_references(
            _py,
            ptr,
            &[
                filename_bits,
                name_bits,
                linetable_bits,
                varnames_bits,
                names_bits,
            ],
        );
    }
    dec_ref_bits(_py, empty_lexical_bits);
    ptr
}

/// Clone every immutable compiled-code fact while adding protocol flags to the
/// new code object's publication. Object-valued slots are retained through the
/// ordinary constructor/signature setters; the source remains untouched.
pub(crate) unsafe fn clone_code_obj_with_protocol_flags(
    py: &PyToken<'_>,
    source: *mut u8,
    added_protocol_flags: u64,
) -> *mut u8 {
    unsafe {
        clone_code_obj(
            py,
            source,
            added_protocol_flags,
            crate::object::layout::CodeReplacementMetadata::from_code(source),
        )
    }
}

pub(crate) unsafe fn clone_code_obj_with_metadata(
    py: &PyToken<'_>,
    source: *mut u8,
    metadata: crate::object::layout::CodeReplacementMetadata,
) -> *mut u8 {
    unsafe { clone_code_obj(py, source, 0, metadata) }
}

unsafe fn clone_code_obj(
    _py: &PyToken<'_>,
    source: *mut u8,
    added_protocol_flags: u64,
    metadata: crate::object::layout::CodeReplacementMetadata,
) -> *mut u8 {
    unsafe {
        let clone = alloc_code_obj(
            _py,
            crate::object::layout::code_scope_kind(source),
            metadata.filename,
            metadata.name,
            metadata.firstlineno,
            code_linetable_bits(source),
            code_varnames_bits(source),
            code_names_bits(source),
            code_argcount(source),
            code_posonlyargcount(source),
            code_kwonlyargcount(source),
        );
        if clone.is_null() {
            return clone;
        }
        if (crate::object::layout::code_declaration_is_published(source)
            || metadata.qualname != metadata.name)
            && crate::object::layout::code_publish_declaration_metadata(
                _py,
                clone,
                metadata.qualname,
                crate::object::layout::code_doc_bits(source),
            )
            .is_err()
        {
            dec_ref_bits(_py, MoltObject::from_ptr(clone).bits());
            return std::ptr::null_mut();
        }
        let signature = [
            code_arg_names_bits(source),
            code_signature_posonly_bits(source),
            code_kwonly_names_bits(source),
            code_vararg_bits(source),
            code_varkw_bits(source),
        ];
        // A freshly allocated or synthetic code object can have no signature.
        // Preserve that state; a partially populated signature must still fail
        // the same generated-capability validation as ordinary publication.
        if signature != [0; 5]
            && code_set_signature_bits(
                _py,
                clone,
                signature[0],
                signature[1],
                signature[2],
                signature[3],
                signature[4],
            )
            .is_err()
        {
            dec_ref_bits(_py, MoltObject::from_ptr(clone).bits());
            return std::ptr::null_mut();
        }
        if !code_publish_lexical_metadata(
            _py,
            clone,
            code_freevars_bits(source),
            code_cellvars_bits(source),
        ) {
            dec_ref_bits(_py, MoltObject::from_ptr(clone).bits());
            return std::ptr::null_mut();
        }
        let descriptor = crate::object::layout::code_gpu_descriptor_bits(source);
        crate::object::code_auxiliary::clone_into(_py, source, clone);
        if descriptor != 0
            && !crate::object::layout::code_publish_gpu_descriptor(_py, clone, descriptor)
        {
            dec_ref_bits(_py, MoltObject::from_ptr(clone).bits());
            return std::ptr::null_mut();
        }
        if let Some(frame_slot) = code_frame_slot_id(source) {
            code_set_frame_slot_id(clone, frame_slot);
        }
        if let Some(identity) = code_callable_identity(source) {
            code_publish_callable_identity(clone, identity)
                .expect("fresh code clone has unpublished callable identity");
        }
        let kind = code_published_execution_kind(source).unwrap_or(CodeExecutionKind::Direct);
        let protocol_flags = code_protocol_flags(source) | added_protocol_flags;
        code_publish_policy(clone, kind, protocol_flags)
            .expect("fresh code clone has unpublished execution policy");
        clone
    }
}

pub(crate) fn alloc_bound_method_obj(_py: &PyToken<'_>, func_bits: u64, self_bits: u64) -> *mut u8 {
    let total = std::mem::size_of::<MoltHeader>() + std::mem::size_of::<BoundMethodPayload>();
    let ptr = alloc_object_with_aux(
        _py,
        total,
        TYPE_ID_BOUND_METHOD,
        ObjectAuxPreselection::ClassInline,
    );
    if ptr.is_null() {
        return ptr;
    }
    unsafe {
        ptr.cast::<BoundMethodPayload>().write(BoundMethodPayload {
            function: func_bits,
            receiver: self_bits,
            module: MoltObject::none().bits(),
        });
        inc_ref_bits(_py, func_bits);
        inc_ref_bits(_py, self_bits);
    }
    ptr
}

pub(crate) fn alloc_module_obj(_py: &PyToken<'_>, name_bits: u64) -> *mut u8 {
    let class = obj_from_bits(builtin_classes(_py).module)
        .as_ptr()
        .expect("module builtin class");
    let bits = unsafe { crate::call::class_init::alloc_instance_for_class(_py, class) };
    let Some(ptr) = obj_from_bits(bits).as_ptr() else {
        return std::ptr::null_mut();
    };
    crate::builtins::modules::initialize_module_namespace(
        _py,
        bits,
        name_bits,
        MoltObject::none().bits(),
    );
    if exception_pending(_py) {
        dec_ref_bits(_py, bits);
        return std::ptr::null_mut();
    }
    ptr
}

pub(crate) fn alloc_class_obj(_py: &PyToken<'_>, name_bits: u64) -> *mut u8 {
    let dict_ptr = alloc_dict_with_pairs(_py, &[]);
    if dict_ptr.is_null() {
        return std::ptr::null_mut();
    }
    let dict_bits = MoltObject::from_ptr(dict_ptr).bits();
    let ptr = alloc_class_obj_with_namespace(_py, name_bits, dict_bits);
    dec_ref_bits(_py, dict_bits);
    ptr
}

/// Allocate the fully initialized class payload around an already copied
/// namespace. The caller lends the dictionary; the class owns its own edge.
pub(crate) fn alloc_class_obj_with_namespace(
    _py: &PyToken<'_>,
    name_bits: u64,
    dict_bits: u64,
) -> *mut u8 {
    alloc_class_obj_with_spec(_py, name_bits, dict_bits, None)
}

/// The struct-sequence factory preselects a private tail before allocation.
/// Ordinary class constructors share this initializer without allocating it.
/// `spec` is a borrowed, validated exact immutable native specification.
pub(crate) fn alloc_class_obj_with_spec(
    _py: &PyToken<'_>,
    name_bits: u64,
    dict_bits: u64,
    spec: Option<u64>,
) -> *mut u8 {
    if !super::layout::validate_class_name(_py, name_bits) {
        return std::ptr::null_mut();
    }
    if let Some(spec) = spec {
        crate::builtins::structseq::assert_spec_shape(spec);
    }
    let metaclass = spec.map(|_| builtin_classes(_py).type_obj);
    inc_ref_bits(_py, dict_bits);
    // Typed reference slots, layout epoch, atomic cold policy and write-once
    // payload size. The slot authority also owns private layout provenance.
    let payload_size = if spec.is_some() {
        CLASS_STRUCT_SEQUENCE_PAYLOAD_BYTES
    } else {
        CLASS_PAYLOAD_BYTES
    };
    let total = std::mem::size_of::<MoltHeader>() + payload_size;
    let ptr = crate::object::alloc_object_zeroed_unpublished_with_aux(
        _py,
        total,
        TYPE_ID_TYPE,
        ObjectAuxPreselection::ClassInline,
    );
    if ptr.is_null() {
        dec_ref_bits(_py, dict_bits);
        return ptr;
    }
    unsafe {
        use super::class_storage::ClassReferenceSlot;
        super::ClassScalarStorage::initialize(
            ptr,
            super::MoltAuxWord::new(0),
            super::ClassLayoutPolicyStorage::new(molt_codegen_abi::ClassLayoutPolicy::EMPTY),
        );
        if let Some(spec) = spec {
            super::class_storage::class_declare(
                ptr,
                super::class_storage::ClassDeclaration::StructSequence,
            );
            if crate::builtins::structseq::spec_forbids_instances(spec) {
                super::class_storage::class_declare(
                    ptr,
                    super::class_storage::ClassDeclaration::DisallowInstantiation,
                );
            }
            inc_ref_bits(_py, spec);
        }
        inc_ref_bits(_py, name_bits);
        inc_ref_bits(_py, name_bits); // independent name and qualname owners
        for slot in ClassReferenceSlot::ALL {
            let bits = match slot {
                ClassReferenceSlot::Name | ClassReferenceSlot::Qualname => name_bits,
                ClassReferenceSlot::Dictionary => dict_bits,
                ClassReferenceSlot::StructSequence => spec.unwrap_or(0),
                ClassReferenceSlot::Bases | ClassReferenceSlot::Mro => MoltObject::none().bits(),
                ClassReferenceSlot::SlotDeclaration
                | ClassReferenceSlot::FieldLayout
                | ClassReferenceSlot::InstanceDictionary
                | ClassReferenceSlot::CreationDoc
                | ClassReferenceSlot::DataclassInitTemplate
                | ClassReferenceSlot::Constructor
                | ClassReferenceSlot::NativeModule => 0,
            };
            slot.initialize_owned(ptr, bits);
        }
        if let Some(metaclass) = metaclass {
            assert!(object_init_class_edge_unpublished(
                _py,
                ptr,
                metaclass,
                ClassEdgeOwnership::Owned
            ));
        }
        crate::object::gc::gc_publish_initialized(_py, ptr);
    }
    ptr
}

fn alloc_exact_wrapper(_py: &PyToken<'_>, kind: super::layout::WrapperKind) -> *mut u8 {
    // Exact wrapper allocation can occur only after the builtin class anchor is
    // published. A recursive `builtin_classes()` call while the anchor is being
    // built would deadlock its initialization lock, so fail closed instead.
    let Some(classes) = crate::builtins::classes::builtin_classes_for_wrapper_allocation(_py)
    else {
        return std::ptr::null_mut();
    };
    let class_bits = match kind {
        super::layout::WrapperKind::Classmethod => classes.classmethod,
        super::layout::WrapperKind::Staticmethod => classes.staticmethod,
        super::layout::WrapperKind::Property => classes.property,
    };
    let Some(class_ptr) = obj_from_bits(class_bits).as_ptr() else {
        return std::ptr::null_mut();
    };
    let Some(size) = (unsafe { super::layout::class_cached_layout_size(class_ptr) }) else {
        return std::ptr::null_mut();
    };
    debug_assert_eq!(
        unsafe { crate::object::class_instance_type_id(class_ptr) },
        kind.type_id()
    );
    debug_assert!(size >= kind.prefix_size() + SEQUENCE_STORAGE_WORD_BYTES);
    obj_from_bits(alloc_class_instance(_py, size, class_bits))
        .as_ptr()
        .unwrap_or(std::ptr::null_mut())
}

#[cfg(test)]
pub(crate) fn alloc_classmethod_obj(_py: &PyToken<'_>, func_bits: u64) -> *mut u8 {
    let ptr = alloc_exact_wrapper(_py, super::layout::WrapperKind::Classmethod);
    if !ptr.is_null() {
        unsafe {
            if !super::layout::classmethod_replace_func_bits(_py, ptr, func_bits) {
                dec_ref_bits(_py, MoltObject::from_ptr(ptr).bits());
                return std::ptr::null_mut();
            }
            crate::object::gc::gc_publish_initialized(_py, ptr);
        }
    }
    ptr
}

#[cfg(test)]
pub(crate) fn alloc_staticmethod_obj(_py: &PyToken<'_>, func_bits: u64) -> *mut u8 {
    let ptr = alloc_exact_wrapper(_py, super::layout::WrapperKind::Staticmethod);
    if !ptr.is_null() {
        unsafe {
            if !super::layout::staticmethod_replace_func_bits(_py, ptr, func_bits) {
                dec_ref_bits(_py, MoltObject::from_ptr(ptr).bits());
                return std::ptr::null_mut();
            }
            crate::object::gc::gc_publish_initialized(_py, ptr);
        }
    }
    ptr
}

pub(crate) fn alloc_property_obj(
    _py: &PyToken<'_>,
    get_bits: u64,
    set_bits: u64,
    del_bits: u64,
) -> *mut u8 {
    let ptr = alloc_exact_wrapper(_py, super::layout::WrapperKind::Property);
    if !ptr.is_null() {
        unsafe {
            if !super::layout::property_replace_get_bits(_py, ptr, get_bits)
                || !super::layout::property_replace_set_bits(_py, ptr, set_bits)
                || !super::layout::property_replace_del_bits(_py, ptr, del_bits)
            {
                dec_ref_bits(_py, MoltObject::from_ptr(ptr).bits());
                return std::ptr::null_mut();
            }
            // `doc`, `name`, and `getter_doc` retain the prefix defaults here.
            // The shared property initializer derives and publishes metadata.
            crate::object::gc::gc_publish_initialized(_py, ptr);
        }
    }
    ptr
}

/// Allocate one immutable builtin member/getset descriptor. Public type
/// identity is an owned class edge; every portable callback is a retained
/// Python callable rather than a host function pointer in object storage.
pub(crate) fn alloc_native_descriptor_obj(
    _py: &PyToken<'_>,
    class_bits: u64,
    spec: crate::builtins::types::NativeDescriptorSpec,
) -> *mut u8 {
    let crate::builtins::types::NativeDescriptorSpec {
        flavor,
        operation,
        owner: owner_bits,
        name: name_bits,
        doc: doc_bits,
        getter: getter_bits,
        setter: setter_bits,
        deleter: deleter_bits,
    } = spec;
    use molt_codegen_abi::{
        NativeDescriptorControl, NativeDescriptorPayload, NativeDescriptorReference,
        NativeDescriptorReferences,
    };
    let references = NativeDescriptorReferences {
        owner: owner_bits,
        name: name_bits,
        doc: doc_bits,
        getter: getter_bits,
        setter: setter_bits,
        deleter: deleter_bits,
    };
    if NativeDescriptorReference::ALL
        .iter()
        .any(|slot| slot.get(&references) == 0)
    {
        return std::ptr::null_mut();
    }
    let Some(class_ptr) = obj_from_bits(class_bits).as_ptr() else {
        return std::ptr::null_mut();
    };
    if unsafe { object_type_id(class_ptr) } != TYPE_ID_TYPE {
        return std::ptr::null_mut();
    }
    let Some(total) =
        crate::object::checked_object_total_size(std::mem::size_of::<NativeDescriptorPayload>())
    else {
        return std::ptr::null_mut();
    };
    let ptr = crate::object::alloc_object_zeroed_unpublished_with_aux(
        _py,
        total,
        TYPE_ID_NATIVE_DESCRIPTOR,
        ObjectAuxPreselection::ClassInline,
    );
    if ptr.is_null() {
        return ptr;
    }
    unsafe {
        if !object_init_class_edge_unpublished(_py, ptr, class_bits, ClassEdgeOwnership::Owned) {
            dec_ref_bits(_py, MoltObject::from_ptr(ptr).bits());
            return std::ptr::null_mut();
        }
        for slot in NativeDescriptorReference::ALL {
            inc_ref_bits(_py, slot.get(&references));
        }
        ptr.cast::<NativeDescriptorPayload>()
            .write(NativeDescriptorPayload {
                references,
                control: NativeDescriptorControl::new(flavor, operation.wire()),
            });
        crate::object::gc::gc_publish_initialized(_py, ptr);
    }
    ptr
}

pub(crate) fn alloc_super_obj(
    _py: &PyToken<'_>,
    type_bits: u64,
    obj_bits: u64,
    receiver_class_bits: u64,
) -> *mut u8 {
    use molt_codegen_abi::SuperPayload;
    let total = std::mem::size_of::<MoltHeader>() + std::mem::size_of::<SuperPayload>();
    let ptr = alloc_object(_py, total, TYPE_ID_SUPER);
    if ptr.is_null() {
        return ptr;
    }
    unsafe {
        ptr.cast::<SuperPayload>().write(SuperPayload {
            type_bits,
            receiver: obj_bits,
            receiver_class: receiver_class_bits,
        });
        inc_ref_bits(_py, type_bits);
        inc_ref_bits(_py, obj_bits);
        inc_ref_bits(_py, receiver_class_bits);
    }
    ptr
}

// Frame stack helpers moved to runtime/molt-runtime/src/builtins/exceptions.rs.

/// The only heap kinds whose payload is InlineBytesStorage, including its NUL.
/// Bytearray owns external storage and must use `alloc_bytearray[_with_len]` instead.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum InlineBytesKind {
    String,
    Bytes,
}

impl InlineBytesKind {
    fn type_id(self) -> u32 {
        match self {
            Self::String => TYPE_ID_STRING,
            Self::Bytes => TYPE_ID_BYTES,
        }
    }
}

pub(crate) fn alloc_inline_bytes_with_len(
    _py: &PyToken<'_>,
    len: usize,
    kind: InlineBytesKind,
) -> *mut u8 {
    let total = match kind {
        InlineBytesKind::String => super::layout::StringStorage::object_size(len),
        InlineBytesKind::Bytes => super::layout::InlineBytesStorage::payload_size(len)
            .and_then(super::checked_object_total_size),
    };
    let Some(total) = total else {
        record_memory_error_without_allocation(_py);
        return std::ptr::null_mut();
    };
    let ptr = alloc_object(_py, total, kind.type_id());
    if ptr.is_null() {
        return ptr;
    }
    unsafe {
        super::layout::set_inline_bytes_len(ptr, len);
    }
    ptr
}

fn canonical_inline_bytes(
    _py: &PyToken<'_>,
    slot: &SingletonSlot,
    bytes: &[u8],
    kind: InlineBytesKind,
    interned: bool,
) -> *mut u8 {
    canonical_singleton(_py, slot, interned, || {
        let ptr = alloc_inline_bytes(_py, bytes, kind);
        if !ptr.is_null() && matches!(kind, InlineBytesKind::String) {
            unsafe { super::layout::StringStorage::publish_ascii(ptr, bytes.is_ascii()) };
        }
        ptr
    })
}

fn canonical_latin1_char(py: &PyToken<'_>, ordinal: u8) -> *mut u8 {
    let slot = &runtime_state(py).canonical_objects.latin1_chars[usize::from(ordinal)];
    canonical_singleton(py, slot, true, || {
        molt_obj_model::text_storage::with_code_point_bytes(u32::from(ordinal), |bytes| {
            let ptr = alloc_inline_bytes(py, bytes, InlineBytesKind::String);
            if !ptr.is_null() {
                unsafe { super::layout::StringStorage::publish_ascii(ptr, ordinal.is_ascii()) };
            }
            ptr
        })
    })
}

/// Construct one character from an admitted Python code point.
pub(crate) fn alloc_character(py: &PyToken<'_>, code: u32) -> *mut u8 {
    if let Ok(ordinal) = u8::try_from(code) {
        return canonical_latin1_char(py, ordinal);
    }
    molt_obj_model::text_storage::with_code_point_bytes(code, |bytes| {
        let ptr = alloc_inline_bytes(py, bytes, InlineBytesKind::String);
        if !ptr.is_null() {
            unsafe { super::layout::StringStorage::publish_ascii(ptr, false) };
        }
        ptr
    })
}

/// CPython reuses every one-character string in U+0000..=U+00FF. A null
/// result still belongs to that domain and must not retry via another allocator.
#[inline]
fn latin1_ordinal(bytes: &[u8]) -> Option<u8> {
    match *bytes {
        [ascii @ 0..=0x7f] => Some(ascii),
        [lead @ 0xc2..=0xc3, tail @ 0x80..=0xbf] => Some(((lead & 3) << 6) | (tail & 0x3f)),
        _ => None,
    }
}

#[inline]
fn try_intern_latin1_char(py: &PyToken<'_>, bytes: &[u8]) -> Option<*mut u8> {
    latin1_ordinal(bytes).map(|ordinal| canonical_latin1_char(py, ordinal))
}

/// Lookup only. A miss never creates an interned string or changes the error
/// indicator, including during object retirement.
pub(crate) fn existing_interned_string(py: &PyToken<'_>, bytes: &[u8]) -> Option<usize> {
    let cache = &runtime_state(py).canonical_objects;
    let fixed = if bytes.is_empty() {
        Some(&cache.empty_string)
    } else {
        latin1_ordinal(bytes).map(|ordinal| &cache.latin1_chars[usize::from(ordinal)])
    };
    if let Some(slot) = fixed {
        let pointer = slot.load();
        return (!pointer.is_null()).then_some(pointer.addr());
    }
    cache
        .interned_strings
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get(bytes)
        .filter(|entry| entry.custody != InternedStringCustody::Weak)
        .map(|entry| entry.address)
}

fn promote_interned_string(py: &PyToken<'_>, entry: &mut InternedString) -> *mut u8 {
    let ptr = entry.pointer();
    if entry.custody == InternedStringCustody::Weak {
        // Only the GIL ABI admits a weak intern entry. Acquire an ordinary
        // owner first so an existing C view has RuntimeOwned custody even
        // when it was the sole owner before this promotion.
        if molt_codegen_abi::MOLT_REFCOUNT_ATOMIC {
            unreachable!("a free-threaded string cannot enter the weak intern table");
        }
        super::inc_ref_bits(py, MoltObject::from_ptr(ptr).bits());
        unsafe { (*header_from_obj_ptr(ptr)).make_immortal() };
        entry.custody = InternedStringCustody::PoolImmortal;
        publish_c_interning(ptr, CUnicodeInterning::InternedImmortal);
    }
    ptr
}

fn publish_c_interning(ptr: *mut u8, state: CUnicodeInterning) {
    if unsafe { (*header_from_obj_ptr(ptr)).has_flag(super::HEADER_FLAG_HAS_ABI_VIEW) } {
        molt_cpython_abi::bridge::GLOBAL_BRIDGE
            .set_runtime_unicode_interning(MoltObject::from_ptr(ptr).bits(), state);
    }
}

pub(crate) fn alloc_interned_string(_py: &PyToken<'_>, bytes: &[u8]) -> *mut u8 {
    if bytes.is_empty() {
        let slot = &runtime_state(_py).canonical_objects.empty_string;
        return canonical_inline_bytes(_py, slot, bytes, InlineBytesKind::String, true);
    }
    if let Some(ptr) = try_intern_latin1_char(_py, bytes) {
        return ptr;
    }
    let cache = &runtime_state(_py).canonical_objects;
    {
        let mut pool = cache
            .interned_strings
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(entry) = pool.get_mut(bytes) {
            return promote_interned_string(_py, entry);
        }
    }
    let ptr = alloc_inline_bytes_with_len(_py, bytes.len(), InlineBytesKind::String);
    if ptr.is_null() {
        return ptr;
    }
    let mut candidate = PtrDropGuard::new(_py, ptr);
    unsafe {
        std::ptr::copy_nonoverlapping(
            bytes.as_ptr(),
            super::layout::InlineBytesStorage::data(ptr),
            bytes.len(),
        );
    }
    let key = bytes.to_vec().into_boxed_slice();
    {
        let mut pool = cache
            .interned_strings
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(entry) = pool.get_mut(bytes) {
            promote_interned_string(_py, entry)
        } else {
            pool.insert(
                key,
                InternedString::new(ptr, InternedStringCustody::PoolImmortal),
            );
            unsafe { prepare_canonical_object(ptr, true) };
            candidate.release();
            ptr
        }
    }
}

/// Public interning returns an ordinary owned handle. In the GIL ABI, the
/// canonical table observes a mortal string without extending its lifetime.
/// Free-threaded interning uses exclusive immortal construction.
pub(crate) fn intern_string_owned(py: &PyToken<'_>, ptr: *mut u8) -> *mut u8 {
    let bytes =
        unsafe { std::slice::from_raw_parts(super::string_bytes(ptr), super::string_len(ptr)) };
    let header = unsafe { &*header_from_obj_ptr(ptr) };
    let result = if header.has_flag(super::HEADER_FLAG_INTERNED) {
        ptr
    } else if molt_codegen_abi::MOLT_REFCOUNT_ATOMIC
        || bytes.is_empty()
        || latin1_ordinal(bytes).is_some()
    {
        alloc_interned_string(py, bytes)
    } else {
        let cache = &runtime_state(py).canonical_objects;
        let mut pool = cache
            .interned_strings
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(entry) = pool.get(bytes) {
            entry.pointer()
        } else {
            let mut key = Vec::new();
            if pool.try_reserve(1).is_err() || key.try_reserve_exact(bytes.len()).is_err() {
                drop(pool);
                crate::record_memory_error_without_allocation(py);
                return std::ptr::null_mut();
            }
            key.extend_from_slice(bytes);
            let (custody, state) = if header.has_flag(super::HEADER_FLAG_IMMORTAL) {
                (
                    InternedStringCustody::ExternalImmortal,
                    CUnicodeInterning::InternedImmortal,
                )
            } else {
                (
                    InternedStringCustody::Weak,
                    CUnicodeInterning::InternedMortal,
                )
            };
            header.fetch_or_flags(super::HEADER_FLAG_INTERNED);
            pool.insert(key.into_boxed_slice(), InternedString::new(ptr, custody));
            publish_c_interning(ptr, state);
            ptr
        }
    };
    if !result.is_null() {
        super::inc_ref_bits(py, MoltObject::from_ptr(result).bits());
    }
    result
}

/// Terminal cleanup runs under the same GIL that guards weak intern lookup.
/// Remove the address before freeing the inline string allocation.
pub(super) fn retire_interned_string(py: &PyToken<'_>, ptr: *mut u8) {
    let bytes =
        unsafe { std::slice::from_raw_parts(super::string_bytes(ptr), super::string_len(ptr)) };
    let cache = &runtime_state(py).canonical_objects;
    let mut pool = cache
        .interned_strings
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let entry = pool
        .remove(bytes)
        .expect("interned string lost its canonical identity");
    assert_eq!(entry.address, ptr.addr());
    assert!(entry.custody == InternedStringCustody::Weak);
}

pub(crate) fn alloc_string(_py: &PyToken<'_>, bytes: &[u8]) -> *mut u8 {
    if bytes.is_empty() {
        return alloc_interned_string(_py, bytes);
    }

    // A Latin-1 character uses a dedicated slot with lock-free reads.
    if let Some(ptr) = try_intern_latin1_char(_py, bytes) {
        return ptr;
    }

    // Auto-intern ASCII identifier-like strings (e.g. attribute names, keyword
    // identifiers).  These are the most frequently allocated strings in typical
    // Python programs, and making them immortal singletons allows pointer-equality
    // comparisons instead of byte-by-byte scans.
    //
    // Fast pre-check: all bytes must be ASCII and the string must look like an
    // identifier.  We use `is_identifier_like` from string_intern which is a
    // purely byte-level check with no allocation.
    let ascii = bytes.is_ascii();
    let is_ident = ascii
        && crate::object::string_intern::is_identifier_like(
            // SAFETY: we just verified all bytes are ASCII which is a subset of UTF-8.
            unsafe { std::str::from_utf8_unchecked(bytes) },
        );
    if is_ident {
        let ptr = alloc_interned_string(_py, bytes);
        if !ptr.is_null() {
            unsafe { super::layout::StringStorage::publish_ascii(ptr, true) };
        }
        return ptr;
    }

    let ptr = alloc_inline_bytes_with_len(_py, bytes.len(), InlineBytesKind::String);
    if ptr.is_null() {
        return ptr;
    }
    unsafe {
        let data_ptr = super::layout::InlineBytesStorage::data(ptr);
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), data_ptr, bytes.len());
        super::layout::StringStorage::publish_ascii(ptr, ascii);
    }
    ptr
}

/// Allocate a string as CPython's non-interned constructors do
/// (`PyUnicode_DecodeUTF8`, `PyUnicode_FromKindAndData`): a fresh object,
/// except the empty string and statically interned Latin-1 characters. Unlike
/// `alloc_string` it never auto-interns an identifier-like string, so a
/// decoded value keeps CPython's interned state (marshal's non-interned tags).
pub(crate) fn alloc_string_uninterned(_py: &PyToken<'_>, bytes: &[u8]) -> *mut u8 {
    if bytes.is_empty() {
        return alloc_string(_py, bytes);
    }
    if let Some(ptr) = try_intern_latin1_char(_py, bytes) {
        return ptr;
    }
    alloc_string_nointern(_py, bytes)
}

/// Allocate a string without any interning/caching lookups.
///
/// This is the fast path for string method results (upper, lower, strip, etc.)
/// where we know the result is a freshly-computed string that is unlikely to
/// benefit from interning (it's typically discarded immediately). Skips the
/// ASCII check, identifier check, and intern pool lock that `alloc_string`
/// performs on every call.
pub(crate) fn alloc_string_nointern(_py: &PyToken<'_>, bytes: &[u8]) -> *mut u8 {
    if bytes.is_empty() {
        return alloc_string(_py, bytes);
    }
    let ptr = alloc_inline_bytes_with_len(_py, bytes.len(), InlineBytesKind::String);
    if ptr.is_null() {
        return ptr;
    }
    unsafe {
        let data_ptr = super::layout::InlineBytesStorage::data(ptr);
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), data_ptr, bytes.len());
    }
    ptr
}

fn alloc_inline_bytes(_py: &PyToken<'_>, bytes: &[u8], kind: InlineBytesKind) -> *mut u8 {
    let ptr = alloc_inline_bytes_with_len(_py, bytes.len(), kind);
    if ptr.is_null() {
        return ptr;
    }
    unsafe {
        let data_ptr = super::layout::InlineBytesStorage::data(ptr);
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), data_ptr, bytes.len());
    }
    ptr
}

pub(crate) fn alloc_bytes(_py: &PyToken<'_>, bytes: &[u8]) -> *mut u8 {
    if bytes.is_empty() {
        let slot = &runtime_state(_py).canonical_objects.empty_bytes;
        return canonical_inline_bytes(_py, slot, bytes, InlineBytesKind::Bytes, false);
    }
    alloc_inline_bytes(_py, bytes, InlineBytesKind::Bytes)
}

pub(crate) fn canonical_bytes_character(py: &PyToken<'_>, byte: u8) -> *mut u8 {
    let slot = &runtime_state(py).canonical_objects.byte_singletons[usize::from(byte)];
    canonical_inline_bytes(py, slot, &[byte], InlineBytesKind::Bytes, false)
}

pub(crate) fn clear_builder_singletons(_py: &PyToken<'_>, state: &crate::RuntimeState) {
    crate::gil_assert();
    let cache = &state.canonical_objects;
    let init = cache
        .singleton_init
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let singleton_slots = [
        &cache.empty_tuple,
        &cache.empty_string,
        &cache.empty_bytes,
        &cache.missing,
        &cache.not_implemented,
        &cache.ellipsis,
    ];
    let singleton_ptrs = singleton_slots.map(SingletonSlot::take);
    let latin1_ptrs = cache.latin1_chars.each_ref().map(SingletonSlot::take);
    let byte_ptrs = cache.byte_singletons.each_ref().map(SingletonSlot::take);
    let mut pool = cache
        .interned_strings
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let interned = std::mem::take(&mut *pool);
    drop(pool);
    drop(init);

    // The intern pool admits nonempty strings outside the fixed Latin-1 slots.
    // The fixed values and characters own their objects. The intern pool
    // releases only the immortals for which it owns shutdown custody.
    #[cfg(debug_assertions)]
    {
        let singleton_ptrs: Vec<_> = singleton_ptrs
            .into_iter()
            .chain(latin1_ptrs)
            .chain(byte_ptrs)
            .collect();
        for (index, &ptr) in singleton_ptrs.iter().enumerate() {
            if !ptr.is_null() {
                assert!(!singleton_ptrs[index + 1..].contains(&ptr));
                assert!(!interned.values().any(|entry| entry.address == ptr.addr()));
            }
        }
    }
    for entry in interned
        .values()
        .filter(|entry| entry.custody != InternedStringCustody::PoolImmortal)
    {
        let ptr = entry.pointer();
        unsafe { (*header_from_obj_ptr(ptr)).fetch_and_flags(!super::HEADER_FLAG_INTERNED) };
        publish_c_interning(ptr, CUnicodeInterning::NotInterned);
    }
    let owned_interned = interned
        .into_values()
        .filter(|entry| entry.custody == InternedStringCustody::PoolImmortal)
        .map(InternedString::pointer);
    for ptr in singleton_ptrs
        .into_iter()
        .chain(latin1_ptrs)
        .chain(byte_ptrs)
        .chain(owned_interned)
    {
        if !ptr.is_null() {
            crate::object::release_shutdown_owned_bits(_py, MoltObject::from_ptr(ptr).bits());
        }
    }
}

pub(crate) fn alloc_bytearray(_py: &PyToken<'_>, bytes: &[u8]) -> *mut u8 {
    let cap = if bytes.len() <= MAX_SMALL_LIST {
        MAX_SMALL_LIST
    } else {
        bytes.len()
    };
    alloc_bytearray_with_capacity(_py, bytes, cap)
}

/// Constructor-owned native payloads share their ordinary backing transaction;
/// only heap subtypes acquire the sealed extension, dictionary and class edge.
pub(crate) unsafe fn alloc_native_set(
    py: &PyToken<'_>,
    class: u64,
    kind: super::native_instance::NativePayload,
    source: Option<*mut u8>,
) -> *mut u8 {
    assert!(matches!(
        kind,
        super::native_instance::NativePayload::Set
            | super::native_instance::NativePayload::Frozenset
    ));
    let ptr = alloc_hash_aggregate_for_class_unpublished(
        py,
        TableSize::Hint(0),
        kind.type_id(),
        Some(class),
    );
    if !ptr.is_null()
        && let Some(source) = source
        && !unsafe { super::ops::set_copy_into_empty(py, source, ptr) }
    {
        dec_ref_bits(py, MoltObject::from_ptr(ptr).bits());
        return std::ptr::null_mut();
    }
    unsafe { super::native_instance::publish(py, ptr, class) }
}

pub(crate) unsafe fn alloc_native_bytearray(py: &PyToken<'_>, class: u64) -> *mut u8 {
    let ptr = unsafe {
        super::native_instance::alloc_unpublished(
            py,
            class,
            super::native_instance::NativePayload::Bytearray,
            0,
        )
    };
    if ptr.is_null() {
        return ptr;
    }
    let Some(backing) = super::buffer_exports::bytearray_backing_from_slice(&[], 0) else {
        record_memory_error_without_allocation(py);
        dec_ref_bits(py, MoltObject::from_ptr(ptr).bits());
        return std::ptr::null_mut();
    };
    unsafe {
        super::layout::ByteArrayPayload::write(ptr, backing);
        super::native_instance::publish(py, ptr, class)
    }
}

pub(crate) unsafe fn alloc_native_inline_bytes(
    py: &PyToken<'_>,
    class: u64,
    kind: super::native_instance::NativePayload,
    bytes: &[u8],
) -> *mut u8 {
    assert!(matches!(
        kind,
        super::native_instance::NativePayload::String
            | super::native_instance::NativePayload::Bytes
    ));
    let ptr = unsafe { super::native_instance::alloc_unpublished(py, class, kind, bytes.len()) };
    if !ptr.is_null() {
        unsafe {
            std::ptr::copy_nonoverlapping(
                bytes.as_ptr(),
                super::layout::InlineBytesStorage::data(ptr),
                bytes.len(),
            );
            super::layout::set_inline_bytes_len(ptr, bytes.len());
        }
    }
    unsafe { super::native_instance::publish(py, ptr, class) }
}

pub(crate) fn alloc_bytearray_with_capacity(
    _py: &PyToken<'_>,
    bytes: &[u8],
    capacity: usize,
) -> *mut u8 {
    let cap = capacity.max(bytes.len());
    let total =
        std::mem::size_of::<MoltHeader>() + std::mem::size_of::<super::layout::ByteArrayPayload>();
    let ptr = alloc_object(_py, total, TYPE_ID_BYTEARRAY);
    if ptr.is_null() {
        return ptr;
    }
    unsafe {
        let Some(backing) = super::buffer_exports::bytearray_backing_from_slice(bytes, cap) else {
            record_memory_error_without_allocation(_py);
            dec_ref_bits(_py, MoltObject::from_ptr(ptr).bits());
            return std::ptr::null_mut();
        };
        super::layout::ByteArrayPayload::write(ptr, backing);
    }
    ptr
}

pub(crate) fn alloc_bytearray_with_len(_py: &PyToken<'_>, len: usize) -> *mut u8 {
    let total =
        std::mem::size_of::<MoltHeader>() + std::mem::size_of::<super::layout::ByteArrayPayload>();
    let ptr = alloc_object(_py, total, TYPE_ID_BYTEARRAY);
    if ptr.is_null() {
        return ptr;
    }
    unsafe {
        let Some(backing) = super::buffer_exports::bytearray_backing_zeroed(len) else {
            record_memory_error_without_allocation(_py);
            dec_ref_bits(_py, MoltObject::from_ptr(ptr).bits());
            return std::ptr::null_mut();
        };
        super::layout::ByteArrayPayload::write(ptr, backing);
    }
    ptr
}

enum PinnedMemoryViewOwner<'a, 'py> {
    Export(super::buffer_exports::ScopedBufferExport<'a, 'py>),
    CallbackRoot(molt_runtime_core::OwnedRuntimeValue<'a>),
}

impl PinnedMemoryViewOwner<'_, '_> {
    fn into_owner(self) -> u64 {
        match self {
            Self::Export(owner) => owner.into_owner(),
            Self::CallbackRoot(owner) => owner.into_bits(),
        }
    }
}

/// Own the descriptor edges and counted export before callbacks or allocation.
/// Geometry may change while pinned; ownership can only transfer into a view.
pub(crate) struct PinnedMemoryViewStorage<'a, 'py> {
    py: &'a PyToken<'py>,
    storage: crate::object::memoryview::TypedStridedStorage,
    base_guard: PtrDropGuard<'a>,
    format_guard: PtrDropGuard<'a>,
    owner: Option<PinnedMemoryViewOwner<'a, 'py>>,
}

impl<'a, 'py> PinnedMemoryViewStorage<'a, 'py> {
    pub(crate) fn new(
        py: &'a PyToken<'py>,
        storage: crate::object::memoryview::TypedStridedStorage,
    ) -> Result<Self, ()> {
        if storage.format_bits == 0
            || (storage.base_bits == 0 && storage.data.is_null() && storage.span_len != 0)
        {
            memoryview_construction_failure(
                py,
                BuiltinExc::BufferError,
                "invalid memoryview storage",
            );
            return Err(());
        }
        inc_ref_bits(py, storage.base_bits);
        let base_guard = PtrDropGuard::new(
            py,
            obj_from_bits(storage.base_bits)
                .as_ptr()
                .unwrap_or(std::ptr::null_mut()),
        );
        inc_ref_bits(py, storage.format_bits);
        let format_guard = PtrDropGuard::preserving(
            py,
            obj_from_bits(storage.format_bits)
                .as_ptr()
                .unwrap_or(std::ptr::null_mut()),
        );
        let owner = if storage.kind.scope() == super::MemoryViewScope::Derived {
            PinnedMemoryViewOwner::CallbackRoot(molt_runtime_core::OwnedRuntimeValue::retain(
                py.core_token(),
                storage.owner_bits,
            ))
        } else {
            PinnedMemoryViewOwner::Export(super::buffer_exports::ScopedBufferExport::new(
                py,
                storage.owner_bits,
            )?)
        };
        Ok(Self {
            py,
            storage,
            base_guard,
            format_guard,
            owner: Some(owner),
        })
    }

    pub(crate) fn storage(&self) -> &crate::object::memoryview::TypedStridedStorage {
        &self.storage
    }

    /// Derive geometry through the shared checked storage authority.
    pub(crate) fn slice_first_axis(
        &mut self,
        start: isize,
        stop: isize,
        step: isize,
    ) -> Option<()> {
        self.storage.slice_first_axis(self.py, start, stop, step)
    }

    pub(crate) fn allocate(mut self) -> *mut u8 {
        let py = self.py;
        let storage = &mut self.storage;
        let invalid = || {
            memoryview_construction_failure(
                py,
                BuiltinExc::BufferError,
                "invalid memoryview storage",
            )
        };
        let data = unsafe {
            if !storage.data.is_null() {
                storage.data
            } else if storage.base_bits == 0 && storage.span_len == 0 {
                std::ptr::NonNull::<u8>::dangling().as_ptr()
            } else {
                let Some(base_ptr) = obj_from_bits(storage.base_bits).as_ptr() else {
                    return invalid();
                };
                let Some(base_slice) = bytes_like_slice_raw(base_ptr) else {
                    return invalid();
                };
                if !storage.fits_in_base_len(base_slice.len()) || storage.offset < 0 {
                    return invalid();
                }
                base_slice.as_ptr().add(storage.offset as usize).cast_mut()
            }
        };
        if !storage.data.is_null() && storage.base_bits != 0 {
            let base = obj_from_bits(storage.base_bits);
            if let Some(base_ptr) = base.as_ptr()
                && let Some(base_slice) = unsafe { bytes_like_slice_raw(base_ptr) }
                && !storage.fits_in_base_len(base_slice.len())
            {
                return invalid();
            }
        }
        let total = std::mem::size_of::<MoltHeader>() + std::mem::size_of::<MemoryView>();
        let ptr = super::alloc_object_zeroed_unpublished_with_aux(
            py,
            total,
            TYPE_ID_MEMORYVIEW,
            ObjectAuxPreselection::Default,
        );
        if ptr.is_null() {
            return ptr;
        }
        unsafe {
            let view = memoryview_ptr(ptr);
            view.write(MemoryView {
                owner_bits: 0,
                base_bits: 0,
                data,
                offset: storage.offset,
                len: storage.memoryview_len_field(),
                itemsize: storage.itemsize,
                stride: storage.memoryview_stride_field(),
                readonly: storage.readonly,
                ndim: storage.shape.len() as u8,
                released: false,
                kind: storage.kind,
                _pad: MemoryView::EMPTY_PADDING,
                format_bits: 0,
                shape_ptr: std::ptr::null_mut(),
                strides_ptr: std::ptr::null_mut(),
                exports: super::buffer_exports::BufferExports::new(),
                native_lease: None,
            });
            let Some(shape_ptr) = crate::object::backing::tracked_vec_box_from_slice(
                storage.shape.as_slice(),
                storage.shape.len(),
            ) else {
                record_memory_error_without_allocation(py);
                dec_ref_bits(py, MoltObject::from_ptr(ptr).bits());
                return std::ptr::null_mut();
            };
            (*view).shape_ptr = shape_ptr;
            let Some(strides_ptr) = crate::object::backing::tracked_vec_box_from_slice(
                storage.strides.as_slice(),
                storage.strides.len(),
            ) else {
                record_memory_error_without_allocation(py);
                dec_ref_bits(py, MoltObject::from_ptr(ptr).bits());
                return std::ptr::null_mut();
            };
            (*view).strides_ptr = strides_ptr;
            (*view).format_bits = storage.format_bits;
            (*view).native_lease = storage.native_lease.take();
        }
        self.format_guard.release();
        // Transfer the single pre-acquired export only after initialization.
        let owner = self
            .owner
            .take()
            .expect("pinned memoryview owner")
            .into_owner();
        unsafe {
            (*memoryview_ptr(ptr)).owner_bits = owner;
            (*memoryview_ptr(ptr)).base_bits = storage.base_bits;
            super::gc::gc_publish_initialized(py, ptr);
        }
        self.base_guard.release();
        if storage.base_bits != 0 && storage.base_bits == owner {
            // The initialized view now owns the same object through its export.
            // Dropping this redundant strong edge cannot run a finalizer.
            dec_ref_bits(py, storage.base_bits);
        }
        ptr
    }
}

impl Drop for PinnedMemoryViewStorage<'_, '_> {
    fn drop(&mut self) {
        // Retire the counted export before the descriptor fields, preserving
        // ordinary native release visibility even when slicing failed.
        drop(self.owner.take());
    }
}

fn memoryview_construction_failure(
    py: &PyToken<'_>,
    kind: crate::BuiltinExc,
    message: &str,
) -> *mut u8 {
    if !crate::exception_pending(py) {
        let _ = crate::raise_exception::<u64>(py, kind, message);
    }
    std::ptr::null_mut()
}

pub(crate) fn alloc_memoryview_from_storage(
    py: &PyToken<'_>,
    storage: crate::object::memoryview::TypedStridedStorage,
) -> *mut u8 {
    match PinnedMemoryViewStorage::new(py, storage) {
        Ok(pinned) => pinned.allocate(),
        Err(()) => std::ptr::null_mut(),
    }
}

#[cfg(test)]
mod sequence_builder_tests {
    use super::*;
    use crate::resource::{LimitedTracker, ResourceLimits, set_tracker};

    fn deny_allocations() -> crate::test_support::UnlimitedTrackerRestore {
        set_tracker(Box::new(LimitedTracker::new(&ResourceLimits {
            max_memory: Some(0),
            max_allocations: Some(0),
            ..Default::default()
        })));
        crate::test_support::restore_unlimited_tracker_on_drop()
    }

    fn refs(bits: u64) -> u32 {
        unsafe { (*header_from_obj_ptr(ptr_from_bits(bits))).ref_count_snapshot() }
    }

    #[test]
    fn native_prefix_construction_commits_namespace_and_rolls_back_every_owner() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            let classes = builtin_classes(py);
            let name = bits_from_ptr(alloc_string(py, b"NamespaceWithSlot"));
            let subtype = crate::molt_class_new_attached_body(py, name);
            dec_ref_bits(py, name);
            crate::molt_class_set_base_attached_body(py, subtype, classes.module);
            let field = bits_from_ptr(alloc_string(py, b"field"));
            let slots = bits_from_ptr(alloc_tuple(py, &[field]));
            let key = dynamic_attr_name_bits(py, b"__slots__").unwrap();
            crate::molt_set_attr_name_attached_body(py, subtype, key, slots);
            for bits in [key, slots, field] {
                dec_ref_bits(py, bits);
            }
            assert!(!exception_pending(py));

            for class in [
                classes.module,
                subtype,
                classes.list,
                classes.property,
                classes.classmethod,
                classes.staticmethod,
            ] {
                let class_ptr = ptr_from_bits(class);
                assert!(unsafe { crate::object::class_finish_definition(py, class_ptr) }.is_ok());
                let size =
                    unsafe { crate::object::layout::class_cached_layout_size(class_ptr) }.unwrap();
                let construct = || alloc_class_instance(py, size, class);
                // Warm singleton/layout and terminal cleanup resources before
                // denying each successive allocation in this transaction.
                let warm = construct();
                assert!(!obj_from_bits(warm).is_none());
                dec_ref_bits(py, warm);
                let baseline = refs(class);
                let mut succeeded = false;
                for limit in 0..=12 {
                    set_tracker(Box::new(LimitedTracker::new(&ResourceLimits {
                        max_allocations: Some(limit + 1),
                        ..Default::default()
                    })));
                    let budget = crate::test_support::restore_unlimited_tracker_on_drop();
                    let sentinel = crate::object::backing::tracked_vec_box_with_capacity::<u64>(0)
                        .expect("one reserved sentinel allocation");
                    let value = construct();
                    if let Some(ptr) = obj_from_bits(value).as_ptr() {
                        assert!(!exception_pending(py));
                        assert_eq!(unsafe { crate::object::object_class_bits(ptr) }, class);
                        if unsafe { object_type_id(ptr) } == TYPE_ID_MODULE {
                            let dictionary = unsafe { instance_dict_bits(ptr) };
                            assert_ne!(
                                dictionary, 0,
                                "ModuleType.__new__ must own its empty namespace"
                            );
                            assert_eq!(
                                unsafe { object_type_id(ptr_from_bits(dictionary)) },
                                TYPE_ID_DICT
                            );
                            assert_eq!(refs(dictionary), 1);
                            let mut edges = Vec::new();
                            unsafe {
                                crate::object::heap_lifecycle::visit_owned_edges(
                                    py,
                                    ptr,
                                    &mut |edge| edges.push(edge),
                                );
                            }
                            assert_eq!(
                                edges
                                    .iter()
                                    .filter(|&&edge| edge == ptr_from_bits(dictionary))
                                    .count(),
                                1
                            );
                            inc_ref_bits(py, dictionary);
                            dec_ref_bits(py, value);
                            assert_eq!(
                                refs(dictionary),
                                1,
                                "terminal cleanup must release the namespace"
                            );
                            dec_ref_bits(py, dictionary);
                        } else {
                            dec_ref_bits(py, value);
                        }
                        succeeded = true;
                    } else {
                        assert!(
                            exception_pending(py),
                            "allocation denial must report MemoryError"
                        );
                    }
                    assert_eq!(
                        refs(class),
                        baseline,
                        "class ownership must balance on every exit"
                    );
                    crate::resource::with_tracker(|tracker| {
                        for _ in 0..limit {
                            assert!(
                                tracker.on_allocate(1).is_ok(),
                                "construction or rollback leaked an allocation"
                            );
                        }
                        assert!(
                            tracker.on_allocate(1).is_err(),
                            "cleanup stole another owner's allocation"
                        );
                        for _ in 0..limit {
                            tracker.on_free(1);
                        }
                    });
                    unsafe { drop(crate::object::backing::tracked_vec_box_from_raw(sentinel)) };
                    drop(budget);
                    clear_exception(py);
                    if succeeded {
                        break;
                    }
                }
                assert!(
                    succeeded,
                    "native construction never completed under bounded admission"
                );
            }
            dec_ref_bits(py, subtype);
        });
    }

    #[test]
    fn raw_object_allocators_share_nonallocating_failure_custody() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            for mode in 0..3 {
                let allocate = |size| match mode {
                    0 => alloc_object(py, size, TYPE_ID_OBJECT),
                    1 => crate::object::alloc_object_zeroed_with_aux(
                        py,
                        size,
                        TYPE_ID_OBJECT,
                        ObjectAuxPreselection::Default,
                    ),
                    _ => crate::object::alloc_object_zeroed_unpublished_with_aux(
                        py,
                        size,
                        TYPE_ID_OBJECT,
                        ObjectAuxPreselection::Default,
                    ),
                };
                for size in [0, usize::MAX, std::mem::size_of::<MoltHeader>() + 8] {
                    let budget = deny_allocations();
                    assert!(allocate(size).is_null());
                    assert!(exception_pending(py), "mode={mode}, size={size}");
                    crate::test_support::assert_and_clear_emergency_memory_error(py);
                    drop(budget);
                    let _ =
                        raise_exception::<u64>(py, BuiltinExc::ValueError, "keep the caller error");
                    let pending =
                        crate::builtins::exceptions::molt_exception_last_pending_attached_body(py);
                    let budget = deny_allocations();
                    assert!(allocate(size).is_null());
                    assert_ne!(crate::exception_last_bits_noinc(py), Some(pending));
                    assert_eq!(
                        refs(pending),
                        1,
                        "allocation failure retires the prior indicator"
                    );
                    crate::test_support::assert_and_clear_emergency_memory_error(py);
                    drop(budget);
                    dec_ref_bits(py, pending);
                }
            }
        });
    }

    /// Net reservations a tracker has admitted and not yet released.
    #[derive(Clone, Copy, Default)]
    struct ReservationLedger {
        attempts: usize,
        allocations: i64,
        bytes: i64,
    }

    /// Deny the `denied`th reservation, an allocation or a growth alike, and
    /// keep the net of every admitted reservation in `ledger`.
    struct DenyReservation {
        ledger: std::rc::Rc<std::cell::Cell<ReservationLedger>>,
        denied: usize,
    }

    impl DenyReservation {
        fn reserve(
            &mut self,
            allocations: i64,
            bytes: usize,
        ) -> Result<(), crate::resource::ResourceError> {
            let mut ledger = self.ledger.get();
            ledger.attempts += 1;
            if ledger.attempts == self.denied {
                self.ledger.set(ledger);
                return Err(crate::resource::ResourceError::Allocation {
                    count: ledger.attempts,
                    limit: ledger.attempts - 1,
                });
            }
            ledger.allocations += allocations;
            ledger.bytes += bytes as i64;
            self.ledger.set(ledger);
            Ok(())
        }

        fn release(&mut self, allocations: i64, bytes: usize) {
            let mut ledger = self.ledger.get();
            ledger.allocations -= allocations;
            ledger.bytes -= bytes as i64;
            self.ledger.set(ledger);
        }
    }

    impl crate::resource::ResourceTracker for DenyReservation {
        fn on_allocate(&mut self, size: usize) -> Result<(), crate::resource::ResourceError> {
            self.reserve(1, size)
        }
        fn on_free(&mut self, size: usize) {
            self.release(1, size);
        }
        fn on_grow(&mut self, size: usize) -> Result<(), crate::resource::ResourceError> {
            self.reserve(0, size)
        }
        fn on_shrink(&mut self, size: usize) {
            self.release(0, size);
        }
        fn check_time(&mut self) -> Result<(), crate::resource::ResourceError> {
            Ok(())
        }
        fn check_recursion_depth(
            &mut self,
            _depth: usize,
        ) -> Result<(), crate::resource::ResourceError> {
            Ok(())
        }
        fn check_operation_size(
            &mut self,
            _operation: &crate::resource::OperationEstimate,
        ) -> Result<(), crate::resource::ResourceError> {
            Ok(())
        }
    }

    #[test]
    fn hash_storage_failure_rolls_back_every_allocation_and_borrowed_edge() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            let item = bits_from_ptr(alloc_string(py, b"hash-storage-borrowed-owner"));
            let baseline = refs(item);
            for type_id in [TYPE_ID_DICT, TYPE_ID_SET, TYPE_ID_FROZENSET] {
                for populated in [false, true] {
                    let construct = || {
                        if type_id == TYPE_ID_DICT {
                            let pairs = [MoltObject::from_int(1).bits(), item];
                            alloc_dict_with_capacity_and_pairs(
                                py,
                                7,
                                if populated { &pairs } else { &[] },
                            )
                        } else {
                            let entries = [item];
                            alloc_set_like_with_capacity_and_entries(
                                py,
                                7,
                                if populated { &entries } else { &[] },
                                type_id,
                            )
                        }
                    };
                    // Warm runtime metadata/hash caches before deterministic denial.
                    let warm = construct();
                    assert!(!warm.is_null());
                    dec_ref_bits(py, bits_from_ptr(warm));
                    let mut failures = 0;
                    let mut completed = false;
                    for denied in 1..=8 {
                        let ledger =
                            std::rc::Rc::new(std::cell::Cell::new(ReservationLedger::default()));
                        set_tracker(Box::new(DenyReservation {
                            ledger: ledger.clone(),
                            denied,
                        }));
                        let budget = crate::test_support::restore_unlimited_tracker_on_drop();
                        let ptr = construct();
                        if ptr.is_null() {
                            failures += 1;
                            assert!(exception_pending(py), "type={type_id}, denied={denied}");
                            assert_eq!(refs(item), baseline);
                            // Every admitted object and buffer charge is gone,
                            // and rollback releases nothing it did not take.
                            let ledger = ledger.get();
                            assert_eq!(
                                (ledger.allocations, ledger.bytes),
                                (0, 0),
                                "type={type_id}, denied={denied}: rollback left charges"
                            );
                        } else {
                            assert!(!exception_pending(py));
                            assert!(unsafe { (*header_from_obj_ptr(ptr)).gc_is_published() });
                            assert_eq!(refs(item), baseline + u32::from(populated));
                            dec_ref_bits(py, bits_from_ptr(ptr));
                            assert_eq!(refs(item), baseline);
                            completed = true;
                        }
                        drop(budget);
                        clear_exception(py);
                        if completed {
                            break;
                        }
                    }
                    assert!(completed, "bounded admission never succeeded for {type_id}");
                    // A dict reserves its one keys block, then its object; a
                    // set reserves its object and two boxed owners.
                    let reservations = if type_id == TYPE_ID_DICT { 2 } else { 3 };
                    assert!(
                        failures >= reservations,
                        "type={type_id}: must deny every storage reservation"
                    );
                }
            }
            dec_ref_bits(py, item);
        });
    }

    #[test]
    fn hash_storage_success_preserves_prior_error_and_failure_replaces_it() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            let item = bits_from_ptr(alloc_string(py, b"prior-error-hash-owner"));
            let _item_owner = crate::builtins::exceptions::ExceptionValue::adopt(py, item);
            let baseline = refs(item);
            for type_id in [TYPE_ID_DICT, TYPE_ID_SET, TYPE_ID_FROZENSET] {
                let construct = || {
                    if type_id == TYPE_ID_DICT {
                        alloc_dict_with_pairs(py, &[item, item])
                    } else {
                        alloc_set_like_with_entries(py, &[item, item], type_id)
                    }
                };
                let warm = construct();
                assert!(!warm.is_null());
                dec_ref_bits(py, bits_from_ptr(warm));
                raise_exception::<()>(
                    py,
                    BuiltinExc::LookupError,
                    "admitted allocation caller error",
                );
                let original = crate::builtins::exceptions::ExceptionValue::adopt(
                    py,
                    crate::builtins::exceptions::molt_exception_last_pending_attached_body(py),
                );
                let ptr = construct();
                assert!(!ptr.is_null(), "type={type_id}");
                let result =
                    crate::builtins::exceptions::ExceptionValue::adopt(py, bits_from_ptr(ptr));
                assert!(unsafe { (*header_from_obj_ptr(ptr)).gc_is_published() });
                assert_eq!(
                    refs(item),
                    baseline + if type_id == TYPE_ID_DICT { 2 } else { 1 }
                );
                let observed = crate::builtins::exceptions::ExceptionValue::adopt(
                    py,
                    crate::builtins::exceptions::molt_exception_last_pending_attached_body(py),
                );
                assert_eq!(observed.bits(), original.bits());
                drop(observed);
                drop(result);
                assert_eq!(refs(item), baseline);
                let budget = deny_allocations();
                assert!(
                    construct().is_null(),
                    "actual allocation denial still fails"
                );
                assert_eq!(refs(item), baseline);
                assert_ne!(crate::exception_last_bits_noinc(py), Some(original.bits()));
                assert_eq!(
                    refs(original.bits()),
                    1,
                    "only the fixture retains the displaced error"
                );
                crate::test_support::assert_and_clear_emergency_memory_error(py);
                drop(budget);
            }
        });
    }

    #[test]
    fn set_storage_capacity_overflow_replaces_prior_error_without_allocation() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            for type_id in [TYPE_ID_SET, TYPE_ID_FROZENSET] {
                for capacity in [usize::MAX, usize::MAX / 2] {
                    assert!(alloc_hash_aggregate_unpublished(py, capacity, type_id).is_null());
                    crate::test_support::assert_and_clear_emergency_memory_error(py);
                    let _ = raise_exception::<u64>(
                        py,
                        BuiltinExc::ValueError,
                        "original allocation caller error",
                    );
                    let pending =
                        crate::builtins::exceptions::molt_exception_last_pending_attached_body(py);
                    let budget = deny_allocations();
                    assert!(alloc_hash_aggregate_unpublished(py, capacity, type_id).is_null());
                    assert_ne!(crate::exception_last_bits_noinc(py), Some(pending));
                    assert_eq!(
                        refs(pending),
                        1,
                        "extent failure retires the prior indicator"
                    );
                    crate::test_support::assert_and_clear_emergency_memory_error(py);
                    drop(budget);
                    dec_ref_bits(py, pending);
                }
            }
        });
    }

    #[test]
    fn dictionary_presize_is_bounded_and_allocation_failure_preserves_edge_custody() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            // Literal CPython _PyDict_NewPresized boundaries; hints do not
            // represent populated rows or bypass accounted allocation.
            for (hint, capacity, usable) in [
                (0, 0, 0),
                (1, 0, 0),
                (5, 0, 0),
                (6, 16, 10),
                (10, 16, 10),
                (11, 32, 21),
                (usize::MAX, 131_072, 87_381),
            ] {
                let ptr = alloc_hash_aggregate_unpublished(py, hint, TYPE_ID_DICT);
                assert!(!ptr.is_null());
                unsafe {
                    assert_eq!(dict_table_slots(ptr), capacity);
                    assert_eq!((*dict_storage_ptr(ptr)).usable, usable);
                    assert_eq!((*dict_storage_ptr(ptr)).kind, DictKeyKind::Unicode);
                    assert_eq!(dict_len(ptr), 0);
                    assert!(dict_entries(ptr).is_empty());
                }
                dec_ref_bits(py, bits_from_ptr(ptr));
                assert!(!exception_pending(py));
            }
            raise_exception::<()>(py, BuiltinExc::ValueError, "original presize caller error");
            let pending =
                crate::builtins::exceptions::molt_exception_last_pending_attached_body(py);
            let budget = deny_allocations();
            assert!(alloc_hash_aggregate_unpublished(py, usize::MAX, TYPE_ID_DICT).is_null());
            assert_ne!(crate::exception_last_bits_noinc(py), Some(pending));
            assert_eq!(refs(pending), 1);
            crate::test_support::assert_and_clear_emergency_memory_error(py);
            drop(budget);
            dec_ref_bits(py, pending);
        });
    }

    #[cfg(unix)]
    #[test]
    fn dictionary_literal_growth_uses_the_fixed_allocation_policy() {
        use std::os::unix::process::ExitStatusExt as _;

        const CHILD: &str = "HF682_FIXED_DICT_GROWTH_CHILD";
        let child = std::env::var_os(CHILD).is_some();
        {
            let _guard = crate::test_support::RuntimeTestTransaction::new();
            crate::with_gil_entry_nopanic!(py, {
                // An empty backing table reaches the same insertion reserve
                // as a large literal that exhausted its capped presize.
                let ptr = alloc_hash_aggregate_unpublished(py, 0, TYPE_ID_DICT);
                assert!(!ptr.is_null());
                unsafe { (*dict_storage_ptr(ptr)).kind = DictKeyKind::General };
                let pairs = [MoltObject::from_int(1).bits(), MoltObject::none().bits()];
                let allocation = if child {
                    DictAllocationFailure::FixedLiteral(1)
                } else {
                    DictAllocationFailure::Fallible
                };
                let budget = deny_allocations();
                let result = unsafe {
                    fill_fresh_dict(py, ptr, false, DictItems::Interleaved(&pairs), allocation)
                };
                assert!(!child, "a fixed allocation returned to its caller");
                assert!(result.is_null());
                crate::test_support::assert_and_clear_emergency_memory_error(py);
                drop(budget);
            });
        }

        let (_, module) = module_path!()
            .split_once("::")
            .expect("runtime test module");
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                &format!("{module}::dictionary_literal_growth_uses_the_fixed_allocation_policy"),
                "--nocapture",
            ])
            .env(CHILD, "1")
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.signal(), Some(libc::SIGABRT), "{stderr}");
        assert!(
            stderr.contains("molt: fatal error: out of memory allocating a dict of 1 items"),
            "{stderr}"
        );
    }

    #[test]
    fn direct_hash_aggregate_abort_releases_only_admitted_borrowed_edges() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            for dict in [false, true] {
                let item = bits_from_ptr(alloc_string(py, b"aggregate-borrowed-owner"));
                let baseline = refs(item);
                let invalid = bits_from_ptr(alloc_list(py, &[]));
                let aggregate = if dict {
                    molt_dict_new_attached_body(py, 2)
                } else {
                    molt_set_new_attached_body(py, 2)
                };
                assert!(!obj_from_bits(aggregate).is_none());
                if dict {
                    molt_dict_set_attached_body(
                        py,
                        aggregate,
                        MoltObject::from_int(1).bits(),
                        item,
                    );
                    molt_dict_set_attached_body(
                        py,
                        aggregate,
                        MoltObject::from_int(2).bits(),
                        item,
                    );
                    assert_eq!(refs(item), baseline + 2);
                    molt_dict_set_attached_body(py, aggregate, invalid, item);
                } else {
                    molt_set_add_attached_body(py, aggregate, item);
                    molt_set_add_attached_body(py, aggregate, item);
                    assert_eq!(refs(item), baseline + 1);
                    molt_set_add_attached_body(py, aggregate, invalid);
                }
                assert!(exception_pending(py));
                dec_ref_bits(py, aggregate);
                assert_eq!(refs(item), baseline, "only admitted edges were retained");
                assert_eq!(
                    refs(invalid),
                    1,
                    "failed hashing never acquired the operand"
                );
                clear_exception(py);
                dec_ref_bits(py, invalid);
                dec_ref_bits(py, item);
            }
        });
    }

    #[test]
    fn dict_conversion_failure_releases_partial_aggregate_edges() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            for malformed_pair in [false, true] {
                let item = bits_from_ptr(alloc_string(py, b"dict-conversion-borrowed-owner"));
                let invalid = bits_from_ptr(alloc_list(py, &[]));
                let first = bits_from_ptr(alloc_tuple(py, &[MoltObject::from_int(1).bits(), item]));
                let second_items = [invalid, item];
                let second = bits_from_ptr(alloc_tuple(
                    py,
                    if malformed_pair {
                        &second_items[1..]
                    } else {
                        &second_items
                    },
                ));
                let source = bits_from_ptr(alloc_list(py, &[first, second]));
                let baseline = refs(item);
                let result = molt_dict_from_obj_attached_body(py, source);
                assert!(obj_from_bits(result).is_none());
                assert!(exception_pending(py));
                assert_eq!(
                    refs(item),
                    baseline,
                    "partial dict must release every admitted edge"
                );
                clear_exception(py);
                dec_ref_bits(py, source);
                dec_ref_bits(py, second);
                dec_ref_bits(py, first);
                dec_ref_bits(py, invalid);
                dec_ref_bits(py, item);
            }
        });
    }

    #[test]
    fn hash_aggregate_constructors_report_exhaustion_and_allow_later_success_with_prior_error() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            for (constructor, capacity) in [
                (molt_dict_new as unsafe extern "C" fn(u64, u64) -> u64, 1),
                (molt_set_new, 1),
                (molt_frozenset_new, 1),
            ] {
                let budget = deny_allocations();
                assert!(
                    obj_from_bits(unsafe { constructor(py.attached_context(), capacity) })
                        .is_none()
                );
                drop(budget);
                assert!(exception_pending(py));
                let pending = crate::builtins::exceptions::ExceptionValue::adopt(
                    py,
                    crate::builtins::exceptions::molt_exception_last_pending_attached_body(py),
                );
                let result = crate::builtins::exceptions::ExceptionValue::adopt(py, unsafe {
                    constructor(py.attached_context(), capacity)
                });
                let ptr = obj_from_bits(result.bits())
                    .as_ptr()
                    .expect("a prior error is not allocation failure");
                assert!(unsafe { (*header_from_obj_ptr(ptr)).gc_is_published() });
                drop(result);
                let still_pending = crate::builtins::exceptions::ExceptionValue::adopt(
                    py,
                    crate::builtins::exceptions::molt_exception_last_pending_attached_body(py),
                );
                assert_eq!(
                    still_pending.bits(),
                    pending.bits(),
                    "constructor must preserve first failure"
                );
                drop(still_pending);
                drop(pending);
                clear_exception(py);
            }
        });
    }

    #[test]
    fn internal_hash_aggregate_construction_aborts_on_hash_failure() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            let item = bits_from_ptr(alloc_string(py, b"partial-hash-aggregate-owner"));
            let invalid = bits_from_ptr(alloc_list(py, &[]));
            let baseline = refs(item);
            for type_id in [TYPE_ID_DICT, TYPE_ID_SET, TYPE_ID_FROZENSET] {
                let construct = || {
                    if type_id == TYPE_ID_DICT {
                        alloc_dict_with_pairs(
                            py,
                            &[
                                item,
                                item,
                                invalid,
                                item,
                                MoltObject::from_int(1).bits(),
                                item,
                            ],
                        )
                    } else {
                        alloc_set_like_with_entries(py, &[item, invalid, item], type_id)
                    }
                };
                assert!(construct().is_null());
                assert!(exception_pending(py));
                assert_eq!(refs(item), baseline);
                assert_eq!(refs(invalid), 1);
                let pending =
                    crate::builtins::exceptions::molt_exception_last_pending_attached_body(py);
                assert!(
                    construct().is_null(),
                    "the new hash failure rejects construction"
                );
                let still_pending =
                    crate::builtins::exceptions::molt_exception_last_pending_attached_body(py);
                assert_ne!(
                    still_pending, pending,
                    "the second operation selects its own TypeError"
                );
                assert!(crate::builtins::exceptions::exception_matches_kind(
                    py,
                    still_pending,
                    crate::BuiltinExc::TypeError
                ));
                assert_eq!(refs(item), baseline);
                dec_ref_bits(py, still_pending);
                dec_ref_bits(py, pending);
                clear_exception(py);
            }
            dec_ref_bits(py, invalid);
            dec_ref_bits(py, item);
        });
    }

    #[test]
    fn sequence_builder_append_borrows_and_abort_releases_every_admitted_owner() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            let item = bits_from_ptr(alloc_string(py, b"builder-abort-owner"));
            let baseline = refs(item);
            let builder = molt_list_builder_new_attached_body(py, MoltObject::from_int(2).bits());
            assert!(!obj_from_bits(builder).is_none());
            unsafe {
                assert_eq!(molt_list_builder_append_attached_body(py, builder, item), 0);
                assert_eq!(molt_list_builder_append_attached_body(py, builder, item), 0);
            }
            assert_eq!(refs(item), baseline + 2);
            dec_ref_bits(py, builder);
            assert_eq!(
                refs(item),
                baseline,
                "lifecycle detaches each owned edge before dropping storage"
            );
            dec_ref_bits(py, item);
        });
    }

    #[test]
    fn rejected_append_never_retains_or_publishes_partial_contents() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            let item = bits_from_ptr(alloc_string(py, b"builder-rejected-owner"));
            let baseline = refs(item);
            let builder = molt_list_builder_new_attached_body(py, MoltObject::from_int(0).bits());
            assert!(!obj_from_bits(builder).is_none());
            let budget = deny_allocations();
            assert_eq!(
                unsafe { molt_list_builder_append_attached_body(py, builder, item) },
                1
            );
            drop(budget);
            assert!(exception_pending(py));
            assert_eq!(refs(item), baseline);
            assert_eq!(
                unsafe { molt_list_builder_append_attached_body(py, builder, item) },
                1
            );
            assert_eq!(
                refs(item),
                baseline,
                "pending failures reject without admitting a new owner"
            );
            dec_ref_bits(py, builder);
            clear_exception(py);
            dec_ref_bits(py, item);
        });
    }

    #[test]
    fn list_finish_transfers_or_releases_owned_storage() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            for failure in ["none", "pending", "allocation"] {
                let item = bits_from_ptr(alloc_string(py, b"builder-finish-owner"));
                let baseline = refs(item);
                let builder =
                    molt_list_builder_new_attached_body(py, MoltObject::from_int(1).bits());
                assert!(!obj_from_bits(builder).is_none());
                assert_eq!(
                    unsafe { molt_list_builder_append_attached_body(py, builder, item) },
                    0
                );
                assert_eq!(refs(item), baseline + 1);
                if failure == "pending" {
                    crate::record_memory_error_without_allocation(py);
                }
                let budget = (failure == "allocation").then(deny_allocations);
                let result = unsafe { molt_list_builder_finish_attached_body(py, builder) };
                drop(budget);
                if failure == "none" {
                    assert!(!obj_from_bits(result).is_none());
                    assert_eq!(
                        refs(item),
                        baseline + 1,
                        "finish transfers, never retains again"
                    );
                    dec_ref_bits(py, result);
                } else {
                    assert!(obj_from_bits(result).is_none());
                    assert!(exception_pending(py));
                    clear_exception(py);
                }
                assert_eq!(refs(item), baseline, "failure={failure}");
                dec_ref_bits(py, item);
            }
        });
    }

    #[test]
    fn tuple_from_values_borrows_words_and_refuses_without_retaining() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            let item = bits_from_ptr(alloc_string(py, b"tuple-from-values-owner"));
            let baseline = refs(item);
            let words = [item, MoltObject::from_int(7).bits(), item];
            let address = crate::provenance::abi::expose_address(words.as_ptr());
            let len = words.len() as u64;

            let tuple = unsafe { molt_tuple_from_values_attached_body(py, address, len) };
            assert!(!obj_from_bits(tuple).is_none());
            assert_eq!(
                refs(item),
                baseline + 2,
                "the tuple retains each borrowed word"
            );
            let tuple_ptr = ptr_from_bits(tuple);
            let items = unsafe {
                crate::object::seq_access::with_immutable_tuple_slice(tuple_ptr, <[u64]>::to_vec)
            };
            assert_eq!(items.as_deref(), Some(&words[..]));
            dec_ref_bits(py, tuple);
            assert_eq!(refs(item), baseline);

            // An empty range needs no address and yields the canonical singleton.
            let empty = unsafe { molt_tuple_from_values_attached_body(py, 0, 0) };
            assert_eq!(empty, bits_from_ptr(alloc_tuple(py, &[])));
            assert!(!exception_pending(py));

            // A refused allocation ends the process (a literal's size is
            // fixed: `fatal_allocation_failure`); the end-to-end test in
            // tests/test_resource_enforcement_e2e.py covers it.
            for failure in ["pending", "null_range"] {
                if failure == "pending" {
                    crate::record_memory_error_without_allocation(py);
                }
                let address = if failure == "null_range" { 0 } else { address };
                let result = unsafe { molt_tuple_from_values_attached_body(py, address, len) };
                assert!(obj_from_bits(result).is_none(), "failure={failure}");
                assert!(
                    exception_pending(py),
                    "failure={failure}: None always carries an exception"
                );
                assert_eq!(refs(item), baseline, "failure={failure}: nothing retained");
                clear_exception(py);
            }
            dec_ref_bits(py, item);
        });
    }

    #[test]
    fn list_from_values_owns_each_word_and_never_interns_mutable_storage() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            let item = bits_from_ptr(alloc_string(py, b"list-from-values-owner"));
            let baseline = refs(item);
            let words = [item, MoltObject::from_int(7).bits(), item];
            let address = crate::provenance::abi::expose_address(words.as_ptr());
            let list =
                unsafe { molt_list_from_values_attached_body(py, address, words.len() as u64) };
            assert!(!obj_from_bits(list).is_none());
            assert_eq!(refs(item), baseline + 2);
            // A fixed literal reserves only its words. The first append must grow
            // its backing, and a denied growth leaves the words and owners intact.
            let append =
                || unsafe { crate::object::list_mutation::append(py, ptr_from_bits(list), item) };
            let budget = deny_allocations();
            let appended = append();
            drop(budget);
            assert!(!appended && exception_pending(py));
            clear_exception(py);
            assert_eq!(refs(item), baseline + 2);
            {
                let snapshot = unsafe {
                    crate::object::seq_access::snapshot(py, ptr_from_bits(list), "test snapshot")
                }
                .unwrap();
                assert_eq!(&*snapshot, &words);
            }
            assert!(append());
            assert_eq!(refs(item), baseline + 3);
            dec_ref_bits(py, list);
            assert_eq!(refs(item), baseline);
            let empty = unsafe { molt_list_from_values_attached_body(py, 0, 0) };
            let another = unsafe { molt_list_from_values_attached_body(py, 0, 0) };
            assert!(!obj_from_bits(empty).is_none() && !obj_from_bits(another).is_none());
            assert_ne!(
                empty, another,
                "mutable empty lists must have independent storage"
            );
            let budget = deny_allocations();
            let appended =
                unsafe { crate::object::list_mutation::append(py, ptr_from_bits(empty), item) };
            drop(budget);
            assert!(
                appended,
                "empty construction keeps its initial append reserve"
            );
            dec_ref_bits(py, empty);
            dec_ref_bits(py, another);
            // A refused allocation ends the process (fixed size).
            for failure in ["pending", "null_range"] {
                if failure == "pending" {
                    crate::record_memory_error_without_allocation(py);
                }
                let pointer = if failure == "null_range" { 0 } else { address };
                let result =
                    unsafe { molt_list_from_values_attached_body(py, pointer, words.len() as u64) };
                assert!(obj_from_bits(result).is_none(), "failure={failure}");
                assert!(exception_pending(py), "failure={failure}");
                assert_eq!(
                    refs(item),
                    baseline,
                    "failure={failure}: no retained partial state"
                );
                clear_exception(py);
            }
            dec_ref_bits(py, item);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::{
        acyclic_slot_edge, alloc_code_obj, clone_code_obj_with_protocol_flags,
        code_metadata_slot_edge,
    };
    use crate::object::heap_kinds_generated::HeapAcyclicSlot;
    use crate::object::layout::{
        CodeCallableIdentity, FunctionCallAbi, code_callable_identity, code_cellvars_bits,
        code_freevars_bits, code_publish_callable_identity, code_publish_lexical_metadata,
    };
    use crate::{
        TYPE_ID_FUNCTION, alloc_bytes, alloc_list, alloc_string, alloc_tuple, dec_ref_bits,
        function_globals_bits, object_type_id,
    };
    use molt_obj_model::MoltObject;

    extern "C" fn allocator_inert_function_target(__context: u64) -> u64 {
        assert_eq!(
            __context,
            crate::state::molt_attached_context(),
            "Python callback context identity"
        );
        let __py = unsafe { crate::PyToken::from_attached_context(__context) };

        MoltObject::none().bits()
    }

    /// An instance owns one strong edge to its heap class and releases it
    /// with the instance. Allocation takes the class's sealed layout size: an
    /// extent smaller than the sealed layout is a SystemError.
    #[test]
    fn alloc_class_owns_one_heap_class_edge_released_with_the_instance() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            let name = crate::builtins::attr::dynamic_attr_name_bits(py, b"HeapClassRef")
                .expect("class name");
            let class = crate::molt_class_new_attached_body(py, name);
            dec_ref_bits(py, name);
            let class_ptr = MoltObject::from_bits(class).as_ptr().expect("heap class");
            unsafe { crate::object::class_finish_definition(py, class_ptr) }.expect("seal class");
            let size = unsafe { crate::object::layout::class_cached_layout_size(class_ptr) }
                .expect("sealed layout size");
            let refs = || unsafe { (*crate::header_from_obj_ptr(class_ptr)).ref_count_snapshot() };
            let before = refs();

            let object = super::molt_alloc_class_attached_body(py, size as u64, class);
            assert_ne!(object, MoltObject::none().bits());
            assert_eq!(refs(), before + 1);
            let actual_type = crate::molt_type_of_attached_body(py, object);
            assert_eq!(actual_type, class);
            dec_ref_bits(py, actual_type);
            assert_eq!(refs(), before + 1);

            dec_ref_bits(py, object);
            assert_eq!(refs(), before);
            dec_ref_bits(py, class);
        });
    }

    #[test]
    fn pointer_guard_adopts_once_and_releases_only_at_scope_exit() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            for make_guard in [super::PtrDropGuard::new, super::PtrDropGuard::preserving] {
                let ptr = alloc_tuple(py, &[MoltObject::from_int(17).bits()]);
                assert!(!ptr.is_null());
                let bits = MoltObject::from_ptr(ptr).bits();
                crate::inc_ref_bits(py, bits);
                let count = || unsafe { (*crate::header_from_obj_ptr(ptr)).ref_count_snapshot() };
                let guard = make_guard(py, ptr);
                assert_eq!(
                    count(),
                    2,
                    "constructing an owner must not retire its reference"
                );
                drop(guard);
                assert_eq!(count(), 1, "scope exit must retire exactly one reference");
                crate::inc_ref_bits(py, bits);
                let mut guard = make_guard(py, ptr);
                guard.release();
                drop(guard);
                assert_eq!(count(), 2, "released custody belongs to the caller");
                dec_ref_bits(py, bits);
                dec_ref_bits(py, bits);
                drop(make_guard(py, std::ptr::null_mut()));
            }
        });
    }

    #[test]
    fn function_type_code_clone_retains_declaration_and_lexical_metadata() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            let name = alloc_string(py, b"clone_lexical");
            let freevar = alloc_string(py, b"captured");
            let cellvar = alloc_string(py, b"local_cell");
            let _name_owner = super::PtrDropGuard::preserving(py, name);
            let _freevar_owner = super::PtrDropGuard::preserving(py, freevar);
            let _cellvar_owner = super::PtrDropGuard::preserving(py, cellvar);
            assert!(!name.is_null() && !freevar.is_null() && !cellvar.is_null());
            let name_bits = MoltObject::from_ptr(name).bits();
            let freevar_bits = MoltObject::from_ptr(freevar).bits();
            let cellvar_bits = MoltObject::from_ptr(cellvar).bits();
            let empty = alloc_tuple(py, &[]);
            let freevars = alloc_tuple(py, &[freevar_bits]);
            let cellvars = alloc_tuple(py, &[cellvar_bits]);
            let _empty_owner = super::PtrDropGuard::preserving(py, empty);
            let _freevars_owner = super::PtrDropGuard::preserving(py, freevars);
            let _cellvars_owner = super::PtrDropGuard::preserving(py, cellvars);
            assert!(!empty.is_null() && !freevars.is_null() && !cellvars.is_null());
            let empty_bits = MoltObject::from_ptr(empty).bits();
            let freevars_bits = MoltObject::from_ptr(freevars).bits();
            let cellvars_bits = MoltObject::from_ptr(cellvars).bits();
            let source = alloc_code_obj(
                py,
                crate::object::layout::CodeScopeKind::Function,
                name_bits,
                name_bits,
                1,
                MoltObject::none().bits(),
                empty_bits,
                empty_bits,
                0,
                0,
                0,
            );
            let source_owner = super::PtrDropGuard::preserving(py, source);
            assert!(!source.is_null());
            unsafe {
                let unpublished = clone_code_obj_with_protocol_flags(py, source, 0);
                assert!(!unpublished.is_null());
                assert!(!crate::object::layout::code_declaration_is_published(
                    unpublished
                ));
                assert_eq!(
                    crate::object::layout::code_qualname_bits(unpublished),
                    name_bits
                );
                assert!(
                    MoltObject::from_bits(crate::object::layout::code_doc_bits(unpublished))
                        .is_none()
                );
                drop(super::PtrDropGuard::preserving(py, unpublished));
                let qualname = alloc_string(py, b"outer.<locals>.clone_lexical");
                let doc = alloc_string(py, b"clone declaration doc");
                let _qualname_owner = super::PtrDropGuard::preserving(py, qualname);
                let _doc_owner = super::PtrDropGuard::preserving(py, doc);
                let qualname_bits = MoltObject::from_ptr(qualname).bits();
                let doc_bits = MoltObject::from_ptr(doc).bits();
                crate::object::layout::code_publish_declaration_metadata(
                    py,
                    source,
                    qualname_bits,
                    doc_bits,
                )
                .unwrap();
                let declaration_refs = || {
                    [qualname, doc]
                        .map(|ptr| (*crate::header_from_obj_ptr(ptr)).ref_count_snapshot())
                };
                assert_eq!(declaration_refs(), [2, 2]);
                assert!(code_publish_lexical_metadata(
                    py,
                    source,
                    freevars_bits,
                    cellvars_bits,
                ));
                let identity = CodeCallableIdentity {
                    fn_ptr: 0x101,
                    trampoline_ptr: 0x202,
                    arity: 0,
                    call_abi: FunctionCallAbi::LexicalClosureFirst,
                    custody: crate::object::layout::EntryCustody::Adopting,
                    call_target: 0x303 as *const (),
                };
                assert_eq!(code_publish_callable_identity(source, identity), Ok(()));
                let descriptor = alloc_string(py, b"{\"kind\":\"molt_gpu_kernel\"}");
                assert!(!descriptor.is_null());
                let descriptor_owner = super::PtrDropGuard::preserving(py, descriptor);
                let descriptor_bits = MoltObject::from_ptr(descriptor).bits();
                assert!(crate::object::layout::code_publish_gpu_descriptor(
                    py,
                    source,
                    descriptor_bits
                ));
                let refs = || (*crate::header_from_obj_ptr(descriptor)).ref_count_snapshot();
                assert_eq!(refs(), 2);
                let clone = clone_code_obj_with_protocol_flags(py, source, 0);
                let clone_owner = super::PtrDropGuard::preserving(py, clone);
                assert!(!clone.is_null());
                assert_eq!(code_freevars_bits(clone), freevars_bits);
                assert_eq!(code_cellvars_bits(clone), cellvars_bits);
                assert_eq!(code_callable_identity(clone), Some(identity));
                assert!(crate::object::layout::code_declaration_is_published(clone));
                assert_eq!(
                    crate::object::layout::code_qualname_bits(clone),
                    qualname_bits
                );
                assert_eq!(crate::object::layout::code_doc_bits(clone), doc_bits);
                assert_eq!(declaration_refs(), [3, 3]);
                assert_eq!(
                    crate::object::layout::code_gpu_descriptor_bits(clone),
                    descriptor_bits
                );
                assert_eq!(refs(), 3);
                drop(clone_owner);
                drop(source_owner);
                assert_eq!(
                    declaration_refs(),
                    [1, 1],
                    "both code owners retire both declaration edges exactly once"
                );
                assert_eq!(
                    refs(),
                    1,
                    "both code owners must retire their descriptor edge"
                );
                drop(descriptor_owner);
            }
        });
    }

    #[test]
    fn string_ascii_fact_is_lazy_for_nointern_and_shared_by_whole_string_consumers() {
        use crate::object::layout::{InlineBytesStorage, StringStorage};
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            for content in [
                b"not an identifier!".as_slice(),
                "ascii prefix é".as_bytes(),
            ] {
                let ptr = super::alloc_string_nointern(py, content);
                assert!(!ptr.is_null());
                unsafe {
                    assert_eq!(
                        StringStorage::known_ascii(ptr),
                        None,
                        "no eager nointern scan"
                    );
                    assert_eq!(
                        StringStorage::payload_size(content.len()).unwrap(),
                        InlineBytesStorage::payload_size(content.len()).unwrap() + 1
                    );
                    // Prefix-only iteration must neither observe type nor
                    // classify the unread suffix, including terminal cleanup.
                    for _ in 0..4 {
                        let iterator =
                            crate::molt_iter_attached_body(py, MoltObject::from_ptr(ptr).bits());
                        assert!(!crate::exception_pending(py));
                        assert_eq!(
                            crate::object::object_class_bits(
                                crate::obj_from_bits(iterator).as_ptr().unwrap()
                            ),
                            0
                        );
                        let first = crate::molt_next_builtin_attached_body(
                            py,
                            iterator,
                            crate::missing_bits(py),
                        );
                        assert!(!crate::exception_pending(py));
                        let first_ptr = crate::obj_from_bits(first).as_ptr().unwrap();
                        assert_eq!(
                            std::slice::from_raw_parts(
                                crate::string_bytes(first_ptr),
                                crate::string_len(first_ptr)
                            ),
                            &content[..1]
                        );
                        dec_ref_bits(py, first);
                        dec_ref_bits(py, iterator);
                        assert_eq!(
                            StringStorage::known_ascii(ptr),
                            None,
                            "prefix construction/advance/drop must not classify source"
                        );
                    }
                    let bytes = std::slice::from_raw_parts(crate::string_bytes(ptr), content.len());
                    // A prefix may be ASCII when the whole string is not.
                    assert_eq!(
                        crate::object::ops_string::utf8_codepoint_count_cached(
                            py,
                            &bytes[..5],
                            Some(ptr as usize)
                        ),
                        5
                    );
                    assert_eq!(
                        StringStorage::known_ascii(ptr),
                        None,
                        "prefix cannot publish whole-content fact"
                    );
                    let count = crate::object::ops_string::utf8_codepoint_count_cached(
                        py,
                        bytes,
                        Some(ptr as usize),
                    );
                    assert_eq!(
                        count,
                        std::str::from_utf8(content).unwrap().chars().count() as i64
                    );
                    assert_eq!(StringStorage::known_ascii(ptr), Some(content.is_ascii()));
                    // Warm iterator construction and type queries reuse the same fact.
                    for _ in 0..4 {
                        let iterator =
                            crate::molt_iter_attached_body(py, MoltObject::from_ptr(ptr).bits());
                        assert!(!crate::exception_pending(py));
                        let expected = if content.is_ascii() {
                            crate::builtin_classes(py).str_ascii_iterator
                        } else {
                            crate::builtin_classes(py).str_iterator
                        };
                        assert_eq!(
                            crate::builtins::type_ops::type_of_bits(py, iterator),
                            expected
                        );
                        dec_ref_bits(py, iterator);
                        assert_eq!(StringStorage::known_ascii(ptr), Some(content.is_ascii()));
                    }
                }
                dec_ref_bits(py, MoltObject::from_ptr(ptr).bits());
            }
            for clear in [false, true] {
                let ptr = super::alloc_string_nointern(py, "é".as_bytes());
                assert!(!ptr.is_null());
                let source = MoltObject::from_ptr(ptr).bits();
                let iterator = crate::molt_iter_attached_body(py, source);
                let iter_ptr = crate::obj_from_bits(iterator).as_ptr().unwrap();
                unsafe {
                    assert_eq!(StringStorage::known_ascii(ptr), None);
                    if clear {
                        crate::object::heap_lifecycle::clear_cycle_edges(py, iter_ptr);
                    } else {
                        let item = crate::molt_next_builtin_attached_body(
                            py,
                            iterator,
                            crate::missing_bits(py),
                        );
                        assert!(!crate::exception_pending(py));
                        dec_ref_bits(py, item);
                        assert_eq!(StringStorage::known_ascii(ptr), None);
                        let result = crate::molt_next_builtin_attached_body(
                            py,
                            iterator,
                            MoltObject::none().bits(),
                        );
                        assert!(!crate::exception_pending(py));
                        assert_eq!(result, MoltObject::none().bits());
                        dec_ref_bits(py, result);
                    }
                    assert_eq!(StringStorage::known_ascii(ptr), Some(false));
                    assert!(
                        crate::obj_from_bits(crate::object::layout::iter_target_bits(iter_ptr))
                            .is_none()
                    );
                    assert_eq!(
                        crate::builtins::type_ops::type_of_bits(py, iterator),
                        crate::builtin_classes(py).str_iterator
                    );
                }
                dec_ref_bits(py, iterator);
                dec_ref_bits(py, source);
            }
        });
    }

    #[test]
    fn byte_storage_constructors_admit_only_their_physical_payload_kind() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            for kind in [
                super::InlineBytesKind::String,
                super::InlineBytesKind::Bytes,
            ] {
                let ptr = super::alloc_inline_bytes(py, b"storage payload", kind);
                assert!(!ptr.is_null());
                unsafe {
                    assert_eq!(object_type_id(ptr), kind.type_id());
                    assert_eq!(*(ptr as *const usize), b"storage payload".len());
                    assert_eq!(
                        std::slice::from_raw_parts(
                            crate::object::layout::InlineBytesStorage::data(ptr),
                            b"storage payload".len(),
                        ),
                        b"storage payload",
                    );
                }
                dec_ref_bits(py, MoltObject::from_ptr(ptr).bits());
                assert!(super::alloc_inline_bytes_with_len(py, usize::MAX, kind).is_null());
                assert!(crate::exception_pending(py));
                crate::clear_exception(py);
            }
            let ptr = super::alloc_bytearray(py, b"storage payload");
            assert!(!ptr.is_null());
            unsafe {
                assert_eq!(object_type_id(ptr), crate::TYPE_ID_BYTEARRAY);
                assert_eq!(crate::bytearray_bytes(ptr), b"storage payload");
            }
            dec_ref_bits(py, MoltObject::from_ptr(ptr).bits());
            assert!(!crate::exception_pending(py));
        });
    }

    unsafe fn assert_inline_content_and_terminator(ptr: *mut u8, expected: &[u8]) {
        assert!(!ptr.is_null());
        unsafe {
            // Check the allocation bound before reading the byte beyond content.
            assert!(
                crate::object::object_payload_size(ptr)
                    > std::mem::size_of::<usize>() + expected.len()
            );
            assert_eq!(crate::string_len(ptr), expected.len());
            let data = crate::string_bytes(ptr);
            assert_eq!(std::slice::from_raw_parts(data, expected.len()), expected);
            assert_eq!(*data.add(expected.len()), 0);
            if object_type_id(ptr) == crate::TYPE_ID_STRING {
                assert!(
                    crate::object::object_payload_size(ptr)
                        >= crate::object::layout::StringStorage::payload_size(expected.len())
                            .unwrap()
                );
                assert_eq!(
                    crate::object::layout::StringStorage::is_ascii(ptr),
                    expected.is_ascii()
                );
            }
        }
    }

    #[test]
    fn inline_bytes_terminator_is_owned_beyond_logical_content_and_c_abi_length() {
        use molt_cpython_abi::api::{refcount, strings};
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            for length in [0, 1, 7, 8, 9, 15, 16, 17, 255, 256] {
                let mut content = vec![b'x'; length];
                if length > 2 {
                    content[1] = 0;
                }
                let text = alloc_string(py, &content);
                unsafe {
                    assert_inline_content_and_terminator(text, &content);
                }
                dec_ref_bits(py, MoltObject::from_ptr(text).bits());
                unsafe {
                    let view = strings::PyBytes_FromStringAndSize(
                        content.as_ptr().cast(),
                        length as isize,
                    );
                    assert!(!view.is_null());
                    let bits = molt_cpython_abi::bridge::GLOBAL_BRIDGE
                        .observed_handle_for_pyobj(view)
                        .unwrap()
                        .bits();
                    let ptr = MoltObject::from_bits(bits).as_ptr().unwrap();
                    assert_inline_content_and_terminator(ptr, &content);
                    let mut data = std::ptr::null_mut();
                    let mut c_length = -1;
                    assert_eq!(
                        strings::PyBytes_AsStringAndSize(view, &raw mut data, &raw mut c_length),
                        0
                    );
                    assert_eq!(c_length, length as isize);
                    assert_eq!(
                        data.cast::<u8>(),
                        molt_cpython_abi::abi_types::PyBytesObject::data(view.cast())
                    );
                    assert_eq!(
                        std::slice::from_raw_parts(data.cast::<u8>(), length),
                        std::slice::from_raw_parts(crate::bytes_data(ptr), length)
                    );
                    assert_eq!(strings::PyBytes_AsString(view), data);
                    assert_eq!(strings::PyBytes_AS_STRING(view), data);
                    assert_eq!(*data.add(length), 0);
                    refcount::Py_DECREF(view);
                }
            }
            assert!(!crate::exception_pending(py));
        });
    }

    #[test]
    fn unique_string_append_restores_terminator_after_growth_and_capacity_reuse() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            let left = alloc_string(py, b"left");
            let right = alloc_string(py, &[b'x'; 256]);
            let left_bits = MoltObject::from_ptr(left).bits();
            let right_bits = MoltObject::from_ptr(right).bits();
            let grown = crate::molt_inplace_add_attached_body(py, left_bits, right_bits);
            assert!(!crate::exception_pending(py));
            let grown_ptr = MoltObject::from_bits(grown).as_ptr().unwrap();
            assert_ne!(
                grown_ptr, left,
                "the initial allocation cannot hold this append"
            );
            let mut expected = b"left".to_vec();
            expected.extend_from_slice(&[b'x'; 256]);
            unsafe {
                assert_inline_content_and_terminator(grown_ptr, &expected);
            }
            dec_ref_bits(py, left_bits);
            dec_ref_bits(py, right_bits);

            // Prime the old fact, then append a non-ASCII suffix. The unique
            // mutation must invalidate it while retaining the existing capacity.
            unsafe {
                assert!(crate::object::layout::StringStorage::is_ascii(grown_ptr));
            }
            let suffix = MoltObject::from_ptr(alloc_string(py, "é".as_bytes())).bits();
            let appended = crate::molt_inplace_add_attached_body(py, grown, suffix);
            assert!(!crate::exception_pending(py));
            assert_eq!(appended, grown, "amortized capacity is reused");
            expected.extend_from_slice("é".as_bytes());
            unsafe {
                assert_inline_content_and_terminator(grown_ptr, &expected);
                assert_eq!(
                    crate::object::layout::StringStorage::known_ascii(grown_ptr),
                    Some(false)
                );
            }
            for bits in [suffix, grown, appended] {
                dec_ref_bits(py, bits);
            }
        });
    }

    #[test]
    fn function_allocator_does_not_eagerly_capture_globals() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(_py, {
            let ptr = crate::object::builders::alloc_test_function_obj(
                _py,
                allocator_inert_function_target as *const () as usize as u64,
                0,
            );
            assert!(!ptr.is_null());
            assert_eq!(unsafe { object_type_id(ptr) }, TYPE_ID_FUNCTION);
            assert_eq!(
                unsafe { function_globals_bits(ptr) },
                0,
                "function creation must be inert; metadata or FunctionType owns globals installation"
            );
            dec_ref_bits(_py, MoltObject::from_ptr(ptr).bits());
        });
    }

    #[test]
    fn closed_acyclic_capabilities_reject_heap_backedge_domains() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(_py, {
            assert!(acyclic_slot_edge(
                HeapAcyclicSlot::RangeStart,
                MoltObject::from_int(7).bits(),
            ));
            assert!(!acyclic_slot_edge(
                HeapAcyclicSlot::RangeStart,
                MoltObject::from_float(7.0).bits(),
            ));

            let text_ptr = alloc_string(_py, b"name");
            let text_bits = MoltObject::from_ptr(text_ptr).bits();
            let bytes_ptr = alloc_bytes(_py, b"line-table");
            let bytes_bits = MoltObject::from_ptr(bytes_ptr).bits();
            let list_ptr = alloc_list(_py, &[text_bits]);
            let list_bits = MoltObject::from_ptr(list_ptr).bits();
            let valid_tuple_ptr = alloc_tuple(_py, &[text_bits]);
            let valid_tuple_bits = MoltObject::from_ptr(valid_tuple_ptr).bits();
            let invalid_tuple_ptr = alloc_tuple(_py, &[list_bits]);
            let invalid_tuple_bits = MoltObject::from_ptr(invalid_tuple_ptr).bits();

            assert!(crate::object::builders::code_metadata_slot_edge(
                crate::object::layout::CodeMetadataSlot::Linetable,
                bytes_bits,
            ));
            assert!(crate::object::builders::code_metadata_slot_edge(
                crate::object::layout::CodeMetadataSlot::Linetable,
                MoltObject::none().bits(),
            ));
            assert!(crate::object::builders::code_metadata_slot_edge(
                crate::object::layout::CodeMetadataSlot::Varnames,
                valid_tuple_bits,
            ));
            assert!(crate::object::builders::code_metadata_slot_edge(
                crate::object::layout::CodeMetadataSlot::Vararg,
                text_bits
            ));
            assert!(crate::object::builders::code_metadata_slot_edge(
                crate::object::layout::CodeMetadataSlot::Vararg,
                MoltObject::none().bits(),
            ));
            for bad_slot in [
                crate::object::layout::CodeMetadataSlot::Linetable,
                crate::object::layout::CodeMetadataSlot::Varnames,
                crate::object::layout::CodeMetadataSlot::Vararg,
            ] {
                assert!(!code_metadata_slot_edge(bad_slot, list_bits));
            }
            assert!(!crate::object::builders::code_metadata_slot_edge(
                crate::object::layout::CodeMetadataSlot::Varnames,
                invalid_tuple_bits,
            ));

            dec_ref_bits(_py, invalid_tuple_bits);
            dec_ref_bits(_py, valid_tuple_bits);
            dec_ref_bits(_py, list_bits);
            dec_ref_bits(_py, bytes_bits);
            dec_ref_bits(_py, text_bits);
        });
    }
}

include!("../attached_exports_generated/object/builders.rs");
