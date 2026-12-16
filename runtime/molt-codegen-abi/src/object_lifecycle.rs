//! The class lifecycle plan word and the inline allocation and terminal free
//! of a plain instance (call_anatomy.md 4.5, "Implementation (object
//! lifecycle, HF-202)"). The runtime computes the plan when a class seals and
//! recomputes it at every class mutation (molt-runtime
//! `object/lifecycle_plan.rs`); this module owns its layout, the header image
//! of a planned allocation and the two generators every backend lowers through
//! its frame builder, as `field_slot` is.
//!
//! ```text
//!   allocate(class):
//!     require profile word == 0                  ; counters need the runtime
//!     plan = load [class + CLASS_LIFECYCLE_PLAN_OFFSET]   ; or a proven constant
//!     require plan has INLINE_ALLOC
//!     fields: require the missing singleton exists
//!     tracked (not UNTRACKED): require a GC record, room in generation 0
//!       and count 0 below threshold 0       ; else the runtime schedules
//!     base = allocator(head + object bytes)  ; the runtime charges limits
//!     require base != 0
//!     store head?, header words; payload = 0; fields = missing
//!     tracked: head = (len << GC_HEAD_POSITION_SHIFT) | GC_HEAD_TRACKED;
//!     members[len] = (object, ordinal);
//!              len, ordinal and count 0 advance
//!     retain class; result = box(object)
//!   else: cold                                   ; the runtime allocation
//!
//!   release_terminal(bits):                      ; a release's slow call
//!     p = unbox(bits)
//!     require plain storage and plain admission, count(p) == 1
//!     require type_id(p) == TYPE_ID_OBJECT
//!     require flags(p) & (OBSERVED - HAS_PTRS) == 0, aux kind CLASS_INLINE,
//!       owned class
//!     plan = load [class + CLASS_LIFECYCLE_PLAN_OFFSET]
//!     require plan is plain without a finalizer
//!     require no terminal release active on the thread, profile word == 0
//!     accounted: require a head, a GC record and no retirement watch;
//!       a tracked head swap-removes its member (the moved member's head
//!       follows); count 0 falls by one, never below zero
//!     HAS_PTRS: require no dictionary; out of line, each field's reference
//!       falls by one, a last one (or one in runtime custody) by the runtime
//!       release, which bounds the nested frees
//!     free(p); release class
//!   else: cold                                   ; molt_dec_ref_obj
//! ```
//!
//! Invariants:
//!
//! 1. The plan word equals the runtime's computation for the class's current
//!    facts whenever compiled code runs (the runtime rewrites it inside every
//!    class mutation), and a zero word means no plan.
//! 2. A planned allocation's header image is [`planned_header_words`]; the
//!    runtime's own planned allocation writes the same words.
//! 3. A free requires everything the runtime's terminal fast path requires
//!    (`free_plain_leaf`): no observer can see the death, and the bounded
//!    release would run it now. Pointer fields are the one extension: their
//!    references drop in field order before the free, as CPython's
//!    `subtype_dealloc` clears slots, and a last reference is the runtime's.
//! 4. The GC record (`GC_RECORD_*`) is the head of the bound runtime's
//!    collector state; each isolate's thread record lends its own. The layout
//!    is the 64-bit one: a free-threaded runtime, or one whose pointers are
//!    narrower, lends no record and keeps tracking in the runtime. A member
//!    list with no room, a count at its threshold and an armed retirement
//!    watch are the runtime's, which grows, schedules and counts.

use crate::boxed_word::{BoxTag, generate_has_tag};
use crate::frame_record::FrameBuilder;
use crate::inline_refcount::{RefcountOperation, RefcountStorage, plain_admitted};
use crate::list_item::ListLocking;
use crate::word::WordComparison;
use crate::{
    CLASS_LIFECYCLE_PLAN_OFFSET, COMPILED_PLAIN_REFCOUNT_WINDOW, GC_HEAD_BYTES,
    GC_HEAD_GENERATION_MASK, GC_HEAD_GENERATION_SHIFT, GC_HEAD_POSITION_SHIFT, GC_HEAD_TRACKED,
    GC_MEMBER_BYTES, GC_MEMBER_LIST_BYTES, GC_MEMBER_ORDINAL_OFFSET, GC_MEMBER_SLOT_OFFSET,
    GC_RECORD_COUNT0_OFFSET, GC_RECORD_MEMBERS_OFFSET, GC_RECORD_NEXT_ORDINAL_OFFSET,
    GC_RECORD_THRESHOLD0_OFFSET, GC_RECORD_WATCH_ARMED_OFFSET, HEADER_CLASS_WORD_BITS_MASK,
    HEADER_CLASS_WORD_BORROWED, HEADER_FLAG_DEALLOCATING, HEADER_FLAG_GC_ACCOUNTED,
    HEADER_FLAG_GC_HEAD, HEADER_FLAG_HAS_ABI_VIEW, HEADER_FLAG_HAS_INSTANCE_DICT,
    HEADER_FLAG_HAS_PTRS, HEADER_FLAG_HAS_WEAKREF, HEADER_FLAG_SCOPED, HEADER_FLAG_SPAWN_RETAIN,
    HEADER_FLAGS_AUX_KIND_MASK, HEADER_FLAGS_AUX_KIND_SHIFT, HEADER_FLAGS_OFFSET,
    HEADER_FLAGS_SIZE_CLASS_SHIFT, HEADER_REFCOUNT_OFFSET, HEADER_SIZE_BYTES,
    HEADER_TYPE_ID_OFFSET, HEADER_TYPE_ID_REFCOUNT_SHIFT, HeaderAuxKind, IMMORTAL_REFCOUNT,
    INLINE_AUX_WORD_BYTES, LIST_STORAGE_CAP_OFFSET, LIST_STORAGE_DATA_OFFSET,
    LIST_STORAGE_LEN_OFFSET, NO_SIZE_CLASS, PLAN_FIELD_WORDS_SHIFT, PLAN_FINALIZER,
    PLAN_INLINE_ALLOC, PLAN_OBJECT_BYTES_SHIFT, PLAN_PLAIN, PLAN_PRESENT, PLAN_SIZE_CLASS_SHIFT,
    PLAN_UNTRACKED, PLAN_VALUE_BITS, PLAN_VALUE_MASK, REFCOUNT_SINGLE_OWNER,
    SEQUENCE_STORAGE_WORD_BYTES, SEQUENCE_STORAGE_WORD_SHIFT, SIZE_CLASS_LARGE_GRANULE,
    SIZE_CLASS_SMALL_GRANULE, SIZE_CLASS_SMALL_LIMIT, SIZE_CLASS_TABLE, TYPE_ID_FOREIGN,
    TYPE_ID_OBJECT, TYPE_ID_TYPE,
};

const LARGEST_CLASS: usize = SIZE_CLASS_TABLE[SIZE_CLASS_TABLE.len() - 1];

/// `table[k]` is the smallest class index whose size is at least
/// `k * granule`, for `k * granule <= limit`; derived from the table when
/// this crate compiles.
const fn granule_lookup<const N: usize>(granule: usize) -> [u8; N] {
    let mut table = [0u8; N];
    let mut class = 1;
    let mut k = 0;
    while k < N {
        while SIZE_CLASS_TABLE[class] < k * granule {
            class += 1;
        }
        let size = SIZE_CLASS_TABLE[class];
        assert!(size <= SIZE_CLASS_SMALL_LIMIT || size.is_multiple_of(SIZE_CLASS_LARGE_GRANULE));
        assert!(size > SIZE_CLASS_SMALL_LIMIT || size.is_multiple_of(SIZE_CLASS_SMALL_GRANULE));
        table[k] = class as u8;
        k += 1;
    }
    table
}

const SMALL_CLASS: [u8; SIZE_CLASS_SMALL_LIMIT / SIZE_CLASS_SMALL_GRANULE + 1] =
    granule_lookup(SIZE_CLASS_SMALL_GRANULE);
const LARGE_CLASS: [u8; LARGEST_CLASS / SIZE_CLASS_LARGE_GRANULE + 1] =
    granule_lookup(SIZE_CLASS_LARGE_GRANULE);

/// Map an allocation size (in bytes) to a `u16` size-class index: the
/// smallest class at least `size`, or 0 (the oversized sentinel) above the
/// largest class. Every runtime allocation calls it, so it is one compare and
/// one table load; a constant size folds.
pub const fn size_class_for(size: usize) -> u16 {
    if size <= SIZE_CLASS_SMALL_LIMIT {
        SMALL_CLASS[size.div_ceil(SIZE_CLASS_SMALL_GRANULE)] as u16
    } else if size <= LARGEST_CLASS {
        LARGE_CLASS[size.div_ceil(SIZE_CLASS_LARGE_GRANULE)] as u16
    } else {
        NO_SIZE_CLASS
    }
}

/// The plan of a class whose instances are plain: `field_words` contiguous
/// field words, then the dictionary word; no finalizer and no identity facts.
/// It is the one formula: the runtime publishes it for such a class when the
/// class seals (molt-runtime `lifecycle_plan::compute`), and an allocation
/// whose class layout the frontend proved compiles it in (`PlanSource::Proven`).
/// `may_inline` is false for an abstract class. Instances too large for a size
/// class (or for the plan's 16-bit fields) never allocate inline.
pub const fn plain_instance_plan(field_words: usize, may_inline: bool) -> u64 {
    let word = PLAN_PRESENT
        | PLAN_PLAIN
        | (((field_words as u64) & PLAN_VALUE_MASK) << PLAN_FIELD_WORDS_SHIFT);
    if !may_inline || field_words >= 1 << PLAN_VALUE_BITS {
        return word;
    }
    let size_class = size_class_for(
        HEADER_SIZE_BYTES as usize + (field_words + 1) * SEQUENCE_STORAGE_WORD_BYTES,
    );
    let object_bytes = SIZE_CLASS_TABLE[size_class as usize] as u64;
    if size_class == NO_SIZE_CLASS || object_bytes >= 1 << PLAN_VALUE_BITS {
        return word;
    }
    word | PLAN_INLINE_ALLOC
        | ((size_class as u64) << PLAN_SIZE_CLASS_SHIFT)
        | (object_bytes << PLAN_OBJECT_BYTES_SHIFT)
}

/// The plan of the builtin `object`, which no code can change (its class is
/// immutable): a 32-byte untracked instance with no fields. The runtime
/// asserts it when the class seals; compiled `object()` allocates from it.
pub const ROOT_OBJECT_PLAN: u64 = plain_instance_plan(0, true) | PLAN_UNTRACKED;

/// The flags whose presence makes a death observable or the storage not the
/// allocator's: the release takes the runtime.
pub const OBSERVED_DEATH_FLAGS: u32 = HEADER_FLAG_HAS_WEAKREF
    | HEADER_FLAG_HAS_ABI_VIEW
    | HEADER_FLAG_SPAWN_RETAIN
    | HEADER_FLAG_SCOPED
    | HEADER_FLAG_HAS_PTRS
    | HEADER_FLAG_DEALLOCATING;

/// The first two header words of a planned allocation: the type id with an
/// owner count of 1, then the published flags (`gc_head` names the GC head
/// flag), the size class and the inline class aux kind. The owned class word
/// lives at the allocation base, before any GC head.
pub const fn planned_header_words(size_class: u16, flags: u32) -> [u64; 2] {
    [
        TYPE_ID_OBJECT as u64 | ((REFCOUNT_SINGLE_OWNER as u64) << HEADER_TYPE_ID_REFCOUNT_SHIFT),
        flags as u64
            | ((size_class as u64) << HEADER_FLAGS_SIZE_CLASS_SHIFT)
            | ((HeaderAuxKind::ClassInline.code() as u64) << HEADER_FLAGS_AUX_KIND_SHIFT),
    ]
}

const _: () = {
    assert!(HEADER_TYPE_ID_OFFSET == -HEADER_SIZE_BYTES);
    assert!(HEADER_FLAGS_OFFSET - HEADER_TYPE_ID_OFFSET == core::mem::size_of::<u64>() as i32);
    assert!(PLAN_OBJECT_BYTES_SHIFT + PLAN_VALUE_BITS == u64::BITS);
};

/// Load the aux word at the inline address once the header has admitted its
/// representation: the class edge of a ClassInline or Sidecar object, or the
/// state word of a StateInline object.
pub(crate) fn load_inline_aux_word<B: FrameBuilder>(
    b: &mut B,
    payload: B::Word,
    flags: B::Word,
) -> B::Word {
    // Isolate the immutable GC-head bit as a signed all-ones mask.
    let sign = b.shift_left(flags, u64::BITS - 1 - HEADER_FLAG_GC_HEAD.trailing_zeros());
    let gc_head = b.shift_right_arithmetic(sign, u64::BITS - 1);
    let preceding_head = b.and(gc_head, (-(GC_HEAD_BYTES as i64)) as u64);
    let base = b.add(payload, preceding_head);
    b.load_word(base, crate::inline_aux_payload_offset(false))
}

/// Inside an `attempt`: continue only when the object at `payload`, whose
/// header flags are `flags`, carries a class edge: an aux kind in the class
/// lane (ClassInline or Sidecar, which both keep the edge at the inline aux
/// word's address) with a class word set; answer the class bits. Every other
/// object is an exact builtin.
pub(crate) fn require_class_edge<B: FrameBuilder>(
    b: &mut B,
    payload: B::Word,
    flags: B::Word,
) -> B::Word {
    let carries_class = generate_may_carry_class(b, flags);
    b.require(carries_class);
    let class_word = load_inline_aux_word(b, payload, flags);
    let class_bits = b.and(class_word, HEADER_CLASS_WORD_BITS_MASK);
    let has_class = compare_immediate(b, WordComparison::NotEqual, class_bits, 0);
    b.require(has_class);
    class_bits
}

/// Whether the header's aux kind can carry a class edge: an inline class
/// word or a sidecar. An object without one is an exact builtin.
pub(crate) fn generate_may_carry_class<B: FrameBuilder>(b: &mut B, flags: B::Word) -> B::Predicate {
    let class_lane = b.and(flags, CLASS_LANE);
    compare_immediate(b, WordComparison::NotEqual, class_lane, 0)
}

/// The aux-kind bit set exactly for the kinds that can carry a class edge.
pub(crate) const CLASS_LANE: u64 =
    (HeaderAuxKind::ClassInline.code() as u64) << HEADER_FLAGS_AUX_KIND_SHIFT;
const _: () = {
    assert!(CLASS_LANE.is_power_of_two());
    assert!(
        ((HeaderAuxKind::Sidecar.code() as u64) << HEADER_FLAGS_AUX_KIND_SHIFT) & CLASS_LANE != 0
    );
    assert!(
        ((HeaderAuxKind::StateInline.code() as u64) << HEADER_FLAGS_AUX_KIND_SHIFT) & CLASS_LANE
            == 0
    );
};

fn compare_immediate<B: FrameBuilder>(
    b: &mut B,
    comparison: WordComparison,
    value: B::Word,
    immediate: u64,
) -> B::Predicate {
    let immediate = b.constant(immediate);
    b.compare(comparison, value, immediate)
}

/// `value & mask == expected`.
fn masked_equals<B: FrameBuilder>(
    b: &mut B,
    value: B::Word,
    mask: u64,
    expected: u64,
) -> B::Predicate {
    let masked = b.and(value, mask);
    compare_immediate(b, WordComparison::Equal, masked, expected)
}

/// The object bytes a plan word records.
fn object_bytes<B: FrameBuilder>(b: &mut B, plan: B::Word) -> B::Word {
    // A logical shift: the field is the top 16 bits.
    let shifted = b.shift_right_arithmetic(plan, PLAN_OBJECT_BYTES_SHIFT);
    b.and(shifted, PLAN_VALUE_MASK)
}

/// What a plan must say for compiled code to allocate inline: present and
/// inline-allocated (plain, sealed, not abstract or a poll adapter, a small
/// size class).
const INLINE_ALLOC_MASK: u64 = PLAN_PRESENT | PLAN_INLINE_ALLOC;
/// What a plan must say for compiled code to free inline: present, plain, no
/// finalizer.
const INLINE_FREE_MASK: u64 = PLAN_PRESENT | PLAN_PLAIN | PLAN_FINALIZER;
const INLINE_FREE_EXPECTED: u64 = PLAN_PRESENT | PLAN_PLAIN;
/// The header flags of a tracked planned allocation: a head, and the count the
/// admission adds.
pub const TRACKED_HEADER_FLAGS: u32 = HEADER_FLAG_GC_HEAD | HEADER_FLAG_GC_ACCOUNTED;

/// The words a lifecycle generator reads besides its operand: thread-record
/// words of the bound runtime (`ThreadRecordWord`).
#[derive(Clone, Copy)]
pub struct LifecycleWords<W> {
    /// 1 when the process collects runtime profile counters (`ProfileEnabled`).
    pub profile_enabled: W,
    /// The bound runtime's GC record, or 0 (`GcRecord`).
    pub gc_record: W,
    /// The address of the missing singleton's slot, or 0 (`MissingSlot`).
    pub missing_slot: W,
}

/// `index * 24`, the byte offset of a member list.
fn list_offset<B: FrameBuilder>(b: &mut B, index: B::Word) -> B::Word {
    const _: () = assert!(GC_MEMBER_LIST_BYTES.count_ones() == 2);
    let high = b.shift_left(index, GC_MEMBER_LIST_BYTES.ilog2());
    let low = b.shift_left(index, GC_MEMBER_LIST_BYTES.trailing_zeros());
    b.add(high, low)
}

/// Where an allocation site finds its class's plan (call_anatomy.md 4.5,
/// object lifecycle step 7).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PlanSource {
    /// A class the program may still mutate: load and test its plan word.
    Guarded,
    /// A class whose plan the closed-world analysis proved: no plan load and
    /// no plan test.
    Proven(u64),
}

/// Allocate an instance of the class whose boxed bits are `class_bits` from
/// its lifecycle plan, owned, admitting it to generation 0 when its class's
/// instances are GC members, as the runtime's admission does (the member's
/// head, its entry and ordinal, and count 0). `allocate(bytes)` calls the
/// runtime allocator entry and answers the base address or 0; `cold` is the
/// runtime's own allocation of the class, which owns every refusal and error,
/// including a full member list, a count at its threshold (the runtime then
/// schedules a collection) and an armed retirement watch.
pub fn generate_object_alloc<B: FrameBuilder>(
    b: &mut B,
    class_bits: B::Word,
    plan_source: PlanSource,
    words: LifecycleWords<B::Word>,
    locking: ListLocking,
    allocate: impl FnOnce(&mut B, B::Word) -> B::Word,
    cold: impl FnOnce(&mut B) -> B::Word,
) -> B::Word {
    use WordComparison::*;
    let result = b.local();
    let refused = matches!(
        plan_source,
        PlanSource::Proven(plan) if plan & INLINE_ALLOC_MASK != INLINE_ALLOC_MASK
    );
    if locking == ListLocking::FreeThreaded || refused {
        let value = cold(b);
        b.set(result, value);
        return b.get(result);
    }
    b.attempt(
        |b| {
            let quiet = compare_immediate(b, Equal, words.profile_enabled, 0);
            b.require(quiet);
            // The class operand is a class object (a proven root class word
            // is zero until the builtin classes exist).
            let pointer = generate_has_tag(b, class_bits, BoxTag::Ptr);
            b.require(pointer);
            let plan = match plan_source {
                PlanSource::Proven(plan) => b.constant(plan),
                PlanSource::Guarded => {
                    let class = crate::boxed_word::generate_ptr_payload(b, class_bits);
                    let is_class = b.load_header_u32(class, HEADER_TYPE_ID_OFFSET);
                    let is_class = compare_immediate(b, Equal, is_class, TYPE_ID_TYPE as u64);
                    b.require(is_class);
                    let plan = b.load_word(class, CLASS_LIFECYCLE_PLAN_OFFSET);
                    let planned = masked_equals(b, plan, INLINE_ALLOC_MASK, INLINE_ALLOC_MASK);
                    b.require(planned);
                    plan
                }
            };
            // The instance's fields hold the missing word: its slot must be
            // filled already.
            let fields = b.shift_right_arithmetic(plan, PLAN_FIELD_WORDS_SHIFT);
            let fields = b.and(fields, PLAN_VALUE_MASK);
            let missing = b.local();
            let zero = b.constant(0);
            b.set(missing, zero);
            let has_fields = compare_immediate(b, NotEqual, fields, 0);
            b.if_then(has_fields, |b| {
                let bits = require_missing_word(b, words.missing_slot);
                b.set(missing, bits);
            });
            // Admission is decided before anything is allocated, so a refusal
            // leaves no state behind.
            let untracked = b.and(plan, PLAN_UNTRACKED);
            let tracked = compare_immediate(b, Equal, untracked, 0);
            let head_bytes = b.local();
            let none = b.constant(0);
            b.set(head_bytes, none);
            b.if_then(tracked, |b| {
                let eight = b.constant(GC_HEAD_BYTES as u64);
                b.set(head_bytes, eight);
            });
            let head_bytes = b.get(head_bytes);
            let gc = words.gc_record;
            b.if_then(tracked, |b| {
                let lent = compare_immediate(b, NotEqual, gc, 0);
                b.require(lent);
                let length = b.load_word(gc, GC_RECORD_MEMBERS_OFFSET + LIST_STORAGE_LEN_OFFSET);
                let capacity = b.load_word(gc, GC_RECORD_MEMBERS_OFFSET + LIST_STORAGE_CAP_OFFSET);
                let room = b.compare(UnsignedLessThan, length, capacity);
                b.require(room);
                let count = b.load_word(gc, GC_RECORD_COUNT0_OFFSET);
                let threshold = b.load_word(gc, GC_RECORD_THRESHOLD0_OFFSET);
                let below = b.compare(UnsignedLessThan, count, threshold);
                b.require(below);
            });
            let bytes = object_bytes(b, plan);
            let bytes = b.add(bytes, head_bytes);
            let bytes = b.add_immediate(bytes, INLINE_AUX_WORD_BYTES as i64);
            let base = allocate(b, bytes);
            let allocated = compare_immediate(b, NotEqual, base, 0);
            b.require(allocated);
            let gc_base = b.add_immediate(base, INLINE_AUX_WORD_BYTES as i64);
            let header = b.add(gc_base, head_bytes);
            let data = b.add_immediate(header, HEADER_SIZE_BYTES as i64);
            // Header.
            let size_class = b.shift_right_arithmetic(plan, PLAN_SIZE_CLASS_SHIFT);
            let size_class = b.and(size_class, PLAN_VALUE_MASK);
            let [first, second] = planned_header_words(0, 0);
            let first = b.constant(first);
            b.store_word(data, HEADER_TYPE_ID_OFFSET, first);
            let size_class = b.shift_left(size_class, HEADER_FLAGS_SIZE_CLASS_SHIFT);
            let second = b.or(size_class, second);
            let flags = b.local();
            b.set(flags, second);
            b.if_then(tracked, |b| {
                let current = b.get(flags);
                let marked = b.or(current, TRACKED_HEADER_FLAGS as u64);
                b.set(flags, marked);
            });
            let second = b.get(flags);
            b.store_word(data, HEADER_FLAGS_OFFSET, second);
            // The owned class word: the class's boxed bits, no borrowed tag.
            b.store_word(base, 0, class_bits);
            // Payload: every word empty, the fields then the missing word.
            let object = object_bytes(b, plan);
            let payload = b.add_immediate(object, -(HEADER_SIZE_BYTES as i64));
            let count = b.shift_right_arithmetic(payload, SEQUENCE_STORAGE_WORD_SHIFT);
            b.counted_loop(count, false, |b, index| {
                let offset = b.shift_left(index, SEQUENCE_STORAGE_WORD_SHIFT);
                let address = b.add(data, offset);
                let zero = b.constant(0);
                b.store_word(address, 0, zero);
            });
            let missing = b.get(missing);
            b.counted_loop(fields, false, |b, index| {
                let offset = b.shift_left(index, SEQUENCE_STORAGE_WORD_SHIFT);
                let address = b.add(data, offset);
                b.store_word(address, 0, missing);
            });
            // Admission: head, entry, ordinal, length and count 0.
            b.if_then(tracked, |b| {
                let length = b.load_word(gc, GC_RECORD_MEMBERS_OFFSET + LIST_STORAGE_LEN_OFFSET);
                let members = b.load_word(gc, GC_RECORD_MEMBERS_OFFSET + LIST_STORAGE_DATA_OFFSET);
                let ordinal = b.load_word(gc, GC_RECORD_NEXT_ORDINAL_OFFSET);
                let position = b.shift_left(length, GC_HEAD_POSITION_SHIFT);
                let head = b.or(position, GC_HEAD_TRACKED);
                b.store_word(gc_base, 0, head);
                let entry = b.shift_left(length, GC_MEMBER_BYTES.ilog2());
                let entry = b.add(members, entry);
                b.store_word(entry, GC_MEMBER_SLOT_OFFSET, data);
                b.store_word(entry, GC_MEMBER_ORDINAL_OFFSET, ordinal);
                let length = b.add_immediate(length, 1);
                b.store_word(
                    gc,
                    GC_RECORD_MEMBERS_OFFSET + LIST_STORAGE_LEN_OFFSET,
                    length,
                );
                let ordinal = b.add_immediate(ordinal, 1);
                b.store_word(gc, GC_RECORD_NEXT_ORDINAL_OFFSET, ordinal);
                let count = b.load_word(gc, GC_RECORD_COUNT0_OFFSET);
                let count = b.add_immediate(count, 1);
                b.store_word(gc, GC_RECORD_COUNT0_OFFSET, count);
            });
            b.retain(class_bits);
            let boxed = crate::boxed_word::generate_box_ptr(b, data);
            b.set(result, boxed);
        },
        |b| {
            let value = cold(b);
            b.set(result, value);
        },
    );
    b.get(result)
}

/// Free the object whose boxed bits are `bits` when this release drops its
/// last reference and nothing can observe the death; otherwise `cold`, the
/// runtime release (`molt_dec_ref_obj`). A release refcount site's slow call
/// reaches here for every release it does not decide inline: under runtime
/// admission, in a hardened or atomic build, and for a count outside the
/// plain window, so the free itself requires plain storage, the invocation's
/// plain admission (`admission`) and a count of exactly 1. A GC member leaves
/// its list as the runtime's untrack does (swap-remove, the moved member's head
/// rewritten) and count 0 falls by one. An instance whose fields may hold
/// references (`HAS_PTRS`, no dictionary) drops each field's reference first
/// through `release_fields(pointer, fields)`, an out-of-line body of
/// [`generate_release_fields`], so compiled code never nests frees.
/// `free(object)` calls the runtime allocator entry, which reads the
/// allocation's extent and head from the header.
/// `terminal_release` is the thread record's terminal-release word, nonzero
/// while a terminal release runs on the thread.
#[allow(clippy::too_many_arguments)]
pub fn generate_release_terminal<B: FrameBuilder>(
    b: &mut B,
    bits: B::Word,
    admission: B::Word,
    words: LifecycleWords<B::Word>,
    terminal_release: B::Word,
    locking: ListLocking,
    storage: RefcountStorage,
    free: impl FnOnce(&mut B, B::Word),
    release_fields: impl FnOnce(&mut B, B::Word, B::Word),
    cold: impl FnOnce(&mut B),
) {
    use WordComparison::*;
    if locking == ListLocking::FreeThreaded || storage != RefcountStorage::Plain {
        cold(b);
        return;
    }
    b.attempt(
        |b| {
            // Only the runtime decides a release outside plain admission.
            let plain = plain_admitted(b, admission);
            b.require(plain);
            let pointer = crate::boxed_word::generate_ptr_payload(b, bits);
            // The last reference: a count of 1 with no runtime custody bit.
            let count = b.load_header_u32(pointer, HEADER_REFCOUNT_OFFSET);
            let last = compare_immediate(b, Equal, count, REFCOUNT_SINGLE_OWNER as u64);
            b.require(last);
            let type_id = b.load_header_u32(pointer, HEADER_TYPE_ID_OFFSET);
            let object = compare_immediate(b, Equal, type_id, TYPE_ID_OBJECT as u64);
            b.require(object);
            let header = b.load_word(pointer, HEADER_FLAGS_OFFSET);
            // Flags in the low 32 bits, the aux kind in the high 16.
            // Pointer fields are released below, so `HAS_PTRS` alone does not
            // make the death observable; an instance that ever had a
            // dictionary does (the runtime sets that bit when it publishes
            // one and never clears it, so a clear bit proves no dictionary).
            let flag_mask = ((OBSERVED_DEATH_FLAGS & !HEADER_FLAG_HAS_PTRS)
                | HEADER_FLAG_HAS_INSTANCE_DICT) as u64
                | HEADER_FLAGS_AUX_KIND_MASK;
            let unobserved = masked_equals(
                b,
                header,
                flag_mask,
                (HeaderAuxKind::ClassInline.code() as u64) << HEADER_FLAGS_AUX_KIND_SHIFT,
            );
            b.require(unobserved);
            let class_word = load_inline_aux_word(b, pointer, header);
            let owned = masked_equals(b, class_word, HEADER_CLASS_WORD_BORROWED, 0);
            b.require(owned);
            // The class word holds the class's boxed bits (a class object).
            let class_bits = b.and(class_word, HEADER_CLASS_WORD_BITS_MASK);
            let has_class = compare_immediate(b, NotEqual, class_bits, 0);
            b.require(has_class);
            let class = crate::boxed_word::generate_ptr_payload(b, class_bits);
            let plan = b.load_word(class, CLASS_LIFECYCLE_PLAN_OFFSET);
            let trivial = masked_equals(b, plan, INLINE_FREE_MASK, INLINE_FREE_EXPECTED);
            b.require(trivial);
            let outermost = compare_immediate(b, Equal, terminal_release, 0);
            b.require(outermost);
            let quiet = compare_immediate(b, Equal, words.profile_enabled, 0);
            b.require(quiet);
            // An instance whose fields may hold references (the flag test
            // above refused one that ever had a dictionary).
            let has_ptrs = b.and(header, HEADER_FLAG_HAS_PTRS as u64);
            let has_ptrs = compare_immediate(b, NotEqual, has_ptrs, 0);
            // A GC member's state: an accounted allocation has a head.
            let accounted = b.and(header, HEADER_FLAG_GC_ACCOUNTED as u64);
            let accounted = compare_immediate(b, NotEqual, accounted, 0);
            let gc = words.gc_record;
            b.if_then(accounted, |b| {
                let headed = b.and(header, HEADER_FLAG_GC_HEAD as u64);
                let headed = compare_immediate(b, NotEqual, headed, 0);
                b.require(headed);
                let lent = compare_immediate(b, NotEqual, gc, 0);
                b.require(lent);
                let watching = b.load_word(gc, GC_RECORD_WATCH_ARMED_OFFSET);
                let quiet = compare_immediate(b, Equal, watching, 0);
                b.require(quiet);
                let head_at =
                    b.add_immediate(pointer, -(HEADER_SIZE_BYTES as i64 + GC_HEAD_BYTES as i64));
                let head = b.load_word(head_at, 0);
                let tracked = masked_equals(b, head, GC_HEAD_TRACKED, GC_HEAD_TRACKED);
                b.if_then(tracked, |b| {
                    let generation = b.shift_right_arithmetic(head, GC_HEAD_GENERATION_SHIFT);
                    let generation = b.and(generation, GC_HEAD_GENERATION_MASK);
                    let position = b.shift_right_arithmetic(head, GC_HEAD_POSITION_SHIFT);
                    let list = list_offset(b, generation);
                    let list = b.add(gc, list);
                    let length =
                        b.load_word(list, GC_RECORD_MEMBERS_OFFSET + LIST_STORAGE_LEN_OFFSET);
                    let inside = b.compare(UnsignedLessThan, position, length);
                    b.require(inside);
                    let members =
                        b.load_word(list, GC_RECORD_MEMBERS_OFFSET + LIST_STORAGE_DATA_OFFSET);
                    let last = b.add_immediate(length, -1);
                    let moves = b.compare(NotEqual, position, last);
                    b.if_then(moves, |b| {
                        let from = b.shift_left(last, GC_MEMBER_BYTES.ilog2());
                        let from = b.add(members, from);
                        let moved_slot = b.load_word(from, GC_MEMBER_SLOT_OFFSET);
                        let moved_ordinal = b.load_word(from, GC_MEMBER_ORDINAL_OFFSET);
                        let to = b.shift_left(position, GC_MEMBER_BYTES.ilog2());
                        let to = b.add(members, to);
                        b.store_word(to, GC_MEMBER_SLOT_OFFSET, moved_slot);
                        b.store_word(to, GC_MEMBER_ORDINAL_OFFSET, moved_ordinal);
                        // The moved member's head names its new position.
                        let generation_bits = b.shift_left(generation, GC_HEAD_GENERATION_SHIFT);
                        let position_bits = b.shift_left(position, GC_HEAD_POSITION_SHIFT);
                        let moved_head = b.or(position_bits, GC_HEAD_TRACKED);
                        let moved_head = b.add(moved_head, generation_bits);
                        let moved_head_at = b.add_immediate(
                            moved_slot,
                            -(HEADER_SIZE_BYTES as i64 + GC_HEAD_BYTES as i64),
                        );
                        b.store_word(moved_head_at, 0, moved_head);
                    });
                    b.store_word(
                        list,
                        GC_RECORD_MEMBERS_OFFSET + LIST_STORAGE_LEN_OFFSET,
                        last,
                    );
                    let cleared = b.constant(0);
                    b.store_word(head_at, 0, cleared);
                });
                // Count 0 is GC allocations minus frees, never below zero.
                let count = b.load_word(gc, GC_RECORD_COUNT0_OFFSET);
                let positive = compare_immediate(b, NotEqual, count, 0);
                b.if_then(positive, |b| {
                    let count = b.add_immediate(count, -1);
                    b.store_word(gc, GC_RECORD_COUNT0_OFFSET, count);
                });
            });
            // Each field's reference drops before the free, out of line
            // (`generate_release_fields`), so the instance without references
            // keeps a lean path.
            b.if_then(has_ptrs, |b| {
                let fields = b.shift_right_arithmetic(plan, PLAN_FIELD_WORDS_SHIFT);
                let fields = b.and(fields, PLAN_VALUE_MASK);
                release_fields(b, pointer, fields);
            });
            free(b, pointer);
            b.release(class_bits);
        },
        |b| cold(b),
    );
}

/// Drop each field reference of the dying plain instance at `pointer`, whose
/// first `fields` payload words are its fields, in field order, as CPython's
/// `subtype_dealloc` clears slots before it frees: a count that stays
/// positive falls inline; `release_child(word)`, the runtime release, takes a
/// last reference (or one in runtime custody) and bounds the nested frees.
/// An immediate and an immortal object are untouched. The terminal release
/// calls this out of line (`release_fields`), under plain storage and plain
/// admission.
pub fn generate_release_fields<B: FrameBuilder>(
    b: &mut B,
    pointer: B::Word,
    fields: B::Word,
    mut release_child: impl FnMut(&mut B, B::Word),
) {
    use WordComparison::*;
    b.counted_loop(fields, false, |b, index| {
        let offset = b.shift_left(index, SEQUENCE_STORAGE_WORD_SHIFT);
        let at = b.add(pointer, offset);
        let word = b.load_word(at, 0);
        let is_pointer = generate_has_tag(b, word, BoxTag::Ptr);
        b.if_then(is_pointer, |b| {
            let child = crate::boxed_word::generate_ptr_payload(b, word);
            let count = b.load_header_u32(child, HEADER_REFCOUNT_OFFSET);
            let release = RefcountOperation::Release;
            let index = b.add_immediate(count, -release.plain_window_origin());
            let plain =
                compare_immediate(b, UnsignedLessThan, index, COMPILED_PLAIN_REFCOUNT_WINDOW);
            b.if_then(plain, |b| {
                // The count is the high half of the header's first word,
                // beside the type id.
                let first = b.load_word(child, HEADER_TYPE_ID_OFFSET);
                let first = b.add_immediate(
                    first,
                    release.owner_delta() << HEADER_TYPE_ID_REFCOUNT_SHIFT,
                );
                b.store_word(child, HEADER_TYPE_ID_OFFSET, first);
            });
            let last = b.constant(COMPILED_PLAIN_REFCOUNT_WINDOW - 1);
            let outside = b.compare(UnsignedLessThan, last, index);
            b.if_then(outside, |b| {
                let mortal = compare_immediate(b, NotEqual, count, IMMORTAL_REFCOUNT as u64);
                b.if_then(mortal, |b| release_child(b, word));
            });
        });
    });
}

/// `type(value)`, owned: the class an object names in its inline class word
/// (retained), else what `cold` answers, the runtime's `type(value)`
/// (`molt_type_of`), which owns immediates, builtin layouts without a class
/// word, sidecars, native objects and failures. The runtime reads the same
/// word (`object_class_bits`): the bits under the class tag, when they name a
/// class object.
pub fn generate_type_of<B: FrameBuilder>(
    b: &mut B,
    value: B::Word,
    cold: impl FnOnce(&mut B) -> B::Word,
) -> B::Word {
    use WordComparison::*;
    let result = b.local();
    b.attempt(
        |b| {
            let pointer = generate_has_tag(b, value, BoxTag::Ptr);
            b.require(pointer);
            let object = crate::boxed_word::generate_ptr_payload(b, value);
            let header = b.load_word(object, HEADER_FLAGS_OFFSET);
            let aux_kind = b.and(header, HEADER_FLAGS_AUX_KIND_MASK);
            let inline = compare_immediate(
                b,
                Equal,
                aux_kind,
                (HeaderAuxKind::ClassInline.code() as u64) << HEADER_FLAGS_AUX_KIND_SHIFT,
            );
            b.require(inline);
            // A native object's type is its native type's wrapper.
            let type_id = b.load_header_u32(object, HEADER_TYPE_ID_OFFSET);
            let native = compare_immediate(b, NotEqual, type_id, TYPE_ID_FOREIGN as u64);
            b.require(native);
            let class_word = load_inline_aux_word(b, object, header);
            let class_bits = b.and(class_word, HEADER_CLASS_WORD_BITS_MASK);
            let class_pointer = generate_has_tag(b, class_bits, BoxTag::Ptr);
            b.require(class_pointer);
            let class = crate::boxed_word::generate_ptr_payload(b, class_bits);
            let class_kind = b.load_header_u32(class, HEADER_TYPE_ID_OFFSET);
            let is_class = compare_immediate(b, Equal, class_kind, TYPE_ID_TYPE as u64);
            b.require(is_class);
            b.retain(class_bits);
            b.set(result, class_bits);
        },
        |b| {
            let value = cold(b);
            b.set(result, value);
        },
    );
    b.get(result)
}

/// `BUILTIN_TYPE(tag)`, owned: the builtin `object` class the thread record
/// lends (`ThreadRecordWord::ObjectClass`, retained) when `tag` is the boxed
/// `object` tag, else what `cold` answers (`molt_builtin_type`). A constant
/// tag folds the test away.
pub fn generate_builtin_type<B: FrameBuilder>(
    b: &mut B,
    tag: B::Word,
    object_class: B::Word,
    cold: impl FnOnce(&mut B) -> B::Word,
) -> B::Word {
    use WordComparison::*;
    let result = b.local();
    b.attempt(
        |b| {
            let object_tag = compare_immediate(
                b,
                Equal,
                tag,
                crate::box_int_bits(crate::BuiltinTypeTag::Object as i64) as u64,
            );
            b.require(object_tag);
            // Zero until the builtin classes exist.
            let lent = compare_immediate(b, NotEqual, object_class, 0);
            b.require(lent);
            b.retain(object_class);
            b.set(result, object_class);
        },
        |b| {
            let value = cold(b);
            b.set(result, value);
        },
    );
    b.get(result)
}

/// The missing singleton's boxed word, read through the thread record's
/// `MissingSlot` word; refuses (`require`) while the record lends no slot or
/// the runtime has not created the singleton. The singleton is immortal, so
/// the word carries no reference.
fn require_missing_word<B: FrameBuilder>(b: &mut B, missing_slot: B::Word) -> B::Word {
    use WordComparison::*;
    let lent = compare_immediate(b, NotEqual, missing_slot, 0);
    b.require(lent);
    let singleton = b.load_word(missing_slot, 0);
    let created = compare_immediate(b, NotEqual, singleton, 0);
    b.require(created);
    crate::boxed_word::generate_box_ptr(b, singleton)
}

/// The missing sentinel (`missing`), unowned: the singleton the thread
/// record lends (`ThreadRecordWord::MissingSlot`), else what `cold` answers
/// (`molt_missing`). Neither arm moves a reference: the singleton is
/// immortal, and `molt_missing`'s retain of it is a no-op.
pub fn generate_missing<B: FrameBuilder>(
    b: &mut B,
    missing_slot: B::Word,
    cold: impl FnOnce(&mut B) -> B::Word,
) -> B::Word {
    let result = b.local();
    b.attempt(
        |b| {
            let bits = require_missing_word(b, missing_slot);
            b.set(result, bits);
        },
        |b| {
            let value = cold(b);
            b.set(result, value);
        },
    );
    b.get(result)
}

#[cfg(test)]
mod tests;
