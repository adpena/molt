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
use crate::frame_record::FrameBuilder;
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
const CLASS_LANE: u64 = (HeaderAuxKind::ClassInline.code() as u64) << HEADER_FLAGS_AUX_KIND_SHIFT;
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

/// A storage kind's admission: known by the container's proof, or tested.
enum When<P> {
    Always,
    Never,
    If(P),
}

fn when<B: FrameBuilder>(b: &mut B, condition: &When<B::Predicate>, body: impl FnOnce(&mut B)) {
    match *condition {
        When::Always => body(b),
        When::Never => {}
        When::If(predicate) => b.if_then(predicate, body),
    }
}

/// An admitted element of an exact list or tuple: its slot and its storage
/// kind.
struct Element<W, P> {
    slot: W,
    /// The slot holds a boxed word (a generic list or a tuple).
    boxed: When<P>,
    /// The slot holds a compact list's raw inline int.
    int: When<P>,
}

fn set_flag<B: FrameBuilder>(b: &mut B, flag: B::Local) {
    let one = b.constant(1);
    b.set(flag, one);
}

fn flag_is_set<B: FrameBuilder>(b: &mut B, flag: B::Local) -> B::Predicate {
    let value = b.get(flag);
    compare_immediate(b, WordComparison::NotEqual, value, 0)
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

/// A heap object's payload address and its header's flags word.
#[derive(Clone, Copy)]
pub(crate) struct ObjectHeader<W> {
    pub(crate) pointer: W,
    pub(crate) flags: W,
}

/// Requires: `object` carries the pointer tag.
pub(crate) fn load_object_header<B: FrameBuilder>(
    b: &mut B,
    object: B::Word,
) -> ObjectHeader<B::Word> {
    let pointer = crate::boxed_word::generate_ptr_payload(b, object);
    let flags = b.load_word(pointer, HEADER_FLAGS_OFFSET);
    ObjectHeader { pointer, flags }
}

/// Whether the header's auxiliary kind can carry a class edge: an inline
/// class word or a sidecar. An object without one is an exact builtin.
pub(crate) fn generate_may_carry_class<B: FrameBuilder>(b: &mut B, flags: B::Word) -> B::Predicate {
    let class_lane = b.and(flags, CLASS_LANE);
    compare_immediate(b, WordComparison::NotEqual, class_lane, 0)
}

/// Require that the object is an exact builtin by its header: no C view, no
/// sidecar and no class edge.
fn admit_exact_header<B: FrameBuilder>(b: &mut B, object: ObjectHeader<B::Word>) {
    let ObjectHeader { pointer, flags } = object;
    require_clear(b, flags, HEADER_ADMISSION_MASK);
    let may_carry_class = generate_may_carry_class(b, flags);
    b.if_then(may_carry_class, |b| {
        require_clear(b, flags, STATE_LANE);
        let class_word = crate::object_lifecycle::load_inline_aux_word(b, pointer, flags);
        require_clear(b, class_word, HEADER_CLASS_WORD_BITS_MASK);
    });
}

fn exact_sequence_header<B: FrameBuilder>(b: &mut B, sequence: B::Word) -> (B::Word, B::Word) {
    let object = load_object_header(b, sequence);
    admit_exact_header(b, object);
    (object.pointer, object.flags)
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
            let (pointer, _) = exact_sequence_header(b, list);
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

/// Every test of the fast path, inside an `attempt`; a failed test has
/// branched to its cold path.
fn generate_element<B: TargetUsizeBuilder>(
    b: &mut B,
    sequence: B::Word,
    index: B::Word,
    containers: ItemContainers,
) -> Element<B::Word, B::Predicate> {
    let is_ptr = generate_has_tag(b, sequence, BoxTag::Ptr);
    b.require(is_ptr);
    let is_int = generate_has_tag(b, index, BoxTag::Int);
    b.require(is_int);
    let raw = generate_unbox_inline_int(b, index);
    let object = load_object_header(b, sequence);
    admitted_element(b, object, raw, containers)
}

/// [`generate_element`] for a heap object whose header is loaded.
fn generate_object_element<B: TargetUsizeBuilder>(
    b: &mut B,
    object: ObjectHeader<B::Word>,
    index: B::Word,
    containers: ItemContainers,
) -> Element<B::Word, B::Predicate> {
    let is_int = generate_has_tag(b, index, BoxTag::Int);
    b.require(is_int);
    let raw = generate_unbox_inline_int(b, index);
    admitted_element(b, object, raw, containers)
}

/// The element at the inline int `raw` of an exact list or tuple: the
/// header's admission, the kind and the bounds.
fn admitted_element<B: TargetUsizeBuilder>(
    b: &mut B,
    object: ObjectHeader<B::Word>,
    raw: B::Word,
    containers: ItemContainers,
) -> Element<B::Word, B::Predicate> {
    admit_exact_header(b, object);
    let pointer = object.pointer;
    let kind = b.load_header_u32(pointer, HEADER_TYPE_ID_OFFSET);
    let kind_is = |b: &mut B, type_id: u32| {
        compare_immediate(b, WordComparison::Equal, kind, u64::from(type_id))
    };
    // Admit the kind before any storage load: only a list's payload word is a
    // MoltVec pointer, and only a tuple keeps its items inline.
    let (len, data, boxed, int) = match containers {
        ItemContainers::Tuple => {
            let is_tuple = kind_is(b, TYPE_ID_TUPLE);
            b.require(is_tuple);
            let (len, data) = tuple_storage(b, pointer);
            (len, data, When::Always, When::Never)
        }
        ItemContainers::Lists | ItemContainers::ListsOrTuple => {
            let is_list_word = kind_is(b, TYPE_ID_LIST);
            let is_list_int = kind_is(b, TYPE_ID_LIST_INT);
            let [boxed, admitted, len, data] = [(); 4].map(|()| b.local());
            let zero = b.constant(0);
            b.set(boxed, zero);
            b.set(admitted, zero);
            b.if_then(is_list_word, |b| set_flag(b, boxed));
            let admit = |b: &mut B, (length, items): (B::Word, B::Word)| {
                b.set(len, length);
                b.set(data, items);
                set_flag(b, admitted);
            };
            for list_kind in [is_list_word, is_list_int] {
                b.if_then(list_kind, |b| {
                    let storage = list_storage(b, pointer);
                    admit(b, storage);
                });
            }
            if containers == ItemContainers::ListsOrTuple {
                let is_tuple = kind_is(b, TYPE_ID_TUPLE);
                b.if_then(is_tuple, |b| {
                    set_flag(b, boxed);
                    let storage = tuple_storage(b, pointer);
                    admit(b, storage);
                });
            }
            let is_admitted = flag_is_set(b, admitted);
            b.require(is_admitted);
            let len = b.get(len);
            let data = b.get(data);
            let boxed = flag_is_set(b, boxed);
            (len, data, When::If(boxed), When::If(is_list_int))
        }
    };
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
    let slot = b.add(data, offset);
    Element { slot, boxed, int }
}

/// `list[index]` or `tuple[index]` as an owned word: the element (retained when
/// it is a boxed word), or what `cold` returns, the runtime entry that owns
/// every other case and every error.
///
/// Requires: `sequence` and `index` are borrowed boxed words. Ensures: the
/// result is owned by the caller; the fast path runs no Python code and
/// changes only the element's refcount.
pub fn generate_list_item_get<B: TargetUsizeBuilder>(
    b: &mut B,
    sequence: B::Word,
    index: B::Word,
    containers: ItemContainers,
    locking: ListLocking,
    cold: impl FnOnce(&mut B) -> B::Word,
) -> B::Word {
    if locking == ListLocking::FreeThreaded {
        return cold(b);
    }
    let result = b.local();
    b.attempt(
        |b| {
            let element = generate_element(b, sequence, index, containers);
            read_element(b, &element, result);
        },
        |b| {
            let item = cold(b);
            b.set(result, item);
        },
    );
    b.get(result)
}

/// [`generate_list_item_get`] for a heap object whose header is loaded: the
/// read an operator site tries before it tests the object's class.
pub(crate) fn generate_object_item_get<B: TargetUsizeBuilder>(
    b: &mut B,
    object: ObjectHeader<B::Word>,
    index: B::Word,
    containers: ItemContainers,
    locking: ListLocking,
    cold: impl FnOnce(&mut B) -> B::Word,
) -> B::Word {
    if locking == ListLocking::FreeThreaded {
        return cold(b);
    }
    let result = b.local();
    b.attempt(
        |b| {
            let element = generate_object_element(b, object, index, containers);
            read_element(b, &element, result);
        },
        |b| {
            let item = cold(b);
            b.set(result, item);
        },
    );
    b.get(result)
}

/// Set `result` to the admitted element, owned.
fn read_element<B: FrameBuilder>(
    b: &mut B,
    element: &Element<B::Word, B::Predicate>,
    result: B::Local,
) {
    when(b, &element.boxed, |b| {
        let item = b.load_word(element.slot, 0);
        b.retain(item);
        b.set(result, item);
    });
    when(b, &element.int, |b| {
        // A compact int list admits only inline ints.
        let raw = b.load_word(element.slot, 0);
        let item = generate_box_inline_int(b, raw);
        b.set(result, item);
    });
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
            let element = generate_element(b, list, index, ItemContainers::Lists);
            // A compact int list stores only an inline int; any other value
            // converts the storage in the runtime.
            let is_inline = generate_has_tag(b, value, BoxTag::Int);
            let stored = b.local();
            let zero = b.constant(0);
            b.set(stored, zero);
            when(b, &element.boxed, |b| {
                let old = b.load_word(element.slot, 0);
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
                b.store_word(element.slot, 0, value);
                b.release(old);
                let one = b.constant(1);
                b.set(stored, one);
            });
            let When::If(is_int) = element.int else {
                unreachable!("a list store tests the compact int kind")
            };
            let int_store = b.both(is_int, is_inline);
            b.if_then(int_store, |b| {
                let raw = generate_unbox_inline_int(b, value);
                b.store_word(element.slot, 0, raw);
                let one = b.constant(1);
                b.set(stored, one);
            });
            let flag = b.get(stored);
            let done = compare_immediate(b, WordComparison::NotEqual, flag, 0);
            b.require(done);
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
            let (pointer, header) = exact_sequence_header(b, list);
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
