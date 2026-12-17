//! One builder-parametric generator for a compiled sequence item read and a
//! list item store (`xs[i]`, `t[i]`, `xs[i] = v`; call_anatomy.md 4.5a). The
//! meaning lives here once; a backend spells only the shared control and word
//! primitives (`FrameBuilder`), as the method site generators reuse the frame
//! builder.
//!
//! ```text
//!   attempt {
//!     require is_ptr(seq); require is_inline_int(index)
//!     p = unbox_ptr(seq)
//!     require !(flags(p) & HAS_ABI_VIEW)    ; no C view mirrors the storage
//!     require aux_kind(p) <= CLASS_INLINE and class bits(aux(p)) == 0
//!                                           ; no class edge: an exact builtin
//!     kind = type_id(p); require kind is one the access admits
//!                        (ItemContainers: lists, tuple, or either; a store
//!                        admits lists only, a proof drops the dead tests)
//!     LIST, LIST_INT: s = load [p]          ; the list's MoltVec
//!                     len = load [s + LIST_STORAGE_LEN_OFFSET]
//!                     data = load [s + LIST_STORAGE_DATA_OFFSET]
//!     TUPLE:          len = load [p + TUPLE_STORAGE_LEN_OFFSET]
//!                     data = p + TUPLE_STORAGE_ITEMS_OFFSET
//!     i = index; if i < 0 { i += len }
//!     require i <u len
//!     slot = data + 8 i
//!     LIST, TUPLE: get loads and retains the word; a list set retains the new
//!                  word, stores it and releases the old one
//!     LIST_INT:    get boxes the raw inline int; set stores an inline int's
//!                  payload (any other value takes cold, which converts)
//!   } else {
//!     cold()                                ; the runtime entry, unchanged
//!   }
//! ```
//!
//! Invariants:
//!
//! 1. An exact builtin list or tuple never carries a class edge: the runtime
//!    allocates both with an inline class word of zero
//!    (`ObjectAuxPreselection::ClassInline`), and a subclass instance stores
//!    its class there or has another type id. So a list or tuple type id, an
//!    aux kind of `NONE` or `CLASS_INLINE` and zero class bits admit exactly
//!    the exact builtins. A subclass, or an object with a sidecar, takes
//!    `cold`, which keeps `__getitem__`/`__setitem__` overrides.
//! 2. Every list kind's storage is a `MoltVec` with its data pointer and
//!    length at `LIST_STORAGE_DATA_OFFSET` / `LIST_STORAGE_LEN_OFFSET`; a tuple
//!    keeps a 64-bit length word and its items inline, at
//!    `TUPLE_STORAGE_LEN_OFFSET` / `TUPLE_STORAGE_ITEMS_OFFSET`. Both are
//!    asserted at compile time beside their structs. The storage kind is a
//!    heap fact read from the type id at each access: a store can promote a
//!    compact list to generic words, so no type proof selects it. A compact
//!    int list holds only inline ints; a compact bool list takes `cold`.
//! 3. Under the GIL the access runs without the list's mutation lock: no other
//!    thread runs compiled code, and nothing between the length load and the
//!    element access runs Python code. A free-threaded build takes `cold`.
//! 4. A store retains the new value before it overwrites the slot and
//!    releases the old one after, so a finalizer the release runs observes
//!    the list already holding the new value (CPython's `list_ass_item`). A
//!    tuple store is never admitted: the runtime raises its TypeError.
//! 5. Every other case (out of range, a bool, big-int or `__index__` index,
//!    another container) takes `cold`, which raises CPython's errors or runs
//!    the protocol.

use crate::boxed_word::{
    BoxTag, generate_box_inline_int, generate_has_tag, generate_inline_int_fits,
    generate_lacks_tag, generate_unbox_inline_int,
};
use crate::frame_record::{AttemptExit, FrameBuilder};
use crate::word::WordComparison;
use crate::{
    HEADER_CLASS_WORD_BITS_MASK, HEADER_FLAG_CONTAINS_REFS, HEADER_FLAG_HAS_ABI_VIEW,
    HEADER_FLAGS_AUX_KIND_MASK, HEADER_FLAGS_AUX_KIND_SHIFT, HEADER_FLAGS_OFFSET,
    HEADER_TYPE_ID_OFFSET, HeaderAuxKind, LIST_OBJECT_STORAGE_OFFSET, LIST_STORAGE_CAP_OFFSET,
    LIST_STORAGE_DATA_OFFSET, LIST_STORAGE_HEAP_EDGES_OFFSET, LIST_STORAGE_LEN_OFFSET,
    LIST_STORAGE_MUTATION_EPOCH_OFFSET, SEQUENCE_STORAGE_WORD_SHIFT, TUPLE_STORAGE_ITEMS_OFFSET,
    TUPLE_STORAGE_LEN_OFFSET, TYPE_ID_LIST, TYPE_ID_LIST_INT, TYPE_ID_TUPLE,
};

/// The packed discriminator distinguishes inline class and state storage.
use crate::object_lifecycle::CLASS_LANE;
const STATE_LANE: u64 = (HeaderAuxKind::StateInline.code() as u64) << HEADER_FLAGS_AUX_KIND_SHIFT;
const HEADER_ADMISSION_MASK: u64 =
    HEADER_FLAG_HAS_ABI_VIEW as u64 | (HEADER_FLAGS_AUX_KIND_MASK & !(CLASS_LANE | STATE_LANE));
const _: () = {
    assert!(HeaderAuxKind::None.code() == 0);
    assert!(CLASS_LANE.is_power_of_two() && STATE_LANE.is_power_of_two());
    assert!(CLASS_LANE & STATE_LANE == 0);
    assert!(
        ((HeaderAuxKind::Sidecar.code() as u64) << HEADER_FLAGS_AUX_KIND_SHIFT)
            == CLASS_LANE | STATE_LANE
    );
};

/// Load and store machine words using the output target's pointer width.
pub trait TargetUsizeBuilder: FrameBuilder {
    fn load_target_usize(&mut self, address: Self::Word, offset: i32) -> Self::Word;
    fn store_target_usize(&mut self, address: Self::Word, offset: i32, value: Self::Word);
    fn target_pointer_width(&self) -> crate::PointerWidth;
}

/// The runtime's threading mode, from the build's refcount storage
/// (`MOLT_REFCOUNT_ATOMIC`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ListLocking {
    /// The GIL serializes compiled code: no mutation lock (invariant 3).
    Gil,
    /// Another thread may resize the list: every access takes `cold`.
    FreeThreaded,
}

impl ListLocking {
    /// The mode of the runtime this build links (`MOLT_REFCOUNT_ATOMIC`).
    pub const BUILD: Self = if crate::MOLT_REFCOUNT_ATOMIC {
        Self::FreeThreaded
    } else {
        Self::Gil
    };
}

fn compare_immediate<B: FrameBuilder>(
    b: &mut B,
    comparison: WordComparison,
    value: B::Word,
    immediate: u64,
) -> B::Predicate {
    let immediate = b.constant(immediate);
    b.compare(comparison, value, immediate)
}

fn require_clear<B: FrameBuilder>(b: &mut B, word: B::Word, mask: u64) {
    let bits = b.and(word, mask);
    let clear = compare_immediate(b, WordComparison::Equal, bits, 0);
    b.require(clear);
}

/// The exact builtins an item access admits, from the container's proven
/// TIR type. A choice never changes behavior: a container of another kind
/// takes `cold`. It only removes the tests a proof makes dead.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ItemContainers {
    /// The generic and compact int lists: every store, and a read of a
    /// proven list.
    Lists,
    /// An exact tuple: a read of a proven tuple.
    Tuple,
    /// Either: a read of a container no type proves.
    ListsOrTuple,
}

/// What an admitted element's slot holds.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Slot {
    /// A boxed word: a generic list's or a tuple's item.
    Boxed,
    /// A compact int list's raw inline int.
    RawInt,
}

/// A tuple's length and the address of its first item.
fn tuple_storage<B: FrameBuilder>(b: &mut B, pointer: B::Word) -> (B::Word, B::Word) {
    let len = b.load_word(pointer, TUPLE_STORAGE_LEN_OFFSET);
    let data = b.add_immediate(pointer, i64::from(TUPLE_STORAGE_ITEMS_OFFSET));
    (len, data)
}

/// A list's length and data pointer, from its `MoltVec`.
pub(crate) fn list_storage<B: TargetUsizeBuilder>(
    b: &mut B,
    pointer: B::Word,
) -> (B::Word, B::Word) {
    let storage = b.load_target_usize(pointer, LIST_OBJECT_STORAGE_OFFSET);
    let len = b.load_word(storage, LIST_STORAGE_LEN_OFFSET);
    let data = b.load_word(storage, LIST_STORAGE_DATA_OFFSET);
    (len, data)
}

/// The header flags word of a heap object.
///
/// Requires: `object` carries the pointer tag.
pub(crate) fn load_header_flags<B: FrameBuilder>(b: &mut B, object: B::Word) -> (B::Word, B::Word) {
    let pointer = crate::boxed_word::generate_ptr_payload(b, object);
    let flags = b.load_word(pointer, HEADER_FLAGS_OFFSET);
    (pointer, flags)
}

/// Where a sequence fast path left: an exit of its `attempt`.
#[derive(Clone, Copy)]
pub enum SequenceMiss<W> {
    /// The path proved nothing the miss can use.
    Unproven,
    /// The receiver is an object with a class edge: its header flags and
    /// non-zero class bits, as `object_lifecycle::require_class_edge`
    /// answers them.
    ClassEdge { header: W, class: W },
}

impl<W: Copy> AttemptExit<W> for SequenceMiss<W> {
    const ARITY: &'static [usize] = &[0, 2];
    fn index(&self) -> usize {
        match self {
            Self::Unproven => 0,
            Self::ClassEdge { .. } => 1,
        }
    }
    fn word(&self, slot: usize) -> W {
        match (self, slot) {
            (Self::ClassEdge { header, .. }, 0) => *header,
            (Self::ClassEdge { class, .. }, 1) => *class,
            _ => unreachable!("a sequence miss carries the words its arity names"),
        }
    }
    fn rebuild(index: usize, words: &[W]) -> Self {
        match (index, words) {
            (0, []) => Self::Unproven,
            (1, &[header, class]) => Self::ClassEdge { header, class },
            _ => unreachable!("a sequence miss is rebuilt from its own arity"),
        }
    }
}

/// An exit of a sequence fast path: [`SequenceMiss`], or `()` for a miss
/// that uses no fact of the path.
pub trait SequenceExit<W: Copy>: AttemptExit<W> {
    const UNPROVEN: Self;
    fn class_edge(header: W, class: W) -> Self;
}

impl<W: Copy> SequenceExit<W> for () {
    const UNPROVEN: Self = ();
    fn class_edge(_header: W, _class: W) -> Self {}
}

impl<W: Copy> SequenceExit<W> for SequenceMiss<W> {
    const UNPROVEN: Self = Self::Unproven;
    fn class_edge(header: W, class: W) -> Self {
        Self::ClassEdge { header, class }
    }
}

/// Inside an `attempt` whose exits are `E`: continue only when `sequence`'s
/// header admits an exact builtin; answer its payload and header flags. A
/// receiver with a class edge leaves by `E::class_edge`, so its miss reads
/// neither word again.
///
/// Requires: `sequence` carries the pointer tag.
fn exact_sequence_header<B: FrameBuilder, E: SequenceExit<B::Word>>(
    b: &mut B,
    sequence: B::Word,
) -> (B::Word, B::Word) {
    let (pointer, header) = load_header_flags(b, sequence);
    require_clear(b, header, HEADER_ADMISSION_MASK);
    // The class lane is set for ClassInline and Sidecar, and both keep the
    // class edge at the inline aux word's address: one load decides
    // exactness whatever storage the allocator chose.
    let may_carry_class = crate::object_lifecycle::generate_may_carry_class(b, header);
    b.if_then(may_carry_class, |b| {
        let class_word = crate::object_lifecycle::load_inline_aux_word(b, pointer, header);
        let class = b.and(class_word, HEADER_CLASS_WORD_BITS_MASK);
        let exact = compare_immediate(b, WordComparison::Equal, class, 0);
        b.leaving(E::class_edge(header, class), |b| b.require(exact));
    });
    (pointer, header)
}

/// Read and box the current length of an exact list without exposing its
/// storage across calls. The miss retains Python's receiver protocol and
/// represents lengths outside the inline integer range.
pub fn generate_list_length<B: TargetUsizeBuilder>(
    b: &mut B,
    list: B::Word,
    locking: ListLocking,
    cold: impl FnOnce(&mut B) -> B::Word,
) -> B::Word {
    if locking == ListLocking::FreeThreaded {
        return cold(b);
    }
    let result = b.local();
    b.attempt(
        |b| {
            let is_ptr = generate_has_tag(b, list, BoxTag::Ptr);
            b.require(is_ptr);
            let (pointer, _) = exact_sequence_header::<B, ()>(b, list);
            let kind = b.load_header_u32(pointer, HEADER_TYPE_ID_OFFSET);
            let not_boxed =
                compare_immediate(b, WordComparison::NotEqual, kind, u64::from(TYPE_ID_LIST));
            b.if_then(not_boxed, |b| {
                let is_compact =
                    compare_immediate(b, WordComparison::Equal, kind, u64::from(TYPE_ID_LIST_INT));
                b.require(is_compact);
            });
            let storage = b.load_target_usize(pointer, LIST_OBJECT_STORAGE_OFFSET);
            let len = b.load_word(storage, LIST_STORAGE_LEN_OFFSET);
            let inline = generate_inline_int_fits(b, len);
            b.require(inline);
            let len = generate_box_inline_int(b, len);
            b.set(result, len);
        },
        |b| {
            let len = cold(b);
            b.set(result, len);
        },
    );
    b.get(result)
}

/// Every test of the fast path, inside an `attempt` whose exits are `E`,
/// then `body` with the admitted element's slot address and what it holds;
/// a failed test has branched to its cold path. Each admitted kind runs its
/// own `body`, so no later test re-derives the kind.
fn with_element<B: TargetUsizeBuilder, E: SequenceExit<B::Word>>(
    b: &mut B,
    sequence: B::Word,
    index: B::Word,
    containers: ItemContainers,
    mut body: impl FnMut(&mut B, Slot, B::Word),
) {
    let is_ptr = generate_has_tag(b, sequence, BoxTag::Ptr);
    b.require(is_ptr);
    let is_int = generate_has_tag(b, index, BoxTag::Int);
    b.require(is_int);
    let raw = generate_unbox_inline_int(b, index);
    let (pointer, _) = exact_sequence_header::<B, E>(b, sequence);
    let kind = b.load_header_u32(pointer, HEADER_TYPE_ID_OFFSET);
    let mut element = |b: &mut B, (len, data): (B::Word, B::Word), slot: Slot| {
        let adjusted = b.local();
        b.set(adjusted, raw);
        let sign = b.shift_right_arithmetic(raw, 63);
        let negative = compare_immediate(b, WordComparison::NotEqual, sign, 0);
        b.if_then(negative, |b| {
            let wrapped = b.add(raw, len);
            b.set(adjusted, wrapped);
        });
        let position = b.get(adjusted);
        let in_bounds = b.compare(WordComparison::UnsignedLessThan, position, len);
        b.require(in_bounds);
        let offset = b.shift_left(position, SEQUENCE_STORAGE_WORD_SHIFT);
        let address = b.add(data, offset);
        body(b, slot, address);
    };
    // Admit the kind before any storage load: only a list's payload word is a
    // MoltVec pointer, and only a tuple keeps its items inline. The stated
    // order is the one origin main's LLVM build executed while it was
    // implicit (molt-linux listings of dynlist and tsmall): list, tuple, then
    // list_int.
    let cases: &[u64] = match containers {
        ItemContainers::Tuple => &[TYPE_ID_TUPLE as u64],
        ItemContainers::Lists => &[TYPE_ID_LIST as u64, TYPE_ID_LIST_INT as u64],
        ItemContainers::ListsOrTuple => &[
            TYPE_ID_LIST as u64,
            TYPE_ID_TUPLE as u64,
            TYPE_ID_LIST_INT as u64,
        ],
    };
    b.dispatch(kind, cases, |b, case| match cases[case] as u32 {
        TYPE_ID_TUPLE => {
            let storage = tuple_storage(b, pointer);
            element(b, storage, Slot::Boxed);
        }
        TYPE_ID_LIST => {
            let storage = list_storage(b, pointer);
            element(b, storage, Slot::Boxed);
        }
        TYPE_ID_LIST_INT => {
            let storage = list_storage(b, pointer);
            element(b, storage, Slot::RawInt);
        }
        _ => unreachable!("a sequence case names a sequence kind"),
    });
}

/// `list[index]` or `tuple[index]` as an owned word: the element (retained when
/// it is a boxed word), or what `cold` returns, the runtime entry that owns
/// every other case and every error.
///
/// `cold` receives the exit the fast path left by: `()` for a miss that
/// uses none of its facts, or a [`SequenceMiss`]. A code generator runs it
/// once per exit.
///
/// Requires: `sequence` and `index` are borrowed boxed words. Ensures: the
/// result is owned by the caller; the fast path runs no Python code and
/// changes only the element's refcount.
pub fn generate_list_item_get<B: TargetUsizeBuilder, E: SequenceExit<B::Word>>(
    b: &mut B,
    sequence: B::Word,
    index: B::Word,
    containers: ItemContainers,
    locking: ListLocking,
    mut cold: impl FnMut(&mut B, E) -> B::Word,
) -> B::Word {
    if locking == ListLocking::FreeThreaded {
        return cold(b, E::UNPROVEN);
    }
    let result = b.local();
    b.attempt_exits(
        E::UNPROVEN,
        |b| {
            with_element::<B, E>(b, sequence, index, containers, |b, slot, address| {
                let word = b.load_word(address, 0);
                let item = match slot {
                    Slot::Boxed => {
                        b.retain(word);
                        word
                    }
                    // A compact int list admits only inline ints.
                    Slot::RawInt => generate_box_inline_int(b, word),
                };
                b.set(result, item);
            });
        },
        |b, exit| {
            let item = cold(b, exit);
            b.set(result, item);
        },
    );
    b.get(result)
}

/// `list[index] = value`, returning `success` on the fast path (the word the
/// runtime entry `cold` calls returns when it stores: None, or the container)
/// or what `cold` returns.
///
/// Requires: all four words are borrowed. Ensures: on the fast path a generic
/// list holds its own reference to `value` and dropped the one it held
/// (invariant 4), and a compact int list holds an inline int's payload; a
/// value the compact list cannot hold takes `cold`, which converts it.
pub fn generate_list_item_set<B: TargetUsizeBuilder>(
    b: &mut B,
    list: B::Word,
    index: B::Word,
    value: B::Word,
    locking: ListLocking,
    success: B::Word,
    cold: impl FnOnce(&mut B) -> B::Word,
) -> B::Word {
    if locking == ListLocking::FreeThreaded {
        return cold(b);
    }
    let result = b.local();
    b.attempt(
        |b| {
            // A compact int list stores only an inline int; any other value
            // converts the storage in the runtime.
            let is_inline = generate_has_tag(b, value, BoxTag::Int);
            with_element::<B, ()>(b, list, index, ItemContainers::Lists, |b, slot, address| {
                match slot {
                    Slot::Boxed => {
                        let old = b.load_word(address, 0);
                        // A generic list keeps an exact count of its heap-pointer
                        // items (molt-runtime `TrackedVecBox::heap_edge_count`).
                        // The fast path admits only a store that keeps it: old and
                        // new both pointers, or both not. A store that changes the
                        // count takes `cold`, which maintains it.
                        let old_is_ptr = generate_has_tag(b, old, BoxTag::Ptr);
                        b.if_then(old_is_ptr, |b| {
                            let value_is_ptr = generate_has_tag(b, value, BoxTag::Ptr);
                            b.require(value_is_ptr);
                        });
                        let old_is_not_ptr = generate_lacks_tag(b, old, BoxTag::Ptr);
                        b.if_then(old_is_not_ptr, |b| {
                            let value_is_not_ptr = generate_lacks_tag(b, value, BoxTag::Ptr);
                            b.require(value_is_not_ptr);
                        });
                        b.retain(value);
                        b.store_word(address, 0, value);
                        b.release(old);
                    }
                    Slot::RawInt => {
                        b.require(is_inline);
                        let raw = generate_unbox_inline_int(b, value);
                        b.store_word(address, 0, raw);
                    }
                }
            });
            b.set(result, success);
        },
        |b| {
            let stored = cold(b);
            b.set(result, stored);
        },
    );
    b.get(result)
}

/// `list.append(value)` on an exact generic list with spare capacity,
/// returning `success` (None, what the runtime entry returns), else what
/// `cold` (the runtime append, which grows, converts and raises) returns.
///
/// ```text
///   attempt {
///     require is_ptr(list); p = unbox_ptr(list)
///     require no C view, aux kind <= CLASS_INLINE, class bits 0, type LIST
///     s = load [p]; len = [s + LEN]; require len <u [s + CAP]
///     if is_ptr(value): require flags(p) & CONTAINS_REFS   ; set by the runtime
///                       [s + HEAP_EDGES] += 1
///     retain value; [data + 8 len] = value; [s + LEN] = len + 1
///     [s + MUTATION_EPOCH] += 1
///   } else cold
/// ```
///
/// Requires: `list` and `value` are borrowed boxed words. Ensures: on the fast
/// path the list holds its own reference to `value` as its last element, with
/// the effects of the runtime's `list_mutation::insert_with_projection` at
/// the end: the heap-edge count stays exact and the mutation generation
/// advances. A compact list, a full buffer, a list a C view mirrors, a
/// subclass or a first heap item (whose header flag only the runtime's flag
/// mutators write) takes `cold`. Under the GIL nothing between the length
/// load and the store runs Python code, so no mutation lock is taken
/// (invariant 3); a free-threaded build takes `cold`.
pub fn generate_list_append<B: TargetUsizeBuilder>(
    b: &mut B,
    list: B::Word,
    value: B::Word,
    locking: ListLocking,
    success: B::Word,
    cold: impl FnOnce(&mut B) -> B::Word,
) -> B::Word {
    if locking == ListLocking::FreeThreaded {
        return cold(b);
    }
    let result = b.local();
    b.attempt(
        |b| {
            let is_ptr = generate_has_tag(b, list, BoxTag::Ptr);
            b.require(is_ptr);
            let (pointer, header) = exact_sequence_header::<B, ()>(b, list);
            let kind = b.load_header_u32(pointer, HEADER_TYPE_ID_OFFSET);
            let is_list =
                compare_immediate(b, WordComparison::Equal, kind, u64::from(TYPE_ID_LIST));
            b.require(is_list);
            let storage = b.load_target_usize(pointer, LIST_OBJECT_STORAGE_OFFSET);
            let len = b.load_word(storage, LIST_STORAGE_LEN_OFFSET);
            let capacity = b.load_word(storage, LIST_STORAGE_CAP_OFFSET);
            let has_room = b.compare(WordComparison::UnsignedLessThan, len, capacity);
            b.require(has_room);
            let value_is_ptr = generate_has_tag(b, value, BoxTag::Ptr);
            b.if_then(value_is_ptr, |b| {
                let refs = b.and(header, u64::from(HEADER_FLAG_CONTAINS_REFS));
                let marked = compare_immediate(b, WordComparison::NotEqual, refs, 0);
                b.require(marked);
                let edges = b.load_word(storage, LIST_STORAGE_HEAP_EDGES_OFFSET);
                let edges = b.add_immediate(edges, 1);
                b.store_word(storage, LIST_STORAGE_HEAP_EDGES_OFFSET, edges);
            });
            b.retain(value);
            let data = b.load_word(storage, LIST_STORAGE_DATA_OFFSET);
            let offset = b.shift_left(len, SEQUENCE_STORAGE_WORD_SHIFT);
            let slot = b.add(data, offset);
            b.store_word(slot, 0, value);
            let next = b.add_immediate(len, 1);
            b.store_word(storage, LIST_STORAGE_LEN_OFFSET, next);
            let epoch = b.load_word(storage, LIST_STORAGE_MUTATION_EPOCH_OFFSET);
            let epoch = b.add_immediate(epoch, 1);
            b.store_word(storage, LIST_STORAGE_MUTATION_EPOCH_OFFSET, epoch);
            b.set(result, success);
        },
        |b| {
            let appended = cold(b);
            b.set(result, appended);
        },
    );
    b.get(result)
}

#[cfg(test)]
mod tests;
