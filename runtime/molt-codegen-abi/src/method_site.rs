//! One builder-parametric generator for a compiled method call site
//! (call_anatomy.md 4.5 "Methods", invariant J3, stage 4): CPython's
//! `LOAD_ATTR_METHOD_WITH_VALUES` and `CALL_PY_EXACT_ARGS` /
//! `CALL_PY_WITH_DEFAULTS`, guarded by a per-site record in writable data.
//!
//! ```text
//!   load:  receiver is an object; its header shape and class word equal the
//!          record's; the class's layout version equals the record's; the
//!          instance has no attribute dictionary (or the class has none)
//!            hit  -> [record.function, receiver], both retained
//!            miss -> molt_method_site_load(record, receiver, self_out)
//!   call:  self is not NULL; callable is record.function; record.entry is
//!          set; the call supplies arity - k words for some k <= the
//!          record's usable trailing defaults; the recursion limit admits it
//!            hit  -> entry(context, self, args.., defaults[k]) with the
//!                    callable handed to the callee's frame entry
//!            miss -> molt_call_loaded_method<N>(callable, self, args..)
//! ```
//!
//! The runtime fills the record on a load miss and owns every edge in it
//! (molt-runtime `call/bind/method_site.rs`). The record is the site's typed
//! handle: it carries the attribute name, which the runtime interns on the
//! site's first miss and keeps in the record, so no path passes name bytes
//! and the hit path reads no name. A backend spells instructions only
//! (`MethodSiteBuilder`) and emits the record image; the record layout, the
//! guard order and the custody rules live here once.

use crate::boxed_word::{BoxTag, generate_has_tag};
use crate::frame_record::{AttemptExit, FrameBuilder};
use crate::thread_record::{
    generate_recursion_admits, generate_recursion_count, generate_recursion_release,
};
use crate::word::WordComparison;
use crate::{
    CLASS_LAYOUT_VERSION_OFFSET, HEADER_CLASS_WORD_BITS_MASK, HEADER_FLAGS_OFFSET,
    HEADER_FLAGS_SIZE_CLASS_SHIFT, HEADER_SIZE_CLASS_AUX_KIND_SHIFT, HeaderAuxKind,
    METHOD_SITE_ARITY_OFFSET, METHOD_SITE_CLASS_OFFSET, METHOD_SITE_DEFAULT_COUNT_OFFSET,
    METHOD_SITE_DEFAULTS_OFFSET, METHOD_SITE_DICT_OFFSET, METHOD_SITE_EMPTY_CLASS,
    METHOD_SITE_ENTRY_OFFSET, METHOD_SITE_FUNCTION_OFFSET, METHOD_SITE_GENERIC_CLASS,
    METHOD_SITE_LOOKUP_ENTER, METHOD_SITE_LOOKUP_EXIT, METHOD_SITE_LOOKUP_GETITEM,
    METHOD_SITE_LOOKUP_OFFSET, METHOD_SITE_LOOKUP_ORDINARY, METHOD_SITE_MAX_DEFAULTS,
    METHOD_SITE_NAME_BYTES_OFFSET, METHOD_SITE_NAME_LEN_OFFSET, METHOD_SITE_NAME_OFFSET,
    METHOD_SITE_NO_DICT, METHOD_SITE_RECORD_BYTES, METHOD_SITE_REGISTERED_OFFSET,
    METHOD_SITE_SHAPE_OFFSET, METHOD_SITE_VERSION_OFFSET, THREAD_RECORD_PENDING_INVOCATION_OFFSET,
};

/// The state of a method-site record, which its class word holds (design 78
/// section 5.13). Every site starts `Empty`. A miss fills `Mono`: one
/// receiver class and its resolved entry. A method site refills `Mono` on
/// each miss. An item site's record sees only receivers whose header can
/// carry a class edge; an exact builtin never reaches it. It moves to
/// `Generic` on its first receiver of another class, on a receiver whose
/// `__getitem__` no record can hold, and on a same-class miss the class's
/// layout version does not explain. `Generic` is terminal: the site's code
/// takes the operation's generic read with no miss call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MethodSiteState {
    Empty,
    Mono,
    Generic,
}

impl MethodSiteState {
    pub const fn of_class_word(word: u64) -> Self {
        match word {
            METHOD_SITE_EMPTY_CLASS => Self::Empty,
            METHOD_SITE_GENERIC_CLASS => Self::Generic,
            _ => Self::Mono,
        }
    }
}

/// A special method a special site loads: a typed identity, never a spelled
/// name at run time (the runtime maps each to its `NameId`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpecialMethod {
    Enter,
    Exit,
    AEnter,
    AExit,
}

impl SpecialMethod {
    pub const ALL: [Self; 4] = [Self::Enter, Self::Exit, Self::AEnter, Self::AExit];

    /// The attribute the method is, which the record's name bytes spell.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Enter => crate::METHOD_SITE_SPECIAL_ENTER,
            Self::Exit => crate::METHOD_SITE_SPECIAL_EXIT,
            Self::AEnter => crate::METHOD_SITE_SPECIAL_AENTER,
            Self::AExit => crate::METHOD_SITE_SPECIAL_AEXIT,
        }
    }
}

/// The special method an operator site calls on its receiver's type: the
/// implicit call CPython's slot makes, never a load the program names
/// (design 78 section 5.13). The site's miss is the operator's generic
/// runtime entry, which fills the record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OperatorMethod {
    /// `type(x).__getitem__(x, k)`, which an item read `x[k]` calls.
    GetItem,
}

/// The lookup a method site performs: CPython's `LOAD_ATTR` in method form,
/// `LOAD_SPECIAL`'s type-only lookup of a special method, which an
/// instance attribute never intercepts, or an operator's type-only lookup. A special site's record never holds
/// an instance dictionary, so its inline load consults none.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MethodSiteLookup {
    Ordinary,
    Special(SpecialMethod),
    /// An operator's implicit call: type-only, as `Special`.
    Operator(OperatorMethod),
}

impl MethodSiteLookup {
    /// The lookup reads the receiver's type only: no instance attribute
    /// intercepts it, so its record holds no dictionary offset.
    pub const fn type_only(self) -> bool {
        matches!(self, Self::Special(_) | Self::Operator(_))
    }

    /// The record's `METHOD_SITE_LOOKUP_OFFSET` word.
    pub const fn word(self) -> u64 {
        match self {
            Self::Ordinary => METHOD_SITE_LOOKUP_ORDINARY,
            Self::Special(SpecialMethod::Enter) => METHOD_SITE_LOOKUP_ENTER,
            Self::Special(SpecialMethod::Exit) => METHOD_SITE_LOOKUP_EXIT,
            Self::Special(SpecialMethod::AEnter) => crate::METHOD_SITE_LOOKUP_AENTER,
            Self::Special(SpecialMethod::AExit) => crate::METHOD_SITE_LOOKUP_AEXIT,
            Self::Operator(OperatorMethod::GetItem) => METHOD_SITE_LOOKUP_GETITEM,
        }
    }

    /// The lookup a record's `METHOD_SITE_LOOKUP_OFFSET` word names.
    pub const fn from_word(word: u64) -> Option<Self> {
        match word {
            METHOD_SITE_LOOKUP_ORDINARY => Some(Self::Ordinary),
            METHOD_SITE_LOOKUP_ENTER => Some(Self::Special(SpecialMethod::Enter)),
            METHOD_SITE_LOOKUP_EXIT => Some(Self::Special(SpecialMethod::Exit)),
            crate::METHOD_SITE_LOOKUP_AENTER => Some(Self::Special(SpecialMethod::AEnter)),
            crate::METHOD_SITE_LOOKUP_AEXIT => Some(Self::Special(SpecialMethod::AExit)),
            METHOD_SITE_LOOKUP_GETITEM => Some(Self::Operator(OperatorMethod::GetItem)),
            _ => None,
        }
    }
}

/// The shape word of an object whose auxiliary word holds its class inline.
pub const fn method_site_header_shape(size_class: u16) -> u64 {
    ((HeaderAuxKind::ClassInline.code() as u64) << HEADER_SIZE_CLASS_AUX_KIND_SHIFT)
        | size_class as u64
}

/// The size of the record of a site whose attribute name is `name_len`
/// bytes: the words, then the name, padded to a whole word.
pub const fn method_site_record_size(name_len: usize) -> usize {
    let word = core::mem::size_of::<u64>();
    METHOD_SITE_RECORD_BYTES + name_len.div_ceil(word) * word
}

/// The byte offset of one owned entry in the defaults array.
pub const fn method_site_default_offset(slot: usize) -> i32 {
    assert!(slot < METHOD_SITE_MAX_DEFAULTS);
    METHOD_SITE_DEFAULTS_OFFSET + (core::mem::size_of::<u64>() * slot) as i32
}

/// Write the initial record of a site that loads `name` by `lookup` into
/// `image`, which is `method_site_record_size(name.len())` bytes: an empty
/// class, the name and lookup, everything else zero. Little-endian, as every
/// target is.
pub fn write_method_site_record_image(name: &[u8], lookup: MethodSiteLookup, image: &mut [u8]) {
    assert_eq!(
        image.len(),
        method_site_record_size(name.len()),
        "record size"
    );
    image.fill(0);
    let word = |image: &mut [u8], offset: i32, value: u64| {
        let at = offset as usize;
        let bytes = value.to_le_bytes();
        image[at..at + bytes.len()].copy_from_slice(&bytes);
    };
    word(image, METHOD_SITE_CLASS_OFFSET, METHOD_SITE_EMPTY_CLASS);
    word(image, METHOD_SITE_NAME_LEN_OFFSET, name.len() as u64);
    word(image, METHOD_SITE_LOOKUP_OFFSET, lookup.word());
    let at = METHOD_SITE_NAME_BYTES_OFFSET as usize;
    image[at..at + name.len()].copy_from_slice(name);
}

const _: () = {
    let word = core::mem::size_of::<u64>() as i32;
    assert!(METHOD_SITE_REGISTERED_OFFSET + word == METHOD_SITE_NAME_OFFSET);
    assert!(
        METHOD_SITE_DEFAULTS_OFFSET + METHOD_SITE_MAX_DEFAULTS as i32 * word
            == METHOD_SITE_REGISTERED_OFFSET
    );
    assert!(METHOD_SITE_NAME_OFFSET + word == METHOD_SITE_NAME_LEN_OFFSET);
    assert!(METHOD_SITE_NAME_LEN_OFFSET + word == METHOD_SITE_LOOKUP_OFFSET);
    assert!(METHOD_SITE_LOOKUP_OFFSET + word == METHOD_SITE_NAME_BYTES_OFFSET);
    assert!(METHOD_SITE_EMPTY_CLASS & !HEADER_CLASS_WORD_BITS_MASK != 0);
    assert!(METHOD_SITE_GENERIC_CLASS & !HEADER_CLASS_WORD_BITS_MASK != 0);
};

/// Backend spelling for a method site beyond the frame primitives. Every
/// `FrameBuilder` operation keeps its meaning; `enter_slow` and `exit_slow`
/// are not used.
pub trait MethodSiteBuilder: FrameBuilder {
    /// A site's record as the backend names it before any instruction reads
    /// it: a data symbol, or a word the backend already holds.
    type Record: Copy;
    /// The address of `record`, emitted at this point. A generator asks for
    /// it in the block that first reads the record, so the address is live
    /// only on the paths that use it.
    fn record_address(&mut self, record: Self::Record) -> Self::Word;
    /// Call the fixed-arity compiled entry `entry` with the execution
    /// context, then `self_word`, `args` and `defaults` in that order, each a
    /// boxed word; the result is the entry's owned word.
    fn call_entry(
        &mut self,
        entry: Self::Word,
        self_word: Self::Word,
        args: &[Self::Word],
        defaults: &[Self::Word],
    ) -> Self::Word;
}

/// The callable of a method load at the site whose record is at `record`;
/// the `self_or_null` word is stored at `self_out`. Both words are owned.
///
/// Requires: `receiver` is borrowed and live; `self_out` is writable.
/// `cold` is the site's runtime miss, given the record's address, which
/// writes `self_out` and returns the callable.
pub fn generate_method_site_load<B: MethodSiteBuilder>(
    b: &mut B,
    record: B::Record,
    receiver: B::Word,
    self_out: B::Word,
    cold: impl FnOnce(&mut B, B::Word) -> B::Word,
) -> B::Word {
    use WordComparison::{Equal, NotEqual};
    // The hit's first check reads the record.
    let record = b.record_address(record);
    let callable = b.local();
    b.attempt(
        |b| {
            let object = require_record_class(b, record, receiver);
            // An instance dictionary may shadow the method. Its word holds
            // zero, None or a dictionary; only a dictionary sets a bit
            // outside None's.
            let dict_offset = b.load_word(record, METHOD_SITE_DICT_OFFSET);
            let no_dict = b.constant(METHOD_SITE_NO_DICT);
            let has_dict = b.compare(NotEqual, dict_offset, no_dict);
            b.if_then(has_dict, |b| {
                let at = b.add(object, dict_offset);
                let dict = b.load_word(at, 0);
                let present = b.and(dict, !(crate::box_none_bits() as u64));
                let zero = b.constant(0);
                let absent = b.compare(Equal, present, zero);
                b.require(absent);
            });
            let function = b.load_word(record, METHOD_SITE_FUNCTION_OFFSET);
            b.retain(function);
            b.retain(receiver);
            b.store_word(self_out, 0, receiver);
            b.set(callable, function);
        },
        |b| {
            let loaded = cold(b, record);
            b.set(callable, loaded);
        },
    );
    b.get(callable)
}

/// Require that `receiver` is an object whose header shape and class equal
/// the record's and whose class is at the record's layout version; answer
/// the object's address. The class word covers `__class__` assignment on the
/// instance. The layout version covers a write to the class's namespace or
/// to any base's: `class_bump_layout_version` bumps every subclass (HF-812).
fn require_record_class<B: MethodSiteBuilder>(
    b: &mut B,
    record: B::Word,
    receiver: B::Word,
) -> B::Word {
    let is_object = generate_has_tag(b, receiver, BoxTag::Ptr);
    b.require(is_object);
    let object = crate::boxed_word::generate_ptr_payload(b, receiver);
    let header = b.load_word(object, HEADER_FLAGS_OFFSET);
    let class_word = crate::object_lifecycle::load_inline_aux_word(b, object, header);
    let class = b.and(class_word, HEADER_CLASS_WORD_BITS_MASK);
    require_record_class_of(b, record, header, class);
    object
}

/// [`require_record_class`] over an object whose header flags `header` and
/// class bits `class` are already read: its shape and class equal the
/// record's and the class is at the record's layout version.
fn require_record_class_of<B: MethodSiteBuilder>(
    b: &mut B,
    record: B::Word,
    header: B::Word,
    class: B::Word,
) {
    use WordComparison::Equal;
    let shape = b.shift_right_arithmetic(header, HEADER_FLAGS_SIZE_CLASS_SHIFT);
    let expected_shape = b.load_word(record, METHOD_SITE_SHAPE_OFFSET);
    let same_shape = b.compare(Equal, shape, expected_shape);
    b.require(same_shape);
    let expected_class = b.load_word(record, METHOD_SITE_CLASS_OFFSET);
    let same_class = b.compare(Equal, class, expected_class);
    b.require(same_class);
    let class_object = crate::boxed_word::generate_ptr_payload(b, class);
    let version = b.load_word(class_object, CLASS_LAYOUT_VERSION_OFFSET);
    let expected_version = b.load_word(record, METHOD_SITE_VERSION_OFFSET);
    let same_version = b.compare(Equal, version, expected_version);
    b.require(same_version);
}

/// Require that the record holds a compiled entry whose trailing defaults
/// cover a call supplying `supplied` words (self included), and that the
/// recursion limit admits it. Answers the entry and the number of defaults
/// the call appends. Every check of the inline call is here: after it the
/// call cannot miss.
fn admit_record_entry<B: MethodSiteBuilder>(
    b: &mut B,
    thread: B::Word,
    record: B::Word,
    supplied: usize,
) -> (B::Word, B::Word) {
    use WordComparison::{NotEqual, UnsignedLessThan};
    let entry = b.load_word(record, METHOD_SITE_ENTRY_OFFSET);
    let zero = b.constant(0);
    let has_entry = b.compare(NotEqual, entry, zero);
    b.require(has_entry);
    // k = arity - supplied: the trailing defaults the call appends.
    let arity = b.load_word(record, METHOD_SITE_ARITY_OFFSET);
    let appended = b.add_immediate(arity, -(supplied as i64));
    let usable = b.load_word(record, METHOD_SITE_DEFAULT_COUNT_OFFSET);
    let past_usable = b.add_immediate(usable, 1);
    let covered = b.compare(UnsignedLessThan, appended, past_usable);
    b.require(covered);
    let admitted = generate_recursion_admits(b, thread);
    b.require(admitted);
    (entry, appended)
}

/// Call an admitted entry with `self_word`, `args` and the appended
/// defaults, handing `callable` to the callee's frame entry; the entry adopts
/// `self_word` and `args`, and `callable` is released after the call. Sets
/// `result` to the entry's owned word.
#[allow(clippy::too_many_arguments)]
fn dispatch_record_entry<B: MethodSiteBuilder>(
    b: &mut B,
    thread: B::Word,
    record: B::Word,
    entry: B::Word,
    appended: B::Word,
    callable: B::Word,
    self_word: B::Word,
    args: &[B::Word],
    result: B::Local,
) {
    use WordComparison::Equal;
    generate_recursion_count(b, thread);
    let outer = b.load_word(thread, THREAD_RECORD_PENDING_INVOCATION_OFFSET);
    b.store_word(thread, THREAD_RECORD_PENDING_INVOCATION_OFFSET, callable);
    for k in 0..=METHOD_SITE_MAX_DEFAULTS {
        let shape = b.constant(k as u64);
        let this_shape = b.compare(Equal, appended, shape);
        b.if_then(this_shape, |b| {
            let mut defaults = [self_word; METHOD_SITE_MAX_DEFAULTS];
            for (index, slot) in
                (METHOD_SITE_MAX_DEFAULTS - k..METHOD_SITE_MAX_DEFAULTS).enumerate()
            {
                let default = b.load_word(record, method_site_default_offset(slot));
                b.retain(default);
                defaults[index] = default;
            }
            let returned = b.call_entry(entry, self_word, args, &defaults[..k]);
            b.set(result, returned);
        });
    }
    b.store_word(thread, THREAD_RECORD_PENDING_INVOCATION_OFFSET, outer);
    generate_recursion_release(b, thread);
    b.release(callable);
}

/// The result of the call that consumes a method site's load, with `args`
/// the positional arguments after `self`.
///
/// Requires: the call adopts `callable`, `self_word` and `args`; `thread` is
/// this invocation's thread record; `record` is the record its load used.
/// `cold` is the runtime call that adopts the same inputs.
///
/// Ensures: on the inline path the entry adopts `self` and the arguments,
/// each default it appends is retained for it, the callable is handed to the
/// callee's frame entry and released after the call, and the outer handoff
/// and recursion depth are restored.
pub fn generate_method_site_call<B: MethodSiteBuilder>(
    b: &mut B,
    thread: B::Word,
    record: B::Record,
    callable: B::Word,
    self_word: B::Word,
    args: &[B::Word],
    cold: impl FnOnce(&mut B) -> B::Word,
) -> B::Word {
    use WordComparison::{Equal, NotEqual};
    let result = b.local();
    b.attempt(
        |b| {
            let null = b.constant(crate::loaded_method_null_bits() as u64);
            let has_self = b.compare(NotEqual, self_word, null);
            b.require(has_self);
            let record = b.record_address(record);
            let function = b.load_word(record, METHOD_SITE_FUNCTION_OFFSET);
            let same_function = b.compare(Equal, callable, function);
            b.require(same_function);
            let (entry, appended) = admit_record_entry(b, thread, record, args.len() + 1);
            dispatch_record_entry(
                b, thread, record, entry, appended, callable, self_word, args, result,
            );
        },
        |b| {
            let returned = cold(b);
            b.set(result, returned);
        },
    );
    b.get(result)
}

/// An implicit special-method call at a site whose record a special lookup
/// fills: CPython's `BINARY_SUBSCR_GETITEM` for `x[k]`. `receiver` and `args`
/// are borrowed.
///
/// ```text
///   hit:  receiver's shape, class and layout version equal the record's;
///         the record holds an admitted entry
///           -> entry(context, receiver, args..)    (no lookup, no bound method)
///   miss: cold(), the operation's generic runtime entry, which fills the record
/// ```
///
/// Requires: `receiver` is an object whose header flags are `header` and
/// whose class bits are `class`, as the caller's edge test read them.
///
/// Ensures: on the inline path the receiver, the arguments and the record's
/// function are retained only after every check passed, so the miss sees
/// its inputs as the call left them.
#[allow(clippy::too_many_arguments)]
pub fn generate_special_site_call<B: MethodSiteBuilder>(
    b: &mut B,
    thread: B::Word,
    record: B::Word,
    receiver: B::Word,
    header: B::Word,
    class: B::Word,
    args: &[B::Word],
    cold: impl FnOnce(&mut B) -> B::Word,
) -> B::Word {
    let result = b.local();
    b.attempt(
        |b| {
            require_record_class_of(b, record, header, class);
            let (entry, appended) = admit_record_entry(b, thread, record, args.len() + 1);
            let function = b.load_word(record, METHOD_SITE_FUNCTION_OFFSET);
            b.retain(function);
            b.retain(receiver);
            for &arg in args {
                b.retain(arg);
            }
            dispatch_record_entry(
                b, thread, record, entry, appended, function, receiver, args, result,
            );
        },
        |b| {
            let returned = cold(b);
            b.set(result, returned);
        },
    );
    b.get(result)
}

/// Where an operator item site's miss goes: an exit of the site's attempt.
#[derive(Clone, Copy)]
enum ItemSiteMiss<W> {
    /// The receiver has no class edge: the operation's generic read.
    Generic,
    /// The receiver has a class edge: its header flags and class bits, for
    /// the site's one stub call.
    Stub { header: W, class: W },
}

impl<W: Copy> AttemptExit<W> for ItemSiteMiss<W> {
    const ARITY: &'static [usize] = &[0, 2];
    fn index(&self) -> usize {
        match self {
            Self::Generic => 0,
            Self::Stub { .. } => 1,
        }
    }
    fn word(&self, slot: usize) -> W {
        match (self, slot) {
            (Self::Stub { header, .. }, 0) => *header,
            (Self::Stub { class, .. }, 1) => *class,
            _ => unreachable!("an item site miss carries the words its arity names"),
        }
    }
    fn rebuild(index: usize, words: &[W]) -> Self {
        match (index, words) {
            (0, []) => Self::Generic,
            (1, &[header, class]) => Self::Stub { header, class },
            _ => unreachable!("an item site miss is rebuilt from its own arity"),
        }
    }
}

/// An item read `sequence[index]` at an operator site, owned. The list arm
/// is the shared list item read, unchanged. Where it misses, the site makes
/// one call, from one call site per kind:
///
/// ```text
///   exact list or tuple, inline int    -> the shared list item read
///   list arm exit ClassEdge{h, c}      -> Stub{h, c}   ; tests nothing again
///   list arm exit Unproven:
///     not an object                    -> Generic
///     no class edge                    -> Generic      ; no record word read
///     a class edge                     -> Stub{h, c}
///   Generic                            -> generic(sequence, index)
///   Stub{header, class}                -> stub(record, header, class)
/// ```
///
/// The list arm leaves by `ClassEdge` (`list_item::SequenceMiss`) for a
/// receiver with a class edge and an inline int index. `Unproven` covers a
/// non-object receiver, an index that is not an inline int, a header the
/// list arm does not admit and a build with no list arm (free threading);
/// its miss makes the edge test (`require_class_edge`). Both misses leave
/// (`FrameBuilder::leave`) to the site's own exits, so the site holds one
/// stub call and one generic call, as many as a site without the typed
/// exit.
///
/// `generic` is the operation's generic read (`molt_getitem_method(sequence,
/// index)`). `stub`, given the record's address and the header flags and
/// class bits the edge test read, calls the program's one operator item miss
/// (`generate_operator_item_miss`), which reads the record and reads neither
/// word again. A loop that reads items sees the same cold path as a
/// site-free read: one call whose inputs are the sequence and the index,
/// plus the record's address made in the block that calls. Both exits read
/// the class edge where the record hit reads it (`require_record_class`),
/// the inline aux word's address, which a sidecar object shares. An exact
/// builtin, which the record can never hold, takes `generic` and leaves the
/// record as it was. Both words are borrowed.
#[allow(clippy::too_many_arguments)]
pub fn generate_operator_item_get<B: MethodSiteBuilder + crate::list_item::TargetUsizeBuilder>(
    b: &mut B,
    record: B::Record,
    sequence: B::Word,
    index: B::Word,
    containers: crate::list_item::ItemContainers,
    locking: crate::list_item::ListLocking,
    mut generic: impl FnMut(&mut B) -> B::Word,
    mut stub: impl FnMut(&mut B, B::Word, B::Word, B::Word) -> B::Word,
) -> B::Word {
    use crate::list_item::{SequenceMiss, generate_list_item_get, load_header_flags};
    let read = b.local();
    b.attempt_exits(
        ItemSiteMiss::Generic,
        |b| {
            let item =
                generate_list_item_get(b, sequence, index, containers, locking, |b, exit| {
                    let (header, class) = match exit {
                        SequenceMiss::ClassEdge { header, class } => (header, class),
                        SequenceMiss::Unproven => {
                            let is_object = generate_has_tag(b, sequence, BoxTag::Ptr);
                            b.require(is_object);
                            let (pointer, header) = load_header_flags(b, sequence);
                            let class =
                                crate::object_lifecycle::require_class_edge(b, pointer, header);
                            (header, class)
                        }
                    };
                    b.leave(ItemSiteMiss::Stub { header, class });
                    // Unreachable: `leave` ended this path.
                    b.constant(0)
                });
            b.set(read, item);
        },
        |b, exit| {
            let returned = match exit {
                ItemSiteMiss::Generic => generic(b),
                ItemSiteMiss::Stub { header, class } => {
                    let record = b.record_address(record);
                    stub(b, record, header, class)
                }
            };
            b.set(read, returned);
        },
    );
    b.get(read)
}

/// The program's one operator item miss, for a receiver whose header
/// carries a class edge, at the site whose record is at `record`. Owned.
///
/// ```text
///   record Generic                     -> generic(sequence, index)
///   otherwise                          -> the record's __getitem__ call,
///                                         whose miss is cold
/// ```
///
/// `header` and `class` are the receiver's header flags and class bits,
/// as the site's edge test (`require_class_edge`) answered them;
/// the miss reads neither again. `cold`, given the record's address, is
/// `molt_item_site_miss(record, sequence, index)`, which moves the record
/// along `MethodSiteState`. A record never sees an exact builtin, so a
/// builtin read leaves the state as it was. Both words are borrowed.
#[allow(clippy::too_many_arguments)]
pub fn generate_operator_item_miss<B: MethodSiteBuilder>(
    b: &mut B,
    thread: B::Word,
    record: B::Word,
    sequence: B::Word,
    header: B::Word,
    class: B::Word,
    index: B::Word,
    generic: impl FnOnce(&mut B) -> B::Word,
    cold: impl FnOnce(&mut B, B::Word) -> B::Word,
) -> B::Word {
    let read = b.local();
    b.attempt(
        |b| {
            let state = b.load_word(record, METHOD_SITE_CLASS_OFFSET);
            let terminal = b.constant(METHOD_SITE_GENERIC_CLASS);
            let specialized = b.compare(WordComparison::NotEqual, state, terminal);
            b.require(specialized);
            let returned = generate_special_site_call(
                b,
                thread,
                record,
                sequence,
                header,
                class,
                &[index],
                |b| cold(b, record),
            );
            b.set(read, returned);
        },
        |b| {
            let returned = generic(b);
            b.set(read, returned);
        },
    );
    b.get(read)
}

#[cfg(test)]
mod tests;
